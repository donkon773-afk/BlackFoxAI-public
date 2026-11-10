"""Собственный реестр Студии: скиллы, плагины, слэш-команды, коннекторы. Только stdlib, не зависит от поставщиков моделей.

Скилл — папка с SKILL.md (необязательный заголовок между строками ---, дальше инструкция) и файлами рядом. Работает с любой
моделью: текст становится инструкцией хода, файлы модель читает инструментом. Плагин — папка с plugin.json и вложенными skills/ и
commands/. Команда — файл commands/<имя>.md. Всё это данные, а не код: импорт ничего не исполняет и никуда не обращается, папка
реестра не попадает в PATH, скрипт скилла запускается только копией в рабочей папке и обычной командой с карточкой. Готовые наборы
переносятся копированием в data/studio/registry, поэтому после импорта источник не нужен.
"""
import contextlib
import itertools
import json
import os
import re
import shutil
import stat
import threading
import uuid
import zipfile
import zlib
from pathlib import Path

from code_workspace import CodeError, HIDDEN_DIRS, WINDOWS_RESERVED, clean_rel, is_secret_name
from hub_files import bounded_zip
from studio_core import StudioError, clip, text_field

NAME_RE = re.compile(r"^\w(?:[\w.\-]{0,58}[\w\-])?$")      # не только точки и без точки на конце: Windows её отбросит
MAX_SKILL = 200_000
MAX_READ = 40_000                       # символов текста уходит модели за один вызов
MAX_LISTED = 100                        # файлов в ответе use_skill
MAX_DEPTH = 16
MAX_FILE_BYTES = 8 * 1024 * 1024
MAX_SKILL_BYTES = 64 * 1024 * 1024
MAX_IMPORT_FILES = 400                  # файлов в одном скилле
MAX_PLUGIN_FILES = 4000                 # файлов в плагине и в архиве
MAX_PLUGIN_BYTES = 256 * 1024 * 1024
MAX_ARCHIVE = 32 * 1024 * 1024          # размер самого файла архива: оглавление разбирается в памяти
BAD_NAME_CHARS = re.compile(r'[<>"|?*\x00-\x1f]')          # на Windows такое имя создаст другой файл или не создаст никакого
BLOCK_HEAD = re.compile(r"([>|])([1-9]?[+\-]?|[+\-]?[1-9]?)")
PLACE = re.compile(r"\$\{CLAUDE_SKILL_DIR\}|\$ARGUMENTS\[(\d{1,4})\]|\$ARGUMENTS|\$(\d{1,4})(?!\d)")
FLOW_ITEM = re.compile(r"""\s*("[^"]*"|'[^']*'|[^,\s][^,]*)""")
ESCAPES = {"n": "\n", "t": "\t", "r": "\r", '"': '"', "\\": "\\", "/": "/"}
PLUGIN_EXTRAS = {"hooks": "хуки", "agents": "агенты", ".mcp.json": "MCP-серверы"}     # не переносятся: это исполнение
BUILTIN_COMMANDS = [
    ("new", "Новый чат"), ("clear", "Новый чат с теми же моделями"), ("model", "Выбрать модели чата"), ("together", "Как работают модели вместе"),
    ("effort", "Усилие модели"), ("mode", "Режим: разговор, план, правки"), ("files", "Рабочая папка"), ("diff", "Изменения чата"),
    ("artifacts", "Артефакты"), ("computer", "Управление компьютером"), ("voice", "Голосовой разговор"), ("skills", "Скиллы"),
    ("plugins", "Плагины"), ("connectors", "Коннекторы"), ("settings", "Настройки Студии"), ("stop", "Остановить работу"), ("help", "Команды Студии"),
]


def good_name(name):
    """Имя становится папкой реестра: «..», «keep.» и nul туда не попадают."""
    name = str(name)
    return bool(NAME_RE.fullmatch(name)) and name.split(".")[0].lower() not in WINDOWS_RESERVED


def is_link(path):
    """Ссылка, junction и любая другая точка повторной обработки. os.path.isjunction есть только с Python 3.12, а сборка выпуска допускает 3.10."""
    if os.path.islink(path) or getattr(os.path, "isjunction", lambda _: False)(path):
        return True
    try:
        return bool(getattr(os.lstat(path), "st_file_attributes", 0) & stat.FILE_ATTRIBUTE_REPARSE_POINT)
    except (OSError, ValueError):
        return False


def read_meta(path):
    """plugin.json -> словарь. Сломанный файл не должен закрывать список источников."""
    try:
        meta = json.loads(path.read_text(encoding="utf-8"))
    except (OSError, ValueError):
        return None
    return meta if isinstance(meta, dict) else None


def read_text(path):
    with open(path, encoding="utf-8", errors="replace") as source:
        return source.read(MAX_SKILL)


# ---- заголовок: подмножество YAML. Зависимостей у ядра нет, поэтому разбор свой: один проход по строкам, сбоев нет ----
def is_key(line):
    """Строка верхнего уровня «ключ: значение». Вложенное (metadata:) ключом верхнего уровня не считается."""
    key, sep, value = line.partition(":")
    return bool(sep) and line[0] not in " \t#-" and (not value or value[0] in " \t") and bool(key.strip(" \t\"'"))


def drop_comment(text):
    return text.split(" #", 1)[0].rstrip()


def fold(rows):
    """Значение после >: соседние строки становятся одной, пустая строка — переводом, строка с большим отступом остаётся собой."""
    parts, gap, deep = [], 0, False
    for row in rows:
        if not row:
            gap += 1
            continue
        inner = row[0] in " \t"
        if parts:
            parts.append("\n" * (gap + (1 if deep or inner else 0)) if gap or deep or inner else " ")
        parts.append(row)
        gap, deep = 0, inner
    return "".join(parts)


