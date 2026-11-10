"""Функциональная сеть: адаптер OpenAI-совместимого узла на подставном HTTP-сервере (без реальных LLM)."""
import json
import sys
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT))

from cognitive import policies  # noqa: E402,F401
from cognitive.adapters import OpenAICompatNode, extract_json, fingerprint_for  # noqa: E402
from cognitive.receiver import Receiver  # noqa: E402
from cognitive.scheduler import Dispatcher, Executor  # noqa: E402
from cognitive.sim import FakeClock, run  # noqa: E402
from cognitive.store import Store  # noqa: E402


class FakeLLMServer:
    """model -> fn(system, user) -> текст ответа. Запоминает запросы."""

    def __init__(self, replies):
        self.replies = replies
        self.requests = []
        outer = self

        class H(BaseHTTPRequestHandler):
            def do_POST(self):
                body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
                outer.requests.append(body)
                msgs = body["messages"]
                text = outer.replies[body["model"]](msgs[0]["content"], msgs[1]["content"])
                out = json.dumps({"choices": [{"message": {"content": text}}],
                                  "usage": {"prompt_tokens": 50, "completion_tokens": 7}}).encode()
                self.send_response(200)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(out)))
                self.end_headers()
                self.wfile.write(out)

            def log_message(self, *a):
                pass

        self.srv = ThreadingHTTPServer(("127.0.0.1", 0), H)
        threading.Thread(target=self.srv.serve_forever, daemon=True).start()
        self.url = f"http://127.0.0.1:{self.srv.server_address[1]}"

    def close(self):
        self.srv.shutdown()


@pytest.fixture
def env(tmp_path):
    clock = FakeClock()
    store = Store(tmp_path / "cog.db", tmp_path / "data")
    dp = Dispatcher(store, clock)
    yield dp, Receiver(store, dp), clock
    store.close()


def dead_url():
    import socket
    s = socket.socket()
    s.bind(("127.0.0.1", 0))
    port = s.getsockname()[1]
    s.close()
    return f"http://127.0.0.1:{port}"


TASK = [{"task_id": "T1", "operation": "answer", "output_type": "Answer", "instruction": "Сколько будет 2+2?",
         "input_refs": ["P1"], "limits": {"max_output_tokens": 200, "timeout_s": 10}}]


def test_extract_json_handles_think_and_fences():
    assert extract_json('<think>{"x": 0} размышляю</think>\n```json\n{"verdict": "pass", "mismatch": null}\n```') == \
        {"verdict": "pass", "mismatch": None}
    assert extract_json("нет json") is None
    assert fingerprint_for("google/gemma-4-26b-a4b-qat") == "gemma-4-26b-a4b-qat"


def test_two_models_over_http_complete_request(env):
    dp, rc, clock = env
    srv = FakeLLMServer({
        "solver-m": lambda s, u: '<think>2+2=4</think>```json\n{"status": "candidate", "payload": {"answer": 4}, "assumptions": []}\n```',
        "checker-m": lambda s, u: '{"verdict": "pass", "mismatch": null}',
    })
    try:
        mac = Executor("mac", fingerprint_for("solver-m"), {"answer"}, "gpu-mac")
        pc = Executor("pc3060", fingerprint_for("checker-m"), {"check:*"}, "gpu-3060")
        dp.register(mac)
        dp.register(pc)
        nodes = [OpenAICompatNode(mac, srv.url, "solver-m", clock=clock), OpenAICompatNode(pc, srv.url, "checker-m", clock=clock)]
        rid = dp.submit("alice", [dict(t) for t in TASK], {"P1": {"q": "2+2"}})
        run(dp, rc, nodes, rid, clock)
        s = dp.summary(rid, "alice")
        assert s["status"] == "completed" and s["results"] == {"T1": {"answer": 4}}
        assert [r["model"] for r in srv.requests] == ["solver-m", "checker-m"]
        assert '"q": "2+2"' in srv.requests[0]["messages"][1]["content"]
        assert '"answer": 4' in srv.requests[1]["messages"][1]["content"]           # проверяющий видит кандидата
        assert all(c["ok"] and c["completion_tokens"] == 7 for n in nodes for c in n.calls)
    finally:
        srv.close()


