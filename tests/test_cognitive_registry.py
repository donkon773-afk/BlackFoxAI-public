"""Реестр узлов: обнаружение моделей на разных серверах, допуски по модели, синхронизация с диспетчером."""
import json
import sys
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT))

from cognitive import policies, templates  # noqa: E402,F401  (policies регистрирует программы приёмки)
from cognitive.adapters import fingerprint_for  # noqa: E402
from cognitive.hub_api import CognitiveService, normalize_settings  # noqa: E402
from cognitive.registry import NodeSpec, Registry, Transport, executor_name, probe  # noqa: E402
from cognitive.scheduler import Dispatcher  # noqa: E402
from cognitive.sim import FakeClock  # noqa: E402
from cognitive.store import Store  # noqa: E402

GOOD = [2, "layers", "kv_heads", "head_dim", "context", "batch", "bytes_per_elem"]
SOLVE_OPS = ["compose", "kv_expression"]
PROFILES = [{"match": "gemma*", "operations": SOLVE_OPS}, {"match": "qwen*", "operations": ["check:*"]}]


def reply(user):
    if "независимый проверяющий" in user or "Кандидат" in user:
        return '{"verdict": "pass", "mismatch": null}'
    if "Операция: kv_expression" in user:
        return json.dumps({"status": "candidate", "payload": {"factors": GOOD}, "assumptions": []})
    return json.dumps({"status": "candidate", "payload": {"text": "6.5 GiB, укладывается."}, "assumptions": []},
                      ensure_ascii=False)


class FakeLLMServer:
    """Сервер с поведением LM Studio / Ollama / llama.cpp; состав моделей можно менять на ходу."""

    def __init__(self, kind, models):
        self.kind, self.models, self.chats = kind, dict(models), []   # models: id -> загружена ли
        outer = self

        class H(BaseHTTPRequestHandler):
            def _send(self, code, obj):
                out = json.dumps(obj).encode()
                self.send_response(code)
                self.send_header("Content-Length", str(len(out)))
                self.end_headers()
                self.wfile.write(out)

            def do_GET(self):
                k, ms = outer.kind, outer.models
                if k == "lmstudio" and self.path == "/api/v0/models":
                    return self._send(200, {"data": [{"id": m, "type": "embeddings" if "embed" in m else "llm",
                                                      "quantization": "Q8_0", "max_context_length": 8192,
                                                      "state": "loaded" if up else "not-loaded"}
                                                     for m, up in ms.items()]})
                if k == "ollama" and self.path == "/api/tags":
                    return self._send(200, {"models": [{"name": m, "details": {"quantization_level": "Q4_K_M"}}
                                                       for m in ms]})
                if k == "ollama" and self.path == "/api/ps":
                    return self._send(200, {"models": [{"name": m} for m, up in ms.items() if up]})
                if self.path == "/v1/models" and k in ("lmstudio", "ollama", "llamacpp", "openai"):
                    meta = {"n_ctx": 4096} if k == "llamacpp" else None
                    return self._send(200, {"data": [dict({"id": m}, **({"meta": meta} if meta else {}))
                                                     for m, up in ms.items() if up or k != "lmstudio"]})
                self._send(404, {"error": "not found"})

            def do_POST(self):
                body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
                outer.chats.append(body["model"])
                if not outer.models.get(body["model"]) and outer.kind != "ollama":
                    return self._send(400, {"error": "model not loaded"})
                self._send(200, {"choices": [{"message": {"content": reply(body["messages"][1]["content"])},
                                              "finish_reason": "stop"}], "usage": {"completion_tokens": 5}})

            def log_message(self, *a):
                pass

        self.srv = ThreadingHTTPServer(("127.0.0.1", 0), H)
        threading.Thread(target=self.srv.serve_forever, daemon=True).start()
        self.url = f"http://127.0.0.1:{self.srv.server_address[1]}"

    def stop(self):
        self.srv.shutdown()
        self.srv.server_close()


