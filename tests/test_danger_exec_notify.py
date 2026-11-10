"""Bastion Э0b, часть 2 (ADR L9): событие danger_exec о каждом опасном исполнении и тост супер-админу.

Каждое опасное действие (shell, GUI, своя команда, Терминал, Инструменты, план «Агента ПК») пишет в журнал безопасности
danger_exec: канал и вид инициатора, роль, узел, действие, sha256[:12] и длина команды — без текста команды; итог.
SAFE событий не даёт. Тост — только супер-админу и только при security.notify.danger_toast; одинаковые за 30 с
склеиваются в один со счётчиком; старые события при открытии страницы не всплывают.
"""
import hashlib
import time

import pytest

from _bastion import SUPER_PW, FakeNode, add_agent_node, audit, start_hub

SECRET_CMD = "Write-Output SECRET-MARKER-7741"
SECRET_TEXT = "пароль-в-поле-ввода-9912"


@pytest.fixture(scope="module")
def env(tmp_path_factory):
    hub = start_hub(tmp_path_factory, "danger_notify_hub")
    fake = FakeNode()
    try:
        hub["fake"] = fake
        hub["node"] = add_agent_node(hub["super"], fake, "dn node", exec_enabled=True, gui_enabled=True, vision=True)
        yield hub
    finally:
        fake.close()
        hub["proc"].kill()


def wait_for(cond, timeout=30):
    t0 = time.time()
    while time.time() - t0 < timeout:
        v = cond()
        if v:
            return v
        time.sleep(0.15)
    raise AssertionError("не дождались")


def sha12(s):
    return hashlib.sha256(s.encode("utf-8")).hexdigest()[:12]


def danger_events(env):
    return [e for e in audit(env, 600) if e["event"] == "danger_exec"]


def state_danger(client, after=None):
    st, r = client.call("/api/state" + ("" if after is None else "?danger_after=%d" % after))
    assert st == 200, r
    return r.get("danger")


def test_every_danger_action_is_logged_without_command_text(env):
    sup, node = env["super"], env["node"]
    assert sup.call("/api/admin/whitelist", {"custom": [{"name": "dn_cmd", "description": "своя", "command": SECRET_CMD}]})[0] == 200
    calls = [("/api/admin/exec", {"node_key": node, "action": "shell", "args": {"command": SECRET_CMD}}),
             ("/api/admin/exec", {"node_key": node, "action": "gui_type", "args": {"text": SECRET_TEXT}}),
             ("/api/admin/exec", {"node_key": node, "action": "custom:dn_cmd"}),
             ("/api/tools/exec", {"node_key": node, "command": SECRET_CMD}),
             ("/api/terminal/exec", {"node_key": node, "command": SECRET_CMD})]
    for path, body in calls:
        st, r = sup.call(path, body)
        assert st == 200, (path, r)
    wait_for(lambda: sum(1 for e in danger_events(env) if "channel=terminal" in e["detail"]))
    evs = danger_events(env)
    blob = repr(evs)
    assert "SECRET-MARKER" not in blob and SECRET_TEXT not in blob                    # текста команды нет нигде
    for ch in ("admin_exec", "tools_exec", "terminal"):
        e = next(e for e in evs if "channel=%s " % ch in e["detail"])
        assert "node=%s" % node in e["detail"] and "result=ok" in e["detail"] and "kind=человек" in e["detail"], e
        assert e["role"] == "super_admin", e
    assert any("sha=%s" % sha12(SECRET_CMD) in e["detail"] and "len=%d" % len(SECRET_CMD) in e["detail"] for e in evs)
    assert any("action=gui_type" in e["detail"] and "sha=%s" % sha12(SECRET_TEXT) in e["detail"] for e in evs)
    # безопасное действие события не даёт
    n = len(danger_events(env))
    assert sup.call("/api/admin/exec", {"node_key": node, "action": "disk_usage"})[0] == 200
    assert len(danger_events(env)) == n


