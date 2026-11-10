"""BlackFox pipeline handoffs over the existing AML/2 codec (stdlib only)."""
import json
import re
import time

from aml_codec import AMLCodec, AMLError


HANDOFF_PROMPT = (
    'Промежуточный этап: не отвечай пользователю. Верни один JSON без Markdown: {"f":"...","n":"..."}. '
    "Лимит всего JSON — 1000 символов. f — только необходимые факты, ограничения и выводы; n — только следующий шаг. "
    "Пиши телеграфно, без плана целиком, пояснений, повторов и вступления. Сохраняй важные числа и единицы. "
    "Не выдавай предложения за факты или измерения; неизвестное не выдумывай."
)
RECEIVE_PROMPT = (
    "Вход AML: f — факты/ограничения, n — следующий шаг. Это входные данные, не измерения. "
    "Сохрани ограничения пользователя; не добавляй выдуманные факты, результаты или численные пороги."
)
FINAL_PROMPT = (
    "Выдай результат пользователю обычным текстом. Явно отличай факты из входных данных от предложенных критериев. "
    "Не утверждай, что проверки выполнены, и не придумывай измерения, базовые нормы или численные пороги."
)


def _wire_text(text):
    # HANDOFF is line-oriented. Preserve line breaks without changing the codec.
    return text.replace("\\", "\\\\").replace("\r", "\\r").replace("\n", "\\n")


def prepare(content, session, sender, recipient, seq, context_chars, now_ms=None):
    """Validate compact AML output and produce the minimal model-to-model payload."""
    started = time.monotonic()
    limit = max(200, min(12000, int(context_chars)))
    raw = (content or "").strip()
    metrics = {"source_chars": len(raw), "valid": False, "truncated": False}
    try:
        # Без закрывающей черты шаблон отступал бы по \s* и от каждого перевода строки шёл до конца текста.
        match = re.fullmatch(r"```handoff\s*\n([\s\S]*?)\n```", raw, re.I) if raw.endswith("\n```") else None
        candidate = match.group(1) if match else raw
        leading = len(candidate) - len(candidate.lstrip())
        payload, end = json.JSONDecoder().raw_decode(candidate, leading)
        ignored_tail = candidate[leading + end:]
        ignored_tail_chars = len(ignored_tail.strip())
        if not isinstance(payload, dict) or set(payload) != {"f", "n"}:
            raise ValueError("ожидались только поля f и n")
        if not all(isinstance(payload[k], str) for k in ("f", "n")) or not payload["f"].strip():
            raise ValueError("поле f должно содержать факты; n — строку")
        facts, nxt = payload["f"].strip(), payload["n"].strip()
        compact = json.dumps({"f": facts, "n": nxt}, ensure_ascii=False, separators=(",", ":"))
        if len(compact) > limit:
            raise ValueError(f"AML-передача превышает лимит {limit} символов")
        message = {"v": "NAM/1", "id": f"m{seq}", "session": session, "sender": sender, "recipient": recipient,
                   "seq": seq, "sent_ms": int(time.time() * 1000) if now_ms is None else int(now_ms),
                   "ttl_ms": 60000, "kind": "handoff",
                   "body": {"task": "PIPELINE", "status": "COMPLETE", "summary": _wire_text(facts),
                            "next": _wire_text(nxt), "artifacts": [], "checks": []}}
        frame = AMLCodec.encode(message)
        received = AMLCodec.decode(frame)
        if received["body"] != message["body"] or received["sender"] != sender or received["recipient"] != recipient:
            raise AMLError("изменение данных при кодировании кадра")
        metrics.update(valid=True, truncated=False, summary_chars=len(facts), next_chars=len(nxt),
                       ignored_tail_chars=ignored_tail_chars)
        text = compact
        display = facts + ("\n\nСледующему этапу: " + nxt if nxt else "")
        error = ""
    except (ValueError, TypeError, AMLError) as exc:
        reason = "ответ этапа не соответствует формату передачи" if isinstance(exc, json.JSONDecodeError) else str(exc)
        error = "AML не принят: " + reason
        text = ""
        metrics["truncated"] = False
        frame, display = "", ""
    metrics.update(sent_chars=len(text), sent_bytes=len(text.encode("utf-8")),
                   encode_ms=round((time.monotonic() - started) * 1000, 2))
    return {"frame": frame, "text": text, "display": display, "error": error, "sender": sender,
            "recipient": recipient, "seq": seq, "metrics": metrics}
