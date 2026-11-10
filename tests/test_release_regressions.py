"""Release regressions, using disposable stores, loopback servers and fake data only."""
import concurrent.futures
import base64
import http.client
import http.server
import importlib.util
import json
import os
from pathlib import Path
import socket
import threading
import time

import pytest

from conftest import ROOT, Client, _spawn, free_port, wait_port
from security_store import SecurityStore
from test_role_tiers import fresh_hub, login, _split_roles, ADMIN_PW, USER_PW


@pytest.fixture(scope="module")
def isolated_module(tmp_path_factory):
    data = tmp_path_factory.mktemp("release-module")
    old = os.environ.get("BLACKFOX_DATA")
    os.environ["BLACKFOX_DATA"] = str(data)
    try:
        spec = importlib.util.spec_from_file_location("release_hub", ROOT / "hub_server.py")
        module = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(module)
    finally:
        if old is None:
            os.environ.pop("BLACKFOX_DATA", None)
        else:
            os.environ["BLACKFOX_DATA"] = old
    return module


def test_options_has_complete_http_framing(hub):
    conn = http.client.HTTPConnection("127.0.0.1", hub["port"], timeout=1)
    try:
        conn.request("OPTIONS", "/api/state")
        response = conn.getresponse()
        assert response.status in (200, 204)
        assert response.read() == b""
        # Bastion Э0b (H2): CORS «*» убран — предзапрос не разрешает чужим страницам ни заголовки, ни методы
        assert response.getheader("Access-Control-Allow-Headers") is None
        assert response.getheader("Access-Control-Allow-Origin") is None
    finally:
        conn.close()


def test_rejected_post_does_not_poison_next_request(hub):
    conn = http.client.HTTPConnection("127.0.0.1", hub["port"], timeout=2)
    try:
        conn.request("POST", "/api/settings", body=b"{}", headers={"Content-Type": "application/json"})
        response = conn.getresponse()
        assert response.status == 401
        response.read()
        # application/json обязателен для изменяющих /api/* (Bastion Э0b, H2); суть проверки — то же соединение
        conn.request("POST", "/api/auth/status", body=b"{}", headers={"Content-Type": "application/json"})
        response = conn.getresponse()
        assert response.status == 200, response.read()
        response.read()
    finally:
        conn.close()


@pytest.mark.parametrize("body", [b"[1]", b"null", b'{"broken":'])
def test_malformed_json_is_client_error(hub, body):
    conn = http.client.HTTPConnection("127.0.0.1", hub["port"], timeout=2)
    try:
        conn.request("POST", "/api/auth/status", body=body, headers={"Content-Type": "application/json"})
        response = conn.getresponse()
        assert response.status == 400, response.read()
    finally:
        conn.close()


@pytest.mark.parametrize("store_kind", ["security", "config", "threads"])
def test_store_concurrent_saves_are_serialized(isolated_module, tmp_path, monkeypatch, store_kind):
    hs = isolated_module
    if store_kind == "security":
        store = SecurityStore(tmp_path)
    elif store_kind == "config":
        monkeypatch.setattr(hs, "CONFIG_FILE", tmp_path / "config.json")
        store = hs.ConfigStore()
    else:
        monkeypatch.setattr(hs, "THREADS_FILE", tmp_path / "threads.json")
        store = hs.ThreadStore.__new__(hs.ThreadStore)
        store.lock = threading.RLock()
        store.threads, store.order, store._dirty = {}, [], True
    original_write = Path.write_text
    original_open = Path.open
    counter_lock = threading.Lock()
    active = peak = 0

    def slow_write(path, *args, **kwargs):
        return slow_call(original_write, path, *args, **kwargs)

    def slow_call(original, path, *args, **kwargs):
        nonlocal active, peak
        with counter_lock:
            active += 1
            peak = max(peak, active)
        try:
            time.sleep(0.02)
            return original(path, *args, **kwargs)
        finally:
            with counter_lock:
                active -= 1

    def slow_open(path, mode="r", *args, **kwargs):             # threads.json пишется частями через open
        return slow_call(original_open, path, mode, *args, **kwargs) if mode == "w" else original_open(path, mode, *args, **kwargs)

    if store_kind == "threads":
        monkeypatch.setattr(Path, "open", slow_open)
    else:
        monkeypatch.setattr(Path, "write_text", slow_write)
    errors = []
    with concurrent.futures.ThreadPoolExecutor(max_workers=6) as pool:
        futures = [pool.submit(store.save) for _ in range(12)]
        for future in futures:
            try:
                future.result()
            except OSError as exc:
                errors.append(type(exc).__name__)
    assert not errors and peak == 1, {"errors": errors, "overlapping_writes": peak}


