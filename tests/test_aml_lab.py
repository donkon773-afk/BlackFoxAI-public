"""test-lab: консилиум узлов с замечаниями кадрами AML/2 (aml_lab.py + TaskRunner._lab_worker).

Разбор ответов моделей проверяется напрямую; полный цикл «черновики → кадры →
итог» и A/B с прозой — на изолированной копии хаба (фикстура hub) с поддельными
моделями на локальном HTTP-сервере. Живой хаб и настоящие узлы не используются.
"""
import http.server
import json
import re
import sys
import threading
import time
from pathlib import Path

import pytest

sys.path.insert(0, str(Path(__file__).resolve().parent.parent))

import aml_lab  # noqa: E402
from aml_codec import AMLCodec  # noqa: E402

OPTS = aml_lab.normalize({})


# ---------------------------------------------------------------------------
# Разбор ответа модели и сборка кадров
# ---------------------------------------------------------------------------
def test_valid_answer_becomes_decodable_frames():
    text = '*ACC:#D2\n*REJ:#D3|rs:FACT\nSUM:"D3 путает ""версии""; D2 полнее"\nNXT:"основа D2"'
    p = aml_lab.parse(text, "D1", ["D2", "D3"], OPTS)
    assert p["valid"] and p["strict"], p
    assert p["verdicts"] == {"D2": ("ACC", ""), "D3": ("REJ", "FACT")}
    assert p["sum"] == 'D3 путает "версии"; D2 полнее'
    frames, errors, seq = aml_lab.build_frames(p, "lab-t1", "pc_primary", "mac", 0, 1790000000000, 60000)
    assert not errors and seq == 3 and len(frames) == 3
    bodies = [AMLCodec.decode(w) for w in frames]
    assert [b["kind"] for b in bodies] == ["result", "result", "handoff"]
    assert bodies[1]["body"]["reason"]["code"] == "FACT"
    assert bodies[2]["body"]["summary"] == p["sum"] and bodies[2]["sender"] == "pc_primary"


def test_missing_verdict_and_sum_are_errors():
    p = aml_lab.parse("*ACC:#D2", "D1", ["D2", "D3"], OPTS)
    assert not p["valid"]
    assert "нет вердикта для D3" in p["errors"] and "нет строки SUM" in p["errors"]


def test_own_draft_verdict_dropped_and_junk_is_not_strict():
    text = 'Вот мой ответ:\n```\n*ACC:#D1\n*ACC:#D2\nSUM:"ок"\n```'
    p = aml_lab.parse(text, "D1", ["D2"], OPTS)
    assert p["valid"] and not p["strict"], p         # кадр собран, но вокруг мусор
    assert p["verdicts"] == {"D2": ("ACC", "")}
    assert any("своему черновику" in n for n in p["notes"])


def test_comment_after_verdict_accepted_but_not_strict():
    # так писала qwen9b в первом живом прогоне: пояснение из подсказки после вердикта
    text = '*ACC:#D2          — черновик годится как основа итога\nSUM:"ок"'
    p = aml_lab.parse(text, "D1", ["D2"], OPTS)
    assert p["valid"] and not p["strict"] and p["verdicts"] == {"D2": ("ACC", "")}


def test_contradictory_verdicts_rejected_duplicates_tolerated():
    p = aml_lab.parse('*ACC:#D2\n*REJ:#D2|rs:FACT\nSUM:"x"', "D1", ["D2"], OPTS)
    assert not p["valid"] and "противоречивые вердикты для D2" in p["errors"]
    p = aml_lab.parse('*ACC:#D2\n*ACC:#D2\nSUM:"x"', "D1", ["D2"], OPTS)
    assert p["valid"]


def test_two_rejects_with_different_reasons_are_one_verdict():
    # тест 5 (01.10): gemma-26b дала две причины для D2 — кадр ушёл в прозу как «противоречивый»
    p = aml_lab.parse('*REJ:#D2|rs:FACT\n*REJ:#D2|rs:LOGIC\nSUM:"x"', "D1", ["D2"], OPTS)
    assert p["valid"] and p["strict"] and p["verdicts"] == {"D2": ("REJ", "FACT")}
    assert "для D2 ещё причина OTHER — в кадр взята FACT" in p["notes"], "B40: прежний LOGIC сводится к OTHER"
    frames, errors, _ = aml_lab.build_frames(p, "s", "a", "b", 0, 1, 60000)
    assert not errors and len(frames) == 2
    p = aml_lab.parse('*REJ:#D2\n*REJ:#D2|rs:MISS\nSUM:"x"', "D1", ["D2"], OPTS)
    assert p["valid"] and p["verdicts"] == {"D2": ("REJ", "MISS")} and not p["notes"]


