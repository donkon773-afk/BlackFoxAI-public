"""Bastion Э0b, H2 на хабе: CSRF и чужие страницы в браузере.

* нет Access-Control-Allow-* ни на одном ответе, кроме /api/mcp с Origin из его собственного списка;
* изменяющий /api/* не application/json (text/plain, форма) — 415 до входа и до разбора тела;
* Origin, если есть, совпадает с Host запроса или с security.web.allowed_origins, иначе 403;
* свои клиенты (интерфейс, PowerShell с charset, Python без Origin) работают как раньше.
"""
import http.client
import json

import pytest

from _bastion import audit, start_hub


@pytest.fixture(scope="module")
def env(tmp_path_factory):
    hub = start_hub(tmp_path_factory, "cors_hub")
    try:
        yield hub
    finally:
        hub["proc"].kill()


def raw(env, method, path, body=None, headers=None):
    c = http.client.HTTPConnection("127.0.0.1", env["port"], timeout=10)
    try:
        h = dict(headers or {})
        if env.get("token") and "X-BF-Auth" not in h:
            h["X-BF-Auth"] = env["token"]
        c.request(method, path, body=body, headers=h)
        r = c.getresponse()
        data = r.read()
        return r.status, dict((k.lower(), v) for k, v in r.getheaders()), data
    finally:
        c.close()


def test_no_cors_headers_anywhere(env):
    tok = env["super"].token
    for method, path, body, h in (("GET", "/api/state", None, {"X-BF-Auth": tok, "Origin": "https://evil.example"}),
                                  ("GET", "/", None, {"Origin": "https://evil.example"}),
                                  ("POST", "/api/auth/status", b"{}", {"Content-Type": "application/json"}),
                                  ("OPTIONS", "/api/admin/exec", None, {"Origin": "https://evil.example",
                                                                         "Access-Control-Request-Method": "POST"})):
        st, hdr, _ = raw(env, method, path, body, h)
        assert not any(k.startswith("access-control-") for k in hdr), (path, hdr)


@pytest.mark.parametrize("ctype", ["text/plain", "application/x-www-form-urlencoded", "multipart/form-data; boundary=x", None])
def test_non_json_post_is_415(env, ctype):
    h = {"X-BF-Auth": env["super"].token}
    if ctype:
        h["Content-Type"] = ctype
    st, _, data = raw(env, "POST", "/api/tools/exec", b'{"node_key":"x","command":"calc"}', h)
    assert st == 415, data


def test_json_with_charset_is_accepted(env):
    st, _, data = raw(env, "POST", "/api/auth/status", b"{}", {"Content-Type": "application/json; charset=utf-8"})
    assert st == 200, data


def test_foreign_origin_is_403_and_same_origin_passes(env):
    h = {"Content-Type": "application/json", "X-BF-Auth": env["super"].token}
    st, _, data = raw(env, "POST", "/api/settings", b'{"llm":{"max_tokens":900}}', dict(h, Origin="https://evil.example"))
    assert st == 403, data
    st, _, data = raw(env, "POST", "/api/settings", b"{}", dict(h, Origin="null"))
    assert st == 403, data
    st, _, data = raw(env, "POST", "/api/settings", b'{"llm":{"max_tokens":900}}', dict(h, Origin="http://127.0.0.1:%d" % env["port"]))
    assert st == 200, data
    st, _, data = raw(env, "POST", "/api/settings", b'{"llm":{"max_tokens":901}}', h)           # без Origin — не браузер
    assert st == 200, data
    assert any(e["event"] == "origin_denied" for e in audit(env))


def test_allowed_origins_insurance(env):
    origin = "https://lab.example:5800"
    st, r = env["super"].call("/api/settings", {"security": {"web": {"allowed_origins": [origin]}}})
    assert st == 200, r
    try:
        h = {"Content-Type": "application/json", "X-BF-Auth": env["super"].token, "Origin": origin}
        st, _, data = raw(env, "POST", "/api/auth/status", b"{}", h)
        assert st == 200, data
    finally:
        env["super"].call("/api/settings", {"security": {"web": {"allowed_origins": []}}})


