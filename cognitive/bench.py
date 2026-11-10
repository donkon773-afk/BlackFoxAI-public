"""Стенд сравнения Single Model и функциональной сети на одинаковых задачах (ADR §18, этап 4 — начало).

    python -m cognitive.bench --nodes nodes.json --data <папка> --n 5 --seed 1 --baseline mac

Задачи — варианты kv_fit с разными параметрами (детерминированно по seed); у каждой есть
вычислимый эталон, поэтому правильность чисел проверяет код, а не модель. Для каждой задачи:
контрольная линия (одна модель, один вызов) и сеть (шаблон kv_fit). Отчёт: JSON + Markdown.

Малое n — диагностика, не доказательство: выводы о превосходстве требуют выборки по ADR §18
(отложенная часть, равный бюджет, доверительный интервал).
"""
import argparse
import json
import random
import sys
import time
from pathlib import Path

from .demo import BASELINE_PROMPT, build, pick
from .adapters import extract_json
from .scheduler import PROGRAM_POLICIES
from .sim import run
from .templates import GIB, KV_INPUT, kv_fit


def variants(n, seed):
    rnd = random.Random(seed)
    out = []
    for _ in range(n):
        kv_heads = rnd.choice([4, 8])
        out.append(dict(KV_INPUT, layers=rnd.choice([24, 28, 32, 40, 48]), kv_heads=kv_heads, query_heads=kv_heads * 4,
                        head_dim=rnd.choice([64, 128]), context=rnd.choice([2048, 4096, 8192, 16384]),
                        batch=rnd.choice([1, 2]), weights_bytes=rnd.choice([3, 5, 7, 9]) * GIB,
                        budget_bytes=rnd.choice([6, 8, 12]) * GIB))
    return out


def expected(p):
    kv = 2 * p["layers"] * p["kv_heads"] * p["head_dim"] * p["context"] * p["batch"] * p["bytes_per_elem"]
    total = p["weights_bytes"] + kv + p["other_bytes"]
    return {"kv_bytes": kv, "total_bytes": total, "fits": total <= p["budget_bytes"],
            "headroom_bytes": p["budget_bytes"] - total}


def score_numbers(answer, p):
    """kv и бюджет теми же программами, что принимают результаты сети."""
    if not isinstance(answer, dict):
        return {"kv": "fail", "budget": "fail", "correct": False}
    kv = PROGRAM_POLICIES["kv_cache_bytes"](answer, {"P1": p})
    fit = PROGRAM_POLICIES["budget_fit"](answer, {"P1": p, "kv": {"kv_bytes": answer.get("kv_bytes")}})
    return {"kv": kv, "budget": fit, "correct": kv == "pass" and fit == "pass"}


def single(node, p):
    t0 = time.time()
    try:
        text, usage, finish = node.chat("Ты — помощник. Отвечай точно.",
                                        BASELINE_PROMPT.format(inputs=json.dumps({"P1": p}, ensure_ascii=False)), 8000, 400)
    except Exception as exc:
        return {"answered": False, "correct": False, "error": type(exc).__name__, "wall_ms": int((time.time() - t0) * 1000),
                "calls": 1}
    obj = extract_json(text)
    sc = score_numbers(obj, p)
    return {"answered": obj is not None, "correct": sc["correct"], "kv": sc["kv"], "budget": sc["budget"],
            "wall_ms": int((time.time() - t0) * 1000), "calls": 1, "completion_tokens": usage.get("completion_tokens"),
            "finish_reason": finish}


def network(dp, rc, nodes, clock, p, llm_tokens):
    rid = dp.submit("bench", kv_fit(llm_tokens=llm_tokens), {"P1": p}, budget_calls=20)
    t0 = time.time()
    run(dp, rc, nodes, rid, clock, step_ms=200, max_steps=2000)
    s = dp.summary(rid, "bench")
    res = s["results"]
    numbers = dict(res.get("C1") or {}, **(res.get("S2") or {}))
    sc = score_numbers(numbers, p) if numbers else {"kv": "unknown", "budget": "unknown", "correct": False}
    toks = sum((c.get("completion_tokens") or 0) for n in nodes for c in getattr(n, "calls", []) if c.get("request_id") == rid)
    # сеть «ответила» числами, только если C1 и S2 приняты; текст I1 — отдельный признак
    return {"request_id": rid, "status": s["status"], "answered": "C1" in res and "S2" in res, "correct": sc["correct"],
            "kv": sc["kv"], "budget": sc["budget"], "text_verified": "I1" in res, "wall_ms": int((time.time() - t0) * 1000),
            "calls": s["used_calls"], "completion_tokens": toks}


