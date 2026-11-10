"""Разбор текста извне идёт за линейное время.

В хабе один процесс, а движок re держит GIL на всё сопоставление: шаблон с повторным сканированием останавливает всё, включая Стоп и kill-switch.
Каждый вход здесь — худший для прежнего шаблона: на нём прежний код шёл секунды и минуты, поэтому предел в секунду отличает линейный разбор от квадратичного с большим запасом.
"""
import base64
import gc
import io
import os
import subprocess
import sys
import tempfile
import threading
import time
import tracemalloc
import zipfile
import zlib
from pathlib import Path
from xml.etree import ElementTree

import pytest

ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT))
os.environ.setdefault("BLACKFOX_DATA", tempfile.mkdtemp(prefix="bf-linear-"))

import aml_lab                                  # noqa: E402
import aml_pipeline                             # noqa: E402
import hub_files                                # noqa: E402
import hub_server as hs                         # noqa: E402
import node_agent                               # noqa: E402
import sky_support                              # noqa: E402
import studio_core                              # noqa: E402
import studio_registry                          # noqa: E402
from cognitive import adapters                  # noqa: E402
from tool_text import outer_span                # noqa: E402

SIZE = 200_000
LIMIT = 1.0


def repeat(unit, size=SIZE):
    return unit * (size // len(unit))


def timed(call, *args, limit=LIMIT):
    started = time.perf_counter()
    result = call(*args)
    assert time.perf_counter() - started < limit
    return result


# ---- sky_support.redact


@pytest.mark.parametrize("text", [repeat("-----BEGIN PRIVATE KEY-----\n", 1_000_000), repeat("eyJ-", 1_000_000)], ids=["pem-without-end", "jwt-prefix"])
def test_redact_megabyte_takes_a_fraction_of_a_second(text):
    assert timed(sky_support.redact, text, limit=2.0)[1] == 0


def test_redact_tailnet_name_scan_is_linear():
    timed(lambda: sky_support.redact(repeat("a-"), ips=True))


@pytest.mark.parametrize("text, hidden", [("hub.example.invalidhub.example.invalid", 2), ("hub.example.invalidhub.example.invalid", 2),
                                          ("hub.example.invalidhub.example.invalidhub.example.invalid", 3), ("hub.example.invalidhub.example.invalid", 2), ("x hub.example.invalid-B_1.TAIL2.TS.NET y", 2)])
def test_redact_hides_tailnet_names_glued_by_a_hyphen(text, hidden):
    out, count = sky_support.redact(text, ips=True)
    assert count == hidden and "ts.net" not in out.lower() and "tail" not in out.lower()


@pytest.mark.parametrize("unit", ["hub.example.invalid-", ".ts.net-", ".ts.net", "a.ts.net-b", "-.ts.net", ".ts.net.tail1"])
def test_redact_glued_tailnet_names_stay_linear(unit):
    timed(lambda: sky_support.redact(repeat(unit, 1_000_000), ips=True), limit=2.0)


def test_redact_after_a_name_scans_each_run_once():
    timed(lambda: sky_support.redact(("hub.example.invalid" + "-" * 1000 + " ") * 1000, ips=True))


def test_redact_hides_key_between_text_and_counts_it():
    key = "-----BEGIN RSA PRIVATE KEY-----\nabc\n-----END RSA PRIVATE KEY-----"
    text, n = sky_support.redact(f"до {key} между {key} после -----BEGIN PRIVATE KEY----- хвост")
    assert text == "до <закрытый ключ скрыт> между <закрытый ключ скрыт> после -----BEGIN PRIVATE KEY----- хвост" and n == 2


def test_redact_hides_jwt_after_hyphen_and_keeps_the_prefix():
    jwt = "eyJhbGciOiJIUzI1.eyJzdWIiOiIxMjM0.c2lnbmF0dXJlMTIz"
    assert sky_support.redact(f"token-{jwt} конец") == ("token-<JWT скрыт> конец", 1)
    assert sky_support.redact(f"a=eyJ-{jwt}") == ("a=<JWT скрыт>", 1)
    assert sky_support.redact("яeyJhbGciOiJIUzI1.eyJzdWIiOiIxMjM0.c2lnbmF0dXJlMTIz")[1] == 0     # перед меткой буква: границы слова нет


def test_redact_tailnet_name_keeps_leading_hyphens_and_the_rest_of_the_dots():
    assert sky_support.redact("hub.example.invalid.", ips=True)[0] == "--<имя тейлнета скрыто>."
    assert sky_support.redact("x.y.TAIL1A2B.TS.NET", ips=True)[0] == "x.<имя тейлнета скрыто>"
    assert sky_support.redact("hub.example.invalid", ips=True)[1] == 0


def test_parse_plan_on_open_braces():
    assert timed(sky_support.parse_plan, repeat("{ "), 5) == []
    plan = sky_support.parse_plan('план: {"subtasks":[{"task":"t"}]} конец', 5)
    assert plan[0]["task"] == "t"


# ---- hub_server


def test_outer_span_needs_an_opening_bracket_before_the_closing_one():
    assert outer_span("а {1} б {2} в", "{", "}") == "{1} б {2}"
    assert outer_span("нет}", "{", "}") == outer_span("} {", "{", "}") == outer_span("{", "{", "}") == ""


def test_hub_extract_json_on_open_brackets():
    assert timed(hs.extract_json, repeat("{ ")) is None
    assert timed(hs.extract_json, repeat("[ ")) is None
    assert hs.extract_json('```json\n{"a":[1]}\n``` хвост') == {"a": [1]}
    assert hs.extract_json('} нет объекта [1, 2]') == [1, 2]


@pytest.mark.parametrize("unit", ["<a", "<script ", "<nav", "<"])
def test_strip_tags_on_unclosed_tags(unit):
    assert timed(hs.strip_tags, repeat(unit))


def test_strip_tags_drops_blocks_by_their_own_closing_tag():
    assert hs.strip_tags("a<SCRIPT x>1<nav></script>b") == "a b"
    assert hs.strip_tags("a<nav>1<script>2</nav>b</script>c") == "a b c"
    assert hs.strip_tags("<style>без конца<p>b</p>") == "без конца b"
    assert hs.strip_tags("1 < 2 <b>x</b>") == "1 x"
    assert hs.strip_tags("a < b") == "a < b"


@pytest.mark.parametrize("unit, opener", [('<a rel="nofollow" class="result__a" href="u">', hs.RESULT_LINK), ('<a class="result__snippet">', hs.RESULT_SNIPPET),
                                          ('<a class="result__snippet"', hs.RESULT_SNIPPET)])
def test_search_results_on_unclosed_links(unit, opener):
    assert timed(hs.tag_bodies, repeat(unit, 1_000_000), opener, "</a>") == []


def test_search_results_keep_order_and_nearest_close():
    page = '<a class="result__snippet" x="1">раз</a><a class="result__snippet">два<b></a>'
    assert [body for _, body in hs.tag_bodies(page, hs.RESULT_SNIPPET, "</a>")] == ["раз", "два<b>"]


def test_page_body_on_repeated_open_tag():
    timed(hs.page_body, repeat("<body"))
    timed(hs.page_body, repeat("<body>"))
    assert hs.page_body("<html><BODY id=a>x</body>y</BODY></html>") == "x</body>y"
    assert hs.page_body("<body>без конца") == "<body>без конца"


def test_parse_quant_on_digits():
    assert timed(hs.parse_quant, "1" * SIZE) == ""
    assert hs.parse_quant("model-8bit") == "8BIT" and hs.parse_quant("x128bit") == "128BIT"


def test_gui_block_on_blank_lines():
    assert timed(hs.parse_gui_calls, "```gui" + "\n" * SIZE) == []
    assert hs.parse_gui_calls('```gui\n\n {"action":"click"}\n```')[0]["action"] == "click"


# ---- cognitive/adapters


def test_strip_think_on_open_tags():
    assert timed(adapters.strip_think, repeat("<think>")) == repeat("<think>")
    assert adapters.strip_think("a<think>1</think>b<THINK>2</Think>c<think>d") == "abc<think>d"


@pytest.mark.parametrize("unit", ["{", '{"', "{я", '{"a":1,', '{"a":' * 500 + " "], ids=["brace", "key", "cyrillic", "pairs", "nested"])
def test_extract_json_on_unclosed_objects(unit):
    assert timed(adapters.extract_json, repeat(unit)) is None


def test_extract_json_on_open_think_tags():
    assert timed(adapters.extract_json, repeat("<think>")) is None


def test_extract_json_stops_on_too_deep_nesting():
    assert adapters.extract_json('{"a":' * 200_000) is None


def test_extract_json_finds_the_first_valid_object():
    assert adapters.extract_json('{не объект {"a":{"b":1}, обрыв') == {"b": 1}
    assert adapters.extract_json('<think>{"скрыт":1}</think>```json\n{"a":1}\n```{"b":2}') == {"a": 1}
    assert adapters.extract_json('{ "a" : 1 }') == {"a": 1} and adapters.extract_json("{}") == {}
    assert adapters.extract_json("[1, 2]") is None and adapters.extract_json("") is None and adapters.extract_json(None) is None


def test_extract_json_bounds_real_attempts():
    good = '{"a":1}'
    assert adapters.extract_json('{"x" ' * 10 + good) == {"a": 1}
    assert adapters.extract_json('{"x" ' * (adapters.MAX_JSON_TRIES + 1) + good) is None


def test_extract_json_does_not_count_braces_that_start_no_object():
    assert adapters.extract_json("{x} " * (adapters.MAX_JSON_TRIES * 2) + '{"a":1}') == {"a": 1}


def test_extract_json_bounds_what_it_reads(monkeypatch):
    text = '{"a":' * 5 + '{"b":1}'
    assert adapters.extract_json(text) == {"b": 1}
    monkeypatch.setattr(adapters, "JSON_EFFORT", 1)
    assert adapters.extract_json(text) is None


def test_extract_json_reads_the_text_in_place(monkeypatch):
    """Копия хвоста на каждую попытку — квадрат от длины, поэтому разбор идёт по одной строке со смещением."""
    seen = []
    real = adapters.json.JSONDecoder

    class Spy(real):
        def raw_decode(self, s, idx=0):
            seen.append(len(s))
            return super().raw_decode(s, idx)
    monkeypatch.setattr(adapters.json, "JSONDecoder", Spy)
    assert adapters.extract_json('{"x" {"y" {"a":1}') == {"a": 1}
    assert len(seen) == 3 and len(set(seen)) == 1


def test_model_family_on_long_names():
    assert timed(adapters.model_family, repeat("q1_") + "\0")
    assert timed(adapters.model_family, repeat("-q4")) is not None
    assert adapters.model_family("qwen/qwen3.5-2b@q8_0") == "qwen3.5-2b" == adapters.model_family("qwen3.5-2b-q4_k_m")


# ---- остальные шаблоны


def test_sum_issues_on_punctuation():
    assert timed(aml_lab.sum_issues, "." * SIZE + "а", {}, None) == []
    assert aml_lab.sum_issues("В D1 ошибка... Дальше\nтекст", {"D1": ("ACC",)}, None) == ["об ошибке в D1, а вердикт ACC"]


def test_handoff_fence_on_blank_lines():
    assert timed(aml_pipeline.prepare, "```handoff" + "\n" * SIZE + "x", "s", "a", "b", 1, 4000, 0)["error"]
    assert aml_pipeline.prepare('```handoff\n\n  {"f":"факт","n":""}\n```', "s", "a", "b", 1, 4000, 0)["text"] == '{"f":"факт","n":""}'


def test_skill_header_on_blank_lines():
    assert timed(studio_registry.parse_skill, "---" + "\n" * SIZE, "x")[0] == "x"
    assert timed(studio_registry.parse_skill, "---" + "\n" * SIZE + "---", "x")[2] == ""
    assert studio_registry.parse_skill("---\n\r\n----:\n---- ", "x")[2] == "- "       # закрывающая черта ищется после всех пустых строк
    assert studio_registry.parse_skill("---\n\nname: abc\ndescription: d\n---\n\nтело", "x") == ("abc", "d", "тело")
    assert studio_registry.parse_skill("---\r\nname: abc\r\n---\r\nтело", "x")[::2] == ("abc", "тело")
    assert studio_registry.parse_skill("---\n\n---\nтело", "x")[2] == "тело"
    assert studio_registry.parse_skill("--- нет\nname: abc\n---\n", "x")[0] == "x"


@pytest.mark.parametrize("head", [repeat('a: "x\n'), repeat("a: 'x\n"), repeat("a: [b\n"), repeat("a:\n"), repeat("- a\n"), repeat(" x\n"), repeat("\n"), "description: >\n" + repeat(" x\n"), "x: " + repeat('"'), "x: " + repeat("'"),
                                  "x: " + repeat("\\"), "l: [" + repeat('"') + "]", "l: [" + repeat("'") + "]", "l: [" + repeat("a,") + "]", "l: [" + repeat(" ") + "]", "x: " + repeat(" #"), "x: >" + repeat("1"), repeat(":")],
                         ids=lambda text: repr(text[:12]))
def test_skill_head_fields_are_linear(head):
    timed(studio_registry.head_fields, head, limit=.5)
    timed(studio_registry.parse_skill, "---\n" + head + "\n---\nтело", "x", limit=.5)


@pytest.mark.parametrize("args", [repeat('"'), repeat("'"), repeat("\" "), repeat("' "), repeat("a "), repeat(" ")], ids=lambda text: repr(text[:6]))
def test_skill_arguments_are_linear(args):
    timed(studio_registry.split_args, args, limit=.5)


@pytest.mark.parametrize("body", [repeat("$"), repeat("$ARGUMENTS["), repeat("$1"), repeat("$1234567"), repeat("${CLAUDE_SKILL_DIR"), "$" + "9" * SIZE], ids=lambda text: repr(text[:8]))
def test_skill_placeholders_are_linear(body):
    timed(studio_registry.fill, body, "a b", "D", limit=.5)


def test_artifact_attributes_on_a_long_word():
    assert timed(studio_core.ATTR_RE.findall, "a" * SIZE) == []
    assert studio_core.ATTR_RE.findall(' type="html" title="Имя"') == [("type", "html"), ("title", "Имя")]


# ---- разбор вывода программ на узле


def test_tail_json_finds_the_last_value():
    assert timed(node_agent.tail_json, repeat("[a")) == ""
    assert node_agent.tail_json('баннер [1]\n{"a": 1}\n') == '{"a": 1}'
    assert node_agent.tail_json('баннер\n[1, [2]]  ') == "[1, [2]]" and node_agent.tail_json("нет") == ""


def test_powermetrics_on_blank_lines():
    assert timed(node_agent.parse_mac_powermetrics, "\n" * SIZE) == {"cpu": {}, "gpu": {}, "fans": [], "power": {}}
    parsed = node_agent.parse_mac_powermetrics("\n\n  CPU Power: 1500 mW\n\n\tFan 1: 900 rpm\n\nCurrent Thermal level: Nominal\n")
    assert parsed["cpu"]["power_w"] == 1.5 and parsed["fans"]


def test_network_output_is_bounded(monkeypatch):
    monkeypatch.setattr(node_agent, "IS_WIN", True)
    monkeypatch.setattr(node_agent, "_run", lambda *a, **k: (0, repeat("IPv4a"), ""))
    timed(node_agent.local_ips)
    monkeypatch.setattr(node_agent, "_run", lambda *a, **k: (0, repeat("Default Gateway") + "\n" + repeat("Основной шлюз"), ""))
    timed(node_agent.default_gateway)
    monkeypatch.setattr(node_agent, "_run", lambda *a, **k: (0, "\n" * SIZE, ""))
    timed(node_agent.wifi_ssid)
    report = "   IPv4 Address. . . . . . . . . . . : 10.1.2.3\n   Default Gateway . . . . . . . . . : 10.1.2.1\n\n    SSID                   : дом\n"
    monkeypatch.setattr(node_agent, "_run", lambda *a, **k: (0, report, ""))
    assert "10.1.2.3" in node_agent.local_ips() and node_agent.default_gateway() == "10.1.2.1" and node_agent.wifi_ssid() == "дом"


def test_lms_rate_on_digits():
    assert timed(node_agent.LMS_RATE.search, "1" * SIZE) is None
    assert node_agent.LMS_RATE.search("скачано 12.5 MB/s").groups() == ("12.5", "MB")


# ---- вложения


@pytest.fixture
def rough_pdf(monkeypatch, tmp_path):
    """Запасной разбор: pdftotext на машине может быть, а может не быть."""
    monkeypatch.setattr(hub_files.shutil, "which", lambda _: None)

    def read(raw):
        path = tmp_path / "a.pdf"
        path.write_bytes(raw)
        return hub_files.extract_text(path, ".pdf")
    return read


def stream(data, compress=True):
    return b"stream\n" + (zlib.compress(data) if compress else data) + b"\nendstream\n"


@pytest.mark.parametrize("raw", [repeat(b"stream\n"), stream(repeat(b"[")), stream(repeat(b"(")), stream(repeat(b"[(")), stream(b"[" + repeat(b"\\)") + b"]TJ"), stream(b"[" + repeat(b"(") + b"]TJ")],
                         ids=["stream", "square", "round", "mixed", "escaped", "strings"])
def test_pdf_fallback_is_linear(rough_pdf, raw):
    assert timed(rough_pdf, raw)[1] == "text"


@pytest.mark.parametrize("data, first", [(repeat(b"(a)Tj", 400_000) + b"[", b"a"), (repeat(b"[]TJ", 400_000) + b"(", b"")], ids=["round", "square"])
def test_pdf_operators_do_not_rescan_for_the_other_bracket(data, first):
    assert timed(hub_files._pdf_shown, data)[0] == first


def test_pdf_fallback_reads_text_operators(rough_pdf):
    page = stream(b"BT [(He)-1(llo\\) you)]TJ (world) \n Tj ET")
    plain = stream(b"(plain)Tj", compress=False)
    assert rough_pdf(b"%PDF-1.4\n" + page + plain)[0] == "Hello) youworld\nplain"


def test_pdf_stream_bodies_match_old_rules():
    raw = b"stream\r\n\r\nendstream stream\n\nendstream stream\nendstream\n x\r\nendstream"
    assert list(hub_files._pdf_streams(raw)) == [b"", b"", b"endstream\n x"]
    assert list(hub_files._pdf_streams(b"stream\nno end")) == []


def test_pdf_show_operators_keep_nearest_close():
    assert hub_files._pdf_shown(b"[(a)]TJ[ [(b)] TJ(c)Tj") == [b"a", b"b", b"c"]
    assert hub_files._pdf_shown(b"[[[ (a) Tj") == [b"a"]
    assert hub_files._pdf_shown(b"((( [(a)]TJ") == [b"a"]
    assert hub_files._pdf_strings(b"(a\\)b)(c)") == [b"a\\)b", b"c"]


def test_inflate_limits_output_and_falls_back_to_raw():
    bomb = zlib.compress(b"x" * 1_000_000)
    data, whole = hub_files._inflate(bomb, 1000)
    assert data == b"x" * 1000 and not whole
    assert hub_files._inflate(zlib.compress(b"abc") + b"tail", 1000) == (b"abc", True)
    assert hub_files._inflate(bomb[:-3], 10_000_000) == (bomb[:-3], True)
    assert hub_files._inflate(b"not zlib", 1000) == (b"not zlib", True)
    assert hub_files._inflate(b"not zlib", 3) == (b"not", False)


def test_pdf_total_size_is_bounded(rough_pdf, monkeypatch):
    monkeypatch.setattr(hub_files, "MAX_PDF_TOTAL", 1000)
    monkeypatch.setattr(hub_files, "MAX_PDF_STREAM", 600)
    text, kind, note = rough_pdf(stream(b"(a)Tj" * 1000) * 3)
    assert kind == "text" and text.count("a") == 1000 // 5 and "неполный" in note
    assert "неполный" not in rough_pdf(stream(b"(a)Tj"))[2]


def test_pdf_stream_size_is_bounded(rough_pdf, monkeypatch):
    monkeypatch.setattr(hub_files, "MAX_PDF_STREAM", 300)
    assert rough_pdf(stream(b"(a)Tj" * 1000))[0].count("a") == 60


def test_pdf_stream_count_is_bounded(rough_pdf, monkeypatch):
    calls = []
    inflate = hub_files._inflate
    monkeypatch.setattr(hub_files, "_inflate", lambda data, limit: calls.append(data) or inflate(data, limit))
    monkeypatch.setattr(hub_files, "MAX_PDF_STREAMS", 3)
    assert "неполный" in rough_pdf(stream(b"(a)Tj") * 5)[2] and len(calls) == 3


def office(path, parts):
    with zipfile.ZipFile(path, "w", zipfile.ZIP_DEFLATED) as z:
        for name, data in parts.items():
            z.writestr(name, data)
    return path


def sheet(text):
    return f'<worksheet><sheetData><row><c t="inlineStr"><is><t>{text}</t></is></c></row></sheetData></worksheet>'


def slide(text):
    return f'<sld xmlns:a="urn:a"><a:t>{text}</a:t></sld>'


def test_docx_size_comes_from_the_archive_before_unpacking(tmp_path, monkeypatch):
    path = office(tmp_path / "a.docx", {"word/document.xml": '<document xmlns:w="urn:w"><w:p><w:t>текст</w:t></w:p>' + " " * 5000 + "</document>"})
    assert hub_files.extract_text(path, ".docx")[0] == "текст"
    monkeypatch.setattr(hub_files, "MAX_OFFICE_TOTAL", 1000)
    monkeypatch.setattr(zipfile.ZipFile, "read", lambda *a, **k: pytest.fail("архив распакован до проверки размера"))
    text, kind, note = hub_files.extract_text(path, ".docx")
    assert (text, kind) == ("", "binary") and "распаковки" in note


def test_xlsx_keeps_sheets_that_fit(tmp_path, monkeypatch):
    path = office(tmp_path / "a.xlsx", {"xl/worksheets/sheet1.xml": sheet("раз"), "xl/worksheets/sheet2.xml": sheet("два" * 500)})
    monkeypatch.setattr(hub_files, "MAX_OFFICE_TOTAL", 1000)
    text = hub_files.extract_text(path, ".xlsx")[0]
    assert "раз" in text and "два" not in text and hub_files.OFFICE_CUT in text


def test_xlsx_reads_big_sheet_up_to_the_row_limit(tmp_path, monkeypatch):
    rows = "".join(f'<row><c t="inlineStr"><is><t>ряд{i}</t></is></c></row>' for i in range(20000))
    path = office(tmp_path / "a.xlsx", {"xl/worksheets/sheet1.xml": f"<worksheet><sheetData>{rows}</sheetData></worksheet>"})
    monkeypatch.setattr(hub_files, "MAX_OFFICE_TOTAL", 256 * 1024)
    text = hub_files.extract_text(path, ".xlsx")[0]
    assert "ряд1999" in text and "ряд2000" not in text and "обрезано после 2000 строк" in text


def test_xlsx_broken_sheet_is_reported_and_cut_sheet_is_not(tmp_path):
    path = office(tmp_path / "a.xlsx", {"xl/worksheets/sheet1.xml": "<worksheet><row>"})
    text, kind, note = hub_files.extract_text(path, ".xlsx")
    assert (text, kind) == ("", "binary") and "не удалось прочитать" in note


def test_xlsx_shared_strings_are_read_within_the_limit(tmp_path, monkeypatch):
    shared = '<sst xmlns="urn:x"><si><t>об</t><r><t>щая</t></r></si><si><t>вторая</t></si></sst>'
    cell = '<c t="s"><v>1</v></c><c t="s"><v>0</v></c><c t="s"><v>7</v></c><c><v>5</v></c><c/>'
    path = office(tmp_path / "a.xlsx", {"xl/sharedStrings.xml": shared, "xl/worksheets/sheet1.xml": f'<worksheet xmlns="urn:x"><row>{cell}</row></worksheet>'})
    assert hub_files.extract_text(path, ".xlsx")[0] == "### Лист sheet1\nвторая\tобщая\t7\t5"
    monkeypatch.setattr(hub_files, "MAX_OFFICE_TOTAL", 10)
    text, kind, note = hub_files.extract_text(path, ".xlsx")
    assert (text, kind) == ("", "binary") and "распаковки" in note


def test_big_sheet_does_not_stay_in_memory():
    xml = ("<worksheet><sheetData>" + "<row/>" * 200_000 + "</sheetData></worksheet>").encode()
    tracemalloc.start()
    stream = hub_files.PartStream(hub_files.OfficeParts(None), io.BytesIO(xml))
    count = sum(1 for _ in hub_files._elements(stream, "row"))
    peak = tracemalloc.get_traced_memory()[1]
    tracemalloc.stop()
    assert count == 200_000 and peak < 4_000_000


def test_docx_is_parsed_in_chunks(tmp_path, monkeypatch):
    """fromstring держит GIL весь разбор, iterparse отпускает его между кусками."""
    path = office(tmp_path / "a.docx", {"word/document.xml": '<d xmlns:w="urn:w"><w:p><w:t>один</w:t></w:p><w:p><w:p><w:t>два</w:t></w:p></w:p></d>'})
    monkeypatch.setattr(hub_files.ElementTree, "fromstring", lambda *a: pytest.fail("разбор одним вызовом"))
    assert hub_files.extract_text(path, ".docx")[0] == "один\nдва"


def test_docx_broken_xml_gives_the_text_before_the_error(tmp_path):
    path = office(tmp_path / "a.docx", {"word/document.xml": '<d xmlns:w="urn:w"><w:t>часть</w:t><w:p>'})
    assert hub_files.extract_text(path, ".docx")[0] == "часть"


@pytest.mark.parametrize("ext, name, body", [(".docx", "word/document.xml", "<d>%s</d>"), (".xlsx", "xl/worksheets/sheet1.xml", "<worksheet>%s</worksheet>"),
                                             (".pptx", "ppt/slides/slide1.xml", "<sld>%s</sld>")])
def test_office_xml_events_are_bounded(tmp_path, monkeypatch, ext, name, body):
    """Сжатый <a/> даёт миллионы событий на килобайты архива, а предел объёма их не считает."""
    path = office(tmp_path / f"a{ext}", {name: body % ("<a/>" * 2000)})
    monkeypatch.setattr(hub_files, "MAX_OFFICE_EVENTS", 100)
    text, kind, note = hub_files.extract_text(path, ext)
    assert "событий" in note if kind == "binary" else hub_files.OFFICE_CUT in text


def test_pptx_keeps_slides_that_fit(tmp_path, monkeypatch):
    path = office(tmp_path / "a.pptx", {"ppt/slides/slide1.xml": slide("раз"), "ppt/slides/slide2.xml": slide("два" * 500)})
    monkeypatch.setattr(hub_files, "MAX_OFFICE_TOTAL", 1000)
    text = hub_files.extract_text(path, ".pptx")[0]
    assert "раз" in text and "два" not in text and hub_files.OFFICE_CUT in text


@pytest.mark.parametrize("ext, parts", [(".xlsx", {f"xl/worksheets/sheet{i}.xml": sheet(f"лист{i}") for i in range(3)}),
                                        (".pptx", {f"ppt/slides/slide{i}.xml": slide(f"лист{i}") for i in range(3)})])
def test_office_part_count_is_bounded(tmp_path, monkeypatch, ext, parts):
    path = office(tmp_path / f"a{ext}", parts)
    assert "лист2" in hub_files.extract_text(path, ext)[0]
    monkeypatch.setattr(hub_files, "MAX_OFFICE_PARTS", 2)
    text = hub_files.extract_text(path, ext)[0]
    assert "лист1" in text and "лист2" not in text and hub_files.OFFICE_CUT in text


def test_hub_answers_while_a_hostile_pdf_is_uploaded(hub):
    """Настоящий хаб: запрос к другому маршруту идёт одновременно с загрузкой. Прежний разбор держал GIL 18 с, и ответа за это время не было."""
    raw = base64.b64encode(b"%PDF-1.4\n" + repeat(b"stream\n", 100_000)).decode()
    results, slowest = [], 0.0
    upload = threading.Thread(target=lambda: results.append(hub["user"].call("/api/files/upload", {"name": "a.pdf", "data": raw})))
    upload.start()
    while upload.is_alive():
        started = time.perf_counter()
        assert hub["user"].call("/api/auth/status")[0] == 200
        slowest = max(slowest, time.perf_counter() - started)
    upload.join()
    assert results[0][0] == 200 and slowest < LIMIT


def test_upload_of_hostile_pdf_takes_no_time(tmp_path, rough_pdf):
    store = hub_files.FileStore(tmp_path / "files")
    assert timed(store.add, "a.pdf", b"%PDF-1.4\n" + repeat(b"stream\n", 100_000))["kind"] == "text"


def test_office_size_limit_is_shared_between_slides(tmp_path, monkeypatch):
    path = office(tmp_path / "a.pptx", {"ppt/slides/slide1.xml": slide("раз" + " " * 600), "ppt/slides/slide2.xml": slide("два" + " " * 600)})
    monkeypatch.setattr(hub_files, "MAX_OFFICE_TOTAL", 1000)
    text = hub_files.extract_text(path, ".pptx")[0]
    assert "раз" in text and "два" not in text and hub_files.OFFICE_CUT in text


def test_broken_slide_keeps_the_text_before_the_error(tmp_path):
    path = office(tmp_path / "a.pptx", {"ppt/slides/slide1.xml": '<sld xmlns:a="urn:a"><a:t>часть</a:t><a:t>'})
    assert hub_files.extract_text(path, ".pptx")[0] == "### Слайд 1\nчасть"


# ---- OOXML: DOCTYPE, длина текста, цена шага

ENTITY = '<!DOCTYPE d [<!ENTITY a "' + "x" * 1_000_000 + '">]>'
OFFICE_PART = {".docx": ("word/document.xml", '<d xmlns:w="urn:w"><w:p><w:t>%s</w:t></w:p></d>'),
               ".xlsx": ("xl/sharedStrings.xml", '<sst><si><t>%s</t></si></sst>'),
               ".pptx": ("ppt/slides/slide1.xml", '<sld xmlns:a="urn:a"><a:t>%s</a:t></sld>')}


@pytest.mark.parametrize("ext", OFFICE_PART)
@pytest.mark.parametrize("codec, bom", [("utf-8", b""), ("utf-8", b"\xef\xbb\xbf"), ("utf-16-le", b"\xff\xfe"), ("utf-16-be", b"\xfe\xff")])
def test_office_refuses_doctype_in_any_encoding(tmp_path, ext, codec, bom):
    """Внутренняя сущность разворачивается стократно мимо всех пределов, а поиск байтов пропустил бы UTF-16."""
    name, body = OFFICE_PART[ext]
    path = office(tmp_path / f"a{ext}", {name: bom + (ENTITY + body % ("&a;" * 95)).encode(codec),
                                         "xl/worksheets/sheet1.xml": '<worksheet><row><c t="s"><v>0</v></c></row></worksheet>'})
    tracemalloc.start()
    text, kind, note = hub_files.extract_text(path, ext)
    peak = tracemalloc.get_traced_memory()[1]
    tracemalloc.stop()
    assert (text, kind) == ("", "binary") and "DOCTYPE" in note and peak < 8_000_000


def test_office_refuses_doctype_far_from_the_start(tmp_path):
    """Пролог длиннее куска чтения: проверка видит все куски до первого элемента."""
    pad = "<!-- " + "x" * 200_000 + " -->"
    path = office(tmp_path / "a.docx", {"word/document.xml": "<?xml version='1.0'?>" + pad + "\n" + ENTITY + OFFICE_PART[".docx"][1] % "&a;"})
    text, kind, note = hub_files.extract_text(path, ".docx")
    assert (text, kind) == ("", "binary") and "DOCTYPE" in note


def test_doctype_in_a_later_part_refuses_the_whole_document(tmp_path):
    path = office(tmp_path / "a.pptx", {"ppt/slides/slide1.xml": slide("раз"), "ppt/slides/slide2.xml": ENTITY + slide("&a;")})
    text, kind, note = hub_files.extract_text(path, ".pptx")
    assert (text, kind) == ("", "binary") and "DOCTYPE" in note


@pytest.mark.parametrize("head, codec", [('<?xml version="1.0" encoding="UTF-16"?>', "utf-16"), ('<?xml version="1.0" encoding="windows-1251"?>', "cp1251"),
                                         ('<?xml version="1.0" encoding="UTF-8" standalone="yes"?>\n<!-- комментарий -->', "utf-8")])
def test_office_without_doctype_reads_in_any_encoding(tmp_path, head, codec):
    path = office(tmp_path / "a.docx", {"word/document.xml": (head + OFFICE_PART[".docx"][1] % "текст").encode(codec)})
    assert hub_files.extract_text(path, ".docx")[0] == "текст"


def test_doctype_word_inside_text_is_not_a_doctype(tmp_path):
    path = office(tmp_path / "a.docx", {"word/document.xml": OFFICE_PART[".docx"][1] % "&lt;!DOCTYPE d&gt;" + "<!-- <!DOCTYPE x> -->"})
    assert hub_files.extract_text(path, ".docx")[0] == "<!DOCTYPE d>"


def test_shared_string_references_do_not_multiply_the_text(tmp_path, monkeypatch):
    """Одна строка на тысячу ссылок: XML мал, итог тысячекратно больше него."""
    cells = '<c t="s"><v>0</v></c>' * 10
    rows = f"<row><c><v>ряд</v></c></row><row>{cells}</row>"
    path = office(tmp_path / "a.xlsx", {"xl/sharedStrings.xml": "<sst><si><t>%s</t></si></sst>" % ("я" * 100), "xl/worksheets/sheet1.xml": f"<worksheet>{rows}</worksheet>"})
    assert len(hub_files.extract_text(path, ".xlsx")[0]) > 1000
    monkeypatch.setattr(hub_files, "MAX_TEXT", 500)
    text = hub_files.extract_text(path, ".xlsx")[0]
    assert "ряд" in text and "я" * 100 not in text and hub_files.OFFICE_CUT in text


def test_docx_text_is_bounded_while_it_is_read(tmp_path, monkeypatch):
    path = office(tmp_path / "a.docx", {"word/document.xml": OFFICE_PART[".docx"][1] % ("я" * 100)})
    monkeypatch.setattr(hub_files, "MAX_TEXT", 50)
    text, kind, note = hub_files.extract_text(path, ".docx")
    assert (text, kind) == ("", "binary") and "символов" in note


def test_slide_text_is_bounded_while_it_is_read(tmp_path, monkeypatch):
    path = office(tmp_path / "a.pptx", {"ppt/slides/slide1.xml": slide("раз"), "ppt/slides/slide2.xml": slide("я" * 100)})
    monkeypatch.setattr(hub_files, "MAX_TEXT", 90)
    text = hub_files.extract_text(path, ".pptx")[0]
    assert "раз" in text and "я" * 100 not in text and hub_files.OFFICE_CUT in text


def test_any_extracted_text_is_cut_with_a_note(tmp_path, monkeypatch):
    path = tmp_path / "a.txt"
    path.write_bytes("абвгдеёжз".encode())
    monkeypatch.setattr(hub_files, "MAX_TEXT", 5)
    text, kind, note = hub_files.extract_text(path, ".txt")
    assert (text, kind) == ("абвгд", "text") and "обрезан" in note


def in_own_process(path, ext, seconds=8):
    """Замер в своём процессе: квадратичный разбор идёт минуты, поэтому зависание снимается, а не ждётся."""
    code = ("import sys, time; sys.path.insert(0, sys.argv[1]); import hub_files; started = time.perf_counter(); r = hub_files.extract_text(sys.argv[2], sys.argv[3]); "
            "print(time.perf_counter() - started, r[1], len(r[0]))")
    done = subprocess.run([sys.executable, "-c", code, str(ROOT), str(path), ext], capture_output=True, text=True, timeout=seconds)
    assert done.returncode == 0, done.stderr
    took, kind, chars = done.stdout.split()
    return float(took), kind, int(chars)


def test_docx_depth_of_nested_paragraphs_costs_one_pass(tmp_path):
    depth = 100_000
    path = office(tmp_path / "a.docx", {"word/document.xml": '<d xmlns:w="urn:w">' + "<w:p>" * depth + "<w:t>a</w:t>" + "</w:p>" * depth + "</d>"})
    took, kind, chars = in_own_process(path, ".docx")
    assert took < LIMIT and (kind, chars) == ("text", 1)


@pytest.mark.parametrize("ext, name, body", [(".docx", "word/document.xml", '<d xmlns:w="urn:w">%s<w:p><w:t>a</w:t></w:p></d>'), (".xlsx", "xl/sharedStrings.xml", "<sst>%s<si><t>a</t></si></sst>"),
                                             (".xlsx", "xl/worksheets/sheet1.xml", '<worksheet>%s<row><c><v>a</v></c></row></worksheet>'), (".pptx", "ppt/slides/slide1.xml", "<sld>%s<t>a</t></sld>")])
def test_office_foreign_siblings_cost_nothing(tmp_path, ext, name, body):
    path = office(tmp_path / f"a{ext}", {name: body % ("<x/>" * 100_000)})
    took, kind, chars = in_own_process(path, ext)
    assert took < LIMIT and kind == "text"


@pytest.mark.parametrize("ext, name, unit, close", [(".xlsx", "xl/worksheets/sheet1.xml", "<x>", "</x>"), (".xlsx", "xl/worksheets/sheet1.xml", "<row>", "</row>"),
                                                    (".xlsx", "xl/sharedStrings.xml", "<si>", "</si>"), (".pptx", "ppt/slides/slide1.xml", "<x>", "</x>"), (".pptx", "ppt/slides/slide1.xml", "<t>", "</t>")])
def test_office_depth_costs_one_pass(tmp_path, ext, name, unit, close):
    path = office(tmp_path / f"a{ext}", {name: unit * 100_000 + close * 100_000})
    took, kind, chars = in_own_process(path, ext)
    assert took < LIMIT


def test_foreign_elements_do_not_pile_up():
    xml = ("<sst>" + "<x><y/></x>" * 100_000 + "<si><t>a</t></si></sst>").encode()
    tracemalloc.start()
    stream = hub_files.PartStream(hub_files.OfficeParts(None), io.BytesIO(xml))
    found = [el[0].text for el in hub_files._elements(stream, "si")]
    peak = tracemalloc.get_traced_memory()[1]
    tracemalloc.stop()
    assert found == ["a"] and peak < 4_000_000


def test_elements_keep_order_across_read_chunks():
    """iterparse отдаёт события пачками по 16 КБ: чистка родителя задевает уже построенных соседей, они не должны пропасть."""
    xml = ("<sst>" + "".join(f"<x/><si><t>{i}</t><r><t>б</t></r></si>" for i in range(5000)) + "</sst>").encode()
    stream = hub_files.PartStream(hub_files.OfficeParts(None), io.BytesIO(xml))
    found = ["".join(t.text for t in el.iter("t")) for el in hub_files._elements(stream, "si")]
    assert found == [f"{i}б" for i in range(5000)]


def test_docx_nested_paragraph_goes_into_the_outer_one(tmp_path):
    body = "<w:p><w:t>A</w:t><w:pict><w:p><w:t>B</w:t></w:p></w:pict><w:t>C</w:t></w:p><w:p/><w:p><w:t>D</w:t></w:p>"
    path = office(tmp_path / "a.docx", {"word/document.xml": f'<d xmlns:w="urn:w">{body}</d>'})
    assert hub_files.extract_text(path, ".docx")[0] == "ABC\n\nD"


def test_docx_keeps_paragraphs_across_read_chunks(tmp_path):
    body = "".join(f"<w:p><w:r><w:t>а{i}</w:t></w:r><w:r><w:t>б</w:t></w:r></w:p>" for i in range(5000))
    path = office(tmp_path / "a.docx", {"word/document.xml": f'<d xmlns:w="urn:w">{body}</d>'})
    assert hub_files.extract_text(path, ".docx")[0] == "\n".join(f"а{i}б" for i in range(5000))


def test_docx_broken_after_a_paragraph_keeps_both_parts(tmp_path):
    path = office(tmp_path / "a.docx", {"word/document.xml": '<d xmlns:w="urn:w"><w:p><w:t>один</w:t></w:p><w:p><w:t>два</w:t><w:t>'})
    assert hub_files.extract_text(path, ".docx")[0] == "один\nдва"


def test_docx_events_are_counted_per_event(tmp_path, monkeypatch):
    path = office(tmp_path / "a.docx", {"word/document.xml": "<d>" + "<a/>" * 2000 + "</d>"})
    monkeypatch.setattr(hub_files, "MAX_OFFICE_EVENTS", 100)
    assert "событий" in hub_files.extract_text(path, ".docx")[2]


@pytest.mark.parametrize("ext, parts", [(".docx", {"word/document.xml": OFFICE_PART[".docx"][1] % "текст"}), (".xlsx", {"xl/sharedStrings.xml": "<sst><si><t>a</t></si></sst>", "xl/worksheets/sheet1.xml": "<worksheet><row><c><v>1</v></c></row></worksheet>"}),
                                        (".pptx", {"ppt/slides/slide1.xml": slide("текст")}), (".docx", {"word/document.xml": ENTITY + "<d/>"}), (".xlsx", {"xl/worksheets/sheet1.xml": "<worksheet>"})])
def test_parsed_file_can_be_deleted_at_once(tmp_path, ext, parts):
    """iterparse держит поток части в цикле ссылок: без явного закрытия файл занят до сборщика, а FileStore.delete молча оставил бы его на диске."""
    path = office(tmp_path / f"a{ext}", parts)
    gc.disable()
    try:
        hub_files.extract_text(path, ext)
        os.unlink(path)
    finally:
        gc.enable()


def test_docx_size_is_counted_once(tmp_path, monkeypatch):
    path = office(tmp_path / "a.docx", {"word/document.xml": '<d xmlns:w="urn:w"><w:p><w:t>текст</w:t></w:p>' + " " * 5000 + "</d>"})
    monkeypatch.setattr(hub_files, "MAX_OFFICE_TOTAL", 7000)
    assert hub_files.extract_text(path, ".docx")[0] == "текст"


def test_docx_tree_does_not_stay_in_memory(tmp_path):
    path = office(tmp_path / "a.docx", {"word/document.xml": '<d xmlns:w="urn:w">' + "<w:r><w:x/></w:r>" * 100_000 + "<w:p><w:t>a</w:t></w:p></d>"})
    tracemalloc.start()
    text = hub_files.extract_text(path, ".docx")[0]
    peak = tracemalloc.get_traced_memory()[1]
    tracemalloc.stop()
    assert text == "a" and peak < 4_000_000


def test_nested_shared_string_is_one_string(tmp_path):
    """Вложенный <si> не сдвигает номера строк: иначе ячейка показала бы чужой текст, а обход внутренних <si> снова стал бы n²."""
    shared = "<sst><si><t>внеш</t><si><t>вну</t></si></si><si><t>вторая</t></si></sst>"
    path = office(tmp_path / "a.xlsx", {"xl/sharedStrings.xml": shared, "xl/worksheets/sheet1.xml": '<worksheet><row><c t="s"><v>1</v></c></row></worksheet>'})
    assert hub_files.extract_text(path, ".xlsx")[0].endswith("вторая")


def test_prolog_check_stops_at_the_first_element():
    stream = hub_files.PartStream(hub_files.OfficeParts(None), io.BytesIO(b"<?xml version='1.0'?><!-- x --><a><b/></a>"))
    assert stream.prolog
    stream.read(1000)
    assert stream.prolog is None


@pytest.mark.parametrize("xml", ["не xml вовсе", "<?xml bad?><a/>", '<?xml version="1.0" encoding="нет-такой"?><a/>'])
def test_prolog_check_leaves_broken_xml_to_the_parser(xml):
    stream = hub_files.PartStream(hub_files.OfficeParts(None), io.BytesIO(xml.encode()))
    assert stream.read(1000) == xml.encode() and stream.prolog is None


def test_docx_with_broken_prolog_gives_empty_text(tmp_path):
    path = office(tmp_path / "a.docx", {"word/document.xml": "не xml вовсе"})
    assert hub_files.extract_text(path, ".docx") == ("", "text", "")