def block_scalar(lines, at, match):
    """Значение после > или |: строки с отступом и пустые. -> (текст, следующая строка)."""
    stop, mark = at, match.group(2)
    while stop < len(lines) and (not lines[stop].strip() or lines[stop][0] in " \t"):
        stop += 1
    taken = lines[at:stop]
    digit = next((c for c in mark if c.isdigit()), "")
    base = int(digit) if digit else next((len(x) - len(x.lstrip(" \t")) for x in taken if x.strip()), 0)
    rows = [x[base:] if x.strip() else "" for x in taken]
    tail = len(rows)
    while tail and not rows[tail - 1]:
        tail -= 1
    rows, blank = rows[:tail], len(rows) - tail
    text = "\n".join(rows) if match.group(1) == "|" else fold(rows)
    if "-" in mark or not text:
        return text, stop
    return text + ("\n" * (blank + 1) if "+" in mark else "\n"), stop


def closed(text, mark):
    """Часть значения в кавычках. -> (текст без экранирования, встретилась ли закрывающая кавычка)."""
    out, pos, size = [], 0, len(text)
    while pos < size:
        char = text[pos]
        if char == mark:
            if mark != "'" or text[pos + 1:pos + 2] != "'":
                return "".join(out), True
            out.append("'")
            pos += 2
        elif char == "\\" and mark == '"' and pos + 1 < size:
            code = text[pos + 1]
            out.append(ESCAPES.get(code, "\\" + code))
            pos += 2
        else:
            out.append(char)
            pos += 1
    return "".join(out), False


def quoted(lines, at, first):
    """Значение в кавычках, в том числе на нескольких строках. Незакрытая кавычка кончается на следующем ключе: строки не просматриваются повторно, разбор линеен."""
    mark, text, parts = first[0], first[1:], []
    while True:
        piece, done = closed(text, mark)
        parts.append(piece)
        if done or at >= len(lines) or (lines[at] and is_key(lines[at])):
            return " ".join(x for x in parts if x), at
        text = lines[at].strip()
        at += 1


def plain(lines, at, first):
    """Обычное значение и его продолжение на строках с отступом."""
    parts = [drop_comment(first)] if first else []
    while at < len(lines):
        line = lines[at]
        if line.strip() and line[0] in " \t":
            parts.append(drop_comment(line.strip()))
        elif line.strip() or at + 1 >= len(lines) or lines[at + 1][:1] not in (" ", "\t"):
            break
        at += 1
    return " ".join(x for x in parts if x), at


def flow_list(value):
    """[a, "b, c"] -> список. Без закрывающей скобки в конце — обычная строка: так пишут и описание «[черновик] текст»."""
    text = drop_comment(value)
    if not text.endswith("]"):
        return None
    try:
        rows = json.loads(text)
        if isinstance(rows, list):
            return [str(x) for x in rows]
    except ValueError:
        pass
    return [item.strip().strip("\"'") for item in FLOW_ITEM.findall(text[1:-1])]


def item_list(lines, at):
    """Список строками «- значение», с отступом и без него."""
    rows = []
    while at < len(lines):
        line = lines[at].strip()
        if line[:2] == "- " or line == "-":
            rows.append(line[1:].strip().strip("\"'"))
        elif line and lines[at][0] not in " \t":
            break
        at += 1
    return rows, at


def head_fields(block):
    """Текст между чертами -> {ключ: строка | список строк}. Неизвестные формы дают строку, а не отказ: сломанный заголовок не закрывает реестр."""
    lines = [line[:-1] if line.endswith("\r") else line for line in block.split("\n")]
    fields, at = {}, 0
    while at < len(lines):
        line = lines[at]
        at += 1
        if not line or not is_key(line):
            continue
        key, _, value = line.partition(":")
        key, value = key.strip(" \t\"'"), value.strip()
        style = BLOCK_HEAD.fullmatch(drop_comment(value)) if value[:1] in (">", "|") else None
        rows = flow_list(value) if value[:1] == "[" else None
        if style:
            fields[key], at = block_scalar(lines, at, style)
        elif value[:1] in ('"', "'"):
            fields[key], at = quoted(lines, at, value)
        elif rows is not None:
            fields[key] = rows
        elif not value and lines[at:at + 1] and lines[at].strip()[:1] == "-":
            fields[key], at = item_list(lines, at)
        else:
            fields[key], at = plain(lines, at, value)
    return fields


def parse_head(text):
    """-> (поля заголовка, тело)."""
    text = text[1:] if text.startswith("﻿") else text
    # Без закрывающей черты шаблон отступал бы по \s* и от каждого перевода строки шёл до конца текста.
    match = re.match(r"^---\s*\r?\n(.*?)\r?\n---\s*\r?\n?", text, re.S) if "\n---" in text else None
    return (head_fields(match.group(1)), text[match.end():]) if match else ({}, text)


def field(fields, key, limit=300):
    """Значение поля одной строкой: заголовок может дать и список."""
    value = fields.get(key, "")
    return clip(re.sub(r"\s+", " ", ", ".join(value) if isinstance(value, list) else str(value)).strip(), limit).replace("\n", " ")


def flag(fields, key, default):
    value = field(fields, key).lower()
    return True if value in ("true", "yes", "on") else False if value in ("false", "no", "off") else default