def summarize(rows, key):
    xs = [r[key] for r in rows]
    n = len(xs)
    answered = sum(1 for x in xs if x["answered"])
    correct = sum(1 for x in xs if x["correct"])
    walls = sorted(x["wall_ms"] for x in xs)
    return {"n": n, "answered": answered, "correct": correct,
            "accuracy_all": round(correct / n, 3) if n else None,
            "accuracy_answered": round(correct / answered, 3) if answered else None,
            "wrong_answers": answered - correct,
            "wall_ms_median": walls[n // 2] if n else None, "calls_total": sum(x["calls"] for x in xs),
            "completion_tokens_total": sum((x.get("completion_tokens") or 0) for x in xs)}


def markdown(report):
    s, nw = report["summary"]["single"], report["summary"]["network"]
    lines = ["# BENCHMARK — Single Model vs функциональная сеть (kv_fit)", "",
             f"Дата: {report['date']}. n = {s['n']}, seed = {report['seed']}. Single: `{report['single_model']}`.",
             "Малое n — диагностика, не доказательство (ADR §18).", "",
             "| Режим | Ответил | Верно | Точность (все) | Точность (среди ответов) | Неверных ответов | Медиана, мс | Вызовов | Токенов |",
             "|---|---|---|---|---|---|---|---|---|"]
    for name, x in (("Single Model", s), ("Сеть", nw)):
        lines.append(f"| {name} | {x['answered']} | {x['correct']} | {x['accuracy_all']} | {x['accuracy_answered']} | "
                     f"{x['wrong_answers']} | {x['wall_ms_median']} | {x['calls_total']} | {x['completion_tokens_total']} |")
    lines += ["", "| # | Параметры | Single | Сеть (статус) |", "|---|---|---|---|"]
    for i, r in enumerate(report["rows"]):
        p = r["params"]
        lines.append(f"| {i + 1} | L{p['layers']} kv{p['kv_heads']} hd{p['head_dim']} ctx{p['context']} b{p['batch']} "
                     f"w{p['weights_bytes'] // GIB} budget{p['budget_bytes'] // GIB} | "
                     f"{'верно' if r['single']['correct'] else ('ответ неверен' if r['single']['answered'] else 'нет ответа')} | "
                     f"{'верно' if r['network']['correct'] else ('неверно' if r['network']['answered'] else 'нет ответа')} "
                     f"({r['network']['status']}) |")
    return "\n".join(lines) + "\n"


def main(argv=None):
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--nodes", required=True)
    ap.add_argument("--data", required=True)
    ap.add_argument("--n", type=int, default=5)
    ap.add_argument("--seed", type=int, default=1)
    ap.add_argument("--baseline", required=True)
    ap.add_argument("--llm-tokens", type=int, default=8000)
    a = ap.parse_args(argv)
    sys.stdout.reconfigure(encoding="utf-8", errors="replace")
    cfg = json.loads(Path(a.nodes).read_text(encoding="utf-8"))
    store, dp, rc, nodes, clock, health = build(cfg, a.data, True)
    base = pick(nodes, a.baseline)
    rows = []
    for p in variants(a.n, a.seed):
        rows.append({"params": p, "expected": expected(p), "single": single(base, p),
                     "network": network(dp, rc, nodes, clock, p, a.llm_tokens)})
        print(json.dumps({"single": rows[-1]["single"]["correct"], "network": rows[-1]["network"]["status"]}), flush=True)
    report = {"date": time.strftime("%Y-%m-%d %H:%M"), "seed": a.seed, "single_model": base.model, "health": health,
              "rows": rows, "summary": {"single": summarize(rows, "single"), "network": summarize(rows, "network")}}
    out = Path(a.data)
    (out / "bench_report.json").write_text(json.dumps(report, ensure_ascii=False, indent=2), encoding="utf-8")
    (out / "BENCHMARK_REPORT.md").write_text(markdown(report), encoding="utf-8")
    print(markdown(report))
    store.close()


if __name__ == "__main__":
    main()
