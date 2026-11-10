"""Reproducible HTTP benchmark; synthetic data and loopback only, no LLM calls."""
import argparse
import http.client
import json
import os
from pathlib import Path
import socket
import statistics
import subprocess
import sys
import tempfile
import time


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--root", type=Path, default=Path(__file__).resolve().parents[1])
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--requests", type=int, default=80)
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="blackfox-bench-") as folder:
        data = Path(folder)
        cfg = {"nodes": {"bench": {"name": "Benchmark", "endpoint": "http://127.0.0.1:1/v1/chat/completions", "enabled": False,
                                  "telemetry": {"type": "none"}}},
               "settings": {"security": {"bind": "127.0.0.1"}, "telemetry": {"speedtest_interval_s": 0}}}
        (data / "config.json").write_text(json.dumps(cfg), encoding="utf-8")
        with socket.socket() as sock:
            sock.bind(("127.0.0.1", 0))
            port = sock.getsockname()[1]
        with (data / "hub.log").open("w", encoding="utf-8") as log:
            proc = subprocess.Popen([sys.executable, "-u", str(args.root / "hub_server.py"), str(port)],
                cwd=args.root, env=dict(os.environ, BLACKFOX_DATA=str(data), PYTHONIOENCODING="utf-8"),
                stdout=log, stderr=subprocess.STDOUT, creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0))
            try:
                deadline = time.monotonic() + 20
                while True:
                    try:
                        with socket.create_connection(("127.0.0.1", port), timeout=0.2):
                            break
                    except OSError:
                        if time.monotonic() > deadline or proc.poll() is not None:
                            raise RuntimeError("benchmark hub failed to start")
                        time.sleep(0.1)
                conn = http.client.HTTPConnection("127.0.0.1", port, timeout=10)
                results = {}
                for path in ("/api/state", "/api/telemetry"):
                    durations, size = [], 0
                    for i in range(args.requests + 5):
                        start = time.perf_counter()
                        conn.request("GET", path)
                        response = conn.getresponse()
                        payload = response.read()
                        assert response.status == 200, response.status
                        size = len(payload)
                        if i >= 5:
                            durations.append((time.perf_counter() - start) * 1000)
                    results[path] = {"requests": len(durations), "p50_ms": round(statistics.median(durations), 3),
                                     "p95_ms": round(sorted(durations)[int(len(durations) * .95) - 1], 3), "response_bytes": size}
                conn.close()
                results["scope"] = "HTTP keep-alive, loopback, synthetic node, no inference; 5 warmup requests per endpoint"
                args.output.write_text(json.dumps(results, indent=2), encoding="utf-8")
                print(json.dumps(results))
            finally:
                if os.name == 'nt':
                    subprocess.run(['taskkill', '/PID', str(proc.pid), '/T', '/F'], capture_output=True,
                                   creationflags=subprocess.CREATE_NO_WINDOW)
                else:
                    proc.kill()
                proc.wait(timeout=10)


if __name__ == "__main__":
    main()
