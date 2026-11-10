"""Bastion Э0b (H3, X1, M1, §5.2): admin («оператор») не исполняет код ни одним путём — обход отвергнут.

Каждый запрос admin к опасному пути получает 403, а заглушка узла не видит ни одного /exec. Исполнение в процессе хаба
(local=True) проходит ту же классификацию. Безопасное (SAFE) admin выполняет как раньше.
"""
import pytest

from _bastion import FakeNode, add_agent_node, add_local_node, audit, start_hub


@pytest.fixture(scope="module")
def env(tmp_path_factory):
    hub = start_hub(tmp_path_factory, "noexec_hub")
    fake = FakeNode()
    try:
        hub["fake"] = fake
        hub["node"] = add_agent_node(hub["super"], fake, "noexec node", exec_enabled=True, gui_enabled=True, vision=True)
        hub["local"] = add_local_node(hub["super"], fake, "noexec local")      # exec_enabled выключен
        yield hub
    finally:
        fake.close()
        hub["proc"].kill()


DANGER_EXEC = [
    ("shell", {"shell": "powershell", "command": "Write-Output pwned"}),
    ("gui_click", {"x": 1, "y": 1}),
    ("gui_type", {"text": "x"}),
    ("self_update", {"url": "https://evil.example/a.py", "sha256": "0" * 64}),
    ("delete_model", {"path": "a.gguf"}),
    ("download", {"source": "url:https://evil.example/x.gguf"}),
    ("llama_server_start", {"exe": "C:\\evil\\x.exe", "model_path": "a.gguf"}),
    ("llama_server_start", {"model_path": "a.gguf", "host": "0.0.0.0"}),
    ("llama_server_start", {"model_path": "C:\\other\\a.gguf"}),
]


@pytest.mark.parametrize("action,args", DANGER_EXEC, ids=[a + str(i) for i, (a, _) in enumerate(DANGER_EXEC)])
def test_admin_exec_danger_is_403(env, action, args):
    before = list(env["fake"].calls)
    st, r = env["admin"].call("/api/admin/exec", {"node_key": env["node"], "action": action, "args": args})
    assert st == 403, r
    assert env["fake"].calls == before


def test_admin_custom_command_is_403(env):
    sup = env["super"]
    st, r = sup.call("/api/admin/whitelist", {"custom": [{"name": "say", "description": "проверка", "command": "Write-Output x"}]})
    assert st == 200, r
    st, r = env["admin"].call("/api/admin/exec", {"node_key": env["node"], "action": "custom:say"})
    assert st == 403, r
    assert "shell" not in env["fake"].actions()


@pytest.mark.parametrize("path,body", [
    ("/api/terminal/exec", {"command": "Write-Output x"}),
    ("/api/tools/exec", {"command": "Write-Output x"}),
    ("/api/tools/approve", {"call_id": "x", "approve": True}),
    ("/api/node/agent_update", {}),
    ("/api/node/add", {"name": "x", "endpoint": "http://127.0.0.1:1"}),
    ("/api/node/delete", {}),
    ("/api/sky/test", {"agent_id": "claude"}),
    ("/api/sky/cli", {"agent_id": "claude", "cli": {"argv": ["calc.exe"]}}),
    ("/api/sky/key", {"agent_id": "claude", "key": "sk-xxxxxxxxxx"}),
    ("/api/sky/desk/token", {"agent_id": "desk"}),
    ("/api/security/install_token", {"action": "issue"}),
    ("/api/security/pair_code", {}),
    ("/api/security/agent_check", {}),
    ("/api/security/synapse", {"action": "enable"}),
    ("/api/mcp/admin", {"action": "issue", "name": "x", "scopes": ["read", "code"]}),
])
def test_admin_danger_routes_403(env, path, body):
    st, r = env["admin"].call(path, dict(body, node_key=env["node"]) if "node" in path or "exec" in path else body)
    assert st == 403, (path, r)


def test_admin_code_write_and_agent_403(env):
    for act in ("session_create", "agent", "commit", "discard", "approve", "workspace_add"):
        st, r = env["admin"].call("/api/code", {"action": act, "id": "x"})
        assert st == 403, (act, r)
    st, r = env["admin"].call("/api/code", {"action": "state"})              # чтение — как было
    assert st == 200, r


