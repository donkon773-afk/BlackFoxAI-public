"""Реестр рабочих папок и сессий разработки (code_workspace.py): создание worktree, слияние, удаление. Только stdlib."""
import ctypes
import itertools
import json
import os
import re
import secrets
import shutil
import stat
import threading
import time
from pathlib import Path

from code_workspace import BRANCH_PREFIX, FORBIDDEN_ROOTS, CodeError, Git, Session


MERGE_CHECK = "Проверьте папку через git status: git мог откатить её сам. Пропавшие незакоммиченные правки ищите в висячих коммитах: git fsck --lost-found"
JUNCTION = 0xA0000003                                           # IO_REPARSE_TAG_MOUNT_POINT: точка соединения Windows
GENERIC_WRITE, DELETE = 0x40000000, 0x00010000
OPEN_EXISTING, OPEN_REPARSE_POINT = 3, 0x00200000               # CreateFileW: только существующий файл, ссылку саму, а не её цель
ACCESS_DENIED = 5                                               # read-only файл не даёт писать, но git его заменяет
NO_FILE = (2, 3, 206)                                           # нет файла, нет папки, слишком длинный путь: заменять нечего, как и у os.replace
HASH_BATCH = 50                                                 # путей на вызов git: командная строка Windows ограничена


def _names(paths, limit=5):
    paths = sorted(set(paths))
    return ", ".join(paths[:limit]) + (" и ещё %d" % (len(paths) - limit) if len(paths) > limit else "") if paths else "неизвестных файлах"


def _same_file_key(path):
    """Ключ «тот же файл на диске без учёта регистра». Строже casefold: тот считает ß и ss одним именем, и игнорируемый straße.txt выглядел бы отслеживаемым
    strasse.txt, хотя для NTFS это разные файлы. Лишнее различие даёт только отказ, лишнее совпадение стёрло бы файл."""
    return path.lower(), path.upper()


LFS_CONFIG, ATTRIBUTES = _same_file_key(".lfsconfig"), _same_file_key(".gitattributes")


def _prefixes(rel):
    """Родители пути от верхнего и сам путь: a, a/b, a/b/c."""
    parts = rel.split("/")
    return ["/".join(parts[:depth]) for depth in range(1, len(parts) + 1)]


def _folds_case(root):
    """Диск этой папки считает Foo и foo одним именем. Git такие пути различает, а на регистрозависимом диске они законны."""
    try:
        return os.path.samefile(Path(root, ".git"), Path(root, ".GIT"))
    except OSError:
        return False


def _real_dir(path):
    """Настоящая папка. Ссылка и точка соединения для слияния не папка: git пишет сквозь них за пределы репозитория либо заменяет их как файл."""
    try:
        st = os.lstat(path)
    except OSError:
        return False
    return stat.S_ISDIR(st.st_mode) and getattr(st, "st_reparse_tag", 0) != JUNCTION


def _first_outside(folder, rel, known):
    """Первый путь внутри папки, которого нет в индексе, или "". Хватает одного, а игнорируемая папка бывает большой. Пустая папка содержимого не хранит."""
    stack = [(folder, rel)]
    while stack:
        path, prefix = stack.pop()
        try:
            entries = list(os.scandir(path))
        except OSError:
            return prefix
        for entry in entries:
            name = prefix + "/" + entry.name
            if _real_dir(entry.path):
                stack.append((entry.path, name))
            elif _same_file_key(name) not in known:
                return name
    return ""


