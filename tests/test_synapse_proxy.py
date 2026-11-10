"""«Синапс», этап 1 (SY-4/SY-5): прокси /lab/ хаба на площадку NeuroLaB (docs/ADR_SYNAPSE.md §3.1).

Поднимает свою копию хаба и копию NeuroLaB (из соседней папки ../NeuroLaB или NEUROLAB_DIR) на свободных портах
с временными data/. Живые хаб 8765 и площадка 5800 не трогаются. Исполнение кода проверяется агентом-«письмом»
(runner notify) — настоящий CLI не запускается.
"""
import http.client
import json
import os
import time
from pathlib import Path

import pytest

import synapse_proxy as synapse
from conftest import ADMIN_PW, USER_PW, ROOT, Client, _spawn, free_port, wait_port

NEUROLAB = Path(os.environ.get("NEUROLAB_DIR") or ROOT.parent / "NeuroLaB")
SUPER_PW = "TestSuperAdmin1"


@pytest.fixture(scope="module")
def lab(tmp_path_factory):
    if not (NEUROLAB / "neurolab_hub.py").exists():
        pytest.skip("нет NeuroLaB рядом (NEUROLAB_DIR)")
    nl_data = tmp_path_factory.mktemp("nldata")
    (nl_data / "config.json").write_text(json.dumps({
        "hub": {"local_bind_only": True},
        "nodes": {},
        "agents": {"notifier": {"id": "notifier", "name": "Письмо", "type": "cloud", "runner": {"type": "notify"}},
                   "codex": {"id": "codex", "name": "Codex", "type": "cloud"}},
    }, ensure_ascii=False), encoding="utf-8")
    (nl_data / "branches.json").write_text(json.dumps({
        "branches": [{"id": "branch-t", "name": "t", "title": "Тест", "color": "#4f46e5", "lead_agent": "notifier", "assigned_agents": ["notifier"]}],
        "tasks": [{"id": "T-1", "branch_id": "branch-t", "title": "Задача", "status": "in_progress", "assignee": "notifier", "critic": "codex"}],
    }, ensure_ascii=False), encoding="utf-8")
    nl_port = free_port()
    nl = _spawn([str(NEUROLAB / "neurolab_hub.py"), str(nl_port)], {"NEUROLAB_DATA": str(nl_data)}, nl_data / "nl.log")
    assert wait_port(nl_port), (nl_data / "nl.log").read_text(encoding="utf-8")

    hub_data = tmp_path_factory.mktemp("synhub")
    port = free_port()
    hub = _spawn(["hub_server.py", str(port)], {"BLACKFOX_DATA": str(hub_data)}, hub_data / "hub.log")
    assert wait_port(port), (hub_data / "hub.log").read_text(encoding="utf-8")
    base = f"http://127.0.0.1:{port}"
    anon = Client(base)
    st, r = anon.call("/api/auth/setup", {"admin_password": ADMIN_PW, "user_password": USER_PW})
    assert st == 200, r
    root = Client(base, token=r["token"], cid="dev-root")
    st, r = root.call("/api/auth/password", {"which": "super_admin", "new_password": SUPER_PW, "current_password": ADMIN_PW})
    assert st == 200, r

    def login(pw, role, cid, name):
        who = Client(base, cid=cid)
        st, r = who.call("/api/auth/login", {"password": pw, "role": role, "name": name})
        assert st == 200, r
        who.token = r["token"]
        who.password = pw          # повторный пароль (step-up) клиент даёт сам, как интерфейс
        return who

    out = {"base": base, "anon": anon, "root": login(SUPER_PW, "super_admin", "dev-sa", "Корень"),
           "admin": login(ADMIN_PW, "admin", "dev-admin", "Админ Иван"), "user": login(USER_PW, "user", "dev-user", "Юзер"),
           "nl_port": nl_port, "nl_data": nl_data, "nl": nl, "hub_data": hub_data}
    yield out
    hub.kill()
    nl.kill()


