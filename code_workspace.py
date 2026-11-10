"""Рабочие папки и сессии разработки кода (вкладка «Код», MCP-scope code). Только stdlib.

Модель безопасности:
* Рабочая папка — корень git-репозитория, добавленный супер-админом. Системные каталоги и корни дисков запрещены.
* Сессия — отдельный git worktree в ветке `bf-agent/<id>` ВНЕ репозитория: правки агента применяются сразу, но только туда;
  рабочий каталог пользователя и его незакоммиченные изменения не затрагиваются. Агент видит закоммиченное состояние базы.
* Все операции с файлами идут только внутри worktree: относительные пути, без `..`, без `.git`, без ADS/зарезервированных
  имён Windows, проверка реального пути после разрешения ссылок. Секретные файлы (.env, ключи, сертификаты…) не читаются и не пишутся.
* Git запускается без shell, с отключёнными хуками и fsmonitor. Команды разработчика (`run`) — в shell только по решению вызывающего
  (подтверждение человеком); без подтверждения допустимы лишь read-only команды git (`needs_approval`), и они идут мимо оболочки.
"""
import collections
import contextlib
import fnmatch
import itertools
import json
import os
import re
import secrets
import shutil
import subprocess
import sys
import threading
import time
from pathlib import Path
import process_tree
from tool_text import MAX_COMMAND

BRANCH_PREFIX = "bf-agent/"
MAX_FILE_READ = 2 * 1024 * 1024
MAX_FILE_WRITE = 1024 * 1024
MAX_TREE = 500
MAX_DIFF = 400_000
MAX_OUTPUT = 20_000
MAX_EVENTS = 1500
SEARCH_SECONDS = 5
MAX_SEARCH_FILE = 1048576
MAX_SEARCH_FILES = 5000
MAX_HIDDEN_ARGS = 24000     # длина путей, исключённых из патча: командная строка Windows ограничена 32 КБ
HIDDEN_DIRS = {".git", "node_modules", "__pycache__", ".venv", "venv", ".pytest_cache", ".mypy_cache", ".idea", ".vs"}
SECRET_GLOBS = (".env", ".env.*", "*.pem", "*.key", "*.pfx", "*.p12", "*.kdbx", "id_rsa*", "id_ed25519*", "id_ecdsa*", "*.token",
                "secrets*", "*secret*.json", "*secrets*.json", "credentials*", ".npmrc", ".pypirc", ".netrc")
WINDOWS_RESERVED = {"con", "prn", "aux", "nul", *(f"com{i}" for i in range(1, 10)), *(f"lpt{i}" for i in range(1, 10))}
# Только одна строка: \A и \Z, разделитель — пробел или табуляция. С \s и $ перевод строки проходил внутрь, а PowerShell выполнял вторую строку как команду.
# Регистр значим: git STATUS не встроенная команда, git ищет псевдоним, а имя псевдонима в config регистр не различает.
SAFE_GIT_RE = re.compile(r"\Agit[ \t]+(status|diff|log|show|branch|ls-files|rev-parse)([ \t]+[\w./^~:=,\-]+)*[ \t]*\Z")
CONTROL_RE = re.compile(r"[\x00-\x08\x0a-\x1f\x7f]")
SECRET_ENV_RE = re.compile(r"key|token|secret|passw|credential|auth", re.I)
FORBIDDEN_ROOTS = ("windows", "program files", "program files (x86)", "programdata", "$recycle.bin", "system volume information")


# Хук хаба перед каждой командой в worktree (Bastion: danger_gate — kill-switch и событие danger_exec).
# f(session, command) -> None (выполнять) | текст отказа. По умолчанию хука нет.
RUN_GATE = None


class CodeError(Exception):
    """Ожидаемая ошибка операции: текст безопасно показывать пользователю и модели."""


def is_secret_name(name):
    low = name.lower()
    return any(fnmatch.fnmatch(low, g) for g in SECRET_GLOBS)


# H5: формы read-only git, которые читают/пишут вне worktree или меняют refs основного репозитория. Они не запрещены —
# только требуют подтверждения человека (супер-админа), как любая команда, кроме чистого чтения.
# --help открывает справку внешней программой: браузер на рабочем столе машины хаба.
GIT_UNSAFE_OPTS = re.compile(r"^(--no-index|--output(=.*)?|-o.*|--ext-diff|--exec(=.*)?|--textconv|-C.*|--git-dir(=.*)?|--work-tree(=.*)?|"
                             r"--namespace(=.*)?|--super-prefix(=.*)?|--help|-h)$")
