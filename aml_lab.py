"""test-lab: консилиум узлов, где замечания друг другу идут кадрами AML/2.

Модель пишет только полезную нагрузку — строки вердиктов и сводки:

    *ACC:#D2
    *REJ:#D3|rs:FACT
    SUM:"главные замечания"
    NXT:"что взять в итог"

Конверт кадра (сессия, отправитель, получатель, seq, время, TTL) ставит хаб:
это его факты, модель их не выдумывает. Каждая строка превращается в кадр
RES (вердикт по черновику) или HANDOFF (сводка) через aml_codec.AMLCodec —
копию кодека из проекта aml-nam (коммит ccc4a19) без изменений. Кадр,
который кодек не собрал, считается невалидным. Только stdlib.
"""
import re

from aml_codec import AMLCodec, AMLError
from lab_numeric import normalize_reference

DEFAULTS = {
    "format": "res_sum",          # res_sum — вердикты + SUM/NXT; res — только вердикты
    "sum_chars": 400,             # предел длины SUM и NXT (B40: 240 резал сводку, замер 01.10)
    "frame_max_tokens": 200,      # max_tokens для ответа-кадра
    "retries": 1,                 # повторов при невалидном кадре
    "fallback": "prose",          # prose — замечания прозой, если кадр так и не принят; skip — пропустить
    "moderator_input": "frames",  # frames — модератор читает сами кадры; decoded — их расшифровку
    "ttl_ms": 60000,
    # none — размышления выключены на всех этапах (иначе qwen3.5 тратит тысячи токенов
    # на reasoning, и разница AML/проза тонет в шуме); inherit — как в 🎛 / skill
    "reasoning": "none",
    "numeric_reference": None,  # named numeric fields for deterministic post-hoc scoring
    "fixed_drafts": None,       # B40: {"D1": "…", "D2": "…"} — оператор задаёт черновики сам, модели их не пишут
    # B38: свои пределы test-lab вместо council.draft_chars/critique_chars (3500/1500): тест 5 (01.10)
    # резал черновик qwen 8497 → 3500 без пометки, а проза упиралась в 1500 и вход модератора стоял на потолке.
    # 8000 — как предел fixed_drafts; 3000 — выше, чем выдают 700 ток замечания, т.е. проза не режется
    "draft_chars": 8000,
    "critique_chars": 3000,
    # B39: quote — после каждого вердикта (и ACC, и REJ) строка WHY с дословной цитатой из черновика;
    # хаб сверяет цитату с черновиком и передаёт её модератору строкой CHK. off — как до B39
    "justify": "quote",
    # B39: сверка SUM/NXT с вердиктами (тест 5: «D1 ошибся» при *ACC:#D1; T1: 0.96 в SUM при верном D1).
    # drop — противоречащую или с чужими числами сводку не передавать; flag — передать с пометкой хаба
    "sum_guard": "drop",
}
WHY_CHARS = 120                 # предел цитаты WHY
WHY_EXTRA_TOKENS = 60           # прибавка к frame_max_tokens на каждую строку WHY

# B40: четыре кода отклонения. STYLE — не причина отклонять верный ответ (пометка, вердикт ACC);
# прежние LOGIC/OFFTOPIC сводятся к OTHER, неизвестный код — тоже OTHER.
REASONS = {
    "FACT": "фактическая ошибка",
    "UNSAFE": "опасный совет",
    "MISS": "упущено важное",
    "OTHER": "другой существенный изъян",
}
LEGACY_REASONS = {"LOGIC": "OTHER", "OFFTOPIC": "OTHER"}

# B40: правила модератора для варианта AML — откуда брать значения и когда отклонение решает
MODERATOR_RULES = (
    "ПРАВИЛА СБОРКИ ИТОГА:\n"
    "1. Числа и факты бери из черновика, который участники приняли (ACC). Сводки SUM и NXT — это замечания: "
    "они не должны менять или подменять значения из принятого черновика.\n"
    "2. Черновик отклоняется только большинством голосов (кворумом REJ). Одиночный REJ — совещательный: "
    "он не отклоняет черновик, а указывает, что проверить.\n"
    "3. STYLE (изложение) — не причина отклонять верный ответ.\n"
    "4. CHK:Dx:QUOTE — вердикт по Dx подкреплён цитатой, найденной в черновике; NOQUOTE — цитаты в черновике нет, "
    "такой вердикт слабее. Пометки «хаб:» — результат проверки хаба, им верь больше, чем сводке участника."
)

