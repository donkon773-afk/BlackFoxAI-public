"""AML executor regression checks; no live models, agents, or desktop input."""
import os
import threading
from pathlib import Path

os.environ.setdefault("BLACKFOX_DATA", str(Path(__file__).parent / "_tmpdata" / "aml_gui"))
os.makedirs(os.environ["BLACKFOX_DATA"], exist_ok=True)

import hub_server as h
import node_agent as agent


class MemoryThreads:
    def __init__(self):
        self.thread = {"id": "gui-test", "node": "windows", "messages": [], "mode": "single"}

    def get(self, tid):
        return self.thread

    def history_for(self, *args, **kwargs):
        return []

    def add_message(self, tid, message):
        message = dict(message, id=str(len(self.thread["messages"])))
        self.thread["messages"].append(message)
        return message

    def update_message(self, tid, mid, **patch):
        next(m for m in self.thread["messages"] if m["id"] == mid).update(patch)


def setup_runner(monkeypatch):
    nodes = {key: {"name": key, "enabled": True, "vision": key == "moderator", "gui_enabled": key == "windows",
                   "tag": key, "role": "planner", "color": "#123456", "avatar": "X", "model": key}
             for key in ("a", "b", "moderator", "windows")}
    monkeypatch.setattr(h.config, "nodes", nodes)
    monkeypatch.setitem(h.config.settings, "tools", {"max_steps": 8, "max_fail_streak": 2})
    store = MemoryThreads()
    monkeypatch.setattr(h, "threads", store)
    monkeypatch.setattr(h.security, "audit", lambda *args, **kwargs: None)
    runner = h.TaskRunner()
    return runner, store


def result(content, model="moderator"):
    return {"content": content, "model": model, "tokens": 5, "latency_ms": 1}


def test_aml_only_moderator_executes_on_separate_windows_node(monkeypatch):
    runner, store = setup_runner(monkeypatch)
    actions, model_calls = [], []
    def gui(tid, task, node, call, cancel):
        actions.append((node, call["action"]))
        return "Dev Mode: выполнено", "data:image/png;base64,test" if call["action"] == "screenshot" else None
    monkeypatch.setattr(runner, "_run_gui_call", gui)
    def query(node, messages, opts, **kwargs):
        if node != "moderator":
            assert not any(isinstance(m["content"], list) for m in messages)
            if "Оцени ЧУЖИЕ черновики" in messages[-1]["content"]:
                other = "D2" if node == "a" else "D1"
                return result('*ACC:#' + other + '\nSUM:"план согласован"', node)
            return result("План: проверь экран, открой инкогнито и проверь окно.", node)
        model_calls.append(messages)
        if len(model_calls) == 1:
            return result('```gui\n{"action":"screenshot"}\n```')
        assert isinstance(messages[-1]["content"], list)
        if len(model_calls) == 2:
            return result('```gui\n{"action":"key","args":{"key":"CTRL+SHIFT+N"}}\n```')
        return result("Проверенный итог.")
    monkeypatch.setattr(h, "query_llm", query)
    runner._lab_worker("task", "gui-test", {"nodes": ["a", "b"], "moderator": "moderator", "rounds": 1},
                       h.aml_lab.normalize({}), "Открой тестовый сайт", {"_gui": True, "_gui_node": "windows"},
                       {}, True, threading.Event(), {"responses": []}, False)
    assert actions == [("windows", "screenshot"), ("windows", "key"), ("windows", "screenshot")]
    final = next(m for m in store.thread["messages"] if m.get("lab") == "aml")
    assert final["status"] == "done", final
    assert final["content"] == "Проверенный итог."
    assert final["lab_metrics"]["execution_tokens"] == 10
    assert final["lab_metrics"]["gui_node"] == "windows"
    assert final["lab_metrics"]["frames_valid"] == 2


def test_gui_requires_observation_before_first_mutation(monkeypatch):
    runner, store = setup_runner(monkeypatch)
    actions = []
    monkeypatch.setattr(runner, "_run_gui_call", lambda tid, task, node, call, ev:
                        (actions.append(call["action"]) or "получен снимок", "data:image/png;base64,test"))
    monkeypatch.setattr(runner, "_run_one", lambda *args: result("Проверка завершена"))
    runner._tool_loop("gui-test", "task", "moderator", [], result('```gui\n{"action":"click","args":{"x":1,"y":1}}\n```'),
                     {"_gui_node": "windows"}, threading.Event(), tools=False, gui=True)
    assert actions == ["screenshot"]


def test_failed_fresh_screenshot_blocks_mutation_until_observed_again(monkeypatch):
    runner, store = setup_runner(monkeypatch)
    actions = []
    shot = result('```gui\n{"action":"screenshot"}\n```')
    click = result('```gui\n{"action":"click","args":{"x":1,"y":1}}\n```')
    replies = iter([shot, click, result("Проверка завершена")])
    def gui(tid, task, node, call, ev):
        actions.append(call["action"])
        return ("ошибка: снимок недоступен", None) if len(actions) == 2 else ("снимок", "data:image/png;base64,test")
    monkeypatch.setattr(runner, "_run_gui_call", gui)
    monkeypatch.setattr(runner, "_run_one", lambda *args: next(replies))
    runner._tool_loop("gui-test", "task", "moderator", [], shot, {"_gui_node": "windows"},
                     threading.Event(), tools=False, gui=True)
    assert actions == ["screenshot", "screenshot", "screenshot"]


