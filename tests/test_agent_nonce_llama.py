"""Ревью Э0, второй проход: C5 — nonce подписи переживают перезапуск агента (повтор перехваченной команды закрыт);
C6 — llama_server_stop не завершает посторонний процесс (ps по имени исполняемого, завершившиеся pid забываются)."""
import os
import subprocess
import sys
import time

import pytest

from _agent_server import SECRET, agent, models, node_agent  # noqa: F401


@pytest.fixture()
def nonce_store(tmp_path, monkeypatch):
    monkeypatch.setattr(node_agent, "_nonce_seen", {})
    monkeypatch.setattr(node_agent, "_nonce_file", {"path": None, "fh": None, "ts": {}, "appended": 0, "compacted": 0.0,
                                                    "warned": False})
    yield tmp_path / "agent-nonces-8766.log"
    fh = node_agent._nonce_file.get("fh")
    if fh:
        fh.close()


def restart(monkeypatch, path):
    """Как новый процесс агента: память пуста, nonce — только из файла."""
    fh = node_agent._nonce_file.get("fh")
    if fh:
        fh.close()
    monkeypatch.setattr(node_agent, "_nonce_seen", {})
    monkeypatch.setattr(node_agent, "_nonce_file", {"path": None, "fh": None, "ts": {}, "appended": 0, "compacted": 0.0,
                                                    "warned": False})
    return node_agent.nonce_store_open(path)


def test_replay_after_restart_rejected(nonce_store, monkeypatch):
    path = nonce_store
    assert node_agent.nonce_store_open(path) == 0
    body = b'{"action": "disk_usage"}'
    h = node_agent.sign_headers(SECRET, "POST", "/exec", body)
    assert node_agent.verify_signature(SECRET, "POST", "/exec", body, h) == (True, "")
    assert node_agent.verify_signature(SECRET, "POST", "/exec", body, h)[0] is False       # повтор в том же процессе
    assert restart(monkeypatch, path) == 1
    ok, why = node_agent.verify_signature(SECRET, "POST", "/exec", body, h)               # повтор после перезапуска
    assert not ok and "повтор" in why, why
    assert node_agent.precheck_signature(h)[0] is False
    h2 = node_agent.sign_headers(SECRET, "POST", "/exec", body)                            # новая команда — проходит
    assert node_agent.verify_signature(SECRET, "POST", "/exec", body, h2) == (True, "")


def test_store_is_appended_and_expires_by_request_ts(nonce_store, monkeypatch):
    path = nonce_store
    old = int(time.time()) - node_agent.SIG_WINDOW_S * 3
    path.write_text("%d oldnonce0001\n%d freshnonce01\nmusor\n" % (old, int(time.time())), encoding="ascii")
    assert node_agent.nonce_store_open(path) == 1                         # просроченный по ts — не загружен
    text = path.read_text(encoding="ascii")
    assert "oldnonce0001" not in text and "freshnonce01" in text and "musor" not in text
    for _ in range(3):
        h = node_agent.sign_headers(SECRET, "GET", "/sysinfo")
        assert node_agent.verify_signature(SECRET, "GET", "/sysinfo", b"", h)[0]
    assert len(path.read_text(encoding="ascii").splitlines()) == 4        # дописывание, а не перезапись
    assert node_agent._nonce_file["appended"] == 3


def test_store_write_error_does_not_break(nonce_store, monkeypatch, capsys):
    bad = nonce_store.parent / "nodir" / "x" / "n.log"                    # каталога нет — запись не удаётся
    node_agent.nonce_store_open(bad)
    h = node_agent.sign_headers(SECRET, "GET", "/sysinfo")
    assert node_agent.verify_signature(SECRET, "GET", "/sysinfo", b"", h) == (True, "")
    assert node_agent.verify_signature(SECRET, "GET", "/sysinfo", b"", h)[0] is False       # в памяти — по-прежнему
    assert "nonce" in capsys.readouterr().err


def test_signed_requests_through_agent_with_store(agent, nonce_store, monkeypatch):
    """Возможность сохранена: подписанные чтение и команда через HTTP идут с включённым хранилищем."""
    node_agent.nonce_store_open(nonce_store)
    st, r, _ = agent.request("GET", "/sysinfo?light=1")
    assert st == 200, r
    st, r, _ = agent.exec("disk_usage")
    assert st == 200 and r["ok"], r
    assert len(nonce_store.read_text(encoding="ascii").splitlines()) == 2


