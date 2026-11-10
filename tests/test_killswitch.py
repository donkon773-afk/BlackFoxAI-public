"""Bastion Э0b, часть 2 (ADR L7): kill-switch «Остановить всё исполнение на кластере».

Включение — супер-админ без повторного пароля, мгновенно; дальше 423 halted на всех путях опасного исполнения: DANGER
в /api/admin/exec (в том числе узел хаба, local=True), Терминал, Инструменты, «Код», Sky CLI и /api/sky/test, «Агент ПК»,
Dev Mode, обновление агентов, синапс-исполнение и MCP scope code (автономные каналы). Узлу-заглушке не уходит ни одного
опасного /exec. Чат без исполнения, безопасные действия, выключение узла и чтение работают. Снятие — только с паролем.
Через /api/settings kill-switch только читается. Состояние переживает перезапуск хаба.
"""
import json
import time
import uuid

import pytest

import synapse_proxy as synapse
from _bastion import SUPER_PW, FakeNode, add_agent_node, add_local_node, audit, start_hub
from conftest import Client, _spawn, free_port, wait_port

DANGER_EXEC = [
    ("shell", {"shell": "powershell", "command": "Write-Output halted?"}),
    ("gui_click", {"x": 1, "y": 1}),
    ("gui_type", {"text": "x"}),
    ("self_update", {"url": "https://hub.example/node_agent.py", "sha256": "a" * 64}),
    ("delete_model", {"path": "a.gguf"}),
    ("download", {"source": "url:https://example.org/x.gguf"}),
    ("llama_server_start", {"exe": "D:\\llama\\srv.exe", "model_path": "a.gguf"}),
]


@pytest.fixture(scope="module")
def env(tmp_path_factory):
    hub = start_hub(tmp_path_factory, "killswitch_hub")
    fake = FakeNode()
    try:
        hub["fake"] = fake
        hub["node"] = add_agent_node(hub["super"], fake, "ks node", exec_enabled=True, gui_enabled=True, vision=True)
        hub["local"] = add_local_node(hub["super"], fake, "ks local", exec_enabled=True, gui_enabled=True)
        hub["tmp"] = tmp_path_factory.mktemp("ks_tmp")
        yield hub
    finally:
        try:
            hub["super"].call("/api/security/resume", {})
        finally:
            fake.close()
            hub["proc"].kill()


@pytest.fixture
def halted(env):
    """Kill-switch включён супер-админом БЕЗ повторного пароля (сессия super_raw step-up не делала)."""
    st, r = env["super_raw"].call("/api/security/halt", {"reason": "тест"})
    assert st == 200 and r["killswitch"]["active"], r
    yield env
    st, r = env["super"].call("/api/security/resume", {})
    assert st == 200 and not r["killswitch"]["active"], r


def wait_for(cond, timeout=30):
    t0 = time.time()
    while time.time() - t0 < timeout:
        v = cond()
        if v:
            return v
        time.sleep(0.15)
    raise AssertionError("не дождались")


def thread_msgs(env, tid):
    return env["super"].call("/api/threads/" + tid)[1]["thread"]["messages"]


def test_halt_needs_super_admin_but_no_password(env):
    for who in ("admin", "user"):
        st, r = env[who].call("/api/security/halt", {})
        assert st == 403, (who, r)
    st, r = env["super"].call("/api/state")
    assert r["killswitch"]["active"] is False


@pytest.mark.parametrize("action,args", DANGER_EXEC, ids=[a + str(i) for i, (a, _) in enumerate(DANGER_EXEC)])
def test_admin_exec_danger_is_423_and_nothing_sent(halted, action, args):
    env = halted
    before = list(env["fake"].calls)
    for client in (env["super"], env["super_raw"]):         # 423 сразу, пароль у остановленного хаба не спрашивается
        st, r = client.call("/api/admin/exec", {"node_key": env["node"], "action": action, "args": args})
        assert st == 423 and r["error"] == "halted", r
    assert env["fake"].calls == before


def test_local_true_is_423(halted):
    env = halted
    for action, args in (("shell", {"command": "Write-Output local-halted"}), ("gui_screenshot", {})):
        st, r = env["super"].call("/api/admin/exec", {"node_key": env["local"], "action": action, "args": args})
        assert st == 423 and r["error"] == "halted", (action, r)


