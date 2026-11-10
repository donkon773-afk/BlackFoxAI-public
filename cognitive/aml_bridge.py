"""Профиль AML-Cognitive/1 поверх существующего кодека AML/2 (ADR §21.3, §21.8).

Используются только существующие виды кадров: HANDOFF (назначение и публикация
артефакта), RES (краткий вердикт или FAIL), ERR. TASK/ACK/HEARTBEAT/CANCEL не
изображаются кадрами. aml_codec.py не меняется.

Строгий разбор: кадр принимается, только если повторное кодирование
декодированного сообщения даёт тот же текст. Лишние строки, которые
лабораторный разбор пропустил бы как non-strict, здесь — отказ.
"""
import re

from aml_codec import AMLCodec, AMLError

from .contracts import ContractError, check_id, check_logical_path, check_sha

HANDOFF_STATUSES = ("IN_PROGRESS", "COMPLETE")
RES_STATUSES = ("ACCEPTED", "REJECTED", "FAILED", "EXECUTED")
CHK_RESULTS = ("PASS", "FAIL", "UNKNOWN")
CODE_RE = re.compile(r"^[A-Z][A-Z0-9_]{0,31}$")
MAX_TEXT = 500
MAX_ARTIFACTS = 4
DEFAULT_TTL_MS = 60_000


def _envelope(session, sender, recipient, seq, sent_ms, ttl_ms, kind, body):
    for v, n in ((session, "session"), (sender, "sender"), (recipient, "recipient")):
        check_id(v, n)
    return {"v": "NAM/1", "id": f"m{seq}", "session": session, "sender": sender, "recipient": recipient,
            "seq": int(seq), "sent_ms": int(sent_ms), "ttl_ms": int(ttl_ms), "kind": kind, "body": body}


def _one_line(text):
    text = " ".join(str(text or "").split())
    if len(text) > MAX_TEXT:
        raise ContractError("summary too long")
    return text


def handoff(session, sender, recipient, seq, sent_ms, task, status, artifacts, summary="", checks=(), next_step="",
            ttl_ms=DEFAULT_TTL_MS):
    """artifacts: [(logical_path, sha256)]; checks: [(name, PASS|FAIL|UNKNOWN, evidence)]."""
    if status not in HANDOFF_STATUSES:
        raise ContractError("bad handoff status")
    check_id(task, "task")
    body = {"task": task, "status": status,
            "artifacts": [{"path": check_logical_path(p), "sha256": check_sha(s)} for p, s in artifacts],
            "checks": [{"name": check_id(n, "check name"), "result": r, "evidence": _one_line(e)} for n, r, e in checks]}
    if summary:
        body["summary"] = _one_line(summary)
    if next_step:
        body["next"] = _one_line(next_step)
    return AMLCodec.encode(_envelope(session, sender, recipient, seq, sent_ms, ttl_ms, "handoff", body))


def verdict(session, sender, recipient, seq, sent_ms, related, status, operations=(), reason=None, evidence=(),
            ttl_ms=DEFAULT_TTL_MS):
    if status not in RES_STATUSES:
        raise ContractError("bad result status")
    body = {"related": check_id(related, "related"), "status": status,
            "operations": [check_id(o, "operation") for o in operations]}
    if reason:
        body["reason"] = {"code": reason, "evidence": [check_id(e, "evidence") for e in evidence]}
    return AMLCodec.encode(_envelope(session, sender, recipient, seq, sent_ms, ttl_ms, "result", body))


def error(session, sender, recipient, seq, sent_ms, code, related, ttl_ms=DEFAULT_TTL_MS):
    if not CODE_RE.fullmatch(code or ""):
        raise ContractError("bad error code")
    body = {"code": code, "related": check_id(related, "related")}
    return AMLCodec.encode(_envelope(session, sender, recipient, seq, sent_ms, ttl_ms, "error", body))


def normalize_wire(raw):
    return "\n".join(line.strip() for line in raw.splitlines() if line.strip())


def parse_strict(raw):
    """Декодировать кадр профиля AML-Cognitive/1 или бросить ContractError/AMLError."""
    if not isinstance(raw, str):
        raise ContractError("frame must be text")
    msg = AMLCodec.decode(raw)
    if AMLCodec.encode(msg) != normalize_wire(raw):
        raise ContractError("non-strict frame: re-encoding differs (extra or malformed lines)")
    if "schema" in msg:
        raise ContractError("payload schema s: is not part of AML-Cognitive/1")
    for k in ("session", "sender", "recipient"):
        check_id(msg[k], k)
    body = msg["body"]
    kind = msg["kind"]
    if kind == "handoff":
        if body["status"] not in HANDOFF_STATUSES:
            raise ContractError("bad handoff status")
        check_id(body["task"], "task")
        if not 1 <= len(body["artifacts"]) <= MAX_ARTIFACTS:
            raise ContractError("handoff needs 1..4 artifacts")
        for a in body["artifacts"]:
            check_logical_path(a["path"])
            check_sha(a["sha256"])
        for c in body["checks"]:
            check_id(c["name"], "check name")
            if c["result"] not in CHK_RESULTS:
                raise ContractError("bad CHK result")
        if len(body["summary"]) > MAX_TEXT or len(body["next"]) > MAX_TEXT:
            raise ContractError("text too long")
    elif kind == "result":
        check_id(body["related"], "related")
        if body["status"] not in RES_STATUSES:
            raise ContractError("bad result status")
    elif kind == "error":
        if not CODE_RE.fullmatch(body["code"]):
            raise ContractError("bad error code")
        check_id(body["related"], "related")
    else:
        raise ContractError(f"kind {kind} is not used in AML-Cognitive/1 control path")
    return msg


__all__ = ["handoff", "verdict", "error", "parse_strict", "normalize_wire", "AMLError", "DEFAULT_TTL_MS"]
