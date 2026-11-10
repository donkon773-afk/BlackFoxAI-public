"""Триаж быстрого режима Sky через TypeSafe: таблица решения, схема ответа, ошибки, настройки, ключ."""

import http.server
import json
import sys
import threading
from pathlib import Path

import pytest

sys.path.insert(0, str(Path(__file__).resolve().parent.parent))
import sky_support as sky  # noqa: E402
import sky_triage as tri  # noqa: E402


def answers(fresh, deep, kind="solve"):
    return {"model": "jev-1.14.0", "usage": {"input_tokens": 321, "output_tokens": 9}, "answers": {
        "needs_fresh_facts": {"type": "noul", "noul": fresh},
        "needs_deep_reasoning": {"type": "noul", "noul": deep},
        "work_kind": {"type": "choice", "choice": kind, "confidence": 0.8,
                      "probabilities": {"solve": 0.1, "research": 0.1, "recall": 0.1, "review": 0.1, kind: 0.7}}}}


@pytest.mark.parametrize("fresh,deep,kind,to,want_kind", [
    (0.05, 0.10, "research", "local", "solve"),     # облако не нужно; вид для локального не важен
    (0.90, 0.10, "research", "sky", "research"),
    (0.10, 0.85, "solve", "sky", "solve"),
    (0.50, 0.20, "review", "sky", "review"),        # не решено — как без триажа
    (0.30, 0.30, "solve", "local", "solve"),        # граница NO включительно
    (0.20, 0.04, "recall", "sky", "recall"),        # память есть только у облака (живой прогон 31.10: так и было)
])
def test_decision_table(fresh, deep, kind, to, want_kind):
    r = tri.decide(tri.parse(answers(fresh, deep, kind)))
    assert (r["to"], r["kind"]) == (to, want_kind)
    assert r["model"] == "jev-1.14.0" and r["input_tokens"] == 321 and "TypeSafe" in r["note"]


@pytest.mark.parametrize("bad", [
    {},
    {"answers": {}},
    answers(1.5, 0.1),
    answers(True, 0.1),
    answers("0.2", 0.1),
    answers(0.1, 0.1, kind="delete_everything"),
    {"answers": {"needs_fresh_facts": {"type": "choice", "noul": 0.1}, "needs_deep_reasoning": {"type": "noul", "noul": 0.1},
                 "work_kind": {"type": "choice", "choice": "solve"}}},
])
def test_parse_rejects_off_schema(bad):
    with pytest.raises(tri.TriageError):
        tri.parse(bad)


def test_payload_is_one_request_with_pinned_model():
    p = tri.payload("задача")
    assert p["model"] == "jev-1.14.0" and p["state"] == {"task": "задача"}
    assert set(p["questions"]) == {"needs_fresh_facts", "needs_deep_reasoning", "work_kind"}
    assert set(p["questions"]["work_kind"]["criteria"]) <= set(sky.KINDS)
    json.dumps(p)


class FakeTS(http.server.BaseHTTPRequestHandler):
    reply, code, seen = None, 200, []

    def log_message(self, *a):
        pass

    def do_POST(self):
        body = json.loads(self.rfile.read(int(self.headers.get("Content-Length") or 0)))
        FakeTS.seen.append((self.path, self.headers.get("Authorization"), body))
        out = json.dumps(FakeTS.reply).encode()
        self.send_response(FakeTS.code)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(out)))
        self.end_headers()
        self.wfile.write(out)


@pytest.fixture()
def ts():
    srv = http.server.ThreadingHTTPServer(("127.0.0.1", 0), FakeTS)
    threading.Thread(target=srv.serve_forever, daemon=True).start()
    FakeTS.seen, FakeTS.code = [], 200
    yield f"http://127.0.0.1:{srv.server_address[1]}"
    srv.shutdown()


def test_triage_over_http(ts):
    FakeTS.reply = answers(0.92, 0.2, "research")
    r = tri.triage("Какая сейчас последняя версия Python?", "ts-key-0001", url=ts)
    assert r["to"] == "sky" and r["kind"] == "research"
    [(path, auth, body)] = FakeTS.seen
    assert path == "/v1/systemone" and auth == "Bearer ts-key-0001"
    assert body == tri.payload("Какая сейчас последняя версия Python?")