def test_unreachable_node_fails_over_to_live_node(env):
    """Отказ одной модели обрабатывается: недоступный узел → ERR UNREACHABLE → повтор на другом узле."""
    dp, rc, clock = env
    srv = FakeLLMServer({
        "solver-m": lambda s, u: '{"status": "candidate", "payload": {"answer": 4}, "assumptions": []}',
        "checker-m": lambda s, u: '{"verdict": "pass", "mismatch": null}',
    })
    try:
        lap = Executor("laptop3070", "qwen-9b", {"answer"}, "gpu-3070")
        mac = Executor("mac", fingerprint_for("solver-m"), {"answer"}, "gpu-mac")
        pc = Executor("pc3060", fingerprint_for("checker-m"), {"check:*"}, "gpu-3060")
        for e in (lap, mac, pc):
            dp.register(e)
        nodes = [OpenAICompatNode(lap, dead_url(), "qwen-9b", clock=clock), OpenAICompatNode(mac, srv.url, "solver-m", clock=clock),
                 OpenAICompatNode(pc, srv.url, "checker-m", clock=clock)]
        rid = dp.submit("alice", [dict(t) for t in TASK], {"P1": {"q": "2+2"}})
        log = run(dp, rc, nodes, rid, clock)
        assert log[0] == ("T1.a1", "laptop3070", "failed")
        assert ("T1.a2", "mac", "candidate") in log
        assert dp.summary(rid, "alice")["status"] == "completed"
        assert nodes[0].calls[0]["ok"] is False and nodes[0].calls[0]["error"] == "URLError"
    finally:
        srv.close()


@pytest.mark.parametrize("reply", [
    "Ответ: 4",                                                                    # проза вместо JSON
    '{"status": "accepted", "payload": {"answer": 4}, "assumptions": []}',         # модель назначает себе accepted
    '{"status": "candidate", "payload": "4", "assumptions": []}',                  # payload не объект
    '{"status": "candidate", "payload": {"x": NaN}, "assumptions": []}',           # NaN
])
def test_bad_model_output_is_error_not_candidate(env, reply):
    dp, rc, clock = env
    srv = FakeLLMServer({"solver-m": lambda s, u: reply, "checker-m": lambda s, u: '{"verdict": "pass"}'})
    try:
        mac = Executor("mac", "solver-m", {"answer"}, "gpu-mac")
        pc = Executor("pc3060", "checker-m", {"check:*"}, "gpu-3060")
        dp.register(mac)
        dp.register(pc)
        nodes = [OpenAICompatNode(mac, srv.url, "solver-m", clock=clock), OpenAICompatNode(pc, srv.url, "checker-m", clock=clock)]
        rid = dp.submit("alice", [dict(t) for t in TASK], {"P1": {"q": "2+2"}})
        log = run(dp, rc, nodes, rid, clock)
        assert [x[2] for x in log] == ["failed"] * 3
        assert all(c["error"] == "BAD_FORMAT" for c in nodes[0].calls)
        assert dp.summary(rid, "alice")["status"] == "insufficient_evidence"
    finally:
        srv.close()


def test_model_cannot_override_envelope_fields(env):
    """Модель вписала чужой отпечаток и attempt — адаптер ставит свои значения."""
    dp, rc, clock = env
    srv = FakeLLMServer({
        "solver-m": lambda s, u: json.dumps({"status": "candidate", "payload": {"answer": 4}, "assumptions": [],
                                             "model_fingerprint": "gpt-9", "attempt_id": "T1.a7", "lease_epoch": 7}),
        "checker-m": lambda s, u: '{"verdict": "pass", "mismatch": null}',
    })
    try:
        mac = Executor("mac", "solver-m", {"answer"}, "gpu-mac")
        pc = Executor("pc3060", "checker-m", {"check:*"}, "gpu-3060")
        dp.register(mac)
        dp.register(pc)
        nodes = [OpenAICompatNode(mac, srv.url, "solver-m", clock=clock), OpenAICompatNode(pc, srv.url, "checker-m", clock=clock)]
        rid = dp.submit("alice", [dict(t) for t in TASK], {"P1": {"q": "2+2"}})
        run(dp, rc, nodes, rid, clock)
        cand = dp.store.read_artifact(rid, "C-T1.a1", "alice")
        assert cand["model_fingerprint"] == "solver-m" and cand["attempt_id"] == "T1.a1" and cand["lease_epoch"] == 1
    finally:
        srv.close()


def test_retry_temperature_only_after_own_answer(env):
    """Отказ другого узла не делает первую попытку этой модели «повтором»: T=0; свой повтор — с выборкой."""
    dp, rc, clock = env
    temps = []

    def solve(system, user):
        return "Ответ: 4"                                   # BAD_FORMAT, чтобы были повторы

    srv = FakeLLMServer({"solver-m": solve, "checker-m": lambda s, u: '{"verdict": "pass"}'})
    orig = srv.replies["solver-m"]
    try:
        lap = Executor("laptop3070", "qwen-9b", {"answer"}, "gpu-3070")
        mac = Executor("mac", "solver-m", {"answer"}, "gpu-mac")
        for e in (lap, mac):
            dp.register(e)
        node = OpenAICompatNode(mac, srv.url, "solver-m", clock=clock)
        nodes = [OpenAICompatNode(lap, dead_url(), "qwen-9b", clock=clock), node]
        rid = dp.submit("alice", [dict(t) for t in TASK], {"P1": {"q": "2+2"}})
        run(dp, rc, nodes, rid, clock)
        temps = [c["temperature"] for c in node.calls]
        assert temps == [0.0, 0.6] and orig
    finally:
        srv.close()
