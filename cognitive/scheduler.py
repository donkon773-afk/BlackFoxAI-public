"""Программный диспетчер функциональной сети (ADR §8, §9, §13).

LLM предлагает кандидатов; программа владеет DAG, допусками, арендами,
бюджетом и переходами состояний. Состояния задачи:

    blocked → ready → leased → candidate → checking → accepted
    ветви: unknown, failed, cancelled (rejected → новая попытка или failed)

Только accepted разблокирует преемника. Поздний ответ старой попытки
сохраняется для диагностики, но не меняет состояние. Проверяющий обязан
отличаться от автора по отпечатку модели; если такого нет — unknown,
независимость не имитируется. Только stdlib.
"""
import json
import time
import uuid
from dataclasses import dataclass, field

from .contracts import (CANDIDATE_SCHEMA, CHECK_SCHEMA, MAX_INSTRUCTION_CHARS, NO_PERMISSIONS, POLICY_RE, TASK_SCHEMA,
                        ContractError, artifact_path, canonical_bytes, check_id, validate_task)

MAX_TASKS = 12           # §13: до 12 вычислительных задач на запрос
MAX_RETRIES = 2          # §13: до 2 новых попыток после первой
MAX_TASK_ID = 40         # attempt "<task>.a<n>" и alias "D-<attempt>" должны уложиться в 64 символа ID
DEFAULT_BUDGET_CALLS = 40
DEFAULT_REQUEST_TIMEOUT_MS = 10 * 60 * 1000
INPUT_SCHEMA = "cognitive-input/1"

FINAL = ("accepted", "unknown", "failed", "cancelled")
TRANSPORT_DOWN = ("UNREACHABLE",)   # адаптер сообщил: узел недоступен → не назначать до восстановления
ACTIVE = ("leased",)

PROGRAM_POLICIES = {}


def program_policy(name):
    """Регистрирует детерминированную проверку: fn(payload, inputs) -> pass | fail | unknown."""
    def deco(fn):
        PROGRAM_POLICIES[name] = fn
        return fn
    return deco


class Rejected(Exception):
    """Сообщение отклонено: состояние не меняется."""

    def __init__(self, code):
        super().__init__(code)
        self.code = code


@dataclass
class Executor:
    name: str                       # имя в маршруте AML, подтверждается транспортом
    fingerprint: str                # модель + квантование + версия промпта
    operations: frozenset           # допущенные операции; проверка: "check:<op>" или "check:*"
    resource_group: str             # общая GPU/машина: один активный запрос по умолчанию (§9)
    healthy: bool = True

    def __post_init__(self):
        check_id(self.name, "executor name")
        if self.name == "hub":
            raise ContractError("executor cannot be named hub")
        check_id(self.fingerprint, "fingerprint")
        check_id(self.resource_group, "resource_group")
        self.operations = frozenset(self.operations)

    def admits(self, kind, operation):
        if kind == "solve":
            return operation in self.operations
        return f"check:{operation}" in self.operations or "check:*" in self.operations


@dataclass
class Dispatch:
    request_id: str
    attempt_id: str
    executor: str
    contract: dict
    contract_alias: str
    contract_path: str
    contract_sha256: str
    inputs: dict = field(default_factory=dict)      # alias -> payload (адаптер разрешил ссылки)


def _now_ms():
    return int(time.time() * 1000)


def _toposort(tasks):
    deps = {t["task_id"]: list(t.get("depends_on") or []) for t in tasks}
    indeg = {k: len(v) for k, v in deps.items()}
    order = [k for k, n in indeg.items() if n == 0]
    i = 0
    while i < len(order):
        k = order[i]
        i += 1
        for other, d in deps.items():
            if k in d:
                indeg[other] -= 1
                if indeg[other] == 0:
                    order.append(other)
    if len(order) != len(tasks):
        raise ContractError("task graph has a cycle")
    return order


