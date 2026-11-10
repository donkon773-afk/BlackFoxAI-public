"""Стенд сравнения Single Model и сети: подсчёт метрик на подставных моделях (реальные узлы не вызываются)."""
import json
import re
import sys
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT))

from cognitive import bench  # noqa: E402

GOOD = [2, "layers", "kv_heads", "head_dim", "context", "batch", "bytes_per_elem"]


def serve(reply):
    class H(BaseHTTPRequestHandler):
        def do_POST(self):
            body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
            out = json.dumps({"choices": [{"message": {"content": reply(body["messages"][1]["content"])},
                                           "finish_reason": "stop"}], "usage": {"completion_tokens": 3}}).encode()
            self.send_response(200)
            self.send_header("Content-Length", str(len(out)))
            self.end_headers()
            self.wfile.write(out)

        def do_GET(self):                                             # проба /v1/models, как у LM Studio
            out = json.dumps({"data": [{"id": "m-solver"}, {"id": "m-checker"}]}).encode()
            self.send_response(200)
            self.send_header("Content-Length", str(len(out)))
            self.end_headers()
            self.wfile.write(out)

        def log_message(self, *a):
            pass

    srv = ThreadingHTTPServer(("127.0.0.1", 0), H)
    threading.Thread(target=srv.serve_forever, daemon=True).start()
    return srv, f"http://127.0.0.1:{srv.server_address[1]}"


def test_variants_are_deterministic_and_have_traps():
    a, b = bench.variants(4, 7), bench.variants(4, 7)
    assert a == b and all(v["query_heads"] == 4 * v["kv_heads"] for v in a)
    assert bench.score_numbers(bench.expected(a[0]), a[0])["correct"]
    wrong = dict(bench.expected(a[0]), total_bytes=bench.expected(a[0])["total_bytes"] + 30000)
    assert not bench.score_numbers(wrong, a[0])["correct"]


def test_bench_counts_single_errors_and_network_results(tmp_path):
    calls = {"n": 0}

    def solver(user):
        if "Вычисли: kv_bytes" in user:                               # контрольная линия: каждый 2-й ответ с ошибкой
            p = json.loads(re.search(r"Входы \(JSON\): (\{.*?\})\n\n", user, re.S).group(1))["P1"]
            e = bench.expected(p)
            calls["n"] += 1
            if calls["n"] % 2 == 0:
                e["total_bytes"] += 30000
            return json.dumps(dict(e, text="ok"))
        if "Операция: kv_expression" in user:
            return json.dumps({"status": "candidate", "payload": {"factors": GOOD}, "assumptions": []})
        return json.dumps({"status": "candidate", "payload": {"text": "ok"}, "assumptions": []})

    s1, u1 = serve(solver)
    s2, u2 = serve(lambda u: '{"verdict": "pass", "mismatch": null}')
    try:
        nodes = [{"name": "mac", "endpoint": u1, "model": "m-solver", "operations": ["kv_expression", "compose"]},
                 {"name": "pc3060", "endpoint": u2, "model": "m-checker", "operations": ["check:*"]}]
        cfg = tmp_path / "nodes.json"
        cfg.write_text(json.dumps(nodes), encoding="utf-8")
        bench.main(["--nodes", str(cfg), "--data", str(tmp_path / "out"), "--n", "4", "--seed", "3", "--baseline", "mac"])
        r = json.loads((tmp_path / "out" / "bench_report.json").read_text(encoding="utf-8"))
        assert r["summary"]["single"]["correct"] == 2 and r["summary"]["single"]["wrong_answers"] == 2
        assert r["summary"]["network"]["correct"] == 4 and r["summary"]["network"]["wrong_answers"] == 0
        assert all(row["network"]["status"] == "completed" for row in r["rows"])
        md = (tmp_path / "out" / "BENCHMARK_REPORT.md").read_text(encoding="utf-8")
        assert "| Single Model | 4 | 2 |" in md and "| Сеть | 4 | 4 |" in md
    finally:
        s1.shutdown()
        s2.shutdown()
