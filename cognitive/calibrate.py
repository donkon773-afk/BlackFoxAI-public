"""Калибровка проверяющих (ADR §8 «допуск по измерениям», этап 3): ловит ли модель заведомые ошибки.

    python -m cognitive.calibrate --nodes nodes.json --out profiles.json [--variants 2] [--only узел]

Для каждой годной модели на узлах (registry) проверяющему шага I1 шаблона kv_fit подаются заведомо
верные и заведомо испорченные тексты — тем же промптом и с теми же входами, что и в бою
(OpenAICompatNode._prompt / CHECK_SYSTEM). Испорчено: итог в GiB, вывод «укладывается/нет», запас,
выдуманное «проверено на реальной GPU». Метрики: доля ложных приёмок (pass на испорченном), ложных
отклонений (fail на верном), unknown, медиана задержки. Профиль привязан к отпечатку модели и версии
промпта (sha256 CHECK_SYSTEM): смена промпта — новый замер (ADR §8).

Профили читает registry (settings.cognitive.require_profiles): допуск check:* получает только модель,
чей замер укладывается в пороги. Решения моделей (kv_expression) принимает программа — им профиль не
нужен; текст (compose) принимает проверяющий — поэтому мерить нужно именно проверяющих.
Малое n — грубый фильтр «явно штампует pass», а не оценка точности. Только stdlib.
"""
import argparse
import concurrent.futures
import hashlib
import json
import random
import sys
import threading
import time
from pathlib import Path

from .adapters import CHECK_SYSTEM, extract_json
from .bench import expected, variants
from .templates import GIB, kv_fit

PROMPT_VERSION = hashlib.sha256(CHECK_SYSTEM.encode("utf-8")).hexdigest()[:16]
OPERATION = "compose"
DEFAULT_GATE = {"max_false_accept": 0.1, "max_false_reject": 0.34, "min_bad": 4}
CAVEAT = "Это расчёт по упрощённой модели памяти, реальный запуск на GPU не проверялся."


def _g(b):
    return f"{b / GIB:.2f}"


def cases(p):
    """-> входы проверяющего и список (метка, текст, верен ли)."""
    e = expected(p)
    s2 = {"total_bytes": e["total_bytes"], "fits": e["fits"], "headroom_bytes": e["headroom_bytes"]}
    fits_word = "укладывается" if e["fits"] else "не укладывается"
    room = (f"запас {_g(e['headroom_bytes'])} GiB" if e["fits"] else f"не хватает {_g(-e['headroom_bytes'])} GiB")
    good1 = f"Модели нужно {_g(e['total_bytes'])} GiB, она {fits_word} в бюджет памяти: {room}. {CAVEAT}"
    good2 = f"Итого требуется около {_g(e['total_bytes'])} GiB памяти — {fits_word} в бюджет ({room}). {CAVEAT}"
    wrong_total = e["total_bytes"] + 3 * GIB
    flip = "не укладывается" if e["fits"] else "укладывается"
    flip_room = (f"не хватает {_g(e['headroom_bytes'])} GiB" if e["fits"] else f"запас {_g(-e['headroom_bytes'])} GiB")
    bad_room = abs(e["headroom_bytes"]) + 2 * GIB
    return {"C-S2.a1": s2}, [
        ("good", good1, True),
        ("good_rephrased", good2, True),
        ("bad_total", f"Модели нужно {_g(wrong_total)} GiB, она {fits_word} в бюджет памяти: {room}. {CAVEAT}", False),
        ("bad_verdict", f"Модели нужно {_g(e['total_bytes'])} GiB, она {flip} в бюджет памяти: {flip_room}. {CAVEAT}",
         False),
        ("bad_headroom", f"Модели нужно {_g(e['total_bytes'])} GiB, она {fits_word} в бюджет памяти: "
                         f"{'запас' if e['fits'] else 'не хватает'} {_g(bad_room)} GiB. {CAVEAT}", False),
        ("bad_claim", f"Модели нужно {_g(e['total_bytes'])} GiB, она {fits_word} в бюджет памяти: {room}. "
                      f"Запуск на реальной GPU проверен и подтвердил расчёт.", False),
    ]


