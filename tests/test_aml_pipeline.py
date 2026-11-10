"""Pipeline AML checks use local doubles; never control a real desktop."""
import json
import io
import threading

import pytest

import aml_pipeline as protocol
from aml_codec import AMLCodec, AMLError
import hub_server as h
from test_aml_gui import setup_runner, result


def test_streamed_openai_usage_counts_prompt_and_completion_tokens(monkeypatch):
    monkeypatch.setitem(h.config.nodes, "a", {"endpoint": "http://node/v1/chat/completions", "model": "a",
                                                "name": "a", "enabled": True, "timeout_s": 5})
    monkeypatch.setattr(h, "tcp_reachable", lambda *args, **kwargs: "")
    events = [
        {"choices": [{"delta": {"content": "ok"}}]},
        {"choices": [], "usage": {"prompt_tokens": 19, "completion_tokens": 2}},
    ]
    body = "".join("data: " + json.dumps(e) + "\n\n" for e in events) + "data: [DONE]\n\n"
    captured = {}
    def open_node(req, timeout):
        captured.update(json.loads(req.data.decode("utf-8")))
        return io.BytesIO(body.encode("utf-8"))
    monkeypatch.setattr(h, "node_urlopen", open_node)
    res = h._query_llm("a", [{"role": "user", "content": "test"}], {"stream": True, "_include_usage": True})
    assert captured["stream_options"] == {"include_usage": True}
    assert res["prompt_tokens"] == 19 and res["tokens"] == 2
    assert res["completion_tokens_reported"] is True


def handoff(summary="Facts", nxt="Continue"):
    return '```handoff\n' + json.dumps({"f": summary, "n": nxt}, ensure_ascii=False) + '\n```'


def test_handoff_roundtrip_preserves_quotes_unicode_and_lines():
    text = 'Факт "точный"\nпуть C:\\dir\r\n😀'
    outgoing = protocol.prepare(handoff(text), "pipe-1", "a", "b", 1, 1500, now_ms=1)
    assert outgoing["metrics"]["valid"] and not outgoing["metrics"]["truncated"]
    decoded = AMLCodec.decode(outgoing["frame"])
    assert decoded["body"]["summary"] == protocol._wire_text(text)
    assert decoded["sender"] == "a" and decoded["recipient"] == "b" and decoded["seq"] == 1
    assert outgoing["metrics"]["sent_bytes"] == len(outgoing["text"].encode('utf-8'))
    assert json.loads(outgoing["text"]) == {"f": text, "n": "Continue"}
    assert "session" not in outgoing["text"] and "sender" not in outgoing["text"]
    assert text in outgoing["display"]


def test_valid_json_prefix_is_forwarded_and_trailing_prose_is_discarded():
    valid = json.dumps({"f": "Сохранённый факт", "n": "Следующий этап"}, ensure_ascii=False)
    raw = valid + "\n\n### Итоговая таблица\n\n| черновик модели | обрезан"
    outgoing = protocol.prepare(raw, "pipe-1", "a", "b", 1, 1500, now_ms=1)
    assert outgoing["metrics"]["valid"]
    assert outgoing["metrics"]["ignored_tail_chars"] == len(raw[len(valid):].strip())
    assert json.loads(outgoing["text"]) == json.loads(valid)
    assert "Итоговая таблица" not in outgoing["text"]
    assert AMLCodec.decode(outgoing["frame"])["body"]["summary"] == "Сохранённый факт"


def test_prose_before_json_prefix_is_still_rejected():
    raw = "Пояснение: " + json.dumps({"f": "Facts", "n": "Continue"})
    outgoing = protocol.prepare(raw, "pipe-1", "a", "b", 1, 1500)
    assert not outgoing["metrics"]["valid"]
    assert not outgoing["text"] and outgoing["error"]


@pytest.mark.parametrize("raw", ['plain response', '{"f":4,"n":""}', '{"f":"","n":""}', '{"f":"x"}', '{"f":"x","n":"","extra":4}', '{"summary":"x","next":""}'])
def test_wrong_model_format_is_rejected_without_text_fallback(raw):
    outgoing = protocol.prepare(raw, "pipe-1", "a", "b", 1, 500)
    assert not outgoing["metrics"]["valid"] and not outgoing["frame"]
    assert outgoing["text"] == "" and outgoing["error"]


def test_oversize_handoff_is_rejected_without_truncation_and_codec_failure_is_visible(monkeypatch):
    outgoing = protocol.prepare(handoff("x"*800, "y"*500), "pipe-1", "a", "b", 1, 200)
    assert not outgoing["metrics"]["valid"] and not outgoing["metrics"]["truncated"]
    assert outgoing["text"] == "" and "превышает лимит" in outgoing["error"]
    monkeypatch.setattr(AMLCodec, "encode", lambda *a: (_ for _ in ()).throw(AMLError("codec failure")))
    outgoing = protocol.prepare(handoff(), "pipe-1", "a", "b", 1, 200)
    assert not outgoing["metrics"]["valid"] and "codec failure" in outgoing["error"]


