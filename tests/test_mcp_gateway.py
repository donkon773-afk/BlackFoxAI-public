"""MCP-шлюз (blackfox_mcp.py): протокол 2026-07-28 и legacy, безопасность, изоляция данных, совместимость хаба."""
import base64
import json
import sys
from pathlib import Path

import pytest

sys.path.insert(0, str(Path(__file__).resolve().parent.parent))
import blackfox_mcp as mcp  # noqa: E402

PV = mcp.PV_KEY
MODERN = mcp.MODERN_VERSIONS[0]


def modern_headers(token, method, name=None, version=MODERN, **extra):
    h = {"Authorization": "Bearer " + token, "MCP-Protocol-Version": version, "Mcp-Method": method,
         "Content-Type": "application/json", "Accept": "application/json, text/event-stream"}
    if name is not None:
        h["Mcp-Name"] = name
    h.update(extra)
    return h


def modern_body(method, params=None, rid=1, version=MODERN):
    p = dict(params or {})
    p["_meta"] = {PV: version, "io.modelcontextprotocol/clientInfo": {"name": "t", "version": "1"},
                  "io.modelcontextprotocol/clientCapabilities": {}}
    return json.dumps({"jsonrpc": "2.0", "id": rid, "method": method, "params": p}).encode()


@pytest.fixture
def env(tmp_path):
    state = {"enabled": True, "allowed_origins": [], "rate_per_min": 120}
    audit = []
    providers = {
        "status": lambda: {"nodes_total": 2},
        "nodes": lambda enabled_only=False: {"nodes": [{"key": "a"}]},
        "telemetry": lambda node_key=None: {"nodes": {}},
        "models": lambda node_key: ({"models": [node_key]} if node_key == "a" else (_ for _ in ()).throw(mcp.ToolError("Неизвестный узел"))),
        "tasks": lambda: {"tasks": []},
        "threads": lambda limit=30: {"threads": [], "limit": limit},
        "modes": lambda: {"modes": mcp.ORCHESTRATION_MODES},
    }
    store = mcp.TokenStore(tmp_path / "mcp_tokens.json")
    gw = mcp.Gateway(store, providers, lambda: state, lambda e, ip, d: audit.append((e, ip, d)))
    rec, token = store.issue("test-agent")
    return {"gw": gw, "store": store, "token": token, "rec": rec, "state": state, "audit": audit, "providers": providers}


def post(env, headers, body, ip="127.0.0.1"):
    status, hdrs, raw = env["gw"].handle("POST", headers, body, ip)
    return status, hdrs, (json.loads(raw) if raw else None)


# ---- выключено / вход --------------------------------------------------------

def test_disabled_gateway_is_invisible(env):
    env["state"]["enabled"] = False
    status, _, body = post(env, modern_headers(env["token"], "ping"), modern_body("ping"))
    assert status == 404 and "jsonrpc" not in body


def test_requires_valid_token_and_throttles_failures(env):
    for _ in range(10):
        status, hdrs, _ = post(env, modern_headers("bfmcp_wrong", "ping"), modern_body("ping"))
        assert status == 401 and "Bearer" in hdrs["WWW-Authenticate"]
    status, _, _ = post(env, modern_headers(env["token"], "ping"), modern_body("ping"))
    assert status == 429                          # 11-я попытка с того же адреса — стоп, даже с верным токеном
    status, _, _ = post(env, modern_headers(env["token"], "ping"), modern_body("ping"), ip="10.0.0.9")
    assert status == 200                          # другой адрес не затронут


def test_alternative_token_header_and_revoke(env):
    h = modern_headers(env["token"], "ping")
    del h["Authorization"]
    h["X-BF-MCP-Token"] = env["token"]
    assert post(env, h, modern_body("ping"))[0] == 200
    assert env["store"].revoke(env["rec"]["id"])
    assert post(env, h, modern_body("ping"))[0] == 401


