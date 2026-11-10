"""Панель MCP-сервера во вкладке «Терминал»: set_rate / set_tools / расширенный status шлюза и логи хаба (/api/hublog).

Шлюз — модульные тесты на blackfox_mcp.Gateway и сквозные на копии хаба (фикстура `hub`). Общий хаб тестов
используют и test_mcp_gateway.py / test_code_mcp.py: свои токены отзываем, лимит и инструменты возвращаем,
шлюз выключаем в finally.
"""
import codecs
import json
import sys
import uuid
from pathlib import Path

import pytest

sys.path.insert(0, str(Path(__file__).resolve().parent.parent))
import blackfox_mcp as mcp  # noqa: E402
from test_console_api import stub, tier_hub  # noqa: E402,F401  — фикстуры: копия хаба с раздельными ролями
from test_mcp_gateway import modern_body, modern_headers  # noqa: E402


# ---- шлюз без хаба ------------------------------------------------------------------------

@pytest.fixture
def gw(tmp_path):
    state = {"enabled": True, "allowed_origins": [], "rate_per_min": 120, "disabled_tools": []}
    audit = []
    providers = {"status": lambda: {"ok": 1}, "nodes": lambda enabled_only=False: {"nodes": [{"key": "a"}]},
                 "telemetry": lambda node_key=None: {"nodes": {}}, "models": lambda node_key: {"models": [node_key]},
                 "tasks": lambda: {"tasks": []}, "threads": lambda limit=30: {"threads": []}, "modes": lambda: {"modes": []}}
    store = mcp.TokenStore(tmp_path / "mcp_tokens.json")
    g = mcp.Gateway(store, providers, lambda: state, lambda e, ip, d: audit.append((e, d)))
    rec, token = store.issue("panel")
    return {"gw": g, "state": state, "audit": audit, "token": token, "rec": rec}


def rpc(env, method, params=None, name=None):
    status, _, raw = env["gw"].handle("POST", modern_headers(env["token"], method, name), modern_body(method, params), "127.0.0.1")
    return status, json.loads(raw) if raw else None


def tool_names(env):
    return [t["name"] for t in rpc(env, "tools/list")[1]["result"]["tools"]]


def test_disabled_tool_hidden_and_rejected_without_restart(gw):
    assert "blackfox_list_nodes" in tool_names(gw)
    gw["state"]["disabled_tools"] = ["blackfox_list_nodes"]                 # настройки читаются при каждом запросе
    assert "blackfox_list_nodes" not in tool_names(gw) and "blackfox_hub_status" in tool_names(gw)
    st, r = rpc(gw, "tools/call", {"name": "blackfox_list_nodes", "arguments": {}}, "blackfox_list_nodes")
    assert st == 200 and r["result"]["isError"] is True and "выключен администратором" in r["result"]["content"][0]["text"].lower()
    assert ("mcp_denied", "panel: blackfox_list_nodes выключен") in gw["audit"]
    assert not any(e == "mcp_call" for e, _ in gw["audit"])               # провайдер не вызывался
    # тот же набор данных через ресурс тоже закрыт
    uris = [x["uri"] for x in rpc(gw, "resources/list")[1]["result"]["resources"]]
    assert "blackfox://cluster/nodes" not in uris and "blackfox://hub/status" in uris
    uri = "blackfox://cluster/nodes"
    st, r = rpc(gw, "resources/read", {"uri": uri}, uri)
    assert r["error"]["code"] == mcp.E_PARAMS and "выключен" in r["error"]["message"]
    gw["state"]["disabled_tools"] = ["blackfox_list_models"]
    assert rpc(gw, "resources/templates/list")[1]["result"]["resourceTemplates"] == []
    gw["state"]["disabled_tools"] = []
    assert "blackfox_list_nodes" in tool_names(gw)
    st, r = rpc(gw, "tools/call", {"name": "blackfox_list_nodes", "arguments": {}}, "blackfox_list_nodes")
    assert r["result"]["isError"] is False


def test_load_counts_requests_per_token(gw):
    assert gw["gw"].load() == {}
    for _ in range(3):
        rpc(gw, "ping")
    assert gw["gw"].load() == {gw["rec"]["id"]: 3}
    assert gw["gw"].load(window=-1) == {}                                  # старше окна — не считаются