def test_every_human_exec_route_is_423(halted):
    env, sup = halted, halted["super"]
    before = list(env["fake"].calls)
    assert sup.call("/api/admin/whitelist", {"custom": [{"name": "ks_cmd", "description": "своя", "command": "Write-Output own"}]})[0] == 200
    st, r = sup.call("/api/threads/create", {"title": "ks"})
    tid = r["thread"]["id"]
    for path, body in (
            ("/api/admin/exec", {"node_key": env["node"], "action": "custom:ks_cmd"}),
            ("/api/terminal/exec", {"node_key": env["node"], "command": "Get-Date"}),
            ("/api/tools/exec", {"node_key": env["node"], "command": "Get-Date"}),
            ("/api/models/download", {"node_key": env["node"], "source": "url:https://example.org/m.gguf"}),
            ("/api/node/agent_update", {"node_key": env["node"]}),
            ("/api/sky/test", {"agent_id": "claude"}),
            ("/api/code", {"action": "session_create", "ws_id": "x"}),
            ("/api/code", {"action": "agent", "id": "x", "node_key": env["node"], "prompt": "x"}),
            ("/api/execute", {"thread_id": tid, "prompt": "сделай", "mode": "single", "target_node": env["node"], "tools": True}),
            ("/api/execute", {"thread_id": tid, "prompt": "сделай", "mode": "single", "target_node": env["node"], "devmode": True,
                              "gui_node": env["node"]})):
        st, r = env["super_raw"].call(path, body)
        assert st == 423 and r["error"] == "halted", (path, body, r)
    assert env["fake"].calls == before
    # admin по-прежнему получает отказ по роли, а не сведения об остановке
    st, r = env["admin"].call("/api/tools/exec", {"node_key": env["node"], "command": "Get-Date"})
    assert st == 403, r


def test_autonomous_channels_are_halted(halted):
    """Синапс (ключ + nonce, без сессии) и MCP-токен scope code останавливаются так же."""
    env, sup = halted, halted["super"]
    kf = env["tmp"] / "synapse.key"
    assert sup.call("/api/security/synapse", {"action": "configure", "key_file": str(kf)})[0] == 200
    assert sup.call("/api/security/synapse", {"action": "enable"})[0] == 200
    key = kf.read_text(encoding="utf-8-sig").strip()
    body = json.dumps({"node": env["node"], "shell": "powershell", "command": "Write-Output synapse", "approved_by": "т"}).encode()
    ts, nonce = str(int(time.time())), uuid.uuid4().hex
    sig = synapse.signature(key.encode(), "POST", synapse.SERVICE_PATH, ts, nonce, synapse.SERVICE_USER, synapse.SERVICE_ROLE,
                            synapse.SERVICE_CHANNEL, body)
    import urllib.error
    import urllib.request
    req = urllib.request.Request(env["base"] + synapse.SERVICE_PATH, data=body, method="POST", headers={
        "Content-Type": "application/json", "X-Synapse-User": synapse.SERVICE_USER, "X-Synapse-Role": synapse.SERVICE_ROLE,
        "X-Synapse-Channel": synapse.SERVICE_CHANNEL, "X-Synapse-Ts": ts, "X-Synapse-Nonce": nonce, "X-Synapse-Sig": sig})
    with pytest.raises(urllib.error.HTTPError) as e:
        urllib.request.urlopen(req, timeout=30)
    assert e.value.code == 423 and json.loads(e.value.read())["error"] == "halted"
    assert ("shell", {"shell": "powershell", "command": "Write-Output synapse", "timeout": 120}) not in env["fake"].calls

    assert sup.call("/api/mcp/admin", {"action": "enable"})[0] == 200
    st, r = sup.call("/api/mcp/admin", {"action": "issue", "name": "ks-code", "scopes": ["read", "code"]})
    assert st == 200, r
    mcp = Client(env["base"], cid="mcp-client")
    hdr = {"Authorization": "Bearer " + r["token"], "Accept": "application/json, text/event-stream", "MCP-Protocol-Version": "2025-06-18"}
    call = {"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": "code_session_create", "arguments": {"workspace_id": "nope"}}}
    st, out = mcp.call("/api/mcp", call, headers=hdr)
    assert st == 200 and out["result"].get("isError") and "kill-switch" in json.dumps(out, ensure_ascii=False), out   # понятный текст (ревью Э0)
    read = {"jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": {"name": "code_workspaces", "arguments": {}}}
    st, out = mcp.call("/api/mcp", read, headers=hdr)                 # чтение через MCP работает
    assert st == 200 and not out["result"].get("isError"), out


