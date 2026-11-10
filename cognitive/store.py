"""Рабочая память функциональной сети: SQLite + файлы артефактов (ADR §10).

Публикация артефакта: атомарно записать файл, затем транзакционно
зарегистрировать запись. Артефакт неизменяем: тот же alias с другими байтами —
конфликт. Уборка удаляет только осиротевшие файлы. Только stdlib.
"""
import contextlib
import json
import os
import sqlite3
import threading
from pathlib import Path

from .contracts import ContractError, check_logical_path, sha256_hex

SCHEMA = """
CREATE TABLE IF NOT EXISTS requests (
    request_id TEXT PRIMARY KEY, owner TEXT NOT NULL, status TEXT NOT NULL, reason TEXT NOT NULL DEFAULT '',
    graph_version INTEGER NOT NULL, budget_calls INTEGER NOT NULL, used_calls INTEGER NOT NULL DEFAULT 0,
    session TEXT NOT NULL UNIQUE, out_seq INTEGER NOT NULL DEFAULT 0,
    created_ms INTEGER NOT NULL, finished_ms INTEGER
);
CREATE TABLE IF NOT EXISTS tasks (
    request_id TEXT NOT NULL, task_id TEXT NOT NULL, ord INTEGER NOT NULL,
    operation TEXT NOT NULL, output_type TEXT NOT NULL, depends_on TEXT NOT NULL, requirement_ids TEXT NOT NULL,
    input_refs TEXT NOT NULL, instruction TEXT NOT NULL, acceptance_policy TEXT NOT NULL, limits TEXT NOT NULL,
    state TEXT NOT NULL, reason TEXT NOT NULL DEFAULT '', n_solve INTEGER NOT NULL DEFAULT 0,
    n_check INTEGER NOT NULL DEFAULT 0, candidate_alias TEXT, author_fingerprint TEXT, accepted_alias TEXT,
    PRIMARY KEY (request_id, task_id)
);
CREATE TABLE IF NOT EXISTS attempts (
    request_id TEXT NOT NULL, attempt_id TEXT NOT NULL, task_id TEXT NOT NULL, kind TEXT NOT NULL,
    epoch INTEGER NOT NULL, executor TEXT NOT NULL, fingerprint TEXT NOT NULL, resource_group TEXT NOT NULL,
    state TEXT NOT NULL, deadline_ms INTEGER NOT NULL, created_ms INTEGER NOT NULL, finished_ms INTEGER,
    target_alias TEXT, contract_alias TEXT NOT NULL,
    PRIMARY KEY (request_id, attempt_id)
);
CREATE TABLE IF NOT EXISTS artifacts (
    request_id TEXT NOT NULL, alias TEXT NOT NULL, path TEXT NOT NULL UNIQUE, sha256 TEXT NOT NULL,
    schema TEXT NOT NULL, source_task TEXT, source_attempt TEXT, fingerprint TEXT, created_ms INTEGER NOT NULL,
    PRIMARY KEY (request_id, alias)
);
CREATE TABLE IF NOT EXISTS checks (
    request_id TEXT NOT NULL, check_alias TEXT NOT NULL, task_id TEXT NOT NULL, target_alias TEXT NOT NULL,
    target_sha256 TEXT NOT NULL, verdict TEXT NOT NULL, checker TEXT NOT NULL, checker_fingerprint TEXT NOT NULL,
    method TEXT NOT NULL, created_ms INTEGER NOT NULL,
    PRIMARY KEY (request_id, check_alias)
);
CREATE TABLE IF NOT EXISTS inbox (
    session TEXT NOT NULL, sender TEXT NOT NULL, recipient TEXT NOT NULL, seq INTEGER NOT NULL,
    wire_sha256 TEXT NOT NULL, received_ms INTEGER NOT NULL, outcome TEXT NOT NULL,
    PRIMARY KEY (session, sender, recipient, seq)
);
CREATE TABLE IF NOT EXISTS events (
    id INTEGER PRIMARY KEY AUTOINCREMENT, request_id TEXT, ts_ms INTEGER NOT NULL, kind TEXT NOT NULL, detail TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS resource_leases (
    resource_group TEXT PRIMARY KEY, request_id TEXT NOT NULL, attempt_id TEXT NOT NULL, deadline_ms INTEGER NOT NULL
);
"""