GIT_BRANCH_WRITE = re.compile(r"^(-[dDfmMcC]+|--force|--delete|--move|--copy|--set-upstream-to(=.*)?|-u|--unset-upstream|--edit-description|--track|"
                              r"--no-track|--create-reflog|--recurse-submodules)$")
# Просмотр веток — только перечень известных опций: git разбирает связки вроде -vD и сокращения вроде --del, а --no-list отменяет --list.
# Опции со значением только в форме с =: отдельным словом git забирает значением следующее слово, и в `--sort --list имя` режима списка уже нет, ветка создаётся.
GIT_BRANCH_VIEW = re.compile(r"^(-[arvli]+|--(all|remotes|verbose|list|show-current|ignore-case|no-abbrev|no-column|no-color|abbrev(=\d+)?|column(=.*)?|color(=.*)?|"
                             r"(contains|no-contains|merged|no-merged|points-at|format|sort)=.*))$")
# status -v печатает патч индекса: только перечень опций, как у branch.
GIT_STATUS_VIEW = re.compile(r"^(-[sbz]+|-u(no|normal|all)?|--(short|branch|long|show-stash|null|renames|no-renames|ahead-behind|no-ahead-behind|column|no-column)|"
                             r"--porcelain(=v[12])?|--untracked-files(=(no|normal|all))?|--ignored(=(traditional|no|matching))?|--ignore-submodules(=(none|untracked|dirty|all))?)$")
# log, diff, show: только перечень опций, не печатающих содержимое файлов. -p, -G, -S, -L, --format с телом коммита и всё незнакомое идут через карточку.
# GIT_SUMMARY вместо патча печатает сводку: без такой опции diff и show выводят патч, а --oneline это не отменяет.
GIT_SUMMARY = re.compile(r"^(--stat(=[\d,]+)?|--shortstat|--numstat|--name-only|--name-status|--compact-summary|--summary|--no-patch|-s)$")
GIT_VIEW = re.compile(r"^(--oneline|--graph|--decorate(=(short|full|auto|no))?|--no-decorate|--(format|pretty)=(oneline|short|reference)?|-n|-n?\d+|--(max-count|skip|abbrev)=\d+|"
                      r"--(since|after|until|before|author|committer|grep)=.+|--(all|branches|tags|remotes|first-parent|merges|no-merges|reverse|topo-order|date-order|follow)|"
                      r"--(abbrev-commit|no-abbrev-commit|no-color|relative-date|cached|staged|no-renames)|--color(=(always|never|auto))?|"
                      r"--date=(short|iso|iso-strict|rfc|relative|local|human|unix)|--diff-filter=[A-Za-z]+)$")


def _path_outside(token, root):
    """Аргумент выводит за пределы worktree: абсолютный путь, сегмент «..» или (с root) путь вне него после resolve()."""
    tok = token.split("=", 1)[1] if token.startswith("-") and "=" in token else token
    if re.match(r"^[A-Za-z]:[\\/]", tok) or tok.startswith(("/", "\\")):
        return True
    path = tok.split(":", 1)[1] if ":" in tok else tok           # HEAD:путь — путь внутри дерева коммита
    if any(seg == ".." for seg in re.split(r"[\\/]", path)):
        return True
    if root is not None and ("/" in tok or "\\" in tok) and ":" not in tok:
        base = Path(root).resolve()
        try:
            (base / tok).resolve().relative_to(base)
        except (ValueError, OSError):
            return True
    return False


def _secret_arg(token):
    """Аргумент git указывает на секретный файл: HEAD:.env, -- .env, sub/id_rsa."""
    tok = token.split("=", 1)[1] if token.startswith("-") and "=" in token else token
    path = tok.rsplit(":", 1)[-1]
    return any(is_secret_name(seg) for seg in re.split(r"[\\/]", path) if seg)


def _git_view_refused(sub, args):
    """log, diff, show выводят только сводку: опции из перечня, у diff и show обязательна GIT_SUMMARY, ревизия:путь — это чтение файла."""
    head = args[:args.index("--")] if "--" in args else args
    if any(not GIT_VIEW.match(a) and not GIT_SUMMARY.match(a) if a.startswith("-") else ":" in a for a in head):
        return True
    if sub == "log":
        return False
    return not any(GIT_SUMMARY.match(a) for a in head) or (sub == "show" and "-n" in head)   # у show значение -n приняли бы за ревизию в git_words