def identity(fields, body, fallback):
    """-> (имя, описание). Заголовок необязателен; первая непустая строка заменяет отсутствующее описание."""
    name, about = field(fields, "name"), field(fields, "description", 400)
    if not about:
        about = clip(next((x.strip("# ").strip() for x in body.splitlines() if x.strip()), ""), 400).replace("\n", " ")
    return name if good_name(name) else fallback, about


def parse_skill(text, fallback):
    """-> (имя, описание, тело)."""
    fields, body = parse_head(text)
    return (*identity(fields, body, fallback), body)


def dump_head(fields):
    """Заголовок файла. Значения в кавычках: описание «> текст» или «а # б» иначе разобралось бы как блок и как комментарий."""
    lines = ["---"]
    for key, value in fields.items():
        if re.fullmatch(r"[\w.\-]{1,60}", key):
            lines.append("%s: %s" % (key, value if value in ("true", "false") else json.dumps(value, ensure_ascii=False)))
    return "\n".join(lines) + "\n---\n\n"


# ---- аргументы ----
def split_args(text):
    """Слова аргументов: кавычки объединяют, незакрытая кавычка — обычный символ. Безуспешный поиск кавычки каждого вида случается один раз: дальше таких кавычек нет."""
    words, pos, size = [], 0, len(text)
    while pos < size:
        char = text[pos]
        if char.isspace():
            pos += 1
            continue
        end = text.find(char, pos + 1) if char in "\"'" else -1
        if end > 0:
            words.append(text[pos + 1:end])
            pos = end + 1
            continue
        stop = pos
        while stop < size and not text[stop].isspace():
            stop += 1
        words.append(text[pos:stop])
        pos = stop
    return words


def fill(body, args, folder):
    """$ARGUMENTS, $ARGUMENTS[N], $N (с нуля) и ${CLAUDE_SKILL_DIR}. Один проход: значение аргумента заново не разбирается. Вставки !`команда` и @файл остаются текстом:
    хаб их не исполняет и не читает. -> (текст, встретились ли аргументы)."""
    words, used = split_args(args), []

    def put(match):
        if match.group() == "${CLAUDE_SKILL_DIR}":
            return str(folder)
        used.append(1)
        index = match.group(1) or match.group(2)
        if index is None:
            return args
        return words[int(index)] if int(index) < len(words) else ""
    return PLACE.sub(put, body), bool(used)


# ---- файлы ----
class Limit(StudioError):
    """Превышен предел: скилл не переносится, прежняя копия остаётся."""


class Budget:
    """Остаток файлов и байт. parent — общий предел плагина."""

    def __init__(self, files, size, parent=None):
        self.files, self.size, self.parent = files, size, parent

    def take(self, files, size):
        self.files -= files
        self.size -= size
        if self.files < 0:
            raise Limit("слишком много файлов")
        if self.size < 0:
            raise Limit("слишком большой объём")
        if self.parent:
            self.parent.take(files, size)


