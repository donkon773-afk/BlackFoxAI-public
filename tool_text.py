"""Текст модели: разбор блоков инструментов, артефактов и рассуждений, показ вызова человеку. Только stdlib, про хаб модуль не знает.

Общий для Студии, агента кода и хаба. Движок re не отпускает GIL, поэтому шаблон с (.*?) по тексту модели останавливал бы весь хаб, включая Стоп и kill-switch:
ответ из повторов открывающей метки без закрывающей сканировался до конца от каждой метки. Здесь каждый разбор идёт одним проходом: закрывающая метка ищется
один раз, а не от каждой открывающей. Длина разбираемого текста ограничена `MAX_PARSED`, частоту разбора в потоке ограничивает `Pace`.

Карточка показывает то, что исполнится: `tool_args` сводит аргументы к полям, которые инструмент читает, `tool_card` строит показ только из них.
"""
import itertools
import json
import math
import re
import time
import unicodedata

MAX_COMMAND = 4000      # длиннее Session.run не примет
MAX_PARSED = 4_000_000  # символов ответа модели проходит разбор: больше самого большого артефакта
MAX_ARTIFACT_HEAD = 4096
MAX_CARD_FIELD = 4000   # поле с содержимым в карточке инструмента
CARD_LIMIT = 16000      # карточка без команды: служебные поля и обрезанные поля с содержимым
PROGRESS_SECONDS = 0.2  # потоковый разбор всего текста не чаще лент, которые его показывают

FENCE = "```"
TOOL_FENCE = "```tool"
ARTIFACT_OPEN, ARTIFACT_CLOSE = "<bf-artifact", "</bf-artifact>"
ARTIFACT_HEAD = re.compile(r'<bf-artifact((?:\s+\w+="[^"]*")*)\s*>')
THINK_OPEN, THINK_CLOSE = re.compile("<think>", re.I), re.compile("</think>", re.I)

# Что читает каждый инструмент. Остальные ключи отбрасываются до показа и исполнения; первое поле — строка в заголовке карточки.
TOOL_FIELDS = {"list_dir": ("path",), "read_file": ("path", "offset", "limit"), "search": ("pattern", "glob", "regex"), "find_files": ("pattern",), "git_diff": ("path",),
               "use_skill": ("name", "arguments"), "skill_file": ("name", "path"), "skill_copy": ("to", "name", "path"), "edit_file": ("path", "replace_all", "old", "new"), "write_file": ("path", "content"), "delete_file": ("path",),
               "run_command": ("command", "timeout"), "computer": ("action", "args"), "connector": ("server", "tool", "args")}
FLAG_FIELDS = ("replace_all", "regex")          # bool(): строка "false" стала бы истиной, а карточка показала бы false
TEXT_FIELDS = ("content", "old", "new")         # содержимое файлов показывается как есть, обрезается явно
BLANK_CATEGORIES = ("Cf", "Zs", "Zl", "Zp", "Cc")
# Символы других категорий, которые на экране ничем не отличаются от пустоты: шрифт рисует их пробелом с шириной или не рисует совсем.
FILLERS = (0x034f, 0x115f, 0x1160, 0x17b4, 0x17b5, *range(0x180b, 0x1810), 0x2800, 0x3164, *range(0xfe00, 0xfe10), 0xffa0, *range(0xe0100, 0xe01f0))


def _char_class(codes):
    """Коды -> тело класса символов регулярки: диапазоны, чтобы шаблон остался коротким."""
    ranges = []
    for code in sorted(set(codes)):
        if ranges and ranges[-1][1] == code - 1:
            ranges[-1][1] = code
        else:
            ranges.append([code, code])
    return "".join("\\U%08x-\\U%08x" % (low, high) for low, high in ranges)


# Символы этих категорий есть только в плоскостях 0, 1 и 14: остальные не просматриваются, хаб стартует быстрее.
UNICODE_BLANK = [code for code in itertools.chain(range(0x20000), range(0xe0000, 0xf0000)) if unicodedata.category(chr(code)) in BLANK_CATEGORIES]
BLANK_CODES = (*UNICODE_BLANK, *FILLERS)
# Без ширины и управляющие: как и пробелы, они способны отодвинуть хвост команды или переставить её буквы на экране.
INVISIBLE = _char_class(BLANK_CODES)
# Перевод строки входит в класс: серия, где пустой символ чередуется с переводом строки, сворачивается целиком.
BLANK_RUN = re.compile("[ %s]{3,}" % INVISIBLE)
# Обычные разделители остаются собой: пробел, перевод строки, табуляция и \r в паре с \n. Одиночный \r PowerShell считает переводом строки.
LONE_INVISIBLE = re.compile(r"\r(?!\n)|[%s]" % _char_class(code for code in BLANK_CODES if code not in (0x09, 0x0a, 0x0d, 0x20)))


