"""Текст модели (tool_text.py): линейный разбор, показ вызова человеку, частота разбора в потоке."""
import io
import json
import os
import random
import re
import sys
import threading
import time
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT))
os.environ.setdefault("BLACKFOX_DATA", str(ROOT / "tests" / "_tmpdata"))

import code_agent as ca  # noqa: E402
import hub_server as hub  # noqa: E402
import studio_core as core  # noqa: E402
import studio_runtime as rt  # noqa: E402
import tool_text as tt  # noqa: E402

# Прежние шаблоны: новый разбор обязан находить то же самое, но без их квадратичного времени.
OLD_TOOL = re.compile(r"^[ \t]*```tool[ \t]*\r?\n(.*?)^[ \t]*```[ \t]*\r?$", re.S | re.M)
OLD_LOOSE = re.compile(r"```tool[ \t]*\r?\n(.*?)^[ \t]*```", re.S | re.M)
OLD_SPAN = re.compile(r'<bf-artifact(?:\s+\w+="[^"]*")*\s*>.*?(?:</bf-artifact>|\Z)', re.S)
OLD_ARTIFACT = re.compile(r'<bf-artifact((?:\s+\w+="[^"]*")*)\s*>(.*?)</bf-artifact>', re.S)
# Порядок открытия: чередование шаблонов берёт самый левый блок, срез начинает следующий поиск сразу за предыдущим блоком.
ANY_BLOCK = re.compile(r'<bf-artifact(?:\s+\w+="[^"]*")*\s*>.*?(?:</bf-artifact>|\Z)|^[ \t]*```tool[ \t]*\r?\n(.*?)^[ \t]*```[ \t]*\r?$', re.S | re.M)
PIECES = ["```tool", "```", "\n", "\n", "\r\n", " ", "\t", "x", "{}", "<bf-artifact>", '<bf-artifact a="1" b="2">', "<bf-artifact a=", "</bf-artifact>", "<think>", "</think>", "<THINK>"]


def regex_blocks(text):
    out, pos = [], 0
    while True:
        match = ANY_BLOCK.search(text[pos:])
        if not match:
            return out
        out.append((pos + match.start(), pos + match.end(), match.group(1)))
        pos += match.end()


def old_strip_think(text):
    if not text:
        return "", ""
    match = re.search(r"<think>([\s\S]*?)</think>", text, re.I)
    if match:
        return re.sub(r"<think>[\s\S]*?</think>\s*", "", text, count=1, flags=re.I).strip(), match.group(1).strip()
    if text.lstrip().lower().startswith("<think>"):
        return "", text.lstrip()[7:].strip()
    return text.strip(), ""


def samples(count=5000, pieces=PIECES):
    pick = random.Random(20261106)
    for _ in range(count):
        yield "".join(pick.choice(pieces) for _ in range(pick.randint(0, 14)))


def test_tool_blocks_are_found_exactly_as_before():
    for text in samples():
        assert [body for _, _, body in tt.tool_spans(text)] == OLD_TOOL.findall(text), repr(text)
        found = regex_blocks(text)
        assert tt.answer_blocks(text) == found, repr(text)
        tools = [(start, end) for start, end, body in found if body is not None]
        assert tt.strip_tools(text) == "".join(text[stop:start] for stop, start in zip([0] + [end for _, end in tools], [start for start, _ in tools] + [len(text)])), repr(text)


def test_loose_tool_blocks_of_code_agent_are_found_as_before():
    for text in samples():
        assert [body for _, _, body in tt.tool_spans(text, loose=True)] == OLD_LOOSE.findall(text), repr(text)


def test_two_blocks_glued_on_one_line_stay_two_blocks_for_code_agent():
    block = '```tool\n{"name": "a"}\n```'
    assert ca.parse_calls(block + block + "\n") == [("a", {}), ("a", {})]