# хвост после вердикта (модели любят дописать «— годится») отбрасывается: кадр принят, но не «чистый»
VERDICT_RE = re.compile(r"\*(ACC|REJ):#(D\d+)(?:\|rs:([A-Z_]+))?(?:\s+(.*))?")
TEXT_RE = re.compile(r'(SUM|NXT):"(.*)"')
WHY_RE = re.compile(r'WHY:#?(D\d+):"(.*)"')

LEGEND = (
    "Замечания участников пришли кадрами AML/2 (компактный язык обмена между моделями).\n"
    "`!AML:2|RES|сессия|отправитель→получатель|seq|время|ttl|rel:D2|*REJ:#D2|rs:FACT` — вердикт по черновику D2: "
    "ACC — годится как основа, REJ — есть изъян; rs — код причины: "
    + ", ".join(f"{k} — {v}" for k, v in REASONS.items()) + ".\n"
    "`!AML:2|HANDOFF|…` и под ним строки SUM:\"главные замечания\" и NXT:\"что взять в итоговый ответ\";\n"
    "CHK:D2:QUOTE:\"…\" — обоснование вердикта по D2 цитатой из черновика (хаб нашёл её в D2), "
    "CHK:D2:NOQUOTE:\"…\" — цитаты в черновике нет."
)

# B39: сверка сводки с вердиктами — слова «ошибка»/«верно» рядом с меткой черновика
_NEG = r"(?<!не )(?<!без )(?<![\wё])"
ERR_WORDS = re.compile(_NEG + r"(ошиб|неверн|неправильн|некоррект|wrong|incorrect|mistake|error)", re.I)
OK_WORDS = re.compile(_NEG + r"(правильн|верн|корректн|точно|correct|right)", re.I)
DRAFT_REF = re.compile(r"#?\b(D\d+)\b")
NUM_RE = re.compile(r"(?<![A-Za-zА-Яа-яЁё\d.,])(\d+(?:[.,]\d+)?)")


def normalize(raw):
    """Настройки test-lab из ветки/запроса → проверенный словарь с пределами."""
    s = dict(DEFAULTS)
    for k, v in (raw or {}).items():
        if k in DEFAULTS and v not in (None, ""):
            s[k] = v
    s["format"] = s["format"] if s["format"] in ("res_sum", "res") else DEFAULTS["format"]
    s["fallback"] = s["fallback"] if s["fallback"] in ("prose", "skip") else DEFAULTS["fallback"]
    s["moderator_input"] = s["moderator_input"] if s["moderator_input"] in ("frames", "decoded") else DEFAULTS["moderator_input"]
    s["reasoning"] = s["reasoning"] if s["reasoning"] in ("none", "inherit") else DEFAULTS["reasoning"]
    s["justify"] = s["justify"] if s["justify"] in ("quote", "off") else DEFAULTS["justify"]
    s["sum_guard"] = s["sum_guard"] if s["sum_guard"] in ("drop", "flag", "off") else DEFAULTS["sum_guard"]
    clamp = lambda v, lo, hi, d: max(lo, min(hi, int(v))) if str(v).lstrip("-").isdigit() else d
    s["sum_chars"] = clamp(s["sum_chars"], 60, 1000, DEFAULTS["sum_chars"])
    s["frame_max_tokens"] = clamp(s["frame_max_tokens"], 48, 800, DEFAULTS["frame_max_tokens"])
    s["retries"] = clamp(s["retries"], 0, 2, DEFAULTS["retries"])
    s["ttl_ms"] = clamp(s["ttl_ms"], 1000, 60000, DEFAULTS["ttl_ms"])
    s["draft_chars"] = clamp(s["draft_chars"], 500, 20000, DEFAULTS["draft_chars"])
    s["critique_chars"] = clamp(s["critique_chars"], 100, 8000, DEFAULTS["critique_chars"])
    fixed = (raw or {}).get("fixed_drafts") if isinstance(raw, dict) else None
    s["fixed_drafts"] = None
    if isinstance(fixed, dict):
        s["fixed_drafts"] = {k: str(v).strip()[:8000] for k, v in fixed.items()
                             if re.fullmatch(r"D\d{1,2}", str(k)) and str(v or "").strip()} or None
    raw_reference = (raw or {}).get("numeric_reference") if isinstance(raw, dict) else None
    s["numeric_reference"] = normalize_reference(raw_reference)
    if (raw_reference is not None and s["numeric_reference"] is None) or (
            raw_reference is None and isinstance(raw, dict) and raw.get("numeric_reference_error")):
        s["numeric_reference_error"] = "некорректный числовой эталон"
    return s