def test_core_path_agent_persists_nonces(agent, tmp_path, monkeypatch):
    """Ревью Э0, третий проход: агент внутри ядра (blackfox_core.start_agent поднимает Handler сам, main() не зовёт)
    тоже хранит nonce — Handler включает хранилище в BLACKFOX_DATA при первом соединении с секретом; повтор той же
    команды после перезапуска ядра отвергается."""
    import http.client
    import json as _json
    monkeypatch.setenv("BLACKFOX_DATA", str(tmp_path))
    monkeypatch.setattr(node_agent, "_nonce_seen", {})
    body = _json.dumps({"action": "disk_usage", "args": {}}).encode()
    h = node_agent.sign_headers(SECRET, "POST", "/exec", body)

    def send():
        c = http.client.HTTPConnection("127.0.0.1", agent.port, timeout=10)
        try:
            c.request("POST", "/exec", body=body, headers=dict(h, **{"Content-Type": "application/json"}))
            r = c.getresponse()
            return r.status, r.read()
        finally:
            c.close()
    st, r = send()
    assert st == 200 and _json.loads(r)["ok"], r
    store = tmp_path / "agent-nonces.log"
    assert node_agent._nonce_file["path"] == str(store) and h["X-BF-Nonce"] in store.read_text(encoding="ascii")
    node_agent._nonce_file["fh"].close()                                   # «перезапуск ядра»: память пуста
    monkeypatch.setattr(node_agent, "_nonce_seen", {})
    monkeypatch.setattr(node_agent, "_nonce_file", {"path": None, "fh": None, "ts": {}, "appended": 0, "compacted": 0.0,
                                                    "warned": False})
    st, r = send()
    assert st == 403 and "повтор" in _json.loads(r)["reason"], r
    st, r, _ = agent.exec("disk_usage")                                    # новая команда — проходит
    assert st == 200 and r["ok"], r
    node_agent._nonce_file["fh"].close()


def test_no_data_dir_no_store_file(agent, monkeypatch):
    """Без каталога данных (хаб или тесты, импортирующие модуль) файл не заводится — и попытка одна на процесс."""
    st, r, _ = agent.exec("disk_usage")
    assert st == 200 and r["ok"], r
    assert node_agent._nonce_file["path"] is None and node_agent._nonce_file.get("tried") is True


# --- C6 ----------------------------------------------------------------------------------------------------------------
PS_COMM = """  101 /usr/bin/vim
  102 /usr/local/bin/llama-server
  103 /usr/bin/tail
  104 /Applications/LM Studio.app/Contents/MacOS/LM Studio
  105 /home/u/.lmstudio/bin/lms
  106 /usr/bin/films
  107 realms
  108 python3
"""
PS_ARGS = """  101 vim films.txt
  102 /usr/local/bin/llama-server -m x.gguf --port 8090
  103 tail -f llama-server.log
  104 /Applications/LM Studio.app/Contents/MacOS/LM Studio
  105 /home/u/.lmstudio/bin/lms server start
  106 /usr/bin/films
  107 realms --lms
  108 python3 node_agent.py llama
"""


def test_posix_ps_matches_executable_name_only(monkeypatch):
    monkeypatch.setattr(node_agent, "psutil", None)
    monkeypatch.setattr(node_agent, "IS_WIN", False)
    monkeypatch.setattr(node_agent, "_run", lambda cmd, timeout=15, **kw: (0, PS_COMM if "pid=,comm=" in cmd else PS_ARGS, ""))
    procs = {p["pid"]: p for p in node_agent.llama_processes()}
    assert sorted(procs) == [102, 104, 105], procs
    assert procs[102]["cmd"].endswith("--port 8090") and procs[104]["name"] == "LM Studio"
    killed = []
    monkeypatch.setattr(node_agent.os, "kill", lambda pid, sig: killed.append(pid))
    for pid in (101, 103, 106, 107, 108):                                  # посторонние — не останавливаются
        r = node_agent.run_action("llama_server_stop", {"pid": pid}, local=True)
        assert not r["ok"] and "не llama-server" in r["error"], (pid, r)
    assert node_agent.run_action("llama_server_stop", {"pid": 102}, local=True)["ok"]
    assert node_agent.run_action("llama_server_stop", {"port": 8090}, local=True)["ok"]
    assert node_agent.run_action("llama_server_stop", {"port": 80}, local=True)["ok"] is False      # 80 — не 8090
    assert killed == [102, 102]


def test_finished_started_pid_forgotten(monkeypatch):
    """Завершившийся сервер этого агента забывается: его pid ОС может отдать чужому процессу."""
    monkeypatch.setattr(node_agent, "llama_processes", lambda: [])
    p = subprocess.Popen([sys.executable, "-c", "pass"])
    p.wait(15)
    monkeypatch.setattr(node_agent, "_LLAMA_STARTED", {p.pid: p})
    r = node_agent.run_action("llama_server_stop", {"pid": p.pid}, local=True)
    assert not r["ok"] and "не llama-server" in r["error"], r
    assert node_agent._LLAMA_STARTED == {}


def test_started_server_stopped_by_port(monkeypatch):
    """Возможность сохранена: свой сервер (exe с любым именем) останавливается и по порту."""
    monkeypatch.setattr(node_agent, "llama_processes", lambda: [])
    p = subprocess.Popen([sys.executable, "-c", "import time; time.sleep(60)", "--port", "18091"])
    try:
        monkeypatch.setattr(node_agent, "_LLAMA_STARTED", {p.pid: p})
        r = node_agent.run_action("llama_server_stop", {"port": 18091}, local=True)
        assert r["ok"], r
        p.wait(15)
    finally:
        if p.poll() is None:
            p.kill()