def test_artifacts_are_extracted_exactly_as_before():
    for text in samples():
        before = [(attrs, body) for attrs, body in OLD_ARTIFACT.findall(text)]
        found = [(text[inner:close], attrs) for _, inner, close, _, attrs in tt.artifact_spans(text) if close >= 0]
        assert [(a, b) for b, a in found] == before, repr(text)


def test_think_outside_blocks_is_split_exactly_as_before():
    for text in samples(pieces=["<think>", "</think>", "<THINK>", "</THINK>", "x", " ", "\n", "{}", "`"]):
        assert tt.strip_think(text) == old_strip_think(text), repr(text)
    assert tt.strip_think(None) == ("", "") and tt.strip_think("") == ("", "")


@pytest.mark.parametrize("name, parse", [("strip_tools", rt.strip_tools), ("tool_calls", rt.tool_calls), ("parse_calls", ca.parse_calls), ("strip_think", rt.strip_think),
                                         ("hub_strip_think", hub.strip_think), ("extract_artifacts", core.extract_artifacts)])
@pytest.mark.parametrize("piece", ["```tool\n", "x```tool\n", "```tool\n```\n", "<think>", "<THINK>", "<think></think>", "<bf-artifact>", '<bf-artifact a="', "<bf-artifact ",
                                   "<bf-artifact></bf-artifact>", '<bf-artifact a="1" ', "\n", " ", "x<think>", "x</think>```", "```x<think>", "```x</think>```", "\n```tool\n<think>\n```\n",
                                   "x<think>```tool\n", "x<think><bf-artifact></bf-artifact>", "<bf-artifact></bf-artifact>```tool\n```\n"])