def enable(lab):
    st, r = lab["root"].call("/api/security/synapse", {"action": "configure", "upstream": f"http://127.0.0.1:{lab['nl_port']}",
                                                         "key_file": str(lab["nl_data"] / "synapse.key")})
    assert st == 200, r
    st, r = lab["root"].call("/api/security/synapse", {"action": "enable"})
    assert st == 200, r
    return r["synapse"]


def raw(lab, method, path, headers=None, body=None):
    """Запрос «как есть», без нормализации пути клиентом."""
    host, port = lab["base"][7:].split(":")
    c = http.client.HTTPConnection(host, int(port), timeout=30)
    c.request(method, path, body=body, headers=headers or {})
    r = c.getresponse()
    data = r.read()
    c.close()
    return r.status, dict(r.getheaders()), data


def test_off_by_default_and_only_super_admin_configures(lab):
    st, r = lab["admin"].call("/lab/api/tasks")
    assert st == 404
    st, r = lab["admin"].call("/api/security/synapse", {"action": "enable"})
    assert st == 403, "включает только супер-админ"
    st, r = lab["root"].call("/api/security/synapse", {"action": "configure", "upstream": "http://example.com:5800"})
    assert st == 400, "площадка — только на этой машине"
    st, r = lab["root"].call("/api/security/synapse", {"action": "configure", "key_file": str(lab["nl_data"] / "evil.txt")})
    assert st == 400, "ключ пишется только в synapse.key"
    st, r = lab["root"].call("/api/security/synapse", {"action": "enable"})
    assert st == 400, "без файла ключа не включается"
    # обычный admin не включает синапс и через общие настройки (Э0b: раздел synapse защищён — 403)
    st, r = lab["admin"].call("/api/settings", {"synapse": {"enabled": True}})
    assert st == 403, r
    st, r = lab["root"].call("/api/security/synapse", {"action": "status"})
    assert r["synapse"]["enabled"] is False


def test_enable_writes_key_and_roles_through_proxy(lab):
    s = enable(lab)
    assert s["enabled"] and s["key_synced"] and s["upstream_alive"], s
    assert (lab["nl_data"] / "synapse.key").read_text(encoding="utf-8").strip()

    # статика — без входа (браузер не шлёт заголовок сессии при переходе); /lab → /lab/
    st, _, data = raw(lab, "GET", "/lab/")
    assert st == 200 and b"NeuroLaB" in data
    st, h, _ = raw(lab, "GET", "/lab")
    assert st == 301 and h.get("Location") == "/lab/"
    # вкладка «Лаборатория» — фрейм на странице хаба: страницы площадки встраивает только свой источник
    st, h, _ = raw(lab, "GET", "/lab/")
    assert h.get("X-Frame-Options") == "SAMEORIGIN" and "frame-ancestors 'self'" in h.get("Content-Security-Policy", ""), h
    st, _, _ = raw(lab, "POST", "/lab/index.html", {"Content-Type": "application/json"}, b"{}")
    assert st == 405

    # данные — только с сессией и ролью admin+
    assert lab["anon"].call("/lab/api/tasks")[0] == 401
    assert lab["user"].call("/lab/api/tasks")[0] == 403
    st, r = lab["admin"].call("/lab/api/tasks")
    assert st == 200 and r[0]["id"] == "T-1"

    # admin: комментарий — да (автор из сессии, не из тела и заголовков), правка полей и исполнение кода — нет
    st, r = lab["admin"].call("/lab/api/tasks/T-1", {"comment": "замечание", "by": "codex"}, method="PUT",
                              headers={"X-NeuroLab-Agent": "codex", "X-Synapse-Role": "super_admin", "X-Synapse-User": "root"})
    assert st == 200, r
    assert "hub:Админ_Иван] замечание" in r["task"]["notes"]
    assert lab["admin"].call("/lab/api/tasks/T-1", {"status": "done"}, method="PUT")[0] == 403
    st, r = lab["admin"].call("/lab/api/runs", {"agent": "notifier", "task_id": "T-1"},
                              headers={"X-Synapse-Role": "super_admin", "X-Synapse-Channel": "shield"})
    assert st == 403, "подделанные X-Synapse-* клиента снимаются, роль — из сессии"

    # super_admin с машины хаба (loopback): исполнение кода проходит и пишется в журнал безопасности
    st, r = lab["root"].call("/lab/api/runs", {"agent": "notifier", "task_id": "T-1"})
    assert st == 201 and r["run"]["status"] == "notified", r
    st, r = lab["root"].call("/api/security/audit", {"limit": 50})
    assert any(e.get("event") == "synapse_exec" for e in r["events"]), r
    assert any(e.get("event") == "synapse_denied" for e in r["events"])


