"""Детерминированный исполнитель — ограниченный калькулятор (ADR §4, §14).

Расчёты делает обычный код: LLM выбирает выражение, программа вычисляет.
Никакого eval: только операции из белого списка над целыми числами из входов,
с ограничением размера. Исполнитель — такой же участник сети (свой отпечаток,
аренда, кадр HANDOFF), поэтому для диспетчера не нужен особый путь.
"""
from .sim import SimNode

PROGRAMS = {}
MAX_FACTORS = 16
MAX_VALUE = 10 ** 18


def program(op):
    def deco(fn):
        PROGRAMS[op] = fn
        return fn
    return deco


def _int(v):
    if not isinstance(v, int) or isinstance(v, bool) or not 0 < v <= MAX_VALUE:
        raise ValueError("operand must be a positive bounded integer")
    return v


def _find(inputs, key):
    hits = [v for v in inputs.values() if isinstance(v, dict) and key in v]
    if not hits:
        raise ValueError(f"missing input {key}")
    return hits[0]


@program("calc_product")
def calc_product(inputs):
    """factors из принятого выражения: имена полей входа или целые константы → произведение."""
    factors = _find(inputs, "factors")["factors"]
    params = next((v for v in inputs.values() if isinstance(v, dict) and "factors" not in v), {})
    if not isinstance(factors, list) or not 1 <= len(factors) <= MAX_FACTORS:
        raise ValueError("bad factors")
    out = 1
    for f in factors:
        if isinstance(f, str) and f.isdigit():
            f = int(f)
        out *= _int(params[f]) if isinstance(f, str) else _int(f)
        if out > MAX_VALUE:
            raise ValueError("result out of range")
    return {"kv_bytes": out}


@program("calc_budget")
def calc_budget(inputs):
    p = _find(inputs, "budget_bytes")
    kv = _int(_find(inputs, "kv_bytes")["kv_bytes"])
    total = _int(p["weights_bytes"]) + kv + _int(p["other_bytes"])
    return {"total_bytes": total, "fits": total <= _int(p["budget_bytes"]), "headroom_bytes": p["budget_bytes"] - total}


class ProgramNode(SimNode):
    """Исполнитель-программа. Проверять чужие результаты не умеет: только solve."""

    def __init__(self, executor):
        unknown = set(executor.operations) - set(PROGRAMS)
        if unknown:
            raise ValueError(f"no program for operations: {sorted(unknown)}")
        super().__init__(executor, solve=self._solve)

    @staticmethod
    def _solve(contract, inputs):
        try:
            return "candidate", PROGRAMS[contract["operation"]](inputs)
        except (ValueError, KeyError, TypeError):
            return "insufficient_data", {}