def test_token_stored_hashed_only(env, tmp_path):
    text = (tmp_path / "mcp_tokens.json").read_text(encoding="utf-8")
    assert env["token"] not in text and env["rec"]["id"] in text and "bfmcp_" not in text


def test_only_post_and_origin_policy(env):
    status, hdrs, _ = env["gw"].handle("GET", modern_headers(env["token"], "ping"), b"", "127.0.0.1")
    assert status == 405 and hdrs["Allow"] == "POST"
    status, _, _ = post(env, modern_headers(env["token"], "ping", Origin="https://evil.example"), modern_body("ping"))
    assert status == 403
    env["state"]["allowed_origins"] = ["https://ok.example"]
    assert post(env, modern_headers(env["token"], "ping", Origin="https://ok.example"), modern_body("ping"))[0] == 200


def test_rate_limit_per_token(env):
    env["state"]["rate_per_min"] = 3
    codes = [post(env, modern_headers(env["token"], "ping"), modern_body("ping"))[0] for _ in range(5)]
    assert codes == [200, 200, 200, 429, 429]


# ---- modern: 2026-07-28 ---------------------------------------------------------

def test_modern_discover(env):
    status, _, r = post(env, modern_headers(env["token"], "server/discover"), modern_body("server/discover"))
    res = r["result"]
    assert status == 200 and res["resultType"] == "complete"
    assert MODERN in res["supportedVersions"] and "tools" in res["capabilities"]
    assert res["_meta"][mcp.SERVER_INFO_KEY]["name"] == mcp.SERVER_NAME
    assert res["ttlMs"] >= 0 and res["cacheScope"] == "private"


def test_modern_tools_list_read_only_and_deterministic(env):
    _, _, a = post(env, modern_headers(env["token"], "tools/list"), modern_body("tools/list"))
    _, _, b = post(env, modern_headers(env["token"], "tools/list"), modern_body("tools/list"))
    tools = a["result"]["tools"]
    assert a["result"]["resultType"] == "complete" and a["result"]["ttlMs"] >= 0
    assert [t["name"] for t in tools] == [t["name"] for t in b["result"]["tools"]]
    assert {t["name"] for t in tools} >= {"blackfox_list_nodes", "blackfox_node_telemetry", "blackfox_list_models"}
    for t in tools:
        assert t["annotations"]["readOnlyHint"] is True and t["annotations"]["destructiveHint"] is False
        assert t["inputSchema"]["type"] == "object"


def test_modern_tool_call_structured_and_text(env):
    p = {"name": "blackfox_list_nodes", "arguments": {}}
    status, _, r = post(env, modern_headers(env["token"], "tools/call", "blackfox_list_nodes"), modern_body("tools/call", p))
    res = r["result"]
    assert status == 200 and res["isError"] is False and res["resultType"] == "complete"
    assert res["structuredContent"] == {"nodes": [{"key": "a"}]}
    assert json.loads(res["content"][0]["text"]) == res["structuredContent"]


def test_modern_header_validation(env):
    t = env["token"]
    body = modern_body("tools/call", {"name": "blackfox_hub_status", "arguments": {}})
    # заголовок версии отсутствует / не совпадает с _meta
    h = modern_headers(t, "tools/call", "blackfox_hub_status")
    del h["MCP-Protocol-Version"]
    s, _, r = post(env, h, body)
    assert s == 400 and r["error"]["code"] == mcp.E_HEADER_MISMATCH
    s, _, r = post(env, modern_headers(t, "tools/call", "blackfox_hub_status", version="2025-11-25"), body)
    assert s == 400 and r["error"]["code"] == mcp.E_HEADER_MISMATCH
    # Mcp-Method и Mcp-Name должны совпадать с телом
    s, _, r = post(env, modern_headers(t, "tools/list", "blackfox_hub_status"), body)
    assert s == 400 and r["error"]["code"] == mcp.E_HEADER_MISMATCH
    s, _, r = post(env, modern_headers(t, "tools/call", "blackfox_list_nodes"), body)
    assert s == 400 and r["error"]["code"] == mcp.E_HEADER_MISMATCH
    h = modern_headers(t, "tools/call")
    s, _, r = post(env, h, body)
    assert s == 400 and r["error"]["code"] == mcp.E_HEADER_MISMATCH       # Mcp-Name обязателен
    # Base64-форма Mcp-Name принимается
    enc = "=?base64?" + base64.b64encode(b"blackfox_hub_status").decode() + "?="
    s, _, r = post(env, modern_headers(t, "tools/call", enc), body)
    assert s == 200 and r["result"]["isError"] is False