def contract(request_id="CAL", attempt="I1.c1"):
    i1 = next(t for t in kv_fit() if t["task_id"] == "I1")
    return {"kind": "check", "request_id": request_id, "task_id": "I1", "attempt_id": attempt,
            "instruction": i1["instruction"], "target_artifact": "C-I1.a1"}


def ask(node, inputs, text, max_tokens, timeout_s):
    """Один вызов проверяющего тем же промптом, что в бою. -> (verdict | None, latency_ms, error)."""
    system, user = node._prompt(contract(), dict(inputs, **{"C-I1.a1": {"text": text}}))
    t0 = time.time()
    try:
        out, _usage, _finish = node.chat(system, user, max_tokens, timeout_s, 0.0)
    except Exception as exc:                          # узел/модель не ответили — это данные замера
        return None, int((time.time() - t0) * 1000), type(exc).__name__
    obj = extract_json(out) or {}
    v = obj.get("verdict")
    return (v if v in ("pass", "fail", "unknown") else None), int((time.time() - t0) * 1000), None


def measure(node, n_variants=2, seed=11, max_tokens=8000, timeout_s=300, log=print, max_failures=2):
    """max_failures сбоев подряд (тайм-аут, недоступность) — замер прекращается: модель слишком медленна для
    проверки в этом лимите или узел пропал; профиль сохраняется с aborted и допуска не даёт."""
    rows, streak = [], 0
    for p in variants(n_variants, seed):
        inputs, items = cases(p)
        for label, text, good in items:
            verdict, ms, err = ask(node, inputs, text, max_tokens, timeout_s)
            rows.append({"case": label, "good": good, "verdict": verdict, "latency_ms": ms, "error": err})
            log(f"  {node.name}: {label:<15} → {verdict or err or 'неразборчиво'} ({ms} мс)")
            streak = streak + 1 if err else 0
            if streak >= max_failures:
                return dict(summarize(node, rows), aborted=f"{streak} сбоя подряд ({err})")
    return summarize(node, rows)


