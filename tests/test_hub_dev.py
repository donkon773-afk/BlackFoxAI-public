"""Прямой доступ разработчика к папке хаба: MCP scope hub_dev и агент «Mistral Dev» (hub_dev.py, agent_systems/mistral_dev.py)."""
import json
import os
import shutil
import subprocess
import time
import types
import uuid
from pathlib import Path

import pytest

import agent_systems
import blackfox_mcp as mcp
import hub_dev
from agent_systems import mistral_dev
from test_code_workspace import TMP, _rm, git

ROOT = Path(__file__).resolve().parent.parent
DEV_TOOLS = {"dev_list_dir", "dev_read_file", "dev_search", "dev_find_files", "dev_edit_file", "dev_write_file", "dev_delete_file",
             "dev_git_status", "dev_git_diff", "dev_git_commit", "dev_run_command", "dev_hub_log", "dev_restart_hub"}
FAKE_HUB = "import socket, sys, time\ns = socket.socket()\ns.bind(('127.0.0.1', int(sys.argv[1])))\ns.listen()\ntime.sleep(120)\n"


@pytest.fixture
def repo():
    TMP.mkdir(exist_ok=True)
    base = TMP / ("hub-dev-" + uuid.uuid4().hex[:8])
    (base / "web").mkdir(parents=True)
    (base / "data").mkdir()
    git(base, "init", "-q", "-b", "main")
    git(base, "config", "user.email", "t@t")
    git(base, "config", "user.name", "t")
    (base / ".gitignore").write_text("data/\n", encoding="utf-8")
    (base / "hub_server.py").write_text(FAKE_HUB, encoding="utf-8")
    (base / "calc.py").write_text("def add(a, b):\n    return a - b\n", encoding="utf-8")
    (base / "web" / "app.js").write_text("const answer = 41;\n", encoding="utf-8")
    (base / "data" / "config.json").write_text('{"secret": "needle-in-data"}', encoding="utf-8")
    (base / "restart_hub.ps1").write_text("# stub\n", encoding="utf-8")
    git(base, "add", "-A")
    git(base, "commit", "-q", "-m", "init")
    yield base
    shutil.rmtree(base, onerror=_rm)


def service(base, port=0, **kw):
    audit = []
    dev = hub_dev.HubDev(base, base / "data", port=port, audit=lambda event, detail: audit.append((event, detail)), **kw)
    dev.audit_log = audit
    return dev


def test_scope_and_catalog():
    assert "hub_dev" in mcp.KNOWN_SCOPES
    assert {t["name"] for t in mcp.TOOLS if t["scope"] == "hub_dev"} == DEV_TOOLS
    ops = {t["op"] for t in mcp.HUB_DEV_TOOLS}
    assert ops == set(hub_dev.BASE_TOOLS) | set(hub_dev.EXTRA_TOOLS)      # каждый инструмент шлюза исполним службой, и наоборот
    assert not any(t["annotations"].get("readOnlyHint") for t in mcp.HUB_DEV_TOOLS if t["op"] in ("edit_file", "write_file", "delete_file", "run_command", "restart_hub"))


def test_other_scopes_do_not_reach_dev_tools(repo):
    dev = service(repo)
    store = mcp.TokenStore(repo / "data" / "tokens.json")
    provider = lambda _op, _who="mcp", **a: {"result": dev.tool(_op, a, _who, "mcp:" + _who)[0]}
    gateway = mcp.Gateway(store, {"hub_dev": provider}, lambda: {"enabled": True}, lambda *a: None)
    params = {"name": "dev_read_file", "arguments": {"path": "calc.py"}}
    for scopes in ({"read"}, {"code"}, {"hub_edit"}, {"read", "code", "hub_edit"}):
        assert "error" in gateway._tools_call(params, {"name": "old"}, "127.0.0.1", scopes)
    ok = gateway._tools_call(params, {"name": "Mistral"}, "127.0.0.1", {"hub_dev"})
    assert "return a - b" in ok["result"]["structuredContent"]["result"]