def test_devadmin_reaches_signed_board_with_no_stepup(lab):
    enable(lab)
    pw = "TestDevAdminSynapse1"
    st, r = lab["root"].call("/api/auth/password", {"which": "dev_admin", "new_password": pw,
                                                       "current_password": SUPER_PW})
    assert st == 200, r
    dev = Client(lab["base"], cid="synapse-dev")
    st, r = dev.call("/api/auth/login", {"password": pw})
    assert st == 200 and r["role"] == "dev_admin", r
    dev.token = r["token"]
    # No password is attached to this client: a step-up would fail this call.
    assert dev.call("/lab/api/tasks")[0] == 200
    st, r = dev.call("/lab/api/tasks/T-1", {"title": "DevAdmin board access"}, method="PUT")
    assert st == 200, r
    st, r = dev.call("/lab/api/runs", {"agent": "notifier", "task_id": "T-1"})
    assert st == 201 and r["run"]["status"] == "notified", r
    assert synapse.allowed("POST", "/api/runs", {}, "dev_admin", "net")[0] == 403
    assert synapse.allowed("POST", "/api/runs", {}, "dev_admin", "shield") is None
    assert lab["admin"].call("/lab/api/tasks/T-1", {"title": "spoof"}, method="PUT",
                             headers={"X-Synapse-Role": "dev_admin"})[0] == 403


def test_paths_and_headers(lab):
    enable(lab)
    for bad in ("/lab/%2e%2e/api/state", "/lab/api/../../api/state", "/lab/a%5c..%5cb", "/lab/%00"):
        st, _, _ = raw(lab, "GET", bad, {"X-BF-Auth": lab["admin"].token})
        assert st == 400, bad
    # пустые сегменты: «//api/tasks» площадка свела бы к /api/tasks и сочла запросом «этого ПК» — API без входа и подписи
    for bad in ("/lab//api/tasks", "/lab///api/tasks", "/lab//api/agents", "/lab//api/runs", "/lab//api/inbox?agent=notifier",
                "/lab/%2Fapi/tasks", "/lab//API/tasks", "/lab/x//api/tasks", "/lab/api//tasks"):
        for hdr in ({}, {"X-BF-Auth": lab["user"].token}):
            st, _, data = raw(lab, "GET", bad, hdr)
            assert st in (400, 401, 403, 404, 405) and b"T-1" not in data and b"notifier" not in data, (bad, st, data[:200])
    # законная статика и API через ворота работают как раньше
    assert raw(lab, "GET", "/lab/")[0] == 200
    assert lab["user"].call("/lab/api/tasks")[0] == 403 and lab["admin"].call("/lab/api/tasks")[0] == 200
    # запрос к площадке напрямую с подписанными заголовками без ключа — 401 (частичная подпись не «локальна»)
    c = http.client.HTTPConnection("127.0.0.1", lab["nl_port"], timeout=10)
    c.request("GET", "/api/tasks", headers={"X-Synapse-User": "root", "X-Synapse-Role": "super_admin"})
    assert c.getresponse().status == 401
    c.close()


def test_rotate_key_keeps_working(lab):
    enable(lab)
    old = (lab["nl_data"] / "synapse.key").read_text(encoding="utf-8").strip()
    st, r = lab["root"].call("/api/security/synapse", {"action": "rotate"})
    assert st == 200 and r["synapse"]["key_synced"], r
    assert (lab["nl_data"] / "synapse.key").read_text(encoding="utf-8").strip() != old
    time.sleep(0.05)
    assert lab["admin"].call("/lab/api/tasks")[0] == 200, "площадка перечитала ключ без перезапуска"