def _open_error(path, access):
    """Код ошибки CreateFileW при открытии без разделения или 0. Открытие и закрытие файл не меняют, время записи тоже."""
    from ctypes import wintypes
    kernel = ctypes.WinDLL("kernel32", use_last_error=True)     # свой объект: argtypes общего ctypes.windll задели бы других
    kernel.CreateFileW.argtypes = [wintypes.LPCWSTR, wintypes.DWORD, wintypes.DWORD, wintypes.LPVOID, wintypes.DWORD, wintypes.DWORD, wintypes.HANDLE]
    kernel.CreateFileW.restype = wintypes.HANDLE
    kernel.CloseHandle.argtypes = [wintypes.HANDLE]
    handle = kernel.CreateFileW(str(path), access, 0, None, OPEN_EXISTING, OPEN_REPARSE_POINT, None)
    if handle == wintypes.HANDLE(-1).value:
        return ctypes.get_last_error()
    kernel.CloseHandle(handle)
    return 0


def _file_busy(path):
    """Занят ли файл другой программой. Перенос на своё же место этого не видит: запущенный exe и загруженную DLL переименовать можно, заменить нельзя.
    Такой образ отказывает открытию на запись и удаление без разделения. Папку так не открыть: у неё остаётся перенос, он видит открытый файл внутри."""
    try:
        if os.name == "nt" and not os.path.isdir(path):
            code = _open_error(path, GENERIC_WRITE | DELETE)
            if code == ACCESS_DENIED:
                code = _open_error(path, DELETE)
            return code not in (0, *NO_FILE)
        os.replace(path, path)
    except (FileNotFoundError, NotADirectoryError):             # файла ещё нет: заменять нечего
        return False
    except OSError:
        return True
    return False


def validate_root(path, git):
    """Корень git-репозитория, достаточно узкий и не системный. -> Path | CodeError."""
    raw = str(path or "").strip().strip('"')
    if not raw or "\x00" in raw or len(raw) > 400:
        raise CodeError("укажите путь к папке репозитория")
    p = Path(raw).expanduser()
    if not p.is_absolute():
        raise CodeError("нужен абсолютный путь")
    try:
        p = p.resolve(strict=True)
    except OSError:
        raise CodeError("папка не найдена")
    if not p.is_dir():
        raise CodeError("это не папка")
    names = [x.lower() for x in p.parts[1:]]
    home = Path.home().resolve()
    if (len(p.parts) < 3 or (names and names[0] in FORBIDDEN_ROOTS) or p == home or p in home.parents
            or any(n in (".ssh", ".gnupg", "appdata") for n in names)):
        raise CodeError("папка слишком широкая или системная: выберите корень конкретного проекта")
    _, top, _ = git.run(p, "rev-parse", "--show-toplevel")
    if Path(top.strip()).resolve() != p:
        raise CodeError("укажите корень репозитория: %s" % top.strip())
    return p


