"""Консоль вкладки «Терминал»: задания к локальным узлам и облачным агентам.

Только stdlib. Хранение — только в памяти процесса хаба: запросы бывают приватными, поэтому на диск ничего
не пишется, после перезапуска хаба список пуст. Не больше MAX_JOBS заданий; завершённые старше TTL_S удаляются.

Модуль не знает про хаб: вызовы моделей делает hub_server.py в фоновых потоках и сообщает сюда
progress() / finish(). Отмена — флаг threading.Event у каждого идущего задания: cancel() сразу помечает
задание «cancelled» (интерфейс не ждёт модель), а поток, получив флаг, обрывает запрос; его поздний finish()
уже ничего не меняет.
"""
import collections
import secrets
import threading
import time
from datetime import datetime

MAX_JOBS = 200
TTL_S = 2 * 3600
MAX_RUNNING = 24
LIMITS = {"content": 60000, "reasoning": 20000, "error": 2000, "note": 300}
STATUSES = ("running", "done", "error", "cancelled")
PUBLIC = ("id", "group", "target", "side", "name", "avatar", "color", "status", "content", "reasoning", "error", "model",
          "latency_ms", "first_token_ms", "tokens_in", "tokens_out", "created", "finished", "by", "note", "truncated")
FINISH_FIELDS = ("content", "reasoning", "error", "model", "latency_ms", "first_token_ms", "tokens_in", "tokens_out", "note", "truncated")


class Busy(Exception):
    """Уже выполняется слишком много заданий."""


def _now_iso():
    return datetime.now().isoformat(timespec="seconds")


def _head(text, n):
    text = str(text or "")
    return text if len(text) <= n else text[:n - 1] + "…"


def _tail(text, n):
    text = str(text or "")
    return text if len(text) <= n else "…" + text[-(n - 1):]


def _int_or_none(v):
    if isinstance(v, bool):
        return None
    try:
        return int(v) if v is not None else None
    except (TypeError, ValueError):
        return None