def test_plan_and_refusals_are_logged(env):
    sup, fake, node = env["super"], env["fake"], env["node"]
    assert sup.call("/api/settings", {"tools": {"approve": "auto"}})[0] == 200
    try:
        fake.replies[:] = ["```run:powershell@%s\nWrite-Output plan-step\n```" % node, "Готово."]
        st, r = sup.call("/api/threads/create", {"title": "dn plan"})
        st, r = sup.call("/api/execute", {"thread_id": r["thread"]["id"], "prompt": "сделай", "mode": "single", "target_node": node, "tools": True})
        assert st == 200, r
        e = wait_for(lambda: next((e for e in danger_events(env) if "channel=agent_pc" in e["detail"]), None))
        assert "kind=план" in e["detail"] and "task=" in e["detail"] and "plan-step" not in e["detail"], e
    finally:
        sup.call("/api/settings", {"tools": {"approve": "confirm"}})
    # отказ тоже виден: попытка во время kill-switch
    assert env["super_raw"].call("/api/security/halt", {})[0] == 200
    try:
        assert sup.call("/api/tools/exec", {"node_key": node, "command": SECRET_CMD})[0] == 423
        assert any("kill-switch" in e["detail"] and "result=отказ 423" in e["detail"] for e in danger_events(env))
    finally:
        assert sup.call("/api/security/resume", {})[0] == 200


def test_toast_only_for_super_admin_with_setting_and_grouped(env):
    sup, node = env["super"], env["node"]
    other = env["login"](SUPER_PW, "super_admin", "dn-toast")          # свой участник: группа не смешивается с прошлыми тестами
    # умолчание — тосты выключены (ADR §2.11, ревью Э0): событие в журнал пишется, тоста нет
    st, r = sup.call("/api/settings")
    assert r["settings"]["security"]["notify"]["danger_toast"] is False, r["settings"]["security"].get("notify")
    assert state_danger(sup) is None
    assert sup.call("/api/settings", {"security": {"notify": {"danger_toast": True}}})[0] == 200
    cur = state_danger(sup)
    assert cur is not None and cur["items"] == []                    # первый опрос — только курсор, старое не всплывает
    for _ in range(3):
        assert other.call("/api/admin/exec", {"node_key": node, "action": "shell", "args": {"command": SECRET_CMD}})[0] == 200
    d = state_danger(sup, cur["cursor"])
    items = [i for i in d["items"] if i["action"] == "shell" and i["channel"] == "admin_exec" and i["who"] == "dn-toast"]
    assert len(items) == 1 and items[0]["count"] == 3, d                # одинаковые за 30 с — один тост со счётчиком
    it = items[0]
    assert it["node"] == node and it["kind"] == "человек" and it["sha"] == sha12(SECRET_CMD) and "SECRET" not in repr(d), it
    assert not any(k.startswith("_") for k in it)
    assert state_danger(sup, d["cursor"])["items"] == []                # курсор: уже показанное не повторяется
    assert state_danger(env["admin"], 0) is None and state_danger(env["user"], 0) is None   # тост — только супер-админу
    # настройка выключена — тостов нет, событие в журнале остаётся
    assert sup.call("/api/settings", {"security": {"notify": {"danger_toast": False}}})[0] == 200
    try:
        n = len(danger_events(env))
        assert sup.call("/api/admin/exec", {"node_key": node, "action": "gui_click", "args": {"x": 1, "y": 2}})[0] == 200
        assert state_danger(sup, 0) is None
        assert len(danger_events(env)) == n + 1
    finally:
        assert sup.call("/api/settings", {"security": {"notify": {"danger_toast": True}}})[0] == 200
    assert state_danger(sup)["items"] == []


def test_grouping_window_and_fingerprint(tmp_path, monkeypatch):
    """Склейка — в окне DANGER_GROUP_S; разные узлы/действия — разные тосты; отпечаток без текста команды."""
    import importlib.util
    from conftest import ROOT
    monkeypatch.setenv("BLACKFOX_DATA", str(tmp_path))
    spec = importlib.util.spec_from_file_location("dn_hub", ROOT / "hub_server.py")
    hs = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(hs)
    start = hs.danger_feed_after(None)["cursor"]
    ctx = {"channel": "terminal", "node": "a", "action": "shell", "who": "Олег", "role": "super_admin", "args": {"command": SECRET_CMD}}
    for _ in range(2):
        hs.danger_event(ctx, "ok")
    hs.danger_event(dict(ctx, node="b"), "ok")
    items = hs.danger_feed_after(start)["items"]
    assert [(i["node"], i["count"]) for i in items] == [("a", 2), ("b", 1)], items
    for x in hs._danger_feed:                                          # прошло больше 30 с
        x["_t"] -= hs.DANGER_GROUP_S + 1
    hs.danger_event(ctx, "ok")
    items = hs.danger_feed_after(start)["items"]
    assert [(i["node"], i["count"]) for i in items] == [("a", 2), ("b", 1), ("a", 1)], items
    assert hs.danger_fingerprint({"command": SECRET_CMD}) == (sha12(SECRET_CMD), len(SECRET_CMD))
    log = (tmp_path / "security.log").read_text(encoding="utf-8")
    assert "danger_exec" in log and "SECRET-MARKER" not in log