def test_tool_catalog():
    cat = mcp.tool_catalog()
    assert [t["name"] for t in cat] == [t["name"] for t in mcp.TOOLS] and set(mcp.TOOL_NAMES) == {t["name"] for t in cat}
    by = {t["name"]: t for t in cat}
    assert by["blackfox_list_nodes"] == {"name": "blackfox_list_nodes", "title": "Реестр узлов", "scope": "read", "read_only": True, "destructive": False}
    assert by["code_write_file"]["scope"] == "code" and by["code_write_file"]["destructive"] and not by["code_write_file"]["read_only"]
    assert by["code_edit_file"]["read_only"] is False and by["code_edit_file"]["destructive"] is False
    assert all(set(t) == {"name", "title", "scope", "read_only", "destructive"} for t in cat)


# ---- шлюз на копии хаба --------------------------------------------------------------------

def admin_mcp(hub, action, **kw):
    return hub["admin"].call("/api/mcp/admin", dict({"action": action}, **kw))


def hub_rpc(hub, token, method, params=None, name=None):
    return hub["anon"].call("/api/mcp", json.loads(modern_body(method, params)), headers=modern_headers(token, method, name))


@pytest.fixture
def mcp_on(hub):
    """Шлюз включён, свой токен; после теста — токен отозван, лимит и инструменты по умолчанию, шлюз выключен."""
    assert admin_mcp(hub, "enable")[0] == 200
    st, r = admin_mcp(hub, "issue", name="panel-" + uuid.uuid4().hex[:4])
    assert st == 200, r
    try:
        yield {"token": r["token"], "id": r["record"]["id"]}
    finally:
        admin_mcp(hub, "set_rate", rate_per_min=120)
        admin_mcp(hub, "set_tools", disabled_tools=[])
        admin_mcp(hub, "revoke", id=r["record"]["id"])
        admin_mcp(hub, "disable")


def test_status_has_panel_fields(hub, mcp_on):
    st, r = admin_mcp(hub, "status")
    assert st == 200 and r["rate_per_min"] == 120 and r["disabled_tools"] == []
    assert [t["name"] for t in r["tools"]] == [t["name"] for t in mcp.TOOLS]
    assert r["load"][mcp_on["id"]] == 0 and set(r["load"]) == {t["id"] for t in r["tokens"]}
    assert any(e["event"] == "mcp_token_issued" for e in r["recent"]) and all(e["event"].startswith("mcp_") for e in r["recent"])
    assert all(set(e) == {"ts", "event", "detail", "ip"} for e in r["recent"]) and len(r["recent"]) <= 30
    assert r["recent"] == sorted(r["recent"], key=lambda e: e["ts"], reverse=True)          # новые первыми
    # настройки по умолчанию: старый конфиг без disabled_tools тоже получает пустой список
    assert hub["admin"].call("/api/settings")[1]["settings"]["mcp"]["disabled_tools"] == []


def test_set_rate_limits_requests(hub, mcp_on):
    st, r = admin_mcp(hub, "set_rate", rate_per_min=3)
    assert st == 200 and r["rate_per_min"] == 3
    codes = [hub_rpc(hub, mcp_on["token"], "ping")[0] for _ in range(4)]
    assert codes == [200, 200, 200, 429]                                   # без перезапуска шлюза
    st, r = admin_mcp(hub, "status")
    assert r["load"][mcp_on["id"]] == 3                                    # отказ сверх лимита в нагрузку не входит
    assert any(e["event"] == "mcp_rate" and "3" in e["detail"] for e in r["recent"])
    assert admin_mcp(hub, "set_rate", rate_per_min=120)[1]["rate_per_min"] == 120
    assert hub_rpc(hub, mcp_on["token"], "ping")[0] == 200
    cfg = json.loads((hub["data"] / "config.json").read_text(encoding="utf-8"))
    assert cfg["settings"]["mcp"]["rate_per_min"] == 120                   # сохранено на диск


