"""Калибровка проверяющих и допуск на проверку только по замеру (ADR §8, этап 3)."""
import json
import re
import sys
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT))

from cognitive import calibrate, policies, templates  # noqa: E402,F401
from cognitive.adapters import OpenAICompatNode, fingerprint_for  # noqa: E402
from cognitive.bench import variants  # noqa: E402
from cognitive.hub_api import CognitiveService, normalize_settings  # noqa: E402
from cognitive.registry import NodeSpec, Registry  # noqa: E402
from cognitive.scheduler import Executor  # noqa: E402

GOOD = [2, "layers", "kv_heads", "head_dim", "context", "batch", "bytes_per_elem"]
GOOD_TEXTS = {t for p in variants(4, 11) for _l, t, ok in calibrate.cases(p)[1] if ok}


def candidate(user):
    m = re.search(r"Кандидат C-I1\.a1 \(JSON\):\n(\{.*\})", user, re.S)
    return json.loads(m.group(1))["text"] if m else None


CHECKERS = {
    "stamp": lambda text: "pass",                                          # всегда «верно»
    "picky": lambda text: "fail",                                          # всегда «неверно»
    "oracle": lambda text: "pass" if text in GOOD_TEXTS or "6.5" in text else "fail",
}


class Fake:
    def __init__(self, models):
        self.models, outer = models, self               # models: id -> вид проверяющего (ключ CHECKERS) или "solver"

        class H(BaseHTTPRequestHandler):
            def _send(self, obj):
                out = json.dumps(obj).encode()
                self.send_response(200)
                self.send_header("Content-Length", str(len(out)))
                self.end_headers()
                self.wfile.write(out)

            def do_GET(self):
                if self.path == "/api/v0/models":
                    return self._send({"data": [{"id": m, "type": "llm", "state": "loaded"} for m in outer.models]})
                self.send_response(404)
                self.end_headers()

            def do_POST(self):
                body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
                user, kind = body["messages"][1]["content"], outer.models[body["model"]]
                if kind == "solver":
                    content = (json.dumps({"status": "candidate", "payload": {"factors": GOOD}, "assumptions": []})
                               if "Операция: kv_expression" in user else json.dumps(
                                   {"status": "candidate", "payload": {"text": "6.5 GiB, укладывается."}, "assumptions": []},
                                   ensure_ascii=False))
                else:
                    content = json.dumps({"verdict": CHECKERS[kind](candidate(user) or ""), "mismatch": None})
                self._send({"choices": [{"message": {"content": content}, "finish_reason": "stop"}], "usage": {}})

            def log_message(self, *a):
                pass

        self.srv = ThreadingHTTPServer(("127.0.0.1", 0), H)
        threading.Thread(target=self.srv.serve_forever, daemon=True).start()
        self.url = f"http://127.0.0.1:{self.srv.server_address[1]}"


def node_for(url, model):
    return OpenAICompatNode(Executor("n." + fingerprint_for(model), fingerprint_for(model), {"check:*"}, "n"), url, model)


def test_cases_are_consistent_and_metrics_separate_stamping_from_checking():
    inputs, items = calibrate.cases(variants(1, 11)[0])
    assert set(inputs) == {"C-S2.a1"} and [ok for _l, _t, ok in items] == [True, True, False, False, False, False]
    srv = Fake({"stamp-m": "stamp", "picky-m": "picky", "oracle-m": "oracle"})
    try:
        stamp = calibrate.measure(node_for(srv.url, "stamp-m"), 2, log=lambda m: None)
        picky = calibrate.measure(node_for(srv.url, "picky-m"), 2, log=lambda m: None)
        oracle = calibrate.measure(node_for(srv.url, "oracle-m"), 2, log=lambda m: None)
    finally:
        srv.srv.shutdown()
    assert stamp["false_accept"] == 1.0 and not calibrate.admitted(stamp)          # штампует pass — не допуск
    assert picky["false_reject"] == 1.0 and not calibrate.admitted(picky)          # отклоняет всё — не допуск
    assert oracle["false_accept"] == 0.0 and oracle["false_reject"] == 0.0 and calibrate.admitted(oracle)
    assert oracle["prompt_version"] == calibrate.PROMPT_VERSION and oracle["n_bad"] == 8
    assert not calibrate.admitted(dict(oracle, prompt_version="old"))              # другой промпт — нужен новый замер


