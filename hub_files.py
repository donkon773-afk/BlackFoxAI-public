"""BlackFox AI Workstation — приложенные файлы.

Хранение в <data>/files и извлечение текста для LLM. Только stdlib: текстовые
форматы читаются напрямую, docx/xlsx/pptx — как zip с XML, pdf — через
`pdftotext`, если он есть на машине, иначе грубым разбором потоков (для
простых PDF с обычным текстом этого достаточно; сканы без OCR текста не дают).
Изображения не разбираются — они уходят узлу с поддержкой vision как есть.
"""

import base64
import json
import os
import re
import shutil
import subprocess
import threading
import time
import uuid
import zipfile
import zlib
from pathlib import Path
from xml.etree import ElementTree
from xml.parsers import expat

TEXT_EXT = {
    ".txt", ".md", ".markdown", ".rst", ".log", ".csv", ".tsv", ".json", ".jsonl", ".yaml", ".yml", ".toml", ".ini", ".cfg", ".conf",
    ".xml", ".html", ".htm", ".css", ".js", ".mjs", ".ts", ".tsx", ".jsx", ".py", ".ps1", ".psm1", ".bat", ".cmd", ".sh", ".bash", ".zsh",
    ".c", ".h", ".cpp", ".hpp", ".cc", ".cs", ".java", ".kt", ".go", ".rs", ".rb", ".php", ".pl", ".lua", ".sql", ".r", ".swift", ".m",
    ".sqf", ".hpp", ".ext", ".env", ".gitignore", ".dockerfile", ".tex", ".srt", ".vtt", ".diff", ".patch",
}
IMAGE_EXT = {".png", ".jpg", ".jpeg", ".webp", ".gif", ".bmp"}
IMAGE_MIME = {".png": "image/png", ".jpg": "image/jpeg", ".jpeg": "image/jpeg", ".webp": "image/webp", ".gif": "image/gif", ".bmp": "image/bmp"}
OFFICE_EXT = {".docx", ".xlsx", ".pptx"}
SAFE_NAME = re.compile(r"[^\w.\-() Ѐ-ӿ]+", re.UNICODE)
# Сжатие даёт из файла в 25 МБ десятки гигабайт, а извлечение идёт в потоке запроса. Движок re и разбор XML не отпускают GIL, поэтому разбор ограничен и по числу частей, и по объёму.
MAX_PDF_STREAMS = 20000                 # потоков PDF: каждый — попытка распаковки
MAX_PDF_STREAM = 16 * 1024 * 1024       # один поток после распаковки
MAX_PDF_TOTAL = 64 * 1024 * 1024        # все потоки после распаковки
MAX_OFFICE_PARTS = 2000                 # листов таблицы, слайдов
MAX_OFFICE_TOTAL = 128 * 1024 * 1024    # XML документа после распаковки
MAX_OFFICE_EVENTS = 8_000_000           # событий разбора XML: дело не в байтах, <a/> даёт два события на 4 байта, а каждое идёт через Python
OWNER_NAME_MAX = 120                    # как имя сессии: копия имени лежит в каждой записи файла
MAX_TEXT = 32_000_000                   # символов извлечённого текста: в модель уходят десятки тысяч, а индекс и каждое вложение читают файл целиком
STREAM_OPEN = re.compile(rb"stream\r?\n")
SHOW_ARRAY_END, SHOW_TEXT_END = re.compile(rb"\]\s*TJ"), re.compile(rb"\)\s*Tj")
OFFICE_CUT = "… (обрезано: документ превысил предел разбора)"
ZIP_BOUNDED = (zipfile.ZIP_STORED, zipfile.ZIP_DEFLATED)


def bounded_zip(info):
    """Метод сжатия, при котором zipfile отдаёт данные порциями. BZIP2 и LZMA распаковываются без предела: вся часть попадает в память раньше любого счёта байт, а 1 КБ архива даёт гигабайты."""
    return info.compress_type in ZIP_BOUNDED


def _decode(data):
    for enc in ("utf-8-sig", "utf-8", "cp1251", "cp866", "latin-1"):
        try:
            return data.decode(enc)
        except Exception:
            continue
    return data.decode("utf-8", errors="replace")


