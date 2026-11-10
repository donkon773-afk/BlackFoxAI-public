"""Numerical test-lab oracle: supplied reference, never model-derived arithmetic."""

import math

import aml_lab
from lab_numeric import normalize_reference, score_numeric


def test_numeric_reference_pass_fail_and_tolerance():
    reference = normalize_reference({"kv_gib": 1.5, "total_gib": {"value": 8.5, "tolerance": 0.1}})
    assert score_numeric('{"kv_gib": 1.5, "total_gib": 8.55}', reference)["status"] == "pass"
    wrong = score_numeric('{"kv_gib": 0.96, "total_gib": 8.5}', reference)
    assert wrong["status"] == "fail"
    assert wrong["fields"]["kv_gib"]["expected"] == 1.5
    assert wrong["fields"]["kv_gib"]["actual"] == 0.96


def test_decimal_tolerance_boundary_is_inclusive():
    reference = normalize_reference({"x": {"value": 0.4, "tolerance": 0.1}})
    assert score_numeric('{"x": 0.3}', reference)["status"] == "pass"
    assert score_numeric('{"x": 0.29}', reference)["status"] == "fail"


def test_numeric_answer_scores_decimal_literals_without_float_rounding():
    zero = normalize_reference({"x": 0})
    tenth = normalize_reference({"x": 0.1})
    assert score_numeric('{"x": 1e-9999}', zero)["status"] == "unscorable"
    tiny = score_numeric('{"x": 1e-500}', zero)
    assert tiny["status"] == "fail"
    assert tiny["fields"]["x"]["actual_literal"] == "1E-500"
    assert score_numeric('{"x": 0.10000000000000001}', tenth)["status"] == "fail"
    within_tolerance = normalize_reference({"x": {"value": 0.1, "tolerance": 0.01}})
    assert score_numeric('{"x": 0.10000000000000001}', within_tolerance)["status"] == "pass"
    assert score_numeric('{"x": 0.1}', tenth)["status"] == "pass"


def test_numeric_reference_requires_explicit_unique_json_numbers():
    reference = normalize_reference({"kv_gib": 1.5})
    for answer in ('kv_gib: 1.5', '```json\n{"kv_gib":1.5}\n```', '{}',
                   '{"kv_gib": true}', '{"kv_gib": "1.5"}',
                   '{"kv_gib": 1.5, "kv_gib": 0.96}', '{"kv_gib": NaN}',
                   '{"kv_gib": 1e309}'):
        assert score_numeric(answer, reference)["status"] == "unscorable", answer


def test_deeply_nested_model_output_is_unscorable():
    reference = normalize_reference({"kv_gib": 1.5})
    answer = "[" * 2000 + "0" + "]" * 2000
    assert score_numeric(answer, reference)["status"] == "unscorable"


def test_numeric_reference_rejects_invalid_or_unbounded_input():
    for raw in ({}, {"x": True}, {"x": math.inf}, {"x": 10**309},
                {"x": {"value": 1, "tolerance": -1}},
                {"x": {"value": 1, "tolerance": math.inf}},
                {"not a field": 1}, {str(i): i for i in range(17)}):
        assert normalize_reference(raw) is None, raw


def test_invalid_reference_remains_unscorable_after_thread_metadata_roundtrip():
    first = aml_lab.normalize({"numeric_reference": {"kv_gib": "1.5"}})
    assert first["numeric_reference"] is None
    assert aml_lab.normalize(first)["numeric_reference_error"] == "некорректный числовой эталон"
