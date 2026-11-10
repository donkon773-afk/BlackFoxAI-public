"""Поиск формулы confidence у Score по опубликованным в документации ответам.

31.10.2026: TypeSafe опубликовала формулу (docs.typesafe.ai/confidence, «How confidence is
calculated»): 1 − Σ p_i·|i − m| / MAD_unif, где m — самый вероятный уровень. Она добавлена
первой строкой («published») и совпадает со всеми 10 точками (ошибка ≤ 0,007).

Точки (probabilities, confidence) — из docs.typesafe.ai/primitives/score (ScoreExplorer,
таблица, текст). Формула Choice (n*pmax-1)/(n-1) берётся как эталон. Результат — в
facts.md (раздел «Формула confidence у Score»). Запуск: python typesafe/data/score_confidence_search.py
"""
import math

# (probabilities по уровням, confidence из ответа API)
POINTS = [
    ([0, .57, .43], .35),
    ([0, .14, .86, 0, 0], .89),
    ([0, 0, .48, .52], .52),
    ([0, .74, .26], .61),
    ([0, 0, 0, 1], 1.0),
    ([0, .89, .11], .84),
    ([.45, .55, 0], .33),
    ([0, .91, .09], .87),
    ([0, .72, .28], .58),
    ([1, 0, 0], 1.0),
]


def stats(p):
    n = len(p)
    mean = sum(i * x for i, x in enumerate(p))
    var = sum(x * (i - mean) ** 2 for i, x in enumerate(p))
    q = sorted(p, reverse=True)
    return {
        "p": list(p), "n": n, "pmax": q[0], "p2": q[1], "var": var, "sd": var ** .5,
        "H": -sum(x * math.log(x) for x in p if x > 0),
        "G": 1 - sum(x * x for x in p),
        "gmd": sum(p[i] * p[j] * abs(i - j) for i in range(n) for j in range(n)),
    }


def published(s):
    p, n = s["p"], s["n"]
    m = p.index(max(p))
    spread = sum(x * abs(i - m) for i, x in enumerate(p))
    even = sum(abs(i - (n - 1) / 2) for i in range(n)) / n
    return max(0.0, 1 - spread / even)


CANDS = {
    "published (docs/confidence)": published,
    "choice (n*pmax-1)/(n-1)": lambda s: (s["n"] * s["pmax"] - 1) / (s["n"] - 1),
    "1-H/ln(n)": lambda s: 1 - s["H"] / math.log(s["n"]),
    "1-2*sd/(n-1)": lambda s: 1 - 2 * s["sd"] / (s["n"] - 1),
    "1-var/((n-1)/2)^2": lambda s: 1 - s["var"] / (((s["n"] - 1) / 2) ** 2),
    "1-2*gmd/(n-1)": lambda s: 1 - 2 * s["gmd"] / (s["n"] - 1),
    "1-G/(1-1/n)": lambda s: 1 - s["G"] / (1 - 1 / s["n"]),
    "pmax-p2": lambda s: s["pmax"] - s["p2"],
}

if __name__ == "__main__":
    print("точки:", [(len(p), c) for p, c in POINTS])
    for name, f in CANDS.items():
        errs = [round(f(stats(p)) - c, 2) for p, c in POINTS]
        ok = sum(1 for e in errs if abs(e) <= 0.011)
        print(f"{name:28s} совпало {ok}/{len(POINTS)}  ошибки {errs}")
