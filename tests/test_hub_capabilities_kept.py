"""Bastion Э0b — «возможность сохранена» (решение владельца 02.11: ничего не урезается, защита строится вокруг хаба).

Супер-админ с повторным паролем выполняет всё прежнее: shell, gui_*, свои команды, llama-server с любым exe/host/model_path,
загрузку с любого https-хоста, self_update, delete_model, Терминал, /api/tools/exec, /api/code, Sky CLI. Автономные каналы
работают по своему удостоверению без пароля на каждое действие: MCP-токен scope code, подписанный синапс-запрос,
«Агент ПК» (исполнение не зависит от сессии и пароля того, кто его запустил), управление узла узлом через хаб.
Умолчание tools.gui_approve — "auto".
"""
import json
import shutil
import subprocess
import sys
import time
import uuid

import pytest

import synapse_proxy as synapse
from _bastion import SUPER_PW, FakeNode, add_agent_node, start_hub
from conftest import ROOT, Client


@pytest.fixture(scope="module")
def env(tmp_path_factory):
    hub = start_hub(tmp_path_factory, "kept_hub")
    a, b = FakeNode(), FakeNode()
    try:
        hub["a"], hub["b"] = a, b
        hub["na"] = add_agent_node(hub["super"], a, "kept node A", exec_enabled=True, gui_enabled=True, vision=True)
        hub["nb"] = add_agent_node(hub["super"], b, "kept node B", exec_enabled=True)
        hub["tmp"] = tmp_path_factory.mktemp("kept_tmp")
        yield hub
    finally:
        a.close()
        b.close()
        hub["proc"].kill()


def wait_for(cond, timeout=30):
    t0 = time.time()
    while time.time() - t0 < timeout:
        v = cond()
        if v:
            return v
        time.sleep(0.15)
    raise AssertionError("не дождались")


ALL_DANGER = [
    ("shell", {"shell": "powershell", "command": "Write-Output kept"}),
    ("gui_click", {"x": 10, "y": 20}),
    ("gui_type", {"text": "привет"}),
    ("gui_key", {"key": "ENTER"}),
    ("llama_server_start", {"exe": "D:\\llama\\custom-server.exe", "host": "0.0.0.0", "model_path": "E:\\models\\x.gguf", "port": 8090}),
    ("download", {"source": "url:https://example.org/any/model.gguf", "dest_subdir": "mine"}),
    ("self_update", {"url": "https://hub.example/node_agent.py", "sha256": "a" * 64}),
    ("delete_model", {"path": "old.gguf"}),
]


@pytest.mark.parametrize("action,args", ALL_DANGER, ids=[a for a, _ in ALL_DANGER])
def test_super_admin_exec_everything_args_unchanged(env, action, args):
    st, r = env["super"].call("/api/admin/exec", {"node_key": env["na"], "action": action, "args": args})
    assert st == 200 and r["result"]["ok"], r
    assert env["a"].calls[-1] == (action, args)                              # ни одного аргумента не урезано


def test_custom_command_terminal_and_tools_exec(env):
    sup, a = env["super"], env["a"]
    assert sup.call("/api/admin/whitelist", {"custom": [{"name": "kept_cmd", "description": "своя", "command": "Write-Output own"}]})[0] == 200
    st, r = sup.call("/api/admin/exec", {"node_key": env["na"], "action": "custom:kept_cmd"})
    assert st == 200 and a.calls[-1] == ("shell", {"shell": "powershell", "command": "Write-Output own", "timeout": 120}), r
    st, r = sup.call("/api/tools/exec", {"node_key": env["na"], "command": "Get-Date", "shell": "cmd"})
    assert st == 200 and a.calls[-1][1]["command"] == "Get-Date", r
    n = len(a.calls)
    st, r = sup.call("/api/terminal/exec", {"node_key": env["na"], "command": "Get-Process"})
    assert st == 200, r
    wait_for(lambda: len(a.calls) > n)
    assert a.calls[-1][1]["command"] == "Get-Process"


def test_gui_approve_default_is_auto(env):
    st, r = env["super"].call("/api/settings")
    assert r["settings"]["tools"]["gui_approve"] == "auto"