def test_set_tools_hides_and_rejects(hub, mcp_on):
    tok = mcp_on["token"]
    st, r = admin_mcp(hub, "set_tools", disabled_tools=["blackfox_list_threads", "blackfox_list_threads", "blackfox_list_tasks"])
    assert st == 200 and r["disabled_tools"] == ["blackfox_list_tasks", "blackfox_list_threads"]     # порядок каталога, без повторов
    names = [t["name"] for t in hub_rpc(hub, tok, "tools/list")[1]["result"]["tools"]]
    assert "blackfox_list_threads" not in names and "blackfox_list_tasks" not in names and "blackfox_list_nodes" in names
    st, r = hub_rpc(hub, tok, "tools/call", {"name": "blackfox_list_threads", "arguments": {}}, "blackfox_list_threads")
    assert st == 200 and r["result"]["isError"] is True and "выключен" in r["result"]["content"][0]["text"]
    st, r = hub_rpc(hub, tok, "tools/call", {"name": "blackfox_hub_status", "arguments": {}}, "blackfox_hub_status")
    assert r["result"]["isError"] is False
    recent = admin_mcp(hub, "status")[1]["recent"]
    assert any(e["event"] == "mcp_tools" for e in recent) and any(e["event"] == "mcp_denied" and "blackfox_list_threads" in e["detail"] for e in recent)
    assert admin_mcp(hub, "set_tools", disabled_tools=[])[1]["disabled_tools"] == []
    names = [t["name"] for t in hub_rpc(hub, tok, "tools/list")[1]["result"]["tools"]]
    assert "blackfox_list_threads" in names


def test_panel_actions_validation_and_roles(hub, mcp_on):
    for bad in (0, 10001, "5", True, None, 2.5):
        assert admin_mcp(hub, "set_rate", rate_per_min=bad)[0] == 400, bad
    for bad in ("blackfox_list_nodes", ["nope"], [5], [t["name"] for t in mcp.TOOLS] + ["blackfox_list_nodes"], None):
        assert admin_mcp(hub, "set_tools", disabled_tools=bad)[0] == 400, bad
    assert admin_mcp(hub, "frobnicate")[0] == 400
    user = hub["user"]
    assert user.call("/api/mcp/admin", {"action": "set_rate", "rate_per_min": 1})[0] == 403
    assert user.call("/api/mcp/admin", {"action": "set_tools", "disabled_tools": []})[0] == 403
    assert admin_mcp(hub, "status")[1]["rate_per_min"] == 120


def test_token_never_reaches_logs(hub, mcp_on):
    tok = mcp_on["token"]
    hub_rpc(hub, tok, "tools/call", {"name": "blackfox_hub_status", "arguments": {}}, "blackfox_hub_status")
    admin_mcp(hub, "set_tools", disabled_tools=["blackfox_hub_status"])
    hub_rpc(hub, tok, "tools/call", {"name": "blackfox_hub_status", "arguments": {}}, "blackfox_hub_status")
    status = admin_mcp(hub, "status")[1]
    assert tok not in json.dumps(status)
    for name in ("security.log", "config.json", "mcp_tokens.json"):
        assert tok not in (hub["data"] / name).read_text(encoding="utf-8"), name


def test_tier_admin_has_no_mcp_panel_or_hublog(tier_hub):
    admin = tier_hub["admin"]
    assert admin.call("/api/mcp/admin", {"action": "status"})[0] == 403
    assert admin.call("/api/hublog?src=hub")[0] == 403
    assert tier_hub["super"].call("/api/hublog?src=hub")[0] == 200


# ---- логи хаба ------------------------------------------------------------------------------

def hublog(client, src="control", after=None):
    st, r = client.call("/api/hublog?src=%s%s" % (src, "" if after is None else "&after=%s" % after))
    assert st == 200, r
    return r


@pytest.fixture
def control_log(hub):
    path = hub["data"] / "hub_control.log"
    path.unlink(missing_ok=True)
    yield path
    path.unlink(missing_ok=True)


def test_hublog_roles_and_arguments(hub, control_log):
    assert hub["user"].call("/api/hublog?src=hub")[0] == 403
    assert hub["anon"].call("/api/hublog?src=hub")[0] == 401
    admin = hub["admin"]
    for q in ("src=etc", "src=../config.json", "src=control&after=-1", "src=control&after=abc"):
        assert admin.call("/api/hublog?" + q)[0] == 400, q
    r = hublog(admin)
    assert r["text"] == "" and r["size"] == 0 and r["offset"] == 0              # файла нет
    r = hublog(admin, "hub")                                                     # вывод самой копии хаба
    assert r["src"] == "hub" and r["encoding"] == "utf-8" and r["offset"] <= r["size"]