def test_prompt_lists_exactly_the_other_drafts():
    text = aml_lab.critique_prompt("Вопрос?", [("D1", "A", "раз"), ("D2", "B", "два"), ("D3", "C", "три")], "D2", OPTS)
    assert "Оцени ровно эти черновики: D1, D3 —" in text and "Свой черновик D2 не оценивай" in text
    assert "--- D2 (ТВОЙ): B ---" in text


def test_unknown_draft_and_verdict_only_format():
    opts = aml_lab.normalize({"format": "res"})
    p = aml_lab.parse("*REJ:#D2|rs:MISS\n*ACC:#D9", "D1", ["D2"], opts)
    assert p["errors"] == ["нет черновика D9"]
    p = aml_lab.parse("*REJ:#D2|rs:MISS", "D1", ["D2"], opts)
    assert p["valid"], "в формате «только вердикты» SUM не нужен"


def test_long_sum_is_truncated_not_rejected():
    opts = aml_lab.normalize({"sum_chars": 60})
    p = aml_lab.parse('*ACC:#D2\nSUM:"' + "а" * 200 + '"', "D1", ["D2"], opts)
    assert p["valid"] and len(p["sum"]) == 61 and p["sum"].endswith("…")


def test_normalize_clamps_and_rejects_unknown_values():
    s = aml_lab.normalize({"format": "xml", "retries": 9, "sum_chars": "5", "ttl_ms": 999999, "evil": 1})
    assert s["format"] == "res_sum" and s["retries"] == 2 and s["sum_chars"] == 60 and s["ttl_ms"] == 60000
    assert "evil" not in s


def test_lab_default_sum_chars_matches_measured_setting():
    assert aml_lab.normalize({})["sum_chars"] == 400


def test_clip_marks_truncation_and_lab_limits():
    assert aml_lab.clip("коротко", 10) == "коротко"
    assert aml_lab.clip("x" * 25, 10) == "x" * 10 + "\n[обрезано: показано 10 из 25 символов]"
    s = aml_lab.normalize({})
    assert (s["draft_chars"], s["critique_chars"]) == (8000, 3000)
    s = aml_lab.normalize({"draft_chars": 10, "critique_chars": 99999})
    assert (s["draft_chars"], s["critique_chars"]) == (500, 8000)


def test_lab_reason_codes_keep_style_separate_from_rejection():
    assert set(aml_lab.REASONS) == {"FACT", "UNSAFE", "MISS", "OTHER"}


def test_style_only_objection_does_not_reject_a_draft():
    parsed = aml_lab.parse('*REJ:#D2|rs:STYLE\nSUM:"верно, но длинно"', "D1", ["D2"], OPTS)
    assert parsed["valid"] and parsed["verdicts"] == {"D2": ("ACC", "")}
    assert any("STYLE" in note for note in parsed["notes"])


def test_moderator_block_frames_and_decoded():
    p = aml_lab.parse('*REJ:#D2|rs:LOGIC\nSUM:"вывод не следует"\nNXT:"взять таблицу"', "D1", ["D2"], OPTS)
    frames, _, _ = aml_lab.build_frames(p, "lab-x", "a", "m", 0, 1, 60000)
    e = {"node_name": "Узел A", "valid": True, "frames": frames, **{k: p[k] for k in ("verdicts", "sum", "next")}}
    fb = {"node_name": "Узел B", "frames": [], "fallback_text": "прозой: всё хорошо"}
    raw = aml_lab.moderator_block([e, fb], "frames")
    assert raw.startswith("Замечания участников пришли кадрами AML/2") and "!AML:2|RES|lab-x|a→m" in raw and "прозой: всё хорошо" in raw
    dec = aml_lab.moderator_block([e, fb], "decoded")
    assert "D2: Узел A: изъян (другой существенный изъян)" in dec and "взять в итог: взять таблицу" in dec and "!AML" not in dec


@pytest.mark.xfail(strict=True, reason="B40: decoded must ignore verdicts from invalid frames after prose fallback")
def test_decoded_moderator_input_excludes_invalid_frame_verdicts():
    accepted = {"node_name": "Принятый", "valid": True,
                "verdicts": {"D1": ("ACC", "")}, "sum": "проверено"}
    rejected = [{"node_name": f"Отклонённый {i}", "valid": False,
                 "verdicts": {"D1": ("REJ", "FACT")}, "sum": "из отклонённого кадра",
                 "fallback_text": f"замечание прозой {i}"} for i in (1, 2)]
    block = aml_lab.moderator_block([accepted, *rejected], "decoded")
    assert "D1: Принятый: годится" in block
    assert "Отклонённый 1: изъян" not in block and "Отклонённый 2: изъян" not in block
    assert "из отклонённого кадра" not in block
    assert all(f"замечание прозой {i}" in block for i in (1, 2))


