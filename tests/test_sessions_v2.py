"""Bastion Э1 (ADR L6): сессии v2.
На диске — только sha256(токен), старые сессии мигрируются при загрузке (владелец остаётся залогинен); простой
session_idle_h и абсолютный срок session_max_h; cookie bf_s (http) / __Host-bf_s (https) с HttpOnly, SameSite=Strict,
Path=/; изменяющий /api/* только с cookie требует X-BF-CSRF, с X-BF-Auth — нет; повторный пароль — 5 минут; выход гасит."""
import hashlib
import importlib.util
import json
import socket
import ssl
import time

import pytest

from _e1 import cookie_of, http, seed_passwords, spawn, write_config
from conftest import ROOT
from security_store import SecurityStore, token_hash

SUPER = "SessSuper-123"
USER = "SessUser1"


@pytest.fixture(scope="module")
def hub(tmp_path_factory):
    data = tmp_path_factory.mktemp("sess2")
    write_config(data, {"enabled": True})
    seed_passwords(data, super_admin=SUPER, user=USER)
    h = spawn(data)
    yield h
    h["proc"].kill()


def login(hub, pw, cid="c1"):
    st, r, hdrs = http(hub["base"], "/api/auth/login", {"password": pw, "name": cid}, {"X-BF-Client-Id": cid})
    assert st == 200, r
    return r, hdrs


# ---- хэши на диске и миграция ---------------------------------------------------------------------------------
def test_disk_holds_only_hash_and_csrf(hub):
    r, _ = login(hub, SUPER)
    raw = (hub["data"] / "secrets.json").read_text(encoding="utf-8")
    assert r["token"] not in raw, "токен сессии не должен лежать на диске"
    sess = json.loads(raw)["sessions"]
    assert token_hash(r["token"]) in sess and all(len(k) == 64 for k in sess)
    assert sess[token_hash(r["token"])]["csrf"] == r["csrf"] and len(r["csrf"]) >= 16


def test_old_plain_sessions_migrated_on_load(tmp_path):
    now = time.time()
    (tmp_path / "secrets.json").write_text(json.dumps({"passwords": {}, "sessions": {
        # «last» до Э1 на диск почти не писался — давняя отметка не должна выбросить живую сессию как простаивающую
        "plain-token-abc": {"role": "super_admin", "ip": "127.0.0.1", "name": "owner", "created": "2026-09-01T10:00:00",
                            "last": "2026-09-01T10:00:00", "expires": now + 3600, "stepup_until": now + 100}}}),
        encoding="utf-8")
    st = SecurityStore(tmp_path)
    s = st.session("plain-token-abc", touch=False)
    assert s and s["role"] == "super_admin" and s["csrf"], "владелец остаётся залогинен после миграции"
    assert st.stepup_ok("plain-token-abc"), "отметка step-up переносится вместе с сессией"
    raw = (tmp_path / "secrets.json").read_text(encoding="utf-8")
    assert "plain-token-abc" not in raw and hashlib.sha256(b"plain-token-abc").hexdigest() in raw
    assert SecurityStore(tmp_path).session("plain-token-abc", touch=False), "миграция записана на диск"


def test_idle_and_absolute_expiry(tmp_path):
    st = SecurityStore(tmp_path)
    st.limits = lambda: (3600, 7200)                  # простой 1 ч, абсолютный срок 2 ч
    tok = st.create_session("user", "127.0.0.1", hours=100)
    rec = st.data["sessions"][token_hash(tok)]
    assert st.session(tok)
    rec["last_ts"] = time.time() - 3700               # простой больше часа
    assert st.session(tok) is None and token_hash(tok) not in st.data["sessions"]
    tok2 = st.create_session("user", "127.0.0.1", hours=100)
    rec2 = st.data["sessions"][token_hash(tok2)]
    rec2["created_ts"] = time.time() - 7300           # активна, но абсолютный срок вышел
    assert st.session(tok2) is None
    tok3 = st.create_session("user", "127.0.0.1", hours=1)
    st.data["sessions"][token_hash(tok3)]["expires"] = time.time() - 1      # срок, назначенный при входе
    assert st.session(tok3) is None


def test_session_limits_validated(hub):
    r, _ = login(hub, SUPER, "lim")
    hdr = {"X-BF-Auth": r["token"]}
    assert http(hub["base"], "/api/auth/stepup", {"password": SUPER}, hdr)[0] == 200
    for bad in ({"session_idle_h": 0}, {"session_max_h": 721}, {"session_idle_h": "x"}, {"session_idle_h": 200, "session_max_h": 100}):
        st, body, _ = http(hub["base"], "/api/settings", {"security": {"web": bad}}, hdr)
        assert st == 400, (bad, body)
    st, body, _ = http(hub["base"], "/api/settings", {"security": {"web": {"session_idle_h": 6, "session_max_h": 48}}}, hdr)
    assert st == 200 and body["settings"]["security"]["web"]["session_idle_h"] == 6, body
    st, body, _ = http(hub["base"], "/api/security/update", {"web": {"session_idle_h": 12, "session_max_h": 168}}, hdr)
    assert st == 200, body


# ---- cookie -------------------------------------------------------------------------------------------------------
def test_cookie_attributes_http(hub):
    r, hdrs = login(hub, USER, "ck")
    pair, line = cookie_of(hdrs)
    assert pair == "bf_s=" + r["token"], line
    attrs = [a.strip() for a in line.split(";")]
    assert "HttpOnly" in attrs and "SameSite=Strict" in attrs and "Path=/" in attrs
    assert "Secure" not in attrs and not line.startswith("__Host-")
    assert any(a.startswith("Max-Age=") and int(a.split("=")[1]) > 0 for a in attrs)


