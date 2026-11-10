"""Screenshot format handoff through the actual Dev Mode tool loop."""
import threading
import pytest
from test_aml_gui import h, setup_runner

JPEG = '/9j/4AAQSkZJRgABAQAAAQABAAD/2wBDAAIBAQEBAQIBAQECAgICAgQDAgICAgUEBAMEBgUGBgYFBgYGBwkIBgcJBwYGCAsICQoKCgoKBggLDAsKDAkKCgr/2wBDAQICAgICAgUDAwUKBwYHCgoKCgoKCgoKCgoKCgoKCgoKCgoKCgoKCgoKCgoKCgoKCgoKCgoKCgoKCgoKCgoKCgr/wAARCAACAAIDASIAAhEBAxEB/8QAHwAAAQUBAQEBAQEAAAAAAAAAAAECAwQFBgcICQoL/8QAtRAAAgEDAwIEAwUFBAQAAAF9AQIDAAQRBRIhMUEGE1FhByJxFDKBkaEII0KxwRVS0fAkM2JyggkKFhcYGRolJicoKSo0NTY3ODk6Q0RFRkdISUpTVFVWV1hZWmNkZWZnaGlqc3R1dnd4eXqDhIWGh4iJipKTlJWWl5iZmqKjpKWmp6ipqrKztLW2t7i5usLDxMXGx8jJytLT1NXW19jZ2uHi4+Tl5ufo6erx8vP09fb3+Pn6/8QAHwEAAwEBAQEBAQEBAQAAAAAAAAECAwQFBgcICQoL/8QAtREAAgECBAQDBAcFBAQAAQJ3AAECAxEEBSExBhJBUQdhcRMiMoEIFEKRobHBCSMzUvAVYnLRChYkNOEl8RcYGRomJygpKjU2Nzg5OkNERUZHSElKU1RVVldYWVpjZGVmZ2hpanN0dXZ3eHl6goOEhYaHiImKkpOUlZaXmJmaoqOkpaanqKmqsrO0tba3uLm6wsPExcbHyMnK0tPU1dbX2Nna4uPk5ebn6Onq8vP09fb3+Pn6/9oADAMBAAIRAxEAPwD+f+iiigD/2Q=='


def test_human_jpeg_screenshot_reaches_model_in_dev_mode(monkeypatch):
    runner, store = setup_runner(monkeypatch)
    image = "data:image/jpeg;base64," + JPEG
    actions, observed = [], []
    def execute(node, action, args, **kwargs):
        actions.append((node, action))
        return {"ok": True, "output": {"data_url": image, "width": 2, "height": 2}}
    def query(thread_id, task_id, node, messages, options, cancel):
        parts = messages[-1]["content"]
        assert isinstance(parts, list), "Screenshot was rejected before VLM handoff"
        observed.extend(p["image_url"]["url"] for p in parts if p.get("type") == "image_url")
        assert observed == [image]
        return {"content": "Осмотр завершён", "tokens": 1}
    monkeypatch.setattr(h, "node_exec", execute)
    monkeypatch.setattr(runner, "_run_one", query)
    result = runner._tool_loop("gui-test", "task", "moderator", [],
        {"content": '```gui\n{"action":"screenshot"}\n```'},
        {"_gui_node": "windows", "_gui_approve": "confirm"}, threading.Event(), tools=False, gui=True)
    assert result["content"] == "Осмотр завершён"
    assert actions == [("windows", "gui_screenshot")]
    assert store.thread["messages"][-1]["ok"] is True
    assert image not in str(store.thread["messages"])


@pytest.mark.parametrize("value", [None, {}, ["data:image/jpeg;base64,x"], 7,
    "data:image/gif;base64,R0lGODlh", "data:text/html;base64,PGI+",
    "data:image/jpeg;base64," + "A" * (32 * 1024 * 1024)], ids=["none", "object", "list", "number", "gif", "html", "oversize"])
def test_bad_or_oversized_screenshot_is_not_forwarded(monkeypatch, value):
    runner, store = setup_runner(monkeypatch)
    monkeypatch.setattr(h, "node_exec", lambda *a, **kw:
        {"ok": True, "output": {"data_url": value, "width": 2, "height": 2}})
    text, image = runner._run_gui_call("gui-test", "task", "windows",
        {"action": "screenshot", "args": {}}, threading.Event())
    assert image is None
    assert store.thread["messages"][-1]["ok"] is False
    assert "некорректный или слишком большой" in text
