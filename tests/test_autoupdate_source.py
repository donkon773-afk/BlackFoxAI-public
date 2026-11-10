"""Bastion Э0b, H7-быстро: хаб раздаёт узлам только закоммиченный HEAD:node_agent.py.

* незакоммиченная правка node_agent.py в рабочей копии хаба не раскатывается (событие agent_autoupdate_dirty);
* /node_agent.py — супер-админу, по ключу установки, по билету из подписанной команды self_update или установщика
  и агенту с верной подписью v1; без входа и подписи — 403;
* self_update агента v1 работает как раньше: билет в URL, хэш совпадает с отданным файлом.
"""
import hashlib
import importlib.util
import json
import subprocess
import threading
import time
import urllib.parse

import pytest

import node_agent
from _bastion import FakeNode, add_agent_node, audit, start_hub
from conftest import ROOT, Client


def git(cwd, *args):
    return subprocess.run(["git", *args], cwd=str(cwd), capture_output=True, check=True).stdout


@pytest.fixture()
def hs(tmp_path, monkeypatch):
    """Хаб в процессе теста (без сервера) с git-репозиторием-заглушкой вместо BASE_DIR."""
    data = tmp_path / "data"
    data.mkdir()
    monkeypatch.setenv("BLACKFOX_DATA", str(data))
    spec = importlib.util.spec_from_file_location("autoupdate_hub", ROOT / "hub_server.py")
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    repo = tmp_path / "repo"
    repo.mkdir()
    git(repo, "init", "-q", "-b", "main")
    git(repo, "config", "user.email", "t@t")
    git(repo, "config", "user.name", "t")
    (repo / "node_agent.py").write_bytes(b"VERSION = '1'\n")
    git(repo, "add", "-A")
    git(repo, "commit", "-q", "-m", "agent v1")
    monkeypatch.setattr(mod, "BASE_DIR", repo)
    mod.security.ensure_agent_secret()
    mod._agent_autoupdate_state.clear()
    return mod


def _node(hs):
    hs.config.nodes = {"far": {"name": "far", "endpoint": "http://100.64.0.9:1234/v1/chat/completions", "enabled": True,
                               "telemetry": {"type": "agent", "url": "http://100.64.0.9:8766"}}}
    return {"far": {"online": True, "agent_build": "000000000000"}}


def test_release_is_head_not_working_copy(hs):
    rel = hs.agent_release(max_age=0)
    assert rel == {"data": b"VERSION = '1'\n", "source": "git", "dirty": False}
    (hs.BASE_DIR / "node_agent.py").write_bytes(b"VERSION = 'WIP'\n")
    rel = hs.agent_release(max_age=0)
    assert rel["data"] == b"VERSION = '1'\n" and rel["dirty"] is True


def test_dirty_tree_is_not_rolled_out(hs, monkeypatch):
    calls = []
    monkeypatch.setattr(hs, "node_agent_update", lambda key, **kw: calls.append(key))
    snap = _node(hs)
    (hs.BASE_DIR / "node_agent.py").write_bytes(b"VERSION = 'WIP'\n")
    assert hs.agent_autoupdate_once(snap) == {"status": "dirty", "updated": []}
    assert hs.agent_autoupdate_once(snap)["status"] == "dirty"
    assert calls == []
    events = [e for e in hs.security.audit_tail(50) if e["event"] == "agent_autoupdate_dirty"]
    assert len(events) == 1                                              # событие — раз на состояние, а не каждые 120 с
    git(hs.BASE_DIR, "commit", "-qam", "agent v2")
    assert hs.agent_autoupdate_once(snap) == {"status": "ok", "updated": ["far"]}
    assert calls == ["far"]


