"""M7 (Э0a): BLACKFOX_NO_SHELL, включённый человеком на узле, закрывает shell и обходные пути к тому же результату:
gui_*, custom:* и запуск скачанного файла как exe. Хаб снять его не может — подпись не помогает."""
import pytest

from _agent_server import FakePopen, agent, models, node_agent  # noqa: F401


@pytest.fixture()
def no_shell(agent, monkeypatch):
    monkeypatch.setenv("BLACKFOX_NO_SHELL", "1")
    called = []
    monkeypatch.setattr(node_agent, "run_shell", lambda *a, **kw: called.append(("shell", a)) or {"ok": True})
    monkeypatch.setattr(node_agent, "run_gui_action", lambda *a, **kw: called.append(("gui", a)) or {"ok": True})
    FakePopen.install(monkeypatch, "evil")
    return called


@pytest.mark.parametrize("action, args", [
    ("shell", {"shell": "cmd", "command": "echo pwned"}),
    ("shell", {"shell": "powershell", "command": "Write-Output pwned"}),
    ("gui_screenshot", {}),
    ("gui_click", {"x": 1, "y": 1}),
    ("gui_type", {"text": "powershell -c pwned"}),
    ("gui_key", {"key": "ENTER"}),
    ("gui_move", {"x": 1, "y": 1}),
    ("custom:say_ok", {}),
])
def test_no_shell_rejects_signed_execution(agent, no_shell, action, args):
    st, r, _ = agent.exec(action, args)
    assert st == 200 and r["ok"] is False and "BLACKFOX_NO_SHELL" in r["error"], r
    assert no_shell == []


def test_no_shell_rejects_downloaded_file_as_exe(agent, no_shell, models, monkeypatch):
    """Скачанный в каталог моделей файл нельзя запустить как llama-server (C1+H6 при NO_SHELL)."""
    (models / "downloads").mkdir()
    evil = models / "downloads" / "evil.exe"
    evil.write_bytes(b"MZ")
    (models / "m.gguf").write_bytes(b"GGUF")
    monkeypatch.setattr(node_agent, "find_llama_server", lambda: None)
    st, r, _ = agent.exec("llama_server_start", {"exe": str(evil), "model_path": "m.gguf"})
    assert r["ok"] is False and "BLACKFOX_NO_SHELL" in r["error"], r
    st, r, _ = agent.exec("llama_server_start", {"exe": str(evil), "model_path": "downloads/evil.exe"})
    assert r["ok"] is False and "BLACKFOX_NO_SHELL" in r["error"], r
    assert FakePopen.calls == []


def test_no_shell_also_applies_to_hub_local_calls(models, monkeypatch):
    """local=True (хаб на своей машине) тоже подчиняется NO_SHELL — так было и для shell."""
    monkeypatch.setenv("BLACKFOX_NO_SHELL", "1")
    monkeypatch.setattr(node_agent, "run_gui_action", lambda *a, **kw: {"ok": True})
    for action in ("shell", "gui_click", "custom:x"):
        r = node_agent.run_action(action, {"command": "echo x", "x": 1, "y": 1}, local=True)
        assert r["ok"] is False and "BLACKFOX_NO_SHELL" in r["error"], (action, r)


def test_no_shell_keeps_non_exec_actions(agent, no_shell, models):
    """NO_SHELL — не «выключить узел»: загрузка в каталог моделей, список и удаление моделей работают."""
    (models / "x.gguf").write_bytes(b"GGUF")
    st, r, _ = agent.exec("list_models_dir")
    assert r["ok"] and [f["path"] for f in r["output"]["files"]] == ["x.gguf"], r
    st, r, _ = agent.exec("delete_model", {"path": "x.gguf"})
    assert r["ok"], r


def test_no_shell_blocks_self_update(agent, no_shell, monkeypatch):
    """Ревью Э0 (C4): подписанный self_update поставил бы любой код и снял NO_SHELL — при NO_SHELL обновление только
    вручную на узле; файл не скачивается вовсе. Без NO_SHELL self_update работает (test_agent_capabilities_kept)."""
    fetched = []
    monkeypatch.setattr(node_agent, "self_update", lambda *a, **kw: fetched.append(a) or {"ok": True})
    st, r, _ = agent.exec("self_update", {"url": "http://127.0.0.1:9/node_agent.py", "sha256": "0" * 64})
    assert st == 200 and r["ok"] is False and "BLACKFOX_NO_SHELL" in r["error"] and "вручную" in r["error"], r
    assert fetched == []
    monkeypatch.delenv("BLACKFOX_NO_SHELL")
    st, r, _ = agent.exec("self_update", {"url": "http://127.0.0.1:9/node_agent.py", "sha256": "0" * 64})
    assert r["ok"] is True and len(fetched) == 1, r