def test_hublog_utf8_lines_offsets_and_rotation(hub, control_log):
    admin = hub["admin"]
    control_log.write_bytes(codecs.BOM_UTF8 + "первая строка\nвторая\nнедопис".encode("utf-8"))
    r = hublog(admin)
    assert r["text"] == "первая строка\nвторая\n" and r["start"] == 3 and r["truncated"] is False
    off = r["offset"]
    assert off == 3 + len("первая строка\nвторая\n".encode("utf-8"))      # недописанная строка — в следующий раз
    assert hublog(admin, after=off)["text"] == ""
    with control_log.open("ab") as f:
        f.write("анная\nтретья\n".encode("utf-8"))
    r = hublog(admin, after=off)
    assert r["text"] == "недописанная\nтретья\n" and r["offset"] == r["size"] and r["truncated"] is False
    # файл пересоздали короче прежнего смещения — читаем с начала
    control_log.write_bytes("новый\n".encode("utf-8"))
    r = hublog(admin, after=off)
    assert r["rotated"] is True and r["start"] == 0 and r["text"] == "новый\n"


def test_hublog_utf16_from_powershell(hub, control_log):
    admin = hub["admin"]
    lines = "[2026-11-01 10:00:00] restart_hub: requested\r\n[2026-11-01 10:00:02] хаб запущен\r\n"
    control_log.write_bytes(codecs.BOM_UTF16_LE + lines.encode("utf-16-le"))
    r = hublog(admin)
    assert r["encoding"] == "utf-16-le" and r["text"] == lines and r["start"] == 2 and r["offset"] == r["size"] and r["offset"] % 2 == 0
    with control_log.open("ab") as f:
        f.write("ещё строка\r\n".encode("utf-16-le"))
    assert hublog(admin, after=r["offset"])["text"] == "ещё строка\r\n"
    odd = hublog(admin, after=r["offset"] + 1)                                    # нечётное смещение выравнивается вниз
    assert odd["start"] % 2 == 0 and odd["text"] == "ещё строка\r\n"
    # без BOM — по нулевым байтам
    control_log.write_bytes("plain ascii line\nsecond\n".encode("utf-16-le"))
    r = hublog(admin, after=0)
    assert r["encoding"] == "utf-16-le" and r["text"] == "plain ascii line\nsecond\n" and r["start"] == 0


def test_hublog_tail_and_chunk_limits(hub, control_log):
    admin = hub["admin"]
    line = "строка лога %06d\n"
    control_log.write_bytes("".join(line % i for i in range(6000)).encode("utf-8"))        # ~170 КБ
    size = control_log.stat().st_size
    r = hublog(admin)                                                            # без after — хвост 64 КБ с целой строки
    assert r["truncated"] is True and size - r["start"] <= 64 * 1024 and r["offset"] == size
    assert r["text"].startswith("строка лога ") and r["text"].endswith("005999\n")
    control_log.write_bytes("".join(line % i for i in range(12000)).encode("utf-8"))       # ~340 КБ
    size = control_log.stat().st_size
    r = hublog(admin, after=0)
    assert r["truncated"] is True and 200 * 1024 < r["offset"] <= 256 * 1024 and r["text"].endswith("\n")
    rest = hublog(admin, after=r["offset"])
    assert rest["offset"] == size and rest["truncated"] is False
    assert (r["text"] + rest["text"]).count("\n") == 12000
    # одна огромная строка: отдаётся по частям, кусок не разрезает многобайтовый символ
    control_log.write_bytes(("a" + "ж" * 200000 + "\n").encode("utf-8"))
    a = hublog(admin, after=0)
    b = hublog(admin, after=a["offset"])
    assert a["truncated"] is True and a["offset"] % 2 == 1 and b["offset"] == b["size"]
    assert "�" not in a["text"] + b["text"] and a["text"] + b["text"] == "a" + "ж" * 200000 + "\n"


