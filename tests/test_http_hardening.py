"""Bastion Э1 (ADR L6): веб-периметр хаба.
Заголовки на всех ответах (CSP: действующая и script-src 'self' как Report-Only, nosniff, Referrer-Policy, X-Frame-Options,
Cache-Control: no-store для /api/*); frame-ancestors 'self' для страниц, которые хаб встраивает сам (/lab/, /atlas/), и 'none' +
DENY для остальных; 421 на чужой Host для всех путей, кроме /api/mcp с Bearer (публичный шлюз); 500 без текста исключения;
нечисловой ?port= → 400; /api/speedtest и листинг статики без входа закрыты."""
import importlib.util
import os
import socket

import pytest

from _e1 import http, seed_passwords, spawn, write_config
from conftest import ROOT

SUPER = "Harden-Super-1"


@pytest.fixture(scope="module")
def hub(tmp_path_factory):
    data = tmp_path_factory.mktemp("harden")
    write_config(data, {"enabled": True, "web": {"csp_extra_connect": ["https://extra.example"]}})
    seed_passwords(data, super_admin=SUPER)
    h = spawn(data)
    st, r, _ = http(h["base"], "/api/auth/login", {"password": SUPER, "name": "owner"})
    assert st == 200, r
    h["auth"] = {"X-BF-Auth": r["token"]}
    yield h
    h["proc"].kill()


@pytest.fixture(scope="module")
def hs(tmp_path_factory):
    data = tmp_path_factory.mktemp("harden_unit")
    old = os.environ.get("BLACKFOX_DATA")
    os.environ["BLACKFOX_DATA"] = str(data)
    try:
        spec = importlib.util.spec_from_file_location("harden_hub", ROOT / "hub_server.py")
        mod = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(mod)
    finally:
        os.environ.pop("BLACKFOX_DATA", None) if old is None else os.environ.__setitem__("BLACKFOX_DATA", old)
    return mod


def csp(hdrs):
    return dict(p.strip().split(" ", 1) for p in (hdrs.get("Content-Security-Policy") or "").split(";") if p.strip())


# ---- заголовки ------------------------------------------------------------------------------------------------
def test_headers_on_page_and_api(hub):
    for path, headers in (("/", {}), ("/api/state", hub["auth"]), ("/api/auth/status", {})):
        st, _, hdrs = http(hub["base"], path, headers=headers)
        assert st == 200, path
        c = csp(hdrs)
        assert c["default-src"] == "'self'" and c["frame-ancestors"] == "'none'" and c["object-src"] == "'none'"
        assert c["base-uri"] == "'none'" and c["form-action"] == "'self'" and c["img-src"] == "'self' data: blob:"
        assert c["connect-src"] == "'self' https://extra.example", "csp_extra_connect добавляется в connect-src"
        # инлайновые <script>/onclick есть (index.html): script-src 'self' пока только Report-Only (ADR L6, Э7)
        assert "'unsafe-inline'" in c["script-src"]
        assert hdrs.get("Content-Security-Policy-Report-Only", "").startswith("script-src 'self';")
        assert hdrs.get("X-Content-Type-Options") == "nosniff" and hdrs.get("Referrer-Policy") == "no-referrer"
        assert hdrs.get("X-Frame-Options") == "DENY"
        assert len(hdrs.get_all("X-Frame-Options")) == 1 and len(hdrs.get_all("Content-Security-Policy")) == 1
        if path.startswith("/api/"):
            assert hdrs.get("Cache-Control") == "no-store"


def test_hub_embeds_lab_and_atlas_in_own_frame(hub):
    """Хаб сам показывает /lab/ (вкладка «Лаборатория») и /atlas/* (атласы) во фрейме — им 'self', иначе вкладки пустые."""
    for path in ("/atlas/typesafe/index.html", "/lab/", "/lab"):
        _, _, hdrs = http(hub["base"], path, headers=hub["auth"])
        c = csp(hdrs)
        assert c["frame-ancestors"] == "'self'", path
        assert hdrs.get("X-Frame-Options") in ("SAMEORIGIN", None), path
        assert "https://fonts.googleapis.com" in c["style-src"] and "https://fonts.gstatic.com" in c["font-src"], path
    _, _, hdrs = http(hub["base"], "/atlas/typesafe/index.html")
    assert "http://127.0.0.1:*" in csp(hdrs)["connect-src"], "тренажёр TypeSafe ходит к локальному прокси"


