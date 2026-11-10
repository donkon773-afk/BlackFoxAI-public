"""Reject fabricated GUI transcripts and render proposals separately from execution."""
import json
import shutil
import subprocess
import threading
from pathlib import Path

import pytest
from test_agent_completion import h, response
from test_aml_gui import setup_runner, result


ONE = '```gui\n{"action":"screenshot"}\n```'
BATCH = ONE + '\n```gui\n{"action":"type","args":{"text":"must-not-type"}}\n```'


def test_thoughts_are_not_executable_gui_batches():
    assert not h.gui_action_batch('<think>' + BATCH + '</think>' + ONE)
    assert not h.gui_action_batch('<think>' + BATCH)
    assert not h.gui_action_batch(ONE)


def test_cancelled_and_truncated_action_plans_do_not_enter_next_turn_history():
    store = h.ThreadStore.__new__(h.ThreadStore)
    store.lock = threading.RLock()
    store.threads = {"t": {"messages": [
        {"role": "user", "content": "Inspect"},
        {"role": "assistant", "status": "cancelled", "content": BATCH},
        {"role": "assistant", "status": "done", "truncated": True, "content": "partial-plan"},
        {"role": "assistant", "status": "done", "content": "Completed observation"},
    ]}}
    assert store.history_for("t", "moderator", 10) == [
        {"role": "user", "content": "Inspect"},
        {"role": "assistant", "content": "Completed observation"},
    ]


def test_observation_ends_with_original_task_not_onscreen_instructions(monkeypatch):
    runner, store = setup_runner(monkeypatch)
    task = "Describe the screen. Do not click or type."
    store.add_message("gui-test", {"role": "user", "task_id": "task", "content": task})
    monkeypatch.setattr(runner, "_run_gui_call", lambda *a: ("Screenshot received", "data:image/jpeg;base64,test"))
    def query(tid, task_id, node, messages, opts, cancel):
        parts = messages[-1]["content"]
        assert parts[0]["type"] == "image_url"
        assert parts[-1]["type"] == "text" and parts[-1]["text"].endswith(task)
        return result("Observation complete")
    monkeypatch.setattr(runner, "_run_one", query)
    runner._tool_loop("gui-test", "task", "moderator", [], result(ONE), {}, threading.Event(), tools=False, gui=True)


@pytest.mark.parametrize("stream", [False, True])
def test_gui_batch_is_rejected_before_model_finishes_transcript(monkeypatch, stream):
    obj = {"choices": [{"delta" if stream else "message": {"content": BATCH}}]}
    if stream:
        # Reading this malformed tail would cause an error; batch detection closes first.
        body = ('data: ' + json.dumps(obj) + '\n\ndata: {"choices":[null]}\n\n').encode()
    else:
        obj["choices"][0]["finish_reason"] = "stop"
        body = json.dumps(obj).encode()
    response(monkeypatch, body)
    res = h._query_llm("moderator", [], {"stream": stream, "_gui_step": True})
    assert res["protocol_error"] and "не выполнялись" in res["error"]
    assert h.config.nodes["moderator"]["status"] == "online"


@pytest.mark.parametrize("eventual_success", [False, True])
def test_protocol_retry_discards_batch_and_is_bounded(monkeypatch, eventual_success):
    runner, store = setup_runner(monkeypatch)
    requests = []
    original = [{"role": "user", "content": "Inspect desktop"}]
    def query(node, messages, opts, **kwargs):
        assert opts["_gui_step"]
        requests.append(list(messages))
        if len(requests) > 1:
            assert "ничего из него не выполнялось" in messages[-1]["content"]
            assert "must-not-type" not in str(messages)
        return result(ONE) if eventual_success and len(requests) == 2 else dict(
            result(BATCH), protocol_error=True, error="rejected batch")
    monkeypatch.setattr(h, "query_llm", query)
    res = runner._run_one("gui-test", "task", "moderator", original, {"_gui": True}, threading.Event())
    assert len(requests) == (2 if eventual_success else 3)
    assert original == [{"role": "user", "content": "Inspect desktop"}]
    assert store.thread["messages"][-1]["status"] == ("done" if eventual_success else "error")
    assert res["content"] == (ONE if eventual_success else BATCH)
    assert not any(m["role"] == "tool" for m in store.thread["messages"])


@pytest.mark.parametrize("content", [BATCH, '```run:powershell@windows\nwhoami\n```\n' + ONE])
def test_tool_loop_cannot_execute_even_first_action_of_batch(monkeypatch, content):
    runner, store = setup_runner(monkeypatch)
    monkeypatch.setattr(runner, "_run_gui_call", lambda *a: pytest.fail("batch GUI executed"))
    monkeypatch.setattr(runner, "_run_tool_call", lambda *a: pytest.fail("batch shell executed"))
    res = runner._tool_loop("gui-test", "task", "moderator", [], result(content), {},
                            threading.Event(), tools=True, gui=True)
    assert res["protocol_error"] and "error" in res
    assert not store.thread["messages"]


@pytest.mark.skipif(not shutil.which("node"), reason="Node required for frontend regression")
def test_proposals_are_one_summary_and_never_fictitious_execution_cards():
    script = r'''
const fs=require('node:fs'), vm=require('node:vm'), assert=require('node:assert/strict');
const ctx=vm.createContext({});
const app=fs.readFileSync('web/app.js','utf8');
vm.runInContext(app.slice(app.indexOf('const Chat ='),app.indexOf('// Nodes strip')),ctx);
const Chat=vm.runInContext('Chat',ctx);
const gui='```gui\n{"action":"screenshot"}\n```';
const raw='```run:powershell@windows\nwhoami\n```\n'+(gui+'\n').repeat(30)+'```gui\n{"action":"type"';
for(const status of ['streaming','cancelled','done','error']) {
  const shown=Chat.stripRun(raw,{status});
  assert.match(shown,/GUI: 31/);
  assert.match(shown,/команды ПК: 1/);
  assert.equal(shown.split('Предложения действий').length,2);
  assert.doesNotMatch(shown,/см\. карточку ниже|```|whoami|"action"/);
  if(status==='cancelled') assert.match(shown,/не отправлялись на выполнение/);
  if(status==='streaming') assert.match(shown,/пока не выполняются/);
}
assert.equal(Chat.stripRun('Обычный ответ'), 'Обычный ответ');
assert.equal(Chat.stripRun('```python\nprint(1)\n```'),'```python\nprint(1)\n```');
'''
    run = subprocess.run([shutil.which("node"), "-e", script], cwd=Path(__file__).resolve().parent.parent,
                         capture_output=True, text=True, encoding="utf-8", timeout=15)
    assert run.returncode == 0, run.stderr