def test_rollout_sends_head_hash_and_ticket(hs, monkeypatch):
    sent = []
    monkeypatch.setattr(hs, "node_exec", lambda key, action, args=None, timeout=0, ctx=None: sent.append((key, action, args, ctx)) or {"ok": True})
    _node(hs)
    (hs.BASE_DIR / "node_agent.py").write_bytes(b"VERSION = 'WIP'\n")
    res = hs.node_agent_update("far")
    assert res["ok"] and sent[0][1] == "self_update"
    args = sent[0][2]
    assert args["sha256"] == hashlib.sha256(b"VERSION = '1'\n").hexdigest()     # хэш закоммиченной версии
    ticket = urllib.parse.parse_qs(urllib.parse.urlsplit(args["url"]).query)["u"][0]
    assert hs.agent_ticket_ok(ticket) and not hs.agent_ticket_ok(ticket + "x")
    assert sent[0][3]["channel"] == "agent_update"


def test_telemetry_compares_with_head_and_shows_dirty(hs, monkeypatch):
    """C9: сборка хаба в телеметрии — та, что раскатывается (HEAD), а не рабочая копия agentlib.BUILD;
    узел на HEAD не «устарел» и при незакоммиченной правке, а snapshot говорит hub_dirty (авто-обновление стоит)."""
    head = hashlib.sha256(b"VERSION = '1'\n").hexdigest()[:12]
    _node(hs)
    tel = hs.node_telemetry
    monkeypatch.setattr(hs, "http_get_json", lambda url, timeout=0, headers=None: {"build": head, "version": "1"})
    tel.last_llm_ping["far"] = tel.last_speed.setdefault("far", {})["ts"] = 9e12      # без пинга LLM и замера скорости

    def poll():
        hs._agent_rel.update(at=0.0, rel=None)                           # кэш agent_release — заново из git
        tel.refresh_release()                                            # шаг фонового цикла NodeTelemetry.run
        tel._poll_node("far", {}, hs.config.settings["telemetry"])
        return tel.snapshot()

    (hs.BASE_DIR / "node_agent.py").write_bytes(b"VERSION = 'WIP'\n")
    snap = poll()
    assert snap["hub_agent_build"] == head != hs.agentlib.BUILD and snap["hub_dirty"] is True, snap
    assert snap["nodes"]["far"]["agent_upgrade_available"] is False      # бейдж «устарел» не вечный
    git(hs.BASE_DIR, "commit", "-qam", "agent v2")
    snap = poll()
    v2 = hashlib.sha256(b"VERSION = 'WIP'\n").hexdigest()[:12]
    assert snap["hub_agent_build"] == v2 and snap["hub_dirty"] is False, snap
    assert snap["nodes"]["far"]["agent_upgrade_available"] is True       # закоммитили — узел на старой сборке отстал



def test_release_refresh_is_single_flight(hs, monkeypatch):
    """Ревью C9: /api/telemetry (любая роль) git не запускает, а одновременные пересчёты agent_release
    не множат процессы git — пересчёт идёт в одном потоке, остальные берут его итог."""
    calls, live, peak, lock = [], [0], [0], threading.Lock()
    real = subprocess.run

    def slow_run(cmd, *a, **kw):
        if not cmd or cmd[0] != "git":
            # чужие процессы — фоновый опрос датчиков node_agent (Sensors.loop), оставшийся от тестов в этом же процессе
            return real(cmd, *a, **kw)
        with lock:
            calls.append(cmd)
            live[0] += 1
            peak[0] = max(peak[0], live[0])
        time.sleep(0.3)
        try:
            return real(cmd, *a, **kw)
        finally:
            with lock:
                live[0] -= 1

    monkeypatch.setattr(hs.subprocess, "run", slow_run)
    hs._agent_rel.update(at=0.0, rel=None)
    threads = [threading.Thread(target=hs.node_telemetry.snapshot) for _ in range(40)]
    for t in threads:
        t.start()
    for t in threads:
        t.join()
    assert calls == []                                                   # снимок телеметрии — без git
    threads = [threading.Thread(target=hs.agent_release) for _ in range(40)]
    for t in threads:
        t.start()
    for t in threads:
        t.join()
    assert peak[0] == 1 and len(calls) == 2, (peak, len(calls))          # git show + git diff один раз на 40 запросов
    hs.node_telemetry.refresh_release()                                  # фоновый цикл берёт итог из кэша (30 с)
    assert len(calls) == 2 and hs.node_telemetry.snapshot()["hub_agent_build"] == hashlib.sha256(b"VERSION = '1'\n").hexdigest()[:12]

