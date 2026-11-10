"""Гибрид: Агент ПК и Dev Mode исполняет один узел (первый узел последнего этапа); «не читать чат». Без живых моделей."""
import threading

import hub_server as h
from test_aml_gui import setup_runner, result

TOOLS_MARK = "run:powershell@"           # фрагмент tools_system_prompt
NO_EXEC = "не выполняй GUI и команды"


def run_hybrid(runner, stages, opts):
    plan = {"stages": [{"name": f"Этап {i + 1}", "nodes": [{"key": k} for k in keys], "context": "all"}
                       for i, keys in enumerate(stages)]}
    legacy = {"mode": "hybrid", "responses": []}
    runner._worker("task", "gui-test", plan, "Сделай задачу", opts, {}, True, threading.Event(), legacy)
    return legacy


def capture(monkeypatch):
    calls = []

    def query(node, messages, opts, **kw):
        system = messages[0]["content"] if messages and messages[0]["role"] == "system" else ""
        calls.append({"node": node, "tools": TOOLS_MARK in system, "no_exec": NO_EXEC in system,
                      "stage": (kw.get("extra") or {}).get("step_index")})
        return result(f"ответ {node}", node)
    monkeypatch.setattr(h, "query_llm", query)
    return calls


def test_hybrid_tools_only_first_node_of_last_stage_executes(monkeypatch):
    runner, _ = setup_runner(monkeypatch)
    calls = capture(monkeypatch)
    legacy = run_hybrid(runner, [["a", "b"], ["moderator", "a"]], {"_tools": True})
    assert legacy["status"] == "completed"
    with_tools = [c["node"] for c in calls if c["tools"]]
    assert with_tools == ["moderator"]                                     # один исполнитель
    assert all(c["no_exec"] for c in calls if not c["tools"]) and len(calls) == 4


def test_single_stage_hybrid_with_parallel_nodes_still_has_one_executor(monkeypatch):
    runner, _ = setup_runner(monkeypatch)
    calls = capture(monkeypatch)
    run_hybrid(runner, [["b", "a"]], {"_tools": True})
    assert [c["node"] for c in calls if c["tools"]] == ["b"] and sum(c["no_exec"] for c in calls) == 1


def test_hybrid_without_tools_is_unchanged(monkeypatch):
    runner, _ = setup_runner(monkeypatch)
    calls = capture(monkeypatch)
    run_hybrid(runner, [["a", "b"], ["moderator"]], {})
    assert not any(c["tools"] or c["no_exec"] for c in calls)


def test_execute_accepts_tools_and_no_history_for_hybrid(monkeypatch):
    runner, store = setup_runner(monkeypatch)
    seen = {}
    monkeypatch.setattr(runner, "_worker", lambda task_id, thread_id, plan, prompt, llm_opts, *a: seen.update(llm_opts))
    monkeypatch.setattr(h.threading, "Thread", lambda target, args, daemon: type("T", (), {"start": lambda self: target(*args)})())
    store.thread.update(no_history=True, mode="hybrid")
    store.set_meta = lambda *a, **k: None
    plan = {"stages": [{"name": "Этап 1", "nodes": [{"key": "a"}]}, {"name": "Этап 2", "nodes": [{"key": "moderator"}]}]}
    task, err = runner.start("gui-test", "hybrid", "a", "Задача", {"tools": True, "plan": plan})
    assert err is None, err
    assert seen.get("_tools") is True and seen.get("history_turns") == 0


def test_no_history_flag_persists_per_thread(hub):
    admin = hub["admin"]
    st, r = admin.call("/api/threads/create", {"title": "без истории"})
    tid = r["thread"]["id"]
    st, r = admin.call("/api/threads/meta", {"thread_id": tid, "no_history": True})
    assert st == 200 and r["thread"]["no_history"] is True
    st, r = admin.call("/api/threads/" + tid)
    assert r["thread"]["no_history"] is True
    st, r = admin.call("/api/threads/meta", {"thread_id": tid, "no_history": False})
    assert r["thread"]["no_history"] is False
