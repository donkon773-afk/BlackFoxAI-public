"""Студия разработки («Терминал → Разработка → Студия»): проекты, чаты, артефакты, настройки. Только stdlib.

Модуль не импортирует хаб: всё, что принадлежит хабу (файлы, узлы, Sky, ворота опасного исполнения), приходит через
объект deps (см. studio_deps в hub_server.py). Поэтому логику проверяют тесты с подставными зависимостями.

Чат — последовательность элементов (items). Элемент обновляется на месте, каждое изменение получает новый номер ревизии
чата, и интерфейс забирает изменившееся опросом `poll` по курсору. Запись идёт в SQLite сразу: после падения хаба чат не
теряется, а незавершённые элементы при запуске помечаются прерванными. Повторного запуска работы нет.

Права (кто что может) решает Studio.required(); проверяет их хаб через require_super до вызова handle().
"""
import contextlib
import hashlib
import json
import logging
import os
import re
import shutil
import signal
import sqlite3
import subprocess
import threading
import time
import urllib.parse
import urllib.request
import uuid
from pathlib import Path

import process_tree
from tool_text import artifact_spans, bounded, clean_text

LOG = logging.getLogger(__name__)
NO_WINDOW = getattr(subprocess, "CREATE_NO_WINDOW", 0)

ENGINE_RE = re.compile(r"^(cli:claude|cli:codex|node:[\w.\-]{1,80}|sky:[\w.\-]{1,80}|own:[\w.\-]{1,80})$")
MODEL_RE = re.compile(r"^[\w.\-:\[\]/]{1,100}$")
SERVER_RE = re.compile(r"^[\w.:\-]{1,120}$")
SKILL_RE = re.compile(r"^[\w.:\-]{1,130}$")
MAX_OFF_SKILLS = 500
EFFORTS = ("low", "medium", "high", "xhigh", "max", "ultra")
MODES = ("plan", "default", "acceptEdits", "bypass", "chat")
ARTIFACT_KINDS = ("html", "svg", "markdown", "code", "text")
MAX_TEXT = 100_000
MAX_FILES = 20
MAX_RUNNING = 6
ADMIN_RUNNING = 4       # обычным админам: остаток запаса — супер-админу
MAX_ARTIFACT = 2_000_000
TURN_ALLOW_TIMEOUT = 1800
MAX_ANSWER_ARTIFACTS = 50       # каждый артефакт — запись в базу и проход по тексту ответа
ATTR_RE = re.compile(r'(?<!\w)(\w+)="([^"]{0,200})"')
EXEC_ENGINES = ("cli:claude", "cli:codex")
MAX_SEATS = 8
MAX_ROUNDS = 10
MAX_RUNS = 40                           # запусков моделей за одно сообщение: круги умножают расход токенов на всю схему
MAX_FLOWS = 30                          # режимов в библиотеке владельца
SEAT_WHEN = ("every", "first", "later", "last")     # на каких кругах работает нейрон
SEAT_SEES = ("all", "turn", "answers")  # вход нейрона: всё; вопрос без истории чата; только ответы участников
BRANCH_RE = re.compile(r"^[a-z0-9]{1,12}\Z")


class StudioError(ValueError):
    def __init__(self, message, status=400):
        super().__init__(message)
        self.status = status


class NoRedirect(urllib.request.HTTPRedirectHandler):
    """Запросы хаба по заданным адресам остаются на этих адресах: urllib перенёс бы заголовок Authorization на чужой хост."""

    def redirect_request(self, *args):
        return None


OPENER = urllib.request.build_opener(NoRedirect)


def spawn(argv, **popen):
    """Дочерний процесс Студии вместе с потомками: Job Object на Windows (падение хаба снимает всё дерево), своя группа в других системах."""
    proc = subprocess.Popen(argv, creationflags=NO_WINDOW, start_new_session=os.name != "nt", **popen)
    proc.job = None
    if os.name == "nt":
        try:
            proc.job = process_tree.Job(proc)
        except OSError:                     # процесс уже завершился или хаб в чужом задании без вложенности: остаётся taskkill
            LOG.warning("studio: процесс %s без Job Object", proc.pid)
    return proc


def kill_tree(proc):
    """Снять процесс и всех потомков. Можно звать повторно и после обычного завершения: сироты тоже снимаются."""
    job, proc.job = getattr(proc, "job", None), None
    if job is not None:
        job.close()
    elif proc.poll() is None:
        try:
            if os.name == "nt":
                subprocess.run(["taskkill", "/T", "/F", "/PID", str(proc.pid)], capture_output=True, timeout=10, creationflags=NO_WINDOW)
            else:
                os.killpg(proc.pid, signal.SIGKILL)
        except (OSError, subprocess.SubprocessError):
            pass
    if proc.poll() is None:
        proc.kill()
    with contextlib.suppress(OSError, subprocess.SubprocessError):
        proc.wait(timeout=5)


def jdump(value):
    return clean_text(json.dumps(value, ensure_ascii=False, separators=(",", ":")))


def text_field(value, name, limit, empty=False):
    if value is None:
        value = ""
    if not isinstance(value, str) or len(value) > limit or (not value.strip() and not empty):
        raise StudioError("%s: строка до %d символов" % (name, limit))
    return clean_text(value.strip())


def clip(value, limit):
    value = str(value or "")
    return value if len(value) <= limit else value[:limit] + "\n…[обрезано]"


def extract_artifacts(text):
    """Блоки <bf-artifact type title>…</bf-artifact> → (текст с метками, [{title, kind, content}]).
    Незакрытый блок (модель оборвалась) остаётся в тексте: интерфейс покажет его как есть."""
    text, found, out, pos = bounded(text), [], [], 0
    for start, inner, close, end, head in artifact_spans(text):
        if close < 0 or len(found) >= MAX_ANSWER_ARTIFACTS:
            break
        out.append(text[pos:start])
        pos = end
        attrs = dict(ATTR_RE.findall(head))
        kind = attrs.get("type", "text")
        if kind not in ARTIFACT_KINDS:
            kind = "code" if attrs.get("lang") else "text"
        body = text[inner:close].strip("\r\n")
        if body.strip():
            found.append({"title": (attrs.get("title") or "Без названия").strip()[:120], "kind": kind, "content": body[:MAX_ARTIFACT],
                          "lang": attrs.get("lang", "")[:30]})
            out.append("⟦artifact:%d⟧" % (len(found) - 1))
    return "".join(out) + text[pos:], found


ARTIFACT_RULES = (
    "Артефакты. Когда результат — самостоятельная вещь, которую человек захочет открыть отдельно (страница, схема SVG, "
    "документ, отчёт, большой файл кода), оформи его в ответе блоком: "
    '<bf-artifact type="html" title="Короткое название">содержимое</bf-artifact>. '
    "Допустимые type: html, svg, markdown, code (с атрибутом lang), text. HTML — один самодостаточный файл без внешних "
    "ресурсов: он открывается в изолированном окне без сети. Повтор того же title создаёт новую версию. "
    "Не используй блоки для коротких фрагментов и объяснений."
)