PACE_FREE = 32768


class Pace:
    """Разрешает действие не чаще раза в interval секунд. Поток дельт не должен разбирать весь текст на каждую из них: это квадрат от длины ответа."""

    def __init__(self, interval=PROGRESS_SECONDS):
        self.interval, self.last = interval, None

    def ready(self, size=None):
        """size — длина накопленного текста. Короткий разбирается всегда: иначе последняя дельта перед паузой потока не видна, пока не придёт следующая."""
        now = time.monotonic()
        if size is not None and size < PACE_FREE:
            self.last = now
            return True
        if self.last is not None and now - self.last < self.interval:
            return False
        self.last = now
        return True


def clean_text(text):
    """Одиночный суррогат (прокси режут строки по UTF-16, в JSON он законен) sqlite и файл не примут; разрезанная пара склеится обратно."""
    try:
        text.encode("utf-8")
        return text
    except UnicodeEncodeError:
        return text.encode("utf-16", "surrogatepass").decode("utf-16", "replace")


MAX_DEPTH = 32


def clean_tree(value, depth=None):
    """clean_text для всех строк и ключей разобранного JSON, на месте. Без рекурсии: разбор JSON пропускает вложенность глубже предела Python."""
    if isinstance(value, str):
        return clean_text(value)
    stack = [(value, 1)]
    while stack:
        node, level = stack.pop()
        if depth is not None and level > depth and isinstance(node, (dict, list)):
            raise ValueError("слишком глубокая вложенность JSON")     # copy.deepcopy при показе чата упал бы на ней у всех ролей, и запись пережила бы перезапуск
        if isinstance(node, dict):
            for key in [key for key in node if clean_text(key) is not key]:
                node[clean_text(key)] = node.pop(key)
        elif not isinstance(node, list):
            continue
        for key, item in node.items() if isinstance(node, dict) else enumerate(node):
            if isinstance(item, str):
                node[key] = clean_text(item)
            elif isinstance(item, float) and not math.isfinite(item):
                node[key] = None                # NaN и Infinity (в том числе 1e999) не JSON: браузер не разберёт весь ответ, где они окажутся
            elif isinstance(item, (dict, list)):
                stack.append((item, level + 1))
    return value


def bounded(text):
    """Текст, идущий в разбор. Хвост за пределом не разбирается: блок в нём не станет вызовом, показ получает пометку."""
    text = text or ""
    return text if len(text) <= MAX_PARSED else "%s\n…[ответ обрезан: разбирается %d символов]" % (text[:MAX_PARSED], MAX_PARSED)


def outer_span(text, opener, closer):
    """От первой открывающей скобки до последней закрывающей или "". То же, что поиск opener[\\s\\S]*closer, но шаблон на тексте из одних открывающих скобок квадратичен:
    от каждой из них он доходит до конца и возвращается."""
    start, stop = text.find(opener), text.rfind(closer)
    return text[start:stop + 1] if start >= 0 else ""


def _fence_line(text, pos, mark):
    """Первая строка от pos, равная mark с точностью до отступа: (её начало, её конец с \\r) или None."""
    size = len(text)
    while pos < size:
        stop = text.find("\n", pos)
        stop = size if stop < 0 else stop
        line = text[pos:stop]
        if (line[:-1] if line.endswith("\r") else line).strip(" \t") == mark:
            return pos, stop
        pos = stop + 1
    return None


def tool_spans(text, loose=False):
    """Блоки ```tool: [(начало, конец, тело)]. Один проход по строкам: незакрытый блок не сканируется заново от каждой открывающей черты.
    Закрывающая черта только в начале строки: строка JSON не содержит настоящих переводов, поэтому ``` внутри значения её не закроет.
    loose — правила агента кода: открывающая метка может завершать строку, за закрывающей чертой на той же строке может идти что угодно, в том числе новый блок."""
    spans, pos, size, opened, inner = [], 0, len(text), -1, 0
    while pos < size:
        stop = text.find("\n", pos)
        stop = size if stop < 0 else stop
        line = text[pos:stop]
        tail = line[:-1] if line.endswith("\r") else line
        if opened >= 0:
            mark = tail.lstrip(" \t")
            if mark.startswith(FENCE) if loose else mark.rstrip(" \t") == FENCE:
                spans.append((opened, pos + len(line), text[inner:pos]))
                opened, tail = -1, mark[len(FENCE):] if loose else ""
        if opened < 0 and stop < size and (tail.rstrip(" \t").endswith(TOOL_FENCE) if loose else tail.strip(" \t") == TOOL_FENCE):
            opened, inner = pos, stop + 1
        pos = stop + 1
    return spans