def test_lab_upstream_headers_not_duplicated(hs):
    """Площадка пробрасывает свои X-Frame-Options/nosniff/Referrer-Policy — хаб их не дублирует (send_header запоминает имена)."""
    sent = []

    class H(hs.RequestHandler):
        def __init__(self):
            self.path, self.headers, self._headers_buffer, self.request_version = "/lab/index.html", {}, [], "HTTP/1.1"

        def flush_headers(self):
            sent.extend(b"".join(self._headers_buffer).decode("latin-1").splitlines())
            self._headers_buffer = []
    h = H()
    h.send_header("X-Frame-Options", "SAMEORIGIN")
    h.send_header("Content-Security-Policy", "frame-ancestors 'self'")
    h.send_header("Referrer-Policy", "no-referrer")
    h.end_headers()
    names = [line.split(":", 1)[0].lower() for line in sent if ":" in line]
    assert names.count("x-frame-options") == 1 and names.count("referrer-policy") == 1
    assert names.count("content-security-policy") == 2, "обе CSP действуют (пересечение)"
    assert names.count("x-content-type-options") == 1


def test_frame_ancestors_setting_replaces_none(hs):
    hs.config.settings["security"]["web"]["frame_ancestors"] = ["https://dash.example:5800", "bad; script-src *"]
    try:
        out = dict(hs.security_headers("/"))
        assert "frame-ancestors https://dash.example:5800;" in out["Content-Security-Policy"]
        assert "bad" not in out["Content-Security-Policy"], "значение с ; в заголовок не попадает"
        assert "X-Frame-Options" not in out, "список frame_ancestors не пуст — X-Frame-Options не шлём (ADR L6)"
        lab = dict(hs.security_headers("/lab/"))
        assert "frame-ancestors 'self' https://dash.example:5800;" in lab["Content-Security-Policy"]
    finally:
        hs.config.settings["security"]["web"]["frame_ancestors"] = []
    hs.config.settings["security"]["web"]["csp_script_enforce"] = True
    try:
        out = dict(hs.security_headers("/"))
        assert "script-src 'self';" in out["Content-Security-Policy"] and "Content-Security-Policy-Report-Only" not in out
    finally:
        hs.config.settings["security"]["web"]["csp_script_enforce"] = False


def test_web_settings_validated(hs):
    err = hs._security_patch_error
    assert err({"web": {"csp_extra_connect": ["https://x.example"], "frame_ancestors": ["'self'"], "allowed_hosts": "auto",
                        "csp_script_enforce": False}}) == ""
    assert err({"web": {"frame_ancestors": ["x; script-src *"]}})
    assert err({"web": {"csp_script_enforce": "yes"}})
    assert err({"network": {"peer_filter": "off"}}) and err({"network": {"bind_wait_s": 9999}})
    assert err({"network": {"peer_filter": "audit", "allow_lan": True, "bind_wait_s": 60}}) == ""
    assert err({"audit": {"chat_text": True}}) == "" and err({"audit": {"chat_text": 1}})


# ---- Host -----------------------------------------------------------------------------------------------------
@pytest.mark.parametrize("path,method", [("/", "GET"), ("/index.html", "GET"), ("/api/state", "GET"), ("/api/auth/status", "GET"),
                                         ("/api/auth/login", "POST"), ("/lab/", "GET"), ("/install-agent.ps1", "GET"),
                                         ("/api/mcp", "POST")])
def test_foreign_host_gets_421(hub, path, method):
    body = {"password": "x"} if method == "POST" else None
    st, r, hdrs = http(hub["base"], path, body, {"Host": "evil.example:%d" % hub["port"]}, method=method)
    assert st == 421, (path, st, r)
    assert r.get("error") == "misdirected_request"
    assert hdrs.get("X-Frame-Options") == ("SAMEORIGIN" if path.startswith("/lab") else "DENY"), "заголовки — и на ответе 421"
    log = (hub["data"] / "security.log").read_text(encoding="utf-8")
    assert '"event": "host_denied"' in log


def test_rebinding_name_with_our_label_is_foreign(hub):
    me = socket.gethostname().lower()
    st, _, _ = http(hub["base"], "/api/auth/status", headers={"Host": me + ".attacker.example"})
    assert st == 421


@pytest.mark.parametrize("host", ["127.0.0.1:{port}", "localhost:{port}", "[::1]:{port}", "{me}:{port}", "{me}.local", "app.localhost"])
def test_own_names_pass(hub, host):
    host = host.format(port=hub["port"], me=socket.gethostname().lower().split(".")[0])
    st, _, _ = http(hub["base"], "/api/auth/status", headers={"Host": host})
    assert st == 200, host


def test_allowed_hosts_setting(hs):
    assert not hs.host_trusted("my-proxy.example")
    hs.config.settings["security"]["web"]["allowed_hosts"] = ["my-proxy.example"]
    try:
        assert hs.host_trusted("my-proxy.example:443")
    finally:
        hs.config.settings["security"]["web"]["allowed_hosts"] = "auto"
    assert not hs.host_trusted("my-proxy.example") and not hs.host_trusted("a")   # "auto" — не список букв