class StudioStore:
    def __init__(self, path, clock=time.time):
        self.path, self.clock, self.lock = Path(path), clock, threading.RLock()
        self.path.parent.mkdir(parents=True, exist_ok=True)
        with self.db() as db:
            db.executescript("""
                PRAGMA journal_mode=WAL;
                CREATE TABLE IF NOT EXISTS projects(id TEXT PRIMARY KEY, owner TEXT NOT NULL, body TEXT NOT NULL,
                    created REAL NOT NULL, updated REAL NOT NULL);
                CREATE INDEX IF NOT EXISTS project_owner ON projects(owner, updated);
                CREATE TABLE IF NOT EXISTS chats(id TEXT PRIMARY KEY, owner TEXT NOT NULL, project_id TEXT NOT NULL DEFAULT '',
                    title TEXT NOT NULL, body TEXT NOT NULL, rev INTEGER NOT NULL DEFAULT 0, created REAL NOT NULL, updated REAL NOT NULL);
                CREATE INDEX IF NOT EXISTS chat_owner ON chats(owner, updated);
                CREATE TABLE IF NOT EXISTS items(chat_id TEXT NOT NULL, id TEXT NOT NULL, rev INTEGER NOT NULL, turn TEXT NOT NULL,
                    kind TEXT NOT NULL, body TEXT NOT NULL, at REAL NOT NULL, PRIMARY KEY(chat_id, id));
                CREATE INDEX IF NOT EXISTS item_rev ON items(chat_id, rev);
                CREATE TABLE IF NOT EXISTS artifacts(id TEXT PRIMARY KEY, owner TEXT NOT NULL, chat_id TEXT NOT NULL, project_id TEXT NOT NULL,
                    title TEXT NOT NULL, kind TEXT NOT NULL, lang TEXT NOT NULL, version INTEGER NOT NULL, updated REAL NOT NULL);
                CREATE INDEX IF NOT EXISTS artifact_owner ON artifacts(owner, updated);
                CREATE TABLE IF NOT EXISTS artifact_versions(artifact_id TEXT NOT NULL, version INTEGER NOT NULL, content TEXT NOT NULL,
                    sha256 TEXT NOT NULL, at REAL NOT NULL, PRIMARY KEY(artifact_id, version));
                CREATE TABLE IF NOT EXISTS settings(owner TEXT PRIMARY KEY, body TEXT NOT NULL);
            """)

    @contextlib.contextmanager
    def db(self):
        with self.lock:
            db = sqlite3.connect(self.path, timeout=15)
            db.row_factory = sqlite3.Row
            try:
                db.execute("BEGIN IMMEDIATE")
                yield db
                db.commit()
            except Exception:
                db.rollback()
                raise
            finally:
                db.close()

    # ---- проекты ----
    @staticmethod
    def _project(row):
        return dict(json.loads(row["body"]), id=row["id"], created=row["created"], updated=row["updated"])

    def projects(self, owner):
        with self.db() as db:
            return [self._project(r) for r in db.execute("SELECT * FROM projects WHERE owner=? ORDER BY updated DESC", (owner,))]

    def project(self, owner, pid):
        with self.db() as db:
            row = db.execute("SELECT * FROM projects WHERE id=? AND owner=?", (pid, owner)).fetchone()
        if not row:
            raise StudioError("Проект не найден", 404)
        return self._project(row)

    @staticmethod
    def forget_folder(db, owner, pid):
        """Папка чатов проекта стала другой: правила «всегда разрешать» давались для прежней, а ветка относится к прежнему репозиторию."""
        for row in db.execute("SELECT id,body FROM chats WHERE project_id=? AND owner=?", (pid, owner)).fetchall():
            db.execute("UPDATE chats SET body=? WHERE id=?", (jdump(dict(json.loads(row["body"]), always_allow=[], session_id="")), row["id"]))

    def project_save(self, owner, pid, body, folder_changed=False):
        now = self.clock()
        with self.db() as db:
            if pid:
                if not db.execute("SELECT 1 FROM projects WHERE id=? AND owner=?", (pid, owner)).fetchone():
                    raise StudioError("Проект не найден", 404)
                db.execute("UPDATE projects SET body=?,updated=? WHERE id=?", (jdump(body), now, pid))
                if folder_changed:
                    self.forget_folder(db, owner, pid)
            else:
                pid = uuid.uuid4().hex[:12]
                db.execute("INSERT INTO projects VALUES(?,?,?,?,?)", (pid, owner, jdump(body), now, now))
        return self.project(owner, pid)

    def projects_on_workspace(self, ws_id):
        """Названия проектов всех владельцев на этой папке реестра «Кода»."""
        with self.db() as db:
            rows = db.execute("SELECT * FROM projects").fetchall()
        return [row["name"] for row in map(self._project, rows) if row.get("ws_id") == ws_id]

    def project_delete(self, owner, pid):
        """Чаты проекта не удаляются: они переходят в «Без проекта»."""
        with self.db() as db:
            n = db.execute("DELETE FROM projects WHERE id=? AND owner=?", (pid, owner)).rowcount
            if not n:
                raise StudioError("Проект не найден", 404)
            self.forget_folder(db, owner, pid)
            db.execute("UPDATE chats SET project_id='' WHERE project_id=? AND owner=?", (pid, owner))

    # ---- чаты ----
    @staticmethod
    def _chat(row):
        return dict(json.loads(row["body"]), id=row["id"], project_id=row["project_id"], title=row["title"], rev=row["rev"],
                    created=row["created"], updated=row["updated"])

    def chats(self, owner, limit=300):
        with self.db() as db:
            return [self._chat(r) for r in db.execute("SELECT * FROM chats WHERE owner=? ORDER BY updated DESC LIMIT ?", (owner, limit))]

    def chat(self, owner, cid):
        with self.db() as db:
            row = db.execute("SELECT * FROM chats WHERE id=? AND owner=?", (cid, owner)).fetchone()
        if not row:
            raise StudioError("Чат не найден", 404)
        return self._chat(row)

    def chat_create(self, owner, project_id, title, body):
        cid, now = uuid.uuid4().hex[:12], self.clock()
        with self.db() as db:
            if project_id and not db.execute("SELECT 1 FROM projects WHERE id=? AND owner=?", (project_id, owner)).fetchone():
                raise StudioError("Проект не найден", 404)
            db.execute("INSERT INTO chats VALUES(?,?,?,?,?,0,?,?)", (cid, owner, project_id or "", title, jdump(body), now, now))
        return self.chat(owner, cid)

    def chat_update(self, owner, cid, title=None, project_id=None, **fields):
        """Поля тела сливаются с сохранённым значением под блокировкой: поток хода и запрос интерфейса не затирают друг друга."""
        with self.db() as db:
            row = db.execute("SELECT * FROM chats WHERE id=? AND owner=?", (cid, owner)).fetchone()
            if not row:
                raise StudioError("Чат не найден", 404)
            body = dict(json.loads(row["body"]), **fields)
            db.execute("UPDATE chats SET title=?,project_id=?,body=?,updated=? WHERE id=?",
                       (row["title"] if title is None else title, row["project_id"] if project_id is None else project_id,
                        jdump(body), self.clock(), cid))
        return self.chat(owner, cid)

    def chat_delete(self, owner, cid):
        with self.db() as db:
            if not db.execute("DELETE FROM chats WHERE id=? AND owner=?", (cid, owner)).rowcount:
                raise StudioError("Чат не найден", 404)
            db.execute("DELETE FROM items WHERE chat_id=?", (cid,))
            db.execute("DELETE FROM artifact_versions WHERE artifact_id IN (SELECT id FROM artifacts WHERE owner=? AND chat_id=?)", (owner, cid))
            db.execute("DELETE FROM artifacts WHERE owner=? AND chat_id=?", (owner, cid))

    # ---- элементы чата ----
    def put_item(self, cid, iid, turn, kind, body):
        with self.db() as db:
            db.execute("UPDATE chats SET rev=rev+1 WHERE id=?", (cid,))
            row = db.execute("SELECT rev FROM chats WHERE id=?", (cid,)).fetchone()
            if not row:
                return 0
            db.execute("""INSERT INTO items VALUES(?,?,?,?,?,?,?) ON CONFLICT(chat_id,id) DO UPDATE SET rev=excluded.rev, body=excluded.body""",
                       (cid, iid, row["rev"], turn, kind, jdump(body), self.clock()))
            return row["rev"]

    def items(self, owner, cid, after=0, limit=400):
        if type(after) is not int or after < 0:
            raise StudioError("after: неотрицательное целое")
        with self.db() as db:
            head = db.execute("SELECT rev FROM chats WHERE id=? AND owner=?", (cid, owner)).fetchone()
            if not head:
                raise StudioError("Чат не найден", 404)
            rows = db.execute("SELECT rowid AS seq, * FROM items WHERE chat_id=? AND rev>? ORDER BY rev LIMIT ?", (cid, after, limit)).fetchall()
        out = [dict(json.loads(r["body"]), id=r["id"], turn=r["turn"], kind=r["kind"], rev=r["rev"], at=r["at"], seq=r["seq"]) for r in rows]
        cursor = out[-1]["rev"] if len(rows) == limit else head["rev"]
        if not after:                       # лента вживую и после перезагрузки одна: порядок создания, а не последней правки
            out.sort(key=lambda r: r["seq"])
        return out, cursor

    def history(self, owner, cid, turn="", keep=None):
        """Реплики прошлых ходов по порядку создания: для движков без своей памяти диалога. Текущий ход `turn` не входит."""
        with self.db() as db:
            rows = db.execute("SELECT kind,body FROM items WHERE chat_id=? AND turn<>? AND kind IN ('user','text') ORDER BY at, rowid", (cid, turn)).fetchall()
        out = []
        for row in rows:
            body = json.loads(row["body"])
            if keep and row["kind"] == "text" and not keep(body):       # раздельные ветки не читают ответы друг друга
                continue
            if body.get("text") and body.get("status") != "hidden":
                cut = body.get("status") == "interrupted"     # обрывок с незакрытым блоком не должен выглядеть законченной репликой
                out.append((row["kind"], body["text"] + ("\n\n[ответ оборван, команды из него не выполнялись]" if cut else ""), body.get("author_name", "")))
        return out

    def recover(self):
        """Хаб перезапущен: идущие элементы завершить честной меткой. Работа не повторяется."""
        fixed = 0
        with self.db() as db:
            rows = db.execute("SELECT chat_id,id,body FROM items WHERE body LIKE '%\"status\":\"running\"%' OR body LIKE '%\"status\":\"pending\"%'").fetchall()
            for row in rows:
                body = json.loads(row["body"])
                if body.get("status") in ("running", "pending"):
                    body["status"] = "interrupted"
                    db.execute("UPDATE chats SET rev=rev+1 WHERE id=?", (row["chat_id"],))
                    db.execute("UPDATE items SET body=?, rev=(SELECT rev FROM chats WHERE id=?) WHERE chat_id=? AND id=?",
                               (jdump(body), row["chat_id"], row["chat_id"], row["id"]))
                    fixed += 1
        return fixed

    # ---- артефакты ----
    @staticmethod
    def _artifact(row):
        return {k: row[k] for k in ("id", "chat_id", "project_id", "title", "kind", "lang", "version", "updated")}

    def artifact_put(self, owner, cid, project_id, title, kind, content, lang=""):
        if kind not in ARTIFACT_KINDS:
            raise StudioError("Неизвестный тип артефакта")
        if not content or len(content) > MAX_ARTIFACT:
            raise StudioError("Артефакт: от 1 символа до 2 млн символов")
        title = text_field(title, "title", 120)
        now, sha = self.clock(), hashlib.sha256(content.encode("utf-8", "replace")).hexdigest()
        with self.db() as db:
            row = db.execute("SELECT * FROM artifacts WHERE owner=? AND chat_id=? AND title=?", (owner, cid, title)).fetchone()
            if row:
                same = db.execute("SELECT sha256 FROM artifact_versions WHERE artifact_id=? AND version=?", (row["id"], row["version"])).fetchone()
                if same and same["sha256"] == sha:
                    return self._artifact(row)
                aid, version = row["id"], row["version"] + 1
                db.execute("UPDATE artifacts SET version=?,kind=?,lang=?,updated=? WHERE id=?", (version, kind, lang, now, aid))
            else:
                aid, version = uuid.uuid4().hex[:12], 1
                db.execute("INSERT INTO artifacts VALUES(?,?,?,?,?,?,?,?,?)", (aid, owner, cid, project_id or "", title, kind, lang, 1, now))
            db.execute("INSERT INTO artifact_versions VALUES(?,?,?,?,?)", (aid, version, content, sha, now))
            return self._artifact(db.execute("SELECT * FROM artifacts WHERE id=?", (aid,)).fetchone())

    def artifacts(self, owner, cid="", project_id=""):
        where, args = "owner=?", [owner]
        if cid:
            where, args = where + " AND chat_id=?", args + [cid]
        if project_id:
            where, args = where + " AND project_id=?", args + [project_id]
        with self.db() as db:
            return [self._artifact(r) for r in db.execute("SELECT * FROM artifacts WHERE %s ORDER BY updated DESC LIMIT 200" % where, args)]

    def artifact_get(self, owner, aid, version=None):
        with self.db() as db:
            row = db.execute("SELECT * FROM artifacts WHERE id=? AND owner=?", (aid, owner)).fetchone()
            if not row:
                raise StudioError("Артефакт не найден", 404)
            ver = row["version"] if version in (None, "", 0) else version
            body = db.execute("SELECT * FROM artifact_versions WHERE artifact_id=? AND version=?", (aid, ver)).fetchone()
            if not body:
                raise StudioError("Версия не найдена", 404)
            versions = [dict(r) for r in db.execute("SELECT version,sha256,at FROM artifact_versions WHERE artifact_id=? ORDER BY version DESC", (aid,))]
        return dict(self._artifact(row), content=body["content"], shown=ver, sha256=body["sha256"], versions=versions)

    def artifact_delete(self, owner, aid):
        with self.db() as db:
            if not db.execute("DELETE FROM artifacts WHERE id=? AND owner=?", (aid, owner)).rowcount:
                raise StudioError("Артефакт не найден", 404)
            db.execute("DELETE FROM artifact_versions WHERE artifact_id=?", (aid,))

    # ---- настройки ----
    def settings(self, owner):
        with self.db() as db:
            row = db.execute("SELECT body FROM settings WHERE owner=?", (owner,)).fetchone()
        return json.loads(row["body"]) if row else {}

    def settings_save(self, owner, body):
        with self.db() as db:
            db.execute("INSERT INTO settings VALUES(?,?) ON CONFLICT(owner) DO UPDATE SET body=excluded.body", (owner, jdump(body)))
        return body


