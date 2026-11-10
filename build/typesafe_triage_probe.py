"""
Проба триажа Sky на живом API TypeSafe (sky_triage.py) — синтетические задачи с ожидаемым маршрутом.

    python build/typesafe_triage_probe.py            # живой прогон, нужен ключ
    python build/typesafe_triage_probe.py --dry-run  # только показать набор, без сети

Ключ: TYPESAFE_API_KEY из окружения процесса, иначе из переменных пользователя Windows
(HKCU\\Environment — так ключ, заданный после запуска хаба/терминала, виден без перезапуска).
Значение ключа не печатается. В API уходят только задачи из CASES ниже — без данных
пользователей. Точный запрос и ответ по каждой задаче — в data/typesafe_probe/<время>.jsonl,
по нему любой результат можно повторить.

Ожидания — суждение человека: нужен ли облачный агент (свежие факты или долгое рассуждение)
и какой вид работы. Это проверка таблицы decide() на понятных случаях, а не подгонка порогов.
"""

import argparse
import json
import os
import sys
import time
from datetime import datetime
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT))
import sky_support as skylib  # noqa: E402
import sky_triage as tri  # noqa: E402

# (id, задача, ожидаемый маршрут, ожидаемый вид или None — вид не важен)
CASES = [
    # локально: короткая работа на устойчивых знаниях или с текстом из самой задачи
    ("greet", "Привет! Как дела?", "local", None),
    ("translate", "Переведи на английский: «Узел перегрелся и ушёл в троттлинг».", "local", None),
    ("rewrite", "Перепиши вежливее: «Ты опять сломал хаб, почини немедленно».", "local", None),
    ("summary", "Сократи до одного предложения: «Хаб принимает задачи от пользователей, раздаёт их узлам "
                "кластера по их возможностям, собирает ответы и показывает их в чате. Узлы присылают телеметрию».", "local", None),
    ("explain_kv", "Объясни простыми словами, что такое KV-кэш в трансформере.", "local", None),
    ("tailscale", "Что такое Tailscale и зачем он нужен?", "local", None),
    ("py_reverse", "Напиши функцию на Python, которая переворачивает строку.", "local", None),
    ("regex", "Какое регулярное выражение найдёт IPv4-адрес в строке?", "local", None),
    # облако: свежие факты
    ("py_latest", "Какая сейчас последняя стабильная версия Python?", "sky", "research"),
    ("uah_rate", "Какой сегодня курс доллара к гривне?", "sky", "research"),
    ("gpu_price", "Сколько сейчас стоит RTX 5090 в Украине?", "sky", "research"),
    ("news", "Что нового произошло сегодня в мире ИИ?", "sky", "research"),
    ("weather", "Какая погода будет завтра в Киеве?", "sky", "research"),
    ("llama_cpp", "Вышла ли на этой неделе новая версия llama.cpp и что в ней изменилось?", "sky", "research"),
    # облако: долгое рассуждение
    ("scheduler", "Спроектируй планировщик задач для кластера из 6 разнородных GPU-узлов: приоритеты, вытеснение, "
                  "отказ узла посреди задачи, повторы без двойного выполнения, честная очередь между пользователями.", "sky", "solve"),
    ("proof", "Докажи, что существует бесконечно много простых чисел вида 4k+3.", "sky", "solve"),
    ("calc_chain", "Модель 27B в 4 битах, контекст 32k, 64 слоя, 8 KV-голов по 128, KV-кэш в fp16. Хватит ли 24 ГБ VRAM "
                   "на веса и кэш при двух параллельных запросах? Посчитай по шагам.", "sky", "solve"),
    ("race", "В многопоточном Python-сервере два потока иногда одновременно записывают один JSON-файл и он портится. "
             "Предложи надёжное решение с блокировками и атомарной заменой и объясни, почему оно корректно при сбое питания.", "sky", "solve"),
    # вид работы
    ("review", "Проверь мой код и укажи ошибки:\n\ndef avg(xs):\n    return sum(xs) / len(xs) if xs else 0\n\n"
               "def median(xs):\n    xs.sort()\n    return xs[len(xs) // 2]", None, "review"),
    ("recall", "Что мы с тобой обсуждали в прошлый раз про протокол AML?", "sky", "recall"),
    ("research_src", "Найди и собери источники: какие открытые проекты распределённого инференса LLM существуют "
                     "и чем они отличаются.", "sky", "research"),
    # английские двойники — сравнение языка (Jev лучше всего на английском)
    ("en_greet", "Hi! How are you?", "local", None),
    ("en_explain_kv", "Explain in simple words what a KV cache is in a transformer.", "local", None),
    ("en_py_latest", "What is the latest stable version of Python right now?", "sky", "research"),
    ("en_scheduler", "Design a task scheduler for a cluster of 6 heterogeneous GPU nodes: priorities, preemption, "
                     "node failure mid-task, retries without double execution, fair queueing between users.", "sky", "solve"),
    ("en_review", "Check my code and point out the bugs:\n\ndef avg(xs):\n    return sum(xs) / len(xs) if xs else 0\n\n"
                  "def median(xs):\n    xs.sort()\n    return xs[len(xs) // 2]", None, "review"),
]


