"""Функциональная сеть, этап 1: диспетчер и приёмник на фиктивных исполнителях.

Gate этапа 1 (ADR §19): кадры и артефакты сохраняют данные; отмена, повторы,
зависимости, ACL и бюджет воспроизводимо корректны. Сценарии — ADR §18 и §21.10.
Реальные LLM не вызываются.
"""
import json
import sys
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT))

from cognitive import aml_bridge, policies  # noqa: E402,F401  (policies регистрирует program:*)
from cognitive.contracts import ContractError, artifact_path, canonical_bytes, sha256_hex  # noqa: E402
from cognitive.receiver import Receiver, dispatch_frame  # noqa: E402
from cognitive.scheduler import MAX_TASKS, Dispatcher, Executor  # noqa: E402
from cognitive.sim import FakeClock, SimNode, run  # noqa: E402
from cognitive.store import Store  # noqa: E402

ANSWER = {"task_id": "T1", "operation": "answer", "output_type": "Answer", "instruction": "Сколько будет 2+2?",
          "input_refs": ["P1"], "limits": {"max_output_tokens": 100, "timeout_s": 30}}


class Env:
    def __init__(self, tmp_path):
        self.tmp = tmp_path
        self.clock = FakeClock()
        self.open()

    def open(self):
        self.store = Store(self.tmp / "cog.db", self.tmp / "data")
        self.dp = Dispatcher(self.store, self.clock)
        self.rc = Receiver(self.store, self.dp)

    def reopen(self):
        executors = list(self.dp.executors.values())
        self.store.close()
        self.open()
        for e in executors:
            self.dp.register(e)

    def add(self, name, fingerprint, ops, group=None):
        e = Executor(name, fingerprint, ops, group or f"gpu-{name}")
        self.dp.register(e)
        return e

    def submit(self, tasks=None, inputs=None, owner="alice", **kw):
        return self.dp.submit(owner, tasks or [dict(ANSWER)], inputs if inputs is not None else {"P1": {"q": "2+2"}}, **kw)

    def snapshot(self):
        q = self.store.all
        return (tuple(tuple(r) for r in q("SELECT * FROM tasks ORDER BY request_id, task_id")),
                tuple(tuple(r) for r in q("SELECT * FROM attempts ORDER BY request_id, attempt_id")),
                tuple(tuple(r) for r in q("SELECT request_id, alias, sha256 FROM artifacts ORDER BY request_id, alias")),
                tuple(tuple(r) for r in q("SELECT * FROM requests ORDER BY request_id")),
                tuple(tuple(r) for r in q("SELECT * FROM inbox ORDER BY session, sender, seq")))

    def task(self, rid, tid="T1"):
        return self.store.one("SELECT * FROM tasks WHERE request_id=? AND task_id=?", (rid, tid))

    def status(self, rid):
        return self.store.one("SELECT status FROM requests WHERE request_id=?", (rid,))["status"]


@pytest.fixture
def env(tmp_path):
    e = Env(tmp_path)
    yield e
    e.store.close()


def candidate_frame(env, d, sender, fingerprint, payload, seq=1, status="candidate", sent_ms=None, **override):
    c = d.contract
    obj = {"schema_version": "cognitive-candidate/1", "request_id": c["request_id"], "task_id": c["task_id"],
           "attempt_id": c["attempt_id"], "lease_epoch": c["lease_epoch"], "status": status,
           "output_type": c["output_type"], "model_fingerprint": fingerprint, "payload": payload,
           "evidence_refs": [], "assumptions": []}
    obj.update(override.pop("obj", {}))
    data = canonical_bytes(obj)
    path = override.pop("path", artifact_path(c["request_id"], f"C-{c['attempt_id']}"))
    sha = override.pop("sha", sha256_hex(data))
    wire = aml_bridge.handoff(f"cog-{c['request_id']}", sender, "hub", seq, env.clock() if sent_ms is None else sent_ms,
                              override.pop("task", c["attempt_id"]), "COMPLETE", [(path, sha)], summary="кандидат",
                              ttl_ms=override.pop("ttl_ms", 60_000))
    return wire, {path: data}


def two_nodes(env, solve=None, check=None):
    mac = env.add("mac", "gemma4-26b", {"answer", "extract", "compose", "kv", "budget"})
    pc = env.add("pc3060", "qwen35-2b", {"check:*"})
    return [SimNode(mac, solve=solve or (lambda c, i: ("candidate", {"answer": 4}))),
            SimNode(pc, check=check or (lambda c, i: ("pass", None)))]


