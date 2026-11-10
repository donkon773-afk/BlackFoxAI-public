"""Content-addressed source bundles and reversible installation on explicit test targets."""
import hashlib
import io
import json
import os
import platform
import shutil
import sys
import time
import uuid
import zipfile
from pathlib import Path

from code_workspace import CodeError, HIDDEN_DIRS, clean_rel, is_secret_name

DENY = HIDDEN_DIRS | {'data', 'build', 'dist', 'downloads', '_tmpdata', '.blackfox-releases'}
DENY_FOLDED = {part.casefold() for part in DENY}
MAX_TOTAL = 128 * 1024 * 1024


def digest(raw):
    return hashlib.sha256(raw).hexdigest()


def safe_path(name):
    parts = clean_rel(name)
    if '/'.join(parts) != name:
        raise CodeError('Нужен канонический относительный путь')
    if any(p.casefold() in DENY_FOLDED or p.startswith('.') or is_secret_name(p) for p in parts) or name.casefold().endswith(('.log', '.pyc', '.bak')):
        raise CodeError('Служебный или секретный файл не входит в выпуск')
    return parts


def files(session):
    _, names, _ = session._git('ls-files', '-c', '-o', '--exclude-standard', '-z')
    out, total = {}, 0
    for name in sorted(set(names.split('\0')) - {''}):
        try:
            parts = safe_path(name)
        except CodeError:
            continue
        path = session.wt
        for part in parts:
            path = path / part
            if path.is_symlink() or getattr(path, 'is_junction', lambda: False)():
                raise CodeError('Ссылки не входят в выпуск: ' + name)
        if not path.exists():
            continue
        path = session.resolve(name)
        if not path.is_file() or path.stat().st_size > 16 * 1024 * 1024:
            raise CodeError('Недопустимый файл выпуска: ' + name)
        raw = path.read_bytes()
        total += len(raw)
        if total > MAX_TOTAL or len(out) >= 10000:
            raise CodeError('Выпуск превышает лимит 128 MiB / 10000 файлов')
        out[name] = raw
    return out


def fingerprint(contents):
    return digest(json.dumps({n: digest(v) for n, v in contents.items()}, sort_keys=True, separators=(',', ':')).encode())


def prepare(session, verification):
    contents = files(session)
    stamp = fingerprint(contents)
    if not verification or verification.get('fingerprint') != stamp or not verification.get('passed'):
        raise CodeError('Нужна успешная проверка именно текущего содержимого сессии')
    rid = uuid.uuid4().hex
    manifest = {'schema': 1, 'id': rid, 'created': time.time(), 'base_commit': session.rec['base_commit'],
                'python_min': [3, 10], 'fingerprint': stamp, 'verification': verification,
                'data_policy': 'source_only; schema_migrations_not_executed; rollback_preserves_current_data',
                'files': {n: {'sha256': digest(v), 'size': len(v)} for n, v in contents.items()}}
    folder = session.mgr.root / 'releases' / session.id
    folder.mkdir(parents=True, exist_ok=True)
    path = folder / (rid + '.zip')
    with zipfile.ZipFile(path, 'x', zipfile.ZIP_DEFLATED) as z:
        z.writestr('manifest.json', json.dumps(manifest, ensure_ascii=False, indent=2))
        for name, raw in contents.items():
            z.writestr('source/' + name, raw)
    record = {'id': rid, 'sha256': digest(path.read_bytes()), 'size': path.stat().st_size,
              'fingerprint': stamp, 'file_count': len(contents), 'verification': verification}
    (folder / (rid + '.json')).write_text(json.dumps(record), encoding='utf-8')
    return record


def load_artifact(session, rid):
    if not isinstance(rid, str) or len(rid) != 32 or any(c not in '0123456789abcdef' for c in rid):
        raise CodeError('Недопустимый идентификатор выпуска')
    folder = session.mgr.root / 'releases' / session.id
    try:
        record = json.loads((folder / (rid + '.json')).read_text(encoding='utf-8'))
        raw = (folder / (rid + '.zip')).read_bytes()
    except (OSError, ValueError):
        raise CodeError('Выпуск не найден') from None
    if digest(raw) != record['sha256']:
        raise CodeError('Контрольная сумма выпуска не совпадает')
    return record, raw


def verify(raw, expected):
    if not isinstance(expected, str) or digest(raw) != expected or len(raw) > MAX_TOTAL:
        raise CodeError('Контрольная сумма или размер пакета не совпадает')
    with zipfile.ZipFile(io.BytesIO(raw)) as z:
        if len(z.infolist()) > 10001 or sum(i.file_size for i in z.infolist()) > MAX_TOTAL:
            raise CodeError('Распакованный пакет превышает лимит')
        if len(z.namelist()) != len(set(z.namelist())):
            raise CodeError('Повторяющиеся имена в архиве')
        manifest = json.loads(z.read('manifest.json'))
        if manifest.get('schema') != 1 or sys.version_info[:2] < tuple(manifest.get('python_min', [99, 0])):
            raise CodeError('Неподдержанная версия пакета или Python')
        expected_names = {'manifest.json'} | {'source/' + n for n in manifest['files']}
        if len({n.casefold() for n in manifest['files']}) != len(manifest['files']):
            raise CodeError('Конфликт регистра имён файлов')
        if set(z.namelist()) != expected_names:
            raise CodeError('Состав архива не совпадает с манифестом')
        contents = {}
        for name, meta in manifest['files'].items():
            safe_path(name)
            value = z.read('source/' + name)
            if len(value) != meta['size'] or digest(value) != meta['sha256']:
                raise CodeError('Повреждён файл выпуска: ' + name)
            contents[name] = value
        if fingerprint(contents) != manifest['fingerprint']:
            raise CodeError('Отпечаток исходников не совпадает')
        return manifest, contents