def big_file(name):
    return "файл %s больше %d МБ" % (str(name)[:60], MAX_FILE_BYTES // (1 << 20))


def walk_files(source, left_out=None):
    """Обычные файлы папки: (путь, относительное имя через /, размер). Ссылки, junction и секретные имена не проходят и попадают в left_out,
    служебные папки (.git, node_modules) пропускаются молча."""
    stack = [(Path(source), "", 0)]
    while stack:
        folder, prefix, depth = stack.pop()
        with os.scandir(folder) as scan:
            entries = sorted(scan, key=lambda e: e.name)
        for entry in entries:
            rel = prefix + entry.name
            if entry.name.lower() in HIDDEN_DIRS:
                continue
            if is_secret_name(entry.name) or is_link(entry.path):
                if left_out is not None:
                    left_out.append(rel)
            elif entry.is_dir(follow_symlinks=False):
                if depth >= MAX_DEPTH:
                    raise Limit("слишком большая вложенность папок")
                stack.append((Path(entry.path), rel + "/", depth + 1))
            elif entry.is_file(follow_symlinks=False):
                yield Path(entry.path), rel, entry.stat(follow_symlinks=False).st_size


def copy_stream(source, target, budget, left):
    """Потоком, со счётом настоящих байт: файл мог вырасти после обхода, а размер в архиве мог быть ложным."""
    for chunk in iter(lambda: source.read(1 << 20), b""):
        left -= len(chunk)
        if left < 0:
            raise Limit(big_file(getattr(source, "name", "")))
        budget.take(0, len(chunk))
        target.write(chunk)


def skill_folders(root):
    """Папки скиллов прямо внутри root. Ссылка на папку вывела бы за пределы источника."""
    return [path.parent for path in sorted(Path(root).glob("*/SKILL.md")) if not is_link(path.parent) and not is_link(path)]


def plugin_skills(root):
    """Папки скиллов плагина. Ссылка на саму skills вывела бы за пределы источника так же, как ссылка на папку скилла."""
    return [] if is_link(root / "skills") else skill_folders(root / "skills")


def skill_name(folder, hint=None):
    return parse_skill(read_text(folder / "SKILL.md"), hint or folder.name)[0]


def plugin_manifest(root):
    for path in (root / ".claude-plugin" / "plugin.json", root / "plugin.json"):
        if path.is_file() and not is_link(path):
            return read_meta(path)
    return None


def local_path(path):
    """Судит по разобранному пути, без обращения к диску. Строка не годится: Path делает сетевым и /\\server\\share, и \\/server/share, и \\/?/UNC/server/share. Подходит только обычный диск."""
    return path.is_absolute() and bool(re.fullmatch(r"[A-Za-z]:", path.drive) if os.name == "nt" else path.root == "/")


def plugin_extras(root):
    return [title for name, title in PLUGIN_EXTRAS.items() if (root / name).exists()]


def inside(folder, target):
    try:
        return os.path.commonpath([str(target), str(folder)]) == str(folder)
    except ValueError:
        return False


def zip_parts(name):
    """Имя в архиве -> части пути. Всё, что вывело бы за папку распаковки или значит на Windows другое, — отказ всего архива, а не пропуск."""
    try:
        parts = clean_rel(name)
    except CodeError:
        raise StudioError("Архив отклонён: недопустимый путь %s" % str(name)[:80]) from None
    if BAD_NAME_CHARS.search("".join(parts)):
        raise StudioError("Архив отклонён: недопустимый путь %s" % str(name)[:80])
    return parts


def zip_entries(archive):
    """Проверка оглавления до первой записи на диск. -> ([(элемент, части пути)], число пропущенных секретных файлов). Размеры в оглавлении могут лгать, поэтому при распаковке байты считаются ещё раз."""
    rows, seen, budget = [], set(), Budget(MAX_PLUGIN_FILES, MAX_PLUGIN_BYTES)
    hidden = 0
    for info in archive.infolist():
        if not bounded_zip(info):               # первой строкой: и для файла, который импорт пропустил бы, отказ всему архиву
            raise StudioError("Архив отклонён: метод сжатия не поддерживается (%s), нужен deflate" % info.filename[:80])
        mode = info.external_attr >> 16
        kind = stat.S_IFMT(mode)
        if stat.S_ISLNK(mode) or info.external_attr & stat.FILE_ATTRIBUTE_REPARSE_POINT or (kind and kind not in (stat.S_IFREG, stat.S_IFDIR)):
            raise StudioError("Архив отклонён: ссылка внутри (%s)" % info.filename[:80])
        if info.flag_bits & 1:
            raise StudioError("Архив отклонён: файлы зашифрованы")
        if any(part.lower() in HIDDEN_DIRS for part in info.filename.replace("\\", "/").split("/")):
            continue
        parts = zip_parts(info.filename)
        if info.is_dir():
            continue
        if any(is_secret_name(part) for part in parts):
            hidden += 1
            continue
        if info.file_size > MAX_FILE_BYTES:
            raise StudioError("Архив отклонён: " + big_file(parts[-1]))
        key = "/".join(parts).casefold()
        if key in seen:
            raise StudioError("Архив отклонён: два файла с одним именем")
        seen.add(key)
        budget.take(1, info.file_size)
        rows.append((info, parts))
    return rows, hidden


def unzip(path, stage):
    """Распаковка как данные, в служебную папку реестра. -> число пропущенных секретных файлов."""
    try:
        with zipfile.ZipFile(path) as archive:
            rows, hidden = zip_entries(archive)
            budget = Budget(MAX_PLUGIN_FILES, MAX_PLUGIN_BYTES)
            for info, parts in rows:
                target = stage.joinpath(*parts)
                target.parent.mkdir(parents=True, exist_ok=True)
                with archive.open(info) as src, open(target, "xb") as dst:
                    copy_stream(src, dst, budget, MAX_FILE_BYTES)
            return hidden
    except (zipfile.BadZipFile, zipfile.LargeZipFile, zlib.error, EOFError, RuntimeError, NotImplementedError, OSError) as exc:
        raise StudioError("Архив не прочитан: " + type(exc).__name__) from None


def new_report():
    return {"copied": 0, "skills": [], "plugins": [], "skipped": [], "left_out": [], "dropped": []}


def finished(report):
    """Ничего не перенесено, но причина есть: это отказ, а не успех с нулём."""
    if not report["copied"] and report["skipped"]:
        row = report["skipped"][0]
        raise StudioError("%s: %s" % (row["name"], row["why"]))
    return dict(report, left_out=len(report["left_out"]))


class Registry:
    def __init__(self, root, home=None):
        self.root = Path(root)
        self.home = Path(home) if home else Path.home()
        for sub in ("skills", "plugins", "commands"):
            (self.root / sub).mkdir(parents=True, exist_ok=True)
        self.state_path = self.root / "state.json"
        self.lock = threading.RLock()
        try:
            self.state = json.loads(self.state_path.read_text(encoding="utf-8"))
        except (OSError, ValueError):
            self.state = {"disabled": []}
        self._recover()

    def _recover(self):
        """Хаб упал во время импорта: копия, ждавшая замены, не нужна, а отодвинутая прежняя возвращается на место, если новой там нет."""
        for path in self.root.glob(".import-*"):
            shutil.rmtree(path, ignore_errors=True) if path.is_dir() else path.unlink(missing_ok=True)
        for path in self.root.glob(".swap-*"):
            section, _, name = path.name[len(".swap-"):].partition("-")
            target = self.root / section / name
            if section in ("skills", "plugins") and good_name(name) and not target.exists():
                with contextlib.suppress(OSError):      # занятая папка не должна закрывать Студию: остаётся до следующего запуска
                    os.replace(path, target)
            else:
                shutil.rmtree(path, ignore_errors=True)

    def save_state(self):
        tmp = self.state_path.with_suffix(".tmp")
        tmp.write_text(json.dumps(self.state, ensure_ascii=False), encoding="utf-8", errors="replace")
        os.replace(tmp, self.state_path)

    def enabled(self, key):
        return key not in self.state.get("disabled", [])

    def toggle(self, key, on):
        if not re.fullmatch(r"(skill|plugin|command):[\w.:\-]{1,130}", str(key)):
            raise StudioError("Некорректный элемент реестра")
        with self.lock:
            rows = [x for x in self.state.get("disabled", []) if x != key]
            self.state["disabled"] = rows if on else rows + [key]
            self.save_state()

    def origins(self):
        """Откуда перенесён скилл: {папка: {"source": подпись}}. Нет записи — скилл создан здесь, его можно править."""
        return self.state.get("origins") or {}

    # ---- перечень ----
    def _skills_in(self, folder, prefix, source):
        out, origins = [], self.origins()
        for path in sorted(Path(folder).glob("*/SKILL.md")):
            try:
                text = read_text(path)
            except OSError:
                continue
            fields, body = parse_head(text)
            name, about = identity(fields, body, path.parent.name)
            full = prefix + name
            origin = None if prefix else origins.get(path.parent.name)
            out.append({"name": full, "description": about, "source": origin["source"] if origin else source, "kind": "plugin" if prefix else "imported" if origin else "own",
                        "editable": not prefix and not origin, "path": path, "dir": path.parent, "enabled": self.enabled("skill:" + full), "argument_hint": field(fields, "argument-hint", 120),
                        "model_invocable": not flag(fields, "disable-model-invocation", False), "user_invocable": flag(fields, "user-invocable", True),
                        "info": {key.replace("-", "_"): field(fields, key) for key in ("allowed-tools", "model", "effort")}})
        return out

    def skills(self):
        out = self._skills_in(self.root / "skills", "", "свой")
        for plugin in self.plugins():
            if plugin["enabled"]:
                out += self._skills_in(self.root / "plugins" / plugin["id"] / "skills", plugin["id"] + ":", plugin["id"])
        return out

    def find(self, name):
        return next((s for s in self.skills() if s["name"] == name), None)

    def for_model(self, off=()):
        """Скиллы, которые модель видит и может загрузить. Один перечень на prompt, use_skill, skill_file и skill_copy."""
        return [s for s in self.skills() if s["enabled"] and s["model_invocable"] and s["name"] not in off]

    def plugins(self):
        out = []
        for path in sorted((self.root / "plugins").glob("*/plugin.json")):
            meta = read_meta(path) or {}
            pid = path.parent.name
            out.append({"id": pid, "name": str(meta.get("name") or pid)[:80], "version": str(meta.get("version") or "")[:30],
                        "description": clip(meta.get("description"), 300), "enabled": self.enabled("plugin:" + pid),
                        "skills": len(list(path.parent.glob("skills/*/SKILL.md"))), "commands": len(list(path.parent.glob("commands/*.md")))})
        return out

    def _commands_in(self, folder, prefix, source):
        out = []
        for path in sorted(Path(folder).glob("*.md")):
            try:
                text = read_text(path)
            except OSError:
                continue
            fields, body = parse_head(text)
            about = identity(fields, body, path.stem)[1]
            out.append({"name": prefix + path.stem, "description": about, "source": source, "path": path, "kind": "prompt", "enabled": self.enabled("command:" + prefix + path.stem),
                        "argument_hint": field(fields, "argument-hint", 120), "user_invocable": flag(fields, "user-invocable", True)})
        return out

    def commands(self):
        out = [{"name": n, "description": d, "source": "Студия", "kind": "builtin", "enabled": True} for n, d in BUILTIN_COMMANDS]
        out += self._commands_in(self.root / "commands", "", "свой")
        for plugin in self.plugins():
            if plugin["enabled"]:
                out += self._commands_in(self.root / "plugins" / plugin["id"] / "commands", plugin["id"] + ":", plugin["id"])
        return out

    @staticmethod
    def _public(row):
        return {k: v for k, v in row.items() if k not in ("path", "dir")}

    def _counted(self, row):
        try:
            return dict(self._public(row), files=sum(1 for _ in itertools.islice(walk_files(row["dir"]), MAX_PLUGIN_FILES)))
        except (OSError, StudioError):
            return dict(self._public(row), files=0)

    def public(self, builtin_only=False):
        if builtin_only:
            return {"skills": [], "plugins": [], "commands": [self._public(c) for c in self.commands() if c["kind"] == "builtin"]}
        return {"skills": [self._counted(s) for s in self.skills()], "plugins": self.plugins(), "commands": [self._public(c) for c in self.commands()]}

    # ---- файлы скилла ----
    @staticmethod
    def files(row):
        return [{"path": rel, "size": size} for _, rel, size in itertools.islice(walk_files(row["dir"]), MAX_PLUGIN_FILES)]

    @staticmethod
    def locate(row, rel, allow_empty=False):
        """Путь внутри папки скилла: проверяется после resolve(), секретные имена — и в запросе, и в настоящем пути."""
        folder = row["dir"].resolve()
        parts = clean_rel(rel, allow_empty)
        full = folder.joinpath(*parts).resolve()
        if not inside(folder, full):
            raise CodeError("путь выходит за пределы скилла")
        if any(is_secret_name(part) for part in (*parts, *full.relative_to(folder).parts)):
            raise CodeError("файл похож на секретный и недоступен")
        return full

    def read_file(self, row, rel):
        """Текстовый файл скилла, до MAX_READ символов. Двоичный файл — отказ: модели в нём читать нечего."""
        full = self.locate(row, rel)
        if not full.is_file():
            raise CodeError("файл не найден: %s" % str(rel)[:120])
        with open(full, "rb") as source:
            raw = source.read(MAX_READ * 4 + 4)
        if b"\x00" in raw:
            raise CodeError("двоичный файл")
        try:
            text = raw.decode("utf-8")
        except UnicodeDecodeError as exc:
            if exc.start < len(raw) - 4 or len(raw) <= MAX_READ * 4:   # у обрезанного файла последний символ бывает неполным
                raise CodeError("двоичный файл") from None
            text = raw[:exc.start].decode("utf-8")
        size = full.stat().st_size
        if size <= len(raw) and len(text) <= MAX_READ:
            return text
        return "%s\n…[обрезано: показано %d символов, размер файла %d байт]" % (text[:MAX_READ], min(len(text), MAX_READ), size)

    @staticmethod
    def body(row):
        return parse_skill(read_text(row["path"]), row["name"])[2]

    def model_text(self, row, args=""):
        """Ответ use_skill: инструкция и перечень файлов рядом с ней."""
        text = clip(fill(self.body(row), args, row["dir"])[0], MAX_READ)
        rows = [x for x in self.files(row) if x["path"] != "SKILL.md"]
        if not rows:
            return text
        lines = ["- %s (%d байт)" % (clip(x["path"], 180), x["size"]) for x in rows[:MAX_LISTED]]
        if len(rows) > MAX_LISTED:
            lines.append("…и ещё %d" % (len(rows) - MAX_LISTED))
        return "%s\n\nФайлы скилла. skill_file прочитает текстовый файл, skill_copy скопирует файл или папку в рабочую папку:\n%s" % (text, "\n".join(lines))

    def view(self, name, path=None):
        """Для окна настроек: тело и файлы скилла или один файл."""
        row = self.find(name)
        if not row:
            raise StudioError("Скилл не найден", 404)
        if path:
            return {"file": {"path": str(path)[:400], "text": self.read_file(row, path)}}
        return {"skill": dict(self._public(row), body=self.body(row), files=self.files(row))}

    def pick(self, row, rel):
        """Что копирует skill_copy. -> ([(файл, имя относительно выбранного)], выбран ли один файл). Пределы те же, что у импорта: файл на диске могли изменить руками."""
        full, budget = self.locate(row, rel, True), Budget(MAX_IMPORT_FILES, MAX_SKILL_BYTES)
        if full.is_file():
            rows = [(full, full.name, full.stat().st_size)]
        elif full.is_dir():
            rows = list(itertools.islice(walk_files(full), MAX_IMPORT_FILES + 1))
        else:
            raise CodeError("файл не найден: %s" % str(rel)[:120])
        for _, inner, size in rows:
            budget.take(1, size)
            if size > MAX_FILE_BYTES:
                raise Limit(big_file(inner))
        if not rows:
            raise CodeError("в папке нет файлов")
        return [(path, inner) for path, inner, _ in rows], full.is_file()

    # ---- раскрытие в ходе ----
    def skill_text(self, name, args="", off=()):
        row = next((s for s in self.skills() if s["name"] == name and s["enabled"] and s["name"] not in off), None)
        return None if row is None else fill(self.body(row), args, row["dir"])[0]

    def expand(self, text, off=()):
        """`/имя аргументы` → (текст для модели, инструкция скилла). Встроенные команды обрабатывает интерфейс."""
        match = re.match(r"/([\w.:\-]{1,130})(?:\s+(.*))?$", text or "", re.S)
        if not match:
            return text, ""
        name, args = match.group(1), (match.group(2) or "").strip()
        command = next((c for c in self.commands() if c["name"] == name and c["kind"] == "prompt" and c["enabled"]), None)
        if command:
            body, used = fill(parse_skill(read_text(command["path"]), name)[2], args, command["path"].parent)
            return (body if used else body + ("\n\n" + args if args else "")), ""
        skill = self.skill_text(name, args, off)
        if skill is not None:
            return args or "Выполни скилл.", skill
        return text, ""

    # ---- изменение ----
    def _write(self, path, text):
        """Запись целиком через временный файл: сбой не оставит половину инструкции."""
        tmp = self.root / (".import-" + uuid.uuid4().hex[:8])
        tmp.write_text(text, encoding="utf-8", errors="replace")
        os.replace(tmp, path)

    def save_skill(self, name, about, body):
        name = text_field(name, "name", 60)
        if not good_name(name):
            raise StudioError("Имя скилла: буквы, цифры, точка, дефис")
        body = text_field(body, "body", MAX_SKILL)
        with self.lock:
            row = self.find(name)
            if row and not row["editable"]:
                raise StudioError("Перенесённый скилл здесь не меняется: его обновляет повторный импорт", 409)
            folder = row["dir"] if row else self.root / "skills" / name      # имя из заголовка может отличаться от папки
            path = folder / "SKILL.md"
            fields = parse_head(read_text(path))[0] if path.is_file() else {}     # поля, которых нет в форме, не теряются при правке тела
            folder.mkdir(exist_ok=True)
            fields.update(description=re.sub(r"\s+", " ", str(about or ""))[:400])
            self._write(path, dump_head({**fields, "name": name}) + body)

    def save_command(self, name, about, body):
        name = text_field(name, "name", 60)
        if not good_name(name) or name in {n for n, _ in BUILTIN_COMMANDS}:
            raise StudioError("Имя команды занято или недопустимо")
        head = dump_head({"description": re.sub(r"\s+", " ", str(about or ""))[:400]})
        self._write(self.root / "commands" / (name + ".md"), head + text_field(body, "body", MAX_SKILL))

    def delete(self, kind, name):
        if not good_name(name):
            raise StudioError("Некорректное имя")
        with self.lock:
            if kind == "skill":
                row = next((s for s in self.skills() if s["name"] == name and s["kind"] != "plugin"), None)
                folder = row["dir"].name if row else name    # имя из заголовка может отличаться от папки
                self._remove("skills", folder)
                self.state.get("origins", {}).pop(folder, None)
            elif kind == "plugin":
                self._remove("plugins", name)
            elif kind == "command":
                (self.root / "commands" / (name + ".md")).unlink(missing_ok=True)
            else:
                raise StudioError("Неизвестный тип")
            self.state["disabled"] = [x for x in self.state.get("disabled", []) if x != "%s:%s" % (kind, name)]
            self.save_state()

    def _remove(self, section, name):
        """Удаление только прямого ребёнка раздела реестра."""
        base = (self.root / section).resolve()
        target = (base / name).resolve()
        if target.parent != base:
            raise StudioError("Некорректное имя")
        shutil.rmtree(target, ignore_errors=True)

    # ---- импорт ----
    def sources(self, projects=()):
        """Что можно перенести с этой машины: папки готовых скиллов других клиентов и .claude/skills проектов. Только чтение."""
        out = []
        for sid, title, folder, label in (("personal", "Личные скиллы", self.home / ".claude" / "skills", "личные"), ("agents", "Скиллы агентов", self.home / ".agents" / "skills", "~/.agents")):
            if folder.is_dir():
                out.append({"id": sid, "name": title, "path": str(folder), "label": label, "skills": len(skill_folders(folder))})
        for project in projects:
            base = Path(project.get("path") or "")
            folder = base / ".claude" / "skills"
            # Папка проекта — содержимое репозитория: ссылка в ней вывела бы к личным файлам владельца.
            if project.get("path") and folder.is_dir() and not is_link(base / ".claude") and not is_link(folder):
                out.append({"id": "project:" + project["id"], "name": "Проект «%s»" % project.get("name", ""), "path": str(folder), "label": "проект " + str(project.get("name", ""))[:60],
                            "skills": len(skill_folders(folder))})
        for base in (self.home / ".claude" / "plugins" / "cache", self.home / ".claude" / "plugins" / "synced"):
            for manifest in list(base.glob("*/*/*/.claude-plugin/plugin.json")) + list(base.glob("*/*/.claude-plugin/plugin.json")):
                root = manifest.parent.parent
                meta = read_meta(manifest)
                if meta is None:
                    continue
                name = re.sub(r"[^\w.\-]+", "-", str(meta.get("name") or root.name))[:60]
                if not good_name(name):
                    continue
                out.append({"id": "plugin:" + name, "name": name, "path": str(root), "version": str(meta.get("version") or "")[:30], "description": clip(meta.get("description"), 200),
                            "skills": len(plugin_skills(root)), "commands": len(list(root.glob("commands/*.md"))), "dropped": plugin_extras(root)})
        return out

    @staticmethod
    def _copy_tree(source, target, budget, left_out, only=None):
        """Копия всех обычных файлов как данных: режим не копируется, бита исполнения в реестре нет. only(имя) сужает выбор."""
        count, source = 0, Path(source)
        if is_link(source):                     # сам корень обхода тоже мог оказаться ссылкой наружу
            return 0
        for path, rel, size in walk_files(source, left_out):
            if only and not only(rel):
                continue
            if size > MAX_FILE_BYTES:
                raise Limit(big_file(rel))
            budget.take(1, 0)
            dest = target.joinpath(*rel.split("/"))
            dest.parent.mkdir(parents=True, exist_ok=True)
            with open(path, "rb") as src, open(dest, "wb") as dst:
                copy_stream(src, dst, budget, MAX_FILE_BYTES)
            count += 1
        return count

    def _fresh(self):
        path = self.root / (".import-" + uuid.uuid4().hex[:8])
        path.mkdir()
        return path

    def _swap(self, section, name, fresh):
        """Готовая копия занимает место прежней. Windows не заменяет папку на месте, поэтому прежняя сначала отодвигается: её имя говорит _recover, что вернуть после сбоя."""
        target, aside = self.root / section / name, self.root / (".swap-%s-%s" % (section, name))
        with self.lock:
            shutil.rmtree(aside, ignore_errors=True)
            had = target.exists()
            if had:
                os.replace(target, aside)
            try:
                os.replace(fresh, target)
            except OSError:
                if had:
                    os.replace(aside, target)
                raise
        shutil.rmtree(aside, ignore_errors=True)

    def _import_skill(self, folder, name, label, report):
        """Один скилл. Предел или сбой оставляют прежнюю копию и попадают в отчёт. Скилл, созданный здесь, импорт не заменяет."""
        if not good_name(name):
            report["skipped"].append({"name": str(name)[:60], "why": "недопустимое имя"})
            return
        if (self.root / "skills" / name / "SKILL.md").exists() and name not in self.origins():
            report["skipped"].append({"name": name, "why": "имя занято скиллом, созданным здесь"})
            return
        fresh = self._fresh()
        try:
            copied = self._copy_tree(folder, fresh, Budget(MAX_IMPORT_FILES, MAX_SKILL_BYTES), report["left_out"])
            self._swap("skills", name, fresh)
            with self.lock:
                self.state.setdefault("origins", {})[name] = {"source": label}
                self.save_state()
            report["copied"] += copied
            report["skills"].append(name)
        except Limit as exc:
            report["skipped"].append({"name": name, "why": str(exc)})
        except OSError as exc:
            report["skipped"].append({"name": name, "why": "сбой копирования: " + type(exc).__name__})
        finally:
            shutil.rmtree(fresh, ignore_errors=True)

    def _import_many(self, root, label, report):
        for folder in skill_folders(root):
            self._import_skill(folder, skill_name(folder), label, report)

    def _keep_old_skill(self, plugin, skill, fresh, whole):
        """Плагин заменяется целиком, поэтому прежняя копия не перенесённого скилла переходит в новую. Не умещается в предел плагина — Limit отказывает всему обновлению, прежний плагин остаётся."""
        old = self.root / "plugins" / plugin / "skills" / skill
        if old.is_dir():
            self._copy_tree(old, fresh / "skills" / skill, Budget(MAX_IMPORT_FILES, MAX_SKILL_BYTES, whole), None)

    def _import_plugin(self, root, name, version, about, report):
        """Из плагина переносятся только skills/ и команды. Прежний плагин заменяется только готовой копией."""
        fresh, whole, copied = self._fresh(), Budget(MAX_PLUGIN_FILES, MAX_PLUGIN_BYTES), 0
        try:
            for folder in plugin_skills(root):
                try:
                    if not good_name(folder.name):
                        raise Limit("недопустимое имя")
                    copied += self._copy_tree(folder, fresh / "skills" / folder.name, Budget(MAX_IMPORT_FILES, MAX_SKILL_BYTES, whole), report["left_out"])
                except Limit as exc:
                    shutil.rmtree(fresh / "skills" / folder.name, ignore_errors=True)
                    report["skipped"].append({"name": folder.name, "why": str(exc)})
                    self._keep_old_skill(name, folder.name, fresh, whole)
            if (root / "commands").is_dir():
                copied += self._copy_tree(root / "commands", fresh / "commands", Budget(MAX_IMPORT_FILES, MAX_SKILL_BYTES, whole), report["left_out"], lambda rel: rel.lower().endswith(".md"))
            if not copied:
                report["skipped"] = report["skipped"] or [{"name": name, "why": "в плагине нет скиллов и команд"}]
                return
            (fresh / "plugin.json").write_text(json.dumps({"name": name, "version": version, "description": about}, ensure_ascii=False), encoding="utf-8", errors="replace")
            self._swap("plugins", name, fresh)
        except OSError as exc:
            raise StudioError("Импорт не выполнен: " + type(exc).__name__) from None
        finally:
            shutil.rmtree(fresh, ignore_errors=True)
        report["copied"] += copied
        report["plugins"].append(name)
        report["dropped"] = plugin_extras(root)

    def import_source(self, source_id, projects=()):
        source = next((s for s in self.sources(projects) if s["id"] == source_id), None)
        if not source:
            raise StudioError("Источник не найден", 404)
        report, root = new_report(), Path(source["path"])
        if source_id.startswith("plugin:"):
            self._import_plugin(root, source["name"], source.get("version", ""), source.get("description", ""), report)
        else:
            self._import_many(root, source["label"], report)
        return finished(report)

    def _import_tree(self, root, hint, label):
        """Папка или распакованный архив: один скилл, плагин или набор скиллов. Обёртка из одной папки снимается."""
        rows = list(os.scandir(root))
        if len(rows) == 1 and rows[0].is_dir(follow_symlinks=False) and not is_link(rows[0].path):
            root, hint = Path(rows[0].path), rows[0].name
        report, meta = new_report(), plugin_manifest(root)
        if (root / "SKILL.md").is_file() and not is_link(root / "SKILL.md"):
            self._import_skill(root, skill_name(root, re.sub(r"[^\w.\-]+", "-", hint)[:60].strip(".-")), label, report)
        elif meta is not None:
            name = re.sub(r"[^\w.\-]+", "-", str(meta.get("name") or hint))[:60].strip(".-")
            if not good_name(name):
                raise StudioError("Недопустимое имя плагина")
            self._import_plugin(root, name, str(meta.get("version") or "")[:30], clip(meta.get("description"), 200), report)
        else:
            inner = [] if is_link(root / ".claude") else [root / ".claude" / "skills"]
            found = next((x for x in (root, root / "skills", *inner) if not is_link(x) and skill_folders(x)), None)
            if found is None:
                raise StudioError("Здесь нет SKILL.md и plugin.json")
            self._import_many(found, label, report)
        return finished(report)

    def import_folder(self, raw):
        """Папка на машине хаба. Сетевой путь не принимается: обращение к нему отдало бы чужому серверу учётные данные Windows."""
        text = str(raw or "").strip()
        if not text or len(text) > 1000 or "\x00" in text or not local_path(Path(text)):
            raise StudioError("Папка: полный локальный путь")
        path = Path(text)
        if not path.is_dir() or is_link(path):
            raise StudioError("Папка не найдена")
        real, data = path.resolve(), self.root.parent.parent.resolve()
        if inside(data, real) or inside(real, data):
            raise StudioError("Папка данных хаба не импортируется: там хранятся его секреты")
        return self._import_tree(real, real.name, "папка " + real.name[:60])

    def import_archive(self, path, title):
        """Архив zip из вложений. Оглавление проверяется до первой записи, файлы пишутся в служебную папку реестра и дальше идут обычным импортом папки."""
        path = Path(path)
        if not path.is_file() or path.stat().st_size > MAX_ARCHIVE:
            raise StudioError("Архив не найден или больше %d МБ" % (MAX_ARCHIVE // (1 << 20)))
        stage = self._fresh()
        try:
            hidden = unzip(path, stage)
            if not any(stage.iterdir()):
                raise StudioError("Архив пуст")
            name = Path(str(title).replace("\\", "/").rsplit("/", 1)[-1]).stem
            report = self._import_tree(stage, name, "архив " + str(title)[:60])
            return dict(report, left_out=report["left_out"] + hidden)
        finally:
            shutil.rmtree(stage, ignore_errors=True)
