"""Bastion Э1 (ADR §6.1): окно перехода login_enforce_at на хабе, где вход ещё выключен.
Хаб ставит security.web.login_enforce_at = первый запуск + 7 суток и показывает всем баннер; в эти дни роль по адресу
для не-loopback — только user (ни одного опасного маршрута), владелец входит паролем и делает опасное со step-up;
по истечении срока вход включается сам (если пароль супер-админа задан, иначе — первичная настройка);
«Включить вход сейчас» — супер-админ. Хаб с включённым входом баннера не показывает и срока не ставит."""
import json
import time
from datetime import datetime

import pytest

from _e1 import http, remote_base, seed_passwords, spawn, write_config

SUPER = "EnforceSuper-1"


def cfg(data):
    return json.loads((data / "config.json").read_text(encoding="utf-8"))["settings"]["security"]


@pytest.fixture()
def window(tmp_path):
    write_config(tmp_path, {"enabled": False})
    seed_passwords(tmp_path, super_admin=SUPER)
    h = spawn(tmp_path)
    yield h
    h["proc"].kill()


def test_window_scheduled_and_banner_shown(window):
    at = cfg(window["data"])["web"]["login_enforce_at"]
    left = datetime.fromisoformat(at).timestamp() - time.time()
    assert 7 * 86400 - 120 < left <= 7 * 86400, at
    assert cfg(window["data"])["enabled"] is False
    for base in (window["base"], remote_base(window)):
        st, s, _ = http(base, "/api/state")
        assert st == 200 and s["login_enforce"]["days"] == 7 and s["login_enforce"]["setup_required"] is False, s.get("login_enforce")


def test_non_loopback_ip_role_is_user_only(window):
    remote = remote_base(window)
    st, s, _ = http(remote, "/api/state")
    assert s["you"]["role"] == "user" and not s["you"]["is_admin"]
    assert http(remote, "/api/terminal/exec", {"command": "whoami"})[0] == 403
    assert http(remote, "/api/settings", {"llm": {"max_tokens": 5}})[0] == 403
    assert http(remote, "/api/security/install_token", {"action": "issue"})[0] == 403
    st, r, _ = http(remote, "/api/threads/create", {"title": "чат без входа"})
    assert st == 200, r                                        # чаты без входа остаются
    # loopback машины хаба — как раньше, супер-админ без входа
    st, s, _ = http(window["base"], "/api/state")
    assert s["you"]["role"] == "super_admin"


def test_owner_logs_in_during_window_and_needs_stepup(window):
    remote = remote_base(window)
    st, r, _ = http(remote, "/api/auth/login", {"password": SUPER})
    assert st == 200 and r["role"] == "super_admin", r
    hdr = {"X-BF-Auth": r["token"]}
    st, s, _ = http(remote, "/api/state", headers=hdr)
    assert s["you"]["role"] == "super_admin" and s["you"]["auth_enabled"] is True and s["you"]["csrf"] == r["csrf"]
    st, body, _ = http(remote, "/api/security/install_token", {"action": "issue"}, hdr)
    assert st == 403 and body["error"] == "stepup_required", body
    assert http(remote, "/api/auth/stepup", {"password": SUPER}, hdr)[0] == 200
    st, body, _ = http(remote, "/api/security/install_token", {"action": "issue"}, hdr)
    assert st == 200 and body.get("token"), body


def test_login_cannot_be_switched_off(window):
    for path, body in (("/api/security/update", {"enabled": False}), ("/api/settings", {"security": {"enabled": False}})):
        st, r, _ = http(window["base"], path, body)
        assert st == 400 and "выключить нельзя" in r["error"], (path, r)


def test_enable_now_button(window):
    remote = remote_base(window)
    assert http(remote, "/api/security/enforce_login", {})[0] == 403          # user по адресу — не может
    st, r, _ = http(window["base"], "/api/security/enforce_login", {})
    assert st == 200 and r["enabled"] is True and r["login_required"] is True, r
    assert cfg(window["data"])["enabled"] is True
    assert http(window["base"], "/api/state")[0] == 401                         # роли по адресу больше нет
    assert http(remote, "/api/state")[0] == 401
    st, r, _ = http(window["base"], "/api/auth/login", {"password": SUPER})
    st, s, _ = http(window["base"], "/api/state", headers={"X-BF-Auth": r["token"]})
    assert st == 200 and s["login_enforce"] is None