def test_megabyte_of_repeats_parses_in_under_a_second(name, parse, piece):
    text = piece * (1_000_000 // len(piece))
    started = time.perf_counter()
    parse(text)
    assert time.perf_counter() - started < 1, name


def write_call(value):
    return "```tool\n" + json.dumps({"name": "write_file", "args": {"path": "p", "content": value}}, ensure_ascii=False) + "\n```"


TAGGED = ["a = text.find('<think>')\nb = text.find('</think>')\nkeep()\n", "<think>x</think>", "tail</think>", "<think>head", "<THINK>x</Think>", "<bf-artifact>тело</bf-artifact>",
          '<bf-artifact title="a">тело', "</bf-artifact>", "<think><bf-artifact>x</bf-artifact></think>", "```\n<think>\n```\n</think>", "до ``` <think> ``` после </think>", "``` <think>между чертами</think> ```"]
LEADS = ["", "Пишу файл:\n", "<think>план</think>\n", "<think>план</think>Пишу файл:\n", "  <think>план</think>\n\n", "Про метку <think> в тексте\n", "Про метку </think> в тексте\n",
         "<bf-artifact>готово</bf-artifact>\n"]


@pytest.mark.parametrize("lead", LEADS)
@pytest.mark.parametrize("value", TAGGED)
def test_tags_in_tool_argument_survive_byte_for_byte(lead, value):
    content, _ = rt.strip_think(lead + write_call(value))
    assert rt.tool_calls(content) == [("write_file", {"path": "p", "content": value})]


@pytest.mark.parametrize("value", TAGGED)
def test_tags_survive_in_code_agent_form(value):
    text = "Готово```tool\n" + write_call(value).split("\n", 1)[1] + " и дальше\n"
    assert ca.parse_calls(hub.strip_think(text)[0]) == [("write_file", {"path": "p", "content": value})]


def test_tags_survive_in_hub_command_blocks():
    command = "Select-String '<think>' a.txt; Select-String '</think>' a.txt"
    text = "Запускаю:\n```run:powershell\n%s\n```\n" % command
    assert hub.parse_tool_calls(hub.strip_think(text)[0]) == [{"shell": "powershell", "node": "", "command": command}]
    gui = '```gui\n{"action": "type", "args": {"text": "<think>a</think>"}}\n```'
    assert hub.parse_gui_calls(hub.strip_think("Ввожу:\n" + gui)[0]) == [{"action": "type", "args": {"text": "<think>a</think>"}}]
    sky = "```sky\nразобрать метки <think> и </think>\n```"
    assert hub.skylib.parse_calls(hub.strip_think("Спрошу:\n" + sky)[0])[0]["task"] == "разобрать метки <think> и </think>"


@pytest.mark.parametrize("text, shown, thought", [
    ("<think>\n" + write_call("x") + "\n</think>готово", "готово", write_call("x")),
    ("<think>\n" + write_call("x") + "\nне закрыто", "", write_call("x") + "\nне закрыто"),
    ("начало <think>\n" + write_call("x") + "\n</think> конец", "начало конец", write_call("x")),
    ("<think>\n```tool\nмысль</think>\nответ", "ответ", "```tool\nмысль"),
])
def test_block_inside_real_reasoning_is_reasoning(text, shown, thought):
    assert rt.strip_think(text) == (shown, thought)
    assert rt.tool_calls(rt.strip_think(text)[0]) == []


CALL = '```tool\n{"name": "write_file", "args": {"path": "p", "content": "x"}}\n```'


@pytest.mark.parametrize("text", ["Начну.\n<think>\n" + CALL + "</think>\nОтвет\n", "Начну.\n<think>\nМетка ``` открывает.\n" + CALL + "\n</think>\nИтог ``` закрывает.\n"])
def test_block_in_middle_reasoning_is_not_executed(text):
    shown, thought = rt.strip_think(text)
    assert "write_file" in thought and "write_file" not in shown
    assert rt.tool_calls(shown) == [] and ca.parse_calls(shown) == []


def test_non_finite_numbers_become_null():
    body = tt.clean_tree(json.loads('{"a": NaN, "b": [Infinity, 1e999, -Infinity, 1.5], "c": {"d": NaN}}'))
    assert body == {"a": None, "b": [None, None, None, 1.5], "c": {"d": None}}
    assert json.dumps(body, allow_nan=False)


def test_reasoning_closes_before_real_call_with_tags():
    text = "<think>\n```tool\nмысль</think>\n" + write_call("<think>a</think>") + "\n"
    assert rt.tool_calls(rt.strip_think(text)[0]) == [("write_file", {"path": "p", "content": "<think>a</think>"})]


def test_think_inside_artifact_is_its_content():
    text = 'Вот: <bf-artifact title="t">a <think>b</think> c</bf-artifact>'
    assert rt.strip_think(text) == (text, "")
    assert core.extract_artifacts(rt.strip_think(text)[0])[1][0]["content"] == "a <think>b</think> c"


def test_tool_inside_real_artifact_is_not_a_call():
    block = write_call("x")
    assert rt.tool_calls('<bf-artifact title="t">\n%s\n</bf-artifact>' % block) == []
    assert rt.tool_calls('<bf-artifact title="t">\n%s' % block) == []                # незакрытый идёт до конца ответа
    text = '<bf-artifact title="t">\n```tool\n</bf-artifact>\n%s\n' % block           # открывающая черта в теле не склеивает артефакт с настоящим вызовом
    assert rt.tool_calls(text) == [("write_file", {"path": "p", "content": "x"})]
    assert "<bf-artifact" in rt.strip_tools(text) and '"write_file"' not in rt.strip_tools(text)


def test_artifact_inside_tool_is_neither_shown_nor_extracted():
    shown = rt.strip_tools("Текст\n" + write_call("<bf-artifact>x</bf-artifact>") + "\nконец")
    assert shown == "Текст\n\nконец" and core.extract_artifacts(shown)[1] == []


def test_hub_uses_the_linear_parser():
    assert hub.strip_think is tt.strip_think


def test_parsed_length_is_limited_and_tail_never_runs():
    head = "x" * tt.MAX_PARSED
    tail = '\n```tool\n{"name": "write_file", "args": {}}\n```\n'
    assert not rt.tool_calls(head + tail) and not ca.parse_calls(head + tail) and "обрезан" in rt.strip_tools(head + tail)
    assert "обрезан" in rt.strip_think(head + tail)[0] and "обрезан" in core.extract_artifacts(head + tail)[0]


def test_artifacts_of_one_answer_are_limited():
    text, found = core.extract_artifacts("<bf-artifact>x</bf-artifact>" * 5000)
    assert len(found) == core.MAX_ANSWER_ARTIFACTS and text.count("<bf-artifact>") == 5000 - core.MAX_ANSWER_ARTIFACTS


def test_pace_lets_first_call_through_then_waits(monkeypatch):
    now = [100.0]
    monkeypatch.setattr(tt.time, "monotonic", lambda: now[0])
    pace = tt.Pace(0.2)
    assert pace.ready() and not pace.ready()
    assert pace.ready(10) and pace.ready(10), "короткий текст показывается сразу"
    assert not pace.ready(tt.PACE_FREE)
    now[0] += 0.3
    assert pace.ready()


class Stream(list):
    """Тело потока для read_stream: дельты модели, затем [DONE]."""

    def __init__(self, pieces):
        super().__init__(("data: " + json.dumps({"choices": [{"delta": {"content": p}}]}) + "\n").encode() for p in pieces)
        self.append(b"data: [DONE]\n")


def test_own_model_stream_does_not_parse_whole_text_on_every_delta(monkeypatch):
    calls = []
    real = rt.strip_think
    monkeypatch.setattr(rt, "strip_think", lambda text: (calls.append(1), real(text))[1])
    seen = []
    done = rt.OwnModels.read_stream(Stream(["b" * tt.PACE_FREE] + ["a"] * 3000), {"name": "m"}, lambda c, r: seen.append(c), threading.Event())
    assert done["content"] == "b" * tt.PACE_FREE + "a" * 3000 and seen and len(calls) < 50


def test_short_stream_shows_every_delta():
    """Пауза потока после дельты не должна прятать её до следующей: консоль и лента показывают ответ сразу."""
    seen = []
    rt.OwnModels.read_stream(Stream(["a", "b"]), {"name": "m"}, lambda c, r: seen.append(c), threading.Event())
    assert seen == ["a", "ab"]


def test_hub_stream_does_not_parse_whole_text_on_every_delta(monkeypatch):
    pieces = ["b" * tt.PACE_FREE] + ["a"] * 3000
    body = b"".join(("data: " + json.dumps({"choices": [{"delta": {"content": p}}]}) + "\n\n").encode() for p in pieces) + b"data: [DONE]\n\n"
    monkeypatch.setitem(hub.config.nodes, "moderator", {"name": "test", "model": "test", "endpoint": "http://test/v1/chat/completions"})
    monkeypatch.setattr(hub, "tcp_reachable", lambda *a, **k: "")
    monkeypatch.setattr(hub, "node_urlopen", lambda *a, **k: io.BytesIO(body))
    calls = []
    real = hub.strip_think
    monkeypatch.setattr(hub, "strip_think", lambda text: (calls.append(1), real(text))[1])
    seen = []
    res = hub._query_llm("moderator", [], {"stream": True}, on_progress=lambda c, r: seen.append(c))
    assert res["content"] == "".join(pieces) and seen and len(calls) < 50


# ---- показ вызова ----------------------------------------------------------------------------------------------------

@pytest.mark.parametrize("char", ["⠀", "ㅤ", "ᅟ", "ᅠ", "ﾠ", " ", " ", "　", " ", " ", "­", "​", "‮", "﻿",
                                  "\x85", "\x0b", "\x0c", "\x1f", "\U000e0001", "\U000e0100"])
def test_every_blank_symbol_gets_its_code(char):
    assert tt.visible("a%sb" % char) == "a⟦U+%04X⟧b" % ord(char)


def test_ordinary_separators_stay_as_they_are():
    assert tt.visible("a b\tc\nd\r\ne") == "a b\tc\nd\r\ne"


def test_lone_carriage_return_gets_its_code():
    assert tt.visible("Write-Output ok\rRemove-Item x") == "Write-Output ok⟦U+000D⟧Remove-Item x"


@pytest.mark.parametrize("blank", ["⠀", "ㅤ", " ", "​"])
def test_blank_lines_collapse_into_one_mark(blank):
    command = "Remove-Item victim.txt <#\n" + "\n".join([blank] * 1900) + "\n#>\ngit status"
    body = tt.tool_card("run_command", {"command": command})[1]
    assert body == "Remove-Item victim.txt <#⟦пробелы ×3801⟧#>\ngit status"
    assert tt.card_lines("run_command", {"command": command}) == 1903


def test_card_counts_lines_of_the_real_command():
    assert tt.card_lines("run_command", {"command": "a"}) == 1
    assert tt.card_lines("run_command", {"command": ".\n.\r\n.\r."}) == 4
    assert tt.card_lines("write_file", {"content": "a\nb"}) == 0


@pytest.mark.parametrize("value, flag", [(True, True), (False, False), ("false", False), ("true", False), (1, False), (0, False), ("", False), (None, False), ([1], False)])
def test_only_true_turns_flag_on(value, flag):
    assert tt.tool_args("edit_file", {"path": "a", "old": "x", "new": "y", "replace_all": value})["replace_all"] is flag
    assert tt.tool_args("search", {"pattern": "a", "regex": value})["regex"] is flag


def test_card_shows_the_flag_that_runs():
    args = tt.tool_args("edit_file", {"path": "a", "old": "x", "new": "y", "replace_all": "false"})
    assert "replace_all: False" in tt.tool_card("edit_file", args)[1]


@pytest.mark.parametrize("name, args", [("connector", {"server": "s", "tool": "t", "args": {"sql": "select 1 ‮;sresu elbat pord‬"}}),
                                        ("computer", {"action": "type", "args": {"text": "select 1 ‮;sresu elbat pord‬"}})])
def test_arguments_that_run_show_invisible_symbols_as_codes(name, args):
    body = tt.tool_card(name, args)[1]
    assert "‮" not in body and "‬" not in body and "⟦U+202E⟧;sresu elbat pord⟦U+202C⟧" in body


def test_arguments_keep_json_layout_and_collapse_padding():
    body = tt.tool_card("connector", {"server": "s", "tool": "t", "args": {"a": {"b": "x" + " " * 500 + "drop"}}})[1]
    assert '\n  "b": "x⟦пробелы ×500⟧drop"' in body


@pytest.mark.parametrize("name, field", [("write_file", "content"), ("edit_file", "old"), ("edit_file", "new")])
def test_file_text_is_shown_as_is_with_a_note(name, field):
    body = tt.tool_card(name, {"path": "a", field: "x‮y​"})[1]
    assert "%s (невидимых символов: 2):\nx‮y​" % field in body


def test_file_text_without_hidden_symbols_has_no_note():
    body = tt.tool_card("write_file", {"path": "a", "content": "строка\r\n\tвторая строка\n"})[1]
    assert body == "path: a\ncontent:\nстрока\r\n\tвторая строка\n"


def test_note_counts_symbols_past_the_shown_part():
    assert "невидимых символов: 1" in tt.tool_card("write_file", {"path": "a", "content": "x" * (tt.MAX_CARD_FIELD + 10) + "‮"})[1]


def test_tool_card_stays_a_pair_for_every_tool():
    for name in tt.TOOL_FIELDS:
        assert len(tt.tool_card(name, tt.tool_args(name, {"command": "x", "path": "y"}))) == 2