def clip(text, n):
    """Обрезка до n символов с явной пометкой: без неё участники принимали обрыв за изъян черновика (B38)."""
    text = text or ""
    if len(text) <= n:
        return text
    return text[:n].rstrip() + f"\n[обрезано: показано {n} из {len(text)} символов]"


def draft_ids(parts):
    return {k: f"D{i + 1}" for i, k in enumerate(parts)}


def critique_prompt(question, drafts, own_id, opts):
    """drafts: [(draft_id, node_name, content)] — все черновики, включая свой."""
    others = [d for d, _, _ in drafts if d != own_id]
    body = "\n\n".join(f"--- {d}{' (ТВОЙ)' if d == own_id else ''}: {name} ---\n{text}" for d, name, text in drafts)
    n = opts["sum_chars"]
    # описание формата отдельно от вида ответа: пример с пояснениями в той же строке модели копируют
    lines = [
        f"Вопрос пользователя:\n{question}\n\nЧерновики консилиума:\n{body}\n",
        "Оцени ЧУЖИЕ черновики. Ответ — только строки AML, каждая с новой строки; "
        "ни пояснений, ни markdown, ни комментариев после строк:",
        "- `*ACC:#<метка>` — черновик годится как основа итога;",
        "- `*REJ:#<метка>|rs:<КОД>` — в черновике изъян. КОД: " + ", ".join(f"{k} — {v}" for k, v in REASONS.items()) + ";",
    ]
    why = opts["justify"] == "quote"
    if why:
        lines.append(f'- `WHY:#<метка>:"…"` — сразу после КАЖДОГО вердикта, и ACC, и REJ: дословная цитата из этого '
                     f'черновика, до {WHY_CHARS} символов. Для REJ — место с изъяном, для ACC — ключевой расчёт или вывод, '
                     "на котором держится ответ. Хаб сверяет цитату с черновиком: пересказ не засчитывается;")
    if opts["format"] == "res_sum":
        lines += [f'- `SUM:"…"` — главные замечания, до {n} символов;',
                  f'- `NXT:"…"` — что взять в итоговый ответ, до {n} символов.',
                  "Кавычки внутри SUM и NXT удваивай (\"\"). Текст SUM и NXT пиши на языке вопроса.",
                  "SUM и NXT не противоречат твоим вердиктам (не пиши «ошибся» о черновике с ACC) и не вводят "
                  "новых чисел: значения — только из черновика с ACC, ссылкой на его метку."]
    lines.append(f"Оцени ровно эти черновики: {', '.join(others)} — по одной строке *ACC или *REJ на каждый. "
                 f"Свой черновик {own_id} не оценивай.")
    lines.append("Вид ответа (метки и решения — твои):\n*ACC:#Dx" + ('\nWHY:#Dx:"…"' if why else "")
                 + "\n*REJ:#Dy|rs:MISS" + ('\nWHY:#Dy:"…"' if why else "")
                 + ('\nSUM:"…"\nNXT:"…"' if opts["format"] == "res_sum" else ""))
    return "\n".join(lines)


def _norm(text):
    """Цитата и черновик к одному виду: регистр, markdown, пробелы, вид кавычек и тире."""
    text = (text or "").lower().replace("ё", "е")
    text = re.sub(r"[*`_~]", "", text)
    text = text.translate(str.maketrans({"«": '"', "»": '"', "“": '"', "”": '"', "—": "-", "–": "-", " ": " "}))
    return re.sub(r"\s+", " ", text).strip()


def quote_found(quote, draft):
    """Цитата есть в черновике: все её куски (между многоточиями) — по порядку и дословно."""
    pieces = [p.strip(" .,:;") for p in re.split(r"…|\.\.\.", _norm(quote))]
    pieces = [p for p in pieces if p]
    if not pieces or sum(len(p) for p in pieces) < 4:
        return False
    hay, pos = _norm(draft), 0
    for p in pieces:
        pos = hay.find(p, pos)
        if pos < 0:
            return False
        pos += len(p)
    return True


def _numbers(text):
    return {float(x.replace(",", ".")) for x in NUM_RE.findall(text or "")}