class Dispatcher:
    def __init__(self, store, clock=None, request_timeout_ms=DEFAULT_REQUEST_TIMEOUT_MS, external_busy=None):
        """external_busy() -> множество resource_group, занятых вне сети (обычные чаты хаба, ADR §9)."""
        self.store = store
        self.external_busy = external_busy
        self.clock = clock or _now_ms
        self.request_timeout_ms = request_timeout_ms
        self.executors = {}

    # ---- registry
    def register(self, executor):
        self.executors[executor.name] = executor

    def set_health(self, name, healthy):
        """Отключение узла: активные аренды исполнителя отзываются сразу, задачи уходят на повтор."""
        self.executors[name].healthy = healthy
        if not healthy:
            now = self.clock()
            with self.store.tx():
                for att in self.store.all("SELECT * FROM attempts WHERE executor=? AND state='leased'", (name,)):
                    self._end_attempt(att, "expired", now, reason="executor_unhealthy")
                    self._after_lost_attempt(att, now, "executor_unhealthy")

    # ---- submit
    def submit(self, owner, tasks, inputs, budget_calls=DEFAULT_BUDGET_CALLS, request_id=None):
        check_id(owner, "owner")
        if not isinstance(tasks, list) or not 1 <= len(tasks) <= MAX_TASKS:
            raise ContractError(f"request needs 1..{MAX_TASKS} tasks")
        ids = [check_id(t.get("task_id"), "task_id") for t in tasks]
        if any(len(i) > MAX_TASK_ID for i in ids):
            raise ContractError(f"task_id longer than {MAX_TASK_ID}")
        if len(set(ids)) != len(ids):
            raise ContractError("duplicate task_id")
        if not isinstance(inputs, dict):
            raise ContractError("inputs must be an object")
        for alias in inputs:
            check_id(alias, "input alias")
            if alias in ids or alias.startswith(("D-", "C-", "V-")):
                raise ContractError("input alias collides with task or artifact names")
        for t in tasks:
            for d in t.get("depends_on") or []:
                if d not in ids or d == t["task_id"]:
                    raise ContractError(f"unknown dependency {d}")
            for r in t.get("input_refs") or []:
                if r not in inputs:
                    raise ContractError(f"unknown input {r}")
            check_id(t.get("operation"), "operation")
            check_id(t.get("output_type"), "output_type")
            policy = t.get("acceptance_policy", "independent-check")
            if not POLICY_RE.fullmatch(policy):
                raise ContractError("bad acceptance_policy")
            if policy.startswith("program:") and policy[8:] not in PROGRAM_POLICIES:
                raise ContractError(f"unknown program policy {policy}")
            instr = t.get("instruction")
            if not isinstance(instr, str) or not instr.strip() or len(instr.strip()) > MAX_INSTRUCTION_CHARS:
                raise ContractError(f"instruction required, up to {MAX_INSTRUCTION_CHARS} chars")
            lim = t.get("limits") or {}
            if not isinstance(lim, dict) or set(lim) - {"max_output_tokens", "timeout_s"} or not all(
                    isinstance(v, int) and not isinstance(v, bool) for v in lim.values()) or not (
                    1 <= lim.get("max_output_tokens", 600) <= 32768 and 1 <= lim.get("timeout_s", 45) <= 3600):
                raise ContractError("bad limits")
        order = _toposort(tasks)
        rid = request_id or "Q" + uuid.uuid4().hex[:12]
        check_id(rid, "request_id")
        now = self.clock()
        by_id = {t["task_id"]: t for t in tasks}
        files = {}
        for alias, obj in inputs.items():
            path = artifact_path(rid, alias)
            data = canonical_bytes(obj)
            self.store.write_artifact_file(path, data)
            files[alias] = (path, data)
        with self.store.tx() as c:
            c.execute("INSERT INTO requests (request_id, owner, status, graph_version, budget_calls, session, created_ms)"
                      " VALUES (?, ?, 'running', 1, ?, ?, ?)", (rid, owner, int(budget_calls), f"cog-{rid}", now))
            for alias, (path, data) in files.items():
                self.store.register_artifact(rid, alias, path, data, INPUT_SCHEMA, now)
            for i, tid in enumerate(order):
                t = by_id[tid]
                limits = dict({"max_output_tokens": 600, "timeout_s": 45}, **(t.get("limits") or {}))
                c.execute("INSERT INTO tasks (request_id, task_id, ord, operation, output_type, depends_on, requirement_ids,"
                          " input_refs, instruction, acceptance_policy, limits, state) VALUES (?,?,?,?,?,?,?,?,?,?,?,?)",
                          (rid, tid, i, t["operation"], t["output_type"], json.dumps(t.get("depends_on") or []),
                           json.dumps(t.get("requirement_ids") or []), json.dumps(t.get("input_refs") or []),
                           t["instruction"].strip(), t.get("acceptance_policy", "independent-check"),
                           json.dumps(limits, sort_keys=True), "blocked" if t.get("depends_on") else "ready"))
            self.store.log(rid, now, "submitted", owner=owner, tasks=order, budget_calls=int(budget_calls))
        return rid

    # ---- helpers
    def _task(self, rid, tid):
        return self.store.one("SELECT * FROM tasks WHERE request_id=? AND task_id=?", (rid, tid))

    def _set_task(self, rid, tid, **kw):
        cols = ", ".join(f"{k}=?" for k in kw)
        self.store.conn.execute(f"UPDATE tasks SET {cols} WHERE request_id=? AND task_id=?", (*kw.values(), rid, tid))

    def _end_attempt(self, att, state, now, **detail):
        self.store.conn.execute("UPDATE attempts SET state=?, finished_ms=? WHERE request_id=? AND attempt_id=?",
                                (state, now, att["request_id"], att["attempt_id"]))
        self.store.conn.execute("DELETE FROM resource_leases WHERE resource_group=? AND attempt_id=? AND request_id=?",
                                (att["resource_group"], att["attempt_id"], att["request_id"]))
        self.store.log(att["request_id"], now, f"attempt_{state}", attempt=att["attempt_id"], executor=att["executor"],
                       **detail)

    def _after_lost_attempt(self, att, now, reason):
        """Попытка истекла/упала/отозвана: ограниченный повтор на другом совместимом узле."""
        rid, tid = att["request_id"], att["task_id"]
        task = self._task(rid, tid)
        if att["kind"] == "solve" and task["state"] == "leased":
            if task["n_solve"] <= MAX_RETRIES:
                self._set_task(rid, tid, state="ready", reason=reason)
            else:
                self._set_task(rid, tid, state="failed", reason=f"retries_exhausted:{reason}")
        elif att["kind"] == "check" and task["state"] == "checking":
            if task["n_check"] <= MAX_RETRIES:
                self._set_task(rid, tid, state="candidate", reason=reason)
            else:
                self._set_task(rid, tid, state="unknown", reason=f"check_unavailable:{reason}")

    def resolve_inputs(self, rid, aliases):
        """Доверенный адаптер разрешает ссылки до вызова модели (§21.2)."""
        out = {}
        for alias in aliases:
            row = self.store.artifact(rid, alias)
            obj = json.loads(self.store.artifact_bytes(rid, alias).decode("utf-8"))
            out[alias] = obj if row["schema"] == INPUT_SCHEMA else obj.get("payload")
        return out

    def _input_refs(self, rid, task):
        refs = list(json.loads(task["input_refs"]))
        for dep in json.loads(task["depends_on"]):
            refs.append(self._task(rid, dep)["accepted_alias"])
        return refs

    # ---- dispatch loop
    def tick(self):
        """Один шаг: истечение аренд, разблокировка, назначение готовых задач, завершение запросов."""
        now = self.clock()
        out = []
        with self.store.tx():
            for att in self.store.all("SELECT * FROM attempts WHERE state='leased' AND deadline_ms < ?", (now,)):
                self._end_attempt(att, "expired", now)
                self._after_lost_attempt(att, now, "lease_expired")
            for req in self.store.all("SELECT * FROM requests WHERE status='running' ORDER BY created_ms"):
                rid = req["request_id"]
                if now > req["created_ms"] + self.request_timeout_ms:
                    self._close_open_tasks(rid, now, "request_timeout")
                for task in self.store.all("SELECT * FROM tasks WHERE request_id=? ORDER BY ord", (rid,)):
                    if task["state"] == "blocked":
                        states = [self._task(rid, d)["state"] for d in json.loads(task["depends_on"])]
                        if all(s == "accepted" for s in states):
                            self._set_task(rid, task["task_id"], state="ready")
                        elif any(s in ("unknown", "failed", "cancelled") for s in states):
                            self._set_task(rid, task["task_id"], state="unknown", reason="dependency_not_accepted")
                for task in self.store.all("SELECT * FROM tasks WHERE request_id=? AND state IN ('ready','candidate')"
                                           " ORDER BY ord", (rid,)):
                    kind = "solve" if task["state"] == "ready" else "check"
                    if kind == "check" and task["acceptance_policy"] != "independent-check":
                        continue
                    try:
                        with self.store.tx():          # точка сохранения: сбой одной задачи не стопорит остальные
                            d = self._lease(self.store.one("SELECT * FROM requests WHERE request_id=?", (rid,)),
                                            task, kind, now)
                    except (ContractError, KeyError, ValueError) as exc:
                        self._set_task(rid, task["task_id"], state="failed", reason="dispatch_error")
                        self.store.log(rid, now, "dispatch_error", task=task["task_id"], error=str(exc)[:200])
                        d = None
                    if d:
                        out.append(d)
                self._maybe_finish(rid, now)
        return out

    def _lease(self, req, task, kind, now):
        rid, tid = req["request_id"], task["task_id"]
        admitted = [e for e in self.executors.values() if e.admits(kind, task["operation"])
                    and (kind == "solve" or e.fingerprint != task["author_fingerprint"])]
        if not admitted:
            reason = "no_admitted_executor" if kind == "solve" else "no_independent_checker"
            self._set_task(rid, tid, state="unknown", reason=reason)
            self.store.log(rid, now, "task_unknown", task=tid, reason=reason)
            return None
        if req["used_calls"] >= req["budget_calls"]:
            return None
        busy = {r["resource_group"] for r in self.store.all("SELECT resource_group FROM resource_leases")}
        if self.external_busy:
            try:
                busy |= set(self.external_busy() or ())
            except Exception:                                  # источник занятости недоступен — не назначаем никуда
                return None
        previous = {r["executor"] for r in self.store.all(
            "SELECT executor FROM attempts WHERE request_id=? AND task_id=? AND kind=?", (rid, tid, kind))}
        free = [e for e in admitted if e.healthy and e.resource_group not in busy]
        if not free:
            return None
        free.sort(key=lambda e: e.name in previous)          # повтор — по возможности на другом узле
        ex = free[0]
        n = task["n_solve" if kind == "solve" else "n_check"] + 1
        attempt_id = f"{tid}.{'a' if kind == 'solve' else 'c'}{n}"
        limits = json.loads(task["limits"])
        deadline = now + limits["timeout_s"] * 1000
        refs = self._input_refs(rid, task)
        if kind == "check":
            refs = refs + [task["candidate_alias"]]
        contract = {
            "schema_version": TASK_SCHEMA, "request_id": rid, "task_id": tid, "attempt_id": attempt_id,
            "lease_epoch": n, "graph_version": req["graph_version"], "kind": kind, "operation": task["operation"],
            "output_type": task["output_type"] if kind == "solve" else "CheckResult",
            "requirement_ids": json.loads(task["requirement_ids"]), "depends_on": json.loads(task["depends_on"]),
            "input_refs": refs, "input_sha256": {a: self.store.artifact(rid, a)["sha256"] for a in refs},
            "instruction": task["instruction"], "acceptance_policy": task["acceptance_policy"], "limits": limits,
            "deadline_ms": deadline, "executor": ex.name, "permissions": dict(NO_PERMISSIONS),
        }
        if kind == "check":
            contract["target_artifact"] = task["candidate_alias"]
            contract["target_sha256"] = self.store.artifact(rid, task["candidate_alias"])["sha256"]
        validate_task(contract)
        alias = f"D-{attempt_id}"
        path = artifact_path(rid, alias)
        data = canonical_bytes(contract)
        self.store.write_artifact_file(path, data)
        sha = self.store.register_artifact(rid, alias, path, data, TASK_SCHEMA, now, tid, attempt_id)
        c = self.store.conn
        c.execute("INSERT INTO attempts (request_id, attempt_id, task_id, kind, epoch, executor, fingerprint, resource_group,"
                  " state, deadline_ms, created_ms, target_alias, contract_alias) VALUES (?,?,?,?,?,?,?,?,'leased',?,?,?,?)",
                  (rid, attempt_id, tid, kind, n, ex.name, ex.fingerprint, ex.resource_group, deadline, now,
                   contract.get("target_artifact"), alias))
        c.execute("INSERT INTO resource_leases (resource_group, request_id, attempt_id, deadline_ms) VALUES (?,?,?,?)",
                  (ex.resource_group, rid, attempt_id, deadline))
        c.execute("UPDATE requests SET used_calls = used_calls + 1 WHERE request_id=?", (rid,))
        if kind == "solve":
            self._set_task(rid, tid, state="leased", n_solve=n, candidate_alias=None, author_fingerprint=None, reason="")
        else:
            self._set_task(rid, tid, state="checking", n_check=n)
        self.store.log(rid, now, "leased", task=tid, attempt=attempt_id, kind=kind, executor=ex.name, deadline_ms=deadline)
        return Dispatch(rid, attempt_id, ex.name, contract, alias, path, sha, self.resolve_inputs(rid, refs))

    def _close_open_tasks(self, rid, now, reason):
        for att in self.store.all("SELECT * FROM attempts WHERE request_id=? AND state='leased'", (rid,)):
            self._end_attempt(att, "revoked", now)
        self.store.conn.execute("UPDATE tasks SET state='unknown', reason=? WHERE request_id=? AND state NOT IN"
                                " ('accepted','unknown','failed','cancelled')", (reason, rid))

    def _maybe_finish(self, rid, now):
        req = self.store.one("SELECT * FROM requests WHERE request_id=?", (rid,))
        if req["status"] != "running":
            return
        tasks = self.store.all("SELECT state FROM tasks WHERE request_id=?", (rid,))
        active = self.store.one("SELECT COUNT(*) AS n FROM attempts WHERE request_id=? AND state='leased'", (rid,))["n"]
        if req["used_calls"] >= req["budget_calls"] and not active and any(t["state"] not in FINAL for t in tasks):
            self._close_open_tasks(rid, now, "budget_exhausted")
            tasks = self.store.all("SELECT state FROM tasks WHERE request_id=?", (rid,))
        if any(t["state"] not in FINAL for t in tasks):
            return
        states = [t["state"] for t in tasks]
        status = ("completed" if all(s == "accepted" for s in states)
                  else "partial" if any(s == "accepted" for s in states) else "insufficient_evidence")
        self.store.conn.execute("UPDATE requests SET status=?, finished_ms=? WHERE request_id=?", (status, now, rid))
        self.store.log(rid, now, "finished", status=status)

    # ---- results from receiver (вызываются внутри транзакции приёмника)
    def _current_attempt(self, rid, attempt_id, sender, kind, obj, now):
        att = self.store.one("SELECT * FROM attempts WHERE request_id=? AND attempt_id=?", (rid, attempt_id))
        if not att:
            raise Rejected("unknown_attempt")
        if att["executor"] != sender:
            raise Rejected("not_assigned_executor")
        if att["kind"] != kind:
            raise Rejected("wrong_message_for_attempt")
        if obj["task_id"] != att["task_id"] or obj["lease_epoch"] != att["epoch"] or obj["request_id"] != rid:
            raise Rejected("contract_mismatch")
        if obj["model_fingerprint"] != att["fingerprint"]:
            raise Rejected("fingerprint_mismatch")
        req = self.store.one("SELECT status FROM requests WHERE request_id=?", (rid,))
        current = req["status"] == "running" and att["state"] == "leased" and now <= att["deadline_ms"]
        return att, current

    def on_candidate(self, rid, attempt_id, sender, cand, alias, now):
        att, current = self._current_attempt(rid, attempt_id, sender, "solve", cand, now)
        task = self._task(rid, att["task_id"])
        if cand["output_type"] != task["output_type"]:
            raise Rejected("output_type_mismatch")
        if not current:
            self.store.log(rid, now, "late_candidate", attempt=attempt_id, alias=alias, attempt_state=att["state"])
            return "late"
        self._end_attempt(att, "done", now)
        tid = task["task_id"]
        self._set_task(rid, tid, candidate_alias=alias, author_fingerprint=cand["model_fingerprint"])
        if cand["status"] != "candidate":
            self._set_task(rid, tid, state="unknown", reason=cand["status"])
            return "unknown"
        policy = task["acceptance_policy"]
        if policy.startswith("program:"):
            inputs = self.resolve_inputs(rid, self._input_refs(rid, task))
            try:
                verdict = PROGRAM_POLICIES[policy[8:]](cand["payload"], inputs)
            except Exception as exc:                          # проверка не смогла вычислить — не pass
                self.store.log(rid, now, "program_check_error", task=tid, error=str(exc)[:200])
                verdict = "unknown"
            if verdict not in ("pass", "fail", "unknown"):
                verdict = "unknown"
            sha = self.store.artifact(rid, alias)["sha256"]
            self.store.conn.execute("INSERT INTO checks (request_id, check_alias, task_id, target_alias, target_sha256,"
                                    " verdict, checker, checker_fingerprint, method, created_ms) VALUES (?,?,?,?,?,?,?,?,?,?)",
                                    (rid, f"P-{attempt_id}", tid, alias, sha, verdict, policy, policy, "program", now))
            return self._apply_verdict(rid, tid, verdict, alias, now)
        self._set_task(rid, tid, state="candidate", reason="")
        return "candidate"

    def on_check(self, rid, attempt_id, sender, chk, alias, now):
        att, current = self._current_attempt(rid, attempt_id, sender, "check", chk, now)
        task = self._task(rid, att["task_id"])
        target = self.store.artifact(rid, att["target_alias"])
        if chk["target_artifact"] != att["target_alias"] or not target or chk["target_sha256"] != target["sha256"]:
            raise Rejected("wrong_check_target")
        if chk["model_fingerprint"] == task["author_fingerprint"]:
            raise Rejected("checker_not_independent")
        if not current:
            self.store.log(rid, now, "late_check", attempt=attempt_id, alias=alias, attempt_state=att["state"])
            return "late"
        self._end_attempt(att, "done", now)
        self.store.conn.execute("INSERT INTO checks (request_id, check_alias, task_id, target_alias, target_sha256, verdict,"
                                " checker, checker_fingerprint, method, created_ms) VALUES (?,?,?,?,?,?,?,?,?,?)",
                                (rid, alias, task["task_id"], att["target_alias"], chk["target_sha256"], chk["verdict"],
                                 sender, chk["model_fingerprint"], chk["method"], now))
        return self._apply_verdict(rid, task["task_id"], chk["verdict"], att["target_alias"], now)

    def _apply_verdict(self, rid, tid, verdict, alias, now):
        task = self._task(rid, tid)
        if verdict == "pass":
            self._set_task(rid, tid, state="accepted", accepted_alias=alias, reason="")
            outcome = "accepted"
        elif verdict == "fail":
            if task["n_solve"] <= MAX_RETRIES:
                self._set_task(rid, tid, state="ready", reason="rejected")
                outcome = "rejected_retry"
            else:
                self._set_task(rid, tid, state="failed", reason="rejected")
                outcome = "failed"
        else:
            self._set_task(rid, tid, state="unknown", reason="check_unknown")
            outcome = "unknown"
        self.store.log(rid, now, "verdict", task=tid, verdict=verdict, outcome=outcome, artifact=alias)
        return outcome

    def on_failure(self, rid, attempt_id, sender, code, now):
        """ERR / RES FAIL от исполнителя: попытка неудачна, ограниченный повтор."""
        att = self.store.one("SELECT * FROM attempts WHERE request_id=? AND attempt_id=?", (rid, attempt_id))
        if not att:
            raise Rejected("unknown_attempt")
        if att["executor"] != sender:
            raise Rejected("not_assigned_executor")
        if att["state"] != "leased":
            self.store.log(rid, now, "late_failure", attempt=attempt_id, code=code)
            return "late"
        self._end_attempt(att, "failed", now, code=code)        # код (TRUNCATED, HTTP_400…) — в журнал
        self._after_lost_attempt(att, now, f"executor_error:{code}")
        if code in TRANSPORT_DOWN and sender in self.executors and self.executors[sender].healthy:
            self.set_health(sender, False)      # восстановление — set_health(True) по heartbeat/пробе
            self.store.log(rid, now, "executor_marked_unhealthy", executor=sender, code=code)
        return "failed"

    # ---- control
    def cancel(self, rid, owner):
        """Авторизованная отмена: аренды отзываются, поздний кадр по отозванному epoch не примется."""
        now = self.clock()
        with self.store.tx():
            req = self.store.one("SELECT * FROM requests WHERE request_id=?", (rid,))
            if not req or req["owner"] != owner:
                raise PermissionError("only the request owner can cancel")
            if req["status"] != "running":
                return req["status"]
            for att in self.store.all("SELECT * FROM attempts WHERE request_id=? AND state='leased'", (rid,)):
                self._end_attempt(att, "revoked", now)
            self.store.conn.execute("UPDATE tasks SET state='cancelled', reason='request_cancelled' WHERE request_id=?"
                                    " AND state NOT IN ('accepted','unknown','failed','cancelled')", (rid,))
            self.store.conn.execute("UPDATE requests SET status='cancelled', finished_ms=? WHERE request_id=?", (now, rid))
            self.store.log(rid, now, "cancelled", by=owner)
        return "cancelled"

    def summary(self, rid, owner):
        req = self.store.one("SELECT * FROM requests WHERE request_id=?", (rid,))
        if not req or req["owner"] != owner:
            raise PermissionError("request belongs to another owner")
        tasks = [dict(t) for t in self.store.all(
            "SELECT task_id, state, reason, n_solve, n_check, accepted_alias FROM tasks WHERE request_id=? ORDER BY ord", (rid,))]
        atts = [dict(a) for a in self.store.all(
            "SELECT attempt_id, kind, executor, state, created_ms, finished_ms FROM attempts WHERE request_id=? ORDER BY created_ms",
            (rid,))]
        lat = [a["finished_ms"] - a["created_ms"] for a in atts if a["state"] == "done" and a["finished_ms"] is not None]
        results = {t["task_id"]: self.store.read_artifact(rid, t["accepted_alias"], owner)["payload"]
                   for t in tasks if t["state"] == "accepted"}
        return {"request_id": rid, "status": req["status"], "used_calls": req["used_calls"],
                "budget_calls": req["budget_calls"], "tasks": tasks, "attempts": atts, "results": results,
                "metrics": {"attempts": len(atts), "done": len(lat), "latency_ms_max": max(lat) if lat else None,
                            "latency_ms_sum": sum(lat),
                            "wall_ms": (req["finished_ms"] - req["created_ms"]) if req["finished_ms"] else None}}