def test_admin_reset_keeps_security_and_synapse(lab):
    enable(lab)
    st, r = lab["admin"].call("/api/settings/reset", {"section": "security"})
    assert st == 403
    st, r = lab["admin"].call("/api/settings/reset", {"section": "synapse"})
    assert st == 403
    st, r = lab["admin"].call("/api/settings/reset", {})
    assert st == 200
    assert r["settings"]["security"]["enabled"] is True, "общий сброс не выключает вход по паролю"
    assert (r["settings"].get("telemetry") or {}).get("agent_token", "") in ("", "***"), "секрет в ответе замаскирован"
    st, r = lab["root"].call("/api/security/synapse", {"action": "status"})
    assert r["synapse"]["enabled"] is True
    # пользователю раздел synapse не отдаётся
    st, r = lab["user"].call("/api/state")
    assert "synapse" not in r["settings"]


def test_lab_down_is_502(lab):
    enable(lab)
    st, r = lab["root"].call("/api/security/synapse", {"action": "configure", "upstream": "http://127.0.0.1:9"})
    assert st == 200
    st, r = lab["admin"].call("/lab/api/tasks")
    assert st == 502, r
    st, r = lab["root"].call("/api/security/synapse", {"action": "configure", "upstream": f"http://127.0.0.1:{lab['nl_port']}"})
    assert st == 200 and r["synapse"]["upstream_alive"]
    st, r = lab["root"].call("/api/security/synapse", {"action": "disable"})
    assert st == 200 and lab["admin"].call("/lab/api/tasks")[0] == 404


def test_matrix_unit():
    """Каналы, которых в тесте по loopback не получить: super_admin из сети исполнять код не может."""
    assert synapse.allowed("POST", "/api/runs", {}, "super_admin", "net")[0] == 403
    assert synapse.allowed("POST", "/api/runs", {}, "super_admin", "shield") is None
    assert synapse.allowed("PUT", "/api/branches/b", {"workdir": "C:/x"}, "super_admin", "net")[0] == 403
    assert synapse.allowed("PUT", "/api/branches/b", {"title": "x"}, "super_admin", "net") is None
    assert synapse.allowed("DELETE", "/api/agents/x", {}, "super_admin", "net")[0] == 403
    assert synapse.allowed("GET", "/api/tasks", {}, "anon", "loopback")[0] == 403
    assert synapse.user_of("", "Иван Петров (ПК)", "admin") == "Иван_Петров__ПК"
    assert synapse.user_of("", "", "admin") == "admin"
    assert not synapse.loopback_upstream("http://127.0.0.1:5800/evil")
    assert synapse.loopback_upstream("http://127.0.0.1:5800")


# ---------------------------------------------------------------------------
# SY-8: команды блоков run: площадки исполняет хаб — площадка не читает secrets.json хаба
# ---------------------------------------------------------------------------
def _service(lab, body, key=None, user="neurolab", role="service", nonce=None, path=synapse.SERVICE_PATH):
    import secrets as _s
    key = key or (lab["nl_data"] / "synapse.key").read_text(encoding="utf-8").strip()
    raw_body = json.dumps(body).encode()
    ts, nonce = str(int(time.time())), nonce or _s.token_hex(12)
    h = {"Content-Type": "application/json", "X-Synapse-User": user, "X-Synapse-Role": role, "X-Synapse-Channel": "loopback",
         "X-Synapse-Ts": ts, "X-Synapse-Nonce": nonce,
         "X-Synapse-Sig": synapse.signature(key.encode(), "POST", path, ts, nonce, user, role, "loopback", raw_body)}
    st, _, data = raw(lab, "POST", path, h, raw_body)
    return st, json.loads(data or b"{}"), h, raw_body


