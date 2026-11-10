"""Сервис хаба для функциональной сети: параллельные вызовы разных узлов, продолжение после рестарта."""
import json
import sys
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT))

from cognitive.hub_api import CognitiveService  # noqa: E402

GOOD = [2, "layers", "kv_heads", "head_dim", "context", "batch", "bytes_per_elem"]


def server(reply, delay):
    class H(BaseHTTPRequestHandler):
        def do_POST(self):
            body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
            time.sleep(delay)
            out = json.dumps({"choices": [{"message": {"content": reply(body["messages"][1]["content"])},
                                           "finish_reason": "stop"}], "usage": {}}).encode()
            self.send_response(200)
            self.send_header("Content-Length", str(len(out)))
            self.end_headers()
            self.wfile.write(out)

        def log_message(self, *a):
            pass

    srv = ThreadingHTTPServer(("127.0.0.1", 0), H)
    threading.Thread(target=srv.serve_forever, daemon=True).start()
    return srv, f"http://127.0.0.1:{srv.server_address[1]}/v1/chat/completions"


def solve(user):
    if "Операция: kv_expression" in user:
        return json.dumps({"status": "candidate", "payload": {"factors": GOOD}, "assumptions": []})
    return json.dumps({"status": "candidate", "payload": {"text": "6.5 GiB, укладывается."}, "assumptions": []},
                      ensure_ascii=False)


def make(tmp_path, delay):
    s1, e1 = server(solve, delay)
    s2, e2 = server(solve, delay)
    s3, e3 = server(lambda u: '{"verdict": "pass", "mismatch": null}', delay)
    nodes = {"a": {"endpoint": e1, "model": "m-a", "enabled": True}, "b": {"endpoint": e2, "model": "m-b", "enabled": True},
             "c": {"endpoint": e3, "model": "m-c", "enabled": True}}
    settings = {"enabled": True, "budget_calls": 20, "llm_tokens": 500,
                "executors": {"a": ["compose", "kv_expression"], "b": ["compose", "kv_expression"], "c": ["check:*"]}}
    return (s1, s2, s3), (lambda: nodes), (lambda: settings)


def test_calls_to_different_nodes_run_in_parallel(tmp_path):
    servers, nodes_fn, settings_fn = make(tmp_path, delay=1.0)
    try:
        svc = CognitiveService(tmp_path / "cog", nodes_fn, settings_fn)
        t0 = time.time()
        r1, r2 = svc.start("alice"), svc.start("alice")
        assert svc.wait(60)
        wall = time.time() - t0
        for rid in (r1, r2):
            assert svc.status(rid, "alice")["status"] == "completed"
        # последовательно: 2 запроса × (S1 + I1 + проверка I1) × 1 с = 6 с; параллельно — около 3–4 с
        assert wall < 5.0, wall
        execs = {a["executor"] for rid in (r1, r2) for a in svc.status(rid, "alice")["attempts"] if a["attempt_id"] == "S1.a1"}
        assert execs == {"a", "b"}
    finally:
        for s in servers:
            s.shutdown()


def test_service_resumes_running_request_after_restart(tmp_path):
    servers, nodes_fn, settings_fn = make(tmp_path, delay=0.0)
    try:
        svc = CognitiveService(tmp_path / "cog", nodes_fn, settings_fn)
        rid = svc.dp.submit("alice", __import__("cognitive.templates", fromlist=["kv_fit"]).kv_fit(llm_tokens=500),
                            {"P1": __import__("cognitive.templates", fromlist=["KV_INPUT"]).KV_INPUT})
        svc.store.close()                                   # «хаб упал» до того, как цикл что-то сделал
        svc2 = CognitiveService(tmp_path / "cog", nodes_fn, settings_fn)
        assert svc2.wait(60)
        assert svc2.status(rid, "alice")["status"] == "completed"
    finally:
        for s in servers:
            s.shutdown()