def test_mcp_with_bearer_passes_foreign_host(hub):
    """Публичный MCP-шлюз проксирует /api/mcp со своим Host и Bearer-токеном — 421 ему нет (MCP выключен — ответ шлюза хаба)."""
    st, r, _ = http(hub["base"], "/api/mcp", {"jsonrpc": "2.0", "id": 1, "method": "initialize"},
                    {"Host": "public-gw.example", "Authorization": "Bearer not-a-real-token"})
    assert st != 421, r
    st, _, _ = http(hub["base"], "/api/mcp", {"jsonrpc": "2.0", "id": 1, "method": "initialize"}, {"Host": "public-gw.example"})
    assert st == 421, "без Bearer чужой Host — 421 и для /api/mcp"
    st, _, _ = http(hub["base"], "/api/state", headers={"Host": "public-gw.example", "Authorization": "Bearer x"})
    assert st == 421, "исключение только для /api/mcp"


# ---- 500 и параметры --------------------------------------------------------------------------------------------
def test_500_hides_exception_text(hub):
    (hub["data"] / "roles_custom.json").write_text('{"roles": [SECRET-MARK-77 broken', encoding="utf-8")
    st, r, _ = http(hub["base"], "/api/role/delete", {"id": "x"}, hub["auth"])
    assert st == 500, r
    assert set(r) == {"error", "error_id"} and r["error_id"] in r["error"]
    assert "Expecting" not in r["error"] and "SECRET" not in r["error"] and "line 1" not in r["error"]
    hub_log = hub["log"].read_text(encoding="utf-8")
    assert r["error_id"] in hub_log and "JSONDecodeError" in hub_log, "в журнал хаба — id, тип и сокращённый текст"
    sec_log = (hub["data"] / "security.log").read_text(encoding="utf-8")
    assert r["error_id"] in sec_log and "Expecting" not in sec_log


def test_internal_error_unit(hs):
    class H:
        path, client_address = "/api/x?q=1", ("127.0.0.1", 1)
    try:
        raise RuntimeError("token=abc123 secret text")
    except RuntimeError as e:
        out = hs.internal_error(H(), e)
    assert "abc123" not in out["error"] and len(out["error_id"]) == 8


def test_dispatcher_500_hides_exception_text(hs, monkeypatch):
    """Общие ветки except в do_GET и do_POST (не только обработчик, который сам зовёт internal_error): исключение
    внутри маршрута — 500 ровно {error, error_id}, без текста исключения. Копия в процессе, свой порт и data/."""
    import threading
    secret = "SECRET-500-MARK token=abc123"

    def boom(*a, **k):
        raise RuntimeError(secret)
    monkeypatch.setattr(hs, "redact_settings", boom)                     # GET /api/state, /api/settings
    monkeypatch.setitem(hs.POST_ROUTES, "/api/threads/create", boom)    # POST через диспетчер
    hs.config.settings["security"]["enabled"] = False                   # loopback без входа (первичная настройка)
    srv = hs.HubServer(("127.0.0.1", 0), hs.RequestHandler)
    srv.daemon_threads = True
    threading.Thread(target=srv.serve_forever, daemon=True).start()
    base = "http://127.0.0.1:%d" % srv.server_address[1]
    try:
        for path, body in (("/api/state", None), ("/api/settings", None), ("/api/threads/create", {"title": "x"})):
            st, r, _ = http(base, path, body, {"X-BF-CSRF": "1"} if body is not None else None)
            assert st == 500, (path, st, r)
            assert set(r) == {"error", "error_id"} and r["error_id"] in r["error"], (path, r)
            assert "SECRET" not in r["error"] and "abc123" not in r["error"] and "RuntimeError" not in r["error"], (path, r)
    finally:
        srv.shutdown()
        srv.server_close()


@pytest.mark.parametrize("path", ["/install-agent.ps1?port=abc", "/install-agent.sh?port=1e3", "/api/models/hf_search?q=x&limit=ten",
                                  "/api/speedtest?bytes=lots"])
def test_non_numeric_query_is_400(hub, path):
    st, r, _ = http(hub["base"], path, headers=hub["auth"])
    assert st == 400, (path, st, r)
    assert "целое" in r["error"]


# ---- /api/speedtest и листинг статики ----------------------------------------------------------------------------
def test_speedtest_needs_session(hub):
    st, _, _ = http(hub["base"], "/api/speedtest?bytes=2000")
    assert st == 401
    st, body, hdrs = http(hub["base"], "/api/speedtest?bytes=2000", headers=hub["auth"])
    assert st == 200 and len(body) == 2000 and hdrs.get("Cache-Control") == "no-store"


def test_speedtest_web_sends_session_headers():
    src = (ROOT / "web" / "views.js").read_text(encoding="utf-8")
    line = next(l for l in src.splitlines() if "/api/speedtest" in l)
    assert "Auth.headers()" in line, "замер скорости во вкладке «Участники» идёт с сессией"


@pytest.mark.parametrize("path", ["/icons/", "/atlas/", "/atlas/cluster/js/"])
def test_static_directory_listing_closed(hub, path):
    st, body, _ = http(hub["base"], path)
    assert st == 404, path
    assert b"Directory listing" not in (body if isinstance(body, bytes) else b"")
