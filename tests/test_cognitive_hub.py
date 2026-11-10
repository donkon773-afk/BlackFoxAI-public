"""Функциональная сеть в хабе (ADR §16): маршруты /api/cognitive/* на копии хаба (порт и data/ тестовые).

Модели — подставные OpenAI-совместимые серверы; реальные узлы не вызываются.
"""
import json
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

import pytest

from conftest import ADMIN_PW, Client

GOOD_FACTORS = [2, "layers", "kv_heads", "head_dim", "context", "batch", "bytes_per_elem"]


class FakeLLM:
    def __init__(self, reply, delay=0.0):
        outer = self
        self.calls = 0

        class H(BaseHTTPRequestHandler):
            def do_POST(self):
                body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
                outer.calls += 1
                time.sleep(delay)
                text = reply(body["messages"][0]["content"], body["messages"][1]["content"])
                out = json.dumps({"choices": [{"message": {"content": text}, "finish_reason": "stop"}],
                                  "usage": {"prompt_tokens": 10, "completion_tokens": 5}}).encode()
                self.send_response(200)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(out)))
                self.end_headers()
                self.wfile.write(out)

            def log_message(self, *a):
                pass

        self.srv = ThreadingHTTPServer(("127.0.0.1", 0), H)
        threading.Thread(target=self.srv.serve_forever, daemon=True).start()
        self.endpoint = f"http://127.0.0.1:{self.srv.server_address[1]}/v1/chat/completions"


def solver(system, user):
    if "Операция: kv_expression" in user:
        return json.dumps({"status": "candidate", "payload": {"factors": GOOD_FACTORS}, "assumptions": []})
    return json.dumps({"status": "candidate", "payload": {"text": "Оценка 6.5 GiB укладывается в 8 GiB. Запуск не проверялся."},
                       "assumptions": []}, ensure_ascii=False)


def checker(system, user):
    return '{"verdict": "pass", "mismatch": null}'


@pytest.fixture
def cog(hub):
    admin = hub["admin"]
    sol, chk = FakeLLM(solver), FakeLLM(checker, delay=0.3)
    nodes = {"macbook": (sol.endpoint, "fake-gemma"), "laptop_3070": (chk.endpoint, "fake-qwen")}
    for key, (ep, model) in nodes.items():
        assert admin.call("/api/node/update", {"node_key": key, "endpoint": ep, "model": model, "enabled": True})[0] == 200
    yield {"admin": admin, "user": hub["user"], "base": admin.base, "sol": sol, "chk": chk}
    admin.call("/api/settings", {"cognitive": {"enabled": False, "executors": {}}})
    for key in nodes:
        admin.call("/api/node/update", {"node_key": key, "endpoint": "", "model": "", "enabled": False})
    sol.srv.shutdown()
    chk.srv.shutdown()


def enable(admin, executors=None):
    st, r = admin.call("/api/settings", {"cognitive": {"enabled": True, "budget_calls": 20, "executors": executors or {
        "macbook": ["compose", "kv_expression"], "laptop_3070": ["check:*"]}}})
    assert st == 200, r


def wait_status(client, rid, timeout=30):
    t0 = time.time()
    while time.time() - t0 < timeout:
        st, r = client.call("/api/cognitive/status", {"request_id": rid})
        assert st == 200, r
        if r["status"] != "running":
            return r
        time.sleep(0.2)
    raise AssertionError("cognitive request did not finish")


def test_disabled_by_default_and_admin_only(cog):
    st, r = cog["admin"].call("/api/cognitive/run", {"template": "kv_fit"})
    assert st == 403 and "выключена" in r["error"]
    st, v = cog["admin"].call("/api/cognitive/nodes", {})          # вкладка «Сеть» работает и при выключенной сети
    assert st == 200 and v["settings"]["enabled"] is False and isinstance(v["recent"], list)
    assert any(n["key"] == "macbook" for n in v["hub_nodes"])
    assert "127.0.0.1" not in json.dumps(v)                          # адресов узлов нет
    st, r = cog["user"].call("/api/cognitive/run", {"template": "kv_fit"})
    assert st == 403


