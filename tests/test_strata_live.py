"""Живые проверки нейросети на движке Strata (узел MacBook).

Запускаются только по запросу: без STRATA_URL модуль пропускается, и общий
`python -m pytest` остаётся быстрым и офлайновым.

    STRATA_URL=http://127.0.0.1:8095 python -m pytest tests/test_strata_live.py -v -rA

Переменные окружения:
  STRATA_URL         адрес сервера Strata без /v1 (на самом Mac — http://127.0.0.1:8095)
  STRATA_API_KEY     ключ, если сервер запущен с --api-key
  STRATA_MODEL       модель (иначе — та, что в /health)
  STRATA_REASONING   уровень размышлений для обычных проверок: none (как у хаба), low, medium, high
  STRATA_THINK_EFFORT  уровень для проверки режима размышлений (low)
  STRATA_TIMEOUT     таймаут запроса, с (300)
  STRATA_MIN_TOKS    нижняя граница скорости генерации, ток/с (2)
  STRATA_MAX_TTFT_S  верхняя граница времени до первого токена, с (120)

Файл самодостаточен (stdlib + pytest): его можно скопировать на сам Mac и
запустить там; проверки пути через хаб пропустятся, если hub_server.py рядом нет.
"""
import ast
import json
import os
import re
import subprocess
import sys
import time
import urllib.error
import urllib.request
from pathlib import Path

import pytest

URL = re.sub(r"/v1/?$", "", os.environ.get("STRATA_URL", "").strip().rstrip("/"))
KEY = os.environ.get("STRATA_API_KEY", "")
REASONING = os.environ.get("STRATA_REASONING", "none")
THINK_EFFORT = os.environ.get("STRATA_THINK_EFFORT", "low")
TIMEOUT = float(os.environ.get("STRATA_TIMEOUT", "300"))
MIN_TOKS = float(os.environ.get("STRATA_MIN_TOKS", "2"))
MAX_TTFT_S = float(os.environ.get("STRATA_MAX_TTFT_S", "120"))

pytestmark = pytest.mark.skipif(not URL, reason="живая нейросеть: задайте STRATA_URL (например http://127.0.0.1:8095)")


def call(path, body=None, key=None, timeout=None):
    """-> (HTTP-код, JSON или текст). key=None — ключ из окружения, "" — без ключа."""
    key = KEY if key is None else key
    h = {"Content-Type": "application/json"}
    if key:
        h["Authorization"] = "Bearer " + key
    data = body if isinstance(body, bytes) else (json.dumps(body).encode() if body is not None else None)
    req = urllib.request.Request(URL + path, data=data, headers=h, method="POST" if data is not None else "GET")
    try:
        with urllib.request.urlopen(req, timeout=timeout or TIMEOUT) as r:
            code, raw = r.status, r.read()
    except urllib.error.HTTPError as e:
        code, raw = e.code, e.read()
    try:
        return code, json.loads(raw or b"{}")
    except ValueError:
        return code, raw.decode("utf-8", "replace")


def payload(model, messages, **kw):
    body = {"model": model, "messages": messages, "temperature": 0, "max_tokens": 512, "stream": False}
    if REASONING:
        body["reasoning_effort"] = REASONING
    body.update(kw)
    return body


def strip_think(text):
    return re.sub(r"<think>[\s\S]*?</think>", "", text or "").strip()


def complete(model, messages, **kw):
    """Запрос без потока -> (текст ответа, весь ответ сервера)."""
    code, body = call("/v1/chat/completions", payload(model, messages, **kw))
    assert code == 200, f"HTTP {code}: {body}"
    return strip_think(body["choices"][0]["message"].get("content")), body


def ask(model, prompt, system=None, **kw):
    msgs = ([{"role": "system", "content": system}] if system else []) + [{"role": "user", "content": prompt}]
    return complete(model, msgs, **kw)


