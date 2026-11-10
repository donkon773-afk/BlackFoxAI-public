"""Incomplete model output must never become a command or a successful reply."""
import io
import json
import threading

import pytest
import hub_server as h
from test_aml_gui import setup_runner, result


def response(monkeypatch, body):
    monkeypatch.setitem(h.config.nodes, "moderator", {
        "name": "test", "model": "test", "endpoint": "http://test/v1/chat/completions"})
    monkeypatch.setattr(h, "tcp_reachable", lambda *a, **k: "")
    monkeypatch.setattr(h, "node_urlopen", lambda *a, **k: io.BytesIO(body))


@pytest.mark.parametrize("stream", [False, True])
def test_token_limit_is_preserved_from_server(monkeypatch, stream):
    choice = {"finish_reason": "length", "delta" if stream else "message": {"content": "partial"}}
    obj = {"choices": [choice], "usage": {"completion_tokens": 8}}
    body = ("data: " + json.dumps(obj) + "\n\ndata: [DONE]\n\n" if stream else json.dumps(obj)).encode()
    response(monkeypatch, body)
    res = h._query_llm("moderator", [], {"stream": stream, "max_tokens": 8})
    assert res["finish_reason"] == "length" and res["truncated"] is True


def test_abrupt_stream_end_is_an_error_with_partial_text(monkeypatch):
    body = ('data: ' + json.dumps({"choices": [{"delta": {"content": "partial"}}]}) + '\n\n').encode()
    response(monkeypatch, body)
    res = h._query_llm("moderator", [], {"stream": True})
    assert "оборвался" in res["error"] and res["content"] == "partial"


def test_complete_retry_replaces_partial_command_before_execution(monkeypatch):
    runner, store = setup_runner(monkeypatch)
    observed = []
    def query(node, messages, opts, **kw):
        observed.append(opts["max_tokens"])
        if len(observed) == 1:
            return dict(result('```run:powershell@windows\nthrow "must not run"'), finish_reason="length", truncated=True)
        return dict(result("Полный ответ"), finish_reason="stop", truncated=False)
    monkeypatch.setattr(h, "query_llm", query)
    res = runner._run_one("gui-test", "task", "moderator", [], {"max_tokens": 2048}, threading.Event())
    assert observed == [2048, 4096]
    assert res["content"] == "Полный ответ" and res["tokens"] == 10
    msg = store.thread["messages"][-1]
    assert msg["status"] == "done" and msg["generation_attempts"] == 2 and not msg["truncated"]
    assert 'throw' not in msg['content']


def test_persistent_limit_stops_with_error_instead_of_done(monkeypatch):
    runner, store = setup_runner(monkeypatch)
    limits = []
    def query(node, messages, opts, **kw):
        limits.append(opts["max_tokens"])
        return dict(result("partial"), finish_reason="length", truncated=True)
    monkeypatch.setattr(h, "query_llm", query)
    res = runner._run_one("gui-test", "task", "moderator", [], {"max_tokens": 2048}, threading.Event())
    assert limits == [2048, 4096, 8192]
    assert "error" in res and store.thread["messages"][-1]["status"] == "error"


def test_cancellation_prevents_regeneration(monkeypatch):
    runner, store = setup_runner(monkeypatch)
    cancel = threading.Event()
    calls = []
    def query(*a, **k):
        calls.append(1)
        cancel.set()
        return dict(result("partial"), finish_reason="length")
    monkeypatch.setattr(h, "query_llm", query)
    runner._run_one("gui-test", "task", "moderator", [], {"max_tokens": 2048}, cancel)
    assert len(calls) == 1 and store.thread["messages"][-1]["status"] == "cancelled"


def test_dev_mode_observes_desktop_when_model_only_writes_prose(monkeypatch):
    runner, store = setup_runner(monkeypatch)
    actions, images = [], []
    monkeypatch.setattr(runner, "_run_gui_call", lambda tid, task, node, call, ev:
                        (actions.append(call["action"]) or "снимок", "data:image/jpeg;base64,test"))
    def again(tid, task, node, messages, opts, ev):
        images.extend(p for p in messages[-1]["content"] if p.get("type") == "image_url")
        return result("Экран проверен")
    monkeypatch.setattr(runner, "_run_one", again)
    runner._tool_loop("gui-test", "task", "moderator", [], result("Сделайте всё вручную"),
                     {"_gui_node": "windows"}, threading.Event(), tools=False, gui=True)
    assert actions == ["screenshot"] and len(images) == 1


def test_dev_mode_does_not_execute_shell_before_first_observation(monkeypatch):
    runner, store = setup_runner(monkeypatch)
    monkeypatch.setattr(runner, "_run_tool_call", lambda *a: pytest.fail("unobserved shell must not run"))
    monkeypatch.setattr(runner, "_run_gui_call", lambda *a: ("снимок", "data:image/jpeg;base64,test"))
    monkeypatch.setattr(runner, "_run_one", lambda *a: result("Экран проверен"))
    runner._tool_loop("gui-test", "task", "moderator", [], result('```run:powershell@windows\nwhoami\n```'),
                     {"_gui_node": "windows"}, threading.Event(), tools=True, gui=True)


def test_wrong_shell_fence_gets_format_feedback_without_execution(monkeypatch):
    runner, store = setup_runner(monkeypatch)
    feedback = []
    monkeypatch.setattr(runner, "_run_tool_call", lambda *a: pytest.fail("display-only block must not execute"))
    def again(tid, task, node, messages, opts, ev):
        feedback.append(messages[-1]["content"])
        return result("Остановлено")
    monkeypatch.setattr(runner, "_run_one", again)
    runner._tool_loop("gui-test", "task", "moderator", [], result('```powershell@windows\nwhoami\n```'),
                     {}, threading.Event(), tools=True)
    assert len(feedback) == 1 and 'неверный тег' in feedback[0]


def test_cut_off_answer_cannot_execute_an_earlier_complete_command(monkeypatch):
    runner, store = setup_runner(monkeypatch)
    monkeypatch.setattr(runner, "_run_tool_call", lambda *a: pytest.fail("partial response must not execute"))
    res = runner._tool_loop("gui-test", "task", "moderator", [],
                           dict(result('```run:powershell@windows\nwhoami\n```\nMore...'), finish_reason="length"),
                           {}, threading.Event(), tools=True)
    assert "error" in res


def test_repeated_gui_format_errors_are_reported_as_failure(monkeypatch):
    runner, store = setup_runner(monkeypatch)
    bad = result('```gui\n{"action":"run:powershell@windows"}\n```')
    seen = []
    def again(tid, task, node, messages, opts, ev):
        seen.append(messages[-1]['content'])
        if len(seen) == 1:
            return bad
        final = store.add_message(tid, {'role':'assistant','status':'done','content':'Не получилось'})
        return dict(result('Не получилось'), _message_id=final['id'])
    monkeypatch.setattr(runner, '_run_one', again)
    monkeypatch.setattr(runner, '_run_gui_call', lambda *a: pytest.fail('invalid actions must not execute'))
    res = runner._tool_loop('gui-test','task','moderator',[],bad,{'_gui_node':'windows'},threading.Event(),tools=True,gui=True)
    assert res['execution_stopped'] == 'failure_limit' and 'error' in res
    assert 'PowerShell' in seen[0] and 'screenshot' in seen[0]
    assert store.thread['messages'][-1]['status'] == 'error'
