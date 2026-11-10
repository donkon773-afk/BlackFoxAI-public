"""Sky ⇄ NeuroLaB (SY-9, ADR «Синапс» §3.2): транспорт neurolab — задача Sky становится задачей на доске площадки.

Поднимает копию NeuroLaB (../NeuroLaB или NEUROLAB_DIR) на свободном порту с временной data/ и ключом синапса.
Живая площадка 5800 не трогается. Агент площадки изображается запросами с loopback без подписи — как nlab.py.
"""
import http.client
import json
import os
import secrets
import threading
import time
from pathlib import Path

import pytest

import sky_support as sky
import synapse_proxy as synapse
from conftest import ROOT, _spawn, free_port, wait_port

NEUROLAB = Path(os.environ.get("NEUROLAB_DIR") or ROOT.parent / "NeuroLaB")
KEY = "k" * 16 + secrets.token_hex(24)


@pytest.fixture(scope="module")
def lab(tmp_path_factory):
    if not (NEUROLAB / "neurolab_hub.py").exists():
        pytest.skip("нет NeuroLaB рядом (NEUROLAB_DIR)")
    d = tmp_path_factory.mktemp("nlsky")
    (d / "config.json").write_text(json.dumps({
        "hub": {"local_bind_only": True}, "nodes": {},
        "agents": {"claude": {"id": "claude", "name": "Claude", "type": "cloud", "runner": {"type": "notify"}}},
    }, ensure_ascii=False), encoding="utf-8")
    (d / "branches.json").write_text(json.dumps({
        "branches": [{"id": "branch-blackfox", "name": "bf", "title": "BlackFox", "lead_agent": "claude", "assigned_agents": ["claude"]}],
        "tasks": []}, ensure_ascii=False), encoding="utf-8")
    (d / "synapse.key").write_text(KEY, encoding="utf-8")
    port = free_port()
    proc = _spawn([str(NEUROLAB / "neurolab_hub.py"), str(port)], {"NEUROLAB_DATA": str(d)}, d / "nl.log")
    assert wait_port(port), (d / "nl.log").read_text(encoding="utf-8")
    yield {"port": port, "upstream": f"http://127.0.0.1:{port}"}
    proc.kill()


def local(lab, method, path, body=None, agent="claude"):
    """Запрос агента площадки с этой машины без подписи — как nlab.py."""
    c = http.client.HTTPConnection("127.0.0.1", lab["port"], timeout=10)
    c.request(method, path, body=json.dumps(body).encode() if body is not None else None,
              headers={"Content-Type": "application/json", "Host": f"127.0.0.1:{lab['port']}", "X-NeuroLab-Agent": agent})
    r = c.getresponse()
    data = json.loads(r.read() or b"{}")
    c.close()
    return r.status, data


def agent(**n):
    return sky.normalize_agent({"id": "nl", "name": "Агент NeuroLaB", "provider": "neurolab", "enabled": True,
                                "neurolab": {"agent": "claude", "branch": "branch-blackfox", "wait_min": 5, **n}})


def make_sky(tmp_path, lab, a, on=True):
    return sky.Sky(tmp_path / "sky", lambda: {"agents": [a], "fallback": False},
                   lab_fn=lambda: {"upstream": lab["upstream"], "key": KEY} if on else None)


def sky_tasks(lab):
    return [t for t in local(lab, "GET", "/api/tasks?all=1")[1] if t.get("updated_by") == "hub:sky" or "Sky" in t.get("title", "")]


def test_normalize_and_readiness(tmp_path, lab):
    a = sky.normalize_agent({"provider": "neurolab", "neurolab": {"agent": "cl aude;", "branch": "../branch", "wait_min": 99999}})
    assert a["neurolab"] == {"agent": "claude", "branch": "..branch", "wait_min": 1440}
    assert "max_tokens" in a and "desk" not in a and "cli" not in a
    off = make_sky(tmp_path, lab, agent(), on=False)
    assert off.readiness(off.agent("nl")) == (False, "лаборатория (синапс) выключена")
    assert off.route("solve") == []
    on = make_sky(tmp_path, lab, agent())
    assert on.readiness(on.agent("nl")) == (True, "задача на доске NeuroLaB")
    assert make_sky(tmp_path, lab, agent(agent=""), on=True).readiness(agent(agent=""))[0] is False


def test_check_does_not_create_task(tmp_path, lab):
    s = make_sky(tmp_path, lab, agent())
    before = len(local(lab, "GET", "/api/tasks?all=1")[1])
    r = s.test("nl")
    assert r["ok"] and "площадка на связи" in r["content"], r
    assert len(local(lab, "GET", "/api/tasks?all=1")[1]) == before
    assert not make_sky(tmp_path, lab, agent(agent="ghost")).test("nl")["ok"]
    assert "ветки" in make_sky(tmp_path, lab, agent(branch="branch-x")).test("nl")["error"]
    bad = sky.Sky(tmp_path / "s2", lambda: {"agents": [agent()]}, lab_fn=lambda: {"upstream": lab["upstream"], "key": "x" * 40})
    assert not bad.test("nl")["ok"], "чужой ключ — площадка отвечает 401"