def initialize_test_target(target):
    target = Path(target).resolve()
    if target == Path.home().resolve() or len(target.parts) < 4:
        raise CodeError('Выберите отдельную папку тестовой копии')
    if target.exists() and any(target.iterdir()):
        raise CodeError('Тестовую цель можно зарегистрировать только в пустой папке')
    target.mkdir(parents=True, exist_ok=True)
    marker = target / '.blackfox-test-target.json'
    with marker.open('x', encoding='utf-8') as f:
        json.dump({'schema': 1, 'kind': 'isolated_test', 'target': str(target)}, f)
    return target


def target_path(target, name):
    parts = safe_path(name)
    current = target
    for part in parts:
        current = current / part
        if current.is_symlink() or getattr(current, 'is_junction', lambda: False)():
            raise CodeError('Ссылка в целевом пути')
    current.resolve().relative_to(target)
    return current


def apply_test_bundle(raw, expected, target, healthcheck):
    """External controller only; production activation is deliberately a separate operation."""
    target = Path(target).resolve(strict=True)
    marker = json.loads((target / '.blackfox-test-target.json').read_text())
    if marker.get('kind') != 'isolated_test' or marker.get('target') != str(target):
        raise CodeError('Цель не является явно зарегистрированной тестовой копией')
    manifest, contents = verify(raw, expected)
    # A previous controller crash must be resolved before another source switch.
    storage = target / '.blackfox-releases'
    if storage.is_symlink() or getattr(storage, 'is_junction', lambda: False)():
        raise CodeError('Ссылка вместо каталога резервных копий')
    if storage.exists():
        for folder in sorted(storage.iterdir()):
            if folder.is_symlink() or getattr(folder, 'is_junction', lambda: False)():
                raise CodeError('Ссылка в каталоге резервных копий')
            journal_path = folder / 'journal.json'
            if journal_path.is_file():
                old = json.loads(journal_path.read_text(encoding='utf-8'))
                if old.get('state') in ('prepared', 'checking', 'rollback_conflict'):
                    recover_test_target(target, folder.name)
    release_id = uuid.uuid4().hex
    backup = target / '.blackfox-releases' / release_id
    backup.mkdir(parents=True)
    previous = {}
    # Preflight every path before writing any source file.
    for name in contents:
        path = target_path(target, name)
        if path.exists() and not path.is_file():
            raise CodeError('Целевой путь не является файлом')
        previous[name] = path.read_bytes() if path.exists() else None
    journal = {'sha256': expected, 'state': 'prepared', 'data_restoration': 'preserve_current',
               'after': {n: meta['sha256'] for n, meta in manifest['files'].items()},
               'before': {n: digest(v) if v is not None else None for n, v in previous.items()}}
    for name, value in previous.items():
        if value is not None:
            dest = backup / 'source' / name
            dest.parent.mkdir(parents=True, exist_ok=True)
            atomic_write(dest, value)
    def record(state):
        journal['state'] = state
        atomic_write(backup / 'journal.json', json.dumps(journal, indent=2).encode())
    record('prepared')
    try:
        for name, value in contents.items():
            path = target_path(target, name)
            path.parent.mkdir(parents=True, exist_ok=True)
            atomic_write(path, value)
        record('checking')
        if not healthcheck(target):
            raise CodeError('Новая копия не прошла проверку здоровья')
        record('active')
    except Exception:
        try:
            recover_test_target(target, release_id)
        except Exception:
            record('rollback_conflict')
            raise
        raise
    return {'state': 'active', 'id': release_id, 'sha256': expected, 'data_policy': 'preserve_current', 'journal': str(backup / 'journal.json')}


def atomic_write(path, value):
    tmp = path.with_name('.blackfox-write-' + uuid.uuid4().hex)
    try:
        with tmp.open('xb') as stream:
            stream.write(value)
            stream.flush()
            os.fsync(stream.fileno())
        os.replace(tmp, path)
    finally:
        if tmp.exists():
            tmp.unlink()


def recover_test_target(target, release_id):
    target = Path(target).resolve(strict=True)
    marker = json.loads((target / '.blackfox-test-target.json').read_text())
    if marker.get('target') != str(target) or marker.get('kind') != 'isolated_test':
        raise CodeError('Нужна зарегистрированная тестовая копия')
    if len(release_id) != 32 or any(c not in '0123456789abcdef' for c in release_id):
        raise CodeError('Недопустимый идентификатор выпуска')
    backup = target / '.blackfox-releases' / release_id
    journal = json.loads((backup / 'journal.json').read_text(encoding='utf-8'))
    restore = {}
    for name, before in journal['before'].items():
        path = target_path(target, name)
        current = digest(path.read_bytes()) if path.exists() else None
        if current not in (before, journal['after'][name]):
            raise CodeError('Изменённый после выпуска файл: ' + name)
        raw = (backup / 'source' / name).read_bytes() if before is not None else None
        if raw is not None and digest(raw) != before:
            raise CodeError('Повреждена резервная копия: ' + name)
        restore[name] = raw
    for name, raw in restore.items():
        path = target_path(target, name)
        if raw is None:
            if path.exists(): path.unlink()
        else:
            atomic_write(path, raw)
    journal['state'] = 'rolled_back'
    atomic_write(backup / 'journal.json', json.dumps(journal, indent=2).encode())
    return {'state': 'rolled_back', 'data_policy': 'preserve_current'}
