"""Функциональная сеть, этап 1: контракты и профиль AML-Cognitive/1 (ADR §7, §21.4, §21.5, §21.10)."""
import json
import sys
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT))

from aml_codec import AMLCodec, AMLError  # noqa: E402
from cognitive import aml_bridge  # noqa: E402
from cognitive.contracts import (CANDIDATE_SCHEMA, ContractError, canonical_bytes, check_logical_path,  # noqa: E402
                                 parse_artifact, sha256_hex, validate_candidate, validate_check, validate_task)

# ---- фикстуры ADR §21.5 (дословно)
S1 = {"schema_version": "cognitive-task/1", "request_id": "Q1", "task_id": "T1", "attempt_id": "T1_a1", "lease_epoch": 1,
      "operation": "calculate_kv", "output_type": "KVEstimate", "input_refs": ["P1"],
      "permissions": {"tools": [], "network": False, "write": False}}
C1 = {"schema_version": "cognitive-candidate/1", "request_id": "Q1", "task_id": "T1", "attempt_id": "T1_a1", "lease_epoch": 1,
      "status": "candidate", "model_fingerprint": "fixture-solver", "payload": {"kv_bytes": 536870912, "kv_gib": 0.5}}
V1 = {"schema_version": "cognitive-check/1", "request_id": "Q1", "target_artifact": "C1", "verdict": "pass",
      "method": "fixture-calculation", "model_fingerprint": "fixture-checker",
      "target_sha256": "817fd4a0e7742ebc81871eee0f999c18de2b8f41188ea796ddf4bc7ab182e58a"}
ADR_FRAMES = [
    '!AML:2|HANDOFF|cog-example|hub→solver|1|1790890200000|60000|tsk:T1_a1|st:IN_PROGRESS\nSUM:"Контракт S1."\n'
    'ART:requests/Q1/S1.json:831caa471dc4d0eacff75b3cb04a92ef142e0d96d3ee812b2bcdce57b3a65dfe',
    '!AML:2|HANDOFF|cog-example|solver→hub|1|1790890200000|60000|tsk:T1_a1|st:COMPLETE\nSUM:"Кандидат C1."\n'
    'ART:requests/Q1/C1.json:817fd4a0e7742ebc81871eee0f999c18de2b8f41188ea796ddf4bc7ab182e58a',
    '!AML:2|HANDOFF|cog-example|checker→hub|1|1790890200000|60000|tsk:V1_a1|st:COMPLETE\nSUM:"Проверка V1."\n'
    'ART:requests/Q1/V1.json:06dff984377d10e6ea8c8098d12dad6feef7e83a4beb3b70e24a233151cbc313\nCHK:V1:PASS:"C1"',
    '!AML:2|RES|cog-example|checker→hub|2|1790890200000|60000|rel:C1|*ACC:#C1|rs:CHECKED[#V1]',
]


def test_adr_fixture_hashes_match_canonical_bytes():
    assert sha256_hex(canonical_bytes(S1)) == "831caa471dc4d0eacff75b3cb04a92ef142e0d96d3ee812b2bcdce57b3a65dfe"
    assert sha256_hex(canonical_bytes(C1)) == "817fd4a0e7742ebc81871eee0f999c18de2b8f41188ea796ddf4bc7ab182e58a"
    assert sha256_hex(canonical_bytes(V1)) == "06dff984377d10e6ea8c8098d12dad6feef7e83a4beb3b70e24a233151cbc313"


@pytest.mark.parametrize("wire", ADR_FRAMES)
def test_adr_frames_parse_strictly_and_roundtrip(wire):
    msg = aml_bridge.parse_strict(wire)
    assert AMLCodec.encode(msg) == wire


def test_adr_minimal_fixtures_are_not_production_contracts():
    """ADR §21.5: примеры сокращены; production-валидатор требует все поля §7/§21.4."""
    for fn, obj in ((validate_task, S1), (validate_candidate, C1), (validate_check, V1)):
        with pytest.raises(ContractError, match="missing fields"):
            fn(dict(obj))


@pytest.mark.parametrize("path", [
    "/etc/passwd", "../x.json", "requests/Q1/../x.json", "requests/../Q1/x.json", "C:/x.json", "requests/Q1/a:b.json",
    "http://evil/x", "requests\\Q1\\x.json", "requests/Q1/sub/x.json", "requests/Q1/x\n.json", "requests/Q 1/x.json",
    "files/Q1/x.json", "requests/Q1/.", "",
])
def test_logical_path_rejects_escapes(path):
    with pytest.raises(ContractError):
        check_logical_path(path)