def test_failed_thread_save_is_retried(isolated_module, tmp_path, monkeypatch):
    hs = isolated_module
    monkeypatch.setattr(hs, "THREADS_FILE", tmp_path / "threads.json")
    store = hs.ThreadStore.__new__(hs.ThreadStore)
    store.lock = threading.RLock()
    store.threads, store.order, store._dirty = {}, [], True

    def fail_write(*args, **kwargs):
        raise OSError("simulated full disk")

    monkeypatch.setattr(Path, "open", fail_write)
    with pytest.raises(OSError):
        store.save()
    assert store._dirty, "unsaved data must remain pending after an I/O error"


@pytest.mark.parametrize("kind", ["security", "config", "threads"])
def test_corrupt_store_is_not_silently_reset(isolated_module, tmp_path, monkeypatch, kind):
    hs = isolated_module
    filename = {"security": "secrets.json", "config": "config.json", "threads": "threads.json"}[kind]
    path = tmp_path / filename
    path.write_bytes(b"\0" * 32)
    if kind == "security":
        constructor = lambda: SecurityStore(tmp_path)
    else:
        monkeypatch.setattr(hs, "CONFIG_FILE" if kind == "config" else "THREADS_FILE", path)
        constructor = hs.ConfigStore if kind == "config" else hs.ThreadStore
    with pytest.raises((RuntimeError, ValueError)):
        constructor()
    assert path.read_bytes() == b"\0" * 32


def test_hub_invalid_tls_never_falls_back_to_plain_http(tmp_path):
    port = free_port()
    settings = {"nodes": {"test": {"endpoint": "http://127.0.0.1:1/v1/chat/completions", "enabled": False, "telemetry": {"type": "none"}}},
                "settings": {"security": {"bind": "127.0.0.1", "tls": {"enabled": True, "cert": str(tmp_path / "missing.crt"), "key": str(tmp_path / "missing.key")}}}}
    (tmp_path / "config.json").write_text(json.dumps(settings))
    proc = _spawn(["hub_server.py", str(port)], {"BLACKFOX_DATA": str(tmp_path)}, tmp_path / "out.log")
    try:
        deadline = time.monotonic() + 8
        while time.monotonic() < deadline and proc.poll() is None:
            try:
                with socket.create_connection(("127.0.0.1", port), timeout=0.2) as sock:
                    sock.settimeout(1)
                    sock.sendall(b"GET /api/auth/status HTTP/1.0\r\nHost: localhost\r\n\r\n")
                    reply = sock.recv(128)
                    assert not reply.startswith(b"HTTP/"), "broken TLS configuration exposed plaintext HTTP"
            except OSError:
                pass
            time.sleep(0.1)
        assert proc.poll() is not None, "TLS startup failure must be reported to the supervisor"
    finally:
        proc.kill()
        proc.wait(timeout=10)


def test_deleted_nodes_stay_deleted_after_restart(isolated_module, tmp_path, monkeypatch):
    monkeypatch.setattr(isolated_module, "CONFIG_FILE", tmp_path / "config.json")
    store = isolated_module.ConfigStore()
    store.nodes.clear()
    store.save()
    assert isolated_module.ConfigStore().nodes == {}


def test_empty_cluster_has_no_execution_plan(isolated_module, monkeypatch):
    monkeypatch.setattr(isolated_module.config, 'nodes', {})
    assert isolated_module.plan_for('single', '', {}) == {'stages': []}


def test_foreign_file_cannot_be_submitted_to_model(hub):
    status, upload = hub["user"].call("/api/files/upload", {"name": "private.txt", "data": base64.b64encode(b"private data").decode()})
    assert status == 200
    status, thread = hub["user2"].call("/api/threads/create", {})
    assert status == 200
    tid = thread.get("thread", thread).get("id")
    assert tid, thread
    status, reply = hub["user2"].call("/api/execute", {"thread_id": tid, "prompt": "test", "target_node": "missing",
                                                          "files": [upload["file"]["id"]]})
    assert status == 403, reply


def test_cluster_admin_cannot_delete_another_users_private_file(fresh_hub):
    _split_roles(fresh_hub)
    admin, status, auth = login(fresh_hub['base'], ADMIN_PW, 'admin', 'delete-admin')
    assert status == 200 and auth['role'] == 'admin'
    user, status, auth = login(fresh_hub['base'], USER_PW, 'user', 'delete-user')
    assert status == 200 and auth['role'] == 'user'
    status, thread = user.call('/api/threads/create', {'visibility': 'private'})
    assert status == 200
    status, upload = user.call('/api/files/upload', {'name': 'private-delete.txt',
        'thread_id': thread['thread']['id'], 'data': base64.b64encode(b'private').decode()})
    assert status == 200
    fid = upload['file']['id']
    assert admin.call('/api/files/delete', {'id': fid})[0] == 403
    assert user.call('/api/files/get?id=' + fid, raw=True)[0] == 200
    assert user.call('/api/files/delete', {'id': fid})[0] == 200


def test_cli_agent_with_requested_shield_and_no_keys_does_not_listen(tmp_path):
    port = free_port()
    proc = _spawn(['node_agent.py', str(port), '--shield', str(tmp_path), '--bind', '127.0.0.1'], {}, tmp_path / 'node.log')
    try:
        assert proc.wait(timeout=10) != 0
        with pytest.raises(OSError):
            socket.create_connection(('127.0.0.1', port), timeout=.2).close()
    finally:
        proc.kill()