class Live:
    """Потоковый блок текста: копит дельты и пишет в базу не чаще пяти раз в секунду."""

    def __init__(self, turn, kind, **fields):
        self.turn, self.parts, self.flushed, self.closed = turn, [], 0.0, False
        self.id = turn.add(kind, text="", status="running", **fields)

    def feed(self, delta):
        if self.closed:
            return
        self.parts.append(delta or "")
        if time.monotonic() - self.flushed > 0.2:
            self.flushed = time.monotonic()
            self.turn.set(self.id, text="".join(self.parts))

    @property
    def text(self):
        return "".join(self.parts)

    def close(self, **fields):
        """Первое закрытие окончательно: аварийный путь хода не перепишет уже показанный итог."""
        if self.closed:
            return
        self.turn.set(self.id, text=self.text, status=fields.pop("status", "done"), **fields)
        self.closed = True


class Turn:
    """Один ход: запрос пользователя и работа движка до итога. Живёт в потоке, отмена — через self.cancel."""

    def __init__(self, studio, chat, project, ctx, text, files):
        self.studio, self.chat, self.project, self.ctx = studio, chat, project, ctx
        self.id = uuid.uuid4().hex[:10]
        self.text, self.files = text, files
        self.owner, self.role, self.who = ctx["owner"], ctx["role"], ctx.get("who", "")
        self.cancel = threading.Event()
        self.finished = threading.Event()
        self.owns_session = False               # флаг agent_running поднял этот ход: только он его и снимает
        self.busy_path = ""                     # занятая папка проекта «прямо в папке»
        self.pending = {}
        self.cache = {}
        self.lock = threading.Lock()
        self.status = "запуск"
        self.started = time.time()
        self.cwd, self.session, self.attach_dir = "", None, None
        self.attachments = []
        self.mode, self.computer_node, self.skill_note, self.prompt = "chat", "", "", text
        self.settings = {}
        self.seats, self.flows = {}, {}         # живое состояние схемы: нейрон -> состояние, "a>b" -> состояние связи
        self.rounds = {}                        # ветка -> [круг, всего кругов]
        rows = chat.get("participants") or []
        self.engine = rows[0]["engine"] if rows else ""

    def stopped(self):
        """Единственный вопрос «ход ещё идёт?»: Стоп чата, kill-switch или Стоп вкладки «Код» в той же сессии."""
        return self.cancel.is_set() or (self.session is not None and self.session.cancel.is_set())

    # ---- элементы ----
    def add(self, kind, **body):
        iid = uuid.uuid4().hex[:12]
        with self.lock:
            self.cache[iid] = (kind, dict(body))
        self.studio.store.put_item(self.chat["id"], iid, self.id, kind, body)
        return iid

    def set(self, iid, **fields):
        with self.lock:
            kind, body = self.cache[iid]
            body.update(fields)
            snapshot = dict(body)
        self.studio.store.put_item(self.chat["id"], iid, self.id, kind, snapshot)

    def notice(self, text):
        return self.add("notice", text=str(text)[:1000])

    def error(self, text):
        return self.add("error", text=str(text)[:2000])

    def update_chat(self, **fields):
        """Только запись своих полей. Снимок чата, прошедший проверки при запуске, неизменен до конца хода: свежая строка подменила бы режим, схему и узел."""
        self.studio.store.chat_update(self.owner, self.chat["id"], **fields)
        self.chat = dict(self.chat, **fields)

    # ---- подтверждения ----
    def ask(self, tool, summary, input_text, request_id=None, always_key=None, limit=4000, lines=0):
        """Показать карточку и ждать решения человека. -> True | False. Отмена и таймаут — отказ. limit=None: текст показывается целиком, без полосы прокрутки.
        lines — строк в команде: интерфейс показывает число и не уводит ленту к хвосту длинной команды."""
        rid = request_id or uuid.uuid4().hex[:10]
        waiter = {"event": threading.Event(), "decision": None, "always": False, "key": always_key or tool}
        iid = self.add("approval", tool=tool, summary=clip(summary, 500), input=input_text if limit is None else clip(input_text, limit), whole=limit is None, lines=lines,
                       status="pending", request_id=rid, always_label=always_key or tool)
        waiter["item"] = iid
        with self.lock:
            self.pending[rid] = waiter
        self.status = "ждёт подтверждения"
        deadline = time.monotonic() + TURN_ALLOW_TIMEOUT
        while not waiter["event"].is_set() and not self.stopped() and time.monotonic() < deadline:
            waiter["event"].wait(0.3)
        with self.lock:
            self.pending.pop(rid, None)
        allowed = waiter["decision"] is True and not self.stopped()
        self.set(iid, status="allowed" if allowed else "denied" if waiter["decision"] is False else "expired")
        self.status = "работает"
        if allowed and waiter["always"]:
            rules = list(self.studio.store.chat(self.owner, self.chat["id"]).get("always_allow") or [])
            if waiter["key"] not in rules:
                self.update_chat(always_allow=(rules + [waiter["key"]])[-50:])
        return allowed

    def decide(self, rid, allow, always=False):
        with self.lock:
            waiter = self.pending.get(rid)
            if not waiter:
                return False
            waiter["decision"], waiter["always"] = bool(allow), bool(always)
        waiter["event"].set()
        return True

    def preapproved(self, key):
        return key in (self.studio.store.chat(self.owner, self.chat["id"]).get("always_allow") or [])


def turn_risky(chat):
    """Ход исполняет на машине хаба или узла. Одно условие и для выдачи прав, и для запуска хода."""
    rows = chat.get("participants")
    uses_cli = any(isinstance(r, dict) and r.get("engine") in EXEC_ENGINES for r in rows) if isinstance(rows, list) else False
    return chat.get("mode") != "chat" or bool(chat.get("computer_node")) or uses_cli


def widens_rules(rows, chat):
    """Постоянные правила «разрешать всегда» расширяются: это снятие подтверждений в будущих ходах."""
    return isinstance(rows, list) and bool({str(x) for x in rows} - set(chat.get("always_allow") or []))


def default_settings():
    return {"effort_default": "", "effort_engine": {}, "effort_model": {}, "mode": "default", "team": None, "flows": [],
            "voice": {"rate": 1.0, "name": "", "auto_read": False, "lang": "ru-RU"}, "connectors": []}


def clean_level(value, name="effort"):
    value = "" if value is None else value
    if value != "" and value not in EFFORTS:
        raise StudioError("%s: неизвестный уровень усилия" % name)
    return value


def clean_settings(body, current):
    out = dict(default_settings(), **current)
    if "effort_default" in body:
        out["effort_default"] = clean_level(body["effort_default"])
    for key, pattern in (("effort_engine", ENGINE_RE), ("effort_model", re.compile(r"^[\w.\-:\[\]/]{1,120}$"))):
        if key in body:
            raw = body[key]
            if not isinstance(raw, dict) or len(raw) > 300:
                raise StudioError(key + ": объект до 300 записей")
            out[key] = {str(k): clean_level(v) for k, v in raw.items() if v and pattern.match(str(k))}
    if "mode" in body:
        if body["mode"] not in MODES:
            raise StudioError("Неизвестный режим")
        out["mode"] = body["mode"]
    if "voice" in body:
        v = body["voice"] if isinstance(body["voice"], dict) else {}
        rate = v.get("rate", 1.0)
        if isinstance(rate, bool) or not isinstance(rate, (int, float)) or not 0.5 <= rate <= 2:
            raise StudioError("Скорость голоса: 0.5–2")
        out["voice"] = {"rate": float(rate), "name": str(v.get("name") or "")[:120], "auto_read": v.get("auto_read") is True,
                        "lang": str(v.get("lang") or "ru-RU")[:12]}
    if "connectors" in body:
        out["connectors"] = clean_connectors(body["connectors"])
    return out