def test_cookie_attributes_https_unit(tmp_path, monkeypatch):
    """На TLS-соединении — __Host-bf_s с Secure, без Domain (функция хаба на настоящем ssl.SSLSocket)."""
    monkeypatch.setenv("BLACKFOX_DATA", str(tmp_path))
    spec = importlib.util.spec_from_file_location("sess2_hub_mod", ROOT / "hub_server.py")
    hs = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(hs)
    sock = ssl.create_default_context().wrap_socket(socket.socket(), server_hostname="x.invalid", do_handshake_on_connect=False)
    try:
        h = type("H", (), {"connection": sock})()
        line = hs.session_cookie(h, "TOK", 3600)
        attrs = [a.strip() for a in line.split(";")]
        assert line.startswith("__Host-bf_s=TOK;") and {"Secure", "HttpOnly", "SameSite=Strict", "Path=/"} <= set(attrs)
        assert not any(a.lower().startswith("domain") for a in attrs)
        plain = hs.session_cookie(type("H", (), {"connection": socket.socket()})(), "TOK", 3600)
        assert plain.startswith("bf_s=TOK;") and "Secure" not in plain
    finally:
        sock.close()


# ---- CSRF ---------------------------------------------------------------------------------------------------------
def test_csrf_for_cookie_only_requests(hub):
    r, hdrs = login(hub, USER, "csrf")
    cookie = cookie_of(hdrs)[0]
    base = hub["base"]
    # GET только с cookie — сессия узнаётся
    st, s, _ = http(base, "/api/state", headers={"Cookie": cookie})
    assert st == 200 and s["you"]["role"] == "user" and s["you"]["csrf"] == r["csrf"]
    # изменяющий запрос только с cookie и без X-BF-CSRF — 403
    st, body, _ = http(base, "/api/threads/create", {"title": "csrf"}, {"Cookie": cookie})
    assert st == 403 and body["error"] == "csrf_required", body
    st, body, _ = http(base, "/api/threads/create", {"title": "csrf"}, {"Cookie": cookie, "X-BF-CSRF": "wrong"})
    assert st == 403 and body["error"] == "csrf_required", body
    # с верным X-BF-CSRF — проходит
    st, body, _ = http(base, "/api/threads/create", {"title": "csrf"}, {"Cookie": cookie, "X-BF-CSRF": r["csrf"]})
    assert st == 200, body
    # X-BF-Auth без CSRF — проходит (переходный релиз: web/, NeuroLaB, скрипты)
    st, body, _ = http(base, "/api/threads/create", {"title": "hdr"}, {"X-BF-Auth": r["token"]})
    assert st == 200, body
    # вход и статус CSRF не требуют
    assert http(base, "/api/auth/status", {}, {"Cookie": cookie})[0] == 200


def test_logout_revokes_and_clears_cookie(hub):
    r, hdrs = login(hub, USER, "out")
    cookie = cookie_of(hdrs)[0]
    st, body, h2 = http(hub["base"], "/api/auth/logout", {}, {"Cookie": cookie, "X-BF-CSRF": r["csrf"]})
    assert st == 200, body
    assert "Max-Age=0" in cookie_of(h2)[1]
    assert http(hub["base"], "/api/state", headers={"Cookie": cookie})[0] == 401
    assert http(hub["base"], "/api/state", headers={"X-BF-Auth": r["token"]})[0] == 401
    assert token_hash(r["token"]) not in json.loads((hub["data"] / "secrets.json").read_text(encoding="utf-8"))["sessions"]


def test_revoke_by_id_without_tokens(hub):
    sup, _ = login(hub, SUPER, "rv-sup")
    victim, _ = login(hub, USER, "rv-user")
    hdr = {"X-BF-Auth": sup["token"]}
    st, body, _ = http(hub["base"], "/api/auth/sessions", {}, hdr)
    assert st == 200 and body["current"] == token_hash(sup["token"])[:8]
    assert all("token" not in s and "key" not in s for s in body["sessions"])
    st, body, _ = http(hub["base"], "/api/auth/revoke", {"id": token_hash(victim["token"])[:8]}, hdr)
    assert st == 200 and body["status"] == "ok", body
    assert http(hub["base"], "/api/state", headers={"X-BF-Auth": victim["token"]})[0] == 401


# ---- step-up 5 минут --------------------------------------------------------------------------------------------
def test_stepup_lasts_five_minutes(hub, tmp_path):
    r, _ = login(hub, SUPER, "su")
    hdr = {"X-BF-Auth": r["token"]}
    st, body, _ = http(hub["base"], "/api/auth/stepup", {"password": SUPER}, hdr)
    assert st == 200 and 290 <= body["stepup_left_s"] <= 300, body
    st, s, _ = http(hub["base"], "/api/state", headers=hdr)
    assert 285 <= s["you"]["stepup_left_s"] <= 300
    st = SecurityStore(tmp_path)
    tok = st.create_session("super_admin", "127.0.0.1")
    assert st.set_stepup(tok, 300) and st.stepup_ok(tok)
    st.data["sessions"][token_hash(tok)]["stepup_until"] = time.time() - 1
    assert not st.stepup_ok(tok)
    st.revoke(tok)
    assert not st.set_stepup(tok, 300), "выход гасит и отметку повторного пароля"
