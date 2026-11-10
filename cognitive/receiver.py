"""Долговечный приём сообщений функциональной сети (ADR §21.6).

Порядок: размер → строгий синтаксис и профиль → аутентифицированный источник и
адресат → срок → сессия → ключ доставки (session, sender, recipient, seq) с хэшем
содержимого → ссылки и артефакт → attempt/epoch → транзакционная запись события
и перехода. Отклонённое сообщение не меняет состояние и не занимает seq.
Подтверждение приёма — структурированный ответ с ключом и хэшем, не AML ACK.
"""
from aml_codec import AMLError

from . import aml_bridge
from .contracts import (CANDIDATE_SCHEMA, CHECK_SCHEMA, ContractError, artifact_path, parse_artifact, sha256_hex)
from .scheduler import Rejected

HUB = "hub"
MAX_FRAME_BYTES = 65536
MAX_FUTURE_SKEW_MS = 5000


class Receiver:
    def __init__(self, store, dispatcher, hub_name=HUB, max_frame_bytes=MAX_FRAME_BYTES,
                 max_future_skew_ms=MAX_FUTURE_SKEW_MS):
        self.store = store
        self.dispatcher = dispatcher
        self.hub = hub_name
        self.max_frame_bytes = max_frame_bytes
        self.skew = max_future_skew_ms

    def receive(self, wire, authenticated_sender, attachments=None):
        """wire — текст кадра; authenticated_sender — имя исполнителя из защищённого канала
        (HMAC/mTLS); attachments — {logical_path: bytes} для ART."""
        now = self.dispatcher.clock()
        try:
            return self._receive(wire, authenticated_sender, attachments or {}, now)
        except Rejected as r:
            with self.store.tx():
                self.store.log(None, now, "frame_rejected", code=r.code, sender=str(authenticated_sender)[:64])
            return {"ok": False, "outcome": r.code}

    def _receive(self, wire, sender, attachments, now):
        if not isinstance(wire, str) or len(wire.encode("utf-8")) > self.max_frame_bytes:
            raise Rejected("too_large")
        try:
            msg = aml_bridge.parse_strict(wire)
        except (AMLError, ContractError, KeyError, ValueError):
            raise Rejected("malformed")
        if msg["sender"] != sender:
            raise Rejected("sender_not_authenticated")
        if msg["recipient"] != self.hub:
            raise Rejected("wrong_recipient")
        if now > msg["sent_ms"] + msg["ttl_ms"]:
            raise Rejected("expired")
        if msg["sent_ms"] > now + self.skew:
            raise Rejected("from_future")
        req = self.store.one("SELECT request_id FROM requests WHERE session=?", (msg["session"],))
        if not req:
            raise Rejected("unknown_session")
        rid = req["request_id"]
        canonical = aml_bridge.normalize_wire(wire)
        wire_sha = sha256_hex(canonical.encode("utf-8"))
        key = (msg["session"], msg["sender"], msg["recipient"], msg["seq"])
        with self.store.tx() as c:
            seen = self.store.one("SELECT wire_sha256, outcome FROM inbox WHERE session=? AND sender=? AND recipient=?"
                                  " AND seq=?", key)
            if seen:
                if seen["wire_sha256"] != wire_sha:
                    raise Rejected("seq_conflict")
                return {"ok": True, "outcome": "duplicate", "key": list(key), "wire_sha256": wire_sha}
            outcome = self._apply(rid, msg, attachments, now)
            c.execute("INSERT INTO inbox (session, sender, recipient, seq, wire_sha256, received_ms, outcome)"
                      " VALUES (?, ?, ?, ?, ?, ?, ?)", (*key, wire_sha, now, outcome))
            self.store.log(rid, now, "frame_applied", kind=msg["kind"], sender=msg["sender"], seq=msg["seq"],
                           outcome=outcome)
            self.dispatcher._maybe_finish(rid, now)
        return {"ok": True, "outcome": outcome, "key": list(key), "wire_sha256": wire_sha}

    def _apply(self, rid, msg, attachments, now):
        body, kind, sender = msg["body"], msg["kind"], msg["sender"]
        if kind == "error":
            return self.dispatcher.on_failure(rid, body["related"], sender, body["code"], now)
        if kind == "result":
            if body["status"] == "FAILED":
                return self.dispatcher.on_failure(rid, body["related"], sender, "RES_FAIL", now)
            # RES ACC/REJ — краткая проекция; приёмку решает только CheckResult и политика (§21.3)
            self.store.log(rid, now, "advisory_verdict", related=body["related"], status=body["status"], sender=sender)
            return "advisory"
        if body["status"] != "COMPLETE":
            raise Rejected("unexpected_handoff_status")
        attempt_id = body["task"]
        att = self.store.one("SELECT kind FROM attempts WHERE request_id=? AND attempt_id=?", (rid, attempt_id))
        if not att:
            raise Rejected("unknown_attempt")
        alias = ("C-" if att["kind"] == "solve" else "V-") + attempt_id
        path = artifact_path(rid, alias)
        if len(body["artifacts"]) != 1 or body["artifacts"][0]["path"] != path:
            raise Rejected("unexpected_artifact_path")
        art = body["artifacts"][0]
        data = attachments.get(path)
        if not isinstance(data, (bytes, bytearray)):
            raise Rejected("artifact_missing")
        if sha256_hex(bytes(data)) != art["sha256"]:
            raise Rejected("sha256_mismatch")
        schema = CANDIDATE_SCHEMA if att["kind"] == "solve" else CHECK_SCHEMA
        try:
            obj = parse_artifact(bytes(data), schema)
        except ContractError:
            raise Rejected("invalid_artifact")
        if obj["attempt_id"] != attempt_id:
            raise Rejected("contract_mismatch")
        if att["kind"] == "check":
            for chk in body["checks"]:             # CHK — только проекция CheckResult; расхождение — отказ
                if chk["name"] != alias or chk["result"] != obj["verdict"].upper():
                    raise Rejected("chk_projection_mismatch")
        elif body["checks"]:
            raise Rejected("unexpected_chk")
        try:
            self.store.write_artifact_file(path, bytes(data))
            self.store.register_artifact(rid, alias, path, bytes(data), schema, now, obj["task_id"], attempt_id,
                                         obj["model_fingerprint"])
        except ContractError:
            raise Rejected("artifact_conflict")
        if att["kind"] == "solve":
            return self.dispatcher.on_candidate(rid, attempt_id, sender, obj, alias, now)
        return self.dispatcher.on_check(rid, attempt_id, sender, obj, alias, now)


def dispatch_frame(store, dispatch, now, hub_name=HUB, ttl_ms=aml_bridge.DEFAULT_TTL_MS):
    """Исходящий HANDOFF IN_PROGRESS с контрактом TaskDispatch. seq хаба долговечен."""
    with store.tx() as c:
        c.execute("UPDATE requests SET out_seq = out_seq + 1 WHERE request_id=?", (dispatch.request_id,))
        row = store.one("SELECT session, out_seq FROM requests WHERE request_id=?", (dispatch.request_id,))
    return aml_bridge.handoff(row["session"], hub_name, dispatch.executor, row["out_seq"], now, dispatch.attempt_id,
                              "IN_PROGRESS", [(dispatch.contract_path, dispatch.contract_sha256)],
                              summary=f"Контракт {dispatch.contract['task_id']}.", ttl_ms=ttl_ms)
