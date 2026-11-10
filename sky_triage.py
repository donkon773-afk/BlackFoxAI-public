"""
Sky Triage — быстрый режим «☁ Sky»: нужна ли задаче облачная модель и какой вид работы.

Сейчас быстрый режим отдаёт облаку всё, если готов хоть один агент. Триаж спрашивает
TypeSafe (модель Jev, System One) атомарные вопросы о задаче и получает вероятности;
решение принимает таблица в decide() — код, а не модель.

Приватность. Триаж включается только там, где задача и так уходит в облако (режим Sky,
пользователь его выбрал), и получает тот же текст, что получил бы облачный агент: после
sky.prepare() — с лимитом и вычисткой секретов. Нового класса данных наружу не уходит,
но добавляется ещё один получатель — его владелец данных одобряет отдельно (settings.sky.triage).
При approve=confirm триаж не вызывается: каждую отправку подтверждает администратор.

Ошибка API — это ошибка, а не ответ «не нужно»: вызывающий код оставляет прежнее правило.

Только stdlib (AGENTS.md §4.2): HTTP API вместо SDK.
"""

import re

import sky_support as skylib

DEFAULT_URL = "https://api.typesafe.ai"
# Версия закреплена: пороги ниже проверяются на ней; алиас jev-latest сменил бы ответы без правки кода
DEFAULT_MODEL = "jev-1.14.0"
YES, NO = 0.7, 0.3          # стартовые пороги Noul из документации TypeSafe; между ними — «не решено»

# ---------------------------------------------------------------------------
# Вопросы — все формулировки в одном месте. Английский: основной язык Jev (docs/models);
# state — исходный текст задачи на любом языке. id вопросов модель не видит, имена вариантов — видит.
# ---------------------------------------------------------------------------

QUESTIONS = {
    "needs_fresh_facts": {
        "type": "noul",
        "instructions": "Does answering `task` require up-to-date information, such as current prices, recent releases, or news?",
        "criteria": {
            "true": "The answer depends on facts that change over time: today's versions, prices, schedules, events, or recent news",
            "false": "The answer can be given from stable knowledge, from text inside `task`, or by reasoning alone",
        },
    },
    "needs_deep_reasoning": {
        "type": "noul",
        "instructions": "Does `task` require a long chain of careful reasoning, such as a proof, a multi-step calculation, or a design with many interacting parts?",
        "criteria": {
            "true": "A correct answer needs many dependent steps where one early mistake breaks the result",
            "false": "A short answer, a rewrite, a translation, a summary, a greeting, or a simple explanation is enough",
        },
    },
    "work_kind": {
        "type": "choice",
        "instructions": "What kind of work does `task` ask for?",
        "criteria": {
            "solve": "Produce an answer, text, code, or plan for the task",
            "research": "Find and gather detailed facts from sources",
            "recall": "Tell what the assistant remembers from earlier sessions with this user",
            "review": "Check a finished piece of work that the task includes and point out mistakes",
        },
    },
}


class TriageError(Exception):
    pass


def payload(task, model=DEFAULT_MODEL):
    """Точный запрос к API — по нему любой результат можно повторить."""
    return {"model": model, "state": {"task": task}, "questions": QUESTIONS}


def _noul(answers, qid):
    a = answers.get(qid)
    if not isinstance(a, dict):
        raise TriageError(f"ответ не по схеме: {qid}")
    v = a.get("noul")
    if a.get("type") != "noul" or isinstance(v, bool) or not isinstance(v, (int, float)) or not 0 <= v <= 1:
        raise TriageError(f"ответ не по схеме: {qid}")
    return float(v)


