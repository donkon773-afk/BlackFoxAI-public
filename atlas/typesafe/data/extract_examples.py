"""Собирает пары «запрос -> ответ» из локального снимка документации (data/_snapshot/)
в data/examples.json. Числа берутся только из ответов, приведённых в документации.

Запрос: блок <TypesafeExample example={{...}}/> (JS-литерал, разбирается через node)
        или ```json-блок с "questions". Ответ: ```json-блок с "answers".
Пара = ответ + ближайший предшествующий запрос на той же странице, у которого
ключи questions совпадают с ключами answers. Остальные ответы — без запроса (request: null).

Запуск: python typesafe/data/extract_examples.py

Внимание (31.10.2026): скрипт рассчитан на формат снимка 30.09.2026 — тогда Markdown-страницы
содержали виджеты TypesafeExample и ScoreExplorer. В текущем экспорте docs их нет, поэтому записи
30.09 в examples.json заморожены, а новые ответы добавляет extract_box_examples.py.
"""
import json
import os
import re
import subprocess

HERE = os.path.dirname(os.path.abspath(__file__))
SNAP = os.path.join(HERE, "_snapshot")
BASE = "https://docs.typesafe.ai/"
SNAPSHOT_DATE = "2026-09-30"

JSON_BLOCK = re.compile(r"```json[^\n]*\n(.*?)```", re.S)
TS_EXAMPLE = re.compile(r"<TypesafeExample\b(.*?)\n/>", re.S)
EXAMPLE_OBJ = re.compile(r"example=\{(\{.*\})\}", re.S)


def js_eval(literal):
    """JS-литерал объекта -> python-объект через node."""
    code = "console.log(JSON.stringify(" + literal + "))"
    r = subprocess.run(["node", "-e", code], capture_output=True, text=True, encoding="utf-8")
    if r.returncode != 0:
        return None
    return json.loads(r.stdout)


def normalize_request(obj):
    """В документации модель лежит в selectedModels; в API — model."""
    if not isinstance(obj, dict):
        return obj
    out = dict(obj)
    if "selectedModels" in out:
        sel = out.pop("selectedModels")
        out.setdefault("model", sel[0] if sel else None)
    return out


def events(text):
    """Список (позиция, вид, объект) по странице."""
    ev = []
    for m in TS_EXAMPLE.finditer(text):
        mm = EXAMPLE_OBJ.search(m.group(1))
        if mm:
            obj = js_eval(mm.group(1))
            if obj and "questions" in obj:
                ev.append((m.start(), "request", normalize_request(obj)))
    for m in JSON_BLOCK.finditer(text):
        try:
            obj = json.loads(m.group(1))
        except ValueError:
            continue
        if not isinstance(obj, dict):
            continue
        if "answers" in obj:
            ev.append((m.start(), "response", obj))
        elif "questions" in obj:
            ev.append((m.start(), "request", obj))
    ev.sort(key=lambda e: e[0])
    return ev


def score_extras():
    """Ответы Score вне json-блоков: виджет ScoreExplorer, таблица и строка с числовыми уровнями.
    Здесь нет полного запроса: у виджета есть state, question и levels (они входят в запись)."""
    url = BASE + "primitives/score"
    text = open(os.path.join(SNAP, "primitives_score.md"), encoding="utf-8").read()
    res = []
    m = re.search(r"const examples = (\[.*?\n  \}\]);", text, re.S)
    for i, e in enumerate(js_eval(m.group(1)) or [], 1):
        res.append({
            "id": f"primitives_score#widget{i}", "page": "primitives_score", "url": url, "snapshot": SNAPSHOT_DATE,
            "kind": "widget", "request": {"state": e["state"], "questions": {e["id"]: {
                "type": "score", "instructions": e["question"], "criteria": e["levels"]}}},
            "response": {"answers": {e["id"]: e["answer"]}},
        })
    rows = re.findall(r"<tr>\s*<td>(.*?)</td>\s*<td>([\d.]+)</td><td>([\d.]+)</td>"
                      r"<td>([\d.]+)</td><td>([\d.]+)</td><td>([\d.]+)</td>", text, re.S)
    for i, (state, score, conf, p0, p1, p2) in enumerate(rows, 1):
        res.append({
            "id": f"primitives_score#table{i}", "page": "primitives_score", "url": url, "snapshot": SNAPSHOT_DATE,
            "kind": "table", "request": {"state": state, "note": "три уровня из вопроса severity выше по странице"},
            "response": {"answers": {"bug_severity": {"type": "score", "score": float(score), "confidence": float(conf),
                                                    "probabilities": {"0": float(p0), "1": float(p1), "2": float(p2)}}}},
        })
    m = re.search(r"criteria: \[\"0\", \"1\", \"2\"\]\n→ score ([\d.]+), confidence ([\d.]+), probabilities "
                  r"0: ([\d.]+), 1: ([\d.]+), 2: ([\d.]+)", text)
    if m:
        s, c, a, b, d = map(float, m.groups())
        res.append({
            "id": "primitives_score#numeric-levels", "page": "primitives_score", "url": url, "snapshot": SNAPSHOT_DATE,
            "kind": "prose", "request": {"instructions": "Rate severity from 0 to 2, where 2 is worst",
                                         "criteria": ["0", "1", "2"], "note": "state — отчёт о сдвинутой кнопке (строка 1 таблицы)"},
            "response": {"answers": {"bug_severity": {"type": "score", "score": s, "confidence": c,
                                                    "probabilities": {"0": a, "1": b, "2": d}}}},
        })
    return res


def main():
    examples = []
    for fn in sorted(os.listdir(SNAP)):
        if not fn.endswith(".md"):
            continue
        page = fn[:-3].replace("_", "/", 1) if False else fn[:-3]
        text = open(os.path.join(SNAP, fn), encoding="utf-8").read()
        last_req = None
        n = 0
        for _, kind, obj in events(text):
            if kind == "request":
                last_req = obj
                continue
            req = last_req
            if req is not None and set(req.get("questions", {})) != set(obj["answers"]):
                req = None
            n += 1
            examples.append({"page": fn[:-3], "n": n, "request": req, "response": obj})
    # url страницы: файл снимка -> путь (первое «_» разделяет раздел, кроме плоских страниц)
    urls = {}
    for line in open(os.path.join(HERE, "pages.txt"), encoding="utf-8"):
        line = line.strip()
        if line and not line.startswith("#"):
            urls[line.replace("/", "_")] = BASE + line
    for e in examples:
        e["url"] = urls.get(e["page"], BASE + e["page"])
        e["id"] = f"{e['page']}#{e['n']}"
        e["snapshot"] = SNAPSHOT_DATE
    extra = score_extras()
    examples += extra
    out = {"snapshot": SNAPSHOT_DATE, "source": "docs.typesafe.ai", "count": len(examples), "examples": examples}
    with open(os.path.join(HERE, "examples.json"), "w", encoding="utf-8", newline="\n") as f:
        json.dump(out, f, ensure_ascii=False, indent=1)
    paired = sum(1 for e in examples if e["request"])
    print(len(examples), "ответов,", paired, "с запросом")


if __name__ == "__main__":
    main()