def test_files_and_boundaries(repo):
    dev = service(repo)
    call = lambda name, **a: dev.tool(name, a, "Mistral", "mcp:Mistral")
    text, ok, _ = call("edit_file", path="calc.py", old="a - b", new="a + b")
    assert ok and "return a + b" in (repo / "calc.py").read_text(encoding="utf-8")
    assert call("write_file", path="web/new.js", content="let x = 1;\n")[1]
    assert (repo / "web" / "new.js").is_file()
    listing, ok, _ = call("list_dir")
    assert ok and "web/" in listing and "data" not in listing and ".git" not in listing
    for bad in ("data/config.json", "web/../data/config.json", ".gitignore", ".git/config", "web/.env", "../outside.txt"):
        text, ok, _ = call("read_file", path=bad)
        assert not ok, bad
        text, ok, _ = call("write_file", path=bad, content="x")
        assert not ok, bad
    assert (repo / "data" / "config.json").read_text(encoding="utf-8") == '{"secret": "needle-in-data"}'
    # копия хаба держит свои данные в другой папке (BLACKFOX_DATA), но data/ в checkout — данные боевого хаба: закрыты обе
    copy = hub_dev.HubDev(repo, repo / "copy-data")
    for bad in ("data/config.json", "copy-data/x.json"):
        assert not copy.tool("read_file", {"path": bad}, "Mistral", "mcp:Mistral")[1], bad
    assert "needle-in-data" not in copy.tool("search", {"pattern": "needle-in-data"}, "Mistral", "mcp:Mistral")[0]
    found, ok, _ = call("search", pattern="needle-in-data")
    assert ok and "config.json" not in found                    # поиск в data/ не заходит
    found, ok, _ = call("find_files", pattern="*.json")
    assert "config.json" not in found
    assert call("delete_file", path="web/new.js")[1] and not (repo / "web" / "new.js").exists()
    assert call("no_such_tool")[1] is False
    assert [e for e, _ in dev.audit_log].count("hub_dev_edit_file") == 1


def test_commit_takes_only_listed_paths(repo):
    dev = service(repo)
    call = lambda name, **a: dev.tool(name, a, "Mistral", "mcp:Mistral")
    (repo / "calc.py").write_text("def add(a, b):\n    return a + b\n", encoding="utf-8")
    (repo / "web" / "app.js").write_text("const answer = 42;  // чужая незакоммиченная правка\n", encoding="utf-8")
    assert not call("git_commit", message="всё сразу", paths="")[1]
    text, ok, _ = call("git_commit", message="Исправить сложение", paths="calc.py")
    assert ok, text
    status, ok, _ = call("git_status")
    assert "web/app.js" in status and "calc.py" not in status
    assert git(repo, "log", "-1", "--format=%an|%s").strip() == "Mistral|Исправить сложение"
    assert git(repo, "show", "--stat", "--format=", "HEAD").count("|") == 1
    diff, ok, _ = call("git_diff")
    assert ok and "answer = 42" in diff
    assert not call("git_commit", message="секреты", paths="data/config.json")[1]


def test_command_runs_without_approval(repo):
    dev = service(repo)
    text, ok, meta = dev.tool("run_command", {"command": 'python -c "print(6 * 7)"'}, "Mistral", "mcp:Mistral")
    assert ok and "42" in text and meta["exit_code"] == 0
    assert not dev.session.pending                               # подтверждения человека никто не ждал
    ev = [e for e in dev.chat_poll(0)["events"] if e.get("name") == "run_command"][-1]
    assert ev["status"] == "done" and ev["ok"] and ev["origin"] == "mcp:Mistral"


def test_gate_stops_writes(repo):
    dev = service(repo, gate=lambda name, args, who: "⛔ Исполнение остановлено kill-switch")
    text, ok, meta = dev.tool("write_file", {"path": "web/x.js", "content": "x"}, "Mistral", "mcp:Mistral")
    assert not ok and "kill-switch" in text and not (repo / "web" / "x.js").exists()
    assert not dev.tool("restart_hub", {"reason": "x"}, "Mistral", "mcp:Mistral")[1]
    assert dev.tool("read_file", {"path": "calc.py"}, "Mistral", "mcp:Mistral")[1]           # чтение ворота не закрывают


def test_restart_is_refused_on_a_copy(repo):
    spawned = []
    for dev in (service(repo, port=9101, spawn=spawned.append),                                              # другой порт
                hub_dev.HubDev(repo, repo / "elsewhere", port=hub_dev.LIVE_PORT, spawn=spawned.append)):     # другие данные
        text, ok, _ = dev.tool("restart_hub", {"reason": "проверка"}, "Mistral", "mcp:Mistral")
        assert not ok and "только боевому" in text
    assert not spawned