def test_modern_unsupported_version_and_unknown_method(env):
    t = env["token"]
    s, _, r = post(env, modern_headers(t, "tools/list", version="1900-01-01"), modern_body("tools/list", version="1900-01-01"))
    assert s == 400 and r["error"]["code"] == mcp.E_UNSUPPORTED_VERSION
    assert MODERN in r["error"]["data"]["supported"] and r["error"]["data"]["requested"] == "1900-01-01"
    s, _, r = post(env, modern_headers(t, "nope/nothing"), modern_body("nope/nothing"))
    assert s == 404 and r["error"]["code"] == mcp.E_METHOD
    s, _, r = post(env, modern_headers(t, "prompts/list"), modern_body("prompts/list"))
    assert s == 404                               # возможность prompts не объявляем


def test_notification_is_accepted_without_body(env):
    body = json.dumps({"jsonrpc": "2.0", "method": "notifications/cancelled", "params": {}}).encode()
    status, _, raw = env["gw"].handle("POST", modern_headers(env["token"], "notifications/cancelled"), body, "127.0.0.1")
    assert status == 202 and raw == b""


def test_malformed_requests(env):
    h = modern_headers(env["token"], "ping")
    assert post(env, h, b"{not json")[0] == 400
    assert post(env, h, b"[]")[0] == 400                                                         # пакеты не поддерживаем
    assert post(env, h, json.dumps({"jsonrpc": "1.0", "id": 1, "method": "ping"}).encode())[0] == 400
    big = b" " * (mcp.MAX_BODY + 1)
    assert post(env, h, big)[0] == 413


# ---- инструменты --------------------------------------------------------------------

def call(env, name, args=None):
    p = {"name": name, "arguments": args if args is not None else {}}
    return post(env, modern_headers(env["token"], "tools/call", name), modern_body("tools/call", p))


def test_argument_validation(env):
    s, _, r = call(env, "blackfox_list_models", {})
    assert s == 200 and r["error"]["code"] == mcp.E_PARAMS                                      # нет node_key
    assert call(env, "blackfox_list_models", {"node_key": 5})[2]["error"]["code"] == mcp.E_PARAMS
    assert call(env, "blackfox_list_models", {"node_key": "a", "x": 1})[2]["error"]["code"] == mcp.E_PARAMS
    assert call(env, "blackfox_list_threads", {"limit": 0})[2]["error"]["code"] == mcp.E_PARAMS
    assert call(env, "blackfox_list_threads", {"limit": True})[2]["error"]["code"] == mcp.E_PARAMS
    assert call(env, "blackfox_list_nodes", {"enabled_only": "yes"})[2]["error"]["code"] == mcp.E_PARAMS
    assert call(env, "blackfox_list_threads", {"limit": 5})[2]["result"]["structuredContent"]["limit"] == 5


def test_unknown_tool_and_tool_errors(env):
    assert call(env, "blackfox_delete_everything")[2]["error"]["code"] == mcp.E_PARAMS            # нет такого инструмента
    r = call(env, "blackfox_list_models", {"node_key": "zzz"})[2]["result"]
    assert r["isError"] is True and "Неизвестный узел" in r["content"][0]["text"]