def test_mcp_keeps_its_own_origin_allowlist(env):
    sup = env["super"]
    origin = "https://mcp-client.example"
    assert sup.call("/api/mcp/admin", {"action": "enable"})[0] == 200
    assert sup.call("/api/mcp/admin", {"action": "set_origins", "allowed_origins": [origin]})[0] == 200
    st, r = sup.call("/api/mcp/admin", {"action": "issue", "name": "cors", "scopes": ["read"]})
    assert st == 200, r
    tok = r["token"]
    st, hdr, _ = raw(env, "OPTIONS", "/api/mcp", None, {"Origin": origin, "Access-Control-Request-Method": "POST"})
    assert hdr.get("access-control-allow-origin") == origin and "authorization" in hdr.get("access-control-allow-headers", "").lower()
    body = json.dumps({"jsonrpc": "2.0", "id": 1, "method": "tools/list", "params": {}}).encode()
    h = {"Content-Type": "application/json", "Authorization": "Bearer " + tok, "Accept": "application/json, text/event-stream",
         "MCP-Protocol-Version": "2025-06-18"}
    st, hdr, data = raw(env, "POST", "/api/mcp", body, dict(h, Origin=origin))
    assert st == 200 and hdr.get("access-control-allow-origin") == origin, data
    st, hdr, data = raw(env, "POST", "/api/mcp", body, dict(h, Origin="https://evil.example"))
    assert st == 403 and "access-control-allow-origin" not in hdr, data
    st, hdr, data = raw(env, "POST", "/api/mcp", body, h)                     # клиент без браузера
    assert st == 200 and "access-control-allow-origin" not in hdr, data


def test_dns_rebinding_hostname_prefix_is_not_trusted(tmp_path_factory):
    """Ревью Э0: вход выключен, запрос с машины хаба. Host «<имя-машины>.evil.test» (перепривязка DNS на наш адрес) —
    не наш: с Э1 ворота Host отвечают 421 на любой путь (раньше — роль user и 403 на установщике с секретом кластера).
    Своё имя целиком — по-прежнему супер-админ."""
    import socket
    hub = start_hub(tmp_path_factory, "rebind_hub", setup=False)
    try:
        me = socket.gethostname().lower()
        first = me.split(".")[0]

        def get(path, host):
            st, _, data = raw(hub, "GET", path, None, {"Host": "%s:%d" % (host, hub["port"])})
            return st, data

        for evil in (first + ".evil.test", first + ".attacker.example", me + ".evil.test", "evil.ts.net", "x.tail-evil.ts.net"):
            st, data = get("/api/state", evil)
            assert st == 421 and json.loads(data)["error"] == "misdirected_request", (evil, data[:200])
            st, data = get("/install-agent.ps1", evil)
            assert st == 421 and b"Secret" not in data, (evil, st, data[:120])           # отказ, не скрипт с секретом
        # возможность сохранена: своё имя (целиком и первая метка), localhost и IP — супер-админ, установщик выдаётся
        for own in (first, me, "localhost", "127.0.0.1"):
            st, data = get("/api/state", own)
            assert st == 200 and json.loads(data)["you"]["role"] == "super_admin", (own, data[:200])
        st, data = get("/install-agent.ps1", first)
        assert st == 200, data[:200]
        # ревью Э0: вход ещё не настраивали, секрета не было — установщик всё равно несёт секрет кластера,
        # иначе агент Э0a встанет not_enrolled и ничего не исполнит
        import re
        m = re.search(rb'\$Secret = "([^"]*)"', data)
        assert m and len(m.group(1)) >= 20, data[:400]
    finally:
        hub["proc"].kill()