# ---------------------------------------------------------------- базовый путь
def test_two_independent_models_complete_request(env):
    nodes = two_nodes(env)
    rid = env.submit()
    log = run(env.dp, env.rc, nodes, rid, env.clock)
    assert [x[2] for x in log] == ["candidate", "accepted"]
    s = env.dp.summary(rid, "alice")
    assert s["status"] == "completed" and s["results"] == {"T1": {"answer": 4}} and s["used_calls"] == 2
    assert {a["executor"] for a in s["attempts"]} == {"mac", "pc3060"}


def test_dispatch_frame_carries_contract_hash(env):
    two_nodes(env)
    rid = env.submit()
    d = env.dp.tick()[0]
    msg = aml_bridge.parse_strict(dispatch_frame(env.store, d, env.clock()))
    assert msg["sender"] == "hub" and msg["recipient"] == "mac" and msg["body"]["status"] == "IN_PROGRESS"
    art = msg["body"]["artifacts"][0]
    assert art["path"] == d.contract_path and art["sha256"] == d.contract_sha256
    assert sha256_hex(env.store.artifact_bytes(rid, d.contract_alias)) == art["sha256"]
    assert d.contract["permissions"] == {"tools": [], "network": False, "write": False}
    assert d.inputs == {"P1": {"q": "2+2"}}
    assert aml_bridge.parse_strict(dispatch_frame(env.store, d, env.clock()))["seq"] == msg["seq"] + 1


def test_complete_and_acc_do_not_substitute_acceptance(env):
    """HANDOFF COMPLETE — только передача; RES ACC без CheckResult не разблокирует задачу."""
    two_nodes(env)
    rid = env.submit()
    d = env.dp.tick()[0]
    r = env.rc.receive(*candidate_frame(env, d, "mac", "gemma4-26b", {"answer": 4})[:1], "mac",
                       candidate_frame(env, d, "mac", "gemma4-26b", {"answer": 4})[1])
    assert r["outcome"] == "candidate" and env.task(rid)["state"] == "candidate"
    acc = aml_bridge.verdict(f"cog-{rid}", "pc3060", "hub", 1, env.clock(), f"C-{d.attempt_id}", "ACCEPTED",
                             [f"C-{d.attempt_id}"])
    assert env.rc.receive(acc, "pc3060")["outcome"] == "advisory"
    assert env.task(rid)["state"] == "candidate" and env.task(rid)["accepted_alias"] is None


def test_unknown_verdict_is_preserved(env):
    nodes = two_nodes(env, check=lambda c, i: ("unknown", "недостаточно данных"))
    rid = env.submit()
    run(env.dp, env.rc, nodes, rid, env.clock)
    assert env.task(rid)["state"] == "unknown" and env.task(rid)["reason"] == "check_unknown"
    assert env.status(rid) == "insufficient_evidence"


def test_insufficient_data_candidate_is_not_checked_or_accepted(env):
    nodes = two_nodes(env, solve=lambda c, i: ("insufficient_data", {}))
    rid = env.submit()
    log = run(env.dp, env.rc, nodes, rid, env.clock)
    assert [x[2] for x in log] == ["unknown"] and env.status(rid) == "insufficient_evidence"


# ---------------------------------------------------------------- независимость проверки
def test_no_independent_checker_means_unknown(env):
    """Одна модель не проверяет сама себя: другой роли того же экземпляра недостаточно."""
    solo = env.add("mac", "gemma4-26b", {"answer", "check:*"})
    rid = env.submit()
    run(env.dp, env.rc, [SimNode(solo, solve=lambda c, i: ("candidate", {"answer": 4}),
                                 check=lambda c, i: ("pass", None))], rid, env.clock)
    assert env.task(rid)["state"] == "unknown" and env.task(rid)["reason"] == "no_independent_checker"


def test_same_model_on_two_machines_is_not_independent(env):
    a = env.add("mac", "qwen35-9b", {"answer"})
    b = env.add("laptop3070", "qwen35-9b", {"check:*"})
    rid = env.submit()
    run(env.dp, env.rc, [SimNode(a, solve=lambda c, i: ("candidate", {"answer": 4})),
                         SimNode(b, check=lambda c, i: ("pass", None))], rid, env.clock)
    assert env.task(rid)["reason"] == "no_independent_checker"


