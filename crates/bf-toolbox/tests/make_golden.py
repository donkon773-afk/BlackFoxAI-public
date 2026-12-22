"""Снимает эталонные ответы с Python-пакета hub_toolbox: cases/*.json -> golden/*.json.

python make_golden.py <папка Python-хаба> [раздел ...]
Случай: {"tool": id, "args": {...}, "check": [...]}; файл — {"__file__": имя, "b64": ...} или {"__file__": имя, "text": ...}.
"check" — что сверять: "text", "table", "data", "files" (байты), "names" (имена файлов), "ok"; без него — всё, кроме байтов
архивов и документов, если указать "names". Ошибки сверяются по тексту всегда, если нет "check": ["ok"].
"""
import base64
import json
import sys
from pathlib import Path

here = Path(__file__).resolve().parent.parent
sys.path.insert(0, sys.argv[1])
from hub_toolbox import core, execute, runner  # noqa: E402


def unpack(v):
    if isinstance(v, dict) and "text" in v and "__file__" in v:
        v = {"__file__": v["__file__"], "b64": base64.b64encode(v["text"].encode("utf-8")).decode()}
    if isinstance(v, list):
        return [unpack(x) for x in v]
    return runner._unpack(v)


def run(case):
    try:
        r = execute(case["tool"], {k: unpack(v) for k, v in case["args"].items()})
    except core.ToolError as e:
        return {"ok": False, "error": str(e)}
    except Exception as e:  # noqa: BLE001 - так же отвечает рабочий процесс Python
        return {"ok": False, "error": "Не удалось обработать: %s: %s" % (type(e).__name__, str(e)[:300])}
    a = {"ok": True, "text": r.text, "data": r.data,
         "files": [{"name": n, "b64": base64.b64encode(b).decode("ascii")} for n, b in r.files]}
    if r.table:
        a["table"] = {"columns": list(r.table[0]), "rows": [list(x) for x in r.table[1]]}
    return json.loads(json.dumps(a, ensure_ascii=False, default=str))


for path in sorted((here / "cases").glob("*.json")):
    if sys.argv[2:] and path.stem not in sys.argv[2:]:
        continue
    out = [dict(c, want=run(c)) for c in json.loads(path.read_text("utf-8"))]
    (here / "golden" / path.name).write_text(json.dumps(out, ensure_ascii=False, indent=1) + "\n", "utf-8", newline="\n")
    print(path.stem, len(out), "ошибок:", sum(not c["want"]["ok"] for c in out))