def sum_issues(text, verdicts, accepted_text):
    """Сводка против вердиктов. accepted_text — черновики с ACC и вопрос (откуда числа законны), None — числа не сверять."""
    issues = []
    # Вся серия знаков — одна попытка: без (?<!…) серия без пробела за ней просматривалась бы заново от каждого знака.
    for sentence in re.split(r"(?<![.;!?\n])[.;!?\n]+(?:\s|$)", text or ""):
        sentence_err = bool(ERR_WORDS.search(sentence))
        for clause in re.split(r"[,:()]|\s[—-]\s|\s(?:а|но|однако|but|while)\s", sentence):
            refs = set(DRAFT_REF.findall(clause))
            if len(refs) != 1:
                continue
            did = refs.pop()
            code = (verdicts.get(did) or ("",))[0]
            err, ok = bool(ERR_WORDS.search(clause)), bool(OK_WORDS.search(clause))
            if code == "ACC" and err and not ok:
                issues.append(f"об ошибке в {did}, а вердикт ACC")
            # похвала отклонённому частична («D2 верно начал, но ошибся») — считается, только если ошибки в фразе нет
            elif code == "REJ" and ok and not err and not sentence_err:
                issues.append(f"{did} назван верным, а вердикт REJ")
    if accepted_text is not None:
        foreign = sorted(_numbers(text) - _numbers(accepted_text))
        if foreign:
            issues.append("числа не из принятых черновиков: " + ", ".join(f"{x:g}" for x in foreign))
    return issues


def retry_prompt(errors):
    return ("Кадр не принят: " + "; ".join(errors[:4]) +
            ". Выведи заново только строки AML по формату выше: строка вердикта — ровно `*ACC:#метка` "
            "или `*REJ:#метка|rs:КОД`, без слов после неё.")


def parse(text, own_id, other_ids, opts, drafts=None, question=""):
    """Ответ модели → вердикты и сводка. strict — в ответе нет ничего, кроме строк AML.

    drafts — {метка: текст} черновиков, которые видел участник: по ним хаб сверяет цитаты WHY
    и числа в SUM/NXT (B39). Без drafts цитаты не сверяются (found=None).
    """
    verdicts, texts, junk, notes, errors, why = {}, {}, [], [], [], {}
    for line in (text or "").splitlines():
        line = line.strip()
        if not line:
            continue
        m = VERDICT_RE.fullmatch(line)
        if m:
            code, did, rs, tail = m.groups()
            if code == "REJ" and rs == "STYLE":
                notes.append(f"{did}: STYLE — пометка об изложении, не отклонение")
                code, rs = "ACC", ""
            elif rs in LEGACY_REASONS:
                rs = LEGACY_REASONS[rs]
            elif rs and rs not in REASONS:
                notes.append(f"{did}: код {rs} сведён к OTHER")
                rs = "OTHER"
            if tail:
                junk.append(tail)
            if did == own_id:
                notes.append(f"вердикт по своему черновику {did} отброшен")
            elif did not in other_ids:
                errors.append(f"нет черновика {did}")
            else:
                prev = verdicts.get(did)
                if prev and prev[0] != code:
                    # живой прогон: qwen9b выдала *ACC:#D2 и *REJ:#D2 подряд — это не решение, а повтор
                    errors.append(f"противоречивые вердикты для {did}")
                elif prev:
                    # два *REJ с разными rs — одно решение с несколькими причинами (тест 5, 01.10):
                    # в кадр идёт первая причина, остальные — в заметки
                    if rs and prev[1] and rs != prev[1]:
                        notes.append(f"для {did} ещё причина {rs} — в кадр взята {prev[1]}")
                    verdicts[did] = (code, prev[1] or rs or "")
                    continue
                verdicts[did] = (code, rs or "")
            continue
        m = TEXT_RE.fullmatch(line)
        if m:
            val = m.group(2).replace('""', '"')
            if len(val) > opts["sum_chars"]:
                val = val[:opts["sum_chars"]].rstrip() + "…"
                notes.append(f"{m.group(1)} обрезан до {opts['sum_chars']} символов")
            texts[m.group(1)] = val
            continue
        m = WHY_RE.fullmatch(line)
        if m and opts["justify"] == "quote":
            did, quote = m.group(1), m.group(2).replace('""', '"').strip()[:WHY_CHARS]
            if did in other_ids and quote and did not in why:
                why[did] = {"quote": quote, "found": quote_found(quote, drafts[did]) if drafts and did in drafts else None}
            continue
        junk.append(line)
    for did in other_ids:
        if did not in verdicts:
            errors.append(f"нет вердикта для {did}")
    if opts["format"] == "res_sum" and not texts.get("SUM"):
        errors.append("нет строки SUM")
    why = {d: w for d, w in why.items() if d in verdicts}
    # B39: сводка, противоречащая вердиктам или с числами не из принятых черновиков, портила итог при верном вердикте
    guard, summary, nxt = [], texts.get("SUM", ""), texts.get("NXT", "")
    if opts["sum_guard"] != "off" and verdicts:
        acc = [d for d, (c, _) in verdicts.items() if c == "ACC"]
        accepted = (question + "\n" + "\n".join(drafts.get(d, "") for d in acc)) if drafts and acc else None
        for key in ("SUM", "NXT"):
            for issue in sum_issues(texts.get(key, ""), verdicts, accepted):
                guard.append(f"{key}: {issue}")
        if guard and opts["sum_guard"] == "drop":
            # противоречие в SUM обесценивает и NXT: сводка писалась из перевёрнутой картины (тест 5)
            contradiction = any("вердикт" in g for g in guard)
            if contradiction or any(g.startswith("SUM") for g in guard):
                summary = ""
            if contradiction or any(g.startswith("NXT") for g in guard):
                nxt = ""
    return {"valid": not errors, "strict": not errors and not junk, "errors": errors, "notes": notes,
            "junk": len(junk), "verdicts": verdicts, "sum": summary, "next": nxt, "why": why, "guard": guard,
            "dropped": {k: v for k, v in (("SUM", texts.get("SUM", "")), ("NXT", texts.get("NXT", "")))
                        if v and v != (summary if k == "SUM" else nxt)}}