def test_shared_message_files_are_authorized_and_canonical(hub):
    status, upload = hub["user"].call("/api/files/upload", {"name": "original.txt", "data": base64.b64encode(b"private data").decode()})
    assert status == 200
    status, thread = hub["user2"].call("/api/threads/create", {"visibility": "shared", "llm_enabled": False})
    assert status == 200
    tid = thread.get("thread", thread).get("id")
    assert tid, thread
    status, reply = hub["user2"].call("/api/messages/send", {"thread_id": tid, "content": "test", "files": [upload["file"]]})
    assert status == 403, reply
    status, reply = hub["user"].call("/api/messages/send", {"thread_id": tid, "content": "test", "files": [{**upload["file"], "name": "forged"}]})
    assert status == 200, reply
    assert reply["message"]["files"][0]["name"] == "original.txt"


def test_history_only_reads_attachments_in_context_window(isolated_module, monkeypatch):
    hs = isolated_module
    store = hs.ThreadStore.__new__(hs.ThreadStore)
    store.lock = threading.RLock()
    store.threads = {"t": {"messages": []}}
    for i in range(1000):
        store.threads["t"]["messages"].extend([
            {"role": "user", "content": str(i), "files": [{"id": str(i)}]},
            {"role": "assistant", "content": "answer", "node_key": "test"},
        ])
    reads = []
    def file_text(_store, files, **kw):
        reads.extend(f["id"] for f in files)
        return "attachment"
    monkeypatch.setattr(hs.hub_files, "files_block", file_text)
    result = store.history_for("t", "test", turns=8)
    assert len(result) == 16 and result[0]["content"].startswith("992")
    assert reads == [str(i) for i in range(992, 1000)]


def test_history_preserves_leading_answer_until_an_old_turn_is_trimmed(isolated_module):
    store = isolated_module.ThreadStore.__new__(isolated_module.ThreadStore)
    store.lock = threading.RLock()
    store.threads = {'t': {'messages': [
        {'role': 'assistant', 'content': 'introduction'},
        {'role': 'user', 'content': 'first question'},
        {'role': 'assistant', 'content': 'first answer'},
    ]}}
    assert store.history_for('t', 'test', 1)[0] == {'role': 'assistant', 'content': 'introduction'}
    store.threads['t']['messages'].append({'role': 'user', 'content': 'second question'})
    assert store.history_for('t', 'test', 1) == [{'role': 'user', 'content': 'second question'}]


def test_only_one_task_per_thread_is_reserved(isolated_module, monkeypatch):
    hs = isolated_module
    runner = hs.TaskRunner()
    thread = hs.threads.create(owner_id="race-test")
    monkeypatch.setattr(runner, "_worker", lambda *a: None)
    first, error = runner.start(thread["id"], "single", "pc_primary", "one")
    assert first and not error
    second, error = runner.start(thread["id"], "single", "pc_primary", "two")
    assert second is None and error, "the HTTP busy check is not an atomic task reservation"


def test_corrupt_file_index_preserves_files(tmp_path):
    import hub_files
    (tmp_path / "index.json").write_bytes(b"\0" * 32)
    with pytest.raises((RuntimeError, ValueError)):
        hub_files.FileStore(tmp_path)
    assert (tmp_path / "index.json").read_bytes() == b"\0" * 32


@pytest.mark.parametrize("delay_headers", [False, True])
def test_cancel_unresponsive_model_returns_promptly(isolated_module, monkeypatch, delay_headers):
    hs = isolated_module
    entered, release, cancel = threading.Event(), threading.Event(), threading.Event()
    class SlowModel(http.server.BaseHTTPRequestHandler):
        def log_message(self, *args):
            pass
        def do_POST(self):
            self.rfile.read(int(self.headers.get("Content-Length", 0)))
            if delay_headers:
                entered.set()
                release.wait(5)
            self.send_response(200)
            self.send_header("Content-Type", "text/event-stream")
            self.end_headers()
            self.wfile.flush()
            entered.set()
            release.wait(5)
    server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), SlowModel)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    monkeypatch.setattr(hs.config, "nodes", {"slow": {"name": "Slow test", "enabled": True,
        "endpoint": f"http://127.0.0.1:{server.server_port}/v1/chat/completions"}})
    result = []
    worker = threading.Thread(target=lambda: result.append(hs.query_llm("slow", [{"role": "user", "content": "test"}],
                                                                        {"stream": True, "timeout_s": 5}, cancel_event=cancel)))
    try:
        worker.start()
        assert entered.wait(3)
        cancel.set()
        worker.join(1)
        assert not worker.is_alive(), "Stop waited for another model token or network timeout"
        assert result[0].get("cancelled"), result
    finally:
        release.set()
        worker.join(8)
        server.shutdown()
        server.server_close()