# ---- HTTP: кто получает /node_agent.py ------------------------------------------------------------

@pytest.fixture(scope="module")
def env(tmp_path_factory):
    hub = start_hub(tmp_path_factory, "agentsrc_hub")
    fake = FakeNode()
    try:
        hub["fake"] = fake
        hub["node"] = add_agent_node(hub["super"], fake, "agent src node")
        hub["head"] = subprocess.run(["git", "-C", str(ROOT), "show", "HEAD:node_agent.py"], capture_output=True, check=True).stdout
        yield hub
    finally:
        fake.close()
        hub["proc"].kill()


def _get(client, path, headers=None):
    return client.call(path, headers=headers or {}, raw=True)


def test_anonymous_user_and_admin_get_403(env):
    for who in ("anon", "user", "admin"):
        st, body = _get(env[who], "/node_agent.py")
        assert st == 403, (who, body[:200])
    assert any(e["event"] == "agent_download_denied" for e in audit(env))


def test_super_admin_gets_committed_head(env):
    st, body = _get(env["super"], "/node_agent.py")
    assert st == 200 and body == env["head"]


def test_v1_agent_with_valid_signature_gets_file_and_replay_fails(env):
    secret = json.loads((env["data"] / "secrets.json").read_text(encoding="utf-8-sig"))["agent_secret"]
    hdr = node_agent.sign_headers(secret, "GET", "/node_agent.py", b"")
    st, body = _get(env["anon"], "/node_agent.py", hdr)
    assert st == 200 and body == env["head"]
    st, _ = _get(env["anon"], "/node_agent.py", hdr)
    assert st == 403                                                      # повтор подписи (nonce) не проходит
    st, _ = _get(env["anon"], "/node_agent.py", node_agent.sign_headers("wrong-secret", "GET", "/node_agent.py", b""))
    assert st == 403


def test_install_token_opens_agent_file_without_spending_it(env):
    st, r = env["super"].call("/api/security/install_token", {"action": "issue"})
    assert st == 200, r
    st, body = _get(env["anon"], "/node_agent.py", {"X-Install-Token": r["token"]})
    assert st == 200 and body == env["head"]
    st, lst = env["super"].call("/api/security/install_token", {"action": "list"})
    assert any(t["token"] == r["token"] and t["uses_left"] == 1 for t in lst["tokens"])
    # установщик (тратит ключ) кладёт в команду скачивания агента свой билет — установка не ломается
    st, script = _get(env["anon"], "/install-agent.ps1", {"X-Install-Token": r["token"]})
    if st == 409:
        pytest.skip("тестовый клиент — машина хаба по сетевому адресу")
    text = script.decode("utf-8-sig")
    assert st == 200 and "/node_agent.py?u=" in text
    ticket = text.split("/node_agent.py?u=", 1)[1].split('"', 1)[0]
    st, body = _get(env["anon"], "/node_agent.py?u=" + ticket)
    assert st == 200 and body == env["head"]


def test_self_update_of_v1_agent_keeps_working(env):
    before = len(env["fake"].calls)
    st, r = env["super"].call("/api/node/agent_update", {"node_key": env["node"]})
    assert st == 200, r
    action, args = env["fake"].calls[before]
    assert action == "self_update"
    u = urllib.parse.urlsplit(args["url"])
    st, body = _get(Client(env["base"], cid="v1-agent"), u.path + "?" + u.query)      # агент v1 качает без подписи
    assert st == 200 and hashlib.sha256(body).hexdigest() == args["sha256"]
    st, _ = _get(env["anon"], u.path + "?u=forged")
    assert st == 403