def _artifact_head(text, pos):
    """Первая настоящая открывающая метка артефакта от pos или None."""
    while True:
        pos = text.find(ARTIFACT_OPEN, pos)
        if pos < 0:
            return None
        head = ARTIFACT_HEAD.match(text, pos, pos + MAX_ARTIFACT_HEAD)
        if head:
            return head
        pos += len(ARTIFACT_OPEN)


def artifact_spans(text):
    """Блоки <bf-artifact …>: [(начало, начало тела, начало закрывающей метки или -1, конец, атрибуты)]. Незакрытый блок идёт до конца текста и завершает разбор:
    закрывающей метки дальше нет ни для какой открывающей, поэтому она ищется один раз."""
    spans, pos = [], 0
    while True:
        head = _artifact_head(text, pos)
        if not head:
            return spans
        close = text.find(ARTIFACT_CLOSE, head.end())
        if close < 0:
            spans.append((head.start(), head.end(), -1, len(text), head.group(1)))
            return spans
        pos = close + len(ARTIFACT_CLOSE)
        spans.append((head.start(), head.end(), close, pos, head.group(1)))


def answer_blocks(text):
    """Блоки ответа Студии в порядке открытия: [(начало, конец, тело блока tool или None у артефакта)]. Что открылось раньше, то и блок, всё внутри него — содержимое:
    артефакт в значении аргумента остаётся значением, tool внутри настоящего артефакта не становится вызовом. Незакрытый tool блоком не считается: закрывающей черты
    дальше нет ни для какой открывающей, поэтому она ищется один раз. Остаток строки за артефактом разбирается как отдельная строка."""
    blocks, pos, stop, size, closable, head = [], 0, -1, len(text), True, _artifact_head(text, 0)
    while pos < size and (head or closable):
        if stop < pos:                                          # на одной строке бывают тысячи артефактов: её конец ищется один раз
            stop = text.find("\n", pos)
            stop = size if stop < 0 else stop
        if head and head.start() < pos:
            head = _artifact_head(text, pos)
        if head and head.start() < stop:                        # метка tool занимает строку целиком, поэтому на строке с артефактом её нет
            close = text.find(ARTIFACT_CLOSE, head.end())
            pos = size if close < 0 else close + len(ARTIFACT_CLOSE)
            blocks.append((head.start(), pos, None))
            continue
        if closable and stop < size and _fence_line(text[pos:stop], 0, TOOL_FENCE):
            close = _fence_line(text, stop + 1, FENCE)
            if close:
                blocks.append((pos, close[1], text[stop + 1:close[0]]))
                pos = close[1]
                continue
            closable = False
        pos = stop + 1
    return blocks


def strip_tools(text):
    """Текст для показа: без блоков вызова, тела артефактов нетронуты."""
    text = bounded(text)
    out, pos = [], 0
    for start, end, body in answer_blocks(text):
        if body is not None:
            out.append(text[pos:start])
            pos = end
    return "".join(out) + text[pos:]


FENCE_LINE = re.compile(r"^[ \t]*```", re.M)


def _quoted_spans(text):
    """Участки ответа, где метка <think> — содержимое: блоки tool по правилам Студии и агента кода, артефакты и любые блоки ``` (так пишутся run:, sky и gui хаба)."""
    spans = [(start, end) for start, end, _ in answer_blocks(text)]
    spans += [(text.index("\n", start), text.index(FENCE, text.index("\n", start) + 1 + len(body)) + len(FENCE)) for start, _, body in tool_spans(text, loose=True)]    # у агента кода метка завершает строку, начало строки к блоку не относится
    marks = [m.end() for m in FENCE_LINE.finditer(text)]          # только черта в начале строки: ``` в прозе не сдвигает пары
    spans += list(zip(marks[0::2], marks[1::2]))
    spans.sort()
    return spans


def _bare_tag(tag, text, spans, pos):
    """Первая метка от pos вне участков spans, отсортированных по началу."""
    index = 0
    while True:
        found = tag.search(text, pos)
        if not found:
            return None
        while index < len(spans) and spans[index][1] <= found.start():
            index += 1
        if index == len(spans) or found.start() < spans[index][0]:
            return found
        pos = spans[index][1]