def test_internal_errors_do_not_leak(env):
    def boom():
        raise RuntimeError("secret path C:\\data\\config.json token=abc")
    env["providers"]["status"] = boom
    r = call(env, "blackfox_hub_status")[2]["result"]
    assert r["isError"] is True and "abc" not in json.dumps(r) and "config.json" not in json.dumps(r)
    assert ("mcp_error", "127.0.0.1", "blackfox_hub_status: RuntimeError") in env["audit"]


def test_oversized_result_is_refused(env):
    env["providers"]["status"] = lambda: {"blob": "x" * (mcp.MAX_RESULT_CHARS + 10)}
    r = call(env, "blackfox_hub_status")[2]["result"]
    assert r["isError"] is True and "слишком большой" in r["content"][0]["text"]


def test_audit_records_tool_but_not_token(env):
    call(env, "blackfox_list_models", {"node_key": "a"})
    entries = [d for e, _, d in env["audit"] if e == "mcp_call"]
    assert entries == ["test-agent: blackfox_list_models [node_key]"]
    assert all(env["token"] not in d for _, _, d in env["audit"])


# ---- ресурсы -------------------------------------------------------------------------

def test_resources(env):
    t = env["token"]
    s, _, r = post(env, modern_headers(t, "resources/list"), modern_body("resources/list"))
    uris = {x["uri"] for x in r["result"]["resources"]}
    assert "blackfox://cluster/nodes" in uris and all("provider" not in x for x in r["result"]["resources"])
    s, _, r = post(env, modern_headers(t, "resources/templates/list"), modern_body("resources/templates/list"))
    assert r["result"]["resourceTemplates"][0]["uriTemplate"] == "blackfox://node/{node_key}/models"
    uri = "blackfox://cluster/nodes"
    s, _, r = post(env, modern_headers(t, "resources/read", uri), modern_body("resources/read", {"uri": uri}))
    assert json.loads(r["result"]["contents"][0]["text"]) == {"nodes": [{"key": "a"}]}
    uri = "blackfox://node/a/models"
    s, _, r = post(env, modern_headers(t, "resources/read", uri), modern_body("resources/read", {"uri": uri}))
    assert json.loads(r["result"]["contents"][0]["text"]) == {"models": ["a"]}
    uri = "blackfox://node/..%2f..%2fetc/models"
    s, _, r = post(env, modern_headers(t, "resources/read", uri), modern_body("resources/read", {"uri": uri}))
    assert r["error"]["code"] == mcp.E_PARAMS and r["error"]["message"] == "Resource not found"


# ---- legacy: 2025-xx ---------------------------------------------------------------

def legacy(env, method, params=None, rid=1, version=None):
    h = {"Authorization": "Bearer " + env["token"], "Content-Type": "application/json"}
    if version:
        h["MCP-Protocol-Version"] = version
    body = json.dumps({"jsonrpc": "2.0", "id": rid, "method": method, "params": params or {}}).encode()
    return post(env, h, body)


def test_legacy_initialize_and_tools(env):
    s, hdrs, r = legacy(env, "initialize", {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "c", "version": "1"}})
    assert s == 200 and r["result"]["protocolVersion"] == "2025-06-18" and "tools" in r["result"]["capabilities"]
    assert not any(k.lower() == "mcp-session-id" for k in hdrs)            # сессий не выдаём
    s, _, r = legacy(env, "initialize", {"protocolVersion": "2030-01-01"})
    assert r["result"]["protocolVersion"] == mcp.LEGACY_VERSIONS[0]        # неизвестную версию — своей последней legacy
    s, _, r = legacy(env, "tools/list", version="2025-06-18")
    assert "resultType" not in r["result"] and any(t["name"] == "blackfox_hub_status" for t in r["result"]["tools"])
    s, _, r = legacy(env, "tools/call", {"name": "blackfox_hub_status", "arguments": {}}, version="2025-06-18")
    assert r["result"]["isError"] is False and r["result"]["structuredContent"] == {"nodes_total": 2}
    s, _, r = legacy(env, "tools/list")                                    # без заголовка версии = 2025-03-26
    assert s == 200 and r["result"]["tools"]
    s, _, r = legacy(env, "unknown/method")
    assert r["error"]["code"] == mcp.E_METHOD