def test_code_tab_and_mcp_code_token(env):
    base = ROOT / "tests" / "_tmpdata" / ("kept-" + uuid.uuid4().hex[:8])
    proj = base / "proj"
    proj.mkdir(parents=True)
    try:
        for args in (("init", "-q", "-b", "main"), ("config", "user.email", "t@t"), ("config", "user.name", "t")):
            subprocess.run(["git", *args], cwd=str(proj), check=True, capture_output=True)
        (proj / "a.py").write_text("x = 1\n", encoding="utf-8")
        subprocess.run(["git", "add", "-A"], cwd=str(proj), check=True, capture_output=True)
        subprocess.run(["git", "commit", "-qm", "i"], cwd=str(proj), check=True, capture_output=True)
        sup = env["super"]
        st, r = sup.call("/api/code", {"action": "workspace_add", "path": str(proj)})
        assert st == 200, r
        ws = r["workspace"]["id"]
        st, r = sup.call("/api/code", {"action": "session_create", "ws_id": ws, "title": "kept"})
        assert st == 200, r
        sid = r["session"]["id"]
        st, r = sup.call("/api/code", {"action": "read", "id": sid, "path": "a.py"})
        assert st == 200 and "x = 1" in r["text"], r
        # MCP scope code: пароль — один раз при выпуске токена, дальше токен работает без сессии и пароля
        assert sup.call("/api/mcp/admin", {"action": "enable"})[0] == 200
        st, r = sup.call("/api/mcp/admin", {"action": "issue", "name": "kept-code", "scopes": ["read", "code"]})
        assert st == 200, r
        mcp = Client(env["base"], cid="mcp-client")
        body = {"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": "code_workspaces", "arguments": {}}}
        st, out = mcp.call("/api/mcp", body, headers={"Authorization": "Bearer " + r["token"], "Accept": "application/json, text/event-stream",
                                                      "MCP-Protocol-Version": "2025-06-18"})
        assert st == 200 and ws in json.dumps(out, ensure_ascii=False), out
        sup.call("/api/code", {"action": "discard", "id": sid})
        sup.call("/api/code", {"action": "workspace_remove", "ws_id": ws})
    finally:
        shutil.rmtree(base, ignore_errors=True)


def test_sky_cli_kept(env):
    sup = env["super"]
    st, r = sup.call("/api/settings")
    cli = next(a for a in r["settings"]["sky"]["agents"] if "cli" in a)
    # сначала включить агента (список agents целиком), потом задать argv: иначе старый список вернёт пресет
    # и /api/sky/test вызовет настоящий облачный клиент пользователя (ревью Э0)
    agents = [dict(a, enabled=True) if a["id"] == cli["id"] else a for a in r["settings"]["sky"]["agents"]]
    assert sup.call("/api/settings", {"sky": {"enabled": True, "agents": agents}})[0] == 200
    marker = "kept-" + uuid.uuid4().hex[:8]
    argv = [sys.executable, "-c", "import sys; sys.stdin.read(); print(%r)" % marker]
    assert sup.call("/api/sky/cli", {"agent_id": cli["id"], "cli": {"argv": argv, "cwd": str(env["tmp"])}})[0] == 200
    st, r = sup.call("/api/settings")
    got = next(a for a in r["settings"]["sky"]["agents"] if a["id"] == cli["id"])
    assert got["enabled"] and got["cli"]["argv"] == argv, got          # до вызова: исполнится именно заглушка
    st, r = sup.call("/api/sky/test", {"agent_id": cli["id"]})
    assert st == 200 and r["ok"] and marker in r["content"], r


