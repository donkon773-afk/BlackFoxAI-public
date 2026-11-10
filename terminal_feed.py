"""Терминал хаба: единая лента рассуждений и команд LLM (и ручных команд администратора).

Только stdlib. Модуль не знает про хаб: ThreadStore сообщает `touch(thread_id, message_id)`
при каждом добавлении/изменении сообщения, а лента по запросу превращает сообщения чатов
в события. Хранилища событий нет — источник правды остаётся в чатах (threads.json), поэтому
поведение чатов и их данные не меняются. Индекс «что изменилось» держит последние MAX_KEYS
сообщений и склеивает частые обновления одного сообщения (потоковые рассуждения) в одну запись.

Ручные команды (`manual_*`) в чатах не хранятся: они живут в памяти (последние MAX_MANUAL).
"""
import collections
import threading
import time
import uuid

MAX_KEYS = 3000
MAX_MANUAL = 200
LIMITS = {"reasoning": 20000, "content": 6000, "output": 12000, "command": 8000, "gui": 2000}
MANUAL_THREAD = ""          # «ветка» ручных команд: у них нет чата


def _tail(text, n):
    text = str(text or "")
    return text if len(text) <= n else "…" + text[-(n - 1):]


def _head(text, n):
    text = str(text or "")
    return text if len(text) <= n else text[:n - 1] + "…"


class FeedIndex:
    def __init__(self):
        self.lock = threading.Lock()
        self.seq = 0
        self._keys = collections.OrderedDict()          # (thread_id, msg_id) -> seq; порядок = порядок последних изменений
        self._manual = collections.OrderedDict()        # id -> событие ручной команды

    # ---- индекс изменений -------------------------------------------------------
    def touch(self, thread_id, msg_id):
        with self.lock:
            self.seq += 1
            key = (thread_id, msg_id)
            self._keys[key] = self.seq
            self._keys.move_to_end(key)
            while len(self._keys) > MAX_KEYS:
                self._keys.popitem(last=False)

    def current(self):
        with self.lock:
            return self.seq

    def since(self, after, limit):
        """-> [(seq, thread_id, msg_id)] по возрастанию seq, не больше `limit` самых старых после `after`."""
        out = []
        with self.lock:
            for key, seq in reversed(self._keys.items()):
                if seq <= after:
                    break
                out.append((seq, key[0], key[1]))
        out.reverse()
        return out[:max(1, int(limit))]

    # ---- ручные команды -----------------------------------------------------------
    def manual_start(self, node_key, node_name, shell, command, by):
        ev = {"id": "m" + uuid.uuid4().hex[:9], "kind": "command", "origin": "manual", "thread_id": MANUAL_THREAD, "thread_title": "ручной ввод",
              "ts": time.strftime("%Y-%m-%dT%H:%M:%S"), "task_id": None, "node_key": node_key, "node_name": node_name, "shell": shell,
              "command": _head(command, LIMITS["command"]), "status": "running", "ok": None, "exit_code": None, "output": "", "duration_ms": None,
              "denied": False, "timed_out": False, "by": str(by or "")[:60]}
        with self.lock:
            self._manual[ev["id"]] = ev
            while len(self._manual) > MAX_MANUAL:
                self._manual.popitem(last=False)
        self.touch(MANUAL_THREAD, ev["id"])
        return ev["id"]

    def manual_finish(self, event_id, **fields):
        with self.lock:
            ev = self._manual.get(event_id)
            if not ev:
                return
            if "output" in fields:
                fields["output"] = _tail(fields["output"], LIMITS["output"])
            ev.update(fields, status="done")
        self.touch(MANUAL_THREAD, event_id)

    def manual_get(self, event_id):
        with self.lock:
            ev = self._manual.get(event_id)
            return dict(ev) if ev else None

    def manual_all(self):
        with self.lock:
            return [dict(e) for e in self._manual.values()]

    def manual_running(self):
        with self.lock:
            return sum(1 for e in self._manual.values() if e["status"] == "running")


CODE_PREFIX = "code:"     # «ветка» событий сессий разработки: code:<session_id>


def event_from_code(session, ev):
    """Событие журнала сессии кода -> событие ленты | None. session — Session.public()."""
    if not ev or ev.get("kind") not in ("think", "tool", "final", "error"):
        return None
    out = {"id": "c-%s-%s" % (session["id"], ev["id"]), "event_id": ev["id"], "code_session": session["id"], "thread_id": CODE_PREFIX + session["id"],
           "thread_title": _head("код: %s" % session.get("title", ""), 60), "ts": ev.get("ts"), "task_id": None,
           "node_key": "", "node_name": _head(ev.get("origin") or "агент", 60), "status": ev.get("status", "done"), "origin": "code"}
    if ev["kind"] == "think":
        out.update(kind="think", reasoning=_tail(ev.get("reasoning"), LIMITS["reasoning"]), content=_head(ev.get("content"), LIMITS["content"]), error="")
    elif ev["kind"] in ("final", "error"):
        out.update(kind="think", reasoning="", content=_head(ev.get("text"), LIMITS["content"]), error=_head(ev.get("text"), 300) if ev["kind"] == "error" else "")
    elif ev.get("name") == "run_command":
        # Команда целиком: её размер ограничивает Session.run, а с метками она может быть длиннее LIMITS["command"]: срез спрятал бы хвост от подтверждающего.
        out.update(kind="command", shell="", command=str(ev.get("command") or ""), lines=ev.get("lines") or 0, ok=ev.get("ok"),
                   exit_code=None, output=_tail(ev.get("result"), LIMITS["output"]), duration_ms=None, denied=ev.get("ok") is False and "отклон" in str(ev.get("result")),
                   timed_out=False, approval=bool(ev.get("approval")))
    else:
        out.update(kind="code", action=ev.get("name"), summary=_head(ev.get("summary"), 300), ok=ev.get("ok"), output=_head(ev.get("result"), LIMITS["gui"]))
    return out


def event_from_message(thread, msg):
    """Сообщение чата -> событие ленты | None (пользовательские и служебные сообщения в ленту не идут)."""
    role = msg.get("role")
    if role not in ("tool", "assistant") or not msg.get("id"):
        return None
    ev = {"id": msg["id"], "thread_id": thread["id"], "thread_title": _head(thread.get("title"), 60), "ts": msg.get("ts"),
          "task_id": msg.get("task_id"), "node_key": msg.get("node_key", ""), "node_name": msg.get("node_name", ""),
          "status": msg.get("status", "done"), "origin": "llm"}
    if role == "tool":
        if msg.get("gui_action"):
            ev.update(kind="gui", action=msg.get("gui_action"), summary=_head(msg.get("gui_summary"), 300), ok=msg.get("ok"),
                      denied=bool(msg.get("denied")), output=_head(msg.get("output"), LIMITS["gui"]))
        else:
            ev.update(kind="command", shell=msg.get("shell", ""), command=_head(msg.get("command"), LIMITS["command"]), ok=msg.get("ok"),
                      exit_code=msg.get("exit_code"), output=_tail(msg.get("output"), LIMITS["output"]), duration_ms=msg.get("duration_ms"),
                      denied=bool(msg.get("denied")), timed_out=bool(msg.get("timed_out")))
        return ev
    reasoning, content = msg.get("reasoning") or "", msg.get("content") or ""
    if not reasoning and not content and not msg.get("error") and msg.get("status") != "streaming":
        return None
    ev.update(kind="think", reasoning=_tail(reasoning, LIMITS["reasoning"]), content=_head(content, LIMITS["content"]),
              error=_head(msg.get("error"), 300))
    return ev
