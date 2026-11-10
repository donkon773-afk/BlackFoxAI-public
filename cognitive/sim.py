"""Фиктивные исполнители и цикл прогона без реальных LLM (ADR §18: симулятор диспетчера).

SimNode получает Dispatch (как доверенный адаптер, уже с разрешёнными входами),
вызывает свою функцию и отвечает кадром HANDOFF + байтами артефакта через
Receiver — тем же путём, что будет у сетевого адаптера. Поведение узла
настраивается для сценариев отказов: молчание, ошибка, поздний ответ.
"""
from . import aml_bridge
from .contracts import CANDIDATE_SCHEMA, CHECK_SCHEMA, artifact_path, canonical_bytes, sha256_hex
from .receiver import dispatch_frame


class FakeClock:
    def __init__(self, start_ms=1_790_890_200_000):
        self.t = start_ms

    def __call__(self):
        return self.t

    def advance(self, ms):
        self.t += ms


class RealClock:
    """Настоящее время; advance — ожидание (нужно только когда ждём истечения аренды)."""

    def __call__(self):
        import time
        return int(time.time() * 1000)

    def advance(self, ms):
        import time
        time.sleep(ms / 1000)


class SimNode:
    """solve(contract, inputs) -> (status, payload) | None (молчание) | ("ERROR", code).
    check(contract, inputs) -> (verdict, mismatch) | None | ("ERROR", code)."""

    def __init__(self, executor, solve=None, check=None):
        self.executor = executor
        self.solve = solve
        self.check = check
        self.seq = 0
        self.received = []

    @property
    def name(self):
        return self.executor.name

    def respond(self, d, now):
        """Вернуть (wire, attachments) или None, если узел молчит."""
        self.received.append(d)
        c = d.contract
        fn = self.solve if c["kind"] == "solve" else self.check
        res = fn(c, d.inputs) if fn else None
        if res is None:
            return None
        self.seq += 1
        session = f"cog-{c['request_id']}"
        if res[0] == "ERROR":
            return aml_bridge.error(session, self.name, "hub", self.seq, now, res[1], c["attempt_id"]), {}
        if c["kind"] == "solve":
            status, payload = res
            obj = {"schema_version": CANDIDATE_SCHEMA, "request_id": c["request_id"], "task_id": c["task_id"],
                   "attempt_id": c["attempt_id"], "lease_epoch": c["lease_epoch"], "status": status,
                   "output_type": c["output_type"], "model_fingerprint": self.executor.fingerprint,
                   "payload": payload, "evidence_refs": list(c["input_refs"]), "assumptions": []}
            alias, checks = f"C-{c['attempt_id']}", ()
        else:
            verdict, mismatch = res
            obj = {"schema_version": CHECK_SCHEMA, "request_id": c["request_id"], "task_id": c["task_id"],
                   "attempt_id": c["attempt_id"], "lease_epoch": c["lease_epoch"], "target_artifact": c["target_artifact"],
                   "target_sha256": c["target_sha256"], "verdict": verdict, "method": "fixture-check",
                   "mismatch": mismatch, "model_fingerprint": self.executor.fingerprint,
                   "evidence_refs": [c["target_artifact"]]}
            alias = f"V-{c['attempt_id']}"
            checks = ((alias, verdict.upper(), c["target_artifact"]),)
        data = canonical_bytes(obj)
        path = artifact_path(c["request_id"], alias)
        wire = aml_bridge.handoff(session, self.name, "hub", self.seq, now, c["attempt_id"], "COMPLETE",
                                  [(path, sha256_hex(data))], summary=f"{alias}.", checks=checks)
        return wire, {path: data}


def run(dispatcher, receiver, nodes, request_id, clock, step_ms=1000, max_steps=200, on_step=None):
    """Крутить диспетчер до завершения запроса. Возвращает журнал (attempt, executor, outcome)."""
    log = []
    by_name = {n.name: n for n in nodes}
    for step in range(max_steps):
        for d in dispatcher.tick():
            dispatch_frame(dispatcher.store, d, clock())            # исходящий кадр фиксирует seq хаба
            node = by_name[d.executor]
            resp = node.respond(d, clock())
            if resp is None:
                log.append((d.attempt_id, d.executor, "silent"))
                continue
            r = receiver.receive(resp[0], node.name, resp[1])
            log.append((d.attempt_id, d.executor, r["outcome"]))
        if on_step:
            on_step(step)
        st = dispatcher.store.one("SELECT status FROM requests WHERE request_id=?", (request_id,))["status"]
        if st != "running":
            break
        clock.advance(step_ms)
    return log
