"""Детерминированные политики приёмки (ADR §4: расчёты — функции обычного кода, не LLM).

Каждая политика: fn(payload, inputs) -> "pass" | "fail" | "unknown".
inputs — {alias: payload} разрешённых входов задачи. Недостаток данных — unknown, не pass.
"""
from .scheduler import program_policy

KV_FIELDS = ("layers", "kv_heads", "head_dim", "context", "batch", "bytes_per_elem")


def _positive_int(v):
    return isinstance(v, int) and not isinstance(v, bool) and v > 0


@program_policy("kv_cache_bytes")
def kv_cache_bytes(payload, inputs):
    """ADR §14: KV = 2 × layers × kv_heads × head_dim × context × batch × bytes (K и V, KV-головы)."""
    params = next((v for v in inputs.values() if isinstance(v, dict) and all(k in v for k in KV_FIELDS)), None)
    if params is None or not all(_positive_int(params[k]) for k in KV_FIELDS):
        return "unknown"
    if not isinstance(payload, dict) or not _positive_int(payload.get("kv_bytes")):
        return "fail"
    expected = 2
    for k in KV_FIELDS:
        expected *= params[k]
    return "pass" if payload["kv_bytes"] == expected else "fail"


KV_EXPRESSION = sorted([2, "layers", "kv_heads", "head_dim", "context", "batch", "bytes_per_elem"], key=str)


@program_policy("kv_expression")
def kv_expression(payload, inputs):
    """ADR §14 S1/V1: выражение KV проверяется по смыслу — множители K/V, KV-головы (не query), batch, размер элемента."""
    if not isinstance(payload, dict) or not isinstance(payload.get("factors"), list):
        return "fail"
    factors = [int(f) if isinstance(f, str) and f.isdigit() else f for f in payload["factors"]]
    if not all((isinstance(f, str) and f) or (isinstance(f, int) and not isinstance(f, bool)) for f in factors):
        return "fail"
    return "pass" if sorted(factors, key=str) == KV_EXPRESSION else "fail"


@program_policy("budget_fit")
def budget_fit(payload, inputs):
    """ADR §14 S2: веса + KV + прочие ≤ бюджет; остаток считается программой."""
    params = next((v for v in inputs.values() if isinstance(v, dict) and "budget_bytes" in v), None)
    kv = next((v for v in inputs.values() if isinstance(v, dict) and "kv_bytes" in v), None)
    if not params or not kv:
        return "unknown"
    need = ("weights_bytes", "other_bytes", "budget_bytes")
    if not all(_positive_int(params.get(k)) for k in need) or not _positive_int(kv.get("kv_bytes")):
        return "unknown"
    total = params["weights_bytes"] + kv["kv_bytes"] + params["other_bytes"]
    ok = {"total_bytes": total, "fits": total <= params["budget_bytes"], "headroom_bytes": params["budget_bytes"] - total}
    if not isinstance(payload, dict):
        return "fail"
    return "pass" if all(payload.get(k) == v for k, v in ok.items()) else "fail"