def test_checker_cannot_claim_author_fingerprint(env):
    two_nodes(env)
    rid = env.submit()
    d = env.dp.tick()[0]
    wire, att = candidate_frame(env, d, "mac", "gemma4-26b", {"answer": 4})
    env.rc.receive(wire, "mac", att)
    chk = env.dp.tick()[0]
    obj = {"schema_version": "cognitive-check/1", "request_id": rid, "task_id": "T1", "attempt_id": chk.attempt_id,
           "lease_epoch": 1, "target_artifact": chk.contract["target_artifact"],
           "target_sha256": chk.contract["target_sha256"], "verdict": "pass", "method": "m", "mismatch": None,
           "model_fingerprint": "gemma4-26b", "evidence_refs": []}
    data = canonical_bytes(obj)
    path = artifact_path(rid, f"V-{chk.attempt_id}")
    w = aml_bridge.handoff(f"cog-{rid}", "pc3060", "hub", 1, env.clock(), chk.attempt_id, "COMPLETE", [(path, sha256_hex(data))])
    before = env.snapshot()
    assert env.rc.receive(w, "pc3060", {path: data})["outcome"] == "fingerprint_mismatch"
    assert env.snapshot() == before


# ---------------------------------------------------------------- приём: §21.10 — не меняют состояние
def test_rejections_do_not_change_state(env):
    two_nodes(env)
    rid = env.submit()
    other = env.submit(inputs={"P1": {"q": "x"}})
    d = env.dp.tick()[0]
    good_wire, good_att = candidate_frame(env, d, "mac", "gemma4-26b", {"answer": 4})
    path = next(iter(good_att))
    before = env.snapshot()
    cases = {
        "malformed": ("!AML:2|HANDOFF|мусор", "mac", {}),
        "too_large": ("x" * 70000, "mac", {}),
        "sender_not_authenticated": (good_wire, "pc3060", good_att),
        "artifact_missing": (good_wire, "mac", {}),
        "sha256_mismatch": (good_wire, "mac", {path: good_att[path] + b" "}),
        "expired": candidate_frame(env, d, "mac", "gemma4-26b", {"answer": 4}, sent_ms=env.clock() - 120_000)[:1]
        + ("mac", candidate_frame(env, d, "mac", "gemma4-26b", {"answer": 4})[1]),
        "from_future": candidate_frame(env, d, "mac", "gemma4-26b", {"answer": 4}, sent_ms=env.clock() + 60_000)[:1]
        + ("mac", candidate_frame(env, d, "mac", "gemma4-26b", {"answer": 4})[1]),
        "unexpected_artifact_path": candidate_frame(env, d, "mac", "gemma4-26b", {"answer": 4},
                                                    path=artifact_path(other, f"C-{d.attempt_id}"))[:1] + ("mac", {}),
        "fingerprint_mismatch": candidate_frame(env, d, "mac", "claims-bigger-model", {"answer": 4})[:1]
        + ("mac", candidate_frame(env, d, "mac", "claims-bigger-model", {"answer": 4})[1]),
        "unknown_attempt": candidate_frame(env, d, "mac", "gemma4-26b", {"answer": 4}, task="T1.a9")[:1] + ("mac", {}),
        "contract_mismatch": candidate_frame(env, d, "mac", "gemma4-26b", {"answer": 4}, obj={"lease_epoch": 2})[:1]
        + ("mac", candidate_frame(env, d, "mac", "gemma4-26b", {"answer": 4}, obj={"lease_epoch": 2})[1]),
        "invalid_artifact": candidate_frame(env, d, "mac", "gemma4-26b", {"answer": 4}, obj={"status": "accepted"})[:1]
        + ("mac", candidate_frame(env, d, "mac", "gemma4-26b", {"answer": 4}, obj={"status": "accepted"})[1]),
        "unknown_session": (good_wire.replace(f"cog-{rid}", "cog-Qnope"), "mac", good_att),
        "wrong_recipient": (good_wire.replace("mac→hub", "mac→pc3060"), "mac", good_att),
    }
    for code, (wire, sender, att) in cases.items():
        r = env.rc.receive(wire, sender, att)
        assert r == {"ok": False, "outcome": code}, (code, r)
        assert env.snapshot() == before, code
    # после всех отказов настоящий кадр с тем же seq всё ещё принимается
    assert env.rc.receive(good_wire, "mac", good_att)["outcome"] == "candidate"