def test_http_error_keeps_only_status_code(ts):
    FakeTS.code, FakeTS.reply = 422, {"detail": [{"msg": "bad", "input": "СЕКРЕТНЫЙ-ФРАГМЕНТ-ЗАДАЧИ"}]}
    with pytest.raises(tri.TriageError) as e:
        tri.triage("СЕКРЕТНЫЙ-ФРАГМЕНТ-ЗАДАЧИ", "ts-key-0001", url=ts)
    assert str(e.value) == "HTTP 422"


def test_no_key_or_empty_task_is_an_error_not_an_answer():
    with pytest.raises(tri.TriageError):
        tri.triage("x", "")
    with pytest.raises(tri.TriageError):
        tri.triage("  ", "k")


def test_settings_triage_fields_reject_junk():
    s = sky.normalize_settings({"triage": "always", "triage_model": "jev latest; rm", "triage_url": "file:///etc", "triage_timeout_s": 999})
    assert s["triage"] == "off" and s["triage_model"] == "jev-1.14.0"
    assert s["triage_url"] == "https://api.typesafe.ai" and s["triage_timeout_s"] == 30
    s = sky.normalize_settings({"triage": "typesafe", "triage_model": "jev-1.13.0"}, s)
    assert s["triage"] == "typesafe" and s["triage_model"] == "jev-1.13.0"


def test_service_key_hub_over_env(tmp_path, monkeypatch):
    ks = sky.KeyStore(tmp_path / "keys.json")
    monkeypatch.delenv(sky.TRIAGE_ENV, raising=False)
    assert ks.service_key(sky.TRIAGE_KEY_ID, sky.TRIAGE_ENV) == "" and ks.service_source(sky.TRIAGE_KEY_ID, sky.TRIAGE_ENV) == ""
    monkeypatch.setenv(sky.TRIAGE_ENV, "env-key-123")
    assert ks.service_source(sky.TRIAGE_KEY_ID, sky.TRIAGE_ENV) == "env"
    ks.set_api_key(sky.TRIAGE_KEY_ID, "hub-key-456")
    assert ks.service_key(sky.TRIAGE_KEY_ID, sky.TRIAGE_ENV) == "hub-key-456"
    assert "hub-key-456" in ks.secrets(), "ключ триажа вычищается из текстов для облака, как ключи агентов"



def test_terminal_jev_uses_type_safe_noul_and_sky_policy(hub, ts):
    from test_console_api import wait_jobs, finished

    admin = hub["admin"]
    status, before = admin.call("/api/sky/status")
    assert status == 200
    previous = before["settings"]
    assert before["status"]["triage"]["console_noul"] is True
    key = "synthetic-jev-key"
    payload = {"targets": ["typesafe:jev"], "prompt": "В отчёте есть тесты. " + key,
               "system": "Упомянуты ли в отчёте тесты?"}
    FakeTS.reply = {"model": "jev-1.14.0", "answers": {"check": {"type": "noul", "noul": 0.84}},
                    "usage": {"input_tokens": 40}}

    def run():
        status, response = admin.call("/api/console/ask", payload)
        assert status == 200, response
        return wait_jobs(admin, [response["jobs"][0]["id"]], finished)[0]

    try:
        assert admin.call("/api/settings", {"sky": {"enabled": True, "approve": "auto", "triage": "off",
                                                   "triage_url": ts, "redact": True}})[0] == 200
        assert admin.call("/api/sky/key", {"agent_id": "typesafe", "key": key})[0] == 200
        assert admin.call("/api/console/ask", dict(payload, system=" "))[0] == 400
        assert hub["user"].call("/api/console/ask", payload)[0] == 403
        result = run()
        assert result["status"] == "done" and "84.0%" in result["content"]
        assert result["tokens_in"] == 40
        [(path, auth, body)] = FakeTS.seen
        assert path == "/v1/systemone" and auth == "Bearer " + key
        assert key not in json.dumps(body)
        assert body["questions"] == {"check": {"type": "noul", "instructions": payload["system"]}}
        FakeTS.reply = {"answers": {"check": {"type": "noul", "noul": "0.84"}}}
        assert run()["status"] == "error"
        assert admin.call("/api/settings", {"sky": {"approve": "confirm"}})[0] == 200
        assert run()["status"] == "error"
        assert len(FakeTS.seen) == 2
    finally:
        admin.call("/api/sky/key", {"agent_id": "typesafe", "key": ""})
        admin.call("/api/settings", {"sky": previous})