@pytest.fixture
def servers():
    made = []

    def make(kind, models):
        s = FakeLLMServer(kind, models)
        made.append(s)
        return s
    yield make
    for s in made:
        try:
            s.stop()
        except OSError:
            pass


def test_probe_recognizes_servers_and_loaded_models(servers):
    t = Transport()
    lm = probe(servers("lmstudio", {"qwen/qwen3.5-2b@q8_0": True, "google/gemma-4-26b": False,
                                    "text-embedding-nomic-embed": True}).url, t)
    assert lm["backend"] == "lmstudio" and {m["id"]: m["loaded"] for m in lm["models"]} == \
        {"qwen/qwen3.5-2b@q8_0": True, "google/gemma-4-26b": False, "text-embedding-nomic-embed": True}
    ol = probe(servers("ollama", {"gemma3:4b": False, "qwen3:8b": True}).url, t)
    assert ol["backend"] == "ollama" and {m["id"]: m["loaded"] for m in ol["models"]} == {"gemma3:4b": False,
                                                                                        "qwen3:8b": True}
    lc = probe(servers("llamacpp", {"model.gguf": True}).url, t)
    assert lc["backend"] == "llamacpp" and lc["models"][0]["loaded"] is True
    op = probe(servers("openai", {"m": True}).url, t)
    assert op["backend"] == "openai" and op["models"][0]["loaded"] is None
    none = probe(servers("none", {}).url, t)
    assert none["reachable"] and none["models"] == [] and "no model listing" in none["error"]
    gone = servers("ollama", {})
    gone.stop()
    assert probe(gone.url, t)["reachable"] is False


def test_plan_admits_by_model_on_any_node_and_respects_loading():
    probes = {
        "pc": {"reachable": True, "backend": "lmstudio", "error": "", "models": [
            {"id": "qwen/qwen3.5-2b@q8_0", "loaded": True, "type": "llm", "quant": "", "ctx": None},
            {"id": "google/gemma-4-26b", "loaded": False, "type": "llm", "quant": "", "ctx": None},
            {"id": "qwen-embed", "loaded": True, "type": "embeddings", "quant": "", "ctx": None}]},
        "ol": {"reachable": True, "backend": "ollama", "error": "", "models": [
            {"id": "gemma3:4b", "loaded": False, "type": "", "quant": "", "ctx": None}]},
        "mac": {"reachable": True, "backend": "lmstudio", "error": "", "models": [
            {"id": "other-model", "loaded": True, "type": "llm", "quant": "", "ctx": None}]},
    }
    specs = [NodeSpec("pc", "http://pc"), NodeSpec("ol", "http://ol"), NodeSpec("mac", "http://mac", model="other-model")]
    desired, visible = Registry.plan(specs, probes, {"mac": ["compose"]}, PROFILES)
    # LM Studio: невыгруженная gemma не берётся; Ollama грузит по требованию — берётся; эмбеддинги — нет
    assert set(desired) == {executor_name("pc", "qwen/qwen3.5-2b@q8_0"), executor_name("ol", "gemma3:4b"), "mac"}
    assert desired["mac"]["kind"] == "pinned" and desired["mac"]["operations"] == ["compose"]
    assert desired[executor_name("ol", "gemma3:4b")]["operations"] == SOLVE_OPS
    assert all(d["group"] == d["node"] for d in desired.values())               # одна GPU — одна группа
    jit = Registry.plan([NodeSpec("pc", "http://pc", allow_jit=True)], probes, {}, PROFILES)[0]
    assert executor_name("pc", "google/gemma-4-26b") in jit
    assert ("pc", "google/gemma-4-26b") not in visible


def test_same_model_on_two_nodes_is_not_an_independent_checker():
    assert fingerprint_for("qwen/qwen3.5-2b@q8_0") == fingerprint_for("qwen3.5-2b-q4_k_m") == "qwen3.5-2b"
    assert fingerprint_for("llama3.1:8b-instruct-q4_K_M") == "llama3.1-8b-instruct"
    assert fingerprint_for("gemma-4-26b") != fingerprint_for("qwen3.5-2b")
    long = executor_name("n" * 40, "publisher/" + "m" * 60)
    assert len(long) <= 64 and long.startswith("n" * 24 + ".")


