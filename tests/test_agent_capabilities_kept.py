"""«Возможность сохранена» (Э0a, решение владельца 02.11): с верной подписью и без NO_SHELL агент делает всё, что
делал: shell, gui_*, custom:* (через shell), download с произвольного хоста в каталог моделей, llama_server_start
с произвольными exe, host и model_path, self_update, delete_model. Сетевые вызовы — только 127.0.0.1."""
import hashlib
import http.server
import os
import subprocess
import sys
import threading

import pytest

from _agent_server import ROOT, FakePopen, agent, models, node_agent, wait_job  # noqa: F401


class Files(http.server.BaseHTTPRequestHandler):
    blobs = {}

    def log_message(self, *a):
        pass

    def do_GET(self):
        data = Files.blobs.get(self.path.split("?")[0], b"")
        self.send_response(200 if data else 404)
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)


@pytest.fixture()
def files():
    srv = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Files)
    t = threading.Thread(target=srv.serve_forever, daemon=True)
    t.start()
    yield "http://127.0.0.1:%d" % srv.server_address[1]
    srv.shutdown()
    srv.server_close()


def test_shell_runs(agent):
    shell, cmd = ("cmd", "echo kept-shell") if os.name == "nt" else ("bash", "echo kept-shell")
    st, r, _ = agent.exec("shell", {"shell": shell, "command": cmd, "timeout": 30})
    assert st == 200 and r["ok"] and "kept-shell" in r["output"]["stdout"], r


def test_custom_command_path_is_shell(agent):
    """custom:* хаб исполняет как shell с текстом из белого списка — это и проверяем (тот же вызов, что шлёт хаб)."""
    shell, cmd = ("cmd", "echo custom-ok") if os.name == "nt" else ("bash", "echo custom-ok")
    st, r, _ = agent.exec("shell", {"shell": shell, "command": cmd, "timeout": 30})
    assert r["ok"] and "custom-ok" in r["output"]["stdout"], r


@pytest.mark.parametrize("action", ["gui_screenshot", "gui_click", "gui_type", "gui_key", "gui_move", "gui_scroll", "gui_drag"])
def test_gui_actions_dispatched(agent, monkeypatch, action):
    seen = []
    monkeypatch.setattr(node_agent, "run_gui_action", lambda a, args=None: seen.append(a) or {"ok": True, "output": {"action": a}})
    st, r, _ = agent.exec(action, {"x": 1, "y": 1, "text": "t", "key": "ENTER"})
    assert st == 200 and r["ok"] and seen == [action], r


def test_download_from_any_host_lands_in_models_dir(agent, models, files):
    data = os.urandom(300_000)
    Files.blobs["/bartowski/Some-Repo-GGUF/resolve/main/Some-Q4_K_M.gguf"] = data
    url = files + "/bartowski/Some-Repo-GGUF/resolve/main/Some-Q4_K_M.gguf?download=true"
    st, r, _ = agent.exec("download", {"source": "url:" + url, "dest_subdir": "bartowski/Some-Repo-GGUF"})
    assert st == 200 and r["ok"], r
    job = wait_job(r["output"]["id"])
    assert job["status"] == "done", job
    dest = models / "bartowski" / "Some-Repo-GGUF" / "Some-Q4_K_M.gguf"
    assert dest.read_bytes() == data and not dest.with_name(dest.name + ".part").exists()
    # повтор поверх существующего файла (через /download) и без подкаталога — тоже работает
    st, r, _ = agent.request("POST", "/download", {"source": url, "dest_subdir": "bartowski/Some-Repo-GGUF"})
    assert st == 200 and wait_job(r["id"])["status"] == "done", r
    assert dest.read_bytes() == data
    st, r, _ = agent.request("POST", "/download", {"source": url})
    assert st == 200 and wait_job(r["id"])["status"] == "done", r
    assert (models / "downloads" / "Some-Q4_K_M.gguf").read_bytes() == data