# ---------------------------------------------------------------------------
# Полный цикл на копии хаба с поддельными моделями
# ---------------------------------------------------------------------------
MARKER = "WATCHDOG_MARKER_42"      # строка из приложенного файла: модель «видит» файл, если она есть в промпте


class FakeLLM(http.server.BaseHTTPRequestHandler):
    """OpenAI-совместимый /v1/chat/completions. model=good пишет верные кадры, model=bad — нет."""

    draft_probe_calls = []

    def log_message(self, *a):
        pass

    def answer(self, model, messages):
        if model == "think":
            return ""                    # всё ушло в размышления: см. do_POST
        last = messages[-1]["content"]
        if "Оцени ЧУЖИЕ черновики" in last or "Кадр не принят" in last:
            if model in ("bad", "mute"):
                return "Мне кажется, оба черновика неплохие, но можно лучше."
            prompt = next(m["content"] for m in messages if "Оцени ЧУЖИЕ черновики" in m["content"])
            others = re.search(r"Оцени ровно эти черновики: ([D\d, ]+) —", prompt).group(1).split(", ")
            if "B42_PROVENANCE" in prompt:
                verdict = "*REJ:#D2|rs:FACT" if model == "good" else "*ACC:#D1"
                return verdict + '\nSUM:"0.96 GiB"\nNXT:"взять D1"'
            if "B42_QUORUM" in prompt:
                verdict = "REJ" if model == "obey" else "ACC"
                return "\n".join(f"*{verdict}:#{d}" + ("|rs:FACT" if verdict == "REJ" else "") for d in others) + '\nSUM:"проверить факты"'
            seen = "файл виден" if MARKER in prompt else "не хватает примера"
            return "\n".join(f"*REJ:#{d}|rs:MISS" for d in others) + f'\nSUM:"{seen}"\nNXT:"добавить пример"'
        if "Ты участвуешь в обсуждении" in last:
            if model == "mute":
                return ""                # неверный AML и пустая проза: переход в прозу не удался
            return ("Замечания (файл виден). " if MARKER in last else "") + "Замечания: в чужом ответе не хватает примера, стоит его добавить. " * 3
        if "Составь окончательный ответ" in last:
            if model == "inspect":
                return json.dumps({"system": "\n".join(m["content"] for m in messages if m["role"] == "system"),
                                   "user": last}, ensure_ascii=False)
            if "NUMERIC_ORACLE_HIDDEN" in last:
                leaked = "7654321" in "\n".join(str(m.get("content", "")) for m in messages)
                return '{"probe": 0}' if leaked else '{"probe": 7654321}'
            if "NUMERIC_JSON_PASS" in last:
                return '{"kv_gib": 1.5, "total_gib": 8.5}'
            if "NUMERIC_JSON_FAIL" in last:
                return '{"kv_gib": 0.96, "total_gib": 8.5}'
            return "Итоговый ответ консилиума." + (" Файл виден." if MARKER in last else "")
        if "B42_PROVENANCE" in last:
            return "KV = 1.5 GiB" if model == "good" else "KV = 0.96 GiB"
        if "B42_FIXED_NO_DRAFT_CALL" in last:
            FakeLLM.draft_probe_calls.append(model)
        return f"Черновик ответа от {model}." + (" Файл виден." if MARKER in last else "")

    def do_POST(self):
        body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        text = self.answer(body.get("model"), body["messages"])
        tokens = max(1, len(text) // 4)
        # think — думает всегда; ponder — думает, пока лимит мал (как qwen3.5-4b, игнорирующая reasoning_effort)
        # obey — думает, пока ей не передали reasoning_effort=none (как qwen3.5-9b)
        thinks = body.get("model") == "think" or (body.get("model") == "ponder" and body.get("max_tokens", 0) <= 300)             or (body.get("model") == "obey" and body.get("reasoning_effort") != "none")
        delta = {"reasoning_content": "Думаю, думаю… " * 50} if thinks else {"content": text}
        if body.get("stream"):
            self.send_response(200)
            self.send_header("Content-Type", "text/event-stream")
            self.end_headers()
            chunk = {"choices": [{"delta": delta}], "usage": {"completion_tokens": tokens}}
            self.wfile.write(f"data: {json.dumps(chunk, ensure_ascii=False)}\n\ndata: [DONE]\n\n".encode())
        else:
            out = json.dumps({"choices": [{"message": {"content": text}}], "usage": {"completion_tokens": tokens}}).encode()
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(out)))
            self.end_headers()
            self.wfile.write(out)


