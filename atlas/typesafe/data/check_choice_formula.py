"""Сверка формулы Choice (n*pmax-1)/(n-1) со всеми ответами Choice в examples.json."""
import json
import os

d = json.load(open(os.path.join(os.path.dirname(os.path.abspath(__file__)), "examples.json"), encoding="utf-8"))
bad = total = 0
for e in d["examples"]:
    for qid, a in e["response"]["answers"].items():
        if a["type"] != "choice":
            continue
        p = list(a["probabilities"].values())
        n = len(p)
        calc = (n * max(p) - 1) / (n - 1)
        ok = abs(calc - a["confidence"]) <= 0.011
        total += 1
        bad += not ok
        print(f"{e['id']:32s} {qid:22s} n={n} pmax={max(p):.2f} api={a['confidence']:.2f} calc={calc:.3f} {'ok' if ok else 'NO'}")
print(f"итого {total}, расхождений {bad}")