def test_logical_path_accepts_request_scope():
    assert check_logical_path("requests/Q1/C-T1.a1.json") == "requests/Q1/C-T1.a1.json"


def test_artifact_bytes_must_be_canonical():
    cand = {"schema_version": CANDIDATE_SCHEMA, "request_id": "Q1", "task_id": "T1", "attempt_id": "T1.a1",
            "lease_epoch": 1, "status": "candidate", "output_type": "X", "model_fingerprint": "m1",
            "payload": {"a": 1}, "evidence_refs": [], "assumptions": []}
    assert parse_artifact(canonical_bytes(cand), CANDIDATE_SCHEMA)["payload"] == {"a": 1}
    with pytest.raises(ContractError, match="canonical"):
        parse_artifact(json.dumps(cand, indent=2).encode(), CANDIDATE_SCHEMA)
    with pytest.raises(ContractError, match="unknown fields"):
        parse_artifact(canonical_bytes(dict(cand, status_override="accepted")), CANDIDATE_SCHEMA)
    with pytest.raises(ContractError, match="status"):
        parse_artifact(canonical_bytes(dict(cand, status="accepted")), CANDIDATE_SCHEMA)


def _task(**kw):
    t = {"schema_version": "cognitive-task/1", "request_id": "Q1", "task_id": "T1", "attempt_id": "T1.a1", "lease_epoch": 1,
         "graph_version": 1, "kind": "solve", "operation": "answer", "output_type": "Answer", "requirement_ids": [],
         "depends_on": [], "input_refs": ["P1"], "input_sha256": {"P1": "0" * 64}, "instruction": "x",
         "acceptance_policy": "independent-check", "limits": {"max_output_tokens": 100, "timeout_s": 10},
         "deadline_ms": 1, "executor": "mac", "permissions": {"tools": [], "network": False, "write": False}}
    t.update(kw)
    return t


def test_task_contract_grants_no_permissions():
    validate_task(_task())
    for perms in ({"tools": ["shell"], "network": False, "write": False}, {"tools": [], "network": True, "write": False},
                  {"tools": [], "network": False, "write": True}):
        with pytest.raises(ContractError, match="no tools"):
            validate_task(_task(permissions=perms))
    with pytest.raises(ContractError, match="cover"):
        validate_task(_task(input_sha256={}))
    with pytest.raises(ContractError, match="check target"):
        validate_task(_task(target_artifact="C1", target_sha256="0" * 64))


@pytest.mark.parametrize("kind", ["TASK", "ACK", "HEARTBEAT", "CANCEL"])
def test_kinds_not_in_aml_are_rejected(kind):
    """ADR §21.2: таких видов кадров нет — их нельзя изображать существующими."""
    with pytest.raises(AMLError):
        aml_bridge.parse_strict(f"!AML:2|{kind}|s|a→hub|1|1|1000")


def test_state_and_query_are_outside_control_path():
    wire = AMLCodec.encode({"v": "NAM/1", "id": "m1", "session": "s", "sender": "a", "recipient": "hub", "seq": 1,
                            "sent_ms": 1, "ttl_ms": 1000, "kind": "query", "body": {"request": "KEYFRAME", "related": "ALL"}})
    with pytest.raises(ContractError, match="control path"):
        aml_bridge.parse_strict(wire)


def test_non_strict_frame_rejected():
    good = ADR_FRAMES[1]
    aml_bridge.parse_strict(good)
    for bad in (good + "\nэто не строка AML", good + '\nSUM:"второе резюме"', good.replace('SUM:"Кандидат C1."', "SUM:без кавычек")):
        with pytest.raises((ContractError, AMLError)):
            aml_bridge.parse_strict(bad)


def test_handoff_builder_rejects_multiline_and_bad_status():
    w = aml_bridge.handoff("s", "a", "hub", 1, 1, "T1.a1", "COMPLETE", [("requests/Q1/C-T1.a1.json", "a" * 64)],
                           summary="строка\nвторая")
    assert 'SUM:"строка вторая"' in w
    with pytest.raises(ContractError):
        aml_bridge.handoff("s", "a", "hub", 1, 1, "T1.a1", "ACCEPTED", [("requests/Q1/C-T1.a1.json", "a" * 64)])