def is_link(link, ids):
    """Пара разных нейронов схемы. Типы проверяются первыми: список в месте id дал бы TypeError вместо отказа."""
    return isinstance(link, (list, tuple)) and len(link) == 2 and all(isinstance(x, str) and x in ids for x in link) and link[0] != link[1]


def clean_graph(rows, links, allowed):
    """Схема чата: нейроны (модель, усилие, роль, положение) и связи без циклов."""
    if not isinstance(rows, list) or len(rows) > MAX_SEATS:
        raise StudioError("В схеме до %d моделей" % MAX_SEATS)
    seats, ids = [], set()
    for row in rows:
        row = row if isinstance(row, dict) else {}
        pid, engine, model = str(row.get("id") or ""), str(row.get("engine") or ""), str(row.get("model") or "")
        if not re.fullmatch(r"[a-z0-9]{1,12}", pid) or pid in ids:
            raise StudioError("Некорректный идентификатор нейрона")
        if not ENGINE_RE.match(engine):
            raise StudioError("Неизвестный поставщик модели")
        if not allowed(engine):
            raise StudioError("Эта модель вам недоступна: %s" % engine[:90], 403)
        if model and not MODEL_RE.match(model):
            raise StudioError("Некорректное имя модели")
        place = [row.get("x", 0.5), row.get("y", 0.5)]
        if any(isinstance(v, bool) or not isinstance(v, (int, float)) or not 0 <= v <= 1 for v in place):
            raise StudioError("Положение нейрона: от 0 до 1")
        ids.add(pid)
        rec = {"id": pid, "engine": engine, "model": model, "effort": clean_level(row.get("effort")), "name": text_field(row.get("name") or engine, "name", 80),
               "role": text_field(row.get("role"), "role", 2000, True), "x": place[0], "y": place[1]}
        # Значения по умолчанию не хранятся: схема без своих настроек остаётся прежней записью.
        when, sees, home = row.get("when") or "every", row.get("sees") or "all", row.get("branch") or ""
        if when not in SEAT_WHEN or sees not in SEAT_SEES:
            raise StudioError("Неизвестная настройка нейрона")
        if home and not (isinstance(home, str) and BRANCH_RE.match(home)):
            raise StudioError("Некорректная ветка нейрона")
        rec.update({k: v for k, v, base in (("branch", home, ""), ("when", when, "every"), ("sees", sees, "all")) if v != base})
        seats.append(rec)
    if links is not None and not isinstance(links, list):
        raise StudioError("Некорректная связь схемы")
    pairs = []
    for link in links or []:
        if not is_link(link, ids):
            raise StudioError("Некорректная связь схемы")
        if list(link) not in pairs:
            pairs.append(list(link))
    done, rest = set(), set(ids)
    while rest:
        ready = {x for x in rest if all(src in done for src, dst in pairs if dst == x)}
        if not ready:
            raise StudioError("Связи образуют цикл")
        done |= ready
        rest -= ready
    return seats, pairs


def clean_branches(rows):
    if not isinstance(rows, list) or len(rows) > MAX_SEATS:
        raise StudioError("В схеме до %d веток" % MAX_SEATS)
    out, ids = [], set()
    for row in rows:
        row = row if isinstance(row, dict) else {}
        bid, rounds = row.get("id"), row.get("rounds", 1)
        if not isinstance(bid, str) or not BRANCH_RE.match(bid) or bid in ids:
            raise StudioError("Некорректный идентификатор ветки")
        if isinstance(rounds, bool) or not isinstance(rounds, int) or not 1 <= rounds <= MAX_ROUNDS:
            raise StudioError("Кругов в ветке: от 1 до %d" % MAX_ROUNDS)
        carry = row.get("carry") or "all"
        if carry not in ("all", "links"):
            raise StudioError("Неизвестный способ передачи ответов между кругами")
        ids.add(bid)
        out.append({"id": bid, "name": text_field(row.get("name") or "Ветка", "name", 60), "rounds": rounds, "carry": carry,
                    "stop": text_field(row.get("stop"), "stop", 80, True), "note": text_field(row.get("note"), "note", 1000, True)})
    return out


def clean_flow(body, current, allowed):
    """Режим работы целиком: схема, ветки и обратные связи. Ветки не соприкасаются: связь между ними не сохраняется."""
    current = current or {}
    seats, links = clean_graph(body.get("participants", current.get("participants")), body.get("links", current.get("links")), allowed)
    ids = {s["id"] for s in seats}
    branches = clean_branches(body["branches"] if "branches" in body else current.get("branches") or [])
    run = body.get("run", current.get("run") or "together")
    if run not in ("together", "queue"):
        raise StudioError("Порядок веток: вместе или по очереди")
    known = [b["id"] for b in branches]
    for seat in seats:
        seat.pop("branch", None) if not known else seat.update(branch=seat.get("branch") if seat.get("branch") in known else known[0])
    home = {s["id"]: s.get("branch", "") for s in seats}
    if any(home[a] != home[b] for a, b in links):
        raise StudioError("Ветки не соприкасаются: связь между ними невозможна")
    if "loops" in body:
        rows = body["loops"]
        if not isinstance(rows, list):
            raise StudioError("Некорректные обратные связи")
    else:                                   # нейрон убрали из схемы: его обратные связи уходят вместе с ним
        rows = [x for x in current.get("loops") or [] if x[0] in ids and x[1] in ids and home[x[0]] == home[x[1]] and list(x) not in links]
    loops = []
    for link in rows:
        if not is_link(link, ids) or list(link) in links:
            raise StudioError("Некорректная обратная связь")
        if home[link[0]] != home[link[1]]:
            raise StudioError("Ветки не соприкасаются: связь между ними невозможна")
        if list(link) not in loops:
            loops.append(list(link))
    runs = sum(b["rounds"] * sum(s.get("branch") == b["id"] for s in seats) for b in branches) if branches else len(seats)
    if runs > MAX_RUNS:
        raise StudioError("Не больше %d запусков моделей на сообщение, в схеме %d: уменьшите число кругов" % (MAX_RUNS, runs))
    return {"participants": seats, "links": links, "loops": loops, "branches": branches, "run": run}


FLOW_FIELDS = ("participants", "links", "loops", "branches", "run")


def clean_connectors(rows):
    if not isinstance(rows, list) or len(rows) > 30:
        raise StudioError("Коннекторы: список до 30 записей")
    out = []
    for row in rows:
        row = row if isinstance(row, dict) else {}
        name = str(row.get("name") or "")
        if not re.fullmatch(r"[A-Za-z0-9_\-]{1,40}", name):
            raise StudioError("Имя коннектора: латиница, цифры, _ и -")
        kind = row.get("type")
        rec = {"name": name, "type": kind, "enabled": row.get("enabled") is not False}
        if kind == "http":
            url = str(row.get("url") or "")
            if not re.fullmatch(r"https?://[^\s\"'<>]{3,300}", url):
                raise StudioError("Адрес коннектора: http(s)://…")
            rec["url"] = url
        elif kind == "stdio":
            command = str(row.get("command") or "")
            args = row.get("args") or []
            if not command or len(command) > 300 or not isinstance(args, list) or len(args) > 30 or not all(isinstance(a, str) and len(a) <= 300 for a in args):
                raise StudioError("Команда коннектора: строка и список аргументов")
            rec.update(command=command, args=args)
        else:
            raise StudioError("Тип коннектора: http или stdio")
        out.append(rec)
    return out