# ---- хаб целиком: обратная совместимость и изоляция ------------------------------------

def test_stdio_bridge_relays_both_eras(hub, tmp_path):
    import subprocess
    admin = hub["admin"]
    admin.call("/api/mcp/admin", {"action": "enable"})
    try:
        issued = admin.call("/api/mcp/admin", {"action": "issue", "name": "stdio"})[1]
        token, token_id = issued["token"], issued["record"]["id"]
        cfg = tmp_path / "mcp.json"
        cfg.write_text(json.dumps({"hub_url": hub["anon"].base, "token": token}), encoding="utf-8")
        msgs = [json.loads(modern_body("server/discover", rid=1)),
                {"jsonrpc": "2.0", "id": 2, "method": "initialize", "params": {"protocolVersion": "2025-06-18"}},
                {"jsonrpc": "2.0", "method": "notifications/initialized"},
                {"jsonrpc": "2.0", "id": 3, "method": "tools/list"},
                json.loads(modern_body("tools/call", {"name": "blackfox_hub_status", "arguments": {}}, rid=4))]
        run = subprocess.run([sys.executable, "-I", str(Path(__file__).resolve().parent.parent / "blackfox_mcp_stdio.py"), "--config", str(cfg)],
                             input="\n".join(json.dumps(m) for m in msgs) + "\n", capture_output=True, text=True, encoding="utf-8", timeout=90)
        out = {r["id"]: r for r in map(json.loads, run.stdout.splitlines())}
        assert set(out) == {1, 2, 3, 4}, (run.stdout, run.stderr)               # уведомление ответа не даёт
        assert out[1]["result"]["resultType"] == "complete"
        assert out[2]["result"]["protocolVersion"] == "2025-06-18"
        assert any(t["name"] == "blackfox_list_nodes" for t in out[3]["result"]["tools"])
        assert out[4]["result"]["isError"] is False and token not in run.stdout
        bad = tmp_path / "bad.json"
        bad.write_text(json.dumps({"hub_url": "http://example.com", "token": token}), encoding="utf-8")
        run = subprocess.run([sys.executable, "-I", str(Path(__file__).resolve().parent.parent / "blackfox_mcp_stdio.py"), "--config", str(bad)],
                             input="", capture_output=True, text=True, timeout=30)
        assert run.returncode == 1 and token not in run.stderr                  # удалённый http без TLS отвергается
    finally:
        admin.call("/api/mcp/admin", {"action": "revoke", "id": token_id})
        admin.call("/api/mcp/admin", {"action": "disable"})


def mcp_post(hub, token, method, params=None, name=None, rid=1):
    h = modern_headers(token, method, name)
    st, r = hub["anon"].call("/api/mcp", json.loads(modern_body(method, params, rid)), headers=h)
    return st, r


