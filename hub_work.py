"""Durable tasks, runs, attempts, events and artifacts. No automatic replay of started work."""
import contextlib
import copy
import hashlib
import json
import logging
import sqlite3
import threading
import time
import uuid
from pathlib import Path

TASK_STATES = ('backlog', 'in_progress', 'testing', 'review', 'done', 'closed')
LOG = logging.getLogger(__name__)


class WorkError(ValueError):
    def __init__(self, message, status=400):
        super().__init__(message)
        self.status = status


def compact(value):
    try:
        return json.dumps(value, ensure_ascii=False, sort_keys=True, separators=(',', ':'), allow_nan=False)
    except (TypeError, ValueError):
        raise WorkError('Данные должны быть конечными значениями JSON') from None


def text(value, name, limit, empty=False):
    if not isinstance(value, str) or len(value) > limit or (not value.strip() and not empty):
        raise WorkError('%s: строка %s–%s символов' % (name, 0 if empty else 1, limit))
    return value.strip()


class WorkStore:
    def __init__(self, path, clock=time.time):
        self.path, self.clock, self.lock = Path(path), clock, threading.RLock()
        self.path.parent.mkdir(parents=True, exist_ok=True)
        with self.db() as db:
            db.executescript('''
                PRAGMA journal_mode=WAL;
                CREATE TABLE IF NOT EXISTS branches(id TEXT PRIMARY KEY, owner TEXT NOT NULL, body TEXT NOT NULL);
                CREATE TABLE IF NOT EXISTS tasks(id TEXT PRIMARY KEY, owner TEXT NOT NULL, branch_id TEXT NOT NULL,
                    revision INTEGER NOT NULL, body TEXT NOT NULL, created REAL NOT NULL, updated REAL NOT NULL);
                CREATE INDEX IF NOT EXISTS task_owner ON tasks(owner,updated);
                CREATE TABLE IF NOT EXISTS runs(id TEXT PRIMARY KEY, owner TEXT NOT NULL, task_id TEXT NOT NULL,
                    state TEXT NOT NULL, snapshot TEXT NOT NULL, created REAL NOT NULL, updated REAL NOT NULL,
                    cancel_requested INTEGER NOT NULL DEFAULT 0, result TEXT, FOREIGN KEY(task_id) REFERENCES tasks(id));
                CREATE INDEX IF NOT EXISTS run_queue ON runs(state,created);
                CREATE TABLE IF NOT EXISTS attempts(id TEXT PRIMARY KEY, run_id TEXT NOT NULL, state TEXT NOT NULL,
                    started REAL NOT NULL, finished REAL, FOREIGN KEY(run_id) REFERENCES runs(id));
                CREATE TABLE IF NOT EXISTS events(seq INTEGER PRIMARY KEY AUTOINCREMENT, owner TEXT NOT NULL,
                    run_id TEXT NOT NULL, kind TEXT NOT NULL, body TEXT NOT NULL, at REAL NOT NULL);
                CREATE INDEX IF NOT EXISTS events_owner ON events(owner,seq);
                CREATE TABLE IF NOT EXISTS artifacts(id TEXT PRIMARY KEY, owner TEXT NOT NULL, run_id TEXT NOT NULL,
                    name TEXT NOT NULL, content TEXT NOT NULL, sha256 TEXT NOT NULL, at REAL NOT NULL);
                CREATE TABLE IF NOT EXISTS requests(owner TEXT NOT NULL, operation TEXT NOT NULL, key TEXT NOT NULL,
                    digest TEXT NOT NULL, response TEXT NOT NULL, PRIMARY KEY(owner,operation,key));
                CREATE TABLE IF NOT EXISTS imports(digest TEXT NOT NULL, owner TEXT NOT NULL, report TEXT NOT NULL,
                    PRIMARY KEY(digest,owner));
                CREATE TABLE IF NOT EXISTS legacy_runs(id TEXT PRIMARY KEY, owner TEXT NOT NULL, task_id TEXT,
                    body TEXT NOT NULL, source_digest TEXT NOT NULL);
                CREATE TABLE IF NOT EXISTS source_versions(owner TEXT NOT NULL, kind TEXT NOT NULL, native_id TEXT NOT NULL,
                    digest TEXT NOT NULL, body TEXT NOT NULL, at REAL NOT NULL, PRIMARY KEY(owner,kind,native_id,digest));
            ''')

    @contextlib.contextmanager
    def db(self):
        with self.lock:
            db = sqlite3.connect(self.path, timeout=15)
            db.row_factory = sqlite3.Row
            db.execute('PRAGMA foreign_keys=ON')
            try:
                db.execute('BEGIN IMMEDIATE')
                yield db
                db.commit()
            except Exception:
                db.rollback()
                raise
            finally:
                db.close()

    def event(self, db, owner, rid, kind, body=None):
        db.execute('INSERT INTO events(owner,run_id,kind,body,at) VALUES(?,?,?,?,?)',
                   (owner, rid, kind, compact(body or {}), self.clock()))

    def replay(self, db, owner, operation, key, body):
        if text(key, 'request_key', 120) != key:
            raise WorkError('request_key не должен содержать пробелы по краям')
        digest = hashlib.sha256(compact(body).encode()).hexdigest()
        row = db.execute('SELECT * FROM requests WHERE owner=? AND operation=? AND key=?', (owner, operation, key)).fetchone()
        if row:
            if row['digest'] != digest:
                raise WorkError('Ключ запроса уже использован с другим содержимым', 409)
            return digest, json.loads(row['response'])
        return digest, None

    def remember(self, db, owner, op, key, digest, response):
        db.execute('INSERT INTO requests VALUES(?,?,?,?,?)', (owner, op, key, digest, compact(response)))

    def begin_external(self, owner, operation, key, body):
        if not owner:
            raise WorkError('Нужен идентификатор пользователя', 403)
        with self.db() as db:
            digest, previous = self.replay(db, owner, operation, key, body)
            if previous:
                if previous.get('pending'):
                    raise WorkError('Результат предыдущей отправки пока неизвестен. Обновите историю; автоматического повтора не будет.', 409)
                return previous
            self.remember(db, owner, operation, key, digest, {'pending': True})
            return None

    def end_external(self, owner, operation, key, status, response):
        with self.db() as db:
            if 400 <= status < 500:
                db.execute('DELETE FROM requests WHERE owner=? AND operation=? AND key=?', (owner, operation, key))
            elif status == 200:
                db.execute('UPDATE requests SET response=? WHERE owner=? AND operation=? AND key=?',
                           (compact({'status': status, 'response': response}), owner, operation, key))

    def task_row(self, db, owner, tid):
        row = db.execute('SELECT * FROM tasks WHERE id=? AND owner=?', (tid, owner)).fetchone()
        if not row:
            raise WorkError('Задача не найдена', 404)
        return row

    @staticmethod
    def task_public(row):
        return dict(json.loads(row['body']), id=row['id'], revision=row['revision'], branch_id=row['branch_id'],
                    created=row['created'], updated=row['updated'])

    @staticmethod
    def run_public(row, internal=False):
        out = {k: row[k] for k in ('id', 'task_id', 'state', 'created', 'updated', 'cancel_requested')}
        out['snapshot'] = json.loads(row['snapshot'])
        if not internal:
            out['snapshot'].get('options', {}).pop('_auth_session_key', None)
        out['result'] = json.loads(row['result']) if row['result'] else None
        return out

    def create(self, owner, body, key):
        payload = {'title': text(body.get('title'), 'title', 200), 'prompt': text(body.get('prompt'), 'prompt', 20000),
                   'node': text(body.get('node'), 'node', 80), 'status': 'backlog'}
        branch = text(body.get('branch_id', 'personal'), 'branch_id', 160)
        with self.db() as db:
            digest, replay = self.replay(db, owner, 'create', key, dict(payload, branch_id=branch))
            if replay:
                return replay
            if branch != 'personal' and not db.execute('SELECT 1 FROM branches WHERE id=? AND owner=?', (branch, owner)).fetchone():
                raise WorkError('Ветка не найдена', 404)
            tid, now = uuid.uuid4().hex, self.clock()
            db.execute('INSERT INTO tasks VALUES(?,?,?,?,?,?,?)', (tid, owner, branch, 1, compact(payload), now, now))
            response = {'task': self.task_public(self.task_row(db, owner, tid))}
            self.remember(db, owner, 'create', key, digest, response)
            return response

    def update(self, owner, tid, revision, patch):
        if set(patch) - {'title', 'prompt', 'node', 'status'}:
            raise WorkError('Неизвестные поля задачи')
        with self.db() as db:
            row = self.task_row(db, owner, tid)
            if type(revision) is not int or revision != row['revision']:
                raise WorkError('Задача изменилась: обновите страницу', 409)
            body = json.loads(row['body'])
            for k, v in patch.items():
                body[k] = text(v, k, {'title': 200, 'prompt': 20000, 'node': 80, 'status': 30}[k])
            if 'status' in patch and body['status'] not in TASK_STATES:
                raise WorkError('Неизвестный статус задачи')
            db.execute('UPDATE tasks SET body=?,revision=revision+1,updated=? WHERE id=?', (compact(body), self.clock(), tid))
            return {'task': self.task_public(self.task_row(db, owner, tid))}

    def list(self, owner, branch='', limit=200, offset=0):
        if type(offset) is not int or offset < 0 or type(limit) is not int or not 1 <= limit <= 200:
            raise WorkError('Неверная страница задач')
        with self.db() as db:
            rows = db.execute('SELECT * FROM tasks WHERE owner=? AND (?="" OR branch_id=?) ORDER BY updated DESC,id LIMIT ? OFFSET ?',
                              (owner, branch, branch, limit + 1, offset)).fetchall()
            return {'tasks': [self.task_public(r) for r in rows[:limit]], 'has_more': len(rows) > limit,
                    'offset': offset, 'next_offset': offset + limit if len(rows) > limit else None,
                    'total': db.execute('SELECT count(*) FROM tasks WHERE owner=? AND (?="" OR branch_id=?)', (owner, branch, branch)).fetchone()[0],
                    'branches': [dict(json.loads(r['body']), id=r['id']) for r in db.execute('SELECT * FROM branches WHERE owner=?', (owner,))],
                    'runs': [self.run_public(r) for r in db.execute('SELECT * FROM runs WHERE owner=? ORDER BY created DESC LIMIT 100', (owner,))]}

    def enqueue(self, owner, tid, revision, key, options=None):
        options = options or {}
        with self.db() as db:
            # Settings are a server snapshot, not part of the client's request identity.
            digest, replay = self.replay(db, owner, 'run', key, {'task_id': tid, 'revision': revision})
            if replay:
                return replay
            row = self.task_row(db, owner, tid)
            if type(revision) is not int or revision != row['revision']:
                raise WorkError('Ревизия задачи изменилась', 409)
            if db.execute('SELECT 1 FROM runs WHERE task_id=? AND state IN ("queued","running","cancelling")', (tid,)).fetchone():
                raise WorkError('У задачи уже есть незавершённый запуск', 409)
            if db.execute('SELECT count(*) FROM runs WHERE state IN ("queued","running","cancelling")').fetchone()[0] >= 100:
                raise WorkError('Очередь заполнена', 429)
            if db.execute('SELECT count(*) FROM runs WHERE owner=? AND state IN ("queued","running","cancelling")', (owner,)).fetchone()[0] >= 20:
                raise WorkError('Для одного пользователя разрешено до 20 незавершённых запусков', 429)
            snapshot = {'task': self.task_public(row), 'options': options, 'schema': 1}
            if not snapshot['task'].get('node') or not snapshot['task'].get('prompt'):
                raise WorkError('Задайте модель и текст перед запуском импортированной задачи')
            rid, now = uuid.uuid4().hex, self.clock()
            db.execute('INSERT INTO runs(id,owner,task_id,state,snapshot,created,updated) VALUES(?,?,?,?,?,?,?)',
                       (rid, owner, tid, 'queued', compact(snapshot), now, now))
            self.event(db, owner, rid, 'queued')
            response = {'run': self.run_public(db.execute('SELECT * FROM runs WHERE id=?', (rid,)).fetchone())}
            self.remember(db, owner, 'run', key, digest, response)
            return response

    def claim(self):
        with self.db() as db:
            row = db.execute('''SELECT * FROM runs WHERE state="queued" ORDER BY
                (owner = COALESCE((SELECT r.owner FROM runs r JOIN attempts a ON r.id=a.run_id ORDER BY a.started DESC,a.id DESC LIMIT 1),"")),
                created,id LIMIT 1''').fetchone()
            if row is None:
                return None
            now, aid = self.clock(), uuid.uuid4().hex
            db.execute('UPDATE runs SET state="running",updated=? WHERE id=?', (now, row['id']))
            db.execute('INSERT INTO attempts VALUES(?,?,?,?,NULL)', (aid, row['id'], 'running', now))
            self.event(db, row['owner'], row['id'], 'running', {'attempt_id': aid})
            return dict(self.run_public(row, internal=True), owner=row['owner'], attempt_id=aid)

    def finish(self, rid, aid, result, state):
        if state not in ('completed', 'failed', 'cancelled', 'interrupted'):
            raise WorkError('Некорректное завершение')
        with self.db() as db:
            row = db.execute('SELECT * FROM runs WHERE id=?', (rid,)).fetchone()
            if not row or row['state'] not in ('running', 'cancelling'):
                return
            now = self.clock()
            db.execute('UPDATE runs SET state=?,result=?,updated=? WHERE id=?', (state, compact(result), now, rid))
            db.execute('UPDATE attempts SET state=?,finished=? WHERE id=? AND run_id=?', (state, now, aid, rid))
            content = str(result.get('content') or '')[:200000]
            if content:
                artifact = uuid.uuid4().hex
                db.execute('INSERT INTO artifacts VALUES(?,?,?,?,?,?,?)',
                           (artifact, row['owner'], rid, 'answer.txt', content, hashlib.sha256(content.encode()).hexdigest(), now))
            self.event(db, row['owner'], rid, state, {'attempt_id': aid})

    def cancel(self, owner, rid):
        with self.db() as db:
            row = db.execute('SELECT * FROM runs WHERE id=? AND owner=?', (rid, owner)).fetchone()
            if not row:
                raise WorkError('Запуск не найден', 404)
            if row['state'] in ('queued', 'running'):
                state = 'cancelled' if row['state'] == 'queued' else 'cancelling'
                db.execute('UPDATE runs SET state=?,cancel_requested=1,updated=? WHERE id=?', (state, self.clock(), rid))
                self.event(db, owner, rid, 'cancel_requested', {'stopped': state == 'cancelled'})
            return {'run': self.run_public(db.execute('SELECT * FROM runs WHERE id=?', (rid,)).fetchone())}

    def detail(self, owner, rid, after=0):
        if type(after) is not int or after < 0:
            raise WorkError('after: неотрицательное целое')
        with self.db() as db:
            row = db.execute('SELECT * FROM runs WHERE id=? AND owner=?', (rid, owner)).fetchone()
            if not row:
                raise WorkError('Запуск не найден', 404)
            events = [dict(r) for r in db.execute('SELECT seq,kind,body,at FROM events WHERE owner=? AND run_id=? AND seq>? ORDER BY seq LIMIT 200', (owner, rid, after))]
            for event in events:
                event['body'] = json.loads(event['body'])
            return {'run': self.run_public(row), 'events': events, 'cursor': events[-1]['seq'] if events else after,
                    'attempts': [dict(r) for r in db.execute('SELECT id,state,started,finished FROM attempts WHERE run_id=?', (rid,))],
                    'artifacts': [dict(r) for r in db.execute('SELECT id,name,sha256,content,at FROM artifacts WHERE run_id=? AND owner=?', (rid, owner))]}

    def recover(self):
        with self.db() as db:
            rows = db.execute('SELECT * FROM runs WHERE state IN ("running","cancelling")').fetchall()
            for row in rows:
                db.execute('UPDATE runs SET state="interrupted",updated=? WHERE id=?', (self.clock(), row['id']))
                db.execute('UPDATE attempts SET state="interrupted",finished=? WHERE run_id=? AND state="running"', (self.clock(), row['id']))
                self.event(db, row['owner'], row['id'], 'interrupted', {'reason': 'Hub restarted; execution was not replayed.'})
            return len(rows)

    def import_neurolab(self, owner, payload, dry_run=True):
        """Preserve source identities/history as data, with an explicit destination owner. Never execute imported work."""
        if not owner or not isinstance(payload, dict) or payload.get('schema') != 1:
            raise WorkError('Нужны владелец и экспорт NeuroLaB версии 1')
        branches, tasks, runs = (payload.get(k, []) for k in ('branches', 'tasks', 'runs'))
        if any(not isinstance(v, list) for v in (branches, tasks, runs)) or len(tasks) > 50000 or len(branches) > 2000 or len(runs) > 50000:
            raise WorkError('Некорректный размер экспорта')
        raw = compact(payload)
        if len(raw.encode()) > 64 * 1024 * 1024:
            raise WorkError('Экспорт больше 64 MiB')
        digest = hashlib.sha256(raw.encode()).hexdigest()
        namespace = 'nl-' + hashlib.sha256(owner.encode()).hexdigest()[:12] + '-'
        ids = []
        for group in (branches, tasks, runs):
            group_ids = [text(r.get('id'), 'source id', 100) if isinstance(r, dict) else '' for r in group]
            if '' in group_ids or len(group_ids) != len(set(group_ids)):
                raise WorkError('Пустой или повторяющийся идентификатор в экспорте')
            ids.append(set(group_ids))
        for task in tasks:
            if task.get('branch_id') and task['branch_id'] not in ids[0]:
                raise WorkError('Задача ссылается на отсутствующую ветку: ' + task['id'])
        report = {'sha256': digest, 'branches': len(branches), 'tasks': len(tasks), 'runs': len(runs),
                  'dry_run': dry_run, 'automatic_runs': 0, 'ownership': 'importing_user',
                  'unresolved_run_links': sum(bool(r.get('task_id') and r['task_id'] not in ids[1]) for r in runs)}
        with self.db() as db:
            old = db.execute('SELECT report FROM imports WHERE digest=? AND owner=?', (digest, owner)).fetchone()
            if old:
                return dict(json.loads(old[0]), already_imported=True)
            report['new_records'] = sum(not db.execute('SELECT 1 FROM ' + table + ' WHERE id=? AND owner=?', (namespace + i, owner)).fetchone()
                for table, source_ids in (('branches', ids[0]), ('tasks', ids[1]), ('legacy_runs', ids[2])) for i in source_ids)
            report['update_policy'] = 'append_source_history_preserve_native_edits'
            if dry_run:
                return report
            now = self.clock()
            for kind, group in (('branches', branches), ('tasks', tasks), ('legacy_runs', runs)):
                for source in group:
                    native_id = namespace + source['id']
                    previous = db.execute('SELECT body FROM ' + kind + ' WHERE id=? AND owner=?', (native_id, owner)).fetchone()
                    versions = [source]
                    if previous:
                        original = json.loads(previous['body'])
                        versions.insert(0, original if kind == 'legacy_runs' else original.get('legacy', {}))
                    for version in versions:
                        content = compact(version)
                        sha = hashlib.sha256(content.encode()).hexdigest()
                        db.execute('INSERT OR IGNORE INTO source_versions VALUES(?,?,?,?,?,?)', (owner, kind, native_id, sha, content, now))
            for b in branches:
                db.execute('INSERT OR IGNORE INTO branches VALUES(?,?,?)', (namespace + b['id'], owner, compact({
                    'title': b.get('title') or b.get('name') or b['id'], 'legacy': b, 'source_id': b['id']})))
            for t in tasks:
                body = {'title': str(t.get('title') or t['id'])[:200], 'prompt': str(t.get('description') or t.get('title') or '')[:20000],
                        'node': '', 'status': t.get('status') if t.get('status') in TASK_STATES else 'backlog', 'legacy': t, 'source_id': t['id']}
                db.execute('INSERT OR IGNORE INTO tasks VALUES(?,?,?,?,?,?,?)', (namespace + t['id'], owner,
                    namespace + t['branch_id'] if t.get('branch_id') else 'personal', 1, compact(body), now, now))
            for r in runs:
                db.execute('INSERT OR IGNORE INTO legacy_runs VALUES(?,?,?,?,?)', (namespace + r['id'], owner,
                    namespace + r['task_id'] if r.get('task_id') in ids[1] else None, compact(r), digest))
            db.execute('INSERT INTO imports VALUES(?,?,?)', (digest, owner, compact(report)))
            return report

    def legacy_history(self, owner, tid, before=None):
        if before is not None and (not isinstance(before, str) or len(before) > 80):
            raise WorkError('Некорректный курсор запусков')
        with self.db() as db:
            row = self.task_row(db, owner, tid)
            # Stable keyset cursor by creation time and random id, with ownership checked in SQL.
            cursor = db.execute('SELECT created,id FROM runs WHERE id=? AND owner=? AND task_id=?', (before, owner, tid)).fetchone() if before else None
            if before and cursor is None:
                raise WorkError('Курсор запуска не найден', 404)
            native = db.execute('SELECT * FROM runs WHERE task_id=? AND owner=? AND (created<? OR (created=? AND id<?)) ORDER BY created DESC,id DESC LIMIT 51',
                (tid, owner, cursor['created'] if cursor else 1e30, cursor['created'] if cursor else 1e30, cursor['id'] if cursor else '')).fetchall()
            return {'task': self.task_public(row), 'runs': [json.loads(r['body']) for r in db.execute(
                'SELECT body FROM legacy_runs WHERE task_id=? AND owner=?', (tid, owner))],
                'source_versions': [dict(sha256=r['digest'], data=json.loads(r['body']), imported_at=r['at']) for r in db.execute(
                    'SELECT digest,body,at FROM source_versions WHERE native_id=? AND owner=? AND kind="tasks" ORDER BY at DESC', (tid, owner))],
                'native_runs': [self.run_public(r) for r in native[:50]],
                'next_run_cursor': native[49]['id'] if len(native) > 50 else None}