@pytest.fixture(scope="module")
def lab_nodes(hub):
    srv = http.server.ThreadingHTTPServer(("127.0.0.1", 0), FakeLLM)
    threading.Thread(target=srv.serve_forever, daemon=True).start()
    ep = f"http://127.0.0.1:{srv.server_address[1]}/v1/chat/completions"
    keys = []
    for name, model in (("lab good a", "good"), ("lab good b", "good"), ("lab bad", "bad"), ("lab think a", "think"), ("lab think b", "think"), ("lab ponder", "ponder"), ("lab obey", "obey"), ("lab mute", "mute")):
        st, r = hub["admin"].call("/api/node/add", {"name": name, "endpoint": ep, "model": model})
        assert st == 200, r
        keys.append(r["key"])
    yield keys
    for k in keys:
        hub["admin"].call("/api/node/delete", {"node_key": k})
    srv.shutdown()


@pytest.fixture(scope="module")
def lab_inspect(hub):
    srv = http.server.ThreadingHTTPServer(("127.0.0.1", 0), FakeLLM)
    threading.Thread(target=srv.serve_forever, daemon=True).start()
    ep = f"http://127.0.0.1:{srv.server_address[1]}/v1/chat/completions"
    st, result = hub["admin"].call("/api/node/add", {"name": "lab inspect", "endpoint": ep, "model": "inspect"})
    assert st == 200, result
    key = result["key"]
    yield key
    hub["admin"].call("/api/node/delete", {"node_key": key})
    srv.shutdown()


def run_lab(client, mode, nodes, aml=None, timeout=30, files=None, lab=True, extra=None):
    st, r = client.call("/api/threads/create", {"title": "Тест AML", "lab": lab})
    assert st == 200 and r["thread"]["lab"] is lab, r
    tid = r["thread"]["id"]
    body = {"thread_id": tid, "prompt": "Как измерить скорость модели?", "mode": mode,
            "council": {"nodes": nodes, "moderator": nodes[0], "rounds": 1}, "stream": True}
    if aml:
        body["aml"] = aml
    if files:
        body["files"] = files
    body.update(extra or {})
    st, r = client.call("/api/execute", body)
    assert st == 200, r
    t0 = time.time()
    while time.time() - t0 < timeout:
        st, r = client.call("/api/threads/" + tid)
        msgs = [m for m in r["thread"]["messages"] if m["role"] == "assistant"]
        if msgs and not r.get("busy") and all(m["status"] != "streaming" for m in msgs):
            return tid, r["thread"]
        time.sleep(0.3)
    raise AssertionError(f"test-lab не завершился: {r}")


def upload(client, name, text):
    import base64
    st, r = client.call("/api/files/upload", {"name": name, "data": base64.b64encode(text.encode()).decode()})
    assert st == 200, r
    return r["file"]["id"]


def test_aml_can_run_in_regular_chat(hub, lab_nodes):
    tid, thread = run_lab(hub["user"], "aml", list(lab_nodes[:2]), lab=False)
    assert not thread["lab"]
    answer = next(m for m in thread["messages"] if m.get("lab") == "aml")
    assert answer["status"] == "done", answer
    assert answer["lab_metrics"]["frames_valid"] == 2


def test_aml_gui_api_rejects_user_ab_and_nonvision_moderator(hub, lab_nodes):
    a, b = lab_nodes[:2]
    st, created = hub["user"].call("/api/threads/create", {"title": "GUI permissions"})
    assert st == 200
    body = {"thread_id": created["thread"]["id"], "prompt": "Открой тестовый сайт", "mode": "aml",
            "devmode": True, "gui_node": b, "target_node": a,
            "council": {"nodes": [a, b], "moderator": a}}
    st, response = hub["user"].call("/api/execute", body)
    assert st == 403 and "супер-админу" in response["message"]          # Bastion Э0b: Dev Mode запускает только супер-админ
    st, created = hub["admin"].call("/api/threads/create", {"title": "GUI gates"})
    assert st == 200
    body["thread_id"] = created["thread"]["id"]
    st, response = hub["admin"].call("/api/execute", dict(body, gui_node={"invalid": "node"}))
    assert st == 400 and "Неизвестный" in response["message"]
    st, response = hub["admin"].call("/api/execute", dict(body, mode="aml_ab"))
    assert st == 400 and "A/B" in response["message"]
    st, response = hub["admin"].call("/api/execute", body)
    assert st == 403 and "управляемого" in response["message"]
    st, response = hub["admin"].call("/api/node/update", {"node_key": b, "gui_enabled": True})
    assert st == 200, response
    try:
        st, response = hub["admin"].call("/api/execute", body)
        assert st == 400 and "vision" in response["message"], response
        st, response = hub["admin"].call("/api/threads/meta", {"thread_id": body["thread_id"], "gui_node": b})
        assert st == 200 and response["thread"]["gui_node"] == b
    finally:
        hub["admin"].call("/api/node/update", {"node_key": b, "gui_enabled": False})