def test_running_pc_agent_stops_on_next_step_with_chat_message(env):
    """Задача «Агента ПК» ждёт подтверждения команды → kill-switch → команда не исполняется, в чате — понятная причина."""
    sup, fake = env["super"], env["fake"]
    fake.replies[:] = ["```run:powershell@%s\nWrite-Output must-not-run\n```" % env["node"], "Готово."]
    st, r = sup.call("/api/threads/create", {"title": "ks plan"})
    tid = r["thread"]["id"]
    st, r = sup.call("/api/execute", {"thread_id": tid, "prompt": "сделай", "mode": "single", "target_node": env["node"], "tools": True})
    assert st == 200, r
    wait_for(lambda: any(m.get("role") == "tool" and m.get("status") == "pending" for m in thread_msgs(env, tid)))
    try:
        st, r = env["super_raw"].call("/api/security/halt", {})
        assert st == 200 and r["stopped"] >= 1, r
        tool = wait_for(lambda: next((m for m in thread_msgs(env, tid) if m.get("role") == "tool" and m.get("status") == "done"), None))
        assert "kill-switch" in tool["output"] and not tool.get("ok"), tool
        wait_for(lambda: any(m.get("status") == "error" and "kill-switch" in (m.get("error") or "") for m in thread_msgs(env, tid)))
        assert not any(a == "shell" and "must-not-run" in str(x) for a, x in fake.calls)
    finally:
        assert env["super"].call("/api/security/resume", {})[0] == 200


def test_chat_safe_actions_node_off_and_reads_work_while_halted(halted):
    env, sup, fake = halted, halted["super"], halted["fake"]
    fake.replies[:] = ["Обычный ответ без исполнения."]
    st, r = sup.call("/api/threads/create", {"title": "ks chat"})
    tid = r["thread"]["id"]
    st, r = sup.call("/api/execute", {"thread_id": tid, "prompt": "привет", "mode": "single", "target_node": env["node"]})
    assert st == 200, r
    wait_for(lambda: any(m.get("role") == "assistant" and "Обычный ответ" in (m.get("content") or "") for m in thread_msgs(env, tid)))
    n = len(fake.calls)
    st, r = env["admin"].call("/api/admin/exec", {"node_key": env["node"], "action": "disk_usage"})   # SAFE — как раньше
    assert st == 200 and r["result"]["ok"], r
    assert fake.actions()[n:] == ["disk_usage"]
    for path in ("/api/telemetry", "/api/settings", "/api/state"):
        assert env["admin"].call(path)[0] == 200, path
    assert env["login"](SUPER_PW, "super_admin", "ks-login")                                       # вход работает
    st, r = sup.call("/api/code", {"action": "state"})
    assert st == 200, r
    # «Отозвать узел» из тоста: без пароля, работает и при остановке
    st, r = sup.call("/api/node/add", {"name": "ks victim", "endpoint": fake.url, "model": "fake-model", "agent_url": fake.url})
    if st == 423:
        pytest.fail("добавление узла не исполняет код и не должно останавливаться: %r" % r)
    victim = r["key"]
    st, r = env["super_raw"].call("/api/security/node_off", {"node_key": victim})
    assert st == 200 and not r["node"]["enabled"] and not r["node"]["exec_enabled"] and not r["node"]["gui_enabled"], r
    assert env["admin"].call("/api/security/node_off", {"node_key": victim})[0] == 403
    assert env["admin"].call("/api/node/toggle", {"node_key": env["node"], "enabled": True})[0] == 200


def test_resume_needs_password_and_settings_cannot_write(halted):
    env = halted
    st, r = env["super_raw"].call("/api/security/resume", {})
    assert st == 403 and r["error"] == "stepup_required", r
    assert env["admin"].call("/api/security/resume", {})[0] == 403
    for patch in ({"killswitch": {"active": False}}, {"killswitch": {"active": False}, "notify": {"danger_toast": False}}):
        st, r = env["super"].call("/api/settings", {"security": patch})
        assert st == 403 and "killswitch" in r["error"], r
    st, r = env["super"].call("/api/settings")
    assert r["settings"]["security"]["killswitch"]["active"] is True
    st, r = env["super"].call("/api/state")
    assert r["killswitch"]["active"] and r["killswitch"]["reason"] == "тест" and r["killswitch"]["since"], r
    st, r = env["user"].call("/api/state")
    assert r["killswitch"] == {"active": True}, r["killswitch"]                       # кто и почему — администраторам
    assert "reason" not in r["settings"]["security"].get("killswitch", {})


def test_other_security_changes_need_stepup(env):
    st, r = env["super_raw"].call("/api/settings", {"security": {"notify": {"danger_toast": False}}})
    assert st == 403 and r["error"] == "stepup_required", r
    st, r = env["super"].call("/api/settings", {"security": {"notify": {"danger_toast": False}}})
    assert st == 200 and r["settings"]["security"]["notify"]["danger_toast"] is False, r
    st, r = env["super"].call("/api/settings", {"security": {"notify": {"danger_toast": "yes"}}})
    assert st == 400, r
    assert env["super"].call("/api/settings", {"security": {"notify": {"danger_toast": True}}})[0] == 200