def _local(el):
    return el.tag.rsplit("}", 1)[-1]


def _elements(stream, tag_local):
    """Внешние элементы с локальным именем tag_local по мере чтения. Разбор идёт кусками: fromstring держит GIL весь разбор, 64 МБ текста, а в архиве это 100 КБ, остановили бы хаб на 2,4 с.
    Закончившийся элемент вне искомого уходит из дерева, поэтому память и цена шага не зависят от числа соседей. Родитель чистится целиком, а не remove(el): iterparse отдаёт события
    пачками, дерево к этому моменту ушло вперёд, а уже построенный сосед не потеряется, у его событий своя ссылка на него."""
    path, inside = [], 0
    for event, el in ElementTree.iterparse(stream, events=("start", "end")):
        stream.parts.tick()
        sought = _local(el) == tag_local
        if event == "start":
            path.append(el)
            inside += sought
            continue
        path.pop()
        inside -= sought
        if not inside:
            if sought:
                yield el
            if path:
                del path[-1][:]


class OfficeLimit(ValueError):
    pass


class OfficeRefused(Exception):
    """Часть Office, которую хаб не разбирает вовсе."""


class PrologEnd(Exception):
    pass


class Prolog:
    """Отказ на объявлении DOCTYPE. В OOXML его нет, а внутренняя сущность разворачивается в expat под GIL, стократно и мимо всех пределов: 41 КБ архива давали 7,5 ГБ памяти.
    Смотрит тот же expat и те же куски раньше ElementTree, поэтому кодировку определяет так же, поиск байтов пропустил бы UTF-16. DOCTYPE стоит до первого элемента, дальше кусков не видит."""

    def __init__(self):
        self.parser = expat.ParserCreate(None, "}")
        self.parser.StartDoctypeDeclHandler = self.doctype
        self.parser.StartElementHandler = self.root

    def doctype(self, *_):
        raise OfficeRefused("в документе есть объявление DOCTYPE, в Office его не бывает")

    def root(self, *_):
        raise PrologEnd

    def open(self, data):
        """-> нужны ли следующие куски. Сломанный XML здесь не отказ: ElementTree дойдёт до той же ошибки и отдаст текст до неё."""
        try:
            self.parser.Parse(data, False)
            return True
        except OfficeRefused:
            raise
        except Exception:
            return False


class OfficeParts:
    """Части архива Office с общим пределом объёма. У целой части размер берётся из оглавления до распаковки: zipfile не отдаст больше объявленного."""

    def __init__(self, archive):
        self.archive, self.left, self.events, self.text, self.opened = archive, MAX_OFFICE_TOTAL, MAX_OFFICE_EVENTS, MAX_TEXT, None

    def __enter__(self):
        return self

    def __exit__(self, *exc):
        """Разбор сам часть не закроет: iterparse держит её в цикле ссылок до сборщика, а на Windows открытая часть не даёт удалить файл."""
        if self.opened:
            self.opened.close()

    def spend(self, size):
        self.left -= size
        if self.left < 0:
            raise OfficeLimit(f"документ после распаковки больше {MAX_OFFICE_TOTAL // (1024 * 1024)} МБ")

    def tick(self):
        self.events -= 1
        if self.events < 0:
            raise OfficeLimit(f"в документе больше {MAX_OFFICE_EVENTS} событий разбора")

    def keep(self, text):
        """Текст, идущий в итог. Считается отдельно от XML: одна общая строка xlsx входит в итог столько раз, сколько на неё ссылок."""
        self.text -= len(text)
        if self.text < 0:
            raise OfficeLimit(f"текст документа длиннее {MAX_TEXT} символов")
        return text

    def open(self, name):
        """Части читаются по одной: слайдов и листов до 2000, у каждой открытой свой буфер распаковки."""
        self.__exit__()
        if not bounded_zip(self.archive.getinfo(name)):
            raise OfficeRefused("метод сжатия части не поддерживается, в Office это deflate")
        self.opened = self.archive.open(name)
        return self.opened

    def stream(self, name):
        return PartStream(self, self.open(name))

    def whole(self, name):
        """Часть, которая нужна вся: её размер учитывается по оглавлению до распаковки, zipfile не отдаст больше объявленного."""
        self.spend(self.archive.getinfo(name).file_size)
        return PartStream(self, self.open(name), counted=True)