def test_attached_file_reaches_every_stage_in_lab_ab(hub, lab_nodes):
    # живой прогон 24.09: node_watchdog.py был приложен, но консилиум подменял
    # сообщение с файлом одним текстом вопроса — модели файл не видели
    a, b, *_ = lab_nodes
    fid = upload(hub["user"], "node_watchdog.py", f"# {MARKER}\ndef f():\n    return 1\n")
    tid, t = run_lab(hub["user"], "aml_ab", [a, b], files=[fid])
    msgs = {m["lab"]: m for m in t["messages"] if m["role"] == "assistant"}
    for m in msgs.values():
        assert all(e["content"].endswith("Файл виден.") for e in m["discussion"] if e["kind"] == "draft"), m["discussion"]
        assert m["content"].endswith("Файл виден."), "модератор не видел файл"
    aml = [e for e in msgs["aml"]["discussion"] if e["kind"] == "aml"]
    assert all(e["valid"] and e["sum"] == "файл виден" for e in aml), aml
    prose = [e for e in msgs["prose"]["discussion"] if e["kind"] == "critique"]
    assert all(e["content"].startswith("Замечания (файл виден)") for e in prose), prose


def test_attached_file_reaches_regular_council(hub, lab_nodes):
    a, b, *_ = lab_nodes
    fid = upload(hub["user"], "notes.txt", f"{MARKER}\n")
    tid, t = run_lab(hub["user"], "council", [a, b], files=[fid], lab=False)
    [m] = [m for m in t["messages"] if m["role"] == "assistant"]
    assert m["content"].endswith("Файл виден.")
    assert all(e["content"].endswith("Файл виден.") for e in m["discussion"] if e["kind"] == "draft")


def test_reasoning_only_drafts_are_explained_not_silent(hub, lab_nodes):
    # живой случай 24.09: skill «Быстрый ответ» (700 ток) — qwen3.5 всё потратила на размышления
    a, _, _, think, think2, *_ = lab_nodes
    tid, t = run_lab(hub["user"], "aml", [a, think])
    [m] = [m for m in t["messages"] if m["role"] == "assistant"]
    d = {e["node_key"]: e for e in m["discussion"] if e["kind"] == "draft"}
    assert d[think]["status"] == "error" and "размышления" in d[think]["error"]
    assert m["lab_metrics"]["critique_skipped"] == "замечаний не было: черновиков с ответом 1 из 2"
    tid, t = run_lab(hub["user"], "aml_ab", [think, think2])
    msgs = [m for m in t["messages"] if m["role"] == "assistant"]
    assert len(msgs) == 2 and all(m["status"] == "error" and "Ни один узел не дал черновик" in m["error"] for m in msgs)


def test_thinking_model_gets_bigger_frame_limit_and_fair_prose(hub, lab_nodes):
    a, *_, ponder, _, _ = lab_nodes
    tid, t = run_lab(hub["user"], "aml_ab", [a, ponder])
    msgs = {m["lab"]: m for m in t["messages"] if m["role"] == "assistant"}
    e = next(e for e in msgs["aml"]["discussion"] if e["kind"] == "aml" and e["node_key"] == ponder)
    assert e["valid"] and e["retries"] == 1 and not e["fallback"], e
    assert any("лимит кадра поднят до 800 ток" in n for n in e["notes"]), e["notes"]
    prose = [e for e in msgs["prose"]["discussion"] if e["kind"] == "critique"]
    assert all(e["status"] == "done" and e["content"] for e in prose), prose


def test_lab_turns_reasoning_off_over_user_params_by_default(hub, lab_nodes):
    # 🎛 пользователя просит reasoning=high; test-lab по умолчанию всё равно выключает размышления
    a, *_, obey, _ = lab_nodes
    tid, t = run_lab(hub["user"], "aml", [a, obey], extra={"reasoning_effort": "high"})
    [m] = [m for m in t["messages"] if m["role"] == "assistant"]
    d = {e["node_key"]: e for e in m["discussion"] if e["kind"] == "draft"}
    assert d[obey]["status"] == "done" and d[obey]["content"], d[obey]
    assert t["aml"]["reasoning"] == "none"
    tid, t = run_lab(hub["user"], "aml", [a, obey], aml={"reasoning": "inherit"}, extra={"reasoning_effort": "high"})
    [m] = [m for m in t["messages"] if m["role"] == "assistant"]
    d = {e["node_key"]: e for e in m["discussion"] if e["kind"] == "draft"}
    assert d[obey]["status"] == "error" and "размышления" in d[obey]["error"]


