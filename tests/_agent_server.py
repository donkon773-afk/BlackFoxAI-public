"""Помощники тестов Э0a (ADR Bastion): агент узла (node_agent.Handler) в этом же процессе на 127.0.0.1.

Сервер поднимается на свободном порту и гасится в конце теста — дочерних процессов и сирот нет.
Каталог моделей и LM Studio подменяются временной папкой, секрет — тестовым.
"""
import http.client
import http.server
import json
import sys
import threading
import time
from contextlib import contextmanager
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT))

import node_agent  # noqa: E402

SECRET = "e0a-test-secret"


class Agent:
    def __init__(self, srv):
        self.srv = srv
        self.port = srv.server_address[1]

    def request(self, method, path, body=None, headers=None, sign=True, secret=SECRET, host=None, timeout=30):
        """-> (status, json|bytes, headers). body: dict -> JSON, bytes -> как есть."""
        raw = json.dumps(body).encode() if isinstance(body, dict) else (body or b"")
        h = {"Content-Type": "application/json"}
        if sign and secret:
            h.update(node_agent.sign_headers(secret, method, path.split("?")[0], raw))
        h.update(headers or {})
        conn = http.client.HTTPConnection("127.0.0.1", self.port, timeout=timeout)
        try:
            conn.putrequest(method, path, skip_host=True)
            conn.putheader("Host", host if host is not None else "127.0.0.1:%d" % self.port)
            for k, v in h.items():
                conn.putheader(k, v)
            if method == "POST" and "Content-Length" not in h:
                conn.putheader("Content-Length", str(len(raw)))
            conn.endheaders(raw if method == "POST" and raw else None)
            r = conn.getresponse()
            data = r.read()
            try:
                data = json.loads(data)
            except Exception:
                pass
            return r.status, data, dict(r.getheaders())
        finally:
            conn.close()

    def exec(self, action, args=None, **kw):
        return self.request("POST", "/exec", {"action": action, "args": args or {}}, **kw)


@contextmanager
def running_agent(handler=None):
    srv = http.server.ThreadingHTTPServer(("127.0.0.1", 0), handler or node_agent.Handler)
    srv.daemon_threads = True
    t = threading.Thread(target=srv.serve_forever, daemon=True)
    t.start()
    try:
        yield Agent(srv)
    finally:
        srv.shutdown()
        srv.server_close()
        t.join(5)


@pytest.fixture()
def models(tmp_path, monkeypatch):
    """Временные каталоги LM Studio и моделей вместо настоящих ~/.lmstudio."""
    lms = tmp_path / "lmstudio"
    md = lms / "models"
    md.mkdir(parents=True)
    monkeypatch.setattr(node_agent, "LMSTUDIO_DIR", lms)
    monkeypatch.setattr(node_agent, "MODELS_DIR", md)
    return md


@pytest.fixture()
def agent(models, monkeypatch):
    """Агент с секретом кластера (узел зачислен), без BLACKFOX_NO_SHELL."""
    monkeypatch.setattr(node_agent, "AGENT_SECRET", SECRET)
    monkeypatch.setattr(node_agent, "AGENT_TOKEN", "")
    monkeypatch.delenv("BLACKFOX_NO_SHELL", raising=False)
    monkeypatch.delenv("BLACKFOX_INSECURE_TEST", raising=False)
    monkeypatch.setattr(node_agent, "_trusted_ips", {})        # «адрес хаба» (запас слотов) — заново в каждом тесте
    monkeypatch.setattr(node_agent, "_per_ip", {})
    monkeypatch.setattr(node_agent, "_PENDING", node_agent.PendingGate())   # ожидающие соединения прошлых тестов
    # хранилище nonce (C5) Handler включает сам в каталоге данных — здесь его нет: файлы не пишутся (свой тест — с ним)
    monkeypatch.delenv("BLACKFOX_DATA", raising=False)
    monkeypatch.delenv("BLACKFOX_NONCE_FILE", raising=False)
    monkeypatch.setattr(node_agent, "_nonce_file", {"path": None, "fh": None, "ts": {}, "appended": 0, "compacted": 0.0,
                                                    "warned": False})
    with running_agent() as a:
        yield a


def wait_job(jid, timeout=20):
    t0 = time.time()
    while time.time() - t0 < timeout:
        for j in node_agent.downloads.list():
            if j["id"] == jid and j["status"] not in ("queued", "running"):
                return j
        time.sleep(0.1)
    raise AssertionError("загрузка %s не завершилась" % jid)


class FakePopen:
    """Запоминает запуск llama-server вместо настоящего процесса; остальные вызовы — настоящему Popen."""
    calls = []
    real = None

    def __init__(self, cmd, *a, **kw):
        FakePopen.calls.append(list(cmd))
        self.pid = 4242

    @classmethod
    def install(cls, monkeypatch, exe_marker):
        cls.calls = []
        real = node_agent.subprocess.Popen

        def popen(cmd, *a, **kw):
            if isinstance(cmd, (list, tuple)) and cmd and exe_marker in str(cmd[0]):
                return cls(cmd, *a, **kw)
            return real(cmd, *a, **kw)
        monkeypatch.setattr(node_agent.subprocess, "Popen", popen)
        return cls
