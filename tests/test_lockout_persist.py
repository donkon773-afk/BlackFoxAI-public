"""Bastion Э1 (ADR L6): блокировка перебора на диске (data/lockout.json) с раздельными счётчиками login / stepup / enroll,
проверка параметров lockout_fails 3..20, lockout_minutes, session_hours 1..720 при записи настроек. В блокировке пароль
и коды не проверяются вовсе: верный и неверный получают один и тот же 429 (ни перебора, ни оракула верного пароля)."""
import json

import pytest

from _e1 import http, seed_passwords, spawn, write_config
from security_store import SecurityStore

SUPER = "LockSuper-123"
USER = "LockUser1"


def test_lockout_survives_restart_and_kinds_are_separate(tmp_path):
    st = SecurityStore(tmp_path)
    for _ in range(2):
        assert not st.note_fail("10.0.0.5", 3, 15, "login")
    assert st.note_fail("10.0.0.5", 3, 15, "login")
    assert st.locked_for("10.0.0.5", 3, 15, "login") > 800
    assert st.locked_for("10.0.0.5", 3, 15, "stepup") == 0 and st.locked_for("10.0.0.5", 3, 15, "enroll") == 0
    st.note_fail("10.0.0.6", 3, 15, "enroll")
    disk = json.loads((tmp_path / "lockout.json").read_text(encoding="utf-8"))
    assert "10.0.0.5" in disk["login"] and "10.0.0.6" in disk["enroll"]
    again = SecurityStore(tmp_path)                       # «перезапуск хаба»
    assert again.locked_for("10.0.0.5", 3, 15, "login") > 800
    assert again.fails["enroll"]["10.0.0.6"]["n"] == 1
    again.note_success("10.0.0.6", "enroll")
    assert "10.0.0.6" not in json.loads((tmp_path / "lockout.json").read_text(encoding="utf-8"))["enroll"]


def test_broken_lockout_file_is_ignored(tmp_path):
    (tmp_path / "lockout.json").write_text("{broken", encoding="utf-8")
    assert SecurityStore(tmp_path).locked_for("1.2.3.4", 3, 15) == 0
    (tmp_path / "lockout.json").write_text(json.dumps({"login": {"1.2.3.4": "x"}, "stepup": []}), encoding="utf-8")
    assert SecurityStore(tmp_path).locked_for("1.2.3.4", 3, 15) == 0


@pytest.fixture()
def hub(tmp_path):
    write_config(tmp_path, {"enabled": True, "lockout_fails": 3, "lockout_minutes": 15})
    seed_passwords(tmp_path, super_admin=SUPER, user=USER)
    h = spawn(tmp_path)
    yield h
    h["proc"].kill()


def test_locked_answer_does_not_depend_on_password_and_restart_keeps_lock(hub):
    base = hub["base"]
    for _ in range(3):
        assert http(base, "/api/auth/login", {"password": "wrong-1", "role": "user"})[0] == 401
    # заблокирован: верный и неверный пароль (любая роль) — один и тот же 429 без сессии, пароль не проверяется
    wrong = http(base, "/api/auth/login", {"password": "wrong-2", "role": "user"})[:2]
    assert wrong[0] == 429, wrong
    for body in ({"password": USER, "role": "user"}, {"password": SUPER, "role": "super_admin"}, {"password": SUPER}):
        got = http(base, "/api/auth/login", body)[:2]
        assert got == wrong and "token" not in got[1], (body, got)
    # перезапуск копии на том же data/ — блокировка на месте
    hub["proc"].kill()
    h2 = spawn(hub["data"])
    try:
        st, r, _ = http(h2["base"], "/api/auth/login", {"password": USER, "role": "user"})
        assert st == 429 and "token" not in r, r
    finally:
        h2["proc"].kill()


def test_stepup_and_enroll_counters_do_not_lock_login(hub):
    base = hub["base"]
    st, r, _ = http(base, "/api/auth/login", {"password": SUPER})
    hdr = {"X-BF-Auth": r["token"]}
    assert http(base, "/api/auth/stepup", {"password": SUPER}, hdr)[0] == 200
    st, pc, _ = http(base, "/api/security/pair_code", {"minutes": 10}, hdr)     # действующий парный код — для проверки ниже
    assert st == 200 and pc.get("code"), pc
    hdr = {"X-BF-Auth": http(base, "/api/auth/login", {"password": SUPER})[1]["token"]}   # новая сессия без step-up
    wrong = [http(base, "/api/auth/stepup", {"password": "nope"}, hdr)[:2] for _ in range(3)]
    assert all(w == wrong[0] for w in wrong) and wrong[0][0] == 403, wrong
    # блокировка step-up: из украденной сессии перебор не идёт — верный и неверный получают один 429, step-up не включается
    locked = http(base, "/api/auth/stepup", {"password": "nope"}, hdr)[:2]
    assert locked[0] == 429, locked
    assert http(base, "/api/auth/stepup", {"password": SUPER}, hdr)[:2] == locked
    assert http(base, "/api/state", None, hdr)[1]["you"].get("stepup_left_s") == 0
    # перебор парных кодов: свой счётчик enroll; в блокировке код не проверяется и не гасится — 429 и для действующего
    for _ in range(3):
        st, body, _ = http(base, "/api/node/pair", {"code": "AAAA-BBBB", "hostname": "x", "agent_port": 1})
        assert st == 403 and "парный код" in body["error"], body
    bad = http(base, "/api/node/pair", {"code": "AAAA-BBBB", "hostname": "x", "agent_port": 1})[:2]
    good = http(base, "/api/node/pair", {"code": pc["code"], "hostname": "x", "agent_port": 1})[:2]
    assert bad[0] == 429 and good == bad, (bad, good)
    assert any(c.get("code") == pc["code"] for c in http(base, "/api/security/pair_code", {"action": "list"}, hdr)[1]["codes"])
    # вход по паролю с того же адреса не заблокирован
    st, r, _ = http(base, "/api/auth/login", {"password": USER, "role": "user"})
    assert st == 200, r
    disk = json.loads((hub["data"] / "lockout.json").read_text(encoding="utf-8"))
    assert disk["stepup"] and disk["enroll"] and not disk["login"]


def test_lockout_params_validated(hub):
    base = hub["base"]
    st, r, _ = http(base, "/api/auth/login", {"password": SUPER})
    hdr = {"X-BF-Auth": r["token"]}
    assert http(base, "/api/auth/stepup", {"password": SUPER}, hdr)[0] == 200
    for bad in ({"lockout_fails": 2}, {"lockout_fails": 21}, {"lockout_fails": True}, {"lockout_minutes": 0},
                {"lockout_minutes": 100000}, {"session_hours": 0}, {"session_hours": 721}, {"session_hours": "24"}):
        for path, body in (("/api/security/update", bad), ("/api/settings", {"security": bad})):
            st, r, _ = http(base, path, body, hdr)
            assert st == 400, (path, bad, r)
    st, r, _ = http(base, "/api/security/update", {"lockout_fails": 20, "lockout_minutes": 30, "session_hours": 720}, hdr)
    assert st == 200 and r["settings"]["security"]["lockout_fails"] == 20, r