def test_aml_council_frames_accepted(hub, lab_nodes):
    a, b, *_ = lab_nodes
    tid, t = run_lab(hub["user"], "aml", [a, b])
    [m] = [m for m in t["messages"] if m["role"] == "assistant"]
    assert m["lab"] == "aml" and m["status"] == "done" and m["content"] == "Итоговый ответ консилиума."
    crit = [e for e in m["discussion"] if e["kind"] == "aml"]
    assert len(crit) == 2 and all(e["valid"] and e["strict"] for e in crit), crit
    assert all(AMLCodec.decode(w) for e in crit for w in e["frames"])
    x = m["lab_metrics"]
    assert x["frames_valid"] == 2 and x["critique_calls"] == 2 and x["fallbacks"] == 0 and x["moderator_input_chars"] > 0
    assert t["aml"]["format"] == "res_sum", "настройки AML сохраняются в ветке"


def test_invalid_frames_retry_then_fall_back_to_prose(hub, lab_nodes):
    a, _, bad, *_ = lab_nodes
    tid, t = run_lab(hub["user"], "aml", [a, bad], aml={"retries": 1, "fallback": "prose"})
    [m] = [m for m in t["messages"] if m["role"] == "assistant"]
    by = {e["node_key"]: e for e in m["discussion"] if e["kind"] == "aml"}
    assert by[a]["valid"] and not by[bad]["valid"]
    assert by[bad]["retries"] == 1 and by[bad]["fallback"] and by[bad]["content"].startswith("Замечания:")
    assert m["lab_metrics"]["fallbacks"] == 1 and m["status"] == "done"


def test_empty_prose_fallback_is_not_counted(hub, lab_nodes):
    """B25 critic 02.10: fallbacks засчитывал переход в прозу, даже если проза пустая и модератор ничего не получил."""
    a, mute = lab_nodes[0], lab_nodes[-1]
    tid, t = run_lab(hub["user"], "aml", [a, mute], aml={"retries": 0, "fallback": "prose"})
    [m] = [m for m in t["messages"] if m["role"] == "assistant"]
    by = {e["node_key"]: e for e in m["discussion"] if e["kind"] == "aml"}
    assert by[mute]["fallback_tried"] and not by[mute]["fallback"] and not by[mute].get("fallback_text")
    assert m["lab_metrics"]["fallbacks"] == 0


def test_each_run_in_thread_gets_own_aml_session(hub, lab_nodes):
    """B25 critic 02.10: два запуска в одной ветке давали кадры с одинаковыми session/seq/id."""
    a, b = lab_nodes[0], lab_nodes[1]
    tid, _ = run_lab(hub["user"], "aml", [a, b])
    body = {"thread_id": tid, "prompt": "И ещё раз?", "mode": "aml", "council": {"nodes": [a, b], "moderator": a, "rounds": 1}, "stream": True}
    assert hub["user"].call("/api/execute", body)[0] == 200
    for _ in range(100):
        st, r = hub["user"].call("/api/threads/" + tid)
        msgs = [m for m in r["thread"]["messages"] if m["role"] == "assistant"]
        if len(msgs) == 2 and not r.get("busy") and all(m["status"] != "streaming" for m in msgs):
            break
        time.sleep(0.3)
    sessions = []
    for m in msgs:
        frames = "\n".join("\n".join(e.get("frames") or []) for e in m["discussion"] if e["kind"] == "aml")
        sessions.append(set(re.findall(r"!AML:2\|\w+\|([^|]+)\|", frames)))
    assert all(len(x) == 1 for x in sessions) and sessions[0] != sessions[1], sessions


def test_ab_mode_compares_prose_and_aml_on_same_drafts(hub, lab_nodes):
    a, b, *_ = lab_nodes
    tid, t = run_lab(hub["user"], "aml_ab", [a, b])
    msgs = {m["lab"]: m for m in t["messages"] if m["role"] == "assistant"}
    assert set(msgs) == {"prose", "aml"}
    drafts = lambda m: [e["content"] for e in m["discussion"] if e["kind"] == "draft"]
    assert drafts(msgs["prose"]) == drafts(msgs["aml"]), "черновики у обоих вариантов общие"
    assert [e["kind"] for e in msgs["prose"]["discussion"] if e["kind"] != "draft"] == ["critique", "critique"]
    ab = msgs["aml"]["ab"]
    assert ab["prose"]["critique_tokens"] > ab["aml"]["critique_tokens"] > 0