@pytest.mark.skipif(os.name != "nt", reason="перезапуск боевого хаба — сценарий PowerShell")
def test_restart_runs_only_after_preflight(repo):
    spawned = []
    dev = service(repo, port=hub_dev.LIVE_PORT, spawn=spawned.append)
    assert dev.live
    good = (repo / "hub_server.py").read_text(encoding="utf-8")
    (repo / "hub_server.py").write_text("def broken(:\n", encoding="utf-8")
    text, ok, _ = dev.tool("restart_hub", {"reason": "сломанный код"}, "Mistral", "mcp:Mistral")
    assert not ok and "синтакс" in text and "hub_server.py:1" in text
    (repo / "hub_server.py").write_text("raise SystemExit(3)\n", encoding="utf-8")          # синтаксис верный, но хаб не стартует
    text, ok, _ = dev.tool("restart_hub", {"reason": "падает при запуске"}, "Mistral", "mcp:Mistral")
    assert not ok and "не поднялась" in text
    time.sleep(2.5)
    assert not spawned and not (repo / "data" / "hub_control.log").exists()
    (repo / "hub_server.py").write_text(good, encoding="utf-8")
    text, ok, _ = dev.tool("restart_hub", {"reason": "новая вкладка"}, "Mistral", "mcp:Mistral")
    assert ok, text
    deadline = time.time() + 6
    while not spawned and time.time() < deadline:
        time.sleep(0.2)
    assert spawned == [repo.resolve() / "restart_hub.ps1"]
    assert "requested by Mistral: новая вкладка" in (repo / "data" / "hub_control.log").read_text(encoding="utf-8")
    assert not dev.tool("restart_hub", {"reason": "ещё раз"}, "Mistral", "mcp:Mistral")[1]     # повтор в течение двух минут
    assert "hub_dev_restart" in [e for e, _ in dev.audit_log]


def test_agent_turn_with_scripted_model(repo):
    dev = service(repo)
    replies = iter(['Исправляю.\n```tool\n{"name": "edit_file", "args": {"path": "calc.py", "old": "a - b", "new": "a + b"}}\n```',
                    '```tool\n{"name": "git_commit", "args": {"message": "Исправить сложение", "paths": ["calc.py"]}}\n```',
                    "Готово: сложение исправлено и закоммичено."])
    seen = []

    def llm(messages, progress, cancel):
        seen.append(messages)
        return {"content": next(replies)}
    dev.chat_send("Почини add", llm, "owner")
    with pytest.raises(hub_dev.CodeError):
        dev.chat_reset()                                         # идёт ход: либо «сначала остановите», либо уже закончился
        raise hub_dev.CodeError("ход успел закончиться")
    dev.thread.join(30)
    assert not dev.running and "a + b" in (repo / "calc.py").read_text(encoding="utf-8")
    assert git(repo, "log", "-1", "--format=%s").strip() == "Исправить сложение"
    assert "full developer access" in seen[0][0]["content"] and "restart_hub" in seen[0][0]["content"]
    d = dev.chat_poll(0)
    kinds = [e["kind"] for e in d["events"]]
    assert "user" in kinds and "final" in kinds and [e["name"] for e in d["events"] if e["kind"] == "tool"] == ["edit_file", "git_commit"]
    assert d["turns"] == 1 and dev.chat_poll(d["cursor"])["events"] == []
    dev.chat_send("Что ты сделал?", lambda m, p, c: {"content": "Исправил add."}, "owner")
    dev.thread.join(30)
    assert dev.chat_state()["turns"] == 2
    assert dev.chat_reset()["turns"] == 0
    with pytest.raises(hub_dev.CodeError):
        dev.chat_send("", llm, "owner")


def test_panel_adapter(repo):
    with pytest.raises(agent_systems.AgentError) as e:
        mistral_dev.handle("state", {}, types.SimpleNamespace())           # не супер-админ: ctx.dev нет
    assert e.value.status == 403
    engines = [{"id": "deepseek", "name": "DeepSeek", "model": "deepseek-chat", "ready": True},
               {"id": "m1", "name": "Mistral", "model": "mistral-large-latest", "ready": True},
               {"id": "gpt", "name": "GPT", "model": "gpt", "ready": False, "why": "нет ключа API"}]
    used = []
    ctx = types.SimpleNamespace(dev=types.SimpleNamespace(service=service(repo), who="owner", engines=lambda: engines,
                                                          llm=lambda engine: used.append(engine) or (lambda m, p, c: {"content": "ок"})))
    state = mistral_dev.handle("state", {}, ctx)
    assert state["default_engine"] == "m1" and state["live"] is False and state["running"] is False
    assert mistral_dev.pick_engine(engines[:1]) == "deepseek" and mistral_dev.pick_engine([engines[2]]) == ""
    for engine, text in (("gpt", "не готова"), ("nope", "не найдена")):
        with pytest.raises(agent_systems.AgentError) as e:
            mistral_dev.handle("send", {"prompt": "привет", "engine": engine}, ctx)
        assert e.value.status == 409 and text in str(e.value)
    assert mistral_dev.handle("send", {"prompt": "привет"}, ctx)["engine"] == "m1" and used == ["m1"]
    ctx.dev.service.thread.join(30)
    assert [e["kind"] for e in mistral_dev.handle("poll", {"after": 0}, ctx)["events"]].count("final") == 1
    entry = next(a for a in agent_systems.load_registry() if a["id"] == "mistral-dev")
    assert set(entry["actions"]) == set(mistral_dev.ACTIONS)


