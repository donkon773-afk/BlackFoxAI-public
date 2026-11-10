"""Bastion Э0b, step-up (ADR L7): опасный запуск человеком требует повторного пароля супер-админа за последние 5 минут.

Без него — 403 {"error": "stepup_required", "stepup": true} (не 401: вкладки со старым app.js на любой 401 стирали токен —
петля входа, ревью C7); пароль — POST /api/auth/stepup; неверный пароль — 403 (не 401: интерфейс не должен терять сессию);
admin повторным паролем ничего не получает; выход гасит отметку; остаток отметки — в /api/state you.stepup_left_s (C8).
"""
import time

import pytest

from _bastion import SUPER_PW, FakeNode, add_agent_node, audit, start_hub
from conftest import ADMIN_PW
from security_store import SecurityStore


@pytest.fixture(scope="module")
def env(tmp_path_factory):
    hub = start_hub(tmp_path_factory, "stepuphub")
    fake = FakeNode()
    try:
        hub["node"] = add_agent_node(hub["super"], fake, "stepup node", exec_enabled=True)
        hub["fake"] = fake
        yield hub
    finally:
        fake.close()
        hub["proc"].kill()


def test_danger_route_without_stepup_is_403(env):
    st, r = env["super_raw"].call("/api/terminal/exec", {"node_key": env["node"], "command": "Write-Output x"})
    assert st == 403 and r["error"] == "stepup_required" and r["stepup"] is True and r["message"], r
    assert not r.get("auth_required")                       # не похоже на потерянную сессию
    assert "terminal" not in str(env["fake"].calls)


def test_wrong_password_is_403_not_401(env):
    st, r = env["super_raw"].call("/api/auth/stepup", {"password": "wrong-password"})
    assert st == 403, r
    assert any(e["event"] == "stepup_failed" for e in audit(env))


def test_stepup_unlocks_danger_routes_for_this_session_only(env):
    raw = env["super_raw"]
    st, r = raw.call("/api/auth/stepup", {"password": SUPER_PW})
    assert st == 200 and r["stepup"] is True and r["expires_in_s"] == 300, r
    before = len(env["fake"].calls)
    st, r = raw.call("/api/terminal/exec", {"node_key": env["node"], "command": "Write-Output stepup-ok"})
    assert st == 200, r
    for _ in range(50):
        if len(env["fake"].calls) > before:
            break
        time.sleep(0.1)
    assert env["fake"].calls[-1] == ("shell", {"shell": "powershell", "command": "Write-Output stepup-ok", "timeout": 120})
    # другая сессия того же супер-админа отметки не получила
    other = env["login"](SUPER_PW, "super_admin", "sup-other", keep_pw=False)
    st, r = other.call("/api/tools/exec", {"node_key": env["node"], "command": "Write-Output x"})
    assert st == 403 and r["error"] == "stepup_required", r


def test_admin_password_does_not_stepup(env):
    adm = env["login"](ADMIN_PW, "admin", "adm-stepup", keep_pw=False)
    st, r = adm.call("/api/auth/stepup", {"password": ADMIN_PW})
    assert st == 403, r
    st, r = adm.call("/api/auth/stepup", {"password": SUPER_PW})
    assert st == 403, r                                     # роль admin не повышается даже верным паролем супер-админа


def test_state_shows_stepup_left_to_super_admin_only(env):
    """C8: кнопке «🔐 Подтвердить пароль» — остаток повторного пароля в /api/state (you), только супер-админу."""
    s = env["login"](SUPER_PW, "super_admin", "sup-left", keep_pw=False)
    you = s.call("/api/state")[1]["you"]
    assert you["stepup_left_s"] == 0 and you["stepup_until"] == "", you
    st, r = s.call("/api/auth/stepup", {"password": SUPER_PW})
    assert st == 200 and 295 <= r["stepup_left_s"] <= 300 and r["stepup_until"], r
    you = s.call("/api/state")[1]["you"]
    assert 290 <= you["stepup_left_s"] <= 300 and you["stepup_until"] == r["stepup_until"], you
    for who in ("admin", "user"):
        assert "stepup_left_s" not in env[who].call("/api/state")[1]["you"], who


def test_stepup_needs_session(env):
    st, r = env["anon"].call("/api/auth/stepup", {"password": SUPER_PW})
    assert st == 401, r


def test_logout_drops_stepup(env):
    s = env["login"](SUPER_PW, "super_admin", "sup-logout", keep_pw=False)
    assert s.call("/api/auth/stepup", {"password": SUPER_PW})[0] == 200
    assert s.call("/api/auth/logout", {})[0] == 200
    st, r = s.call("/api/tools/exec", {"node_key": env["node"], "command": "Write-Output x"})
    assert st == 401 and r.get("auth_required"), r          # сессии нет — нет и повторного пароля


def test_stepup_expires(tmp_path):
    store = SecurityStore(tmp_path)
    tok = store.create_session("super_admin", "127.0.0.1", hours=1)
    assert not store.stepup_ok(tok)
    assert store.set_stepup(tok, 1)
    assert store.stepup_ok(tok)
    time.sleep(1.2)
    assert not store.stepup_ok(tok)
    assert not store.set_stepup("no-such-token", 300)
    store.revoke(tok)
    assert not store.stepup_ok(tok)


def test_auth_off_needs_no_stepup_but_only_host_is_super(tmp_path_factory):
    """Вход выключен: паролей нет, повторно спрашивать нечего — опасное доступно машине хаба (как раньше), прочим нет."""
    hub = start_hub(tmp_path_factory, "stepup_off", setup=False)
    fake = FakeNode()
    try:
        host = hub["anon"]
        st, r = host.call("/api/node/add", {"name": "off node", "endpoint": fake.url, "model": "m", "agent_url": fake.url})
        assert st == 200, r
        key = r["key"]
        assert host.call("/api/node/update", {"node_key": key, "exec_enabled": True})[0] == 200
        st, r = host.call("/api/tools/exec", {"node_key": key, "command": "Write-Output off"})
        assert st == 200 and r["result"]["ok"], r
        # тот же адрес, но чужое имя в Host (DNS-rebinding) — не машина хаба; с Э1 такой запрос отвергают ворота Host (421)
        st, r = host.call("/api/tools/exec", {"node_key": key, "command": "Write-Output off"}, headers={"Host": "evil.example:%d" % hub["port"]})
        assert st == 421, r
        assert fake.actions().count("shell") == 1
    finally:
        fake.close()
        hub["proc"].kill()


def test_stepup_denied_execute_leaves_no_empty_chat(env):
    """Ревью Э0: 403 stepup_required на /api/execute с «Агентом ПК» или Dev Mode — до создания чата, сирот нет."""
    who = env["login"](SUPER_PW, "super_admin", "orphan-check", keep_pw=False)
    before = len(who.call("/api/threads")[1]["threads"])
    for extra in ({"tools": True}, {"devmode": True, "gui_node": env["node"]}):
        st, r = who.call("/api/execute", dict(extra, prompt="сделай", mode="single", target_node=env["node"]))
        assert st == 403 and r["error"] == "stepup_required", r
    assert len(who.call("/api/threads")[1]["threads"]) == before