def test_after_resume_capability_kept_and_audited(env):
    sup = env["super"]
    assert env["super_raw"].call("/api/security/halt", {})[0] == 200
    assert sup.call("/api/security/resume", {})[0] == 200
    st, r = sup.call("/api/admin/exec", {"node_key": env["node"], "action": "shell", "args": {"command": "Write-Output back"}})
    assert st == 200 and r["result"]["ok"], r
    assert env["fake"].calls[-1] == ("shell", {"command": "Write-Output back"})
    ev = [e["event"] for e in audit(env)]
    assert "killswitch_on" in ev and "killswitch_off" in ev


def test_killswitch_survives_restart(tmp_path_factory):
    hub = start_hub(tmp_path_factory, "ks_restart")
    fake = FakeNode()
    proc = None
    try:
        node = add_agent_node(hub["super"], fake, "ks r node", exec_enabled=True)
        assert hub["super_raw"].call("/api/security/halt", {"reason": "перезапуск"})[0] == 200
        hub["proc"].kill()
        port = free_port()
        proc = _spawn(["hub_server.py", str(port)], {"BLACKFOX_DATA": str(hub["data"])}, hub["data"] / "hub2.log")
        assert wait_port(port), (hub["data"] / "hub2.log").read_text(encoding="utf-8")
        base = "http://127.0.0.1:%d" % port
        sup = Client(base, cid="sup-after")
        st, r = sup.call("/api/auth/login", {"password": SUPER_PW, "role": "super_admin", "name": "sup-after"})
        assert st == 200, r
        sup.token, sup.password = r["token"], SUPER_PW
        st, r = sup.call("/api/state")
        assert r["killswitch"]["active"] and r["killswitch"]["reason"] == "перезапуск", r
        st, r = sup.call("/api/tools/exec", {"node_key": node, "command": "Get-Date"})
        assert st == 423 and r["error"] == "halted", r
        assert "shell" not in fake.actions()
        assert sup.call("/api/security/resume", {})[0] == 200
        st, r = sup.call("/api/tools/exec", {"node_key": node, "command": "Get-Date"})
        assert st == 200 and fake.actions()[-1] == "shell", r
    finally:
        fake.close()
        hub["proc"].kill()
        if proc is not None:
            proc.kill()


def test_hook_stops_every_inprocess_path(tmp_path, monkeypatch):
    """Без HTTP: node_exec (удалённый и local=True), RUN_GATE «Кода», CLI_GATE Sky, MCP scope code — 423 halted;
    SAFE и чтение не затронуты."""
    import importlib.util
    import types
    from conftest import ROOT
    monkeypatch.setenv("BLACKFOX_DATA", str(tmp_path))
    spec = importlib.util.spec_from_file_location("ks_hub", ROOT / "hub_server.py")
    hs = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(hs)
    fake = FakeNode()
    try:
        hs.config.nodes = {"r": {"name": "r", "endpoint": fake.url + "/v1/chat/completions", "telemetry": {"type": "agent", "url": fake.url}},
                           "l": {"name": "l", "endpoint": fake.url + "/v1/chat/completions", "telemetry": {"type": "local"}}}
        hs.config.settings["security"]["killswitch"] = {"active": True, "since": "x", "reason": "", "by": "t"}
        for key, action, ctx in (("r", "shell", {"channel": "agent_pc", "role": "super_admin"}), ("l", "shell", {"channel": "synapse"}),
                                 ("l", "gui_click", {"channel": "gui", "role": "super_admin"}), ("r", "self_update", {"channel": "autoupdate"})):
            r = hs.node_exec(key, action, {"command": "Write-Output x"}, ctx=ctx)
            assert r["ok"] is False and r["code"] == 423 and r["error"] == "halted", (key, action, r)
        assert fake.calls == []
        assert hs.node_exec("r", "lms_ls", {})["ok"] and fake.actions() == ["lms_ls"]
        # отказ — понятным текстом «⛔ … kill-switch … Снять …», а не голым словом «halted» (ревью Э0)
        assert hs._code_run_gate(types.SimpleNamespace(id="s1"), "pytest").startswith(hs.HALT_TEXT)
        assert hs._sky_cli_gate({"id": "c", "cli": {"argv": ["claude"]}}, ".").startswith(hs.HALT_TEXT)
        with pytest.raises(hs.mcplib.ToolError, match="kill-switch"):
            hs._mcp_code("write", session_id="s1", path="a.py", content="x")
        assert hs.synapse_exec_check("r", "Write-Output x") is None or hs.synapse_exec_check("r", "Write-Output x")[0] != 423  # узел без exec_enabled
        hs.config.nodes["r"]["exec_enabled"] = True
        assert hs.synapse_exec_check("r", "Write-Output x") == (423, "halted")
        assert hs.agent_autoupdate_once({})["status"] in ("off", "halted")
        hs.config.settings["security"]["killswitch"] = {"active": False}
        assert hs.node_exec("r", "shell", {"command": "Write-Output x"}, ctx={"channel": "agent_pc", "role": "super_admin"})["ok"]
    finally:
        fake.close()