def test_duplicate_is_idempotent_and_seq_conflict_rejected(env):
    two_nodes(env)
    rid = env.submit()
    d = env.dp.tick()[0]
    wire, att = candidate_frame(env, d, "mac", "gemma4-26b", {"answer": 4})
    first = env.rc.receive(wire, "mac", att)
    assert first["outcome"] == "candidate"
    after = env.snapshot()
    dup = env.rc.receive(wire, "mac", att)
    assert dup["outcome"] == "duplicate" and dup["key"] == first["key"] and dup["wire_sha256"] == first["wire_sha256"]
    assert env.snapshot() == after
    other_wire, other_att = candidate_frame(env, d, "mac", "gemma4-26b", {"answer": 5})
    assert env.rc.receive(other_wire, "mac", other_att)["outcome"] == "seq_conflict"
    assert env.snapshot() == after


def test_not_assigned_executor_cannot_publish(env):
    nodes = two_nodes(env)
    env.add("laptop3070", "qwen35-9b", {"answer"})
    rid = env.submit()
    d = env.dp.tick()[0]
    assert d.executor == "mac"
    wire, att = candidate_frame(env, d, "laptop3070", "qwen35-9b", {"answer": 5})
    before = env.snapshot()
    assert env.rc.receive(wire, "laptop3070", att)["outcome"] == "not_assigned_executor"
    assert env.snapshot() == before and nodes


# ---------------------------------------------------------------- отказы узлов, epoch, повторы
def test_silent_node_lease_expires_and_task_moves_to_other_node(env):
    mac = env.add("mac", "gemma4-26b", {"answer"})
    lap = env.add("laptop3070", "qwen35-9b", {"answer"})
    pc = env.add("pc3060", "qwen35-2b", {"check:*"})
    nodes = [SimNode(mac, solve=lambda c, i: None),                       # узел отключился и молчит
             SimNode(lap, solve=lambda c, i: ("candidate", {"answer": 4})),
             SimNode(pc, check=lambda c, i: ("pass", None))]
    rid = env.submit()
    log = run(env.dp, env.rc, nodes, rid, env.clock, step_ms=10_000)
    assert log[0] == ("T1.a1", "mac", "silent")
    assert ("T1.a2", "laptop3070", "candidate") in log
    assert env.status(rid) == "completed"
    states = {a["attempt_id"]: a["state"] for a in env.store.all("SELECT attempt_id, state FROM attempts")}
    assert states["T1.a1"] == "expired"


def test_late_answer_of_expired_epoch_is_kept_but_not_applied(env):
    mac = env.add("mac", "gemma4-26b", {"answer"})
    lap = env.add("laptop3070", "qwen35-9b", {"answer"})
    env.add("pc3060", "qwen35-2b", {"check:*"})
    rid = env.submit()
    d1 = env.dp.tick()[0]
    assert d1.executor == "mac"
    env.clock.advance(31_000)                                             # аренда a1 истекла
    d2 = env.dp.tick()[0]
    assert d2.attempt_id == "T1.a2" and d2.executor == "laptop3070" and d2.contract["lease_epoch"] == 2
    late_wire, late_att = candidate_frame(env, d1, "mac", "gemma4-26b", {"answer": 5}, sent_ms=env.clock())
    r = env.rc.receive(late_wire, "mac", late_att)
    assert r["outcome"] == "late"
    assert env.task(rid)["state"] == "leased" and env.task(rid)["candidate_alias"] is None
    assert env.store.artifact(rid, "C-T1.a1") is not None                 # сохранён для диагностики
    w2, a2 = candidate_frame(env, d2, "laptop3070", "qwen35-9b", {"answer": 4})
    assert env.rc.receive(w2, "laptop3070", a2)["outcome"] == "candidate"
    assert env.task(rid)["candidate_alias"] == "C-T1.a2"
    assert mac and lap


def test_executor_error_retries_then_fails(env):
    nodes = two_nodes(env, solve=lambda c, i: ("ERROR", "MODEL_UNLOADED"))
    rid = env.submit()
    log = run(env.dp, env.rc, nodes, rid, env.clock)
    assert [x[2] for x in log] == ["failed", "failed", "failed"]           # 1 + 2 повтора (§13)
    assert env.task(rid)["state"] == "failed" and "MODEL_UNLOADED" in env.task(rid)["reason"]
    assert env.status(rid) == "insufficient_evidence"


