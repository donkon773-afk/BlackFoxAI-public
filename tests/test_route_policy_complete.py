"""Bastion Э1 (ADR L7, §5.2 п.6): ROUTE_POLICY — единая таблица «метод + путь → класс доступа», отказ по умолчанию.
Тест перечисляет маршруты, которые хаб действительно обрабатывает (POST_ROUTES, ветки do_GET и sky_get, MCP, синапс,
/lab, статика web/), и падает, если какой-то из них не классифицирован или в таблице осталась строка без обработчика.
Прежние наборы ворот (ADMIN_ROUTES, SUPER_ADMIN_ROUTES, STEPUP_ROUTES, AUTH_FREE) сверяются с эталоном: таблица —
рефакторинг классификации, а не изменение прав. Живая копия хаба: маршрута нет — не 200; класс маршрута действует."""
import inspect
import os
import re

import pytest

import hub_server as hs
import blackfox_mcp as mcplib
import synapse_proxy as synapse
from _e1 import http, seed_passwords, spawn, write_config

# эталон прав до таблицы (HEAD Э0 + /api/security/enforce_login части А Э1)
GOLD_ADMIN = {"/api/node/toggle", "/api/node/update", "/api/node/set_model", "/api/node/reset_prompt", "/api/node/probe",
              "/api/settings", "/api/settings/reset", "/api/role/save", "/api/role/delete",
              "/api/client/forget", "/api/admin/exec", "/api/admin/ask", "/api/admin/whitelist",
              "/api/admin/connect", "/api/admin/discover", "/api/models/download", "/api/models/download/cancel",
              "/api/sky/desk/cancel", "/api/code", "/api/studio", "/api/console/ask", "/api/console/cancel", "/api/usage/snapshot",
              "/api/usage/snapshot_delete", "/api/cognitive/run", "/api/cognitive/status", "/api/cognitive/cancel",
              "/api/cognitive/nodes", "/api/cognitive/calibrate"}
GOLD_STEPUP = {"/api/terminal/exec", "/api/tools/exec", "/api/node/add", "/api/node/delete", "/api/node/agent_update",
               "/api/security/agent_check", "/api/security/agent_secret", "/api/security/update",
               "/api/sky/key", "/api/sky/test", "/api/sky/cli", "/api/security/resume"}
GOLD_SUPER = GOLD_STEPUP | {"/api/admin/ban", "/api/admin/unban", "/api/admin/bans", "/api/logs", "/api/logs/test",
                            "/api/auth/password", "/api/auth/sessions", "/api/auth/revoke", "/api/security/tls",
                            "/api/security/audit", "/api/security/shield", "/api/security/synapse", "/api/devai/snapshot",
                            "/api/devai/proposal", "/api/devai/template", "/api/mcp/admin", "/api/tools/approve",
                            "/api/security/install_token", "/api/security/pair_code", "/api/sky/desk/token",
                            "/api/security/halt", "/api/security/node_off", "/api/security/enforce_login"}
GOLD_AUTH_FREE = {"/api/auth/status", "/api/auth/login", "/api/auth/setup", "/api/node/pair", "/api/sky/desk",
                  "/api/sky/desk/claim", "/api/sky/desk/answer", mcplib.ENDPOINT}
# GET-маршруты, роль которых раньше проверял сам обработчик do_GET / sky_get
GOLD_GET_ADMIN = {"/api/terminal", "/api/console/jobs", "/api/usage", "/api/sky/status", "/api/sky/ledger",
                  "/api/models/downloads", "/api/models/hf_search", "/api/models/hf_files", "/api/admin/overview",
                  "/api/admin/whitelist", "/api/admin/node"}

SERVICE_ROUTES = {("GET", mcplib.ENDPOINT), ("POST", mcplib.ENDPOINT), ("DELETE", mcplib.ENDPOINT),
                  ("POST", synapse.SERVICE_PATH)}
LAB_ROUTES = {("GET", "/lab"), ("GET", "/lab/*")} | {(m, "/lab/api/*") for m in ("GET", "POST", "PUT", "DELETE")}


def _get_branches(fn):
    """Пути веток диспетчера: path == "…", path in ("…", …), path.startswith("…") → «…*»."""
    src = inspect.getsource(fn)
    out = set(re.findall(r'\bpath == "([^"]+)"', src))
    for group in re.findall(r'\bpath in \(([^)]*)\)', src):
        out |= set(re.findall(r'"([^"]+)"', group))
    out |= {p + "*" for p in re.findall(r'\bpath\.startswith\("([^"]+)"\)', src)}
    return out


