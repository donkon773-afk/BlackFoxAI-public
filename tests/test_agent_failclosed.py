"""H9 (Э0a): без секрета кластера агент ничего не исполняет и не пишет — 403 not_enrolled. Чтение (telemetry, health,
sysinfo) работает как раньше (согласованное отступление от ADR). BLACKFOX_INSECURE_TEST=1 — только при bind 127.0.0.1.
H8: секрет убирается из окружения и не наследуется shell'ом."""
import json
import os
import urllib.request
from types import SimpleNamespace

import pytest

from _agent_server import SECRET, agent, models, node_agent, running_agent  # noqa: F401
from conftest import _spawn, free_port, wait_port


@pytest.fixture()
def bare(models, monkeypatch):
    """Агент без секрета кластера (узел не зачислен)."""
    monkeypatch.setattr(node_agent, "AGENT_SECRET", "")
    monkeypatch.setattr(node_agent, "AGENT_TOKEN", "")
    monkeypatch.delenv("BLACKFOX_INSECURE_TEST", raising=False)
    with running_agent() as a:
        yield a


@pytest.mark.parametrize("action, args", [
    ("shell", {"command": "echo x"}), ("disk_usage", {}), ("lms_load", {"model": "x"}), ("delete_model", {"path": "a.gguf"}),
    ("download", {"source": "url:https://example.com/m.gguf"}), ("self_update", {"url": "http://x/y", "sha256": "0" * 64}),
    ("llama_server_start", {"model_path": "m.gguf"}), ("gui_click", {"x": 1, "y": 1}),
])
def test_exec_without_secret_is_not_enrolled(bare, action, args):
    st, r, _ = bare.exec(action, args, sign=False)
    assert st == 403 and r["error"] == "not_enrolled", r


@pytest.mark.parametrize("path, body", [("/download", {"source": "url:https://example.com/m.gguf"}),
                                        ("/download/cancel", {"id": "x"}), ("/upload", b"\0" * 1000)])
def test_other_posts_without_secret_are_not_enrolled(bare, path, body):
    st, r, _ = bare.request("POST", path, body, sign=False)
    assert st == 403 and r["error"] == "not_enrolled", r
    assert not node_agent.downloads.list() or all("example.com" not in j["source"] for j in node_agent.downloads.list())


def test_token_alone_does_not_enroll(bare, monkeypatch):
    """Старый токен X-BF-Token передаётся открытым текстом и повторяем — исполнять по нему нельзя (H6: только подпись)."""
    monkeypatch.setattr(node_agent, "AGENT_TOKEN", "tok")
    st, r, _ = bare.exec("disk_usage", sign=False, headers={"X-BF-Token": "tok"})
    assert st == 403 and r["error"] == "not_enrolled"


def test_reads_without_secret_kept(bare, monkeypatch):
    monkeypatch.setattr(node_agent, "sysinfo", lambda light=False: {"stub": True, "light": light})   # без внешнего public_ip
    for path in ("/telemetry", "/health", "/sysinfo?light=1", "/downloads", "/actions"):
        st, r, _ = bare.request("GET", path, sign=False)
        assert st == 200, (path, r)
    st, r, _ = bare.request("GET", "/health", sign=False)
    assert r["ok"] and r["enrolled"] is False


def test_with_secret_unsigned_wrong_and_replayed_rejected(agent):
    st, r, _ = agent.exec("disk_usage", sign=False)
    assert st == 403 and r["reason"] == "нет подписи"
    st, r, _ = agent.exec("disk_usage", secret="not-the-secret")
    assert st == 403 and "подпись" in r["reason"]
    body = json.dumps({"action": "disk_usage", "args": {}}).encode()
    h = node_agent.sign_headers(SECRET, "POST", "/exec", body)
    st, r, _ = agent.request("POST", "/exec", body, sign=False, headers=h)
    assert st == 200 and r["ok"], r
    st, r, _ = agent.request("POST", "/exec", body, sign=False, headers=h)
    assert st == 403 and "повтор" in r["reason"]
    stale = dict(h, **{"X-BF-Ts": str(int(h["X-BF-Ts"]) - 3600), "X-BF-Nonce": "fresh-nonce-123"})
    st, r, _ = agent.request("POST", "/exec", body, sign=False, headers=stale)
    assert st == 403 and "устарела" in r["reason"]


def test_insecure_test_flag_only_on_loopback(bare, monkeypatch):
    monkeypatch.setenv("BLACKFOX_INSECURE_TEST", "1")
    st, r, _ = bare.exec("disk_usage", sign=False)                         # сервер на 127.0.0.1 — старое поведение
    assert st == 200 and r["ok"], r
    st, r, _ = bare.exec("disk_usage", sign=False, headers={"Origin": "https://evil.example"})
    assert st == 403                                                       # но не для страниц браузера
    assert node_agent.insecure_test_mode(SimpleNamespace(server_address=("127.0.0.1", 1)))
    assert not node_agent.insecure_test_mode(SimpleNamespace(server_address=("0.0.0.0", 1)))
    assert not node_agent.insecure_test_mode(SimpleNamespace(server_address=("100.64.0.5", 1)))
    monkeypatch.setenv("BLACKFOX_INSECURE_TEST", "yes")
    assert not node_agent.insecure_test_mode(SimpleNamespace(server_address=("127.0.0.1", 1)))


def test_secret_from_env_not_inherited_and_restored_for_restart(tmp_path, monkeypatch):
    """H8: настоящий процесс агента, секрет — в BLACKFOX_SECRET; shell не видит его в окружении."""
    port = free_port()
    proc = _spawn(["node_agent.py", str(port), "--bind", "127.0.0.1", "--telemetry", "none"],
                  {"BLACKFOX_SECRET": SECRET, "BLACKFOX_NONCE_FILE": str(tmp_path / "agent-nonces.log")},   # не в корень репо
                  tmp_path / "agent.log")
    try:
        assert wait_port(port), (tmp_path / "agent.log").read_text(encoding="utf-8", errors="replace")
        shell, cmd = ("cmd", "echo [%BLACKFOX_SECRET%]") if os.name == "nt" else ("bash", 'echo "[$BLACKFOX_SECRET]"')
        body = json.dumps({"action": "shell", "args": {"shell": shell, "command": cmd, "timeout": 30}}).encode()
        req = urllib.request.Request("http://127.0.0.1:%d/exec" % port, data=body, method="POST",
                                     headers={"Content-Type": "application/json", **node_agent.sign_headers(SECRET, "POST", "/exec", body)})
        with urllib.request.urlopen(req, timeout=60) as r:
            res = json.loads(r.read())
        assert res["ok"], res                                              # подпись по секрету из окружения принята
        assert SECRET not in res["output"]["stdout"], "секрет унаследован дочерним процессом"
    finally:
        proc.kill()
    # перезапуск после self_update получает секрет обратно (иначе узел без --secret потерял бы подпись)
    seen = {}
    monkeypatch.setattr(node_agent, "AGENT_SECRET", SECRET)
    monkeypatch.setattr(node_agent, "_SECRET_FROM_ENV", True)
    monkeypatch.setattr(node_agent.subprocess, "Popen", lambda argv, **kw: seen.update(kw))
    node_agent._spawn_self(str(tmp_path / "node_agent.py"))
    assert seen["env"].get("BLACKFOX_SECRET") == SECRET
