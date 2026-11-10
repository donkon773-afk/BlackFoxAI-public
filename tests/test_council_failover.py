"""Консилиум: отказ модератора не валит задачу; отказ всех участников — быстрая понятная ошибка.

Копия хаба (conftest) + подставной OpenAI-совместимый сервер и мёртвый порт; реальные узлы не вызываются.
"""
import json
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

from conftest import free_port


class FakeLLM(BaseHTTPRequestHandler):
    def do_POST(self):
        self.rfile.read(int(self.headers.get("Content-Length") or 0))
        body = json.dumps({"choices": [{"message": {"content": "ANSWER-OK"}}], "usage": {"completion_tokens": 2}}).encode()
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def log_message(self, *a):
        pass


NODES = ("macbook", "laptop_3070")


def set_nodes(admin, endpoints):
    for key, ep in zip(NODES, endpoints):
        st, r = admin.call("/api/node/update", {"node_key": key, "endpoint": ep, "model": "fake", "enabled": True})
        assert st == 200, r


def restore(admin):
    for key in NODES:
        admin.call("/api/node/update", {"node_key": key, "endpoint": "", "model": "", "enabled": False})


def council(admin, moderator, rounds):
    st, r = admin.call("/api/execute", {"prompt": "2+2?", "mode": "council", "target_node": moderator, "stream": False,
                                        "council": {"nodes": list(NODES), "moderator": moderator, "rounds": rounds}})
    assert st == 200, r
    t0 = time.time()
    while time.time() - t0 < 60:
        st, t = admin.call(f"/api/threads/{r['thread_id']}")
        msgs = [m for m in t["thread"]["messages"] if m.get("council")]
        if msgs and msgs[-1].get("phase") == "done" and not t.get("busy"):
            return msgs[-1]
        time.sleep(0.3)
    raise AssertionError("council did not finish")


def dead():
    return f"http://127.0.0.1:{free_port()}/v1/chat/completions"


def test_moderator_failover_to_live_participant(hub):
    admin = hub["admin"]
    srv = ThreadingHTTPServer(("127.0.0.1", 0), FakeLLM)
    threading.Thread(target=srv.serve_forever, daemon=True).start()
    try:
        set_nodes(admin, [dead(), f"http://127.0.0.1:{srv.server_address[1]}/v1/chat/completions"])
        m = council(admin, "macbook", 0)                       # модератор macbook недоступен
        assert m["status"] == "done", m
        assert m["content"] == "ANSWER-OK" and m["node_key"] == "laptop_3070"
    finally:
        restore(admin)
        srv.shutdown()


def test_all_participants_down_fails_fast(hub):
    admin = hub["admin"]
    try:
        set_nodes(admin, [dead(), dead()])
        m = council(admin, "macbook", 1)
        assert m["status"] == "error" and "Ни один участник" in m["error"], m
    finally:
        restore(admin)