def make_registry(tmp_path):
    clock = FakeClock()
    store = Store(tmp_path / "c.db", tmp_path / "a")
    dp = Dispatcher(store, clock)
    return store, dp, Registry(dp, miss_limit=2)


def test_sync_lifecycle_unload_reload_offline_and_revoke(tmp_path, servers):
    store, dp, reg = make_registry(tmp_path)
    pc = servers("lmstudio", {"qwen/qwen3.5-2b@q8_0": True})
    specs = [NodeSpec("pc", pc.url)]
    name = executor_name("pc", "qwen/qwen3.5-2b@q8_0")
    try:
        ch = reg.sync(specs, {}, PROFILES)
        assert [c["executor"] for c in ch] == [name] and dp.executors[name].healthy
        assert dp.executors[name].admits("check", "compose") and not dp.executors[name].admits("solve", "compose")
        pc.models["qwen/qwen3.5-2b@q8_0"] = False                                # модель выгрузили
        assert reg.sync(specs, {}, PROFILES) == [] and dp.executors[name].healthy    # один промах — терпим
        assert reg.sync(specs, {}, PROFILES)[0]["reason"] == "gone" and not dp.executors[name].healthy
        pc.models["qwen/qwen3.5-2b@q8_0"] = True                                 # загрузили снова
        assert [c["executor"] for c in reg.sync(specs, {}, PROFILES)] == [name] and dp.executors[name].healthy
        dp.set_health(name, False)                    # диспетчер получил ERR UNREACHABLE от узла …
        reg.sync(specs, {}, PROFILES)
        assert dp.executors[name].healthy             # … а опрос видит узел живым — возвращаем
        reg.sync(specs, {}, [])                       # администратор убрал допуск — выключаем сразу
        assert not dp.executors[name].healthy
        reg.sync(specs, {}, PROFILES)
        assert dp.executors[name].healthy and dp.executors[name].operations == {"check:*"}
        pc.stop()                                     # узел ушёл в офлайн
        reg.sync(specs, {}, PROFILES)
        reg.sync(specs, {}, PROFILES)
        assert not dp.executors[name].healthy
        snap = reg.snapshot()
        assert snap["nodes"][0]["reachable"] is False and snap["executors"][0]["misses"] == 2
        assert "http" not in json.dumps(snap)                                    # адреса узлов не раскрываются
        kinds = [r["kind"] for r in store.all("SELECT kind FROM events WHERE request_id IS NULL ORDER BY id")]
        assert kinds == ["node_added", "node_lost", "node_restored", "node_restored", "node_revoked",
                         "node_updated", "node_lost"]
    finally:
        store.close()


def test_lost_node_lease_is_revoked_and_task_moves_to_another_model(tmp_path, servers):
    store, dp, reg = make_registry(tmp_path)
    a = servers("lmstudio", {"gemma-a": True})
    b = servers("ollama", {"gemma-b:4b": True})
    specs = [NodeSpec("a", a.url), NodeSpec("b", b.url)]
    try:
        reg.sync(specs, {}, PROFILES)
        rid = dp.submit("u", templates.kv_fit(), {"P1": templates.KV_INPUT})
        first = dp.tick()[0]
        assert first.contract["task_id"] == "S1"
        a.models.clear() if first.executor.startswith("a.") else b.models.clear()
        reg.sync(specs, {}, PROFILES)
        reg.sync(specs, {}, PROFILES)                                           # второй промах — узел потерян
        att = store.one("SELECT state FROM attempts WHERE request_id=? AND attempt_id=?", (rid, first.contract["attempt_id"]))
        assert att["state"] == "expired"
        nxt = dp.tick()
        assert nxt and nxt[0].contract["task_id"] == "S1" and nxt[0].executor != first.executor
    finally:
        store.close()


