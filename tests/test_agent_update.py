"""Самообновление агента узла (node_agent self_update) — без ключа установки и ручных команд.

Агент запускается настоящим процессом из временной папки на свободном порту; новая
версия раздаётся локальным HTTP-сервером. Проверяются: подпись, хэш, синтаксис,
перезапуск с новым файлом, откат, если новая версия не поднимается.
"""
import hashlib
import http.server
import json
import os
import shutil
import subprocess
import sys
import threading
import time
import urllib.request
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT))

import node_agent  # noqa: E402
from conftest import _listeners, free_port, wait_port  # noqa: E402

SECRET = "update-test-secret"


class Files(http.server.BaseHTTPRequestHandler):
    blobs = {}

    def log_message(self, *a):
        pass

    def do_GET(self):
        data = Files.blobs.get(self.path, b"")
        self.send_response(200 if data else 404)
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)


@pytest.fixture()
def agent(tmp_path):
    src = (ROOT / "node_agent.py").read_bytes()
    (tmp_path / "node_agent.py").write_bytes(src)
    port = free_port()
    flags = getattr(subprocess, "CREATE_NO_WINDOW", 0)
    env = dict(os.environ, BLACKFOX_NO_SENSORS="1", BLACKFOX_NO_TELEMETRY="1")
    proc = subprocess.Popen([sys.executable, str(tmp_path / "node_agent.py"), str(port),
                             "--secret", SECRET, "--bind", "127.0.0.1", "--telemetry", "none"],
                            cwd=str(tmp_path), env=env, creationflags=flags,
                            stdout=open(tmp_path / "agent.log", "w"), stderr=subprocess.STDOUT)
    assert wait_port(port)
    srv = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Files)
    threading.Thread(target=srv.serve_forever, daemon=True).start()
    yield {"dir": tmp_path, "port": port, "files": f"http://127.0.0.1:{srv.server_address[1]}", "src": src, "proc": proc}
    srv.shutdown()
    _kill_agent(port, tmp_path, proc)


def _terminate_pid(pid):
    if os.name == "nt":
        import ctypes
        k32 = ctypes.WinDLL("kernel32", use_last_error=True)
        h = k32.OpenProcess(0x0001, False, int(pid))
        if h:
            k32.TerminateProcess(h, 1)
            k32.CloseHandle(h)
        subprocess.run(["taskkill", "/PID", str(pid), "/T", "/F"],
                       capture_output=True, timeout=10,
                       creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0))
    else:
        try:
            os.kill(int(pid), 9)
        except OSError:
            pass


def _find_folder_procs(folder):
    if os.name == "nt":
        folder_str = str(folder).replace("'", "''")
        mypid = os.getpid()
        ps = (
            "$folder = '%s'; "
            "$procs = Get-CimInstance Win32_Process -ErrorAction SilentlyContinue | "
            "Where-Object { $_.ProcessId -ne $PID -and $_.ProcessId -ne %d -and $_.Name -like 'python*' -and "
            "$_.CommandLine -and ($_.CommandLine -like ('*' + $folder + '*') -or $_.CommandLine.ToLower().Contains($folder.ToLower())) }; "
            "if ($procs) { ($procs | ForEach-Object { $_.ProcessId }) -join ',' }"
        ) % (folder_str, mypid)
        try:
            out = subprocess.run(["powershell", "-NoProfile", "-NonInteractive", "-Command", ps],
                                 capture_output=True, text=True, timeout=15,
                                 creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0)).stdout.strip()
            return [int(p) for p in out.split(",") if p.strip().isdigit()]
        except (subprocess.TimeoutExpired, Exception):
            return []
    else:
        out = subprocess.run(["pgrep", "-f", str(folder)], capture_output=True, text=True).stdout.strip()
        pids = [int(p) for p in out.split() if p.isdigit()]
        return [p for p in pids if p != os.getpid()]


def _kill_agent(port, folder, proc=None):
    if proc is not None:
        try:
            proc.kill()
        except Exception:
            pass
    for _ in range(5):
        listeners = _listeners(port) - {os.getpid()}
        if not listeners:
            break
        for pid in listeners:
            _terminate_pid(pid)
        time.sleep(0.3)
    for pid in _find_folder_procs(folder):
        _terminate_pid(pid)
    time.sleep(0.2)
    left_listeners = _listeners(port) - {os.getpid()}
    assert not left_listeners, f"порт {port} всё ещё слушает PID {sorted(left_listeners)} после teardown"
    left_procs = _find_folder_procs(folder)
    assert not left_procs, f"процессы из папки {folder} пережили teardown: {left_procs}"