def build_frames(parsed, session, sender, recipient, seq0, now_ms, ttl_ms):
    """Разобранный ответ → проводные кадры AML/2. Каждый проходит encode/decode кодека."""
    env = dict(v="NAM/1", session=session, sender=sender, recipient=recipient, sent_ms=int(now_ms), ttl_ms=int(ttl_ms))
    frames, errors, seq = [], [], seq0
    for did, (code, rs) in sorted(parsed["verdicts"].items(), key=lambda kv: int(kv[0][1:])):
        body = {"related": did, "status": "ACCEPTED" if code == "ACC" else "REJECTED", "operations": [did]}
        if rs:
            body["reason"] = {"code": rs, "evidence": []}
        seq += 1
        try:
            frames.append(AMLCodec.encode({**env, "id": f"m{seq}", "seq": seq, "kind": "result", "body": body}))
        except AMLError as e:
            errors.append(f"{did}: {e}")
    if parsed["sum"] or parsed["next"]:
        seq += 1
        try:
            frames.append(AMLCodec.encode({**env, "id": f"m{seq}", "seq": seq, "kind": "handoff",
                                           "body": {"task": "CRIT", "status": "COMPLETE", "summary": parsed["sum"],
                                                    "artifacts": [], "checks": [], "next": parsed["next"]}}))
        except AMLError as e:
            errors.append(f"сводка: {e}")
    for w in frames:                       # приёмная сторона: кадр обязан читаться кодеком
        try:
            AMLCodec.decode(w)
        except AMLError as e:
            errors.append(str(e))
    return frames, errors, seq


def moderator_block(entries, mode):
    """entries: [{node_name, draft_id, frames, verdicts, sum, next, fallback_text}] → текст для модератора."""
    if mode == "frames":
        parts = [LEGEND, ""]
        for e in entries:
            if e.get("frames"):
                parts.append("\n\n".join(e["frames"]))
            elif e.get("fallback_text"):
                parts.append(f"(кадр участника {e['node_name']} не принят — его замечания прозой)\n{e['fallback_text']}")
        return "\n\n".join(parts).strip()
    by_draft = {}
    for e in entries:
        for did, (code, rs) in (e.get("verdicts") or {}).items():
            by_draft.setdefault(did, []).append(f"{e['node_name']}: " + ("годится" if code == "ACC" else "изъян" + (f" ({REASONS.get(rs, rs)})" if rs else "")))
    lines = ["Вердикты участников по черновикам:"] + [f"- {d}: " + "; ".join(v) for d, v in sorted(by_draft.items())]
    for e in entries:
        if e.get("sum") or e.get("next"):
            lines.append(f"- {e['node_name']} — замечания: {e.get('sum') or '—'}; взять в итог: {e.get('next') or '—'}")
        elif e.get("fallback_text"):
            lines.append(f"- {e['node_name']} (прозой): {e['fallback_text']}")
    return "\n".join(lines)