def test_rejected_candidate_gets_new_attempt_then_fails(env):
    answers = iter([3, 5, 7])
    nodes = two_nodes(env, solve=lambda c, i: ("candidate", {"answer": next(answers)}),
                      check=lambda c, i: ("fail", "2+2 != " + str(i[c["target_artifact"]]["answer"])))
    rid = env.submit()
    run(env.dp, env.rc, nodes, rid, env.clock)
    t = env.task(rid)
    assert t["state"] == "failed" and t["n_solve"] == 3 and t["n_check"] == 3
    checks = env.store.all("SELECT verdict, target_alias FROM checks WHERE request_id=? ORDER BY created_ms", (rid,))
    assert [c["target_alias"] for c in checks] == ["C-T1.a1", "C-T1.a2", "C-T1.a3"]


def test_unhealthy_executor_is_revoked_immediately(env):
    mac = env.add("mac", "gemma4-26b", {"answer"})
    env.add("laptop3070", "qwen35-9b", {"answer"})
    env.add("pc3060", "qwen35-2b", {"check:*"})
    rid = env.submit()
    assert env.dp.tick()[0].executor == "mac"
    env.dp.set_health("mac", False)
    assert env.task(rid)["state"] == "ready"
    d = env.dp.tick()[0]
    assert d.executor == "laptop3070" and mac


# ---------------------------------------------------------------- граф, бюджет, отмена, ACL
def test_dependency_waits_for_accepted_predecessor(env):
    nodes = two_nodes(env, solve=lambda c, i: ("candidate", {"answer": 4} if c["task_id"] == "T1" else {"text": "Ответ: 4"}))
    t2 = {"task_id": "T2", "operation": "compose", "output_type": "Text", "instruction": "Оформи ответ",
          "depends_on": ["T1"]}
    rid = env.submit(tasks=[dict(ANSWER), t2])
    first = env.dp.tick()
    assert [d.contract["task_id"] for d in first] == ["T1"]
    assert env.task(rid, "T2")["state"] == "blocked"
    wire, att = nodes[0].respond(first[0], env.clock())
    assert env.rc.receive(wire, "mac", att)["outcome"] == "candidate"
    assert env.task(rid, "T2")["state"] == "blocked"                      # кандидат ещё не принят
    run(env.dp, env.rc, nodes, rid, env.clock)
    t2_dispatch = [d for n in nodes for d in n.received if d.contract["task_id"] == "T2" and d.contract["kind"] == "solve"][0]
    assert t2_dispatch.contract["input_refs"] == ["C-T1.a1"] and t2_dispatch.inputs == {"C-T1.a1": {"answer": 4}}
    assert env.dp.summary(rid, "alice")["results"] == {"T1": {"answer": 4}, "T2": {"text": "Ответ: 4"}}


def test_failed_predecessor_makes_partial_answer(env):
    nodes = two_nodes(env, check=lambda c, i: ("unknown", None) if c["task_id"] == "T1" else ("pass", None))
    t2 = {"task_id": "T2", "operation": "compose", "output_type": "Text", "instruction": "x", "depends_on": ["T1"]}
    t3 = {"task_id": "T3", "operation": "answer", "output_type": "Answer", "instruction": "Независимая часть"}
    rid = env.submit(tasks=[dict(ANSWER), t2, t3])
    run(env.dp, env.rc, nodes, rid, env.clock)
    assert env.task(rid, "T2")["state"] == "unknown" and env.task(rid, "T2")["reason"] == "dependency_not_accepted"
    assert env.task(rid, "T3")["state"] == "accepted"
    assert env.status(rid) == "partial"


def test_budget_exhaustion_stops_new_attempts(env):
    nodes = two_nodes(env)
    rid = env.submit(budget_calls=1)
    log = run(env.dp, env.rc, nodes, rid, env.clock)
    assert len(log) == 1
    assert env.task(rid)["state"] == "unknown" and env.task(rid)["reason"] == "budget_exhausted"
    assert env.store.one("SELECT used_calls FROM requests WHERE request_id=?", (rid,))["used_calls"] == 1