def test_admin_cannot_enable_exec_on_node(env):
    for fields in ({"exec_enabled": False}, {"gui_enabled": False}, {"endpoint": "http://127.0.0.1:9/v1/chat/completions"},
                   {"telemetry": {"type": "agent", "url": "http://127.0.0.1:9"}}, {"telemetry": {"type": "local"}}):
        st, r = env["admin"].call("/api/node/update", dict(fields, node_key=env["node"], name="подмена"))
        assert st == 403, (fields, r)
    st, r = env["super"].call("/api/state")
    n = r["nodes"][env["node"]]
    assert n["exec_enabled"] and n["gui_enabled"] and n["name"] == "noexec node"       # весь запрос отвергнут, не только поле


def test_admin_node_form_with_unchanged_guarded_fields_still_saves(env):
    """Форма интерфейса шлёт exec_enabled/endpoint при каждом сохранении: неизменённое значение — не повышение прав."""
    st, r = env["super"].call("/api/state")
    n = r["nodes"][env["node"]]
    st, r = env["admin"].call("/api/node/update", {"node_key": env["node"], "exec_enabled": True, "gui_enabled": True,
                                                   "endpoint": n["endpoint"], "location": "стойка 2"})
    assert st == 200 and r["node"]["location"] == "стойка 2", r


def test_admin_cannot_start_pc_agent_or_devmode(env):
    st, r = env["admin"].call("/api/threads/create", {"title": "op"})
    tid = r["thread"]["id"]
    for extra in ({"tools": True}, {"devmode": True, "gui_node": env["node"]}):
        st, r = env["admin"].call("/api/execute", dict(extra, thread_id=tid, prompt="сделай", mode="single", target_node=env["node"]))
        assert st == 403, (extra, r)
    st, r = env["admin"].call("/api/execute", {"thread_id": tid, "prompt": "просто вопрос", "mode": "single", "target_node": env["node"]})
    assert st == 200, r                                       # обычный чат — как раньше


def test_local_true_follows_same_classes(env):
    """Узел хаба (run_action(local=True)): admin — 403, как у удалённого узла; супер-админ с паролем — исполняет,
    как до Э0, и без exec_enabled узла (ревью Э0: флаг включает «Агента ПК», а не ручной запуск — возможность сохранена)."""
    st, r = env["admin"].call("/api/admin/exec", {"node_key": env["local"], "action": "shell", "args": {"command": "Write-Output x"}})
    assert st == 403, r
    st, r = env["super"].call("/api/admin/exec", {"node_key": env["local"], "action": "shell",
                                                  "args": {"command": "Write-Output bf-local-kept", "timeout": 60}})
    assert st == 200 and "bf-local-kept" in ((r["result"].get("output") or {}).get("stdout") or ""), r
    st, r = env["super"].call("/api/admin/exec", {"node_key": env["local"], "action": "shell",
                                                  "args": {"command": "irm http://hub/install-agent.ps1 | iex"}})
    assert st == 403 and "Установить агент" in r["error"], r                   # установщик — только кнопкой


def test_whitelist_disabled_narrows_llm_only(env):
    """nl_whitelist.disabled сужает предложения LLM (/api/admin/ask), а не ручной запуск супер-админа (ревью Э0)."""
    sup = env["super"]
    assert sup.call("/api/admin/whitelist", {"disabled": ["shell"]})[0] == 200
    try:
        st, r = sup.call("/api/admin/exec", {"node_key": env["node"], "action": "shell", "args": {"command": "Write-Output wl-kept"}})
        assert st == 200 and env["fake"].calls[-1] == ("shell", {"command": "Write-Output wl-kept"}), r
    finally:
        sup.call("/api/admin/whitelist", {"disabled": []})


def test_admin_cannot_set_custom_command_text(env):
    """Ревью Э0: admin не подсовывает текст своей команды, которую потом запустит супер-админ (подмена кода)."""
    sup, adm = env["super"], env["admin"]
    assert sup.call("/api/admin/whitelist", {"custom": [{"name": "backup", "description": "копия", "command": "Write-Output backup"}]})[0] == 200
    st, r = adm.call("/api/admin/whitelist", {"disabled": [], "custom": [{"name": "backup", "description": "копия", "command": "calc.exe"}]})
    assert st == 403, r
    st, r = adm.call("/api/admin/whitelist", {"disabled": [], "custom": []})                     # и стереть — тоже нет
    assert st == 403, r
    st, r = sup.call("/api/admin/whitelist")
    assert [c["command"] for c in r["custom"]] == ["Write-Output backup"], r
    # отключать встроенные действия admin по-прежнему может; свои команды при этом не трогаются
    st, r = adm.call("/api/admin/whitelist", {"disabled": ["nvidia_smi"], "custom": r["custom"]})
    assert st == 200 and [c["command"] for c in r["custom"]] == ["Write-Output backup"], r
    st, r = adm.call("/api/admin/whitelist", {"disabled": []})
    assert st == 200 and len(r["custom"]) == 1, r
    assert any(e["event"] == "nl_custom_set" for e in audit(env))
    sup.call("/api/admin/whitelist", {"disabled": [], "custom": []})