def test_round_trip_task_on_board(tmp_path, lab):
    s = make_sky(tmp_path, lab, agent())
    s.lab.POLL_S = 0.2
    seen, out = [], {}
    th = threading.Thread(target=lambda: out.update(s.call("review", "роль проверяющего", "Проверь вывод: порт 8765 — HTTPS?",
                                                           on_status=lambda a, st, rid: seen.append((st, rid)), meta={"origin": "узел pc"})))
    th.start()
    for _ in range(200):                # «sending» приходит раньше, чем задача создана на доске, — ждём «lab»
        if any(st == "lab" for st, _ in seen):
            break
        time.sleep(0.05)
    assert seen and seen[0][0] == "sending" and seen[-1][0] == "lab", seen
    tid = seen[-1][1]
    st, t = local(lab, "GET", f"/api/tasks/{tid}")
    assert st == 200 and t["assignee"] == "claude" and t["status"] == "in_progress" and t["updated_by"] == "hub:sky"
    assert t["branch_id"] == "branch-blackfox" and not t.get("critic")
    assert "Проверь вывод" in t["notes"] and "узел pc" in t["notes"] and "review" in t["notes"]
    local(lab, "PUT", f"/api/tasks/{tid}", {"comment": "беру"})
    time.sleep(0.5)
    assert th.is_alive(), "комментарий без перевода в review — ещё не ответ"
    local(lab, "PUT", f"/api/tasks/{tid}", {"status": "review", "comment": "Да, HTTPS.\n\nTLS 1.2+, сертификат Tailscale."})
    th.join(20)
    assert out["ok"], out
    assert out["content"] == "Да, HTTPS.\n\nTLS 1.2+, сертификат Tailscale."
    assert out["lab_task"] == tid and tid in out["model"]
    st, t = local(lab, "GET", f"/api/tasks/{tid}")
    assert t["status"] == "done" and "ответ принят хабом" in t["notes"]
    assert s.ledger.used_today("nl") == 1


def test_expiry_and_cancel_leave_note(tmp_path, lab):
    s = make_sky(tmp_path, lab, agent())
    s.lab.POLL_S = 0.1
    task = s.lab.create(s.agent("nl"), "solve", "роль", "задача без ответа")
    with pytest.raises(sky.SkyError, match="не ответил в срок"):
        s.lab.wait(task, time.time() + 0.5)
    assert "срок ответа истёк" in local(lab, "GET", f"/api/tasks/{task['id']}")[1]["notes"]
    ev = threading.Event()
    ev.set()
    task2 = s.lab.create(s.agent("nl"), "solve", "роль", "снятая задача")
    with pytest.raises(sky.SkyError, match="задача остановлена"):
        s.lab.wait(task2, time.time() + 60, ev)
    assert "снята хабом" in local(lab, "GET", f"/api/tasks/{task2['id']}")[1]["notes"]
    task3 = s.lab.create(s.agent("nl"), "solve", "роль", "закрыта молча")
    local(lab, "PUT", f"/api/tasks/{task3['id']}", {"status": "review"})
    with pytest.raises(sky.SkyError, match="без ответа"):
        s.lab.wait(task3, time.time() + 10)


def test_sky_identity_cannot_execute_code(lab):
    """Sky подписывается ролью super_admin, но каналом net: площадка не даёт ему ни прогонов, ни диспетчера."""
    l = sky.Lab(lambda: {"upstream": lab["upstream"], "key": KEY})
    with pytest.raises(sky.SkyError, match="не разрешён"):
        l.request("POST", "/api/runs", {"task_id": "x"})
    for method, path, body in (("POST", "/api/runs", {"task_id": "TASK-1", "agent": "claude"}), ("PUT", "/api/hub/dispatcher", {"enabled": True})):
        raw = json.dumps(body).encode()
        ts, nonce = str(int(time.time())), secrets.token_hex(16)
        c = http.client.HTTPConnection("127.0.0.1", lab["port"], timeout=10)
        c.request(method, path, body=raw, headers={
            "Content-Type": "application/json", "Host": f"127.0.0.1:{lab['port']}", "X-Synapse-User": l.USER, "X-Synapse-Role": l.ROLE,
            "X-Synapse-Channel": l.CHANNEL, "X-Synapse-Ts": ts, "X-Synapse-Nonce": nonce,
            "X-Synapse-Sig": synapse.signature(KEY.encode(), method, path, ts, nonce, l.USER, l.ROLE, l.CHANNEL, raw)})
        r = c.getresponse()
        r.read()
        c.close()
        assert r.status == 403, (method, path, r.status)


def test_answer_of_takes_last_non_hub_comment():
    base = "Задача Sky\n\n## Задача\n\n[2026-01-01T00:00:00 user] цитата внутри задачи"
    notes = (base + "\n\n[2026-10-01T10:00:00 claude] беру"
             "\n\n[2026-10-01T10:05:00 claude] Ответ.\n\nВторой абзац."
             "\n\n[2026-10-01T10:06:00 hub:sky] Sky: ответ принят хабом.")
    assert sky.Lab.answer_of(notes, base) == "Ответ.\n\nВторой абзац."
    assert sky.Lab.answer_of(base, base) == ""
    run = notes.replace("[2026-10-01T10:06:00 hub:sky] Sky: ответ принят хабом.",
                        "[2026-10-01T10:06:00 claude] [R-9 · работа · ok, код 0 · 60 с]\nитог")
    assert sky.Lab.answer_of(run, base) == "Ответ.\n\nВторой абзац.", "итог запуска диспетчера — не ответ"