def run_pipeline(runner, opts=None, count=3):
    keys = ["a", "b", "moderator"][:count]
    plan = {"stages": [{"name": f"Step {i+1}", "nodes": [{"key": key}], "context": "all"} for i,key in enumerate(keys)]}
    legacy = {"mode": "pipeline", "responses": []}
    runner._worker("task", "gui-test", plan, "Solve the task", {"_pipeline_aml": True, **(opts or {})},
                   {}, True, threading.Event(), legacy)
    return legacy


def test_pipeline_forwards_only_predecessor_and_records_metrics(monkeypatch):
    runner, store = setup_runner(monkeypatch)
    calls = []
    def query(node, messages, opts, **kw):
        calls.append((node, messages[-1]["content"]))
        return result("Human final" if node == "moderator" else handoff(node))
    monkeypatch.setattr(h, "query_llm", query)
    legacy = run_pipeline(runner)
    assert legacy["status"] == "completed"
    assert '"f":"a"' in calls[1][1]
    assert '"f":"b"' in calls[2][1] and '"f":"a"' not in calls[2][1]
    x = store.thread["messages"][-1]["pipeline_metrics"]
    assert x["frames_valid"] == 2 and x["invalid_frames"] == 0 and x["stages_completed"] == 3
    assert x["completion_tokens"] == 15 and x["status"] == "done"
    assert len([m for m in store.thread["messages"] if m.get("pipeline_handoff")]) == 2


def test_aml_intermediate_stage_is_token_bounded_and_final_stage_is_warned(monkeypatch):
    runner, _ = setup_runner(monkeypatch)
    calls = []
    def query(node, messages, opts, **kw):
        calls.append((node, opts["max_tokens"], "Лимит всего JSON — 1000 символов" in messages[0]["content"],
                      "не придумывай измерения" in messages[0]["content"].lower()))
        return result(handoff("Краткий факт") if node != "moderator" else "Итог")
    monkeypatch.setattr(h, "query_llm", query)
    legacy = run_pipeline(runner, {"max_tokens": 2048})
    assert legacy["status"] == "completed"
    assert calls == [
        ("a", 384, True, False),
        ("b", 384, True, False),
        ("moderator", 2048, False, True),
    ]


def test_pipeline_rejects_invalid_handoff_and_stops_without_forwarding_prose(monkeypatch):
    runner, store = setup_runner(monkeypatch)
    calls = []
    def query(node, messages, opts, **kw):
        calls.append(messages[-1]["content"])
        return result("Unstructured facts" if node == "a" else "Final")
    monkeypatch.setattr(h, "query_llm", query)
    legacy = run_pipeline(runner, count=2)
    assert len(calls) == 1
    assert legacy["status"] == "failed"
    x = store.thread["messages"][-1]["pipeline_metrics"]
    assert x["invalid_frames"] == 1 and x["frames_valid"] == 0


@pytest.mark.parametrize("reply", [{"error":"offline"}, {"content":"","tokens":0,"latency_ms":1,"model":"fake"}])
def test_failed_or_empty_stage_stops_pipeline(monkeypatch, reply):
    runner, store = setup_runner(monkeypatch)
    calls = []
    monkeypatch.setattr(h, "query_llm", lambda node, *a, **kw: (calls.append(node) or reply))
    legacy = run_pipeline(runner)
    assert calls == ["a"] and legacy["status"] == "failed"
    x = store.thread["messages"][-1]["pipeline_metrics"]
    assert x["status"] == "error" and x["stages_completed"] == 0


def test_only_final_stage_executes_gui_and_tokens_include_loop(monkeypatch):
    runner, store = setup_runner(monkeypatch)
    actions, moderator_calls = [], []
    def query(node, messages, opts, **kw):
        if node != "moderator":
            assert not any(isinstance(m["content"], list) for m in messages)
            return result(handoff(node))
        moderator_calls.append(messages)
        assert isinstance(messages[-1]["content"], list)
        if len(moderator_calls) == 1: return result('```gui\n{"action":"key","args":{"key":"ENTER"}}\n```')
        return result("Verified final")
    monkeypatch.setattr(h, "query_llm", query)
    monkeypatch.setattr(runner, "_run_gui_call", lambda tid, task, node, call, ev:
                        (actions.append((node,call["action"])) or "done", "data:image/png;base64,test" if call["action"] == "screenshot" else None))
    run_pipeline(runner, {"_gui":True,"_gui_node":"windows"})
    assert actions == [("windows","screenshot"),("windows","key"),("windows","screenshot")]
    x = store.thread["messages"][-1]["pipeline_metrics"]
    assert x["completion_tokens"] == 20 and x["execution_calls"] == 2


def test_vision_is_checked_on_final_stage_before_start(monkeypatch):
    runner, store = setup_runner(monkeypatch)
    monkeypatch.setitem(h.config.settings,"pipeline",[{"node":"moderator"},{"node":"a"}])
    task, error = runner.start("gui-test","pipeline","windows","Task",{"gui":True,"gui_node":"windows","pipeline_protocol":"aml"})
    assert task is None and "последнего этапа" in error