class PartStream:
    """Часть архива для потокового разбора: чтение за пределом объёма даёт OfficeLimit, DOCTYPE в начале части даёт OfficeRefused раньше, чем кусок дойдёт до ElementTree."""

    def __init__(self, parts, stream, counted=False):
        self.parts, self.stream, self.counted, self.prolog = parts, stream, counted, Prolog()

    def read(self, size):
        data = self.stream.read(size)
        if not self.counted:
            self.parts.spend(len(data))
        if self.prolog and not self.prolog.open(data):
            self.prolog = None
        return data


def _docx(path):
    """Абзацы — внешние <w:p>, внутри собираем <w:t> по порядку. Проход один: абзац внутри абзаца (надпись в рисунке) идёт в текст внешнего, иначе вложенные <w:p> давали n² обходов."""
    with zipfile.ZipFile(path) as z, OfficeParts(z) as parts:
        paras, text, stack, opened = [], [], [], 0
        try:
            for event, el in ElementTree.iterparse(parts.whole("word/document.xml"), events=("start", "end")):
                parts.tick()
                name = _local(el)
                if event == "start":
                    stack.append(el)
                    opened += name == "p"
                    continue
                stack.pop()
                if name == "t" and el.text:
                    (text if opened else paras).append(parts.keep(el.text))
                if name == "p":
                    opened -= 1
                    if not opened:
                        paras.append("".join(text))
                        text.clear()
                if stack:
                    del stack[-1][:]
        except ElementTree.ParseError:
            paras.append("".join(text))              # текст до ошибки
    return "\n".join(paras).strip()


def _xlsx(path, max_rows=2000):
    with zipfile.ZipFile(path) as z, OfficeParts(z) as parts:
        shared = []
        if "xl/sharedStrings.xml" in z.namelist():
            for si in _elements(parts.stream("xl/sharedStrings.xml"), "si"):
                shared.append("".join(x.text or "" for x in si.iter() if x.tag.rsplit("}", 1)[-1] == "t"))
        sheets = sorted(n for n in z.namelist() if n.startswith("xl/worksheets/sheet") and n.endswith(".xml"))
        out = []
        rows_total = 0
        for i, sn in enumerate(sheets):
            if i >= MAX_OFFICE_PARTS or parts.left <= 0:
                out.append(OFFICE_CUT)
                break
            out.append(f"### Лист {sn.rsplit('/', 1)[-1][:-4]}")
            try:
                for row in _elements(parts.stream(sn), "row"):
                    cells = []
                    for c in row:
                        if c.tag.rsplit("}", 1)[-1] != "c":
                            continue
                        v = None
                        for ch in c:
                            if ch.tag.rsplit("}", 1)[-1] in ("v", "is"):
                                v = "".join(ch.itertext())
                        if v is None:
                            cells.append("")
                        elif c.get("t") == "s":
                            try:
                                cells.append(shared[int(v)])
                            except Exception:
                                cells.append(v)
                        else:
                            cells.append(v)
                    if any(cells):
                        out.append("\t".join(map(parts.keep, cells)))
                        rows_total += 1
                        if rows_total >= max_rows:
                            out.append(f"… (обрезано после {max_rows} строк)")
                            return "\n".join(out)
            except OfficeLimit:
                out.append(OFFICE_CUT)
                break
        return "\n".join(out).strip()


def _pptx(path):
    with zipfile.ZipFile(path) as z, OfficeParts(z) as parts:
        slides = sorted((n for n in z.namelist() if re.match(r"ppt/slides/slide\d+\.xml$", n)),
                        key=lambda n: int(re.search(r"(\d+)", n.rsplit("/", 1)[-1]).group(1)))
        out = []
        for i, sn in enumerate(slides, 1):
            if i > MAX_OFFICE_PARTS:
                out.append(OFFICE_CUT)
                break
            texts = []
            try:
                for el in _elements(parts.stream(sn), "t"):
                    if el.text:
                        texts.append(parts.keep(el.text))
            except ElementTree.ParseError:
                pass
            except OfficeLimit:
                out.append(OFFICE_CUT)
                break
            out.append(f"### Слайд {i}\n" + "\n".join(t for t in texts if t.strip()))
        return "\n\n".join(out).strip()