def test_expired_window_enables_login_on_start(tmp_path):
    past = datetime.fromtimestamp(time.time() - 60).isoformat(timespec="seconds")
    write_config(tmp_path, {"enabled": False, "web": {"login_enforce_at": past}})
    seed_passwords(tmp_path, super_admin=SUPER)
    h = spawn(tmp_path)
    try:
        assert cfg(tmp_path)["enabled"] is True
        assert http(h["base"], "/api/state")[0] == 401
        assert "login_enforced" in (tmp_path / "security.log").read_text(encoding="utf-8")
    finally:
        h["proc"].kill()


def test_enforce_at_not_settable_via_settings(window):
    """Срок ставит только сам хаб: через /api/settings его не отодвинуть и не приблизить (даже со step-up)."""
    remote = remote_base(window)
    st, r, _ = http(remote, "/api/auth/login", {"password": SUPER})
    hdr = {"X-BF-Auth": r["token"]}
    assert http(remote, "/api/auth/stepup", {"password": SUPER}, hdr)[0] == 200
    past = datetime.fromtimestamp(time.time() - 5).isoformat(timespec="seconds")
    st, body, _ = http(remote, "/api/settings", {"security": {"web": {"login_enforce_at": past}}}, hdr)
    assert st == 400, body


def test_window_expiring_while_running(tmp_path, monkeypatch):
    """Срок истёк, пока хаб работает: вход включается на ближайшем запросе к API, без перезапуска (функция хаба в процессе)."""
    import importlib.util
    from conftest import ROOT
    monkeypatch.setenv("BLACKFOX_DATA", str(tmp_path))
    write_config(tmp_path, {"enabled": False})
    seed_passwords(tmp_path, super_admin=SUPER)
    spec = importlib.util.spec_from_file_location("enforce_hub_mod", ROOT / "hub_server.py")
    hs = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(hs)
    hs.ensure_login_enforce()
    assert hs.login_enforce_info()["days"] == 7 and not hs.sec().get("enabled")
    hs.config.settings["security"]["web"]["login_enforce_at"] = datetime.fromtimestamp(time.time() - 1).isoformat(timespec="seconds")
    assert hs.login_enforce_info()["days"] == 0
    hs.ensure_login_enforce()
    assert hs.sec().get("enabled") is True and hs.login_enforce_info() is None
    assert cfg(tmp_path)["enabled"] is True


def test_expired_without_super_password_goes_to_setup(tmp_path):
    past = datetime.fromtimestamp(time.time() - 60).isoformat(timespec="seconds")
    write_config(tmp_path, {"enabled": False, "web": {"login_enforce_at": past}})
    h = spawn(tmp_path)
    try:
        assert cfg(tmp_path)["enabled"] is False                 # пароля владельца нет — вход не включить
        st, r, _ = http(remote_base(h), "/api/state")
        assert st == 503 and r["error"] == "setup_required"
        st, s, _ = http(h["base"], "/api/state")
        assert st == 200 and s["login_enforce"]["setup_required"] is True
    finally:
        h["proc"].kill()


def test_hub_with_login_on_has_no_window(tmp_path):
    write_config(tmp_path, {"enabled": True})
    seed_passwords(tmp_path, super_admin=SUPER)
    h = spawn(tmp_path)
    try:
        assert not (cfg(tmp_path).get("web") or {}).get("login_enforce_at")
        st, r, _ = http(h["base"], "/api/auth/login", {"password": SUPER})
        st, s, _ = http(h["base"], "/api/state", headers={"X-BF-Auth": r["token"]})
        assert st == 200 and s["login_enforce"] is None
    finally:
        h["proc"].kill()