def parse(data):
    """Ответ API -> {fresh, deep, kind, kind_p, model, input_tokens}. Неполный или чужой ответ — TriageError."""
    answers = (data or {}).get("answers")
    if not isinstance(answers, dict):
        raise TriageError("ответ не по схеме: нет answers")
    kind = (answers.get("work_kind") or {}).get("choice")
    if kind not in QUESTIONS["work_kind"]["criteria"] or kind not in skylib.KINDS:
        raise TriageError("ответ не по схеме: work_kind")
    probs = (answers.get("work_kind") or {}).get("probabilities") or {}
    return {"fresh": _noul(answers, "needs_fresh_facts"), "deep": _noul(answers, "needs_deep_reasoning"), "kind": kind,
            "kind_p": float(probs.get(kind) or 0), "model": str(data.get("model") or "")[:40],
            "input_tokens": int(((data.get("usage") or {}).get("input_tokens")) or 0)}


def decide(r):
    """Таблица решения: суждения Jev -> маршрут. Каждая строка — явный исход.

    | свежие факты | рассуждение | маршрут                                   |
    |--------------|-------------|-------------------------------------------|
    | вид recall   | любое       | sky — память есть только у облачного агента (локальный узел в быстром режиме не видит ни истории, ни памяти) |
    | ≤ NO         | ≤ NO        | local — облако не нужно                   |
    | ≥ YES        | любое       | sky                                       |
    | любое        | ≥ YES       | sky                                       |
    | между        | не ≥ YES    | sky — не решено: как до триажа            |
    Вид работы для облака — верхний вариант work_kind.
    """
    fresh, deep = r["fresh"], r["deep"]
    if r["kind"] == "recall":
        to, why = "sky", "нужна память облачного агента"
    elif fresh <= NO and deep <= NO:
        to, why = "local", "облако не нужно"
    elif fresh >= YES or deep >= YES:
        to, why = "sky", "нужны " + " и ".join(w for w, ok in (("свежие факты", fresh >= YES), ("долгое рассуждение", deep >= YES)) if ok)
    else:
        to, why = "sky", "не решено — как без триажа"
    kind = r["kind"] if to == "sky" else "solve"
    note = f"TypeSafe: {'локально' if to == 'local' else 'облако · ' + skylib.KINDS[kind]['name'].lower()} ({why}; " \
           f"факты {fresh:.2f}, рассуждение {deep:.2f})"
    return dict(r, to=to, kind=kind, why=why, note=note)


def _ask(body, key, url, timeout_s, cancel_ev):
    if not key:
        raise TriageError("нет ключа TypeSafe")
    if not body["state"]["task"].strip():
        raise TriageError("пустая задача")
    try:
        return skylib._post_json(url.rstrip("/") + "/v1/systemone", body,
                                 {"Authorization": "Bearer " + key, "Accept": "application/json"}, timeout_s, cancel_ev)
    except skylib.SkyError as e:
        # тело ошибки (422) может повторять вход — в заметку и аудит идёт только код
        m = re.match(r"HTTP \d{3}", str(e))
        raise TriageError(m.group(0) if m else str(e)[:200]) from None


def triage(task, key, model=DEFAULT_MODEL, url=DEFAULT_URL, timeout_s=5, cancel_ev=None):
    """Один запрос для всех вопросов триажа."""
    return decide(parse(_ask(payload(task or "", model), key, url, timeout_s, cancel_ev)))


def ask_noul(task, question, key, model=DEFAULT_MODEL, url=DEFAULT_URL, timeout_s=5, cancel_ev=None):
    """Проверить один вопрос о предоставленном материале."""
    if not question.strip():
        raise TriageError("пустой вопрос Jev")
    body = {"model": model, "state": {"task": task}, "questions": {
        "check": {"type": "noul", "instructions": question}}}
    data = _ask(body, key, url, timeout_s, cancel_ev)
    answers = data.get("answers") if isinstance(data, dict) else None
    if not isinstance(answers, dict):
        raise TriageError("ответ не по схеме: нет answers")
    usage = data.get("usage")
    return {"probability": _noul(answers, "check"), "model": str(data.get("model") or model)[:40],
            "input_tokens": usage.get("input_tokens") if isinstance(usage, dict) else None}