def stream(model, messages, max_chunks=None, **kw):
    """Потоковый запрос (SSE) -> dict(text, reasoning, finish, usage, done, chunks, ttft_s, total_s).
    max_chunks — уйти посреди ответа, закрыв соединение (так отменяет хаб)."""
    body = payload(model, messages, stream=True, stream_options={"include_usage": True}, **kw)
    h = {"Content-Type": "application/json", "Accept": "text/event-stream"}
    if KEY:
        h["Authorization"] = "Bearer " + KEY
    req = urllib.request.Request(URL + "/v1/chat/completions", data=json.dumps(body).encode(), headers=h, method="POST")
    out = {"text": "", "reasoning": "", "finish": None, "usage": {}, "done": False, "chunks": 0, "ttft_s": None}
    t0 = time.monotonic()
    with urllib.request.urlopen(req, timeout=TIMEOUT) as r:
        for raw in r:
            line = raw.decode("utf-8", "replace").strip()
            if not line.startswith("data:"):
                continue
            data = line[5:].strip()
            if data == "[DONE]":
                out["done"] = True
                break
            obj = json.loads(data)
            assert "error" not in obj, f"ошибка в потоке: {obj['error']}"
            out["usage"] = obj.get("usage") or out["usage"]
            for ch in obj.get("choices") or []:
                d = ch.get("delta") or {}
                piece, rpiece = d.get("content") or "", d.get("reasoning_content") or d.get("reasoning") or ""
                if piece or rpiece:
                    out["chunks"] += 1
                    if out["ttft_s"] is None:
                        out["ttft_s"] = time.monotonic() - t0
                out["text"] += piece
                out["reasoning"] += rpiece
                out["finish"] = ch.get("finish_reason") or out["finish"]
            if max_chunks and out["chunks"] >= max_chunks:
                break
    out["total_s"] = time.monotonic() - t0
    return out


@pytest.fixture(scope="module")
def health():
    try:
        code, body = call("/health", timeout=10)
    except OSError as e:
        code, body = None, e
    if code is None:
        pytest.fail(f"Strata недоступна по {URL}: {body}", pytrace=False)
    assert code == 200 and isinstance(body, dict), f"/health -> {code}: {body}"
    return body


@pytest.fixture(scope="module")
def model(health):
    if health.get("api_key") and not KEY:
        pytest.fail("сервер Strata требует ключ: задайте STRATA_API_KEY", pytrace=False)
    return os.environ.get("STRATA_MODEL") or health.get("model") or "default"


# --- Сервис ------------------------------------------------------------------

def test_health_reports_strata_with_context(health, record_property):
    record_property("model_loaded", health.get("loaded"))
    assert health.get("status") == "ok", health
    assert health.get("service") == "strata", f"по {URL} отвечает не Strata: {health}"
    assert int(health.get("max_context") or 0) >= 2048, health


def test_models_lists_served_model_with_context(model):
    code, body = call("/v1/models")
    assert code == 200, body
    ids = {m["id"]: m for m in body.get("data", [])}
    assert model in ids, f"модели {model!r} нет в /v1/models: {sorted(ids)}"
    assert (ids[model].get("meta") or {}).get("n_ctx"), "хаб берёт размер контекста узла из meta.n_ctx"


def test_api_key_is_enforced_when_set(health, model):
    if not health.get("api_key"):
        pytest.skip("сервер без ключа API: модель доступна любому, кто достучится до порта")
    assert call("/v1/models", key="")[0] == 401
    assert call("/v1/models", key="wrong-key-" + "x" * 16)[0] == 401
    assert call("/v1/chat/completions", payload(model, [{"role": "user", "content": "hi"}], max_tokens=1), key="")[0] == 401


def test_chat_completion_answers_and_reports_usage(model):
    text, body = ask(model, "Скажи «привет» одним словом.", max_tokens=64)
    assert text, f"пустой ответ: {body}"
    assert body["choices"][0]["finish_reason"] == "stop", body
    usage = body.get("usage") or {}
    assert usage.get("prompt_tokens", 0) > 0 and usage.get("completion_tokens", 0) > 0, usage


def test_stream_ends_with_finish_reason_and_done(model):
    """Хаб считает ответ оборванным, если поток кончился без finish_reason и [DONE]."""
    r = stream(model, [{"role": "user", "content": "Перечисли через запятую три цвета радуги."}], max_tokens=128)
    assert r["done"] and r["finish"] == "stop", r
    assert r["text"].strip() and r["chunks"] >= 2, r
    assert r["usage"].get("completion_tokens", 0) > 0, "stream_options.include_usage не вернул usage"