class JobStore:
    def __init__(self, max_jobs=MAX_JOBS, ttl_s=TTL_S, max_running=MAX_RUNNING, clock=time.time):
        self.lock = threading.Lock()
        self.max_jobs, self.ttl_s, self.max_running = int(max_jobs), float(ttl_s), int(max_running)
        self.clock = clock
        self._jobs = collections.OrderedDict()      # id -> запись; порядок = порядок создания
        self._events = {}                            # id -> Event отмены (только у идущих)

    # ---- служебное ------------------------------------------------------------
    @staticmethod
    def _public(job):
        return {k: job[k] for k in PUBLIC}

    def _running(self):
        return sum(1 for j in self._jobs.values() if j["status"] == "running")

    def _prune(self, now):
        for jid in [k for k, j in self._jobs.items() if j["status"] != "running" and now - j["_ts"] > self.ttl_s]:
            self._jobs.pop(jid, None)
        if len(self._jobs) > self.max_jobs:
            # сверх лимита уходят самые старые завершённые; идущие (не больше max_running) не трогаем
            extra = len(self._jobs) - self.max_jobs
            for jid in [k for k, j in self._jobs.items() if j["status"] != "running"][:extra]:
                self._jobs.pop(jid, None)

    # ---- создание и ход ------------------------------------------------------------
    def create(self, specs, owner, by="", group=""):
        """specs: [{target, side, name, avatar, color, model}] -> [публичные записи].
        Создаются все задания или ни одного: Busy, если вместе с идущими их станет больше max_running."""
        specs = list(specs or [])
        group = str(group or "") or "g" + secrets.token_hex(4)
        now = self.clock()
        with self.lock:
            self._prune(now)
            running = self._running()
            if running + len(specs) > self.max_running:
                raise Busy("уже выполняется %d заданий (не больше %d одновременно) — дождитесь их или остановите" % (running, self.max_running))
            out = []
            for s in specs:
                jid = "j" + secrets.token_hex(6)
                job = {"id": jid, "group": group, "target": str(s.get("target") or ""), "side": str(s.get("side") or ""),
                       "name": _head(s.get("name") or s.get("target"), 60), "avatar": _head(s.get("avatar"), 8), "color": _head(s.get("color"), 16),
                       "status": "running", "content": "", "reasoning": "", "error": "", "model": _head(s.get("model"), 120),
                       "latency_ms": None, "first_token_ms": None, "tokens_in": None, "tokens_out": None,
                       "created": _now_iso(), "finished": "", "by": _head(by, 60), "note": "", "truncated": False,
                       "_owner": str(owner or ""), "_ts": now, "_mono": time.monotonic()}
                self._jobs[jid] = job
                self._events[jid] = threading.Event()
                out.append(self._public(job))
            self._prune(now)
        return out

    def event(self, jid):
        """Флаг отмены идущего задания (None, если задание уже завершено или удалено)."""
        with self.lock:
            return self._events.get(jid)

    def progress(self, jid, content=None, reasoning=None):
        """Потоковый ответ: текст и рассуждения целиком на текущий момент. -> False, если задание уже не идёт."""
        with self.lock:
            job = self._jobs.get(jid)
            if not job or job["status"] != "running":
                return False
            if content is not None:
                job["content"] = _head(content, LIMITS["content"])
            if reasoning is not None:
                job["reasoning"] = _tail(reasoning, LIMITS["reasoning"])
            if job["first_token_ms"] is None and (job["content"] or job["reasoning"]):
                job["first_token_ms"] = int((time.monotonic() - job["_mono"]) * 1000)
            return True

    def finish(self, jid, status, **fields):
        """Завершить идущее задание: status — done | error | cancelled. -> False, если оно уже завершено (например, отменено)."""
        if status not in STATUSES[1:]:
            raise ValueError("status: done | error | cancelled")
        with self.lock:
            job = self._jobs.get(jid)
            if not job or job["status"] != "running":
                return False
            for k in FINISH_FIELDS:
                if k not in fields or fields[k] is None:
                    continue
                v = fields[k]
                if k == "content":
                    v = _head(v, LIMITS["content"])
                elif k == "reasoning":
                    v = _tail(v, LIMITS["reasoning"])
                elif k in ("error", "note"):
                    v = _head(v, LIMITS[k])
                elif k == "model":
                    v = _head(v, 120)
                elif k == "truncated":
                    v = bool(v)
                else:
                    v = _int_or_none(v)
                job[k] = v
            if job["latency_ms"] is None:
                job["latency_ms"] = int((time.monotonic() - job["_mono"]) * 1000)
            job.update(status=status, finished=_now_iso(), _ts=self.clock())   # срок хранения — от завершения
            self._events.pop(jid, None)
            return True

    def cancel(self, ids, owner=None):
        """Остановить идущие задания. owner=None — любые (супер-админ), иначе только свои. -> сколько остановлено."""
        n = 0
        with self.lock:
            for jid in dict.fromkeys(str(x) for x in ids or []):
                job = self._jobs.get(jid)
                if not job or job["status"] != "running" or (owner is not None and job["_owner"] != owner):
                    continue
                ev = self._events.pop(jid, None)
                if ev:
                    ev.set()
                job.update(status="cancelled", finished=_now_iso(), error=job["error"] or "остановлено", _ts=self.clock(),
                           latency_ms=int((time.monotonic() - job["_mono"]) * 1000))
                n += 1
        return n

    # ---- чтение -------------------------------------------------------------------
    def get(self, ids, owner=None):
        """Задания по id в порядке запроса. owner=None — любые (супер-админ), иначе только свои; чужие и неизвестные пропускаются."""
        with self.lock:
            self._prune(self.clock())
            out = []
            for jid in dict.fromkeys(str(x) for x in ids or []):
                job = self._jobs.get(jid)
                if job and (owner is None or job["_owner"] == owner):
                    out.append(self._public(job))
            return out

    def recent(self, owner, n=50):
        """Последние n своих заданий, от старых к новым."""
        with self.lock:
            self._prune(self.clock())
            mine = [j for j in self._jobs.values() if j["_owner"] == str(owner or "")]
            return [self._public(j) for j in mine[-max(1, int(n)):]]

    def running(self):
        with self.lock:
            return self._running()

    def __len__(self):
        with self.lock:
            return len(self._jobs)