def test_service_discovers_models_and_completes_through_hub_transport(tmp_path, servers):
    """Хаб: модели находятся сами по profiles; все обращения к узлам идут через транспорт хаба."""
    ol = servers("ollama", {"gemma3:4b": False})                                   # Ollama загрузит по требованию
    pc = servers("lmstudio", {"qwen/qwen3.5-2b@q8_0": True, "google/gemma-4": False})
    nodes = {"Ollama Box": {"endpoint": ol.url + "/v1/chat/completions", "model": "", "enabled": True},
             "pc 3060": {"endpoint": pc.url, "model": "qwen/qwen3.5-2b@q8_0", "enabled": True}}
    settings = normalize_settings({"enabled": True, "llm_tokens": 500, "profiles": PROFILES})
    seen = {"open": [], "reach": []}

    def hub_urlopen(req, timeout=10.0):
        seen["open"].append(req.full_url)
        return __import__("urllib.request").request.urlopen(req, timeout=timeout)

    def hub_reachable(url):
        seen["reach"].append(url)
        return Transport().reachable(url)

    svc = CognitiveService(tmp_path / "cog", lambda: nodes, lambda: settings, urlopen=hub_urlopen,
                           reachable=hub_reachable)
    view = svc.nodes_view()
    assert {e["executor"]: e["operations"] for e in view["executors"]} == {
        "Ollama_Box.gemma3-4b": SOLVE_OPS, "pc_3060.qwen3.5-2b": ["check:*"]}
    rid = svc.start("alice")
    assert svc.wait(60)
    st = svc.status(rid, "alice")
    assert st["status"] == "completed", st
    assert ol.chats and pc.chats == ["qwen/qwen3.5-2b@q8_0"] * len(pc.chats)
    assert any(u.endswith("/v1/chat/completions") for u in seen["open"]) and seen["reach"]
    urls = [u for u in seen["open"] if "/v1/chat/completions" in u]
    assert len(urls) == len(ol.chats) + len(pc.chats)                            # мимо транспорта хаба — ничего
    with pytest.raises(ValueError):
        normalize_settings({"profiles": [{"match": "x", "operations": ["shell"]}]})
    with pytest.raises(ValueError):
        normalize_settings({"profiles": [{"match": "a b; rm", "operations": ["check:*"]}]})


def test_slow_model_times_out_without_marking_node_down(tmp_path):
    """Медленная модель (тайм-аут чтения) — ERR TIMEOUT: попытка на повтор, исполнитель остаётся в работе.
    UNREACHABLE — только когда узел действительно недоступен."""
    import urllib.error
    from cognitive.adapters import OpenAICompatNode
    from cognitive.receiver import Receiver
    from cognitive.scheduler import Executor
    store, dp, _ = make_registry(tmp_path)
    rc = Receiver(store, dp)
    slow = Executor("lap.qwen", "qwen3.5-9b", {"compose", "kv_expression"}, "lap")
    dp.register(slow)

    def timeout(req, timeout=None):
        raise urllib.error.URLError(TimeoutError("timed out"))

    node = OpenAICompatNode(slow, "http://127.0.0.1:9", "qwen3.5-9b", clock=dp.clock, opener=timeout,
                            reachable=lambda url: None)
    try:
        rid = dp.submit("u", templates.kv_fit(), {"P1": templates.KV_INPUT})
        d = dp.tick()[0]
        assert d.executor == "lap.qwen"
        wire, att = node.respond(d, dp.clock())
        assert "TIMEOUT" in wire
        rc.receive(wire, node.name, att)
        failed = [r["detail"] for r in store.all("SELECT detail FROM events WHERE kind='attempt_failed'")]
        assert failed and '"code": "TIMEOUT"' in failed[-1]
        assert dp.executors["lap.qwen"].healthy                                   # узел не выключен
        assert node.calls[-1]["ok"] is False and rid
    finally:
        store.close()