def test_hublog_redacts_hub_secrets(hub, control_log):
    admin = hub["admin"]
    sky_key = "Zq" + uuid.uuid4().hex + "Xy"                                     # точное значение, без узнаваемого префикса
    assert admin.call("/api/sky/key", {"agent_id": "gpt_api", "key": sky_key})[0] == 200
    try:
        session = admin.token
        control_log.write_text("ключ %s\nсессия %s\napi sk-proj-%s\nобычная строка\n" % (sky_key, session, uuid.uuid4().hex), encoding="utf-8")
        text = hublog(admin)["text"]
        assert sky_key not in text and session not in text and "sk-proj-" not in text
        assert text.count("<секрет кластера скрыт>") == 2 and "обычная строка" in text
        assert sky_key in control_log.read_text(encoding="utf-8")              # сам файл не меняется
    finally:
        admin.call("/api/sky/key", {"agent_id": "gpt_api", "key": ""})


def test_admin_settings_reset_keeps_mcp_restrictions(hub, mcp_on):
    # ревью 01.11: сброс настроек (маршрут обычного admin) снимал выключенные супер-админом инструменты и лимит
    admin = hub["admin"]
    try:
        assert admin_mcp(hub, "set_tools", disabled_tools=["code_run_command"])[0] == 200
        assert admin_mcp(hub, "set_rate", rate_per_min=33)[0] == 200
        st, r = admin.call("/api/settings/reset", {"section": "mcp"})
        assert st == 403, r
        s = admin_mcp(hub, "status")[1]
        assert s["disabled_tools"] == ["code_run_command"] and s["rate_per_min"] == 33 and s["enabled"] is True
    finally:
        admin_mcp(hub, "set_tools", disabled_tools=[])
        admin_mcp(hub, "set_rate", rate_per_min=120)


def test_hublog_rejects_non_ascii_digits(hub, control_log):
    for bad in ("%C2%B2", "%D9%A3", "1e3", "-1", "9" * 16):
        assert hub["admin"].call("/api/hublog?src=control&after=" + bad)[0] == 400, bad


# ---- права выданного токена без перевыпуска ---------------------------------------------------

def test_store_set_scopes_validation(tmp_path):
    store = mcp.TokenStore(tmp_path / "t.json")
    rec, _ = store.issue("x")
    old, new = store.set_scopes(rec["id"], ["code", "read", "read"])
    assert old == ["read"] and new["scopes"] == ["code", "read"]
    assert mcp.TokenStore(tmp_path / "t.json").list()[0]["scopes"] == ["code", "read"]          # сохранено на диск
    for bad in ([], ["root"], "read", None):
        with pytest.raises(ValueError):
            store.set_scopes(rec["id"], bad)
    assert store.set_scopes("mt_nope", ["read"]) is None


def test_set_scopes_applies_on_next_call(gw):
    names = tool_names(gw)
    assert "hub_read_file" not in names
    gw["gw"].tokens.set_scopes(gw["rec"]["id"], ["read", "hub_edit"])
    assert "hub_read_file" in tool_names(gw)                         # тот же токен, без перевыпуска
    gw["gw"].tokens.set_scopes(gw["rec"]["id"], ["hub_edit"])
    assert "blackfox_list_nodes" not in tool_names(gw)                # отнятое право — сразу


def test_hub_set_scopes_roles_and_audit(hub, mcp_on):
    tid = mcp_on["id"]
    assert admin_mcp(hub, "set_scopes", id=tid, scopes=[])[0] == 400
    assert admin_mcp(hub, "set_scopes", id=tid, scopes=["root"])[0] == 400
    assert admin_mcp(hub, "set_scopes", id="mt_nope", scopes=["read"])[0] == 404
    assert hub["user"].call("/api/mcp/admin", {"action": "set_scopes", "id": tid, "scopes": ["read", "hub_edit"]})[0] == 403
    st, r = admin_mcp(hub, "set_scopes", id=tid, scopes=["read", "code"])
    if st == 403:                                                     # без недавнего пароля повышение отклоняется
        assert r.get("error") == "stepup_required"
    else:
        assert st == 200 and next(t for t in r["tokens"] if t["id"] == tid)["scopes"] == ["code", "read"]
        assert any(e["event"] == "mcp_token_scopes" and tid in e["detail"] for e in r["recent"])
        st, r = admin_mcp(hub, "set_scopes", id=tid, scopes=["read"])   # понижение
        assert st == 200 and next(t for t in r["tokens"] if t["id"] == tid)["scopes"] == ["read"]
