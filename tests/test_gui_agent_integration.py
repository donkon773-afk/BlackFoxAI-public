"""Boundary and approval checks. Never send actual desktop input."""
import json
from pathlib import Path
import subprocess
import sys
import threading
from types import SimpleNamespace

import pytest

from test_aml_gui import h, setup_runner
import node_agent as node
from integrations.gui_agent.worker import validate


@pytest.mark.parametrize("action,args", [
    ("gui_click", {"x": -1, "y": 1}), ("gui_move", {"x": 100, "y": 0}),
    ("gui_drag", {"x": 1, "y": 1, "start_x": 100, "start_y": 1}),
    ("gui_click", {"x": 1, "y": 1, "button": "bad"}),
    ("gui_click", {"x": 1, "y": 1, "clicks": 3}),
    ("gui_scroll", {"clicks": 21}), ("gui_scroll", {"clicks": True}),
    ("gui_move", {"x": float("nan"), "y": 1}),
    ("gui_move", {"x": 0.3, "y": 1}),
    ("gui_type", {"text": "x" * 101}), ("gui_type", {"text": "x\n"}),
    ("gui_key", {"key": "WIN+R"}), ("run_command", {"command": "whoami"}),
])
def test_worker_rejects_unsafe_or_ambiguous_parameters(action, args):
    with pytest.raises(ValueError):
        validate(action, args, 100, 100)


@pytest.mark.parametrize("action,args", [
    ("gui_click", {"x": 99, "y": 0, "button": "right", "clicks": 2}),
    ("gui_move", {"x": 10, "y": 10}), ("gui_scroll", {"clicks": -20}),
    ("gui_drag", {"start_x": 1, "start_y": 2, "x": 3, "y": 4}),
    ("gui_type", {"text": "Привет 😀"}), ("gui_key", {"key": "ctrl+shift+n"}),
])
def test_worker_accepts_supported_parameters(action, args):
    assert validate(action, args, 100, 100)


@pytest.mark.parametrize("action", ["move", "scroll", "drag"])
def test_new_actions_keep_approval_gate_and_denial(monkeypatch, action):
    runner, store = setup_runner(monkeypatch)
    calls, output, ready = [], [], threading.Event()
    original = store.update_message
    def update(tid, mid, **patch):
        original(tid, mid, **patch)
        if patch.get("status") == "pending":
            ready.set()
    monkeypatch.setattr(store, "update_message", update)
    monkeypatch.setattr(h, "node_exec", lambda *a, **kw: calls.append(a) or {"ok": True})
    cancel = threading.Event()
    worker = threading.Thread(target=lambda: output.append(runner._run_gui_call(
        "gui-test", "task", "windows", {"action": action, "args": {"x": 1, "y": 2, "clicks": 1}, "_approve": "confirm"}, cancel)))
    worker.start()
    try:
        assert ready.wait(3)
        assert calls == []
        assert runner.approve(store.thread["messages"][-1]["id"], False, by="test")
        worker.join(3)
        assert not worker.is_alive()
        assert calls == []
        assert "отклонено" in output[0][0]
    finally:
        cancel.set()
        worker.join(3)


def test_parser_and_node_whitelist_reject_shell():
    assert h.parse_gui_calls('```gui\n{"action":"run_command"}\n```') == []
    for name in ("move", "scroll", "drag"):
        assert h.parse_gui_calls('```gui\n' + json.dumps({"action": name}) + '\n```')
        assert "gui_" + name in node.ACTIONS


def test_click_summary_names_button_before_approval(monkeypatch):
    runner, store = setup_runner(monkeypatch)
    monkeypatch.setattr(h, "node_exec", lambda *a, **kw: {"ok": True})
    runner._run_gui_call("gui-test", "task", "windows", {"action": "click",
        "args": {"x": 1, "y": 2, "button": "right"}, "_approve": "auto"}, threading.Event())
    assert "right" in store.thread["messages"][-1]["gui_summary"]


def test_unpaired_node_cannot_reach_optional_worker(monkeypatch):
    monkeypatch.setattr(node, "AGENT_SECRET", "")
    monkeypatch.setenv("BLACKFOX_GUI_BACKEND", "human")
    monkeypatch.setattr(node, "run_gui_action", lambda *a: pytest.fail("Must reject before GUI backend"))
    assert not node.run_action("gui_move", {"x": 1, "y": 2})["ok"]


def test_worker_process_timeout_and_protocol_failure_are_closed(monkeypatch):
    monkeypatch.setenv("BLACKFOX_GUI_PYTHON", sys.executable)
    def timeout(*args, **kwargs):
        raise subprocess.TimeoutExpired(args[0], 14)
    monkeypatch.setattr(node.subprocess, "run", timeout)
    assert "timed out" in node.run_gui_worker("gui_type", {"text": "private-marker"})["error"]
    monkeypatch.setattr(node.subprocess, "run", lambda *a, **kw: SimpleNamespace(returncode=0, stdout=b'[]'))
    assert not node.run_gui_worker("gui_move", {})["ok"]
    monkeypatch.setattr(node.subprocess, "run", lambda *a, **kw: SimpleNamespace(returncode=0, stdout=b'{"ok":true,"output":{}}'))
    assert node.run_gui_worker("gui_move", {})["ok"]


def test_missing_worker_runtime_fails_without_native_fallback(monkeypatch):
    monkeypatch.delenv("BLACKFOX_GUI_PYTHON", raising=False)
    result = node.run_gui_worker("gui_click", {"x": 1, "y": 2})
    assert result["ok"] is False


def test_machine_settings_survive_launch_and_invalid_file_fails_closed(monkeypatch, tmp_path):
    monkeypatch.delenv("BLACKFOX_GUI_BACKEND", raising=False)
    monkeypatch.delenv("BLACKFOX_GUI_PYTHON", raising=False)
    monkeypatch.setattr(node, "AGENT_FILE", str(tmp_path / "node_agent.py"))
    path = tmp_path / "gui_backend.json"
    assert node.gui_worker_settings()["backend"] == "native"
    path.write_text(json.dumps({"backend": "human", "python": sys.executable}), encoding="utf-8")
    assert node.gui_worker_settings() == {"backend": "human", "python": sys.executable}
    monkeypatch.setenv("BLACKFOX_GUI_BACKEND", "native")
    assert node.gui_worker_settings()["backend"] == "native"
    path.write_text("broken", encoding="utf-8")
    assert node.gui_worker_settings()["backend"] == "invalid"


def test_node_and_core_still_have_no_optional_imports():
    import ast
    for name in ("node_agent.py", "hub_server.py", "security_store.py", "blackfox_core.py"):
        tree = ast.parse((Path(__file__).parents[1] / name).read_text(encoding="utf-8-sig"))
        imported = {n.names[0].name.split(".")[0] for n in ast.walk(tree) if isinstance(n, ast.Import)}
        imported.update(n.module.split(".")[0] for n in ast.walk(tree) if isinstance(n, ast.ImportFrom) and n.module)
        assert not imported & {"dxcam", "numpy", "cv2", "pydantic", "fastapi", "requests"}