def handled_routes():
    """Все (метод, путь|шаблон), которые хаб реально обрабатывает."""
    routes = {("POST", p) for p in hs.POST_ROUTES}
    routes |= {("GET", p) for p in _get_branches(hs.RequestHandler.do_GET)}
    routes |= {("GET", p) for p in _get_branches(hs.sky_get) if p != "/api/sky/*"}
    routes -= {("GET", "/api/sky/*")}           # префикс диспетчера: сами маршруты Sky — ветки sky_get
    routes |= SERVICE_ROUTES | LAB_ROUTES
    return routes


def _probe(path):
    return path[:-1] + "probe" if path.endswith("*") else path


def test_every_handled_route_is_classified():
    missing = []
    for m, p in sorted(handled_routes()):
        rule = hs.route_rule(m, _probe(p))
        if not rule or rule[1] not in hs.ROUTE_CLASSES:
            missing.append("%s %s" % (m, p))
        elif p.endswith("*"):
            assert (m, p) in hs.ROUTE_POLICY, "шаблон %s %s должен быть строкой таблицы" % (m, p)
    assert not missing, "неклассифицированные маршруты (добавьте в ROUTE_POLICY): %s" % missing


def test_no_stale_policy_rows():
    handled = handled_routes()
    stale = sorted("%s %s" % k for k in hs.ROUTE_POLICY
                   if k[1] != hs.WEB_STATIC and k not in handled)
    assert not stale, "строки ROUTE_POLICY без обработчика: %s" % stale
    assert set(hs.ROUTE_POLICY.values()) <= set(hs.ROUTE_CLASSES)


def test_every_web_file_is_public_static():
    root = hs.WEB_DIR
    seen = 0
    for d, _, files in os.walk(root):
        for f in files:
            rel = os.path.relpath(os.path.join(d, f), root).replace(os.sep, "/")
            for m in ("GET", "HEAD"):
                assert hs.route_rule(m, "/" + rel) == (hs.WEB_STATIC, hs.R_PUBLIC), rel
            seen += 1
    assert seen > 10 and hs.route_rule("GET", "/") == (hs.WEB_STATIC, hs.R_PUBLIC)
    for bad in ("/nope.js", "/../hub_server.py", "/%2e%2e/hub_server.py", "/data/secrets.json", "/api/nope"):
        assert hs.route_rule("GET", bad) is None, bad


def test_refactor_keeps_rights():
    # после таблицы добавлены маршруты admin: среда моделей, реестр настроек, агентные системы (только чтение очищенной телеметрии)
    assert hs.ADMIN_ROUTES == GOLD_ADMIN | {"/api/models/runtime", "/api/settings/registry", "/api/agents"}
    assert hs.route_rule("POST", "/api/work") == ("/api/work", hs.R_USER)
    assert hs.SUPER_ADMIN_ROUTES == GOLD_SUPER
    assert hs.STEPUP_ROUTES == GOLD_STEPUP
    assert hs.AUTH_FREE == GOLD_AUTH_FREE
    assert {p for (m, p), c in hs.ROUTE_POLICY.items() if m == "GET" and c == hs.R_ADMIN} == GOLD_GET_ADMIN
    assert {p for (m, p), c in hs.ROUTE_POLICY.items() if m == "GET" and c == hs.R_SUPER} == {"/api/hublog"}
    # открытые без входа — только вход, статика, ЦС контура, обновления и страницы площадки
    assert {(m, p) for (m, p), c in hs.ROUTE_POLICY.items() if c == hs.R_PUBLIC} == {
        ("GET", hs.WEB_STATIC), ("HEAD", hs.WEB_STATIC), ("GET", "/shield/info"), ("GET", "/shield/ca.crt"),
        ("GET", "/updates/*"), ("GET", "/api/auth/status"), ("POST", "/api/auth/status"), ("POST", "/api/auth/setup"),
        ("POST", "/api/auth/login"), ("GET", "/lab"), ("GET", "/lab/*")}