def strip_think(text):
    """<think>…</think> в content — рассуждения: не в чат и не в разбор инструментов. -> (текст, рассуждения).
    Рассуждения в начале ответа открылись раньше всего, поэтому идут до первой закрывающей метки, что бы внутри ни лежало. Дальше по тексту метка считается только вне блоков:
    файл с этими метками в значении аргумента пишется байт в байт, а обрезанный вызов выполнился бы молча со статусом ok."""
    if not text:
        return "", ""
    text = bounded(text)
    opened, closed = THINK_OPEN.search(text), None
    if opened and not text[:opened.start()].strip():
        closed = THINK_CLOSE.search(text, opened.end())
        if not closed:
            return "", text[opened.end():].strip()
    elif opened:                                                            # без единой метки блоки не ищутся
        spans = _quoted_spans(text)
        opened = _bare_tag(THINK_OPEN, text, spans, 0)
        closed = opened and _bare_tag(THINK_CLOSE, text, spans, opened.end())   # один поиск: без закрывающей метки следующие открывающие её тоже не найдут
    if closed:
        return (text[:opened.start()] + text[closed.end():].lstrip()).strip(), text[opened.end():closed.start()].strip()
    return text.strip(), ""


def tool_args(name, args):
    """Только поля, которые инструмент читает, в том виде, в каком он их прочтёт: лишний ключ не попадёт ни в карточку, ни в исполнение."""
    out = {key: args[key] for key in TOOL_FIELDS.get(name, ()) if key in args}
    for key in FLAG_FIELDS:
        if key in out:
            out[key] = out[key] is True
    if name == "run_command":
        out["command"] = str(out.get("command") or "").strip()
    elif name == "connector":
        out.update(server=str(out.get("server") or ""), tool=str(out.get("tool") or ""), args=out["args"] if isinstance(out.get("args"), dict) else {})
    return out


def visible(text):
    """Текст, который нельзя растянуть за край карточки: серия пустых символов становится меткой, невидимый символ — своим кодом."""
    text = BLANK_RUN.sub(lambda m: "\u27e6пробелы \u00d7%d\u27e7" % len(m.group()), str(text))
    return LONE_INVISIBLE.sub(lambda m: "\u27e6U+%04X\u27e7" % ord(m.group()), text)


def content_part(text, limit=MAX_CARD_FIELD):
    return text if len(text) <= limit else "%s\n…[обрезано: показано %d из %d символов]" % (text[:limit], limit, len(text))


def json_part(value):
    """Аргументы, которые уходят в исполнение: отступы разметки остаются, в значениях невидимое заменено."""
    dumped = json.dumps(value, ensure_ascii=False, indent=1)
    return re.sub(r"(?m)^( *)(.*)$", lambda m: m.group(1) + visible(m.group(2)), dumped)


def hidden_note(text):
    """Пометка к содержимому файла: оно показывается как есть, поэтому о невидимых символах в нём говорится отдельно."""
    count = len(LONE_INVISIBLE.findall(text))
    return " (невидимых символов: %d)" % count if count else ""


def tool_card(name, args):
    """(строка заголовка, тело карточки) вызова, уже сведённого tool_args. Показывается только то, что уйдёт в исполнение."""
    if name == "run_command":
        command = args.get("command", "")
        body = visible(command[:MAX_COMMAND]) + ("\n…[команда длиннее %d символов и выполнена не будет]" % MAX_COMMAND if len(command) > MAX_COMMAND else "")
        return body[:300], body                 # Session.run ограничивает команду, поэтому её тело целиком: лимит карточки её не режет
    lines = []
    for key in TOOL_FIELDS.get(name, ()):
        if key == "args" and key in args:
            lines.append("args:\n" + content_part(json_part(args[key])))
        elif key in TEXT_FIELDS and key in args:
            text = str(args[key])
            lines.append("%s%s:\n%s" % (key, hidden_note(text), content_part(text)))
        elif key in args:
            lines.append("%s: %s" % (key, content_part(visible(args[key]), 500)))
    first = next(iter(TOOL_FIELDS.get(name, ())), "")
    head = "%s.%s" % (args.get("server"), args.get("tool")) if name == "connector" else args.get(first) or ""
    return visible(head)[:300], "\n".join(lines)


def card_lines(name, args):
    """Строк в настоящей команде: метка сворачивает пустые строки, а заполненные может быть тысячи. Интерфейс показывает число, 0 — не команда."""
    if name != "run_command":
        return 0
    return args.get("command", "").replace("\r\n", "\n").replace("\r", "\n").count("\n") + 1