def test_hub_mcp_end_to_end(hub):
    admin, user = hub["admin"], hub["user"]
    # 1. по умолчанию выключено: точка как будто не существует, прежний API работает
    st, _ = hub["anon"].call("/api/mcp", {"jsonrpc": "2.0", "id": 1, "method": "ping"})
    assert st == 404
    assert admin.call("/api/state")[0] == 200
    # 2. управление — только супер-админ
    assert user.call("/api/mcp/admin", {"action": "status"})[0] == 403
    st, r = admin.call("/api/mcp/admin", {"action": "status"})
    assert st == 200 and r["enabled"] is False and r["tokens"] == []
    settings = admin.call("/api/settings")[1]["settings"]
    assert settings["mcp"]["enabled"] is False and "mcp" not in user.call("/api/settings")[1]["settings"]
    try:
        # 3. включение и выпуск токена
        assert admin.call("/api/mcp/admin", {"action": "enable"})[1]["enabled"] is True
        st, r = admin.call("/api/mcp/admin", {"action": "issue", "name": "pytest"})
        assert st == 200 and r["token"].startswith("bfmcp_")
        token = r["token"]
        assert admin.call("/api/mcp/admin", {"action": "issue", "name": "x", "scopes": ["write"]})[0] == 400
        # 4. без токена — 401; с токеном — обе эпохи
        assert hub["anon"].call("/api/mcp", {"jsonrpc": "2.0", "id": 1, "method": "ping"})[0] == 401
        st, r = mcp_post(hub, token, "server/discover")
        assert st == 200 and r["result"]["supportedVersions"][0] == MODERN
        st, r = hub["anon"].call("/api/mcp", {"jsonrpc": "2.0", "id": 1, "method": "initialize",
                                              "params": {"protocolVersion": "2025-11-25"}}, headers={"Authorization": "Bearer " + token})
        assert st == 200 and r["result"]["protocolVersion"] == "2025-11-25"
        # 5. данные: реестр без адресов и промптов, чаты — только общие
        st, r = mcp_post(hub, token, "tools/call", {"name": "blackfox_list_nodes", "arguments": {}}, "blackfox_list_nodes")
        nodes = r["result"]["structuredContent"]["nodes"]
        state_nodes = admin.call("/api/state")[1]["nodes"]          # общий хаб тестов: набор узлов меняют другие тесты
        assert {n["key"] for n in nodes} == set(state_nodes) and state_nodes
        some_key = next(iter(state_nodes))
        text = json.dumps(r["result"], ensure_ascii=False)
        assert "127.0.0.1" not in text and "endpoint" not in text and "system_prompt" not in text and "agent_url" not in text
        assert user.call("/api/threads/create", {"title": "ПРИВАТНЫЙ-СЕКРЕТ", "visibility": "private"})[0] == 200
        assert user.call("/api/threads/create", {"title": "ОБЩИЙ-ЧАТ", "visibility": "shared"})[0] == 200
        st, r = mcp_post(hub, token, "tools/call", {"name": "blackfox_list_threads", "arguments": {}}, "blackfox_list_threads")
        titles = [t["title"] for t in r["result"]["structuredContent"]["threads"]]
        assert "ОБЩИЙ-ЧАТ" in titles and "ПРИВАТНЫЙ-СЕКРЕТ" not in titles
        for tool, args in (("blackfox_hub_status", {}), ("blackfox_node_telemetry", {}), ("blackfox_orchestration_modes", {}),
                           ("blackfox_list_tasks", {}), ("blackfox_node_telemetry", {"node_key": some_key})):
            st, r = mcp_post(hub, token, "tools/call", {"name": tool, "arguments": args}, tool)
            assert st == 200 and r["result"]["isError"] is False, (tool, r)
            assert "127.0.0.1" not in json.dumps(r["result"])
        # 6. журнал безопасности: вызовы есть, токена нет
        events = admin.call("/api/security/audit", {"limit": 200})[1]["events"]
        assert any(e["event"] == "mcp_call" for e in events) and token not in json.dumps(events)
        # 7. отзыв токена закрывает доступ
        tid = admin.call("/api/mcp/admin", {"action": "status"})[1]["tokens"][0]["id"]
        assert admin.call("/api/mcp/admin", {"action": "revoke", "id": tid})[0] == 200
        assert mcp_post(hub, token, "ping")[0] == 401
    finally:
        admin.call("/api/mcp/admin", {"action": "disable"})
    # 8. после выключения — снова 404, прежний API жив
    assert hub["anon"].call("/api/mcp", {"jsonrpc": "2.0", "id": 1, "method": "ping"})[0] == 404
    assert admin.call("/api/state")[0] == 200
