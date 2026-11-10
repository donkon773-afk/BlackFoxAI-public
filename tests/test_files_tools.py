"""Файлы в чате (B16) и «Агент ПК» (B17) — без живой LLM: хаб-копия + локальный агент."""
import base64
import os
import sys
import zipfile
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT))

import hub_files                                # noqa: E402


def _b64(b):
    return base64.b64encode(b).decode()


def test_upload_text_and_download(hub):
    st, r = hub["user"].call("/api/files/upload", {"name": "notes.txt", "data": _b64("Привет, файл\n".encode())})
    assert st == 200 and r["file"]["kind"] == "text" and r["file"]["chars"] > 0, r
    fid = r["file"]["id"]
    st, body = hub["user"].call(f"/api/files/get?id={fid}", raw=True)
    assert st == 200 and "Привет".encode() in body
    st, r = hub["anon"].call(f"/api/files/get?id={fid}", raw=True)
    assert st == 401                                   # без входа файлы не отдаются
    st, r = hub["user"].call("/api/files/list", {})
    assert any(f["id"] == fid for f in r["files"])


@pytest.mark.parametrize("raw", [b"line1\r\nline2\r\n", "кодировка cp1251\r\n".encode("cp1251"), bytes(range(1, 256)) * 3, b"lf only\n", b"\xef\xbb\xbfbom\r\n"])
def test_uploaded_txt_stays_byte_for_byte(hub, raw):
    st, r = hub["user"].call("/api/files/upload", {"name": "orig.txt", "data": _b64(raw)})
    assert st == 200, r
    st, body = hub["user"].call("/api/files/get?id=" + r["file"]["id"], raw=True)
    assert st == 200 and body == raw


def test_store_keeps_original_and_text_apart(tmp_path):
    store = hub_files.FileStore(tmp_path)
    raw = "строка\r\nвторая\r\n".encode("cp1251")
    fid = store.add("a.txt", raw)["id"]
    assert (tmp_path / f"{fid}.txt").read_bytes() == raw and store.path(fid).read_bytes() == raw
    assert store.text(fid) == "строка\r\nвторая\r\n"
    assert store.text(store.add("b.md", b"x\r\ny\n")["id"]) == "x\r\ny\n"
    store.delete(fid)
    assert not list(tmp_path.glob(fid + "*"))


def test_files_from_before_the_split_keep_working(tmp_path):
    """Старый файл: текст лежит в <fid>.txt, у вложения .txt там же оригинал. Миграции нет, чтение и удаление идут по старому имени."""
    store = hub_files.FileStore(tmp_path)
    meta = {"name": "x", "size": 1, "kind": "text", "chars": 1, "note": "", "thread_id": "", "owner_id": "", "owner_name": "", "ts": "2026-01-01T00:00:00"}
    store.index["oldmd"] = dict(meta, id="oldmd", ext=".md")
    store.index["oldtxt"] = dict(meta, id="oldtxt", ext=".txt")
    store.index["olddoc"] = dict(meta, id="olddoc", ext=".docx")
    (tmp_path / "oldmd.md").write_bytes(b"# raw")
    (tmp_path / "oldmd.txt").write_text("извлечено\n", encoding="utf-8")
    (tmp_path / "oldtxt.txt").write_text("старый текст\n", encoding="utf-8")
    (tmp_path / "olddoc.docx").write_bytes(b"PK")
    assert store.text("oldmd") == "извлечено\n" and store.path("oldmd").read_bytes() == b"# raw"
    assert store.text("oldtxt") == "старый текст\n" and store.path("oldtxt").name == "oldtxt.txt"
    assert store.text("olddoc") == "" and store.text("нет такого") == ""
    block = hub_files.files_block(store, [{"id": "oldmd"}])
    assert "извлечено" in block
    for fid in ("oldmd", "oldtxt", "olddoc"):
        store.delete(fid)
    assert [p.name for p in tmp_path.iterdir() if p.name != "index.json"] == []


def test_upload_docx_xlsx(hub, tmp_path):
    docx = tmp_path / "t.docx"
    with zipfile.ZipFile(docx, "w") as z:
        z.writestr("word/document.xml", '<w:document xmlns:w="x"><w:body><w:p><w:r><w:t>Абзац один</w:t></w:r></w:p></w:body></w:document>')
    st, r = hub["admin"].call("/api/files/upload", {"name": "t.docx", "data": _b64(docx.read_bytes())})
    assert st == 200 and "Абзац один" in r["preview"]
    xlsx = tmp_path / "t.xlsx"
    with zipfile.ZipFile(xlsx, "w") as z:
        z.writestr("xl/sharedStrings.xml", '<sst xmlns="x"><si><t>Итого</t></si></sst>')
        z.writestr("xl/worksheets/sheet1.xml", '<worksheet xmlns="x"><sheetData><row><c t="s"><v>0</v></c><c><v>5</v></c></row></sheetData></worksheet>')
    st, r = hub["admin"].call("/api/files/upload", {"name": "t.xlsx", "data": _b64(xlsx.read_bytes())})
    assert st == 200 and "Итого\t5" in r["preview"]


def test_upload_limits(hub):
    st, r = hub["user"].call("/api/files/upload", {"name": "x.bin", "data": "!!!notbase64"})
    assert st in (400, 200)                            # мусор либо отвергается, либо сохраняется как бинарный
    st, r = hub["user"].call("/api/files/upload", {"name": "", "data": ""})
    assert st == 400