def git_words(command):
    """Команда, для которой needs_approval вернул False -> аргументы git. Оболочка их не видит, поэтому её грамматика не имеет значения.
    git show на блобе печатает файл при любых опциях, а тег или sha блоба по виду не отличить от коммита: ^{commit} даёт ошибку вместо содержимого."""
    words = command.split()[1:]
    if words[0] == "show":
        end = words.index("--") if "--" in words else len(words)
        words[1:end] = [w if w.startswith("-") else w + "^{commit}" for w in words[1:end]]
    return words


def needs_approval(command, root=None):
    """Единое правило для Студии, «Кода» и MCP. Без подтверждения: status, branch (просмотр), ls-files, rev-parse и сводки log, diff, show.
    Что выводит патч или содержимое файлов, в том числе закоммиченных секретов, идёт через карточку, как и всё остальное: тесты и скрипты
    исполняют код, который мог изменить агент.
    root — worktree сессии: аргументы-пути проверяются после resolve() (ссылка наружу тоже требует подтверждения), а без своего .git
    git поднялся бы к родительскому репозиторию или принял бы за репозиторий файлы модели."""
    cmd = (command or "").strip()
    if root is not None and not (Path(root) / ".git").exists():
        return True
    if CONTROL_RE.search(cmd) or not SAFE_GIT_RE.match(cmd):
        return True
    words = cmd.split()
    sub, args = words[1], words[2:]
    if any(GIT_UNSAFE_OPTS.match(a) for a in args) or any(_path_outside(a, root) or _secret_arg(a) for a in args if a != "--"):
        return True
    if sub in ("log", "diff", "show"):
        return _git_view_refused(sub, args)
    if sub == "status":
        return any(a.startswith("-") and a != "--" and not GIT_STATUS_VIEW.match(a) for a in args)
    if sub == "branch":
        # git branch <имя> создаёт ветку, -d/-D/-m/-f меняют refs: без подтверждения — только просмотр
        if any(GIT_BRANCH_WRITE.match(a) or (a.startswith("-") and not GIT_BRANCH_VIEW.match(a)) for a in args):
            return True
        return not any(a in ("--list", "-l") for a in args) and any(not a.startswith("-") for a in args)
    return False


def clean_rel(rel, allow_empty=False):
    """Относительный путь внутри worktree -> список частей. Любая подозрительная форма — CodeError."""
    rel = str(rel if rel is not None else "").replace("\\", "/").strip()
    if "\x00" in rel or len(rel) > 400:
        raise CodeError("недопустимый путь")
    if not rel or rel in (".", "/"):
        if allow_empty:
            return []
        raise CodeError("путь не указан")
    if rel.startswith("/") or re.match(r"^[A-Za-z]:", rel) or rel.startswith("//"):
        raise CodeError("нужен относительный путь внутри проекта")
    parts = [p for p in rel.split("/") if p not in ("", ".")]
    for p in parts:
        if p == ".." or p.lower() == ".git" or ":" in p or p != p.rstrip(". ") or p.split(".")[0].lower() in WINDOWS_RESERVED:
            raise CodeError("недопустимый путь: %s" % p[:60])
    return parts


def walk_dirs(dirpath, dirs):
    """Папки, в которые спускается обход поиска: без скрытых, секретных и ссылок."""
    return sorted(d for d in dirs if d.lower() not in HIDDEN_DIRS and not is_secret_name(d) and not os.path.islink(os.path.join(dirpath, d)))


def closed_rel(rel):
    """Части относительного пути, которые Session.resolve не откроет: секретное имя и .git, в worktree это файл, а не папка."""
    return any(part.lower() == ".git" or is_secret_name(part) for part in re.split(r"[\\/]", rel))


def _git_env():
    env = dict(os.environ, GIT_TERMINAL_PROMPT="0", GIT_OPTIONAL_LOCKS="0", LC_ALL="C.UTF-8", NoDefaultCurrentDirectoryInExePath="1")
    env.pop("GIT_DIR", None)
    env.pop("GIT_WORK_TREE", None)
    return env


NO_WINDOW = getattr(subprocess, "CREATE_NO_WINDOW", 0)


