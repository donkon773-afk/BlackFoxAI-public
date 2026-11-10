"""Bastion Э1 (ADR L6, §6.1): первичная настройка.
Пароля владельца (super_admin) нет — хаб печатает в консоль/лог код BFS-XXXX-XXXX (в security.log — только факт выдачи
и code_id), удалённым отвечает 503 setup_required на всё API, кроме статуса входа, а с loopback по коду задаётся пароль
супер-админа. Роль по адресу при включённом входе не выдаётся. Есть пароль admin, нет super_admin — admin остаётся admin."""
import re

import pytest

from _e1 import code_of, http, remote_base, seed_passwords, spawn, write_config

SUPER = "FirstRunSuper-1"
ADMIN = "FirstRunAdmin-1"


@pytest.fixture()
def fresh(tmp_path):
    write_config(tmp_path)
    h = spawn(tmp_path)
    yield h
    h["proc"].kill()


def test_code_printed_to_console_not_to_security_log(fresh):
    code = code_of(fresh)
    assert re.fullmatch(r"BFS-[A-Z2-9]{4}-[A-Z2-9]{4}", code), code
    sec_log = (fresh["data"] / "security.log").read_text(encoding="utf-8")
    assert code not in sec_log and "setup_code_issued" in sec_log


def test_remote_gets_503_until_setup(fresh):
    remote = remote_base(fresh)
    for path, body in (("/api/state", None), ("/api/threads/create", {"title": "x"}), ("/api/terminal/exec", {"command": "dir"}),
                       ("/api/settings", {"llm": {"max_tokens": 1}}), ("/api/auth/login", {"password": "x"}),
                       ("/api/auth/setup", {"code": code_of(fresh), "password": SUPER})):
        st, r, _ = http(remote, path, body)
        assert st == 503 and r["error"] == "setup_required", (path, st, r)
    st, r, _ = http(remote, "/api/auth/status")
    assert st == 200 and r["needs_setup"] and not r["can_setup"], r
    st, r, _ = http(remote, "/api/auth/status", {})
    assert st == 200 and r["needs_setup"] and not r["can_setup"], r
    # пароль удалённо не задан
    st, r, _ = http(fresh["base"], "/api/auth/status", {})
    assert r["needs_setup"] and r["can_setup"]


def test_loopback_setup_needs_valid_code(fresh):
    base = fresh["base"]
    st, r, _ = http(base, "/api/auth/setup", {"password": SUPER})
    assert st == 403 and r.get("setup_code"), r
    st, r, _ = http(base, "/api/auth/setup", {"code": "BFS-AAAA-BBBB", "password": SUPER})
    assert st == 403 and r.get("setup_code"), r
    st, r, _ = http(base, "/api/auth/setup", {"code": code_of(fresh).lower().replace("-", ""), "password": "short"})
    assert st == 400, r                                   # код в любом регистре и без дефисов, но пароль короткий
    st, r, _ = http(base, "/api/auth/setup", {"code": code_of(fresh), "password": SUPER, "user_password": "UserPw1"})
    assert st == 200 and r["role"] == "super_admin" and r["token"] and r["csrf"], r
    token = r["token"]
    st, r, _ = http(base, "/api/auth/setup", {"code": code_of(fresh), "password": "Another-pass-1"})
    assert st == 409, r                                   # код одноразовый: пароль владельца уже задан
    st, s, _ = http(base, "/api/state", headers={"X-BF-Auth": token})
    assert st == 200 and s["you"]["role"] == "super_admin" and s["settings"]["security"]["enabled"] is True
    # вход включён: роли по адресу больше нет — даже у loopback без сессии
    assert http(base, "/api/state")[0] == 401
    st, r, _ = http(base, "/api/auth/status", {})
    assert r["enabled"] and not r["needs_setup"] and not r["authenticated"]
    # удалённые после настройки — обычный вход (401 без сессии, а не 503)
    assert http(remote_base(fresh), "/api/state")[0] == 401
    st, r, _ = http(remote_base(fresh), "/api/auth/login", {"password": SUPER})
    assert st == 200 and r["role"] == "super_admin", r
    sec_log = (fresh["data"] / "security.log").read_text(encoding="utf-8")
    assert "setup_complete" in sec_log and SUPER not in sec_log


def test_loopback_has_ip_role_only_before_setup(fresh):
    """ADR L6: роль по адресу — только loopback и только пока хаб ждёт настройки (вход ещё не включён)."""
    st, s, _ = http(fresh["base"], "/api/state")
    assert st == 200 and s["you"]["role"] == "super_admin"


def test_admin_without_super_stays_admin_until_setup(tmp_path):
    """§6.1: на хабе с паролем admin и без пароля super_admin admin не повышается, хаб печатает код настройки."""
    write_config(tmp_path, {"enabled": True})
    seed_passwords(tmp_path, admin=ADMIN)
    h = spawn(tmp_path)
    try:
        assert code_of(h), "хаб без пароля владельца печатает код настройки"
        st, r, _ = http(h["base"], "/api/auth/login", {"password": ADMIN})
        assert st == 200 and r["role"] == "admin", r
        hdr = {"X-BF-Auth": r["token"]}
        st, s, _ = http(h["base"], "/api/state", headers=hdr)
        assert s["you"]["role"] == "admin" and not s["you"]["is_super_admin"]
        assert http(h["base"], "/api/terminal/exec", {"command": "whoami"}, hdr)[0] == 403
        assert http(h["base"], "/api/auth/stepup", {"password": ADMIN}, hdr)[0] == 403
        st, r, _ = http(h["base"], "/api/auth/login", {"password": ADMIN, "role": "super_admin"})
        assert st == 401, r
        assert http(remote_base(h), "/api/state", headers=hdr)[0] == 503       # удалённо — настройка не завершена
        # владелец задаёт свой пароль с loopback по коду; пароль admin остаётся паролем admin
        st, r, _ = http(h["base"], "/api/auth/setup", {"code": code_of(h), "password": SUPER})
        assert st == 200 and r["role"] == "super_admin", r
        st, r, _ = http(h["base"], "/api/auth/login", {"password": ADMIN})
        assert st == 200 and r["role"] == "admin", r
    finally:
        h["proc"].kill()


def test_super_admin_password_cannot_be_removed(tmp_path):
    """Пустой новый пароль супер-админа не «убирает» его: иначе хаб ушёл бы в первичную настройку и всем удалённым
    ответил 503. Смена на непустой пароль — работает (возможность сохранена)."""
    write_config(tmp_path, {"enabled": True})
    seed_passwords(tmp_path, super_admin=SUPER, admin=ADMIN)
    h = spawn(tmp_path)
    try:
        st, r, _ = http(h["base"], "/api/auth/login", {"password": SUPER})
        hdr = {"X-BF-Auth": r["token"]}
        assert http(h["base"], "/api/auth/stepup", {"password": SUPER}, hdr)[0] == 200
        for empty in ("", "   "):
            st, r, _ = http(h["base"], "/api/auth/password", {"which": "super_admin", "new_password": empty, "current_password": SUPER}, hdr)
            assert st == 400 and "нельзя убрать" in r["error"], r
        st, r, _ = http(h["base"], "/api/auth/status")
        assert not r["needs_setup"] and r["super_admin_password_set"], r
        st, r, _ = http(h["base"], "/api/auth/password", {"which": "super_admin", "new_password": SUPER + "x", "current_password": SUPER}, hdr)
        assert st == 200 and r["set"], r
        st, r, _ = http(h["base"], "/api/auth/login", {"password": SUPER + "x"})
        assert st == 200 and r["role"] == "super_admin", r
    finally:
        h["proc"].kill()