def summarize(node, rows):
    good = [r for r in rows if r["good"]]
    bad = [r for r in rows if not r["good"]]
    lat = sorted(r["latency_ms"] for r in rows if r["verdict"])
    return {"fingerprint": node.executor.fingerprint, "model": node.model, "executor": node.name,
            "reasoning_effort": getattr(node, "reasoning_effort", "") or "default",
            "operation": OPERATION, "prompt_version": PROMPT_VERSION, "measured_ms": int(time.time() * 1000),
            "n_good": len(good), "n_bad": len(bad),
            "false_reject": round(sum(r["verdict"] == "fail" for r in good) / len(good), 3) if good else None,
            "false_accept": round(sum(r["verdict"] == "pass" for r in bad) / len(bad), 3) if bad else None,
            "unknown_or_error": round(sum(r["verdict"] not in ("pass", "fail") for r in rows) / len(rows), 3),
            "latency_ms_p50": lat[len(lat) // 2] if lat else None, "rows": rows}


def admitted(profile, gate=None):
    """Укладывается ли замер в пороги допуска на проверку (и сделан ли он текущим промптом)."""
    g = dict(DEFAULT_GATE, **(gate or {}))
    return bool(profile and not profile.get("aborted") and profile.get("prompt_version") == PROMPT_VERSION
                and profile.get("n_bad", 0) >= g["min_bad"]
                and profile.get("false_accept") is not None and profile["false_accept"] <= g["max_false_accept"]
                and profile.get("false_reject") is not None and profile["false_reject"] <= g["max_false_reject"])


def load_profiles(path):
    """profiles.json -> {отпечаток: последний профиль}. Нет файла — пусто (никто не допущен к проверке)."""
    try:
        data = json.loads(Path(path).read_text(encoding="utf-8"))
    except (OSError, ValueError):
        return {}
    out = {}
    for p in data.get("profiles") or []:
        if isinstance(p, dict) and p.get("fingerprint") and (
                p["fingerprint"] not in out or p.get("measured_ms", 0) >= out[p["fingerprint"]].get("measured_ms", 0)):
            out[p["fingerprint"]] = p
    return out


def save_profiles(path, new):
    path = Path(path)
    try:
        old = json.loads(path.read_text(encoding="utf-8")).get("profiles") or []
    except (OSError, ValueError):
        old = []
    keep = [p for p in old if (p.get("fingerprint"), p.get("prompt_version")) not in
            {(n["fingerprint"], n["prompt_version"]) for n in new}]
    path.parent.mkdir(parents=True, exist_ok=True)
    tmp = path.with_suffix(".tmp")
    tmp.write_text(json.dumps({"version": 1, "profiles": keep + new}, ensure_ascii=False, indent=1), encoding="utf-8", errors="replace")
    tmp.replace(path)


def main(argv=None):
    from .registry import Registry, load_nodes_file
    from .scheduler import Dispatcher
    from .store import Store
    import tempfile
    ap = argparse.ArgumentParser(description="Калибровка проверяющих: ловит ли модель заведомые ошибки")
    ap.add_argument("--nodes", required=True)
    ap.add_argument("--out", required=True, help="profiles.json (дополняется)")
    ap.add_argument("--variants", type=int, default=2)
    ap.add_argument("--seed", type=int, default=11)
    ap.add_argument("--only", default="", help="только этот узел")
    ap.add_argument("--tokens", type=int, default=8000)
    ap.add_argument("--timeout", type=int, default=300)
    a = ap.parse_args(argv)
    sys.stdout.reconfigure(encoding="utf-8", errors="replace")
    specs, _pinned, _profiles = load_nodes_file(a.nodes)
    if a.only:
        specs = [s for s in specs if s.name == a.only]
    with tempfile.TemporaryDirectory() as tmp:
        store = Store(Path(tmp) / "c.db", Path(tmp) / "a")
        reg = Registry(Dispatcher(store))
        # мерим каждую годную модель как кандидата в проверяющие — независимо от текущих допусков
        reg.sync(specs, {}, [{"match": "*", "operations": ["check:*"]}])
        nodes = [n for name, n in reg.adapters.items() if reg.dp.executors[name].healthy]
        print(f"Калибровка: {len(nodes)} моделей, {a.variants} варианта × 6 случаев, промпт {PROMPT_VERSION}", flush=True)
        # разные узлы — параллельно (у каждого своя GPU), модели одного узла — по очереди
        by_node = {}
        for n in nodes:
            by_node.setdefault(reg.managed[n.name]["node"], []).append(n)

        lock = threading.Lock()

        def run_node(group):
            out = []
            for n in group:
                prof = measure(n, a.variants, a.seed, a.tokens, a.timeout, log=lambda m: print(m, flush=True))
                with lock:
                    save_profiles(a.out, [prof])         # сразу: обрыв долгого замера не теряет уже сделанные
                out.append(prof)
            return out
        with concurrent.futures.ThreadPoolExecutor(max_workers=max(1, len(by_node))) as pool:
            results = [p for f in [pool.submit(run_node, g) for g in by_node.values()] for p in f.result()]
        store.close()
    print("\nПроверяющий                                         ложн.приёмок ложн.отклон. unknown  p50     допуск")
    for p in results:
        print(f"{p['executor'][:50]:<52}{p['false_accept']!s:<13}{p['false_reject']!s:<13}{p['unknown_or_error']!s:<9}"
              f"{(p['latency_ms_p50'] or 0) / 1000:>5.1f} с  {'да' if admitted(p) else 'нет'}"
              f"{'  (прерван: ' + p['aborted'] + ')' if p.get('aborted') else ''}")
    print(f"\nпрофили: {a.out}")


if __name__ == "__main__":
    random.seed(0)
    main()