def command_env():
    """Окружение дочерних процессов: без секретных переменных хаба."""
    env = {k: v for k, v in os.environ.items() if not SECRET_ENV_RE.search(k) and not k.upper().startswith("BLACKFOX_")}
    if os.environ.get("BLACKFOX_NO_SHELL"):
        env["BLACKFOX_NO_SHELL"] = os.environ["BLACKFOX_NO_SHELL"]
    return env


# Движок re не отпускает GIL: шаблон модели с возвратами остановил бы весь хаб, включая Стоп и kill-switch. Поэтому и компиляция, и проход идут
# в отдельном процессе, который снимается по таймауту. Шаблон и список файлов приходят через stdin, найденное уходит построчно: снятие не теряет уже готовое.
REGEX_WORKER = r"""
import json, os, re, sys
def say(row):
    sys.stdout.write(json.dumps(row) + "\n")
    sys.stdout.flush()
job = json.loads(sys.stdin.buffer.read())
try:
    rx = re.compile(job["pattern"], re.I)
except (re.error, RecursionError, OverflowError) as exc:
    say({"error": str(exc)[:200]})
    sys.exit(0)
found = scanned = 0
for index, path in enumerate(job["files"]):
    try:
        if os.path.islink(path) or os.path.getsize(path) > job["max_size"]:
            continue
        with open(path, "rb") as source:
            raw = source.read()
    except OSError:
        continue
    if b"\x00" in raw[:8192]:
        continue
    scanned += 1
    for number, line in enumerate(raw.decode("utf-8", "replace").splitlines(), 1):
        if rx.search(line):
            say({"file": index, "line": number, "text": line.strip()[:200]})
            found += 1
            if found >= job["limit"]:
                say({"scanned": scanned, "truncated": True})
                sys.exit(0)
say({"scanned": scanned, "truncated": False})
"""


def regex_search(pattern, paths, root, limit, timeout):
    """Поиск по regex вне процесса хаба. -> {hits, scanned, truncated, timed_out?}. Таймаут снимает процесс; без единого совпадения это ошибка, а не «ничего нет»."""
    payload = json.dumps({"pattern": pattern, "files": paths, "limit": limit, "max_size": MAX_SEARCH_FILE}).encode("ascii")
    try:
        proc = subprocess.Popen([sys.executable, "-I", "-c", REGEX_WORKER], stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
                                env=command_env(), creationflags=NO_WINDOW)
    except OSError as exc:
        raise CodeError("поиск не запустился: %s" % type(exc).__name__)
    job, timed_out = None, False
    try:
        if os.name == "nt":                 # падение хаба снимет и этот процесс: сам он из зависшего regex не выйдет
            with contextlib.suppress(OSError):
                job = process_tree.Job(proc)
        try:
            out = proc.communicate(payload, timeout=timeout)[0]
        except subprocess.TimeoutExpired:
            timed_out = True
            proc.kill()
            out = proc.communicate()[0]
    finally:
        if job:
            job.close()
        if proc.poll() is None:
            proc.kill()
            proc.wait()
    hits, summary = [], None
    for raw in out.splitlines():
        try:
            row = json.loads(raw)
        except ValueError:                  # строка, оборванная снятием
            continue
        if "error" in row:
            raise CodeError("некорректное регулярное выражение: %s" % row["error"])
        if "file" in row:
            hits.append({"path": os.path.relpath(paths[row["file"]], root).replace("\\", "/"), "line": row["line"], "text": row["text"]})
        else:
            summary = row
    if timed_out and not hits:
        raise CodeError("регулярное выражение не уложилось в %g с: упростите шаблон" % timeout)
    if timed_out:
        return {"hits": hits, "scanned": len({h["path"] for h in hits}), "truncated": True, "timed_out": True}
    if summary is None:
        raise CodeError("поиск завершился сбоем")
    return {"hits": hits, "scanned": summary["scanned"], "truncated": summary["truncated"]}