def test_settings_are_validated(cog):
    for bad in ({"executors": {"macbook": ["rm_rf"]}}, {"budget_calls": 0}, {"executors": []}, {"llm_tokens": True}):
        st, r = cog["admin"].call("/api/settings", {"cognitive": bad})
        assert st == 400, (bad, r)


def test_kv_fit_through_hub_api_with_two_models(cog):
    admin = cog["admin"]
    enable(admin)
    st, r = admin.call("/api/cognitive/run", {"template": "kv_fit"})
    assert st == 200, r
    s = wait_status(admin, r["request_id"])
    assert s["status"] == "completed", s
    assert s["results"]["C1"] == {"kv_bytes": 536870912}
    assert s["results"]["S2"]["fits"] is True and "6.5 GiB" in s["results"]["I1"]["text"]
    execs = {a["attempt_id"]: a["executor"] for a in s["attempts"]}
    assert execs["S1.a1"] == "macbook" and execs["C1.a1"] == "calc" and execs["I1.c1"] == "laptop_3070"
    kinds = [e["kind"] for e in s["events"]]
    assert kinds[0] == "submitted" and kinds[-1] == "finished"
    assert {c["executor"] for c in s["calls"]} == {"macbook", "laptop_3070"}
    assert cog["sol"].calls == 2 and cog["chk"].calls == 1
    st, v = admin.call("/api/cognitive/nodes", {"refresh": True})              # что видит сеть, без адресов
    assert st == 200 and {e["executor"] for e in v["executors"]} >= {"macbook", "laptop_3070"}
    assert all(e["healthy"] for e in v["executors"]) and "127.0.0.1" not in str(v)
    st, _ = cog["user"].call("/api/cognitive/nodes", {})
    assert st == 403


def test_inputs_are_validated_and_foreign_owner_sees_404(cog, hub):
    admin = cog["admin"]
    enable(admin)
    st, r = admin.call("/api/cognitive/run", {"template": "kv_fit", "inputs": {"kv_heads": -1}})
    assert st == 400
    st, r = admin.call("/api/cognitive/run", {"template": "kv_fit", "inputs": {"evil": 1}})
    assert st == 400
    st, r = admin.call("/api/cognitive/run", {"template": "free_graph"})
    assert st == 400
    st, r = admin.call("/api/cognitive/run", {"template": "kv_fit", "inputs": {"context": 8192}})
    assert st == 200
    s = wait_status(admin, r["request_id"])
    assert s["results"]["C1"] == {"kv_bytes": 1073741824}                 # контекст 8192 → 1 GiB
    other = Client(admin.base, cid="dev-admin-2")
    st, lr = other.call("/api/auth/login", {"password": ADMIN_PW, "role": "admin"})
    assert st == 200
    other.token = lr["token"]
    st, _ = other.call("/api/cognitive/status", {"request_id": r["request_id"]})
    assert st == 404
    st, _ = other.call("/api/cognitive/cancel", {"request_id": r["request_id"]})
    assert st == 404


def test_cancel_through_hub(cog):
    admin = cog["admin"]
    slow = FakeLLM(solver, delay=2.0)
    try:
        assert admin.call("/api/node/update", {"node_key": "macbook", "endpoint": slow.endpoint})[0] == 200
        enable(admin)
        st, r = admin.call("/api/cognitive/run", {"template": "kv_fit"})
        assert st == 200
        st, c = admin.call("/api/cognitive/cancel", {"request_id": r["request_id"]})
        assert st == 200 and c["status"] == "cancelled"
        s = wait_status(admin, r["request_id"])
        assert s["status"] == "cancelled" and s["results"] == {}
    finally:
        slow.srv.shutdown()