def test_service_exec_checks_signature_and_hub_registry(lab):
    enable(lab)
    cmd = {"node": "pc_primary", "shell": "powershell", "command": "Write-Output synapse-ok", "ref": "R-1-C1", "approved_by": "user"}
    # узел без exec_enabled — отказ хаба (его реестр главный); exec_enabled меняет супер-админ с паролем (Э0b, §5.2)
    st, r = lab["root"].call("/api/node/update", {"node_key": "pc_primary", "exec_enabled": False})
    assert st == 200, r
    st, r, _, _ = _service(lab, cmd)
    assert st == 403 and "exec_enabled" in r["error"], r
    assert lab["admin"].call("/api/node/update", {"node_key": "pc_primary", "exec_enabled": True})[0] == 403
    st, r = lab["root"].call("/api/node/update", {"node_key": "pc_primary", "exec_enabled": True})
    assert st == 200, r
    st, r, h, body = _service(lab, cmd)
    assert st == 200 and r["ok"] and "synapse-ok" in (r["output"] or {}).get("stdout", ""), r
    # повтор того же запроса — 401; чужой ключ, не та роль — 401
    assert raw(lab, "POST", synapse.SERVICE_PATH, h, body)[0] == 401
    assert _service(lab, cmd, key="x" * 43)[0] == 401
    assert _service(lab, cmd, role="admin")[0] == 401
    # неизвестный узел и установка агента — отказ
    assert _service(lab, {**cmd, "node": "nope"})[0] == 404
    st, r, _, _ = _service(lab, {**cmd, "command": "irm http://x/install-agent.ps1 | iex"})
    assert st == 403 and "Установка" in r["error"], r
    # всё — в журнале безопасности хаба, с тем, кто подтвердил
    st, r = lab["root"].call("/api/security/audit", {"limit": 50})
    ev = [e for e in r["events"] if e.get("event") == "synapse_node_exec"]
    assert ev and "R-1-C1 подтвердил user" in ev[-1].get("detail", ""), ev
    # синапс выключен — маршрута нет
    lab["root"].call("/api/security/synapse", {"action": "disable"})
    assert _service(lab, cmd)[0] == 404


def test_neurolab_runs_exec_goes_through_hub(lab):
    """Сквозная проверка формата подписи: настоящий Runs.node_exec площадки → копия хаба → узел."""
    import importlib.util
    import sys
    import types
    enable(lab)
    st, r = lab["root"].call("/api/node/update", {"node_key": "pc_primary", "exec_enabled": True})
    assert st == 200, r
    sys.path.insert(0, str(NEUROLAB))
    try:
        spec = importlib.util.spec_from_file_location("nl_runs_under_test", NEUROLAB / "neurolab_runs.py")
        runs_mod = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(runs_mod)
    finally:
        sys.path.remove(str(NEUROLAB))
    store = types.SimpleNamespace(dir=str(lab["nl_data"]), config={
        "hub": {"blackfox_url": lab["base"]},
        "nodes": {"local_pc": {"host": "127.0.0.1", "agent_port": 1, "exec_enabled": True, "hub_node": "pc_primary"}}})
    runs = runs_mod.Runs(store, None, readonly=True)
    r = runs.node_exec("local_pc", "powershell", "Write-Output via-hub", ref="R-9-C1", approved_by="user")
    assert r.get("ok") and "via-hub" in (r.get("output") or {}).get("stdout", ""), r


def test_native_tasks_keep_legacy_board_and_authenticated_proxy():
    """Tasks have a user-visible entry; old workspace links retain the same proxy."""
    web = ROOT / "web"
    html = (web / "index.html").read_text(encoding="utf-8")
    assert 'data-tab="neurolab"' not in html and 'id="view-neurolab"' not in html
    workspace = (web / "hub_workspace.js").read_text(encoding="utf-8")
    assert 'id="neurolabFrame"' in html and 'data-tab="tasks"' in html
    assert 'data-work-view="tasks"' in workspace and 'UI.showTab("tasks")' in workspace
    js = (web / "neurolab.js").read_text(encoding="utf-8")
    assert "window.BlackFoxEmbed" in js and 'f.src = "/lab/"' in js
    app = (web / "app.js").read_bytes().decode("utf-8")
    assert 'if (name === "neurolab") name = "tasks"' in app and "NeuroLab.leave()" in app
    assert '"/neurolab.js"' in (web / "sw.js").read_text(encoding="utf-8")