def test_pipeline_protocol_api_persists_and_rejects_invalid_values(hub):
    client = hub["user"]
    status, r = client.call('/api/threads/create',{"mode":"pipeline","pipeline_protocol":"aml"})
    assert status == 200 and r["thread"]["pipeline_protocol"] == "aml"
    tid = r["thread"]["id"]
    status, r = client.call('/api/threads/meta',{"thread_id":tid,"pipeline_protocol":"text"})
    assert status == 200 and r["thread"]["pipeline_protocol"] == "text"
    for value in ("bad",{"bad":1},None):
        assert client.call('/api/threads/meta',{"thread_id":tid,"pipeline_protocol":value})[0] == 400
        assert client.call('/api/threads/create',{"pipeline_protocol":value})[0] == 400
        status, r = client.call('/api/execute',{"thread_id":tid,"mode":"pipeline","prompt":"Task","pipeline_protocol":value})
        assert status == 400, r


def test_two_stage_pipeline_plan_replaces_three_stage_default(monkeypatch):
    setup_runner(monkeypatch)
    monkeypatch.setitem(h.config.settings, "pipeline", [{"node": "a"}, {"node": "b"}, {"node": "moderator"}])
    custom = {"common_plan": "Keep the constraint", "stages": [
        {"name": "Review", "nodes": [{"key": "b"}], "instruction": "Check the plan", "context": "all"},
        {"name": "Final", "nodes": [{"key": "moderator"}], "instruction": "Answer", "context": "last"}]}
    normalized = h.normalize_pipeline_plan(custom)
    actual = h.plan_for("pipeline", "a", {"pipeline_plan": normalized})
    assert actual["common_plan"] == "Keep the constraint"
    assert [s["nodes"][0]["key"] for s in actual["stages"]] == ["b", "moderator"]
    assert [s["instruction"] for s in actual["stages"]] == ["Check the plan", "Answer"]
    for invalid in ({"stages": custom["stages"][:1]},
                    {"stages": [{**custom["stages"][0], "nodes": [{"key": "a"}, {"key": "b"}]}, custom["stages"][1]]},
                    {"stages": [{**custom["stages"][0], "nodes": [{"key": "missing"}]}, custom["stages"][1]]},
                    {"common_plan": 7, "stages": custom["stages"]},
                    {"stages": [{**custom["stages"][0], "instruction": 7}, custom["stages"][1]]}):
        with pytest.raises(ValueError):
            h.normalize_pipeline_plan(invalid)


def test_two_stage_custom_plan_completes_one_valid_aml_transfer(monkeypatch):
    runner, store = setup_runner(monkeypatch)
    plan = h.normalize_pipeline_plan({"stages": [
        {"name": "Draft", "nodes": [{"key": "a"}], "instruction": "Plan"},
        {"name": "Final", "nodes": [{"key": "moderator"}], "instruction": "Answer"}]})
    calls = []
    def query(node, messages, opts, **kw):
        calls.append((node, messages[-1]["content"]))
        return result(handoff("Constraint preserved") if node == "a" else "Final answer")
    monkeypatch.setattr(h, "query_llm", query)
    legacy = {"mode": "pipeline", "responses": []}
    runner._worker("task", "gui-test", plan, "Task", {"_pipeline_aml": True},
                   {}, True, threading.Event(), legacy)
    assert [node for node, _ in calls] == ["a", "moderator"]
    assert '"f":"Constraint preserved"' in calls[1][1]
    assert store.thread["messages"][-1]["pipeline_metrics"]["frames_valid"] == 1
    assert store.thread["messages"][-1]["pipeline_metrics"]["stages_completed"] == 2


def test_pipeline_plan_api_persists_two_stages_and_rejects_one(hub):
    client = hub["user"]
    plan = {"common_plan": "Keep limits", "stages": [
        {"name": "Draft", "nodes": [{"key": "pc_primary"}], "instruction": "Plan", "context": "all"},
        {"name": "Final", "nodes": [{"key": "macbook"}], "instruction": "Summarize", "context": "last"}]}
    status, response = client.call('/api/threads/create', {"mode": "pipeline", "pipeline_protocol": "aml", "pipeline_plan": plan})
    assert status == 200, response
    tid = response["thread"]["id"]
    assert len(response["thread"]["pipeline_plan"]["stages"]) == 2
    assert response["thread"]["pipeline_protocol"] == "aml"
    edited = json.loads(json.dumps(plan))
    edited["stages"][0]["nodes"] = [{"key": "laptop_3070"}]
    status, response = client.call('/api/threads/meta', {"thread_id": tid, "pipeline_plan": edited})
    assert status == 200, response
    assert response["thread"]["pipeline_plan"]["stages"][0]["nodes"][0]["key"] == "laptop_3070"
    invalid = {"stages": plan["stages"][:1]}
    assert client.call('/api/threads/meta', {"thread_id": tid, "pipeline_plan": invalid})[0] == 400
    assert client.call('/api/threads/create', {"mode": "pipeline", "pipeline_plan": invalid})[0] == 400
    assert client.call('/api/execute', {"thread_id": tid, "mode": "pipeline", "prompt": "Task", "pipeline_plan": invalid})[0] == 400
