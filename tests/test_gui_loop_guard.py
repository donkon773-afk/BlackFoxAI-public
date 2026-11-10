import threading
from test_aml_gui import setup_runner

def test_gui_anti_loop_blocks_consecutive_clicks(monkeypatch):
    from test_aml_gui import h, setup_runner
    runner, store = setup_runner(monkeypatch)
    actions = []
    def execute(node, action, args, **kwargs):
        actions.append((node, action, args))
        return {"ok": True, "output": {"action": "click", "x": 100, "y": 200, "data_url": "data:image/jpeg;base64,test", "width": 1000, "height": 1000}}

    responses = [
        {"content": '```gui\n{"action":"click","args":{"x":100,"y":200}}\n```'},
        {"content": '```gui\n{"action":"click","args":{"x":100,"y":200}}\n```'},
        {"content": '```gui\n{"action":"click","args":{"x":100,"y":200}}\n```'},
        {"content": 'Ок, понял, переключаюсь на команду.'}
    ]
    resp_idx = [0]
    def query(*args, **kwargs):
        r = responses[resp_idx[0]]
        resp_idx[0] += 1
        return r

    monkeypatch.setattr(h, "node_exec", execute)
    monkeypatch.setattr(runner, "_run_one", query)

    result = runner._tool_loop(
        "gui-test", "task", "moderator", [],
        {"content": '```gui\n{"action":"screenshot"}\n```'},
        {"_gui_node": "windows", "_gui_approve": "auto"},
        threading.Event(), tools=False, gui=True
    )

    # First and second clicks are executed, third is BLOCKED
    click_calls = [a for a in actions if a[1] == "gui_click"]
    assert len(click_calls) == 2, f"Expected 2 clicks executed before block, got {len(click_calls)}"
    assert result["content"] == "Ок, понял, переключаюсь на команду."