def test_lab_moderator_is_separate_from_critics(hub, lab_nodes):
    a, b, moderator, *_ = lab_nodes
    _, thread = run_lab(hub["user"], "aml", [a, b],
                        extra={"council": {"nodes": [a, b], "moderator": moderator, "rounds": 1}})
    [answer] = [m for m in thread["messages"] if m["role"] == "assistant"]
    assert answer["status"] == "done"
    assert answer["node_key"] == moderator
    assert [p["key"] for p in answer["participants"]] == [a, b]
    assert {e["node_key"] for e in answer["discussion"]} == {a, b}


@pytest.mark.xfail(strict=True, reason="B40: the effective moderator must be separate from participants")
@pytest.mark.parametrize("mode", ["aml", "aml_ab"])
def test_lab_never_uses_participant_as_moderator(hub, lab_nodes, mode):
    a, b, *_ = lab_nodes
    st, created = hub["user"].call("/api/threads/create", {"title": "Раздельные роли", "lab": True})
    assert st == 200, created
    st, result = hub["user"].call("/api/execute", {
        "thread_id": created["thread"]["id"], "prompt": "Проверь черновики", "mode": mode,
        "council": {"nodes": [a, b], "moderator": a, "rounds": 1},
    })
    if st == 400:
        assert result.get("status") == "error", result
        return
    assert st == 200, result
    tid = created["thread"]["id"]
    for _ in range(100):
        _, response = hub["user"].call("/api/threads/" + tid)
        answers = [m for m in response["thread"]["messages"] if m["role"] == "assistant"]
        if answers and not response.get("busy") and all(m["status"] != "streaming" for m in answers):
            break
        time.sleep(0.3)
    assert answers and all(m["node_key"] not in (a, b) for m in answers), answers


def test_aml_moderator_is_told_to_take_values_from_acc_draft(hub, lab_nodes, lab_inspect):
    a, b = lab_nodes[0], lab_nodes[6]
    moderator = lab_inspect
    _, thread = run_lab(hub["user"], "aml", [a, b],
                        extra={"prompt": "B42_PROVENANCE", "council": {"nodes": [a, b], "moderator": moderator, "rounds": 1}})
    [answer] = [m for m in thread["messages"] if m["role"] == "assistant"]
    instructions = json.loads(answer["content"])
    prompt = instructions["system"] + "\n" + instructions["user"]
    assert "KV = 1.5 GiB" in prompt and "0.96 GiB" in prompt
    assert any(e.get("verdicts", {}).get("D1") == ["ACC", ""] for e in answer["discussion"] if e["kind"] == "aml")
    assert re.search(r"(?:числ\w*|факт\w*).{0,180}(?:ACC|принят\w*)", prompt, re.I | re.S)
    assert re.search(r"SUM.{0,180}(?:не |нельзя |не должны ).{0,100}(?:менять|переписывать|подменять)", prompt, re.I | re.S)


def test_aml_moderator_is_told_single_rejection_is_advisory(hub, lab_nodes, lab_inspect):
    a, b, c, d = lab_nodes[0], lab_nodes[1], lab_nodes[5], lab_nodes[6]
    moderator = lab_inspect
    _, thread = run_lab(hub["user"], "aml", [a, b, c, d],
                        extra={"prompt": "B42_QUORUM", "council": {"nodes": [a, b, c, d], "moderator": moderator, "rounds": 1}})
    [answer] = [m for m in thread["messages"] if m["role"] == "assistant"]
    votes = [e["verdicts"]["D1"][0] for e in answer["discussion"] if e["kind"] == "aml" and "D1" in e.get("verdicts", {})]
    assert sorted(votes) == ["ACC", "ACC", "REJ"]
    prompt = "\n".join(json.loads(answer["content"]).values())
    assert re.search(r"(?:кворум|большинств\w*).{0,180}(?:REJ|отклон\w*)|(?:REJ|отклон\w*).{0,180}(?:кворум|большинств\w*)", prompt, re.I | re.S)
    assert re.search(r"(?:одиночн\w*|один\s+REJ).{0,180}(?:совещательн\w*|не\s+отклон\w*)", prompt, re.I | re.S)