def test_synapse_signed_exec_without_session_or_password(env):
    sup = env["super"]
    kf = env["tmp"] / "synapse.key"
    st, r = sup.call("/api/security/synapse", {"action": "configure", "key_file": str(kf)})
    assert st == 200, r
    st, r = sup.call("/api/security/synapse", {"action": "enable"})
    assert st == 200, r
    key = kf.read_text(encoding="utf-8-sig").strip()
    body = json.dumps({"node": env["nb"], "shell": "powershell", "command": "Write-Output synapse-kept", "approved_by": "человек"}).encode()
    ts, nonce = str(int(time.time())), uuid.uuid4().hex
    sig = synapse.signature(key.encode(), "POST", synapse.SERVICE_PATH, ts, nonce, synapse.SERVICE_USER, synapse.SERVICE_ROLE,
                            synapse.SERVICE_CHANNEL, body)
    import urllib.request
    req = urllib.request.Request(env["base"] + synapse.SERVICE_PATH, data=body, method="POST", headers={
        "Content-Type": "application/json", "X-Synapse-User": synapse.SERVICE_USER, "X-Synapse-Role": synapse.SERVICE_ROLE,
        "X-Synapse-Channel": synapse.SERVICE_CHANNEL, "X-Synapse-Ts": ts, "X-Synapse-Nonce": nonce, "X-Synapse-Sig": sig})
    with urllib.request.urlopen(req, timeout=30) as resp:
        out = json.loads(resp.read())
    assert out["ok"], out
    assert env["b"].calls[-1] == ("shell", {"shell": "powershell", "command": "Write-Output synapse-kept", "timeout": 120})


def test_pc_agent_runs_after_starter_session_is_gone(env):
    """«Агент ПК»: пароль — один раз при старте; команды плана исполняются по его удостоверению, даже когда
    сессия того, кто запустил, уже закрыта (план дольше 5 минут step-up не теряет)."""
    a = env["a"]
    starter = env["login"](SUPER_PW, "super_admin", "kept-starter", keep_pw=False)
    assert starter.call("/api/auth/stepup", {"password": SUPER_PW})[0] == 200
    a.replies[:] = ["```run:powershell@%s\nWrite-Output plan-step\n```" % env["na"], "Готово."]
    st, r = starter.call("/api/threads/create", {"title": "plan"})
    tid = r["thread"]["id"]
    st, r = starter.call("/api/execute", {"thread_id": tid, "prompt": "сделай", "mode": "single", "target_node": env["na"], "tools": True})
    assert st == 200, r
    msg = wait_for(lambda: next((m for m in env["super"].call("/api/threads/" + tid)[1]["thread"]["messages"]
                                 if m.get("role") == "tool" and m.get("status") == "pending"), None))
    assert starter.call("/api/auth/logout", {})[0] == 200                   # сессии и пароля инициатора больше нет
    st, r = env["super"].call("/api/tools/approve", {"call_id": msg["id"], "approve": True, "sha256": msg.get("approval_sha", "")})
    assert st == 200, r
    wait_for(lambda: ("shell", {"shell": "powershell", "command": "Write-Output plan-step", "timeout": 120}) in a.calls)


def test_node_controls_other_node_through_hub(env):
    """План на узле A вызывает инструмент на узле B (управление узлов друг другом через хаб) — работает как раньше."""
    sup, a, b = env["super"], env["a"], env["b"]
    assert sup.call("/api/settings", {"tools": {"approve": "auto"}})[0] == 200
    try:
        a.replies[:] = ["```run:powershell@%s\nWrite-Output from-A-to-B\n```" % env["nb"], "Готово."]
        st, r = sup.call("/api/threads/create", {"title": "A→B"})
        st, r = sup.call("/api/execute", {"thread_id": r["thread"]["id"], "prompt": "проверь B", "mode": "single",
                                          "target_node": env["na"], "tools": True})
        assert st == 200, r
        wait_for(lambda: ("shell", {"shell": "powershell", "command": "Write-Output from-A-to-B", "timeout": 120}) in b.calls)
    finally:
        sup.call("/api/settings", {"tools": {"approve": "confirm"}})


def test_desk_token_issued_once_then_used_without_password(env):
    sup = env["super"]
    st, r = sup.call("/api/settings")
    desk = next((a for a in r["settings"]["sky"]["agents"] if "desk" in a), None)
    if not desk:
        pytest.skip("нет агента с почтовым ящиком")
    st, r = sup.call("/api/sky/desk/token", {"agent_id": desk["id"]})
    assert st == 200, r
    st, r = Client(env["base"], cid="desk").call("/api/sky/desk", headers={"X-Sky-Token": r["token"]})
    assert st == 200 and r["agent"] == desk["id"], r