class CodeManager:
    foreign = {}                                                # записи чужой формы по имени файла

    def __init__(self, data_dir):
        self.root = Path(data_dir) / "code"
        (self.root / "worktrees").mkdir(parents=True, exist_ok=True)
        nohooks = self.root / "nohooks"
        nohooks.mkdir(exist_ok=True)
        self.git = Git(nohooks)
        self.lock = threading.RLock()
        self.on_event = None                                    # (session_id, event_id) -> None: подписка хаба на журнал сессий
        self.workspace_users = None                             # (ws_id) -> [названия проектов Студии на этой папке]: подключает хаб
        self.foreign = {"workspaces.json": [], "sessions.json": []}      # записи чужой формы: в работу не идут, _save возвращает их в файл
        self.workspaces = self._load("workspaces.json", ("id", "path", "name"))
        self.sessions = {}
        for rec in self._load("sessions.json", ("id", "worktree")):
            if not Path(rec["worktree"]).is_dir():              # worktree удалили руками — запись не поднимаем
                continue
            try:
                self.sessions[rec["id"]] = Session(self, rec)
            except Exception as e:
                print("[!] sessions.json: запись оставлена как есть: %s" % ascii(repr(e))[:300], flush=True)
                self.foreign["sessions.json"].append(rec)

    # ---- хранение ----
    def _load(self, name, fields):
        try:
            data = json.loads((self.root / name).read_text(encoding="utf-8"))
        except (OSError, ValueError):
            return []
        kept = []
        for rec in data if isinstance(data, list) else ():
            fits = isinstance(rec, dict) and all(isinstance(rec.get(key), str) for key in fields)
            (kept if fits else self.foreign[name]).append(rec)
        if self.foreign[name]:
            print("[!] %s: %d записей чужой формы оставлены как есть" % (name, len(self.foreign[name])), flush=True)
        return kept

    def _save(self):
        for name, data in (("workspaces.json", self.workspaces + self.foreign.get("workspaces.json", [])),
                           ("sessions.json", [s.rec for s in self.sessions.values()] + self.foreign.get("sessions.json", []))):
            tmp = (self.root / name).with_suffix(".tmp")
            tmp.write_text(json.dumps(data, ensure_ascii=False, indent=1), encoding="utf-8", errors="replace")
            os.replace(tmp, self.root / name)

    # ---- рабочие папки ----
    def workspace(self, ws_id):
        return next((w for w in self.workspaces if w["id"] == ws_id), None)

    def workspace_name(self, ws_id):
        w = self.workspace(ws_id)
        return w["name"] if w else ""

    def add_workspace(self, path, name=""):
        p = validate_root(path, self.git)
        with self.lock:
            if any(Path(w["path"]) == p for w in self.workspaces):
                raise CodeError("эта папка уже добавлена")
            if len(self.workspaces) >= 20:
                raise CodeError("слишком много папок (максимум 20)")
            ws = {"id": "w_" + secrets.token_hex(3), "name": (re.sub(r"\s+", " ", str(name or "")).strip() or p.name)[:60], "path": str(p)}
            self.workspaces.append(ws)
            self._save()
        return ws

    def remove_workspace(self, ws_id):
        with self.lock:
            if any(s.rec["ws_id"] == ws_id for s in self.sessions.values()):
                raise CodeError("у папки есть сессии: сначала удалите их")
            users = self.workspace_users(ws_id) if self.workspace_users else []
            if users:                                           # проект остался бы с мёртвым ws_id, и каждый его ход с инструментами падал бы
                raise CodeError("папка занята проектом Студии «%s»: сначала удалите проект или смените его папку" % users[0][:60])
            before = len(self.workspaces)
            self.workspaces = [w for w in self.workspaces if w["id"] != ws_id]
            if len(self.workspaces) == before:
                raise CodeError("папка не найдена")
            self._save()

    # ---- сессии ----
    def session(self, sid):
        s = self.sessions.get(str(sid or ""))
        if not s:
            raise CodeError("сессия не найдена")
        return s

    def list_sessions(self, studio=True):
        """studio=False — без веток Студии: их чаты разведены по владельцам, обычному админу они не принадлежат."""
        with self.lock:
            return [s.public() for s in sorted(self.sessions.values(), key=lambda s: s.rec["created"], reverse=True) if studio or not s.rec.get("studio")]

    def create_session(self, ws_id, title="", base_ref="HEAD", studio=False):
        ws = self.workspace(ws_id)
        if not ws:
            raise CodeError("папка не найдена")
        if not re.fullmatch(r"[\w./\-@^~]{1,100}", str(base_ref or "HEAD")):
            raise CodeError("недопустимая база")
        root = Path(ws["path"])
        _, commit, _ = self.git.run(root, "rev-parse", "--verify", "--quiet", str(base_ref or "HEAD") + "^{commit}")
        rc, branch, _ = self.git.run(root, "symbolic-ref", "--short", "-q", "HEAD", check=False)
        sid = secrets.token_hex(4)
        wt = self.root / "worktrees" / sid
        branch_name = BRANCH_PREFIX + sid
        self.git.run(root, "worktree", "add", "-q", "-b", branch_name, str(wt), commit.strip(), timeout=180)
        rec = {"id": sid, "ws_id": ws_id, "title": (re.sub(r"\s+", " ", str(title or "")).strip() or "Сессия " + sid)[:80], "branch": branch_name,
               "base_branch": branch.strip() if rc == 0 else "", "base_commit": commit.strip(), "worktree": str(wt),
               "created": time.strftime("%Y-%m-%dT%H:%M:%S"), "studio": bool(studio)}
        with self.lock:
            self.sessions[sid] = Session(self, rec)
            self._save()
        return self.sessions[sid]

    def merge_head(self, root):
        """Коммит незавершённого слияния в папке или ""."""
        rc, out, _ = self.git.run(root, "rev-parse", "-q", "--verify", "MERGE_HEAD", check=False)
        return out.strip() if rc == 0 else ""

    def merge_result(self, root, tip):
        """Что сделает слияние, посчитанное в объектах git: папка и индекс не меняются. -> (дерево результата, {путь: буква --name-status}).
        Именно результат, а не merge-base..tip: main мог перенести папку, и git перенесёт за ней пути ветки туда, где лежит игнорируемое."""
        rc, out, err = self.git.run(root, "merge-tree", "--write-tree", "-z", "--name-only", "HEAD", tip, check=False, timeout=120)
        if rc == 1:                                             # дерево, имена, пустая строка, сообщения
            raise CodeError("слияние не выполнено: конфликт в %s. Папка не изменена: разрешите конфликт в ветке или примите правки вручную"
                            % _names(itertools.takewhile(bool, out.split("\0")[1:])))
        if rc == 129:                                           # опции --write-tree в git старше 2.38 нет, а прежняя проверка не видит переносов
            raise CodeError("слияние не выполнено: для «Влить» нужен git 2.38 или новее. Папка не изменена: обновите git или слейте вручную")
        if rc:
            raise CodeError("слияние не выполнено: %s. Папка не изменена" % ((err or out).strip()[:500] or "git merge-tree не посчитал результат"))
        tree = out.split("\0")[0]
        _, rows, _ = self.git.run(root, "diff", "--name-status", "--no-renames", "-z", "HEAD", tree, timeout=120)
        rows = rows.split("\0")
        return tree, dict(zip(rows[1::2], rows[0::2]))

    def merge_collisions(self, root, changed, known):
        """Пути, где запись слияния заденет содержимое вне индекса. Игнорируемое git считает расходным: файл с именем data стёр бы папку data/
        и молча, и при неудачном слиянии, а вернуть её нечем. --no-overwrite-ignore с --no-ff этого не останавливает.
        Родитель-файл из индекса не мешает: без него пути нет в результате, он в changed как удаление и проверяется как правка.
        То же написание с другим регистром, которое в результате остаётся, ловит merge_case_clash.
        Папка на месте пути со статусом M — подмодуль, версию которого сдвигает ветка: git её не трогает. Файл с таким статусом, ставший папкой, виден как правка."""
        out = []
        for rel, letter in changed.items():
            if letter == "D":
                continue
            parts, full = rel.split("/"), Path(root)
            for depth, part in enumerate(parts, 1):
                full, seen = full / part, "/".join(parts[:depth])
                if not os.path.lexists(full):
                    break
                solid = _real_dir(full)
                if depth < len(parts):
                    if not solid and _same_file_key(seen) not in known:
                        out.append(seen)
                elif solid:
                    stray = letter != "M" and _first_outside(full, rel, known)
                    if stray:
                        out.append(stray)
                elif _same_file_key(rel) not in known:
                    out.append(rel)
        return out

    def merge_refusal(self, root, changed):
        """Причина не начинать слияние или "". Отказ самого git опасен: он откатывает папку через read-tree --reset -u и stash, и занятый файл
        обрывает возврат правок, а правка assume-unchanged в stash не попадает. Поэтому всё, на чём git откажет, проверяется здесь."""
        _, listed, _ = self.git.run(root, "ls-files", "-v", "-z")
        listed = [e for e in listed.split("\0") if e]
        clash = self.merge_collisions(root, changed, {_same_file_key(e[2:]) for e in listed})
        if clash:
            return "слияние заменило бы файлы вне git: %s. Папка не изменена: уберите или переименуйте их" % _names(clash)
        _, status, _ = self.git.run(root, "status", "--porcelain", "-z", "--no-renames")
        status = [e for e in status.split("\0") if e and not e.startswith("??")]
        staged = [e[3:] for e in status if e[0] != " " or e[1] == "A"]
        if staged:                                              # git требует индекс, равный HEAD, и отказывает на любом таком файле, даже вне слияния; " A" — git add -N
            return "слияние не выполнено: в индексе папки подготовлены изменения: %s. Папка не изменена: закоммитьте их или уберите из индекса" % _names(staged)
        touched = {p.casefold() for p in changed}               # здесь наоборот: лишнее совпадение только откажет
        around = {seen for p in touched for seen in _prefixes(p)}
        local = [e[3:] for e in status] + [e[2:] for e in listed if e[0].islower() or e[0] == "S"]
        overlap = [p for p in local if p.casefold() in around or touched.intersection(_prefixes(p.casefold()))]     # и родитель пути, и файл внутри него
        if overlap:
            return "слияние не выполнено: в папке есть незакоммиченные правки в тех же файлах: %s. Папка не изменена: закоммитьте или уберите их" % _names(overlap)
        aside = {p for p in local if not os.path.isdir(Path(root, p))}      # папка здесь — грязный подмодуль, его git не трогает
        busy = [p for p in {*changed, *aside} if _file_busy(Path(root, p))]  # занятый файл вне слияния обрывает откат самого git
        if busy:
            return "слияние не выполнено: файлы заняты другой программой: %s. Папка не изменена: закройте их" % _names(busy)
        return ""

    def merge_case_clash(self, root, tree, changed):
        """Написания, которые на этом диске один путь, а в результате разные: merge-tree различает регистр и конфликта не видит, а git, записав файл Foo,
        стёр бы папку foo и правки в ней. Столкновение, которое слияние не задевает, уже лежит в HEAD, и другим слияниям оно не мешает."""
        if not _folds_case(root):
            return []
        _, listed, _ = self.git.run(root, "ls-tree", "-r", "-z", "--name-only", tree, timeout=120)
        spelled = {}
        for rel in filter(None, listed.split("\0")):
            for seen in _prefixes(rel):
                spelled.setdefault(_same_file_key(seen), set()).add(seen)
        out = set()
        for rel, letter in changed.items():
            for seen in _prefixes(rel) if letter != "D" else ():
                names = spelled.get(_same_file_key(seen), ())
                if len(names) > 1:
                    out |= names
        return out

    def filter_rules(self, root, rev, rel):
        """Правила с filter= в файле атрибутов ревизии, файла нет — правил нет. Комментарий правилом не считается."""
        _, text, _ = self.git.run(root, "cat-file", "blob", "%s:%s" % (rev, rel), check=False)
        return {" ".join(line.split()) for line in text.splitlines() if "filter=" in line and not line.lstrip().startswith("#")}

    def merge_filter_changes(self, root, tree, changed):
        """Пути результата, которые меняют работу фильтров при записи файлов. .lfsconfig ветки направил бы git-lfs на её адрес, новый filter= запустил бы
        фильтр на файле, проведённом мимо предпросмотра: сессия пишет с атрибутами базы, а git merge читает атрибуты результата, и упавший фильтр бросает папку на полпути."""
        out = [p for p in changed if _same_file_key(p) == LFS_CONFIG]
        for rel in changed:
            if _same_file_key(rel.rsplit("/", 1)[-1]) == ATTRIBUTES and self.filter_rules(root, tree, rel) - self.filter_rules(root, "HEAD", rel):
                out.append(rel)
        return out

    def merge_tree_refusal(self, root, tree, changed):
        """Причина не начинать слияние, видная только по дереву результата, или ""."""
        clash = self.merge_case_clash(root, tree, changed)
        if clash:
            return "слияние не выполнено: пути отличаются только регистром: %s. На этом диске это один путь, и запись одного стёрла бы другой. Папка не изменена: переименуйте его в ветке" % _names(clash)
        filters = self.merge_filter_changes(root, tree, changed)
        if filters:
            return ("слияние не выполнено: ветка меняет настройки фильтров: %s. Git применил бы их при записи файлов, вплоть до обращения по адресу из ветки. "
                    "Папка не изменена: уберите эти правки из ветки или слейте вручную" % _names(filters))
        return ""

    def hidden_edits(self, root):
        """Файлы assume-unchanged и skip-worktree, отличные от индекса: сам git их не сравнивает. hash-object идёт через те же фильтры, что и индекс,
        поэтому CRLF на диске правкой не считается. Сбой считается отличием: лишняя копия не вредит."""
        _, listed, _ = self.git.run(root, "ls-files", "-v", "-s", "-z")
        blobs = {}
        for entry in filter(None, listed.split("\0")):          # метка, режим, блоб, стадия, табуляция, путь
            meta, rel = entry.split("\t", 1)
            tag, _, blob = meta.split(" ")[:3]
            if (tag.islower() or tag == "S") and Path(root, rel).is_file():      # skip-worktree часто без файла на диске
                blobs[rel] = blob
        names, out = list(blobs), []
        for start in range(0, len(names), HASH_BATCH):
            part = names[start:start + HASH_BATCH]
            _, ids, _ = self.git.run(root, "hash-object", "--", *part, check=False, timeout=120)
            same = dict(zip(part, ids.split()))
            out += [rel for rel in part if same.get(rel) != blobs[rel]]
        return out

    def merge_snapshot(self, root, sid):
        """Страховка на случай, если git всё же упадёт. -> (хэш снимка незакоммиченных правок или "", папка копий или "").
        stash create пишет только объект: папка и список stash те же. Правку assume-unchanged и skip-worktree он не видит, она копируется в папку хаба."""
        rc, out, err = self.git.run(root, "stash", "create", "BlackFox: снимок перед слиянием", check=False, timeout=120)
        if rc:
            raise CodeError("слияние не выполнено: снимок правок не сохранён: %s. Папка не изменена" % (err or out).strip()[:300])
        saved = self.root / "merge_saves" / ("%s-%s" % (sid, time.strftime("%Y%m%d-%H%M%S")))
        kept = False
        try:
            for rel in self.hidden_edits(root):
                (saved / rel).parent.mkdir(parents=True, exist_ok=True)
                shutil.copy2(Path(root, rel), saved / rel)
                kept = True
        except OSError as e:
            shutil.rmtree(saved, ignore_errors=True)
            raise CodeError("слияние не выполнено: копии правок не сохранены: %s. Папка не изменена" % str(e)[:300])
        return out.strip(), str(saved) if kept else ""

    def merge_aftermath(self, root, changed, snapshot, saved, partial):
        """Что осталось после падения git merge и как вернуться. partial: MERGE_HEAD нет, а файлы ветки могли лечь на диск, например при упавшем фильтре.
        Новые файлы названы по changed: занятый чужим содержимым путь дал бы отказ до git merge."""
        notes = []
        if partial:
            new = [p for p, letter in changed.items() if letter == "A" and os.path.lexists(Path(root, p))]
            notes.append("Папка могла остаться частично записанной: слияния в git нет, а файлы ветки могли уже лечь на диск. Вернуться: git reset --hard HEAD%s."
                         % (", затем удалите новые файлы ветки: %s" % _names(new) if new else ""))
        if snapshot:
            notes.append("Незакоммиченные правки лежат в снимке %s, вернуть: git stash apply %s." % (snapshot, snapshot))
        if saved:
            notes.append("Копии правок assume-unchanged и skip-worktree: %s, верните их в папку вручную." % saved)
        return " ".join(notes + [MERGE_CHECK])

    def merge(self, sid, message=""):
        """Слить ветку сессии в базовую ветку ПОЛЬЗОВАТЕЛЬСКОГО каталога (--no-ff). Результат считается заранее: конфликт и всё, что git отказался бы
        перезаписать, дают отказ до git merge, папка не меняется. Отменяется только слияние этого вызова: чужое незавершённое держит ручное
        разрешение конфликта, которого в git больше нигде нет."""
        s = self.session(sid)
        ws = self.workspace(s.rec["ws_id"])
        root = Path(ws["path"])
        if not s.rec["base_branch"]:
            raise CodeError("база сессии — не ветка: слияние выполните вручную")
        if self.merge_head(root):
            raise CodeError("в рабочей папке не завершено слияние: закончите или отмените его, папка не изменена")
        try:
            s.commit(message or s.rec["title"])
        except CodeError as e:
            if "нет изменений" not in str(e):
                raise
        _, cur, _ = self.git.run(root, "symbolic-ref", "--short", "HEAD")
        if cur.strip() != s.rec["base_branch"]:
            raise CodeError("в рабочей папке сейчас ветка %s, а база сессии — %s" % (cur.strip(), s.rec["base_branch"]))
        _, ahead, _ = self.git.run(root, "rev-list", "--count", "%s..%s" % (s.rec["base_branch"], s.rec["branch"]))
        if ahead.strip() == "0":
            raise CodeError("в ветке сессии нет новых коммитов")
        _, tip, _ = self.git.run(root, "rev-parse", "--verify", s.rec["branch"] + "^{commit}")
        tree, changed = self.merge_result(root, tip.strip())
        refusal = self.merge_refusal(root, changed) or self.merge_tree_refusal(root, tree, changed)
        if refusal:
            raise CodeError(refusal)
        snapshot, saved = self.merge_snapshot(root, s.id)
        # -s ort: тот же алгоритм, что в merge-tree, какой бы ни был pull.twohead; --no-autostash: merge.autoStash переписал бы посторонние правки
        try:
            rc, out, err = self.git.run(root, "merge", "--no-ff", "--no-autostash", "-s", "ort", "-q", "-m", "Merge %s: %s" % (s.rec["branch"], s.rec["title"]),
                                        tip.strip(), check=False, timeout=120)
        except CodeError as e:                                  # таймаут: git снят на полпути, это такое же падение
            rc, out, err = 1, "", str(e)
        if rc != 0:                                             # папка изменилась после проверки: git мог откатить её сам, и прежний вид никто не обещает
            why = (err or out).strip()[:500].rstrip(".") or "git отказал"
            started = self.merge_head(root)
            if started != tip.strip():                          # слияние, если оно есть, начато не здесь: его не трогаем
                raise CodeError("слияние не выполнено: %s. %s" % (why, self.merge_aftermath(root, changed, snapshot, saved, not started)))
            self.git.run(root, "merge", "--abort", check=False)
            raise CodeError("слияние отменено: %s. %s" % (why, self.merge_aftermath(root, changed, snapshot, saved, False)))
        if saved:                                               # слияние прошло: копии не понадобились
            shutil.rmtree(saved, ignore_errors=True)
        _, head, _ = self.git.run(root, "rev-parse", "--short", "HEAD")
        return {"merged_into": s.rec["base_branch"], "commit": head.strip()}

    def discard(self, sid):
        s = self.session(sid)
        s.cancel.set()
        root = Path(self.workspace(s.rec["ws_id"])["path"]) if self.workspace(s.rec["ws_id"]) else None
        if root and root.is_dir():
            self.git.run(root, "worktree", "remove", "--force", str(s.wt), check=False)
            if s.rec["branch"].startswith(BRANCH_PREFIX):
                self.git.run(root, "branch", "-D", s.rec["branch"], check=False)
        shutil.rmtree(s.wt, ignore_errors=True)
        with self.lock:
            self.sessions.pop(s.id, None)
            self._save()