def test_truncated_drafts_and_critiques_are_marked_and_counted(hub, lab_nodes, lab_inspect):
    # B38: тест 5 (01.10) — черновик 8497 симв. ушёл обрезанным до 3500 без пометки, а вход модератора
    # прозой упирался в critique_chars, и A/B по нему не сравнить
    a, b = lab_nodes[0], lab_nodes[1]
    fixed = {"D1": "Длинный черновик. " * 100, "D2": "Короткий черновик."}
    _, thread = run_lab(hub["user"], "aml_ab", [a, b], aml={"fixed_drafts": fixed, "draft_chars": 600, "critique_chars": 100},
                        extra={"council": {"nodes": [a, b], "moderator": lab_inspect, "rounds": 1}})
    msgs = {m["lab"]: m for m in thread["messages"] if m["role"] == "assistant"}
    full = len(fixed["D1"].strip())
    for v, m in msgs.items():
        prompt = json.loads(m["content"])["user"]
        assert f"[обрезано: показано 600 из {full} символов]" in prompt, v
        x = m["lab_metrics"]
        assert x["drafts_truncated"] == 1 and x["draft_chars_limit"] == 600
        assert x["drafts_chars_full"] == full + len(fixed["D2"])
    x = msgs["prose"]["lab_metrics"]
    crit = [e["content"].strip() for e in msgs["prose"]["discussion"] if e["kind"] == "critique"]
    assert x["critiques_truncated"] == 2 and x["critique_chars_full"] == sum(map(len, crit)) > 2 * 100
    assert "[обрезано: показано 100 из" in json.loads(msgs["prose"]["content"])["user"]
    assert msgs["aml"]["lab_metrics"]["critiques_truncated"] == 0, "кадры AML не режутся"


def test_lab_uses_operator_fixed_drafts_in_both_ab_variants(hub, lab_nodes):
    a, b, moderator, *_ = lab_nodes
    fixed = {"D1": "FIXED_DRAFT_A", "D2": "FIXED_DRAFT_B"}
    FakeLLM.draft_probe_calls.clear()
    _, thread = run_lab(hub["user"], "aml_ab", [a, b],
                        aml={"fixed_drafts": fixed},
                        extra={"prompt": "B42_FIXED_NO_DRAFT_CALL",
                               "council": {"nodes": [a, b], "moderator": moderator, "rounds": 1}})
    answers = [m for m in thread["messages"] if m["role"] == "assistant"]
    assert {m["lab"] for m in answers} == {"aml", "prose"}
    assert FakeLLM.draft_probe_calls == [], "при фиксированных черновиках модели не должны писать D1/D2"
    for answer in answers:
        drafts = [e for e in answer["discussion"] if e["kind"] == "draft"]
        assert [(e["draft"], e["content"]) for e in drafts] == list(fixed.items())
        assert all(e.get("fixed") is True and e.get("latency_ms") == 0 for e in drafts)


def test_numeric_reference_scores_both_lab_variants_without_model_arithmetic(hub, lab_nodes):
    a, b, *_ = lab_nodes
    reference = {"kv_gib": 1.5, "total_gib": {"value": 8.5, "tolerance": 0.01}}
    for marker, status in (("NUMERIC_JSON_PASS", "pass"), ("NUMERIC_JSON_FAIL", "fail")):
        _, thread = run_lab(hub["user"], "aml_ab", [a, b],
                            aml={"numeric_reference": reference}, extra={"prompt": marker})
        messages = [m for m in thread["messages"] if m["role"] == "assistant"]
        assert len(messages) == 2
        assert all(m["lab_metrics"]["numeric_check"]["status"] == status for m in messages)
        assert all(m["lab_settings"]["numeric_reference"]["kv_gib"]["value"] == 1.5 for m in messages)


def test_numeric_reference_is_hidden_from_model_and_invalid_reference_unscorable(hub, lab_nodes):
    a, b, *_ = lab_nodes
    _, thread = run_lab(hub["user"], "aml", [a, b],
                        aml={"numeric_reference": {"probe": 7654321}},
                        extra={"prompt": "NUMERIC_ORACLE_HIDDEN"})
    [answer] = [m for m in thread["messages"] if m["role"] == "assistant"]
    assert answer["content"] == '{"probe": 7654321}', "модель получила эталонное значение"
    assert answer["lab_metrics"]["numeric_check"]["status"] == "pass"

    _, thread = run_lab(hub["user"], "aml", [a, b],
                        aml={"numeric_reference": {"probe": "7654321"}},
                        extra={"prompt": "NUMERIC_ORACLE_HIDDEN"})
    [answer] = [m for m in thread["messages"] if m["role"] == "assistant"]
    assert answer["lab_metrics"]["numeric_check"]["status"] == "unscorable"


def test_lab_threads_flagged_in_list_and_private(hub, lab_nodes):
    st, r = hub["user"].call("/api/threads/create", {"title": "lab приватная", "lab": True})
    tid = r["thread"]["id"]
    st, r = hub["user"].call("/api/threads")
    assert next(t for t in r["threads"] if t["id"] == tid)["lab"] is True
    st, r = hub["user2"].call("/api/threads")
    assert tid not in {t["id"] for t in r["threads"]}, "ветка test-lab приватна, как обычный чат"
    st, r = hub["user"].call("/api/threads/create", {"title": "обычная"})
    assert r["thread"]["lab"] is False and r["thread"]["mode"] == "single"