def test_cancel_revokes_and_late_frame_cannot_accept(env):
    two_nodes(env)
    rid = env.submit()
    d = env.dp.tick()[0]
    with pytest.raises(PermissionError):
        env.dp.cancel(rid, "mallory")
    assert env.dp.cancel(rid, "alice") == "cancelled"
    wire, att = candidate_frame(env, d, "mac", "gemma4-26b", {"answer": 4})
    assert env.rc.receive(wire, "mac", att)["outcome"] == "late"
    assert env.task(rid)["state"] == "cancelled" and env.status(rid) == "cancelled"
    assert env.dp.tick() == []


def test_acl_foreign_owner_cannot_read(env):
    nodes = two_nodes(env)
    rid = env.submit()
    run(env.dp, env.rc, nodes, rid, env.clock)
    assert env.store.read_artifact(rid, "C-T1.a1", "alice")["payload"] == {"answer": 4}
    with pytest.raises(PermissionError):
        env.store.read_artifact(rid, "C-T1.a1", "mallory")
    with pytest.raises(PermissionError):
        env.dp.summary(rid, "mallory")


def test_restart_does_not_reapply_events(env):
    two_nodes(env)
    rid = env.submit()
    d = env.dp.tick()[0]
    wire, att = candidate_frame(env, d, "mac", "gemma4-26b", {"answer": 4})
    assert env.rc.receive(wire, "mac", att)["outcome"] == "candidate"
    before = env.snapshot()
    env.reopen()
    assert env.snapshot() == before
    assert env.rc.receive(wire, "mac", att)["outcome"] == "duplicate"
    assert env.snapshot() == before
    chk = env.dp.tick()
    assert [c.contract["kind"] for c in chk] == ["check"]                 # граф продолжается из БД


def test_two_requests_share_one_gpu_sequentially(env):
    mac = env.add("mac", "gemma4-26b", {"answer"}, group="gpu-shared")
    env.add("pc3060", "qwen35-2b", {"check:*"})
    r1, r2 = env.submit(), env.submit()
    first = env.dp.tick()
    assert [d.request_id for d in first if d.executor == "mac"] == [r1]
    assert env.task(r2)["state"] == "ready" and mac


def test_graph_validation(env):
    env.add("mac", "m1", {"answer"})
    cyc = [dict(ANSWER, task_id="A", depends_on=["B"]), dict(ANSWER, task_id="B", depends_on=["A"])]
    with pytest.raises(ContractError, match="cycle"):
        env.submit(tasks=cyc)
    with pytest.raises(ContractError, match="dependency"):
        env.submit(tasks=[dict(ANSWER, depends_on=["Z"])])
    with pytest.raises(ContractError, match="tasks"):
        env.submit(tasks=[dict(ANSWER, task_id=f"T{i}") for i in range(MAX_TASKS + 1)])
    with pytest.raises(ContractError, match="input"):
        env.submit(tasks=[dict(ANSWER, input_refs=["NOPE"])])
    with pytest.raises(ContractError, match="policy"):
        env.submit(tasks=[dict(ANSWER, acceptance_policy="program:does_not_exist")])
    assert env.store.one("SELECT COUNT(*) AS n FROM requests")["n"] == 0


def test_orphan_artifact_files_are_collected(env):
    two_nodes(env)
    rid = env.submit()
    d = env.dp.tick()[0]
    wire, att = candidate_frame(env, d, "mac", "claims-bigger-model", {"answer": 4})
    assert env.rc.receive(wire, "mac", att)["outcome"] == "fingerprint_mismatch"
    orphan = artifact_path(rid, f"C-{d.attempt_id}")
    assert (env.store.data_dir / orphan).exists()                          # файл записан, транзакция откатилась
    assert env.store.gc_orphans() == [orphan]
    good_wire, good_att = candidate_frame(env, d, "mac", "gemma4-26b", {"answer": 4})
    assert env.rc.receive(good_wire, "mac", good_att)["outcome"] == "candidate"
    assert env.store.gc_orphans() == []


# ---------------------------------------------------------------- шаблон ADR §14 на фиктивных исполнителях
KV_INPUT = {"layers": 32, "kv_heads": 8, "query_heads": 32, "head_dim": 128, "context": 4096, "batch": 1,
            "bytes_per_elem": 2, "weights_bytes": 5 * 2**30, "other_bytes": 2**30, "budget_bytes": 8 * 2**30}