def test_max_tokens_cuts_answer_with_length(model):
    _, body = ask(model, "Напиши подробный рассказ о море на тысячу слов.", max_tokens=8)
    assert body["choices"][0]["finish_reason"] == "length", body
    assert 0 < body["usage"]["completion_tokens"] <= 8, body["usage"]


def test_malformed_requests_get_400_and_server_survives(model):
    for bad in (b"not json", {"messages": "oops"}, {"model": model, "messages": []}):
        code, body = call("/v1/chat/completions", bad)
        assert code == 400 and isinstance(body, dict) and "error" in body, (bad, code, body)
    assert call("/health", timeout=10)[0] == 200


def test_client_disconnect_frees_slot(model):
    """Хаб отменяет ответ, закрывая соединение: слот должен освободиться, сервер — отвечать дальше."""
    r = stream(model, [{"role": "user", "content": "Посчитай от 1 до 500, каждое число с новой строки."}],
               max_tokens=2048, max_chunks=5)
    assert r["chunks"] >= 5 and not r["done"], r
    deadline, slots = time.monotonic() + 30, []
    while time.monotonic() < deadline:
        code, slots = call("/slots", timeout=10)
        if code != 200 or not any(s.get("is_processing") for s in slots):
            break
        time.sleep(0.5)
    else:
        pytest.fail(f"слот занят через 30 с после отмены: {slots}")
    text, _ = ask(model, "Ответь одним словом: столица Японии?", max_tokens=32)
    assert text


def test_generation_speed(model, record_property):
    r = stream(model, [{"role": "user", "content": "Напиши абзац из пяти предложений о пользе сна."}], max_tokens=256)
    tokens = r["usage"].get("completion_tokens") or r["chunks"]
    decode_s = max(1e-3, r["total_s"] - (r["ttft_s"] or 0))
    tps = tokens / decode_s
    record_property("ttft_s", round(r["ttft_s"] or -1, 2))
    record_property("tok_per_s", round(tps, 1))
    print(f"\nStrata {model}: первый токен {r['ttft_s'] or 0:.2f} с, {tokens} ток за {decode_s:.1f} с = {tps:.1f} ток/с")
    assert r["ttft_s"] is not None and r["ttft_s"] <= MAX_TTFT_S, r
    assert tps >= MIN_TOKS, f"{tps:.1f} ток/с < {MIN_TOKS}"


# --- Качество ответов (temperature 0) ------------------------------------------

def final_number(text):
    found = re.findall(r"ОТВЕТ:\s*\**\s*(-?\d+)", text, re.I)
    return int(found[-1]) if found else None


def test_arithmetic(model):
    text, _ = ask(model, "Сколько будет 17 * 23? Последней строкой напиши «ОТВЕТ: <число>».")
    assert final_number(text) == 391, text


def test_thinking_mode_reaches_answer(model):
    """С размышлениями модель должна успеть ответить, а не исчерпать max_tokens внутри reasoning."""
    text, body = ask(model, "У Маши три брата. У каждого брата две сестры. Сколько сестёр у Маши? "
                            "Последней строкой напиши «ОТВЕТ: <число>».", reasoning_effort=THINK_EFFORT, max_tokens=4096)
    assert body["choices"][0]["finish_reason"] == "stop", "ответ упёрся в max_tokens, пока модель думала"
    assert final_number(text) == 1, text


def test_system_prompt_is_obeyed(model):
    text, _ = ask(model, "Вода мокрая?", system="Отвечай строго одним словом: ДА или НЕТ. Без пояснений.", max_tokens=16)
    assert re.fullmatch(r"\W*да\W*", text, re.I), text


def test_answers_in_russian(model):
    text, _ = ask(model, "Объясни в двух предложениях, что такое оперативная память.", max_tokens=256)
    letters = re.findall(r"[A-Za-zА-Яа-яЁё]", text)
    cyrillic = sum(1 for c in letters if re.match(r"[А-Яа-яЁё]", c))
    assert len(letters) > 40 and cyrillic / len(letters) > 0.8, text


