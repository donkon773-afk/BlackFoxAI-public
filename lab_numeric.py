"""Deterministic scoring of a test-lab answer against a supplied numeric reference.

The reference is operator-supplied test data. No model output is used to derive it.
An answer is scorable only when it is a single JSON object with the named fields.
"""

import json
import math
from decimal import Decimal, InvalidOperation, localcontext

MAX_ABS_NUMBER = 10**15  # keep integer comparisons exact within JSON/JavaScript safe range


def _bounded_number(value):
    return (isinstance(value, (int, float)) and not isinstance(value, bool)
            and abs(value) <= MAX_ABS_NUMBER and math.isfinite(value))


def normalize_reference(raw):
    """Return a bounded reference, or None when no valid reference was supplied."""
    if not isinstance(raw, dict) or not 1 <= len(raw) <= 16:
        return None
    result = {}
    for name, spec in raw.items():
        if not isinstance(name, str) or not name.isidentifier() or len(name) > 40:
            return None
        if isinstance(spec, (int, float)) and not isinstance(spec, bool):
            value, tolerance = spec, 0
        elif isinstance(spec, dict) and set(spec) in ({"value"}, {"value", "tolerance"}):
            value, tolerance = spec["value"], spec.get("tolerance", 0)
        else:
            return None
        if not _bounded_number(value) or not _bounded_number(tolerance) or tolerance < 0:
            return None
        result[name] = {"value": value, "tolerance": tolerance}
    return result


def score_numeric(answer, reference):
    """Compare named JSON numbers; never infer missing values from other text."""
    if not reference:
        return None

    def exact_decimal(literal):
        # Keep the literal until comparison: binary floats can underflow or round it.
        try:
            if len(literal) > 128:
                raise ValueError("oversized JSON number")
            value = Decimal(literal)
            if not value.is_finite() or abs(value.as_tuple().exponent) > 1000:
                raise ValueError("unbounded JSON number")
        except InvalidOperation as exc:
            raise ValueError("invalid JSON number") from exc
        return value

    def unique_pairs(pairs):
        values = {}
        for key, value in pairs:
            if key in values:
                raise ValueError("duplicate JSON field")
            values[key] = value
        return values

    try:
        parsed = json.loads(answer, object_pairs_hook=unique_pairs, parse_float=exact_decimal,
                            parse_constant=lambda _: (_ for _ in ()).throw(ValueError("non-finite number")))
    except (TypeError, ValueError, RecursionError):
        return {"status": "unscorable", "reason": "итог должен быть одним JSON-объектом с числовыми полями"}
    if not isinstance(parsed, dict):
        return {"status": "unscorable", "reason": "итог должен быть JSON-объектом"}
    fields = {}
    for name, expected in reference.items():
        actual = parsed.get(name)
        if not ((isinstance(actual, Decimal) and actual.is_finite()
                 and abs(actual) <= MAX_ABS_NUMBER) or _bounded_number(actual)):
            return {"status": "unscorable", "reason": f"нет конечного числового поля {name}"}
        with localcontext() as context:
            context.prec = 2048
            passed = abs(Decimal(actual) - Decimal(str(expected["value"]))) <= Decimal(str(expected["tolerance"]))
        display_actual = float(actual) if isinstance(actual, Decimal) else actual
        field = {"actual": display_actual, "expected": expected["value"],
                 "tolerance": expected["tolerance"], "pass": passed}
        if isinstance(actual, Decimal) and Decimal(str(display_actual)) != actual:
            field["actual_literal"] = str(actual)
        fields[name] = field
    return {"status": "pass" if all(x["pass"] for x in fields.values()) else "fail", "fields": fields}