def _pdf_streams(raw):
    """Тела потоков PDF между stream и ближайшим endstream. Нет конца для одного потока — нет и для следующих, поэтому проход один."""
    pos = 0
    while True:
        opened = STREAM_OPEN.search(raw, pos)
        stop = raw.find(b"\nendstream", opened.end()) if opened else -1
        if stop < 0:
            return
        pos = stop + len(b"\nendstream")
        yield raw[opened.end():stop - 1 if raw[stop - 1] == 13 else stop]


def _inflate(data, limit):
    """-> (данные потока, уместились ли они в limit). Поток, который не распаковался или оборвался, разбирается как есть: не каждый поток PDF сжат."""
    stream = zlib.decompressobj()
    try:
        out = stream.decompress(data, limit)
    except zlib.error:
        out = b""
    if stream.eof:
        return out, True
    return (out, False) if len(out) >= limit else (data[:limit], len(data) <= limit)


def _pdf_strings(body):
    """Строки (…) из массива TJ. Скобка после обратной косой черты строку не закрывает."""
    parts, pos = [], 0
    while True:
        start = body.find(b"(", pos)
        stop = body.find(b")", start + 1) if start >= 0 else -1
        while stop > 0 and body[stop - 1] == 0x5c:
            stop = body.find(b")", stop + 1)
        if stop < 0:
            return parts
        parts.append(body[start + 1:stop])
        pos = stop + 1


def _pdf_shown(data):
    """Операнды команд вывода текста: [(…) …] TJ и (…) Tj по порядку. Если конца нет для одной скобки, нет и для следующих такого же вида, такие скобки больше не ищутся."""
    chunks, pos, square, round_ = [], 0, data.find(b"["), data.find(b"(")
    while square >= 0 or round_ >= 0:
        is_array = round_ < 0 or 0 <= square < round_
        start = square if is_array else round_
        end = (SHOW_ARRAY_END if is_array else SHOW_TEXT_END).search(data, start + 1)
        if not end:
            square, round_ = (-1, round_) if is_array else (square, -1)
            continue
        chunks.append(b"".join(_pdf_strings(data[start + 1:end.start()])) if is_array else data[start + 1:end.start()])
        pos = end.end()
        square = data.find(b"[", pos) if 0 <= square < pos else square
        round_ = data.find(b"(", pos) if 0 <= round_ < pos else round_
    return chunks


def _pdf_rough(raw):
    """Грубый разбор PDF: потоки FlateDecode -> операторы Tj и TJ. -> (текст, весь ли файл разобран)."""
    chunks, left, whole = [], MAX_PDF_TOTAL, True
    for count, body in enumerate(_pdf_streams(raw)):
        if count >= MAX_PDF_STREAMS or left <= 0:
            whole = False
            break
        data, fits = _inflate(body, min(MAX_PDF_STREAM, left))
        whole, left = whole and fits, left - len(data)
        chunks += _pdf_shown(data)
        chunks.append(b"\n")
    text = b"".join(chunks).replace(b"\\(", b"(").replace(b"\\)", b")").replace(b"\\n", b"\n")
    return re.sub(rb"\n{3,}", b"\n\n", text), whole


def _pdf(path):
    exe = shutil.which("pdftotext")
    if exe:
        try:
            res = subprocess.run([exe, "-layout", "-enc", "UTF-8", str(path), "-"], capture_output=True, timeout=60)
            if res.returncode == 0 and res.stdout.strip():
                return res.stdout.decode("utf-8", errors="replace"), "pdftotext"
        except Exception:
            pass
    text, whole = _pdf_rough(Path(path).read_bytes())
    note = "грубый разбор (установите poppler/pdftotext для точного текста)"
    return _decode(text).strip(), note if whole else note + "; текст неполный: файл превысил предел разбора"