class WorkRunner:
    def __init__(self, store, execute):
        self.store, self.execute = store, execute
        self.lock, self.wakeup, self.stop_event = threading.RLock(), threading.Event(), threading.Event()
        self.current = {}
        self.last_error = None
        self.store.recover()
        self.thread = threading.Thread(target=self.loop, daemon=True, name='hub-work-queue')
        self.thread.start()

    def cancel(self, owner, rid):
        result = self.store.cancel(owner, rid)
        with self.lock:
            if rid in self.current:
                self.current[rid].set()
        return result

    def close(self):
        self.stop_event.set()
        with self.lock:
            for flag in self.current.values():
                flag.set()
        self.wakeup.set()

    def halt(self):
        with self.store.db() as db:
            jobs = db.execute('SELECT owner,id FROM runs WHERE state IN ("queued","running","cancelling")').fetchall()
        for job in jobs:
            self.cancel(job['owner'], job['id'])
        return len(jobs)

    def loop(self):
        while not self.stop_event.is_set():
            try:
                with self.lock:
                    job = self.store.claim()
                    cancel = threading.Event()
                    if job:
                        self.current[job['id']] = cancel
                self.last_error = None
            except Exception as exc:
                self.storage_error(exc)
                self.stop_event.wait(1)
                continue
            if not job:
                self.wakeup.wait(1)
                self.wakeup.clear()
                continue
            try:
                if self.store.detail(job['owner'], job['id'])['run']['cancel_requested']:
                    cancel.set()
                result = self.execute(job, cancel) if not cancel.is_set() else {'cancelled': True}
                if not isinstance(result, dict):
                    raise WorkError('Исполнитель не вернул объект результата')
                compact(result)  # Normalize serialization failure before attempting to persist.
                state = 'interrupted' if self.stop_event.is_set() else 'cancelled' if result.get('cancelled') else 'failed' if result.get('error') else 'completed'
            except Exception:
                result, state = {'error': 'Исполнитель завершился с ошибкой'}, 'failed'
            while True:
                try:
                    self.store.finish(job['id'], job['attempt_id'], result, state)
                    self.last_error = None
                    break
                except Exception as exc:
                    # Retry only the local transaction, never the external executor.
                    self.storage_error(exc)
                    if self.stop_event.wait(1):
                        break  # Durable running state will become interrupted on restart.
            with self.lock:
                self.current.pop(job['id'], None)

    def storage_error(self, exc):
        kind = type(exc).__name__
        if self.last_error != kind:
            LOG.error('Task queue storage unavailable: %s', kind)
        self.last_error = kind