def test_llama_server_start_with_arbitrary_exe_host_model(agent, models, tmp_path, monkeypatch):
    exe = tmp_path / "custom" / "my-llama-server.exe"
    exe.parent.mkdir()
    exe.write_bytes(b"")
    model = tmp_path / "elsewhere" / "big.gguf"
    model.parent.mkdir()
    model.write_bytes(b"GGUF")
    FakePopen.install(monkeypatch, "my-llama-server")
    st, r, _ = agent.exec("llama_server_start", {"exe": str(exe), "host": "0.0.0.0", "model_path": str(model), "port": 18123})
    assert st == 200 and r["ok"], r
    [cmd] = FakePopen.calls
    assert cmd[0] == str(exe) and cmd[cmd.index("-m") + 1] == str(model) and cmd[cmd.index("--host") + 1] == "0.0.0.0"


def test_delete_model(agent, models):
    (models / "pub").mkdir()
    (models / "pub" / "old.gguf").write_bytes(b"GGUF")
    st, r, _ = agent.exec("delete_model", {"path": "pub/old.gguf"})
    assert r["ok"] and not (models / "pub" / "old.gguf").exists(), r
    st, r, _ = agent.exec("delete_model", {"path": "../../x"})
    assert r["ok"] is False


@pytest.fixture()
def updatable(tmp_path, monkeypatch, files):
    """self_update в этом процессе: файл агента — временная копия, перезапуск не выполняется."""
    me = tmp_path / "agent_copy" / "node_agent.py"
    me.parent.mkdir()
    me.write_bytes((ROOT / "node_agent.py").read_bytes())
    monkeypatch.setattr(node_agent, "AGENT_FILE", str(me))
    monkeypatch.setattr(sys, "argv", [str(me)])
    restarts = []
    monkeypatch.setattr(node_agent, "_restart_after_update", lambda *a: restarts.append(a))
    return {"me": me, "restarts": restarts, "files": files}


def _publish(files, name, data):
    Files.blobs["/" + name] = data
    return files + "/" + name, hashlib.sha256(data).hexdigest()


def test_self_update_kept(agent, updatable):
    new = updatable["me"].read_bytes() + b"\n# e0a marker\n"
    url, sha = _publish(updatable["files"], "new.py", new)
    st, r, _ = agent.exec("self_update", {"url": url, "sha256": sha})
    assert r["ok"] and r["output"]["to"] == sha[:12], r
    assert updatable["me"].read_bytes() == new
    for _ in range(50):
        if updatable["restarts"]:
            break
        threading.Event().wait(0.05)
    assert updatable["restarts"], "перезапуск запрошен"


def test_self_update_same_build_is_noop_ok(agent, updatable):
    """Хаб шлёт «обновить всех» и узлам с той же сборкой — это не ошибка и не перезапуск."""
    src = updatable["me"].read_bytes()
    url, sha = _publish(updatable["files"], "same.py", src)
    st, r, _ = agent.exec("self_update", {"url": url, "sha256": sha})
    assert r["ok"] and r["output"].get("unchanged"), r
    assert updatable["restarts"] == []


def test_self_update_refuses_version_downgrade(agent, updatable):
    src = updatable["me"].read_bytes().decode("utf-8")
    old = src.replace('VERSION = "%s"' % node_agent.VERSION, 'VERSION = "1.9"', 1).encode("utf-8")
    assert old != src.encode("utf-8")
    url, sha = _publish(updatable["files"], "old.py", old)
    st, r, _ = agent.exec("self_update", {"url": url, "sha256": sha})
    assert r["ok"] is False and "откат" in r["error"], r
    assert updatable["me"].read_text(encoding="utf-8") == src


def test_agent_finds_own_modules_in_isolated_mode(tmp_path):
    """python -I (и ._pth установщика) не кладёт каталог скрипта в sys.path — агент добавляет его сам."""
    probe = ("import sys, importlib.util as u; s = u.spec_from_file_location('na', sys.argv[1]); m = u.module_from_spec(s); "
             "s.loader.exec_module(m); import shield; print('OK', sys.argv[2] in sys.path)")
    env = dict(os.environ, BLACKFOX_NO_TELEMETRY="1", BLACKFOX_NO_SENSORS="1")
    out = subprocess.run([sys.executable, "-I", "-c", probe, str(ROOT / "node_agent.py"), str(ROOT)], cwd=str(tmp_path), env=env,
                         capture_output=True, text=True, timeout=60, creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0))
    assert out.stdout.strip() == "OK True", out.stderr