def extract_text(path, ext):
    """→ (text, kind, note). kind: text | image | binary. Текст не длиннее MAX_TEXT символов, обрезка видна в note."""
    text, kind, note = _extract(path, ext)
    if len(text) > MAX_TEXT:
        text, note = text[:MAX_TEXT], "; ".join(filter(None, (note, f"текст обрезан до {MAX_TEXT} символов")))
    return text, kind, note


def _extract(path, ext):
    ext = ext.lower()
    p = Path(path)
    try:
        if ext in IMAGE_EXT:
            return "", "image", ""
        if ext == ".pdf":
            text, note = _pdf(p)
            return text, "text", note
        if ext == ".docx":
            return _docx(p), "text", ""
        if ext == ".xlsx":
            return _xlsx(p), "text", ""
        if ext == ".pptx":
            return _pptx(p), "text", ""
        data = p.read_bytes()
        if ext in TEXT_EXT or (b"\x00" not in data[:4096] and len(data) < 4_000_000):
            return _decode(data), "text", ""
        return "", "binary", "текст не извлечён (бинарный формат)"
    except Exception as e:
        return "", "binary", f"не удалось прочитать: {e}"


def plain_meta(m):
    """Форма записи индекса, на которой стоит код файлов: `m["ext"]`, `m["name"]`, `m["kind"]`."""
    return isinstance(m, dict) and all(isinstance(m.get(key), str) for key in ("id", "name", "ext", "kind")) and isinstance(m.get("thread_id", ""), str)


class FileStore:
    foreign = {}

    def __init__(self, root, max_mb=25):
        self.root = Path(root)
        self.root.mkdir(parents=True, exist_ok=True)
        self.index_path = self.root / "index.json"
        self.max_bytes = int(max_mb * 1024 * 1024)
        self.lock = threading.RLock()
        self.index = {}
        self.foreign = {}                       # записи чужой формы: хаб их не читает, _save возвращает их в файл как есть
        try:
            self.index = json.loads(self.index_path.read_text(encoding="utf-8"))
            if not isinstance(self.index, dict):
                raise ValueError("invalid file index")
        except FileNotFoundError:
            pass
        except Exception as e:
            raise RuntimeError("files/index.json unreadable; restore a verified backup before starting the hub") from e
        self.foreign = {fid: m for fid, m in self.index.items() if not plain_meta(m)}
        self.index = {fid: m for fid, m in self.index.items() if plain_meta(m)}
        if self.foreign:
            print("[!] files/index.json: %d записей чужой формы оставлены как есть, в списке файлов их нет" % len(self.foreign), flush=True)
        long_names = [m for m in self.index.values() if len(str(m.get("owner_name") or "")) > OWNER_NAME_MAX]
        for m in long_names:                    # запись до предела имени: индекс переписывается целиком при каждой загрузке файла
            m["owner_name"] = str(m["owner_name"])[:OWNER_NAME_MAX]
        if long_names:
            self._save()

    def _save(self):
        tmp = self.index_path.with_suffix(".tmp")
        tmp.write_text(json.dumps({**self.foreign, **self.index}, ensure_ascii=False, indent=1), encoding="utf-8", errors="replace")
        os.replace(tmp, self.index_path)

    def add(self, name, data, thread_id="", owner_id="", owner_name=""):
        name = SAFE_NAME.sub("_", os.path.basename(name or "file"))[:120] or "file"
        if len(data) > self.max_bytes:
            raise ValueError(f"файл больше {self.max_bytes // (1024 * 1024)} МБ")
        ext = os.path.splitext(name)[1].lower()
        fid = uuid.uuid4().hex[:12]
        path = self.root / f"{fid}{ext}"
        path.write_bytes(data)
        text, kind, note = extract_text(path, ext)
        if text:
            self._extracted(fid).write_bytes(text.encode("utf-8", "replace"))       # байтами: текстовый режим на Windows превратил бы \r\n в \r\r\n
        meta = {"id": fid, "name": name, "ext": ext, "size": len(data), "kind": kind, "chars": len(text), "note": note,
                "thread_id": thread_id or "", "owner_id": owner_id, "owner_name": owner_name, "ts": time.strftime("%Y-%m-%dT%H:%M:%S")}
        with self.lock:
            self.index[fid] = meta
            self._save()
        return dict(meta)

    def get(self, fid):
        with self.lock:
            m = self.index.get(fid)
            return dict(m) if m else None

    def path(self, fid):
        m = self.get(fid)
        return self.root / f"{fid}{m['ext']}" if m else None

    def _extracted(self, fid):
        """Извлечённый текст. Своё имя, а не <fid>.txt: у вложения .txt под этим именем лежит оригинал, и текст затирал его."""
        return self.root / f"{fid}.extracted.txt"

    def text(self, fid, limit=None):
        """Текст файла. limit — предел символов: читается только начало файла, вложение истории иначе стоило бы чтения 25 МБ ради нескольких тысяч знаков."""
        try:
            with open(self._extracted(fid), "rb") as f:
                raw = f.read() if limit is None else f.read(max(0, limit) * 4)         # в UTF-8 символ занимает до 4 байт
            text = raw.decode("utf-8", "replace")
            return text if limit is None else text[:limit]
        except OSError:
            pass
        try:
            with open(self.root / f"{fid}.txt", encoding="utf-8") as f:                 # файл, загруженный до разделения имён
                return f.read() if limit is None else f.read(max(0, limit))
        except Exception:
            return ""

    def image_data_url(self, fid):
        m = self.get(fid)
        if not m or m["kind"] != "image":
            return ""
        p = self.path(fid)
        try:
            return "data:%s;base64,%s" % (IMAGE_MIME.get(m["ext"], "image/png"), base64.b64encode(p.read_bytes()).decode("ascii"))
        except Exception:
            return ""

    def list(self, thread_id=None):
        with self.lock:
            items = [dict(m) for m in self.index.values() if thread_id is None or m.get("thread_id") == thread_id]
        items.sort(key=lambda m: str(m.get("ts") or ""), reverse=True)
        return items

    def delete(self, fid):
        with self.lock:
            m = self.index.pop(fid, None)
            if not m:
                return False
            self._save()
        for p in (self.root / f"{fid}{m['ext']}", self._extracted(fid), self.root / f"{fid}.txt"):
            try:
                p.unlink()
            except Exception:
                pass
        return True

    def public(self, m):
        return {k: m.get(k) for k in ("id", "name", "size", "kind", "chars", "note", "ts", "owner_name")}