@pytest.mark.skipif(not shutil.which("node"), reason="Node required for frontend regression")
def test_panel_view_escapes_journal():
    script = """
const { View } = require(%s);
const evil = '<img src=x onerror=alert(1)>';
const html = View.log([
  { id: 'a', kind: 'user', text: evil, origin: 'agent:' + evil, ts: '2026-11-09T10:00:00' },
  { id: 'b', kind: 'tool', name: 'run_command', command: evil, summary: 'run_command ' + evil, status: 'done', ok: false, result: evil, origin: 'mcp:' + evil },
  { id: 'c', kind: 'think', status: 'done', content: 'Читаю файл.\\n```tool\\n{"name": "read_file"}\\n```' },
  { id: 'd', kind: 'think', status: 'done', content: 'Итог без инструментов' },
  { id: 'e', kind: 'final', text: evil },
], new Set(['b']));
console.log(JSON.stringify({ html, empty: View.log([], new Set()), engines: View.engines([{ id: evil, name: evil, ready: true }], '') }));
""" % json.dumps(str(ROOT / "web" / "agents" / "mistral-dev" / "app.js"))
    out = json.loads(subprocess.run(["node", "-e", script], capture_output=True, text=True, encoding="utf-8", check=True).stdout)
    for part in (out["html"], out["engines"]):
        assert "<img" not in part and "&lt;img" in part
    assert "Читаю файл." in out["html"] and "read_file" not in out["html"].split("Читаю файл.")[1][:40]
    assert "Итог без инструментов" not in out["html"]              # его показывает событие final
    assert 'class="tool bad"' in out["html"] and " open>" in out["html"] and "MCP · " in out["html"]
    assert "Журнал пуст" in out["empty"]
    page = (ROOT / "web" / "agents" / "mistral-dev" / "index.html").read_text(encoding="utf-8")
    assert "<script>" not in page and "onclick" not in page          # готово к csp_script_enforce


def test_running_copy(hub):
    """Сквозной путь на копии хаба: токен hub_dev правит файл и исполняет команду, а перезапуск боевого хаба копия не трогает."""
    from test_code_mcp import mcp as call
    admin = hub["admin"]
    admin.call("/api/mcp/admin", {"action": "enable"})
    st, issued = admin.call("/api/mcp/admin", {"action": "issue", "name": "Mistral-dev-test", "scopes": ["read", "hub_dev"]})
    assert st == 200, issued
    st, reader = admin.call("/api/mcp/admin", {"action": "issue", "name": "reader-test"})
    assert st == 200, reader
    tok = issued["token"]
    TMP.mkdir(exist_ok=True)
    name = "hub_dev_probe_%s.txt" % uuid.uuid4().hex[:8]
    rel, probe = "tests/_tmpdata/" + name, TMP / name
    try:
        err, data, msg = call(hub, tok, "dev_write_file", path=rel, content="one\n")
        assert not err, msg
        err, data, msg = call(hub, tok, "dev_edit_file", path=rel, old="one", new="two")
        assert not err and probe.read_text(encoding="utf-8") == "two\n", msg
        err, data, msg = call(hub, tok, "dev_read_file", path=rel)
        assert not err and "two" in data["result"], msg
        err, data, msg = call(hub, tok, "dev_run_command", command='python -c "print(6 * 7)"')
        assert not err and "42" in data["result"], msg
        err, data, msg = call(hub, tok, "dev_git_status")
        assert not err, msg
        err, data, msg = call(hub, tok, "dev_read_file", path="data/config.json")
        assert err, msg
        err, data, msg = call(hub, tok, "dev_restart_hub", reason="проверка копии")
        assert err and "только боевому" in msg, msg
        # токен без hub_dev инструментов разработчика не видит
        from test_mcp_gateway import modern_body, modern_headers
        body = json.loads(modern_body("tools/call", {"name": "dev_read_file", "arguments": {"path": rel}}))
        st, r = hub["anon"].call("/api/mcp", body, headers=modern_headers(reader["token"], "tools/call", "dev_read_file"))
        assert "error" in r, r
    finally:
        probe.unlink(missing_ok=True)
        for rec in (issued, reader):
            admin.call("/api/mcp/admin", {"action": "revoke", "id": rec["record"]["id"]})
        admin.call("/api/mcp/admin", {"action": "disable"})
    st, r = admin.call("/api/agents", {"action": "call", "id": "mistral-dev", "op": "state"})
    assert st == 200 and r["live"] is False and r["running"] is False, r
    assert isinstance(r["engines"], list)
    assert hub["user"].call("/api/agents", {"action": "call", "id": "mistral-dev", "op": "state"})[0] == 403