def test_most_specific_pattern_wins():
    assert hs.route_rule("GET", "/lab/api/tasks") == ("/lab/api/*", hs.R_USER)
    assert hs.route_rule("GET", "/lab/app.js") == ("/lab/*", hs.R_PUBLIC)
    assert hs.route_rule("POST", "/lab/index.html") is None
    assert hs.route_rule("GET", "/api/threads/abc") == ("/api/threads/*", hs.R_USER)
    assert hs.route_rule("GET", "/api/sky/unknown") is None
    assert hs.route_rule("PATCH", "/api/state") is None


# ---- живая копия хаба: отказ по умолчанию и классы маршрутов

SUPER, ADMIN, USER = "RouteSuper-1", "RouteAdmin-1", "RouteUser-1"


@pytest.fixture(scope="module")
def live(tmp_path_factory):
    data = tmp_path_factory.mktemp("routes")
    write_config(data, {"enabled": True})
    seed_passwords(data, super_admin=SUPER, admin=ADMIN, user=USER)
    hub = spawn(data)
    sess = {}
    for name, pw in (("super", SUPER), ("admin", ADMIN), ("user", USER)):
        st, r, _ = http(hub["base"], "/api/auth/login", {"password": pw})
        assert st == 200, r
        sess[name] = {"X-BF-Auth": r["token"]}
    assert http(hub["base"], "/api/state", headers=sess["admin"])[1]["you"]["role"] == "admin"
    yield hub, sess
    hub["proc"].kill()


def test_no_route_is_denied(live):
    hub, sess = live
    b, sup = hub["base"], sess["super"]
    assert http(b, "/api/state", headers=sup)[0] == 200
    assert http(b, "/")[0] == 200 and http(b, "/app.js")[0] == 200
    for path in ("/api/nope", "/api/sky/nope", "/api/execute", "/nope.js", "/hub_server.py", "/data/secrets.json"):
        assert http(b, path, headers=sup)[0] == 404, path                      # GET
    assert http(b, "/api/nope", {}, headers=sup)[0] == 404                       # POST
    assert http(b, "/index.html", {}, headers=sup)[0] == 404
    for m in ("PUT", "DELETE", "PATCH"):
        assert http(b, "/api/state", {}, headers=sup, method=m)[0] == 501, m
    assert http(b, "/api/state", headers=sup, method="HEAD")[0] == 404
    assert http(b, "/", method="HEAD")[0] == 200
    assert http(b, "/lab/index.html", {}, headers=sup)[0] in (404, 405)            # страницы площадки — только GET
    assert http(b, "/api/nope")[0] == 401                                          # без входа — как раньше, 401


def test_route_classes_are_enforced(live):
    hub, sess = live
    b = hub["base"]
    for (m, p), cls in sorted(hs.ROUTE_POLICY.items()):
        if p.endswith("*") or p == hs.WEB_STATIC or m not in ("GET", "POST") or cls in (hs.R_PUBLIC, hs.R_SERVICE):
            continue
        body = {} if m == "POST" else None
        if p in ("/api/auth/logout", "/api/speedtest"):
            continue                                # выход гасит сессию теста; замер шлёт мегабайт
        assert http(b, p, body)[0] == 401, "без входа: %s %s" % (m, p)
        if cls in (hs.R_ADMIN, hs.R_SUPER, hs.R_STEPUP):
            st, r, _ = http(b, p, body, headers=sess["user"])
            assert st == 403, "user: %s %s -> %s %s" % (m, p, st, r)
        if cls in (hs.R_SUPER, hs.R_STEPUP):
            st, r, _ = http(b, p, body, headers=sess["admin"])
            assert st == 403 and r.get("error") == "Доступно только супер-админу", "admin: %s %s -> %s %s" % (m, p, st, r)
    # прежние ответы обработчиков сохранены: GET admin — «admin only», POST admin — «Доступно только администратору»
    assert http(b, "/api/terminal", headers=sess["user"])[1] == {"error": "admin only"}
    assert http(b, "/api/terminal", headers=sess["admin"])[0] == 200
    assert http(b, "/api/node/toggle", {}, headers=sess["user"])[1]["error"] == "Доступно только администратору"
    assert http(b, "/api/hublog", headers=sess["super"])[0] == 200
    st, r, _ = http(b, "/api/security/resume", {}, headers=sess["super"])          # step-up — после ворот класса
    assert st == 403 and r.get("error") == "stepup_required", r