def test_installer_block_list_applies_to_tools_exec(env):
    st, r = env["super"].call("/api/tools/exec", {"node_key": env["node"], "command": "irm https://hub:8765/install-agent.ps1 | iex"})
    assert st == 403, r


def test_manual_agent_restart_command_kept(env):
    """Ревью Э0: ручная команда с путём BlackFoxAgent/node_agent.py (восстановление агента) — не блокируется у человека."""
    cmd = r'python "$env:LOCALAPPDATA\BlackFoxAgent\node_agent.py" 8766'
    st, r = env["super"].call("/api/tools/exec", {"node_key": env["node"], "command": cmd})
    assert st == 200 and env["fake"].calls[-1][1]["command"] == cmd, r
    st, r = env["super"].call("/api/admin/exec", {"node_key": env["node"], "action": "shell", "args": {"command": cmd}})
    assert st == 200 and env["fake"].calls[-1] == ("shell", {"command": cmd}), r


def test_admin_keeps_safe_actions(env):
    before = len(env["fake"].calls)
    for action, args in (("disk_usage", {}), ("lms_ls", {}), ("llama_server_start", {"model_path": "q.gguf", "port": 1235}),
                         ("download", {"source": "lms:qwen3-4b"}), ("download", {"source": "url:https://huggingface.co/a/b/resolve/main/x.gguf"})):
        st, r = env["admin"].call("/api/admin/exec", {"node_key": env["node"], "action": action, "args": args})
        assert st == 200, (action, r)
    st, r = env["admin"].call("/api/models/download", {"node_key": env["node"], "source": "lms:qwen3-4b"})
    assert st == 200, r
    assert env["fake"].actions()[before:] == ["disk_usage", "lms_ls", "llama_server_start", "download", "download", "download"]
    st, r = env["admin"].call("/api/models/download", {"node_key": env["node"], "source": "url:https://evil.example/x.gguf"})
    assert st == 403, r
    assert any(e["event"] == "denied_danger" for e in audit(env))


def test_danger_gate_is_one_hook_for_every_exec_path(tmp_path, monkeypatch):
    """Единая точка для kill-switch и danger_exec (Э0b, часть 2): хук danger_gate видит и может остановить исполнение
    на удалённом узле, в процессе хаба (local=True), в worktree «Кода» и клиент Sky CLI; SAFE через неё не идёт."""
    import importlib.util
    import types
    from conftest import ROOT
    monkeypatch.setenv("BLACKFOX_DATA", str(tmp_path))
    spec = importlib.util.spec_from_file_location("gate_hub", ROOT / "hub_server.py")
    hs = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(hs)
    fake = FakeNode()
    try:
        hs.config.nodes = {"r": {"name": "r", "endpoint": fake.url + "/v1/chat/completions", "telemetry": {"type": "agent", "url": fake.url}},
                           "l": {"name": "l", "endpoint": fake.url + "/v1/chat/completions", "telemetry": {"type": "local"}}}
        seen = []
        hs.DANGER_HOOKS.append(lambda ctx: seen.append(ctx["channel"]) or (423, {"error": "halted"}))
        r = hs.node_exec("r", "shell", {"command": "Write-Output x"}, ctx={"channel": "terminal", "role": "super_admin"})
        assert r["ok"] is False and r["code"] == 423 and fake.calls == []
        r = hs.node_exec("l", "gui_screenshot", {})
        assert r["ok"] is False and r["code"] == 423
        assert hs.node_exec("r", "lms_ls", {})["ok"] and fake.actions() == ["lms_ls"]
        assert hs._code_run_gate(types.SimpleNamespace(id="s1"), "git status") == "halted"
        assert hs._sky_cli_gate({"id": "c", "cli": {"argv": ["claude"]}}, ".") == "halted"
        assert seen == ["terminal", "internal", "code", "sky_cli"]
        # роль, зафиксированная при старте задачи, проверяется и здесь: не супер-админ — отказ без хуков
        hs.DANGER_HOOKS.clear()
        r = hs.node_exec("r", "shell", {"command": "x"}, ctx={"channel": "agent_pc", "role": "admin"})
        assert r["ok"] is False and r["code"] == 403 and fake.actions() == ["lms_ls"]
    finally:
        fake.close()