def files_block(store, files, per_file_chars=40000, total_chars=120000):
    """Текстовый блок для промпта. files — список meta (id, name…). Другое в истории чата не вложение: с 1281b5c по 56ac8a0 здесь лежали id строками,
    а проверки прав на них не было, поэтому файл по такому id в запрос к модели не идёт."""
    parts = []
    used = 0
    for f in files if isinstance(files, list) else ():
        if not isinstance(f, dict):
            continue
        fid = f.get("id") if isinstance(f.get("id"), str) else ""
        m = store.get(fid) or f
        name = m.get("name") or "файл"
        if m.get("kind") == "image":
            size = m.get("size") if isinstance(m.get("size"), int) else 0
            parts.append(f"--- {name} — изображение ({size // 1024} КБ) ---")
            continue
        limit = min(per_file_chars, max(0, total_chars - used))
        text = store.text(fid, limit + 1) if fid else ""                        # лишний символ показывает, что файл длиннее предела
        if not text:
            parts.append(f"--- {name} — {m.get('note') or 'текст не извлечён'} ---")
            continue
        cut = text[:limit]
        used += len(cut)
        chars = m.get("chars") if isinstance(m.get("chars"), int) else 0
        whole = max(chars, len(text))                                           # полная длина уже есть в записи, файл ради неё не читается
        tail = f"\n… (обрезано: показано {len(cut)} из {whole} символов)" if len(text) > len(cut) else ""
        parts.append(f"--- {name} ({whole} симв.) ---\n{cut}{tail}")
        if used >= total_chars:
            parts.append("… (общий лимит контекста файлов исчерпан)")
            break
    return "=== ПРИЛОЖЕННЫЕ ФАЙЛЫ ===\n" + "\n\n".join(parts) if parts else ""