class Git:
    def __init__(self, nohooks):
        self.nohooks = str(nohooks)

    def run(self, cwd, *args, timeout=60, check=True, attrs=None):
        """attrs — коммит, чьи .gitattributes действуют вместо рабочей папки. Git старше 2.41 переменную не знает и читает папку."""
        cmd = ["git", "-c", "core.hooksPath=" + self.nohooks, "-c", "core.fsmonitor=false", "-c", "core.quotepath=false", *args]
        env = dict(_git_env(), GIT_ATTR_SOURCE=attrs) if attrs else _git_env()
        try:
            r = subprocess.run(cmd, cwd=str(cwd), capture_output=True, timeout=timeout, env=env, creationflags=NO_WINDOW)
        except FileNotFoundError:
            raise CodeError("git не найден в PATH")
        except subprocess.TimeoutExpired:
            raise CodeError("git: таймаут %d с" % timeout)
        out = r.stdout.decode("utf-8", "replace")
        err = r.stderr.decode("utf-8", "replace").strip()
        if check and r.returncode != 0:
            raise CodeError("git %s: %s" % (args[0], (err or out).strip()[:600]))
        return r.returncode, out, err


class Session:
    """Одна сессия разработки: worktree + ветка + журнал событий агента (внутри процесса)."""

    def __init__(self, mgr, rec):
        self.mgr = mgr
        self.rec = rec
        self.lock = threading.RLock()
        self.seq = 0
        self._events = collections.OrderedDict()           # id -> событие; порядок = порядок последних изменений
        self.cancel = threading.Event()
        self.pending = {}                                   # id события -> {"event": Event, "decision": None|bool}
        self.agent_running = False

    # ---- свойства ----
    @property
    def id(self):
        return self.rec["id"]

    @property
    def wt(self):
        return Path(self.rec["worktree"])

    def public(self):
        return {k: self.rec.get(k) for k in ("id", "ws_id", "title", "branch", "base_branch", "base_commit", "created")} | {
            "agent_running": self.agent_running, "workspace": self.mgr.workspace_name(self.rec["ws_id"])}

    # ---- журнал событий ----
    def emit(self, event_id, **fields):
        """Создать/обновить событие. Частые обновления одного id (стриминг рассуждений) склеиваются."""
        with self.lock:
            self.seq += 1
            ev = self._events.get(event_id) or {"id": event_id, "ts": time.strftime("%Y-%m-%dT%H:%M:%S")}
            ev.update(fields, seq=self.seq)
            self._events[event_id] = ev
            self._events.move_to_end(event_id)
            while len(self._events) > MAX_EVENTS:
                self._events.popitem(last=False)
            ev = dict(ev)
        hook = getattr(self.mgr, "on_event", None)           # хаб: лента «Терминала» (вне блокировки сессии)
        if hook:
            hook(self.id, event_id)
        return ev

    def event(self, event_id):
        with self.lock:
            ev = self._events.get(event_id)
            return dict(ev) if ev else None

    def events_after(self, after, limit=200):
        out = []
        with self.lock:
            for ev in reversed(self._events.values()):
                if ev["seq"] <= after:
                    break
                out.append(dict(ev))
        out.reverse()
        return out[:limit], (out[:limit][-1]["seq"] if out else max(after, self.seq))

    def new_id(self):
        return secrets.token_hex(4)

    # ---- пути ----
    def resolve(self, rel, allow_empty=False, secret_ok=False):
        parts = clean_rel(rel, allow_empty)
        if not secret_ok and any(is_secret_name(part) for part in parts):
            raise CodeError("файл похож на секретный и недоступен: %s" % parts[-1][:60])
        root = self.wt.resolve()
        full = (root.joinpath(*parts)).resolve() if parts else root
        try:
            inside = os.path.commonpath([str(full), str(root)]) == str(root)
        except ValueError:
            inside = False
        if not inside:
            raise CodeError("путь выходит за пределы проекта")
        inner = full.relative_to(root).parts
        if any(part.lower() == ".git" for part in inner):   # разрешённый путь: короткое имя git~1 и ссылку clean_rel не видит. Общая защита Студии, «Кода» и MCP
            raise CodeError("недопустимый путь: .git")
        if not secret_ok and any(is_secret_name(part) for part in inner):
            raise CodeError("ссылка ведёт к секретному пути")
        return full

    # ---- чтение ----
    def tree(self, rel=""):
        d = self.resolve(rel, allow_empty=True, secret_ok=True)
        if not d.is_dir():
            raise CodeError("не папка")
        items = []
        for entry in sorted(os.scandir(d), key=lambda e: (not e.is_dir(follow_symlinks=False), e.name.lower())):
            if entry.name in HIDDEN_DIRS or is_secret_name(entry.name):
                continue
            if entry.is_symlink():
                continue
            is_dir = entry.is_dir(follow_symlinks=False)
            items.append({"name": entry.name, "type": "dir" if is_dir else "file", "size": None if is_dir else entry.stat().st_size})
            if len(items) >= MAX_TREE:
                break
        return {"path": "/".join(clean_rel(rel, True)), "entries": items, "truncated": len(items) >= MAX_TREE}

    def read(self, rel, offset=1, limit=400):
        p = self.resolve(rel)
        if not p.is_file():
            raise CodeError("файл не найден: %s" % str(rel)[:120])
        size = p.stat().st_size
        if size > MAX_FILE_READ:
            raise CodeError("файл больше %d МБ" % (MAX_FILE_READ // 1048576))
        raw = p.read_bytes()
        if b"\x00" in raw[:8192]:
            raise CodeError("бинарный файл")
        text = raw.decode("utf-8", "replace")
        lines = text.splitlines()
        offset = max(1, int(offset or 1))
        limit = max(1, min(2000, int(limit or 400)))
        chunk = lines[offset - 1:offset - 1 + limit]
        return {"path": "/".join(clean_rel(rel)), "text": "\n".join(chunk), "offset": offset, "lines": len(chunk), "total_lines": len(lines),
                "truncated": offset - 1 + limit < len(lines), "size": size, "crlf": "\r\n" in text}

    def search_paths(self, root, glob):
        """Файлы, доступные поиску: без скрытых папок, ссылок, секретных и слишком больших файлов."""
        for dirpath, dirs, files in os.walk(root):
            dirs[:] = walk_dirs(dirpath, dirs)
            for name in files:
                path = os.path.join(dirpath, name)
                if closed_rel(os.path.relpath(path, root)) or (glob and not fnmatch.fnmatch(name, glob)):
                    continue
                try:
                    if os.path.islink(path) or os.path.getsize(path) > MAX_SEARCH_FILE:
                        continue
                except OSError:
                    continue
                yield path

    def search(self, pattern, glob="", regex=False, max_results=100):
        """Поиск по тексту файлов worktree (без скрытых папок и секретных файлов). Потолок по времени — 5 с.
        Regex идёт в отдельном процессе (regex_search): шаблон задаёт модель, в хабе он не компилируется и не исполняется."""
        pattern = str(pattern or "")
        if not pattern or len(pattern) > 300:
            raise CodeError("шаблон поиска: 1..300 символов")
        glob = str(glob or "")[:120]
        root, hits, scanned, deadline = self.wt.resolve(), [], 0, time.monotonic() + SEARCH_SECONDS
        if regex:
            walking = itertools.takewhile(lambda _: time.monotonic() < deadline, self.search_paths(root, glob))
            paths = list(itertools.islice(walking, MAX_SEARCH_FILES))
            cut = len(paths) >= MAX_SEARCH_FILES or time.monotonic() >= deadline
            found = regex_search(pattern, paths, root, max_results, max(1, deadline - time.monotonic()))
            return dict(found, truncated=found["truncated"] or cut)
        rx = re.compile(re.escape(pattern), re.I)
        for path in self.search_paths(root, glob):
            try:
                raw = open(path, "rb").read()
            except OSError:
                continue
            if b"\x00" in raw[:8192]:
                continue
            scanned += 1
            for n, line in enumerate(raw.decode("utf-8", "replace").splitlines(), 1):
                if rx.search(line):
                    hits.append({"path": os.path.relpath(path, root).replace("\\", "/"), "line": n, "text": line.strip()[:200]})
                    if len(hits) >= max_results:
                        return {"hits": hits, "scanned": scanned, "truncated": True}
            if time.monotonic() > deadline or scanned > MAX_SEARCH_FILES:
                return {"hits": hits, "scanned": scanned, "truncated": True}
        return {"hits": hits, "scanned": scanned, "truncated": False}

    def find(self, pattern, max_results=300):
        """Файлы по маске: по имени ('*.py') или по пути ('tests/test_*.py'). Скрытые папки и секретные файлы пропускаются."""
        pattern = str(pattern or "").replace("\\", "/").strip()
        if not pattern or len(pattern) > 200:
            raise CodeError("маска: 1..200 символов")
        root, out = self.wt.resolve(), []
        for dirpath, dirs, files in os.walk(root):
            dirs[:] = walk_dirs(dirpath, dirs)
            for name in sorted(files):
                rel = os.path.relpath(os.path.join(dirpath, name), root).replace("\\", "/")
                if closed_rel(rel) or not (fnmatch.fnmatch(rel, pattern) or ("/" not in pattern and fnmatch.fnmatch(name, pattern))):
                    continue
                out.append(rel)
                if len(out) >= max_results:
                    return {"files": out, "truncated": True}
        return {"files": out, "truncated": False}

    # ---- запись (только внутри worktree) ----
    def write(self, rel, text):
        if not isinstance(text, str):           # str(None) записал бы в файл слово None вместо его содержимого
            raise CodeError("content: нужна строка")
        if len(text.encode("utf-8")) > MAX_FILE_WRITE:
            raise CodeError("файл больше %d КБ" % (MAX_FILE_WRITE // 1024))
        p = self.resolve(rel)
        if p.exists() and not p.is_file():
            raise CodeError("это не файл")
        with self.lock:
            p.parent.mkdir(parents=True, exist_ok=True)
            p.write_bytes(text.encode("utf-8"))
        return {"path": "/".join(clean_rel(rel)), "bytes": len(text.encode("utf-8"))}

    def edit(self, rel, old, new, replace_all=False):
        """Замена точного фрагмента. Если файл с CRLF, а фрагмент с LF — переводы строк согласуются автоматически."""
        if not isinstance(old, str) or not isinstance(new, str):
            raise CodeError("old, new: нужны строки")
        if not old:
            raise CodeError("old_string пуст: для нового файла используйте write_file")
        if max(len(old), len(new)) > MAX_FILE_WRITE:
            raise CodeError("фрагмент больше %d КБ" % (MAX_FILE_WRITE // 1024))
        p = self.resolve(rel)
        if not p.is_file():
            raise CodeError("файл не найден: %s" % str(rel)[:120])
        with self.lock:
            raw = p.read_bytes()
            if b"\x00" in raw[:8192]:
                raise CodeError("бинарный файл")
            text = raw.decode("utf-8")
            if "\r\n" in text and "\r" not in old:
                old, new = old.replace("\n", "\r\n"), new.replace("\r\n", "\n").replace("\n", "\r\n")
            n = text.count(old)
            if n == 0:
                raise CodeError("фрагмент не найден (точное совпадение, включая пробелы). Прочитайте файл заново и скопируйте фрагмент как есть")
            if n > 1 and not replace_all:
                raise CodeError("фрагмент встречается %d раз: добавьте контекст или replace_all=true" % n)
            # Размер считается до replace: короткий ответ модели иначе построил бы гигабайты под session.lock и GIL.
            if len(raw) + n * (len(new.encode("utf-8")) - len(old.encode("utf-8"))) > MAX_FILE_WRITE:
                raise CodeError("результат больше %d КБ" % (MAX_FILE_WRITE // 1024))
            out = text.replace(old, new) if replace_all else text.replace(old, new, 1)
            p.write_bytes(out.encode("utf-8"))
        return {"path": "/".join(clean_rel(rel)), "replaced": n if replace_all else 1}

    def delete(self, rel):
        p = self.resolve(rel)
        if not p.is_file():
            raise CodeError("файл не найден (удаляются только файлы)")
        with self.lock:
            p.unlink()
        return {"path": "/".join(clean_rel(rel)), "deleted": True}

    # ---- git ----
    def _git(self, *args, **kw):
        return self.mgr.git.run(self.wt, *args, **kw)

    def stage(self):
        """Всё из папки в служебный индекс. Атрибуты из базы: .gitattributes пишет модель, а filter и working-tree-encoding меняют блоб закрытого файла,
        и старое содержимое вышло бы в патч удалёнными строками."""
        self._git("add", "-A", attrs=self.rec["base_commit"])

    def changes(self):
        """Индекс относительно базы по всему дереву: [{status, path}]. Переименование ищется и при diff.renames=false."""
        _, out, _ = self._git("diff", "--cached", "--name-status", "-z", "-M", self.rec["base_commit"])
        parts, files = out.split("\x00"), []
        i = 0
        while i < len(parts) - 1:
            code = parts[i][:1]
            if code in ("R", "C") and i + 2 < len(parts):
                files.append({"status": code, "path": parts[i + 2], "from": parts[i + 1]})
                i += 3
            else:
                files.append({"status": code, "path": parts[i + 1]})
                i += 2
        return files

    def status(self):
        """Изменения относительно базы сессии: [{status, path}]. Новые файлы включаются (индекс — служебный, ветка сессии)."""
        with self.lock:
            self.stage()
            return self.changes()

    def diff(self, rel=""):
        """Патч относительно базы без закрытых путей. Имена считаются по всему дереву до патча: с путём в запросе git не увидел бы вторую сторону переименования,
        и `.env`, ставший `x.txt`, вышел бы новым файлом. Textconv и внешняя программа не запускаются: их выбирает .gitattributes."""
        scope = "/".join(clean_rel(rel, True))
        base = self.rec["base_commit"]
        with self.lock:
            self.stage()
            hidden = sorted({path for item in self.changes() if closed_rel(item["path"]) or closed_rel(item.get("from", "")) for path in (item["path"], item.get("from")) if path})
            if sum(len(path) + 20 for path in hidden) > MAX_HIDDEN_ARGS:
                raise CodeError("в изменениях слишком много секретных файлов: %d, патч не показан" % len(hidden))
            _, out, _ = self._git("diff", "--cached", "--no-color", "--no-textconv", "--no-ext-diff", "--stat=120", "--patch", base, "--",
                                  *([scope] if scope else []), *(":(exclude,literal)" + path for path in hidden), attrs=base)
        shown = [path for path in hidden if not scope or path == scope or path.startswith(scope + "/")]
        note = "[не показаны изменения секретных файлов: %s]\n" % ", ".join(shown[:20]) if shown else ""
        return {"diff": note + out[:MAX_DIFF], "truncated": len(out) > MAX_DIFF, "hidden": shown}

    def commit(self, message):
        message = re.sub(r"\s+", " ", str(message or "")).strip()[:200] or "BlackFox agent changes"
        with self.lock:
            self.stage()
            if self._git("diff", "--cached", "--quiet", check=False)[0] == 0:           # относительно HEAD ветки, а не базы сессии
                raise CodeError("нет изменений для коммита")
            self._git("-c", "user.name=BlackFox Agent", "-c", "user.email=agent@blackfox.local", "commit", "-q", "-m", message)
            _, head, _ = self._git("rev-parse", "--short", "HEAD")
        return {"commit": head.strip(), "message": message}

    def git_guard(self):
        """Настройки поверх config репозитория для любого git внутри команды: GIT_CONFIG_* сильнее файла, поэтому config не исполнит fsmonitor и хуки."""
        hooks = getattr(getattr(self.mgr, "git", None), "nohooks", "") or os.devnull
        return {"GIT_CONFIG_COUNT": "2", "GIT_CONFIG_KEY_0": "core.fsmonitor", "GIT_CONFIG_VALUE_0": "false", "GIT_CONFIG_KEY_1": "core.hooksPath", "GIT_CONFIG_VALUE_1": hooks}

    def run(self, command, timeout=120, cancel=None):
        """Команда разработчика в worktree. Подтверждение — на вызывающем (needs_approval). Без секретных переменных окружения.
        Команда без карточки идёт сразу в git: иначе PowerShell разобрал бы её по-своему (@C:файл подставлял слова из файла, запятая собирала массив)."""
        command = str(command or "").strip()
        if not command or len(command) > MAX_COMMAND:
            raise CodeError("команда: 1..%d символов" % MAX_COMMAND)
        if RUN_GATE is not None:
            why = RUN_GATE(self, command)
            if why:
                raise CodeError(str(why))
        timeout = max(1, min(600, int(timeout or 120)))
        env = dict(command_env(), PYTHONIOENCODING="utf-8", GIT_TERMINAL_PROMPT="0", CI="1", **self.git_guard())
        if not needs_approval(command, self.wt):
            argv = [process_tree.resolve("git", self.wt, env) or "git"] + git_words(command)
        elif os.name == "nt":               # только системный PowerShell: одноимённый файл в рабочей папке не подменит оболочку
            shell = os.path.join(os.environ.get("SystemRoot") or r"C:\Windows", "System32", "WindowsPowerShell", "v1.0", "powershell.exe")
            argv = [shell, "-NoProfile", "-NonInteractive", "-Command", command]
        else:
            argv = ["bash", "-lc", command]
        return process_tree.run(argv, self.wt, env, timeout, cancel, MAX_OUTPUT)