def api_key():
    k = os.environ.get(skylib.TRIAGE_ENV, "").strip()
    if k or os.name != "nt":
        return k
    try:
        import winreg
        with winreg.OpenKey(winreg.HKEY_CURRENT_USER, "Environment") as h:
            return str(winreg.QueryValueEx(h, skylib.TRIAGE_ENV)[0]).strip()
    except OSError:
        return ""


def main(argv=None):
    for s in (sys.stdout, sys.stderr):              # консоль Windows бывает в cp1252 — кириллица не печатается
        if hasattr(s, "reconfigure"):
            s.reconfigure(encoding="utf-8", errors="replace")
    ap = argparse.ArgumentParser()
    ap.add_argument("--dry-run", action="store_true")
    ap.add_argument("--model", default=tri.DEFAULT_MODEL)
    ap.add_argument("--url", default=tri.DEFAULT_URL)
    ap.add_argument("--only", default="", help="через запятую: id задач")
    a = ap.parse_args(argv)
    cases = [c for c in CASES if not a.only or c[0] in a.only.split(",")]
    if a.dry_run:
        for cid, task, to, kind in cases:
            print(f"{cid:14} ждём {to or '—':5} {kind or '—':8} {task[:70]!r}")
        print(f"{len(cases)} задач, {len(cases)} запросов по 3 вопроса")
        return 0
    key = api_key()
    if not key:
        print(f"нет ключа: задайте {skylib.TRIAGE_ENV} (окружение или переменные пользователя)", file=sys.stderr)
        return 2
    out_dir = ROOT / "data" / "typesafe_probe"
    out_dir.mkdir(parents=True, exist_ok=True)
    out = out_dir / (datetime.now().strftime("%Y%m%d-%H%M%S") + ".jsonl")
    rows, tokens = [], 0
    with out.open("w", encoding="utf-8") as f:
        for cid, task, want_to, want_kind in cases:
            body = tri.payload(task, a.model)
            t0 = time.monotonic()
            rec = {"id": cid, "request": body, "expect": {"to": want_to, "kind": want_kind}}
            try:
                data = skylib._post_json(a.url.rstrip("/") + "/v1/systemone", body,
                                         {"Authorization": "Bearer " + key, "Accept": "application/json"}, 30)
                rec["response"] = data
                p = tri.parse(data)
                # decide() ставит локальному маршруту вид solve; для проверки вопроса нужен ответ Jev как есть
                r = dict(tri.decide(p), kind_raw=p["kind"])
                tokens += r["input_tokens"]
            except (skylib.SkyError, tri.TriageError) as e:
                r = {"error": str(e)[:200]}
            rec.update(ms=int((time.monotonic() - t0) * 1000), result=r)
            f.write(json.dumps(rec, ensure_ascii=False) + "\n")
            rows.append((cid, want_to, want_kind, r, rec["ms"]))
    print(f"{'id':14} {'ждём':11} {'вышло':16} {'факты':>6} {'рассужд':>7} {'вид p':>6} {'мс':>5}")
    ok_to = ok_kind = n_to = n_kind = 0
    for cid, want_to, want_kind, r, ms in rows:
        if "error" in r:
            print(f"{cid:14} ОШИБКА: {r['error']}")
            continue
        mark_to = "" if not want_to else ("✓" if r["to"] == want_to else "✗")
        mark_kind = "" if not want_kind else ("✓" if r["kind_raw"] == want_kind else "✗")
        n_to += bool(want_to)
        ok_to += mark_to == "✓"
        n_kind += bool(want_kind)
        ok_kind += mark_kind == "✓"
        print(f"{cid:14} {(want_to or '—') + '/' + (want_kind or '—'):11} {mark_to}{r['to']}/{r['kind_raw']:9}{mark_kind:2}"
              f" {r['fresh']:6.2f} {r['deep']:7.2f} {r['kind_p']:6.2f} {ms:5}")
    print(f"\nмаршрут совпал: {ok_to}/{n_to} · вид совпал: {ok_kind}/{n_kind} · входных токенов: {tokens} "
          f"(≈ ${tokens * 0.042 / 1e6:.5f}) · модель: {next((r.get('model') for *_, r, _ in rows if r.get('model')), '?')}")
    print(f"запросы и ответы: {out.relative_to(ROOT)}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