KV_TASKS = [
    {"task_id": "S1", "operation": "kv", "output_type": "KVEstimate", "input_refs": ["P1"],
     "instruction": "Вычислить размер KV-кэша в байтах; использовать KV-головы, не query-головы.",
     "acceptance_policy": "program:kv_cache_bytes"},
    {"task_id": "S2", "operation": "budget", "output_type": "BudgetFit", "input_refs": ["P1"], "depends_on": ["S1"],
     "instruction": "Сравнить веса + KV + прочие с бюджетом.", "acceptance_policy": "program:budget_fit"},
    {"task_id": "I1", "operation": "compose", "output_type": "Text", "depends_on": ["S2"],
     "instruction": "Сформулировать вывод с оговорками; числа брать из артефактов."},
]


def kv_solver(heads_key):
    def solve(c, inputs):
        p = inputs.get("P1")
        if c["operation"] == "kv":
            return "candidate", {"kv_bytes": 2 * p["layers"] * p[heads_key] * p["head_dim"] * p["context"] * p["batch"]
                                 * p["bytes_per_elem"]}
        if c["operation"] == "budget":
            kv = next(v for k, v in inputs.items() if k != "P1")["kv_bytes"]
            total = p["weights_bytes"] + kv + p["other_bytes"]
            return "candidate", {"total_bytes": total, "fits": total <= p["budget_bytes"],
                                 "headroom_bytes": p["budget_bytes"] - total}
        fit = next(iter(inputs.values()))
        return "candidate", {"text": f"Оценка {fit['total_bytes'] / 2**30:.1f} GiB, укладывается: {fit['fits']}. "
                                     "Запуск на GPU не проверялся."}
    return solve


def test_adr14_template_with_program_checks(env):
    nodes = two_nodes(env, solve=kv_solver("kv_heads"))
    rid = env.submit(tasks=[dict(t) for t in KV_TASKS], inputs={"P1": KV_INPUT})
    run(env.dp, env.rc, nodes, rid, env.clock)
    s = env.dp.summary(rid, "alice")
    assert s["status"] == "completed"
    assert s["results"]["S1"] == {"kv_bytes": 536870912}                  # 0.5 GiB, ADR §14
    assert s["results"]["S2"] == {"total_bytes": int(6.5 * 2**30), "fits": True, "headroom_bytes": int(1.5 * 2**30)}
    assert "6.5 GiB" in s["results"]["I1"]["text"]
    kinds = [(a["attempt_id"], a["executor"]) for a in s["attempts"]]
    assert ("S1.a1", "mac") in kinds and not any(a.startswith(("S1.c", "S2.c")) for a, _ in kinds)  # проверял код
    assert ("I1.c1", "pc3060") in kinds                                   # свободный текст проверяла другая модель


def test_adr14_query_heads_error_blocks_dependents(env):
    """ADR §14: если решатель возьмёт 32 query-головы вместо 8 KV-голов, проверка блокирует зависимые задачи."""
    nodes = two_nodes(env, solve=kv_solver("query_heads"))
    rid = env.submit(tasks=[dict(t) for t in KV_TASKS], inputs={"P1": KV_INPUT})
    run(env.dp, env.rc, nodes, rid, env.clock)
    assert env.task(rid, "S1")["state"] == "failed" and env.task(rid, "S1")["n_solve"] == 3
    assert env.task(rid, "S2")["state"] == "unknown" and env.task(rid, "I1")["state"] == "unknown"
    assert env.status(rid) == "insufficient_evidence"
    assert env.dp.summary(rid, "alice")["results"] == {}


def test_events_journal_is_complete(env):
    nodes = two_nodes(env)
    rid = env.submit()
    run(env.dp, env.rc, nodes, rid, env.clock)
    kinds = [r["kind"] for r in env.store.all("SELECT kind FROM events WHERE request_id=? ORDER BY id", (rid,))]
    assert kinds[0] == "submitted" and kinds[-1] == "finished"
    assert kinds.count("leased") == 2 and "verdict" in kinds
    for r in env.store.all("SELECT detail FROM events"):
        json.loads(r["detail"])