def call(port, action, args):
    body = json.dumps({"action": action, "args": args}).encode()
    req = urllib.request.Request(f"http://127.0.0.1:{port}/exec", data=body, method="POST",
                                 headers={"Content-Type": "application/json", **node_agent.sign_headers(SECRET, "POST", "/exec", body)})
    with urllib.request.urlopen(req, timeout=30) as r:
        return json.loads(r.read().decode())


def build(port):
    with urllib.request.urlopen(f"http://127.0.0.1:{port}/actions", timeout=3) as r:
        return json.loads(r.read().decode()).get("build")


def wait_build(port, want, timeout=30):
    t0 = time.time()
    while time.time() - t0 < timeout:
        try:
            if build(port) == want:
                return True
        except Exception:
            pass
        time.sleep(0.3)
    return False


def publish(agent, name, data):
    Files.blobs["/" + name] = data
    return agent["files"] + "/" + name, hashlib.sha256(data).hexdigest()


def test_update_replaces_file_and_restarts(agent):
    old = build(agent["port"])
    new = agent["src"] + b"\n# build marker: test update\n"
    url, sha = publish(agent, "new.py", new)
    r = call(agent["port"], "self_update", {"url": url, "sha256": sha})
    assert r["ok"], r
    assert wait_build(agent["port"], sha[:12]), "агент поднялся с новым файлом"
    assert old != sha[:12]
    assert (agent["dir"] / "node_agent.py").read_bytes() == new
    assert (agent["dir"] / "node_agent.py.bak").read_bytes() == agent["src"]


def test_wrong_hash_or_broken_file_is_refused(agent):
    old = build(agent["port"])
    url, _ = publish(agent, "x.py", agent["src"] + b"\n# x\n")
    r = call(agent["port"], "self_update", {"url": url, "sha256": "0" * 64})
    assert not r["ok"] and "хэш" in r["error"]
    url, sha = publish(agent, "broken.py", b"def (:\n")
    r = call(agent["port"], "self_update", {"url": url, "sha256": sha})
    assert not r["ok"] and "не компилируется" in r["error"]
    assert build(agent["port"]) == old and (agent["dir"] / "node_agent.py").read_bytes() == agent["src"]


def test_rollback_when_new_version_does_not_start(agent):
    old = build(agent["port"])
    bad = b"import sys\nsys.exit(3)\n"            # компилируется, но не поднимает сервер
    url, sha = publish(agent, "dead.py", bad)
    r = call(agent["port"], "self_update", {"url": url, "sha256": sha})
    assert r["ok"], r
    time.sleep(2)
    assert wait_build(agent["port"], old, timeout=60), "прежняя версия вернулась и работает"
    assert (agent["dir"] / "node_agent.py").read_bytes() == agent["src"]


def test_unsigned_update_rejected(agent):
    body = json.dumps({"action": "self_update", "args": {"url": "http://x/y", "sha256": "0" * 64}}).encode()
    req = urllib.request.Request(f"http://127.0.0.1:{agent['port']}/exec", data=body, method="POST", headers={"Content-Type": "application/json"})
    try:
        urllib.request.urlopen(req, timeout=10)
        raise AssertionError("без подписи прошло")
    except urllib.error.HTTPError as e:
        assert e.code == 403


def test_hub_agent_update_auth(hub):
    """Права доступа: только администратор может вызывать /api/node/agent_update."""
    st, r = hub["user"].call("/api/node/agent_update", {"node_key": "all"})
    assert st == 403, r

    st, r = hub["anon"].call("/api/node/agent_update", {"node_key": "all"})
    assert st in (401, 403), r

    # /api/node/agent_status возвращает информацию о сборке хаба
    st, r = hub["admin"].call("/api/node/agent_status")
    assert st == 200, r
    assert r.get("hub_build")
    assert r.get("hub_version")
    assert isinstance(r.get("nodes"), dict)


def test_hub_agent_update_nodes(hub):
    """Обновление локального узла и массовое обновление через хаб."""
    admin = hub["admin"]

    # Несуществующий узел -> 400 с ошибкой
    st, r = admin.call("/api/node/agent_update", {"node_key": "nonexistent_node"})
    assert st == 400
    assert "не найден" in r.get("error", "")

    # Локальный узел -> ok (встроен в хаб)
    st, r = admin.call("/api/node/agent_update", {"node_key": "pc_primary"})
    assert st == 200, r
    assert r.get("ok") is True

    # Обновление all -> ok (обрабатывает все узлы, возвращает сводку)
    st, r = admin.call("/api/node/agent_update", {"node_key": "all"})
    assert st == 200, r
    assert "build" in r
    assert "nodes" in r