class Studio:
    def __init__(self, root, deps, runtime):
        self.root = Path(root)
        (self.root / "scratch").mkdir(parents=True, exist_ok=True)
        (self.root / "attachments").mkdir(exist_ok=True)
        shutil.rmtree(self.root / "run", ignore_errors=True)    # на старте ходов нет: остатки упавшего хаба с системным текстом не нужны
        (self.root / "run").mkdir(exist_ok=True)
        self.deps, self.runtime = deps, runtime
        self.store = StudioStore(self.root / "studio.sqlite3")
        self.store.recover()
        self.running = {}
        self.lock = threading.RLock()
        self.busy_paths = set()                 # папки проектов «прямо в папке», где сейчас идёт ход
        self.last = {}                          # чат -> снимок схемы последнего завершённого хода
        self.screens = {}
        self.own = runtime.OwnModels(self.root)
        self.cli = runtime.CliCatalog(self.root, deps.resolve_cli, deps.cli_env)
        self.registry = runtime.Registry(self.root / "registry")

    # ---- права ----
    def required(self, action, body, owner):
        """-> 'admin' | 'super' | 'stepup'. Исполнение на машине хаба, GUI и запросы хаба по заданным адресам — только супер-админ."""
        if action == "send":
            chat = self.store.chat(owner, str(body.get("chat_id") or ""))
            wanted = dict(chat, participants=body.get("participants") or chat.get("participants"), mode=body.get("mode") or chat.get("mode"),
                          computer_node=body.get("computer_node") or chat.get("computer_node"))
            return "stepup" if turn_risky(chat) or turn_risky(wanted) else "admin"
        if action == "chat_update":
            chat = self.store.chat(owner, str(body.get("id") or ""))
            return "stepup" if widens_rules(body.get("always_allow"), chat) or self.enters_direct(owner, chat, body) else "admin"
        if action == "project_update" and body.get("isolation") == "direct" and self.store.project(owner, str(body.get("id") or "")).get("isolation") != "direct":
            return "stepup"
        if action in ("approve", "models_refresh", "computer_last", "registry_sources", "skill_read", "go_catalog"):
            return "super"
        if action in ("computer", "computer_shot", "registry_toggle", "registry_import", "registry_delete", "skill_save", "command_save", "connectors_save", "connector_probe",
                      "own_save", "own_delete", "own_probe", "go_connect"):
            return "stepup"
        if action in ("project_create", "project_update") and (body.get("path") or body.get("new_repo")):
            return "stepup"
        return "admin"

    def enters_direct(self, owner, chat, body):
        """Чат переходит в проект «прямо в папке»: его режим и схема начинают работать в настоящей папке."""
        target = str(body.get("project_id") or "")
        return bool(target) and target != (chat.get("project_id") or "") and self.store.project(owner, target).get("isolation") == "direct"

    # ---- диспетчер ----
    def handle(self, action, body, ctx):
        fn = getattr(self, "act_" + action, None) if re.fullmatch(r"[a-z_]{1,40}", action or "") else None
        if fn is None:
            return 400, {"error": "неизвестное действие"}
        try:
            return 200, fn(body, ctx)
        except StudioError as exc:
            return exc.status, {"error": str(exc)}
        except sqlite3.Error:
            LOG.exception("studio storage")
            return 503, {"error": "Хранилище Студии недоступно"}
        except OSError as exc:
            LOG.exception("studio disk")
            return 500, {"error": "Ошибка диска: " + type(exc).__name__}

    def gate(self, ctx, action, args):
        """Ворота опасного исполнения хаба: kill-switch и событие danger_exec. Отказ — StudioError с кодом хаба."""
        denied = self.deps.gate({"channel": "code_ui", "node": "hub", "action": action, "args": args, "role": ctx["role"], "who": ctx.get("who", ""), "ip": ctx.get("ip", "")})
        if denied:
            raise StudioError(denied[1].get("message") or denied[1].get("error") or "Исполнение запрещено", denied[0])

    # ---- начальная загрузка ----
    def act_bootstrap(self, body, ctx):
        owner = ctx["owner"]
        settings = dict(default_settings(), **self.store.settings(owner))
        sup = self.deps.is_super(ctx["role"])
        with self.lock:
            running = {cid: t.status for cid, t in self.running.items() if t.owner == owner}
        return {"projects": self.store.projects(owner), "chats": self.store.chats(owner), "settings": settings, "running": running,
                "models": self.model_list(ctx), "modes": self.mode_list(ctx), "registry": self.registry.public(builtin_only=not sup), "own_models": self.own.public() if sup else [],
                "computer_nodes": self.deps.computer_nodes() if sup else [], "role": ctx["role"]}

    def mode_list(self, ctx):
        out = [{"id": "chat", "name": "Разговор", "hint": "Только ответ, без инструментов"}]
        if self.deps.is_super(ctx["role"]):
            out[0]["hint"] = "Только ответ. Из инструментов модель может лишь загрузить скилл"
            out += [{"id": "plan", "name": "Только чтение", "hint": "Читает файлы и планирует, ничего не меняет"},
                    {"id": "default", "name": "Спрашивать", "hint": "Правки и команды — после подтверждения"},
                    {"id": "acceptEdits", "name": "Принимать правки", "hint": "Файлы правит сам, команды подтверждаете"}]
        if ctx["role"] == "dev_admin":
            out.append({"id": "bypass", "name": "Без подтверждений", "hint": "Всё сразу, роль DevAdmin"})
        return out

    def model_list(self, ctx, refresh=True):
        """Все модели хаба на равных: узлы кластера, свои по адресу, облако, CLI-клиенты. refresh=False — без фонового обновления каталога CLI."""
        out = []
        sup = self.deps.is_super(ctx["role"])
        for key, cfg in self.deps.nodes().items():
            if cfg.get("enabled", True):
                out.append({"engine": "node:" + key, "name": cfg.get("name") or key, "side": "local", "model": "", "label": cfg.get("model") or "Модель узла",
                            "ready": cfg.get("status", "online") != "offline", "efforts": ["low", "medium", "high"], "vision": True, "color": cfg.get("color", ""), "avatar": cfg.get("avatar", "")})
        for row in self.own.public():
            if row["go"] and not sup:           # подписка владельца: как и Sky, расходуется и видит данные только с его разрешения
                continue
            out.append({"engine": "own:" + row["id"], "name": row["name"], "side": row["plan"] or "own", "model": "", "label": row.get("model") or "Модель сервера", "ready": True,
                        "efforts": row.get("efforts") or [], "vision": row.get("vision", False), "color": row.get("color", ""), "avatar": ""})
        for agent in self.deps.sky_agents(ctx["role"]):
            out.append({"engine": "sky:" + agent["id"], "name": agent.get("name") or agent["id"], "side": "cloud", "model": "", "label": agent.get("model") or "Модель карточки",
                        "ready": bool(agent.get("ready", True)), "why": agent.get("why", ""), "efforts": agent.get("efforts") or [], "vision": False, "color": "", "avatar": ""})
        if sup:
            for cli, title in (("claude", "Claude"), ("codex", "Codex")):
                ready = bool(self.deps.resolve_cli(cli))
                rows = self.cli.models(cli, refresh and not self.deps.halted()) or [{"id": "", "name": "Модель по умолчанию", "efforts": ["low", "medium", "high"]}]
                login = {}
                if cli == "claude":             # authed — вход подтверждён. Клиент ещё не ответил: не подтверждён, но и не истёк, готовность решает программа
                    known = self.cli.authed()
                    login["authed"] = known is True
                    if ready and known is False:
                        ready, login["why"] = False, "истёк вход: выполните claude auth login"
                for row in rows:
                    out.append({"engine": "cli:" + cli, "name": title + " · " + row["name"], "side": "cli", "model": row["id"], "label": row["name"], "ready": ready,
                                "efforts": row.get("efforts") or [], "vision": True, "color": "", "avatar": "", "text_only": cli == "codex", **login})
        return out

    def act_models_refresh(self, body, ctx):
        self.gate(ctx, "studio_models", {})      # опрос запускает клиентов CLI
        self.cli.refresh()
        return {"models": self.model_list(ctx)}

    # ---- проекты ----
    def clean_project(self, body, ctx, current=None):
        current = dict(current or {})
        out = {"name": text_field(body.get("name", current.get("name")), "name", 120),
               "description": text_field(body.get("description", current.get("description", "")), "description", 2000, True),
               "instructions": text_field(body.get("instructions", current.get("instructions", "")), "instructions", 20000, True),
               "participants": current.get("participants") or [], "links": current.get("links") or [], "loops": current.get("loops") or [], "branches": current.get("branches") or [],
               "run": current.get("run") or "together", "mode": current.get("mode", ""),
               "path": current.get("path", ""), "ws_id": current.get("ws_id", ""), "isolation": current.get("isolation", "worktree"),
               "disabled_skills": current.get("disabled_skills") or []}
        if "disabled_skills" in body:
            rows = body["disabled_skills"]
            if not isinstance(rows, list) or len(rows) > MAX_OFF_SKILLS or not all(isinstance(x, str) and SKILL_RE.match(x) for x in rows):
                raise StudioError("Некорректный список выключенных скиллов")
            out["disabled_skills"] = sorted(set(rows))
        if any(key in body for key in FLOW_FIELDS):
            out.update(clean_flow(body, out, self.is_allowed_engine(ctx)))
        if "mode" in body:
            if body["mode"] and body["mode"] not in MODES:
                raise StudioError("Неизвестный режим")
            out["mode"] = body["mode"] or ""
        if "isolation" in body:
            if body["isolation"] not in ("worktree", "direct"):
                raise StudioError("Изоляция: worktree или direct")
            out["isolation"] = body["isolation"]
        if out["isolation"] == "direct" and not self.deps.is_super(ctx["role"]):
            raise StudioError("Работа прямо в папке доступна только супер-админу", 403)
        if body.get("new_repo") or body.get("path"):
            self.gate(ctx, "studio_project_repo", {"path": str(body.get("path") or body.get("parent") or "")})
        if body.get("new_repo"):
            ws = self.deps.create_repo(out["name"], str(body.get("parent") or ""))
            out.update(path=ws["path"], ws_id=ws["id"])
        elif body.get("path"):
            ws = self.deps.attach_repo(str(body["path"]))
            out.update(path=ws["path"], ws_id=ws["id"])
        if out["isolation"] == "direct" and out["path"] and self.deps.is_hub_repo(out["path"]):
            raise StudioError("Репозиторий самого хаба меняется только через отдельную рабочую копию (AGENTS.md)")
        return out

    def is_allowed_engine(self, ctx):
        """Модель, доступная этой роли. Sky — только карточки с transport api: клиент CLI и агент NeuroLaB исполняют на хабе."""
        def allowed(engine):
            kind, _, name = engine.partition(":")
            if kind == "cli":
                return self.deps.is_super(ctx["role"])
            if kind == "sky":
                return any(a["id"] == name for a in self.deps.sky_agents(ctx["role"]))
            if kind == "own":
                return any(r["id"] == name and (self.deps.is_super(ctx["role"]) or not r["go"]) for r in self.own.public())
            return True
        return allowed

    def act_project_create(self, body, ctx):
        return {"project": self.store.project_save(ctx["owner"], "", self.clean_project(body, ctx))}

    def require_idle_project(self, owner, pid):
        """Вызывать под self.lock. Ход работает со снимком проекта: папка, изоляция и сам проект под ним не меняются."""
        if any(t.owner == owner and t.chat.get("project_id") == pid for t in self.running.values()):
            raise StudioError("В проекте идёт работа: сначала остановите её", 409)

    def act_project_update(self, body, ctx):
        owner, pid = ctx["owner"], str(body.get("id") or "")
        current = self.store.project(owner, pid)
        if body.get("isolation") == "direct" and current.get("isolation") != "direct" and ctx.get("need") != "stepup":
            raise StudioError("stepup_required", 403)
        with self.lock:                         # до создания репозитория: заведомый отказ не должен оставлять следов
            self.require_idle_project(owner, pid)
        clean = self.clean_project(body, ctx, current)
        with self.lock:                         # проверка и запись атомарны относительно регистрации хода в act_send
            self.require_idle_project(owner, pid)
            before = self.store.project(owner, pid)
            moved = any(clean.get(key) != before.get(key) for key in ("isolation", "path", "ws_id"))
            return {"project": self.store.project_save(owner, pid, clean, moved)}

    def act_project_delete(self, body, ctx):
        owner, pid = ctx["owner"], str(body.get("id") or "")
        with self.lock:
            self.require_idle_project(owner, pid)
            self.store.project_delete(owner, pid)
        return {"status": "ok"}

    # ---- чаты ----
    def default_team(self, ctx, settings):
        """Без умолчания в пользу поставщика: последняя схема владельца, иначе первая готовая модель, начиная с локальных."""
        if settings.get("team"):
            return settings["team"]
        ready = [m for m in self.model_list(ctx) if m["ready"]]
        if not ready:
            return {"participants": [], "links": []}
        return {"participants": [{"id": uuid.uuid4().hex[:8], "engine": ready[0]["engine"], "model": ready[0]["model"], "name": ready[0]["name"], "effort": "", "role": "", "x": 0.5, "y": 0.4}], "links": []}

    def act_chat_create(self, body, ctx):
        owner, pid = ctx["owner"], str(body.get("project_id") or "")
        settings = dict(default_settings(), **self.store.settings(owner))
        project = self.store.project(owner, pid) if pid else {}
        flow = project if project.get("participants") else self.default_team(ctx, settings)
        if body.get("participants"):
            flow = clean_flow(dict(body, links=body.get("links") or []), {}, self.is_allowed_engine(ctx))
        modes = [m["id"] for m in self.mode_list(ctx)]
        mode = project.get("mode") or settings["mode"]
        chat = dict({key: flow[key] for key in FLOW_FIELDS if key in flow}, mode=mode if mode in modes else "chat", computer_node="", session_id="", always_allow=[], disabled_servers=[])
        return {"chat": self.store.chat_create(owner, pid, text_field(body.get("title") or "Новый чат", "title", 200), chat)}

    def act_chat_update(self, body, ctx):
        owner, cid = ctx["owner"], str(body.get("id") or "")
        title = text_field(body["title"], "title", 200) if "title" in body else None
        with self.lock:                         # перенос в другой проект и регистрация хода в act_send не пересекаются
            current = self.store.chat(owner, cid)
            project_id = None
            if "project_id" in body:
                project_id = str(body["project_id"] or "")
                if project_id:
                    self.store.project(owner, project_id)
                if project_id != (current.get("project_id") or ""):
                    if cid in self.running:     # ход работает в папке прежнего проекта, его карточка и сессия относятся к ней
                        raise StudioError("В этом чате идёт работа: сначала остановите её", 409)
                    if current.get("session_id"):
                        raise StudioError("Чат уже работает в ветке своего проекта: создайте новый чат", 409)
                if self.enters_direct(owner, current, body) and ctx.get("need") != "stepup":
                    raise StudioError("stepup_required", 403)
            fields = self.clean_options(body, ctx, current)
            if project_id is not None and project_id != (current.get("project_id") or ""):
                fields["always_allow"] = []     # разрешения давались для прежней папки
            return {"chat": self.store.chat_update(owner, cid, title=title, project_id=project_id, **fields)}

    def clean_options(self, body, ctx, current):
        fields = {}
        if any(key in body for key in FLOW_FIELDS):
            fields.update(clean_flow(body, current, self.is_allowed_engine(ctx)))
        if "mode" in body:
            if body["mode"] not in [m["id"] for m in self.mode_list(ctx)]:
                raise StudioError("Этот режим недоступен вашей роли", 403)
            fields["mode"] = body["mode"]
        if "computer_node" in body:
            node = str(body["computer_node"] or "")
            if node and not self.deps.is_super(ctx["role"]):
                raise StudioError("Управление компьютером доступно только супер-админу", 403)
            if node and node not in {n["key"] for n in self.deps.computer_nodes()}:
                raise StudioError("Управление компьютером на этом узле выключено")
            fields["computer_node"] = node
        if "disabled_servers" in body:
            rows = body["disabled_servers"]
            if not isinstance(rows, list) or len(rows) > 100 or not all(isinstance(x, str) and SERVER_RE.match(x) for x in rows):
                raise StudioError("Некорректный список коннекторов")
            fields["disabled_servers"] = rows
        if "always_allow" in body:
            rows = body["always_allow"]
            if not isinstance(rows, list) or len(rows) > 50 or not all(isinstance(x, str) and len(x) <= 160 for x in rows):
                raise StudioError("Некорректный список разрешений")
            if widens_rules(rows, current) and ctx.get("need") != "stepup":
                raise StudioError("stepup_required", 403)
            fields["always_allow"] = rows
        return fields

    def act_team_save(self, body, ctx):
        """Запомнить схему чата как схему новых чатов."""
        owner, team = ctx["owner"], clean_flow(body, {}, self.is_allowed_engine(ctx))
        with self.lock:                         # настройки читаются и пишутся целиком: два сохранения не должны затереть друг друга
            settings = dict(default_settings(), **self.store.settings(owner))
            settings["team"] = team
            return {"settings": self.store.settings_save(owner, settings)}

    def act_flow_save(self, body, ctx):
        """Библиотека режимов владельца. Имя уникально: сохранение под тем же именем заменяет режим."""
        owner, name = ctx["owner"], text_field(body.get("name"), "name", 60)
        flow = clean_flow(body, {}, self.is_allowed_engine(ctx))
        with self.lock:
            settings = dict(default_settings(), **self.store.settings(owner))
            rows, old = list(settings["flows"]), next((x for x in settings["flows"] if x["name"] == name), None)
            if not old and len(rows) >= MAX_FLOWS:
                raise StudioError("В библиотеке до %d режимов" % MAX_FLOWS)
            row = dict(flow, id=old["id"] if old else uuid.uuid4().hex[:8], name=name)
            settings["flows"] = [row if x is old else x for x in rows] if old else rows + [row]
            return {"settings": self.store.settings_save(owner, settings)}

    def act_flow_delete(self, body, ctx):
        owner, fid = ctx["owner"], str(body.get("id") or "")
        with self.lock:
            settings = dict(default_settings(), **self.store.settings(owner))
            settings["flows"] = [x for x in settings["flows"] if x["id"] != fid]
            return {"settings": self.store.settings_save(owner, settings)}

    def act_chat_delete(self, body, ctx):
        cid = str(body.get("id") or "")
        with self.lock:                         # проверка и удаление атомарны: act_send регистрирует ход под этим же локом
            chat = self.store.chat(ctx["owner"], cid)
            if cid in self.running:
                raise StudioError("Сначала остановите работу чата", 409)
            self.store.chat_delete(ctx["owner"], cid)
        for folder in ("attachments", "scratch"):
            shutil.rmtree(self.root / folder / cid, ignore_errors=True)
        with self.lock:
            self.screens.pop(cid, None)
            self.last.pop(cid, None)
        # Ветка worktree остаётся: это работа пользователя, её судьбу решает вкладка «Код». session_id — чтобы интерфейс мог её предложить.
        return {"status": "ok", "session_id": chat.get("session_id") or ""}

    def act_poll(self, body, ctx):
        cid = str(body.get("chat_id") or "")
        items, rev = self.store.items(ctx["owner"], cid, body.get("after", 0))
        with self.lock:
            turn = self.running.get(cid)
            state = {"seats": dict(turn.seats), "flows": dict(turn.flows), "rounds": dict(turn.rounds)} if turn else self.last.get(cid) or {"seats": {}, "flows": {}}
            others = [{"id": key, "status": t.status} for key, t in self.running.items() if t.owner == ctx["owner"]]
        return {"items": items, "rev": rev, "running": bool(turn), "status": turn.status if turn else "", "seats": dict(state["seats"]), "flows": dict(state["flows"]), "rounds": dict(state.get("rounds") or {}),
                "running_chats": others, "chat": self.store.chat(ctx["owner"], cid), "screen_at": (self.screens.get(cid) or {}).get("at", 0)}

    # ---- ход ----
    def act_send(self, body, ctx):
        owner, cid = ctx["owner"], str(body.get("chat_id") or "")
        chat = self.store.chat(owner, cid)
        if "always_allow" in body:              # запись полей здесь идёт вне self.lock: сброс правил при смене папки был бы перезаписан
            raise StudioError("Правила «разрешать всегда» меняются только через chat_update")
        text = text_field(body.get("text"), "text", MAX_TEXT, bool(body.get("files")))
        fields = self.clean_options(body, ctx, chat)
        self.require_stepup(dict(chat, **fields), ctx)      # права выданы по одному чтению чата, запускается другое: режим могли переключить между ними
        if fields:
            chat = self.store.chat_update(owner, cid, **fields)
            self.require_stepup(chat, ctx)
        rows = chat.get("participants") or []
        if not rows:
            raise StudioError("Добавьте в схему чата хотя бы одну модель")
        allowed = self.is_allowed_engine(ctx)
        refused = next((r["engine"] for r in rows if not allowed(r["engine"])), None)
        if refused:                             # схема могла устареть: карточку Sky сменили на клиент CLI, свою модель удалили
            raise StudioError("Эта модель вам недоступна: %s" % refused[:90], 403)
        if chat.get("mode") not in [m["id"] for m in self.mode_list(ctx)]:      # область чатов общая на всех супер-админов, режим — нет
            raise StudioError("Этот режим недоступен вашей роли", 403)
        files = self.deps.resolve_files(body.get("files") or [], ctx)
        if len(files) > MAX_FILES:
            raise StudioError("Не больше %d файлов в сообщении" % MAX_FILES)
        with self.lock:                         # удаление и перенос чата, смена проекта идут под этим же локом: ход не стартует на удалённом чате и чужой папке
            fresh = self.store.chat(owner, cid)
            if fresh.get("project_id") != chat.get("project_id"):
                raise StudioError("Чат перенесён в другой проект: отправьте сообщение ещё раз", 409)
            chat = dict(chat, session_id=fresh.get("session_id") or "")     # режим и схема остаются из проверенного снимка, папка — свежая
            project = self.store.project(owner, chat["project_id"]) if chat.get("project_id") else {}
            if cid in self.running:
                raise StudioError("В этом чате уже идёт работа", 409)
            if len(self.running) >= MAX_RUNNING:
                raise StudioError("Одновременно работает не больше %d чатов" % MAX_RUNNING, 429)
            if not self.deps.is_super(ctx["role"]) and sum(not self.deps.is_super(x.role) for x in self.running.values()) >= ADMIN_RUNNING:
                raise StudioError("Одновременно работает не больше %d чатов обычных админов" % ADMIN_RUNNING, 429)
            if turn_risky(chat):
                self.gate(ctx, "studio_turn", {"chat": cid})
            busy = ""
            if project.get("path") and project.get("isolation") == "direct" and chat.get("mode") != "chat":
                busy = os.path.normcase(os.path.realpath(project["path"]))
                if busy in self.busy_paths:
                    raise StudioError("В этой папке проекта уже идёт работа другого чата", 409)
                self.busy_paths.add(busy)
            turn = Turn(self, chat, project, ctx, text, files)
            turn.busy_path = busy
            self.running[cid] = turn
        try:
            turn.add("user", text=text, files=[{k: f.get(k) for k in ("id", "name", "size", "kind")} for f in files], voice=body.get("voice") is True)
            if chat["title"] == "Новый чат" and text:
                turn.update_chat(title=re.sub(r"\s+", " ", text)[:60])
            threading.Thread(target=self.run_turn, args=(turn,), daemon=True, name="studio-turn").start()
        except BaseException:
            with self.lock:
                self.running.pop(cid, None)
                self.busy_paths.discard(turn.busy_path)
            raise
        self.deps.audit("studio_turn", ctx.get("ip", ""), "%s: %d моделей, %d симв." % (cid, len(rows), len(text)), ctx["role"])
        return {"status": "started", "turn": turn.id}

    @staticmethod
    def require_stepup(chat, ctx):
        if turn_risky(chat) and ctx.get("need") != "stepup":
            raise StudioError("stepup_required", 403)

    def run_turn(self, t):
        try:
            self.prepare(t)
            self.runtime.run_graph(self, t)
        except StudioError as exc:
            t.error(str(exc))
        except Exception as exc:
            LOG.exception("studio turn")
            t.error("Внутренняя ошибка хода: " + type(exc).__name__)
        finally:
            for rid in list(t.pending):
                t.decide(rid, False)
            t.finished.set()
            if t.owns_session:
                t.session.agent_running = False
            with self.lock:
                self.running.pop(t.chat["id"], None)
                self.busy_paths.discard(t.busy_path)
                self.last[t.chat["id"]] = self.final_state(t)

    @staticmethod
    def final_state(t):
        """Снимок схемы для интерфейса после хода: ничего не остаётся в рабочем состоянии, даже если ход оборвался исключением."""
        idle = "done" if t.stopped() else "error"
        return {"seats": {key: idle if value in ("wait", "think", "tool") else value for key, value in t.seats.items()},
                "flows": {key: "done" if value == "signal" else value for key, value in t.flows.items()}, "rounds": dict(t.rounds)}

    def prepare(self, t):
        chat = t.chat
        t.settings = dict(default_settings(), **self.store.settings(t.owner))
        t.mode, t.computer_node = chat.get("mode") or "chat", chat.get("computer_node") or ""
        # Реестр — личные скиллы и команды супер-админа: обычному админу `/имя` не раскрывается.
        t.prompt, t.skill_note = self.registry.expand(t.text, t.project.get("disabled_skills") or ()) if self.deps.is_super(t.role) else (t.text, "")
        t.cwd, session = self.workdir(t)
        if session is not None:
            with session.lock:
                if session.agent_running or getattr(session, "manual_running", False):
                    raise StudioError("В рабочей сессии уже идёт другая работа")
                session.agent_running = True
                session.cancel.clear()
            t.session, t.owns_session = session, True
            threading.Thread(target=self.link_session, args=(t,), daemon=True, name="studio-link").start()
        t.attach_dir, t.attachments = self.materialize(t)

    @staticmethod
    def link_session(t):
        """Стоп вкладки «Код» ставит session.cancel: перевести его в t.cancel, на котором ждут поставщики и команды."""
        while not t.finished.wait(0.2):
            if t.session.cancel.is_set():
                t.status = "останавливается"
                t.cancel.set()
                return

    def resolve_effort(self, row, settings):
        """Порядок: нейрон → модель → поставщик → общий уровень → умолчание модели."""
        engine, model = row.get("engine") or "", row.get("model") or ""
        for level in (row.get("effort"), settings["effort_model"].get(engine + "/" + model), settings["effort_engine"].get(engine), settings["effort_default"]):
            if level:
                return self.fit_effort(engine, model, level)
        return ""

    def fit_effort(self, engine, model, level):
        """Уровень выше поддерживаемого опускается до ближайшего допустимого: модель не отвергает запрос."""
        rows = [m for m in self.model_list({"role": "super_admin"}, refresh=False) if m["engine"] == engine]
        if not rows:                            # поставщика нет в каталоге (ещё не загрузился): уровень нейрона не теряем
            return level
        exact = next((m for m in rows if m["model"] == model), None)
        allowed = exact["efforts"] if exact else [e for e in EFFORTS if any(e in m["efforts"] for m in rows)]
        if not allowed:
            return ""
        if level in allowed:
            return level
        ranked = [x for x in EFFORTS[:EFFORTS.index(level)] if x in allowed]
        return ranked[-1] if ranked else allowed[0]

    def scratch(self, cid):
        path = self.root / "scratch" / cid
        path.mkdir(parents=True, exist_ok=True)
        return path

    def chat_place(self, chat, project):
        """Единственный выбор папки чата, для хода и для панелей. -> (папка, сессия кода | None). Проект «прямо в папке» — его папка, сессия — только
        своего репозитория: от старой ветки ход и панели разошлись бы по разным папкам."""
        if project.get("path") and project.get("isolation") == "direct":
            return Path(project["path"]), None
        sid = chat.get("session_id") or ""
        session = self.deps.code_session(sid) if sid and project.get("ws_id") else None
        if session is not None and session.rec.get("ws_id") == project["ws_id"]:
            return session.wt, session
        return self.scratch(chat["id"]), None

    def workdir(self, t):
        """-> (рабочая папка, сессия кода | None). Проект с репозиторием — своя ветка worktree на чат; без него — черновая папка чата.
        «Разговор» не занимает ветку: инструментов у него нет, а сессия могла бы работать во вкладке «Код»."""
        project, chat = t.project, t.chat
        folder, session = self.chat_place(chat, project)
        if chat.get("mode") == "chat":
            return str(folder if session is None else self.scratch(chat["id"])), None
        if session is None and project.get("ws_id") and project.get("isolation") != "direct":
            session = self.deps.code_session_create(project["ws_id"], chat["title"])
            t.update_chat(session_id=session.id)
            folder = session.wt
        return str(folder), session

    def materialize(self, t):
        if not t.files:
            return None, []
        folder = self.root / "attachments" / t.chat["id"]
        folder.mkdir(parents=True, exist_ok=True)
        out = []
        for meta in t.files:
            source = self.deps.file_path(meta["id"])
            if not source or not Path(source).is_file():
                t.notice("Файл недоступен: " + str(meta.get("name")))
                continue
            name = re.sub(r"[^\w.\-() Ѐ-ӿ]+", "_", os.path.basename(meta.get("name") or "file"))[:120] or "file"
            target = folder / (meta["id"] + "_" + name)
            if not target.exists():
                shutil.copyfile(source, target)
            out.append(dict(meta, path=str(target)))
        return folder, out

    def system_text(self, t, context="", skill=True):
        parts = ["Ты работаешь в Студии разработки BlackFox AI Workstation. Рабочая папка: %s. Отвечай на языке пользователя." % t.cwd, ARTIFACT_RULES]
        if t.project.get("instructions"):
            parts.append("Инструкции проекта «%s»:\n%s" % (t.project.get("name", ""), t.project["instructions"]))
        if t.skill_note and skill:
            parts.append("Пользователь вызвал скилл. Следуй инструкции:\n" + t.skill_note)
        if context:
            parts.append(context)
        return "\n\n".join(parts)

    def finish_text(self, t, text):
        """Итог ответа: вынуть артефакты, записать их и вернуть (текст с метками, список меток).
        Кнопку интерфейс ставит только по этому списку: такой же текст модель может написать сама."""
        clean, found = extract_artifacts(text)
        arts = []
        for i, art in enumerate(found):
            try:
                record = self.store.artifact_put(t.owner, t.chat["id"], t.chat.get("project_id") or "", art["title"], art["kind"], art["content"], art["lang"])
            except StudioError as exc:
                t.notice("Артефакт не сохранён: %s" % exc)
                clean = clean.replace("⟦artifact:%d⟧" % i, "")
                continue
            mark = "⟦a:%s:%d:%s⟧" % (record["id"], record["version"], record["title"].replace("⟧", " "))
            clean = clean.replace("⟦artifact:%d⟧" % i, mark)
            arts.append({"mark": mark, "id": record["id"], "version": record["version"], "title": record["title"]})
        return clean, arts

    def act_stop(self, body, ctx):
        cid = str(body.get("chat_id") or "")
        with self.lock:
            turn = self.running.get(cid)
        if turn is None or turn.owner != ctx["owner"]:
            turn = None
            self.store.chat(ctx["owner"], cid)  # 404 чужому и несуществующему; идущий ход останавливается и без строки чата
        if turn:
            turn.cancel.set()
            if turn.session is not None:
                turn.session.cancel.set()
            turn.status = "останавливается"
        return {"status": "ok", "running": bool(turn)}

    def act_approve(self, body, ctx):
        cid = str(body.get("chat_id") or "")
        self.store.chat(ctx["owner"], cid)
        with self.lock:
            turn = self.running.get(cid)
        rid = str(body.get("request_id") or "")
        if not turn or not turn.decide(rid, body.get("allow") is True, body.get("always") is True):
            raise StudioError("Запрос уже не ожидает ответа", 404)
        self.deps.audit("studio_approve" if body.get("allow") is True else "studio_deny", ctx.get("ip", ""), "%s %s" % (cid, rid), ctx["role"])
        return {"status": "ok"}

    def halt(self):
        """Kill-switch: остановить все ходы."""
        with self.lock:
            turns = list(self.running.values())
        for turn in turns:
            turn.cancel.set()
            if turn.session is not None:
                turn.session.cancel.set()
        return len(turns)

    # ---- артефакты ----
    def act_artifact_list(self, body, ctx):
        return {"artifacts": self.store.artifacts(ctx["owner"], str(body.get("chat_id") or ""), str(body.get("project_id") or ""))}

    def act_artifact_get(self, body, ctx):
        version = body.get("version")
        if version not in (None, "", 0) and (type(version) is not int or version < 1):
            raise StudioError("version: положительное целое")
        return {"artifact": self.store.artifact_get(ctx["owner"], str(body.get("id") or ""), version)}

    def act_artifact_save(self, body, ctx):
        cid = str(body.get("chat_id") or "")
        chat = self.store.chat(ctx["owner"], cid)
        content = body.get("content")
        if not isinstance(content, str):
            raise StudioError("content: строка")
        return {"artifact": self.store.artifact_put(ctx["owner"], cid, chat.get("project_id") or "", body.get("title"), body.get("type") or "text",
                                                    content, str(body.get("lang") or "")[:30])}

    def act_artifact_delete(self, body, ctx):
        self.store.artifact_delete(ctx["owner"], str(body.get("id") or ""))
        return {"status": "ok"}

    # ---- настройки ----
    def act_settings_save(self, body, ctx):
        owner = ctx["owner"]
        if "connectors" in body:
            raise StudioError("Коннекторы меняются отдельным действием")
        with self.lock:
            return {"settings": self.store.settings_save(owner, clean_settings(body, self.store.settings(owner)))}

    def act_connectors_save(self, body, ctx):
        owner = ctx["owner"]
        with self.lock:
            settings = clean_settings({"connectors": body.get("connectors")}, self.store.settings(owner))
            saved = self.store.settings_save(owner, settings)
        self.deps.audit("studio_connectors", ctx.get("ip", ""), "%d шт." % len(settings["connectors"]), ctx["role"])
        return {"settings": saved}

    def act_connector_probe(self, body, ctx):
        row = clean_connectors([body.get("connector")])[0]
        command = jdump([row["command"], row["args"]]) if row["type"] == "stdio" else ""
        if command:                             # запуск команды: те же ворота, что у хода
            self.gate(ctx, "studio_connector_probe", {"command": command})
        mark = hashlib.sha256(command.encode("utf-8", "replace")).hexdigest()[:12] if command else ""
        self.deps.audit("studio_connector_probe", ctx.get("ip", ""), " ".join(x for x in (row["name"], row["type"], mark) if x), ctx["role"])
        return self.runtime.mcp.probe(row)

    # ---- свои модели ----
    def act_own_save(self, body, ctx):
        row = self.own.save(body)
        self.deps.audit("studio_own_model", ctx.get("ip", ""), "%s %s" % (row["id"], urllib.parse.urlsplit(row["url"]).hostname), ctx["role"])
        return {"own_models": self.own.public(), "models": self.model_list(ctx)}

    def act_own_delete(self, body, ctx):
        self.own.delete(str(body.get("id") or ""))
        return {"own_models": self.own.public(), "models": self.model_list(ctx)}

    def act_own_probe(self, body, ctx):
        return self.own.probe(body.get("url"), str(body.get("key") or ""), str(body.get("id") or ""))

    def act_go_catalog(self, body, ctx):
        plan = str(body.get("plan") or "go")
        return {"catalog": self.own.go_catalog(plan), "connected": [r["model"] for r in self.own.public() if r["plan"] == plan]}

    def act_go_connect(self, body, ctx):
        plan = str(body.get("plan") or "go")
        rows = self.own.go_connect(body.get("key"), body.get("models"), plan)
        self.deps.audit("studio_go_connect", ctx.get("ip", ""), "%s models: %d" % (plan[:8], len(rows)), ctx["role"])
        return {"own_models": self.own.public(), "models": self.model_list(ctx)}

    # ---- реестр ----
    def act_registry_toggle(self, body, ctx):
        self.registry.toggle(str(body.get("key") or ""), body.get("enable") is True)
        return {"registry": self.registry.public()}

    def act_skill_save(self, body, ctx):
        self.registry.save_skill(body.get("name"), body.get("description"), body.get("body"))
        return {"registry": self.registry.public()}

    def act_command_save(self, body, ctx):
        self.registry.save_command(body.get("name"), body.get("description"), body.get("body"))
        return {"registry": self.registry.public()}

    def act_registry_delete(self, body, ctx):
        self.registry.delete(str(body.get("kind") or ""), str(body.get("name") or ""))
        return {"registry": self.registry.public()}

    def act_skill_read(self, body, ctx):
        return self.deps.guard(lambda: self.registry.view(str(body.get("name") or ""), body.get("path")))

    def act_registry_sources(self, body, ctx):
        return {"sources": self.registry.sources(self.store.projects(ctx["owner"]))}

    def act_registry_import(self, body, ctx):
        kind, mark = str(body.get("id") or ""), str(body.get("id"))[:80]
        if kind == "folder":
            result, mark = self.registry.import_folder(body.get("path")), "folder " + str(body.get("path"))[:200]
        elif kind == "archive":
            fid = str(body.get("file_id") or "")
            meta = self.deps.resolve_files([fid], ctx)[0]       # чужое вложение: отказ здесь
            result, mark = self.registry.import_archive(self.deps.file_path(fid) or "", meta.get("name") or "архив"), "archive " + fid[:40]
        else:
            result = self.registry.import_source(kind, self.store.projects(ctx["owner"]))
        self.deps.audit("studio_import", ctx.get("ip", ""), "%s: %d файлов" % (mark, result["copied"]), ctx["role"])
        return dict(result, registry=self.registry.public())

    # ---- файлы рабочей папки чата ----
    def chat_folder(self, ctx, cid):
        chat = self.store.chat(ctx["owner"], cid)
        project = self.store.project(ctx["owner"], chat["project_id"]) if chat.get("project_id") else {}
        folder, session = self.chat_place(chat, project)
        return session if session is not None else self.deps.folder_session(cid, folder)

    def act_files_tree(self, body, ctx):
        session = self.chat_folder(ctx, str(body.get("chat_id") or ""))
        try:
            return self.deps.guard(lambda: dict(session.tree(body.get("path", "")), root=str(session.wt)))
        except OSError as exc:
            raise StudioError("Папка недоступна: " + type(exc).__name__) from None

    def act_files_read(self, body, ctx):
        session = self.chat_folder(ctx, str(body.get("chat_id") or ""))
        return self.deps.guard(lambda: session.read(body.get("path"), body.get("offset", 1), body.get("limit", 3000)))

    def act_changes(self, body, ctx):
        session = self.chat_folder(ctx, str(body.get("chat_id") or ""))
        if not session.rec.get("branch"):
            return {"available": False, "diff": ""}
        return self.deps.guard(lambda: dict(session.diff(), available=True, session_id=session.id, files=session.status(), branch=session.rec.get("branch", "")))

    # ---- компьютер ----
    def act_computer_shot(self, body, ctx):
        cid = str(body.get("chat_id") or "")
        self.store.chat(ctx["owner"], cid)
        node = str(body.get("node_key") or "")
        out = self.computer(node, "screenshot", {}, ctx["role"], ctx.get("who", ""))
        self.screens[cid] = {"at": time.time(), "image": out.get("image", ""), "node": node, "width": out.get("width"), "height": out.get("height")}
        return dict(out, at=self.screens[cid]["at"])

    def act_computer_last(self, body, ctx):
        cid = str(body.get("chat_id") or "")
        self.store.chat(ctx["owner"], cid)
        return dict(self.screens.get(cid) or {"at": 0})

    def act_computer(self, body, ctx):
        cid = str(body.get("chat_id") or "")
        self.store.chat(ctx["owner"], cid)
        args = body.get("args") if isinstance(body.get("args"), dict) else {}
        return self.computer(str(body.get("node_key") or ""), str(body.get("op") or ""), args, ctx["role"], ctx.get("who", ""))

    def computer(self, node, op, args, role, who):
        if node not in {n["key"] for n in self.deps.computer_nodes()}:
            raise StudioError("Управление компьютером на этом узле выключено", 403)
        if op not in ("screenshot", "click", "type", "key", "move", "scroll", "drag"):
            raise StudioError("Неизвестное действие")
        return self.deps.computer(node, op, args, {"channel": "gui", "role": role, "who": who})


def run_quick(argv, cwd=None, env=None, timeout=30):
    """Короткая служебная команда клиента CLI. -> (код, stdout, stderr). Без окна консоли."""
    try:
        proc = spawn(argv, cwd=cwd, env=env, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
    except OSError as exc:
        return -1, "", type(exc).__name__
    try:
        out, err = proc.communicate(timeout=timeout)
        return proc.returncode, out.decode("utf-8", "replace"), err.decode("utf-8", "replace")
    except subprocess.TimeoutExpired as exc:
        return -1, "", type(exc).__name__
    finally:
        kill_tree(proc)
