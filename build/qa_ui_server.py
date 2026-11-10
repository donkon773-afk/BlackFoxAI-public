"""Disposable UI lab with a deterministic model and freshly generated hub data."""
import http.server
import json
import os
from pathlib import Path
import socket
import subprocess
import sys
import threading
import time
import urllib.request


class Model(http.server.BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_GET(self):
        body = json.dumps({"data": [{"id": "qa-local-model", "state": "loaded"}]}).encode()
        self.send_response(200)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def do_POST(self):
        body = json.loads(self.rfile.read(int(self.headers.get("Content-Length", 0))))
        content = "Проверка локальной модели: ответ получен."
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream" if body.get("stream") else "application/json")
        self.end_headers()
        if body.get("stream"):
            payload = 'data: ' + json.dumps({"choices": [{"delta": {"content": content}}]}, ensure_ascii=False) + '\n\ndata: [DONE]\n\n'
        else:
            payload = json.dumps({"choices": [{"message": {"content": content}}], "usage": {"completion_tokens": 8}}, ensure_ascii=False)
        self.wfile.write(payload.encode())


def free_port():
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]


def main():
    root = Path(__file__).resolve().parents[1]
    folder = root.parent / "ui-lab"
    folder.mkdir(exist_ok=True)
    data = folder / "data"
    resume = '--resume' in sys.argv
    if data.exists() and not resume:
        raise RuntimeError("Use a fresh UI lab or --resume for this synthetic fixture")
    data.mkdir(exist_ok=True)
    model = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Model)
    threading.Thread(target=model.serve_forever, daemon=True).start()
    port = json.loads((folder / 'info.json').read_text())['url'].rsplit(':', 1)[1] if resume else free_port()
    cfg = {"nodes": {"pc_primary": {"name": "Тестовый узел", "model": "qa-local-model", "enabled": True,
                 "endpoint": f"http://127.0.0.1:{model.server_port}/v1/chat/completions", "telemetry": {"type": "local"}}},
           "settings": {"connection": {"tunnel_host": "127.0.0.1"}, "security": {"bind": "127.0.0.1"},
                        "telemetry": {"speedtest_interval_s": 0}}}
    if resume:
        saved = json.loads((data / 'config.json').read_text(encoding='utf-8'))
        saved['nodes']['pc_primary']['endpoint'] = cfg['nodes']['pc_primary']['endpoint']
        cfg = saved
    (data / "config.json").write_text(json.dumps(cfg, ensure_ascii=False), encoding="utf-8")
    env = dict(os.environ, BLACKFOX_DATA=str(data), PYTHONIOENCODING='utf-8')
    with (folder / 'hub-source.log').open('w', encoding='utf-8') as log:
        proc = subprocess.Popen([sys.executable, str(root / 'hub_server.py'), str(port)], cwd=root, env=env,
                                stdout=log, stderr=log, creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0))
    (folder / "info.json").write_text(json.dumps({"url": f"http://127.0.0.1:{port}", "pid": proc.pid}), encoding="utf-8")
    print(json.dumps({"url": f"http://127.0.0.1:{port}"}), flush=True)
    try:
        deadline = time.monotonic() + 3600
        while proc.poll() is None and time.monotonic() < deadline:
            time.sleep(1)
    finally:
        if proc.poll() is None:
            if os.name == 'nt':
                subprocess.run(["taskkill", "/PID", str(proc.pid), "/T", "/F"], capture_output=True,
                               creationflags=subprocess.CREATE_NO_WINDOW)
            else:
                proc.terminate()
                proc.wait(timeout=10)
        model.shutdown()


if __name__ == "__main__":
    main()