def test_bad_gui_json_is_reported_without_execution(monkeypatch):
    runner, store = setup_runner(monkeypatch)
    monkeypatch.setattr(runner, "_run_gui_call", lambda *args: (_ for _ in ()).throw(AssertionError("must not execute")))
    monkeypatch.setattr(runner, "_run_one", lambda *args: result("Не удалось разобрать действие"))
    runner._tool_loop("gui-test", "task", "moderator", [], result('```gui\n{"action":"click"}\n{"action":"type"}\n```'),
                     {"_gui_node": "windows"}, threading.Event(), tools=False, gui=True)
    message = store.thread["messages"][-1]
    assert message["gui_action"] == "format" and message["ok"] is False


def test_gui_step_limit_reports_unexecuted_command(monkeypatch):
    runner, store = setup_runner(monkeypatch)
    monkeypatch.setitem(h.config.settings, "tools", {"max_steps": 1})
    shot = result('```gui\n{"action":"screenshot"}\n```')
    monkeypatch.setattr(runner, "_run_gui_call", lambda *args: ("снимок", "data:image/png;base64,test"))
    monkeypatch.setattr(runner, "_run_one", lambda *args: shot)
    r = runner._tool_loop("gui-test", "task", "moderator", [], shot, {"_gui_node": "windows"},
                         threading.Event(), tools=False, gui=True)
    assert "error" in r and "Последняя" in r["error"]
    assert store.thread["messages"][-1]["gui_action"] == "limit"


def test_missing_moderator_vision_rejected_before_worker(monkeypatch):
    runner, store = setup_runner(monkeypatch)
    monkeypatch.setitem(h.config.nodes["moderator"], "vision", False)
    task, error = runner.start("gui-test", "aml", "windows", "Открой сайт",
                               {"gui": True, "gui_node": "windows",
                                "council": {"nodes": ["a", "b"], "moderator": "moderator"}})
    assert task is None and "модератора" in error
    assert not runner.active


def test_controlled_pc_does_not_need_its_own_vision_model(monkeypatch):
    runner, store = setup_runner(monkeypatch)
    monkeypatch.setattr(h, "node_exec", lambda node, action, args, **kwargs:
                        {"ok": True, "output": {"data_url": "data:image/png;base64,test", "width": 1, "height": 1}})
    text, image = runner._run_gui_call("gui-test", "task", "windows",
                                      {"action": "screenshot", "args": {}}, threading.Event())
    assert image == "data:image/png;base64,test"
    assert store.thread["messages"][-1]["ok"]


class FakeFunction:
    def __init__(self, fn):
        self.fn = fn
    def __call__(self, *args):
        return self.fn(*args)


def fake_windows(monkeypatch, send):
    class DLL:
        def __init__(self):
            self.functions = {}
        def __getattr__(self, key):
            if key not in self.functions:
                self.functions[key] = FakeFunction(lambda *args: 1)
            return self.functions[key]
    user, kernel, gdi = DLL(), DLL(), DLL()
    user.functions["GetUserObjectInformationW"] = FakeFunction(lambda desk, flag, name, size, needed: (setattr(name, "value", "Default") or 1))
    kernel.functions["ProcessIdToSessionId"] = FakeFunction(lambda pid, sid: (setattr(sid._obj, "value", 1) or 1))
    user.functions["SendInput"] = FakeFunction(send)
    monkeypatch.setattr(agent, "IS_WIN", True)
    monkeypatch.setattr(agent.ctypes, "WinDLL", lambda name, **kwargs: {"user32": user, "kernel32": kernel, "gdi32": gdi}[name])
    return user


def test_unicode_input_uses_sendinput_and_checks_return_count(monkeypatch):
    captured = []
    def send(count, inputs, size):
        captured.extend((inputs[i].ki.wScan, inputs[i].ki.dwFlags) for i in range(count))
        return count
    fake_windows(monkeypatch, send)
    r = agent.run_gui_action("gui_type", {"text": "AЯ😀"})
    assert r["ok"]
    assert [scan for scan, flags in captured if flags == 4] == [65, 1071, 0xD83D, 0xDE00]
    assert all(flags in (4, 6) for scan, flags in captured)
    fake_windows(monkeypatch, lambda count, inputs, size: 0)
    assert agent.run_gui_action("gui_type", {"text": "test"})["ok"] is False


def test_incognito_modifier_keys_are_released(monkeypatch):
    user = fake_windows(monkeypatch, lambda *args: 0)
    keys = []
    user.functions["keybd_event"] = FakeFunction(lambda vk, scan, flags, extra: keys.append((vk, flags)))
    assert agent.run_gui_action("gui_key", {"key": "CTRL+SHIFT+N"})["ok"]
    assert keys == [(0x11, 0), (0x10, 0), (0x4E, 0), (0x4E, 2), (0x10, 2), (0x11, 2)]