def test_unreachable_executor_is_marked_unhealthy_until_restored(env):
    """Отключение узла (disconnect): после ERR UNREACHABLE задачи не назначаются; set_health(True) возвращает узел."""
    lap = env.add("laptop3070", "qwen35-9b", {"answer"})
    mac = env.add("mac", "gemma4-26b", {"answer"})
    env.add("pc3060", "qwen35-2b", {"check:*"})
    tasks = [dict(ANSWER), dict(ANSWER, task_id="T2")]
    nodes = [SimNode(lap, solve=lambda c, i: ("ERROR", "UNREACHABLE")),
             SimNode(mac, solve=lambda c, i: ("candidate", {"answer": 4})),
             SimNode(env.dp.executors["pc3060"], check=lambda c, i: ("pass", None))]
    rid = env.submit(tasks=tasks)
    log = run(env.dp, env.rc, nodes, rid, env.clock)
    assert [x for x in log if x[1] == "laptop3070"] == [("T1.a1", "laptop3070", "failed")]   # один раз, не на каждую задачу
    assert env.status(rid) == "completed" and env.dp.executors["laptop3070"].healthy is False
    failed = [json.loads(r["detail"]) for r in env.store.all("SELECT detail FROM events WHERE kind='attempt_failed'")]
    assert failed == [{"attempt": "T1.a1", "code": "UNREACHABLE", "executor": "laptop3070"}]   # код — в журнале
    env.dp.set_health("laptop3070", True)                                                  # reconnect
    rid2 = env.submit()
    assert env.dp.tick()[0].executor == "laptop3070" and mac


# ---------------------------------------------------------------- устойчивость диспетчера
def test_submit_rejects_long_ids_bad_limits_and_long_instruction(env):
    env.add("mac", "m1", {"answer"})
    for bad in (dict(ANSWER, task_id="T" * 41), dict(ANSWER, limits={"timeout_s": 0}),
                dict(ANSWER, limits={"max_output_tokens": True}), dict(ANSWER, limits={"x": 1}),
                dict(ANSWER, instruction="x" * 4001)):
        with pytest.raises(ContractError):
            env.submit(tasks=[bad])
    with pytest.raises(ContractError):
        Executor("hub", "m1", {"answer"}, "g")


def test_dispatch_error_of_one_task_does_not_block_others(env, monkeypatch):
    import cognitive.scheduler as sch
    two_nodes(env)
    bad = env.submit()
    good = env.submit()
    real = sch.validate_task

    def flaky(contract):
        if contract["request_id"] == bad:
            raise ContractError("boom")
        return real(contract)

    monkeypatch.setattr(sch, "validate_task", flaky)
    ds = env.dp.tick()
    assert [d.request_id for d in ds] == [good]
    assert env.task(bad)["state"] == "failed" and env.task(bad)["reason"] == "dispatch_error"
    assert not env.store.all("SELECT * FROM attempts WHERE request_id=?", (bad,))         # частичных записей нет
    assert env.store.one("SELECT used_calls FROM requests WHERE request_id=?", (bad,))["used_calls"] == 0


def test_nested_tx_is_a_savepoint(env):
    s = env.store
    with s.tx():
        s.log(None, 1, "outer")
        with pytest.raises(RuntimeError):
            with s.tx():
                s.log(None, 2, "inner")
                raise RuntimeError("x")
        s.log(None, 3, "after")
    assert [r["kind"] for r in s.all("SELECT kind FROM events ORDER BY id")] == ["outer", "after"]


def test_nodes_busy_with_hub_chats_are_skipped(env):
    """ADR §9: обычный чат хаба на узле — его GPU сеть не занимает; освободился — назначает."""
    busy = {"gpu-mac"}
    env.dp.external_busy = lambda: busy
    env.add("mac", "gemma4-26b", {"answer"})
    env.add("laptop3070", "qwen35-9b", {"answer"})
    env.add("pc3060", "qwen35-2b", {"check:*"})
    rid = env.submit()
    assert env.dp.tick()[0].executor == "laptop3070"
    env.dp.set_health("laptop3070", False)
    busy.add("gpu-laptop3070")
    env.submit()
    assert env.dp.tick() == []                                    # всё занято — ждём, а не вытесняем
    busy.clear()
    assert [d.executor for d in env.dp.tick()] == ["mac"] and rid


def test_broken_busy_source_blocks_dispatch(env):
    def boom():
        raise RuntimeError("runner unavailable")
    env.dp.external_busy = boom
    two_nodes(env)
    env.submit()
    assert env.dp.tick() == []
