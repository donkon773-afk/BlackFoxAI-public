"""Teardown тестовых процессов (B25 critic 02.10): запускатель вышел, дочерний процесс слушает порт.

Так на ПК хаба 02.10 набралось 68 копий хаба: TreeProc.kill смотрел только на PID запускателя.
"""
import os
import socket
import subprocess
import sys

import pytest

from conftest import TreeProc, _listeners, free_port, wait_port

CHILD = "import socket,time,sys; s=socket.socket(); s.bind(('127.0.0.1', int(sys.argv[1]))); s.listen(); time.sleep(120)"
LAUNCHER = ("import subprocess,sys; subprocess.Popen([sys.executable, '-c', sys.argv[1], sys.argv[2]], "
            "creationflags=0x00000008)")   # DETACHED_PROCESS: дочерний переживает запускатель, как у venv-запускателя


@pytest.mark.skipif(os.name != "nt", reason="taskkill/netstat — Windows")
def test_kill_finishes_child_listening_on_port_after_launcher_exit():
    port = free_port()
    proc = TreeProc([sys.executable, "-c", LAUNCHER, CHILD, str(port)])
    proc.wait(30)                                   # запускатель вышел сам
    assert wait_port(port), "дочерний процесс должен слушать порт"
    proc.kill()
    assert not _listeners(port), "порт освобождён — дочерний процесс завершён"
    with pytest.raises(OSError):
        socket.create_connection(("127.0.0.1", port), timeout=1).close()


@pytest.mark.skipif(os.name != "nt", reason="taskkill/netstat — Windows")
def test_kill_leaves_foreign_listener_on_same_port():
    """B25 critic 02.10: teardown убивал любого слушателя порта из аргументов — и посторонний сервис тоже."""
    port = free_port()
    foreign = subprocess.Popen([sys.executable, "-c", CHILD, str(port)])     # чужой, запущен ДО тестового процесса
    try:
        assert wait_port(port)
        import time
        time.sleep(3)
        proc = TreeProc([sys.executable, "-c", "pass", str(port)])
        proc.wait(30)
        proc.kill()
        assert foreign.poll() is None and foreign.pid in _listeners(port), "посторонний слушатель не тронут"
    finally:
        foreign.kill()


@pytest.mark.skipif(os.name != "nt", reason="taskkill/netstat — Windows")
def test_kill_leaves_foreign_listener_started_after_testproc():
    """B25 critic 02.10 (2): посторонний python, запущенный ПОСЛЕ TreeProc на том же порту, — не наш потомок."""
    port = free_port()
    proc = TreeProc([sys.executable, "-c", "pass", str(port)])
    proc.wait(30)
    foreign = subprocess.Popen([sys.executable, "-c", CHILD, str(port)])     # не потомок proc
    try:
        assert wait_port(port)
        proc.kill()
        assert foreign.poll() is None and foreign.pid in _listeners(port), "посторонний слушатель не тронут"
    finally:
        foreign.kill()


@pytest.mark.skipif(os.name != "nt", reason="taskkill/netstat — Windows")
def test_teardown_kills_respawned_agent_on_port(tmp_path):
    """B44: процесс агента, перезапустившийся через self_update (DETACHED_PROCESS + выход родителя),
    должен полностью гаситься в teardown по номеру порта, не оставляя сирот."""
    from test_agent_update import _kill_agent
    port = free_port()
    proc = subprocess.Popen([sys.executable, "-c", LAUNCHER, CHILD, str(port)])
    proc.wait(30)
    assert wait_port(port), "дочерний процесс должен слушать порт"
    _kill_agent(port, tmp_path, proc)
    assert not _listeners(port), "порт освобождён, процесс завершён"