class Store:
    def __init__(self, db_path, data_dir):
        self.data_dir = Path(data_dir).resolve()
        self.data_dir.mkdir(parents=True, exist_ok=True)
        self.conn = sqlite3.connect(str(db_path), check_same_thread=False, isolation_level=None)
        self.conn.row_factory = sqlite3.Row
        self.conn.execute("PRAGMA foreign_keys=ON")
        self.conn.executescript(SCHEMA)
        self._lock = threading.RLock()
        self._depth = 0

    def close(self):
        self.conn.close()

    @contextlib.contextmanager
    def tx(self):
        """Реентерабельная транзакция. Вложенный уровень — SAVEPOINT: его ошибка откатывает
        только его записи, внешняя транзакция продолжается, если исключение перехвачено."""
        with self._lock:
            outer = self._depth == 0
            sp = f"sp{self._depth}"
            self.conn.execute("BEGIN IMMEDIATE" if outer else f"SAVEPOINT {sp}")
            self._depth += 1
            try:
                yield self.conn
            except BaseException:
                self._depth -= 1
                if outer:
                    self.conn.execute("ROLLBACK")
                else:
                    self.conn.execute(f"ROLLBACK TO {sp}")
                    self.conn.execute(f"RELEASE {sp}")
                raise
            self._depth -= 1
            self.conn.execute("COMMIT" if outer else f"RELEASE {sp}")

    def one(self, sql, args=()):
        with self._lock:                      # одно соединение на процесс хаба: доступ под замком
            return self.conn.execute(sql, args).fetchone()

    def all(self, sql, args=()):
        with self._lock:
            return self.conn.execute(sql, args).fetchall()

    def log(self, request_id, ts_ms, event, **detail):
        self.conn.execute("INSERT INTO events (request_id, ts_ms, kind, detail) VALUES (?, ?, ?, ?)",
                          (request_id, ts_ms, event, json.dumps(detail, ensure_ascii=False, sort_keys=True)))

    # ---- artifacts
    def _file(self, path):
        check_logical_path(path)
        f = (self.data_dir / path).resolve()
        if self.data_dir not in f.parents:
            raise ContractError("artifact path escapes data dir")
        return f

    def write_artifact_file(self, path, data):
        """Атомарная запись байтов. Зарегистрированный артефакт неизменяем; осиротевший файл
        (сбой или отклонённое сообщение до регистрации) можно перезаписать."""
        f = self._file(path)
        reg = self.one("SELECT sha256 FROM artifacts WHERE path=?", (path,))
        if reg:
            if reg["sha256"] != sha256_hex(bytes(data)):
                raise ContractError("artifact is immutable: different bytes for a registered path")
            if f.exists() and f.read_bytes() == bytes(data):
                return
        f.parent.mkdir(parents=True, exist_ok=True)
        tmp = f.with_name(f.name + f".tmp{os.getpid()}.{threading.get_ident()}")
        with open(tmp, "wb") as fh:
            fh.write(bytes(data))
            fh.flush()
            os.fsync(fh.fileno())
        os.replace(tmp, f)

    def register_artifact(self, request_id, alias, path, data, schema, ts_ms, source_task=None, source_attempt=None,
                          fingerprint=None):
        sha = sha256_hex(bytes(data))
        row = self.one("SELECT sha256, path FROM artifacts WHERE request_id=? AND alias=?", (request_id, alias))
        if row:
            if row["sha256"] != sha or row["path"] != path:
                raise ContractError(f"alias {alias} reused for different content")
            return sha
        self.conn.execute("INSERT INTO artifacts (request_id, alias, path, sha256, schema, source_task, source_attempt,"
                          " fingerprint, created_ms) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
                          (request_id, alias, path, sha, schema, source_task, source_attempt, fingerprint, ts_ms))
        return sha

    def artifact(self, request_id, alias):
        return self.one("SELECT * FROM artifacts WHERE request_id=? AND alias=?", (request_id, alias))

    def artifact_bytes(self, request_id, alias):
        """Доверенное чтение для адаптеров хаба. Сверяет байты с зарегистрированным хэшем."""
        row = self.artifact(request_id, alias)
        if not row:
            raise KeyError(alias)
        data = self._file(row["path"]).read_bytes()
        if sha256_hex(data) != row["sha256"]:
            raise ContractError(f"artifact {alias} bytes do not match registered sha256")
        return data

    def read_artifact(self, request_id, alias, owner):
        """Чтение от имени пользователя: только владелец запроса (ссылка сама не даёт права)."""
        req = self.one("SELECT owner FROM requests WHERE request_id=?", (request_id,))
        if not req or req["owner"] != owner:
            raise PermissionError("artifact belongs to another owner")
        return json.loads(self.artifact_bytes(request_id, alias).decode("utf-8"))

    def gc_orphans(self):
        """Удалить файлы артефактов без записи в БД (после сбоя между записью файла и транзакцией)."""
        removed = []
        root = self.data_dir / "requests"
        if not root.exists():
            return removed
        known = {r["path"] for r in self.all("SELECT path FROM artifacts")}
        for f in root.glob("*/*"):
            rel = f.relative_to(self.data_dir).as_posix()
            if f.is_file() and rel not in known:
                f.unlink()
                removed.append(rel)
        return removed