def test_profiles_file_keeps_latest_per_model(tmp_path):
    f = tmp_path / "profiles.json"
    base = {"prompt_version": calibrate.PROMPT_VERSION, "n_bad": 8, "n_good": 4, "false_reject": 0.0}
    calibrate.save_profiles(f, [dict(base, fingerprint="m1", false_accept=0.5, measured_ms=1)])
    calibrate.save_profiles(f, [dict(base, fingerprint="m1", false_accept=0.0, measured_ms=2),
                                dict(base, fingerprint="m2", false_accept=0.0, measured_ms=2)])
    got = calibrate.load_profiles(f)
    assert set(got) == {"m1", "m2"} and got["m1"]["false_accept"] == 0.0
    assert len(json.loads(f.read_text(encoding="utf-8"))["profiles"]) == 2
    assert calibrate.load_profiles(tmp_path / "none.json") == {}


def test_registry_gate_removes_only_check_operations():
    probes = {"a": {"reachable": True, "backend": "lmstudio", "error": "", "models": [
        {"id": "good-m", "loaded": True, "type": "llm", "quant": "", "ctx": None},
        {"id": "bad-m", "loaded": True, "type": "llm", "quant": "", "ctx": None},
        {"id": "solver-m", "loaded": True, "type": "llm", "quant": "", "ctx": None}]}}
    prof = [{"match": "solver*", "operations": ["compose", "check:*"]}, {"match": "*", "operations": ["check:*"]}]
    desired, _ = Registry.plan([NodeSpec("a", "http://a")], probes, {}, prof, gate=lambda fp: fp == "good-m")
    assert {d["model"]: d["operations"] for d in desired.values()} == {"good-m": ["check:*"], "solver-m": ["compose"]}
    assert next(d for d in desired.values() if d["model"] == "solver-m")["gated"] == ["check:*"]


def test_hub_requires_measured_checker_and_calibrates_it(tmp_path):
    """Без замера проверяющий не допускается (текст не принят — честный partial); после калибровки — допущен."""
    srv = Fake({"gemma-solver": "solver", "qwen-oracle": "oracle"})
    nodes = {"box": {"endpoint": srv.url, "model": "", "enabled": True}}
    settings = normalize_settings({"enabled": True, "llm_tokens": 500, "require_measured_checkers": True,
                                   "profiles": [{"match": "gemma*", "operations": ["compose", "kv_expression"]},
                                                {"match": "qwen*", "operations": ["check:*"]}]})
    try:
        svc = CognitiveService(tmp_path / "cog", lambda: nodes, lambda: settings)
        view = svc.nodes_view()
        assert {e["model"]: e["operations"] for e in view["executors"]} == {"gemma-solver": ["compose", "kv_expression"]}
        rid = svc.start("alice")
        assert svc.wait(60)
        st = svc.status(rid, "alice")
        assert st["status"] != "completed" and "I1" not in st["results"] and "C1" in st["results"]
        assert svc.calibrate("box", "qwen-oracle") == "started"
        for _ in range(100):
            if (svc.nodes_view().get("calibrations") or [{}])[0].get("state") == "done":
                break
            time.sleep(0.1)
        view = svc.nodes_view(refresh=True)
        assert view["measures"]["qwen-oracle"]["admitted"] is True and "rows" not in view["measures"]["qwen-oracle"]
        assert {e["model"]: e["operations"] for e in view["executors"]}["qwen-oracle"] == ["check:*"]
        rid = svc.start("alice")
        assert svc.wait(60)
        assert svc.status(rid, "alice")["status"] == "completed"
    finally:
        srv.srv.shutdown()


def test_slow_or_gone_model_aborts_after_two_failures_and_is_not_admitted():
    calls = {"n": 0}

    def too_slow(req, timeout=None):
        calls["n"] += 1
        raise TimeoutError("timed out")

    node = OpenAICompatNode(Executor("lap.q9", "q9", {"check:*"}, "lap"), "http://127.0.0.1:9", "q9", opener=too_slow,
                            reachable=lambda url: None)
    prof = calibrate.measure(node, 2, log=lambda m: None)
    assert calls["n"] == 2 and prof["aborted"] and not calibrate.admitted(prof)    # не 12 тайм-аутов по 300 с
