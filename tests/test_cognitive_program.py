"""Функциональная сеть: исполнитель-калькулятор и шаблон kv_fit (ADR §14) на фиктивных LLM."""
import sys
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT))

from cognitive import policies, templates  # noqa: E402
from cognitive.program_exec import PROGRAMS, ProgramNode  # noqa: E402
from cognitive.receiver import Receiver  # noqa: E402
from cognitive.scheduler import Dispatcher, Executor  # noqa: E402
from cognitive.sim import FakeClock, SimNode, run  # noqa: E402
from cognitive.store import Store  # noqa: E402

GOOD = ["2", "layers", "kv_heads", "head_dim", "context", "batch", "bytes_per_elem"]
TRAP = [2, "layers", "query_heads", "head_dim", "context", "batch", "bytes_per_elem"]


def test_calculator_is_bounded_and_eval_free():
    p = templates.KV_INPUT
    assert PROGRAMS["calc_product"]({"P1": p, "C-S1.a1": {"factors": GOOD}}) == {"kv_bytes": 536870912}
    assert PROGRAMS["calc_budget"]({"P1": p, "C-C1.a1": {"kv_bytes": 536870912}}) == \
        {"total_bytes": int(6.5 * 2**30), "fits": True, "headroom_bytes": int(1.5 * 2**30)}
    for bad in (["__import__('os')"], ["layers"] * 17, [10**19], [True], [-1], []):
        with pytest.raises((ValueError, KeyError, TypeError)):
            PROGRAMS["calc_product"]({"P1": p, "x": {"factors": bad}})


def test_kv_expression_policy_semantics():
    assert policies.kv_expression({"factors": GOOD}, {}) == "pass"
    assert policies.kv_expression({"factors": list(reversed(GOOD))}, {}) == "pass"
    assert policies.kv_expression({"factors": TRAP}, {}) == "fail"                     # query-головы вместо KV
    assert policies.kv_expression({"factors": GOOD[1:]}, {}) == "fail"                  # забыт множитель K/V
    assert policies.kv_expression({"factors": "2*layers"}, {}) == "fail"


def test_program_node_refuses_unknown_operations():
    with pytest.raises(ValueError):
        ProgramNode(Executor("calc", "program-calc-v1", {"rm_rf"}, "cpu"))


def make(tmp_path, factors_seq, text="Оценка 6.5 GiB укладывается в бюджет 8 GiB. Запуск на GPU не проверялся.",
         verdict="pass"):
    clock = FakeClock()
    store = Store(tmp_path / "c.db", tmp_path / "d")
    dp = Dispatcher(store, clock)
    rc = Receiver(store, dp)
    llm = Executor("mac", "gemma4-26b", set(templates.LLM_OPERATIONS), "gpu-mac")
    chk = Executor("pc3060", "qwen35-2b", {"check:*"}, "gpu-3060")
    calc = Executor("calc", "program-calc-v1", set(templates.PROGRAM_OPERATIONS), "cpu-hub")
    for e in (llm, chk, calc):
        dp.register(e)
    seq = iter(factors_seq)

    def solve(c, inputs):
        if c["operation"] == "kv_expression":
            return "candidate", {"factors": next(seq)}
        return "candidate", {"text": text}

    nodes = [SimNode(llm, solve=solve), SimNode(chk, check=lambda c, i: (verdict, None)), ProgramNode(calc)]
    return store, dp, rc, clock, nodes


def test_kv_fit_template_completes_with_calculator(tmp_path):
    store, dp, rc, clock, nodes = make(tmp_path, [GOOD])
    rid = dp.submit("alice", templates.kv_fit(), {"P1": templates.KV_INPUT})
    log = run(dp, rc, nodes, rid, clock)
    s = dp.summary(rid, "alice")
    assert s["status"] == "completed"
    assert s["results"]["C1"] == {"kv_bytes": 536870912}
    assert s["results"]["S2"]["total_bytes"] == 6979321856 and s["results"]["S2"]["headroom_bytes"] == 1610612736
    by_exec = {a: e for a, e, _ in log}
    assert by_exec["C1.a1"] == "calc" and by_exec["S2.a1"] == "calc" and by_exec["I1.c1"] == "pc3060"
    store.close()


def test_kv_fit_query_heads_trap_blocks_dependents(tmp_path):
    store, dp, rc, clock, nodes = make(tmp_path, [TRAP, TRAP, TRAP])
    rid = dp.submit("alice", templates.kv_fit(), {"P1": templates.KV_INPUT})
    run(dp, rc, nodes, rid, clock)
    states = {t["task_id"]: t["state"] for t in dp.summary(rid, "alice")["tasks"]}
    assert states == {"S1": "failed", "C1": "unknown", "S2": "unknown", "I1": "unknown"}
    assert not store.all("SELECT * FROM attempts WHERE task_id IN ('C1','S2','I1')")    # калькулятор не запускался
    store.close()


def test_kv_fit_recovers_on_retry(tmp_path):
    store, dp, rc, clock, nodes = make(tmp_path, [TRAP, GOOD])
    rid = dp.submit("alice", templates.kv_fit(), {"P1": templates.KV_INPUT})
    run(dp, rc, nodes, rid, clock)
    s = dp.summary(rid, "alice")
    assert s["status"] == "completed" and [t["n_solve"] for t in s["tasks"] if t["task_id"] == "S1"] == [2]
    store.close()


def test_kv_fit_text_rejected_by_checker_is_not_accepted(tmp_path):
    store, dp, rc, clock, nodes = make(tmp_path, [GOOD], verdict="fail")
    rid = dp.submit("alice", templates.kv_fit(), {"P1": templates.KV_INPUT})
    run(dp, rc, nodes, rid, clock)
    s = dp.summary(rid, "alice")
    assert s["status"] == "partial" and "I1" not in s["results"] and s["results"]["S2"]["fits"] is True
    store.close()