def test_delete_foreign_file_forbidden(hub):
    st, r = hub["admin"].call("/api/files/upload", {"name": "a.txt", "data": _b64(b"hi")})
    fid = r["file"]["id"]
    st, r = hub["user"].call("/api/files/delete", {"id": fid})
    assert st == 403
    st, r = hub["admin"].call("/api/files/delete", {"id": fid})
    assert st == 200


def test_parse_tool_calls_and_block():
    os.environ.setdefault("BLACKFOX_DATA", str(ROOT / "tests" / "_tmpdata"))
    import hub_files
    import hub_server as hs
    calls = hs.parse_tool_calls("текст\n```run:powershell@pc_primary\nGet-Date\n```\n```run:bash@macbook\nuname -a\n```\n```run:pwsh\n$x\n```")
    assert [c["shell"] for c in calls] == ["powershell", "bash", "powershell"]
    assert calls[0]["node"] == "pc_primary" and calls[0]["command"] == "Get-Date" and calls[2]["node"] == ""
    assert hs.parse_tool_calls("```powershell\nGet-Date\n```") == []      # обычный код — не команда
    txt = hs.tool_result_text({"node_name": "N", "shell": "powershell", "exit_code": 0, "output": "ok", "denied": True})
    assert "отклонена" in txt and "Не повторяй" in txt
    store = hub_files.FileStore(ROOT / "tests" / "_tmpdata" / "files")
    m = store.add("a.txt", ("x" * 100).encode())
    blk = hub_files.files_block(store, [m], per_file_chars=10, total_chars=100)
    assert "обрезано" in blk and "a.txt" in blk


def test_tools_admin_only(hub):
    st, r = hub["user"].call("/api/execute", {"prompt": "x", "target_node": "pc_primary", "tools": True})
    assert st == 403
    st, r = hub["user"].call("/api/tools/exec", {"node_key": "pc_primary", "command": "dir"})
    assert st == 403


def test_tools_exec_requires_node_flag_then_runs(hub):
    st, r = hub["admin"].call("/api/tools/exec", {"node_key": "pc_primary", "command": "Write-Output ping"})
    assert st == 403                                                       # exec_enabled выключен по умолчанию
    st, r = hub["admin"].call("/api/node/update", {"node_key": "pc_primary", "exec_enabled": True})
    assert st == 200 and r["node"]["exec_enabled"] is True
    st, r = hub["admin"].call("/api/tools/exec", {"node_key": "pc_primary", "command": "Write-Output ping; exit 0"})
    assert st == 200 and r["result"]["ok"] and "ping" in r["result"]["output"]["stdout"], r
    st, r = hub["admin"].call("/api/tools/exec", {"node_key": "pc_primary", "command": "exit 7"})
    assert r["result"]["ok"] is False and r["result"]["output"]["exit_code"] == 7
    st, r = hub["admin"].call("/api/security/audit", {})
    assert any(e.get("event") == "tool_exec" for e in (r.get("events") or r.get("audit") or []))
    hub["admin"].call("/api/node/update", {"node_key": "pc_primary", "exec_enabled": False})


def test_approve_unknown_call(hub):
    st, r = hub["admin"].call("/api/tools/approve", {"call_id": "nope", "approve": True})
    assert st == 404


OFFICE_PARTS = [(".docx", "word/document.xml", "<w:document xmlns:w='w'><w:p><w:t>привет</w:t></w:p></w:document>"),
                (".xlsx", "xl/worksheets/sheet1.xml", "<worksheet><row><c><v>привет</v></c></row></worksheet>"),
                (".xlsx", "xl/sharedStrings.xml", "<sst><si><t>привет</t></si></sst>"),
                (".pptx", "ppt/slides/slide1.xml", "<sld><t>привет</t></sld>")]


@pytest.mark.parametrize("ext, part, xml", OFFICE_PARTS)
@pytest.mark.parametrize("method", [zipfile.ZIP_BZIP2, zipfile.ZIP_LZMA])
def test_office_part_with_unbounded_method_is_not_unpacked(tmp_path, monkeypatch, ext, part, xml, method):
    """BZIP2 и LZMA zipfile распаковывает без предела: docx на 917 байт давал 2 ГБ в памяти раньше любого счёта байт."""
    path = tmp_path / ("a" + ext)
    with zipfile.ZipFile(path, "w", method) as z:
        z.writestr(part, xml)
    unpacked, real = [], hub_files.PartStream.read
    monkeypatch.setattr(hub_files.PartStream, "read", lambda self, size: unpacked.append(size) or real(self, size))
    text, kind, note = hub_files.extract_text(path, ext)
    assert not text and kind == "binary" and "метод сжатия" in note and not unpacked


@pytest.mark.parametrize("ext, part, xml", OFFICE_PARTS[:2] + OFFICE_PARTS[3:])
@pytest.mark.parametrize("method", [zipfile.ZIP_STORED, zipfile.ZIP_DEFLATED])
def test_office_part_with_bounded_method_is_read(tmp_path, ext, part, xml, method):
    path = tmp_path / ("a" + ext)
    with zipfile.ZipFile(path, "w", method) as z:
        z.writestr(part, xml)
    assert "привет" in hub_files.extract_text(path, ext)[0]


def test_user_upload_of_unbounded_docx_gets_a_note(hub, tmp_path):
    path = tmp_path / "bomb.docx"
    with zipfile.ZipFile(path, "w", zipfile.ZIP_BZIP2) as z:
        z.writestr("word/document.xml", OFFICE_PARTS[0][2])
    st, r = hub["user"].call("/api/files/upload", {"name": "bomb.docx", "data": _b64(path.read_bytes())})
    assert st == 200 and r["file"]["chars"] == 0 and "метод сжатия" in r["file"]["note"], r