@pytest.fixture()
def tls_files(tmp_path):
    """HTTPS-раздача с сертификатом от собственного ЦС (как у хаба с самоподписанным TLS)."""
    import shield
    ca = shield.ShieldCA(tmp_path / "ca")
    if not ca.openssl:
        pytest.skip("openssl не найден")
    ca.ensure()
    ctx = shield.server_context(ca.hub_crt, ca.hub_key, ca.ca_pem())
    srv = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Files)
    srv.socket = ctx.wrap_socket(srv.socket, server_side=True)
    t = threading.Thread(target=srv.serve_forever, daemon=True)
    t.start()
    yield "https://127.0.0.1:%d" % srv.server_address[1]
    srv.shutdown()
    srv.server_close()


def test_self_update_from_self_signed_hub_kept(agent, updatable, tls_files):
    """Без _create_unverified_context: TLS проверяется; непроверяемый сертификат принимается только по подписанной
    команде (peer_ip — её отправитель), — целостность тогда даёт sha256 из подписанного тела. Ревью Э0: отправитель
    может быть другим адресом той же машины хаба (LAN или 127.0.0.1 против tunnel_host 100.x) — обновление не ломается."""
    new = updatable["me"].read_bytes() + b"\n# e0a tls marker\n"
    url, sha = _publish(tls_files, "tls.py", new)
    import urllib.error
    with pytest.raises(urllib.error.URLError):
        node_agent._fetch_update(url, peer_ip=None)               # без подписанной команды — отказ
    assert node_agent._fetch_update(url, peer_ip="10.9.9.9") == new   # хаб дошёл до узла по другому адресу
    assert node_agent._fetch_update(url, peer_ip="127.0.0.1") == new
    r = node_agent.self_update(url, "0" * 64, peer_ip="10.9.9.9")     # подменённый файл не проходит: sha256 из команды
    assert not r["ok"] and "хэш" in r["error"], r
    st, r, _ = agent.exec("self_update", {"url": url, "sha256": sha})  # команда пришла с 127.0.0.1 — тот же хост
    assert r["ok"], r
    assert updatable["me"].read_bytes() == new


def test_llama_server_stop_only_llm_processes(monkeypatch):
    """Ревью Э0: llama_server_stop (SAFE, доступен admin) не завершает произвольный pid — хаб, Tailscale и прочее
    стоят; запущенный агентом сервер (свой exe с любым именем) по pid по-прежнему останавливается."""
    monkeypatch.setattr(node_agent, "llama_processes", lambda: [])
    r = node_agent.run_action("llama_server_stop", {"pid": os.getpid()}, local=True)
    assert not r["ok"] and "не llama-server" in r["error"], r
    assert node_agent.run_action("llama_server_stop", {"pid": "x; calc"}, local=True)["ok"] is False
    p = subprocess.Popen([sys.executable, "-c", "import time; time.sleep(60)"])
    try:
        monkeypatch.setattr(node_agent, "_LLAMA_STARTED", {p.pid: p})
        r = node_agent.run_action("llama_server_stop", {"pid": p.pid}, local=True)
        assert r["ok"], r
        p.wait(15)
    finally:
        if p.poll() is None:
            p.kill()
    # процесс из списка LLM-серверов узла — тоже можно
    q = subprocess.Popen([sys.executable, "-c", "import time; time.sleep(60)"])
    try:
        monkeypatch.setattr(node_agent, "llama_processes", lambda: [{"pid": q.pid, "name": "llama-server.exe", "cmd": "--port 8090"}])
        assert node_agent.run_action("llama_server_stop", {"pid": q.pid}, local=True)["ok"]
        q.wait(15)
    finally:
        if q.poll() is None:
            q.kill()
