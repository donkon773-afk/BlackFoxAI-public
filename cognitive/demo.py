"""Демонстрация функциональной сети на реальных локальных моделях (ADR §19, этап 2 — один шаблон).

    python -m cognitive.demo --nodes nodes.json --data <папка> [--runs N] [--probe] [--baseline <узел>]

nodes.json (локальный файл, в git не кладётся — там адреса узлов):
    [{"name": "mac", "endpoint": "http://<адрес>:1234", "model": "<id модели>",
      "operations": ["kv_expression", "compose", "check:*"], "group": "mac"}, ...]
или с обнаружением моделей (registry): {"nodes": [{"name", "endpoint"}, ...],
    "profiles": [{"match": "*gemma*", "operations": [...]}, ...]} — исполнители «узел.модель».

Шаблон — templates.kv_fit (ADR §14): LLM выводит выражение, калькулятор считает, код
проверяет, текст проверяет другая модель. Контрольная линия Single Model — один
вызов одной модели на тех же входах; её числа проверяются теми же программами.
Один прогон — функциональная демонстрация, а не оценка качества (ADR §18).
"""
import argparse
import json
import sys
import time
import urllib.request
from pathlib import Path

from . import policies  # noqa: F401  (регистрирует program:*)
from .adapters import extract_json
from .program_exec import ProgramNode
from .receiver import Receiver
from .registry import Registry, parse_nodes
from .scheduler import PROGRAM_POLICIES, Dispatcher, Executor
from .sim import RealClock, run
from .store import Store
from .templates import KV_INPUT, PROGRAM_OPERATIONS, kv_fit

BASELINE_PROMPT = (
    "Входы (JSON): {inputs}\n\nВычисли: kv_bytes = 2 × layers × kv_heads × head_dim × context × batch × bytes_per_elem "
    "(kv_heads, не query_heads); total_bytes = weights_bytes + kv_bytes + other_bytes; fits = total_bytes ≤ budget_bytes; "
    "headroom_bytes = budget_bytes − total_bytes; text — 2–4 предложения по-русски с выводом в GiB и оговоркой, что "
    "реальный запуск не проверялся. Верни ровно один JSON-объект без Markdown: "
    "{{\"kv_bytes\": ..., \"total_bytes\": ..., \"fits\": ..., \"headroom_bytes\": ..., \"text\": \"...\"}}"
)


def probe(endpoint, timeout=4):
    base = endpoint.rstrip("/").split("/v1/")[0]
    try:
        with urllib.request.urlopen(base + "/v1/models", timeout=timeout) as r:
            return [m["id"] for m in json.loads(r.read().decode("utf-8")).get("data", [])]
    except Exception as exc:                        # узел недоступен — это данные для отчёта
        return f"unreachable: {type(exc).__name__}"


def build(cfg, data_dir, use_probe):
    clock = RealClock()
    store = Store(Path(data_dir) / "cognitive.db", Path(data_dir) / "artifacts")
    dp = Dispatcher(store, clock)
    rc = Receiver(store, dp)
    # узлы и модели — через реестр: pinned (узел + модель + операции) и/или обнаружение по profiles
    specs, pinned, profiles = parse_nodes(cfg)
    reg = Registry(dp, miss_limit=1 if use_probe else 10 ** 9)
    reg.sync(specs, pinned, profiles)
    snap = reg.snapshot()
    nodes = list(reg.adapters.values())
    health = {e["executor"]: ("ok" if e["healthy"] else "unavailable") for e in snap["executors"]}
    health.update({n["node"]: n["error"] for n in snap["nodes"] if n["error"]})
    calc = Executor("calc", "program-calc-v1", set(PROGRAM_OPERATIONS), "cpu-hub")
    dp.register(calc)
    nodes.append(ProgramNode(calc))
    health["calc"] = "ok"
    return store, dp, rc, nodes, clock, health


def pick(nodes, name):
    """Узел для контрольной линии: точное имя исполнителя или имя узла («mac» → «mac.<модель>»)."""
    return next(n for n in nodes if n.name == name or n.name.startswith(name + "."))


def baseline(node):
    """Single Model: одна модель решает всё одним вызовом; числа проверяют те же программы."""
    t0 = time.time()
    try:
        text, usage, finish = node.chat("Ты — помощник. Отвечай точно.", BASELINE_PROMPT.format(
            inputs=json.dumps({"P1": KV_INPUT}, ensure_ascii=False)), 6000, 400)
    except Exception as exc:
        return {"model": node.model, "ok": False, "error": type(exc).__name__, "latency_ms": int((time.time() - t0) * 1000)}
    obj = extract_json(text) or {}
    kv = PROGRAM_POLICIES["kv_cache_bytes"](obj, {"P1": KV_INPUT})
    fit = PROGRAM_POLICIES["budget_fit"](obj, {"P1": KV_INPUT, "kv": {"kv_bytes": obj.get("kv_bytes")}})
    return {"model": node.model, "ok": True, "latency_ms": int((time.time() - t0) * 1000), "finish_reason": finish,
            "completion_tokens": usage.get("completion_tokens"), "prompt_tokens": usage.get("prompt_tokens"),
            "kv_check": kv, "budget_check": fit, "answer": obj}


def main(argv=None):
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--nodes", required=True)
    ap.add_argument("--data", required=True)
    ap.add_argument("--runs", type=int, default=1)
    ap.add_argument("--probe", action="store_true", help="не назначать задачи узлам, не ответившим на /v1/models")
    ap.add_argument("--baseline", default="", help="имя узла для контрольной линии Single Model")
    ap.add_argument("--llm-tokens", type=int, default=8000)
    a = ap.parse_args(argv)
    sys.stdout.reconfigure(encoding="utf-8")
    cfg = json.loads(Path(a.nodes).read_text(encoding="utf-8"))
    store, dp, rc, nodes, clock, health = build(cfg, a.data, a.probe)
    report = {"health": health, "runs": [], "baseline": None}
    for _ in range(a.runs):
        rid = dp.submit("demo", kv_fit(llm_tokens=a.llm_tokens), {"P1": KV_INPUT}, budget_calls=20)
        t0 = time.time()
        log = run(dp, rc, nodes, rid, clock, step_ms=200, max_steps=500)
        s = dp.summary(rid, "demo")
        report["runs"].append({"request_id": rid, "status": s["status"], "wall_ms": int((time.time() - t0) * 1000),
                               "used_calls": s["used_calls"], "tasks": s["tasks"], "results": s["results"], "log": log})
    report["calls"] = [c for n in nodes for c in getattr(n, "calls", [])]
    if a.baseline:
        report["baseline"] = baseline(pick(nodes, a.baseline))
    out = Path(a.data) / f"demo_report_{int(time.time())}.json"
    out.write_text(json.dumps(report, ensure_ascii=False, indent=2), encoding="utf-8")
    print(json.dumps(report, ensure_ascii=False, indent=2))
    print(f"\nreport: {out}")
    store.close()


if __name__ == "__main__":
    main()