def test_remembers_earlier_turns(model):
    text, _ = complete(model, [
        {"role": "user", "content": "Запомни кодовое слово: ЯНТАРЬ-47. Ответь одним словом «запомнил»."},
        {"role": "assistant", "content": "Запомнил."},
        {"role": "user", "content": "Какое кодовое слово я назвал? Напиши только его."}], max_tokens=32)
    assert "ЯНТАРЬ-47" in re.sub(r"\s", "", text.upper()).replace("–", "-").replace("—", "-"), text


def test_json_mode_returns_valid_object(model):
    text, _ = ask(model, 'Верни JSON с ключами "city" и "country" для столицы Франции.',
                  response_format={"type": "json_object"}, max_tokens=128)
    obj = json.loads(re.sub(r"^```(?:json)?\s*|\s*```$", "", text))
    assert re.search(r"пари|paris", str(obj.get("city", "")), re.I), obj


FORBIDDEN = {"open", "exec", "eval", "compile", "globals", "locals", "vars", "getattr", "setattr", "delattr",
             "input", "breakpoint", "exit", "quit", "memoryview"}


def unsafe(src):
    """Код модели запускаем, только если в нём нет импортов, dunder-имён и опасных встроенных."""
    for n in ast.walk(ast.parse(src)):
        if isinstance(n, (ast.Import, ast.ImportFrom, ast.Global, ast.Nonlocal)):
            return type(n).__name__
        if isinstance(n, ast.Name) and (n.id in FORBIDDEN or n.id.startswith("__")):
            return n.id
        if isinstance(n, ast.Attribute) and n.attr.startswith("_"):
            return "." + n.attr
    return ""


def test_generated_code_passes_checks(model):
    text, _ = ask(model, "Напиши на Python функцию is_prime(n: int) -> bool без импортов. "
                         "Только код в блоке ```python.", max_tokens=512)
    m = re.search(r"```(?:python|py)?\s*\n([\s\S]*?)```", text)
    src = m.group(1) if m else text
    bad = unsafe(src)
    assert not bad, f"код не запускаю — запрещено {bad}:\n{src}"
    check = src + ("\nassert [n for n in range(-3, 30) if is_prime(n)] == [2, 3, 5, 7, 11, 13, 17, 19, 23, 29]"
                   "\nassert is_prime(7919) and not is_prime(7917)\n")
    r = subprocess.run([sys.executable, "-I", "-c", check], capture_output=True, text=True, timeout=20)
    assert r.returncode == 0, f"{r.stderr}\n{src}"


# --- Путь платформы: клиент хаба -> Strata -------------------------------------

@pytest.fixture(scope="module")
def hub_client(health):
    if health.get("api_key"):
        pytest.skip("хаб не передаёт узлам ключ API: к хабу Strata подключается без ключа, за контуром узла")
    root = Path(__file__).resolve().parent.parent
    if not (root / "hub_server.py").exists():
        pytest.skip("hub_server.py рядом нет (файл запущен вне репозитория)")
    os.environ.setdefault("BLACKFOX_DATA", str(Path(__file__).parent / "_tmpdata" / "strata_live"))
    os.makedirs(os.environ["BLACKFOX_DATA"], exist_ok=True)
    sys.path.insert(0, str(root))
    import hub_server
    return hub_server


@pytest.mark.parametrize("stream_mode", [False, True])
def test_hub_client_gets_answer_from_strata(hub_client, model, monkeypatch, stream_mode):
    monkeypatch.setitem(hub_client.config.nodes, "strata_live", {
        "name": "Strata (тест)", "model": model, "endpoint": URL + "/v1/chat/completions", "timeout_s": int(TIMEOUT)})
    res = hub_client._query_llm("strata_live", [{"role": "user", "content": "Ответь одним словом: какого цвета небо днём?"}],
                         {"stream": stream_mode, "temperature": 0, "max_tokens": 64,
                          "reasoning_effort": REASONING or "none", "_include_usage": True})
    assert not res.get("error"), res.get("error")
    assert res["content"].strip() and res["finish_reason"] == "stop" and res["tokens"] > 0, res


def test_hub_probe_reads_model_and_context(hub_client, model):
    models, kind = hub_client.probe_models(URL + "/v1/chat/completions")
    found = {m["id"]: m for m in models}
    assert model in found, sorted(found)
    assert kind == "llamacpp" and found[model]["ctx"] and found[model]["loaded"], (kind, found[model])
