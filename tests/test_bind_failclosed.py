"""Bastion Э1 (ADR L0): bind fail-closed.
bind=tailscale без адреса Tailscale больше не откатывается молча на 0.0.0.0: хаб ждёт и повторяет опрос (bind_wait_s),
не дождавшись — слушает только 127.0.0.1 (событие bind_fallback_loopback) и ждёт Tailscale дальше в фоне; когда адрес
появляется — открывает порт и на нём (после перезагрузки ПК хаб в итоге поднимается). Все интерфейсы — только bind=0.0.0.0."""
import importlib.util
import os
import socket
import threading
import time
import urllib.request

import pytest

from conftest import ROOT


@pytest.fixture()
def hs(tmp_path, monkeypatch):
    monkeypatch.setenv("BLACKFOX_DATA", str(tmp_path))
    spec = importlib.util.spec_from_file_location("bind_hub_%d" % id(tmp_path), ROOT / "hub_server.py")
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    monkeypatch.setattr(mod, "BIND_RETRY_S", 0.05)
    mod.BIND_STATE.update(mode="", addr="", fallback=False)
    return mod


def events(hs, name):
    p = hs.DATA_DIR / "security.log"
    return [line for line in (p.read_text(encoding="utf-8").splitlines() if p.exists() else []) if '"%s"' % name in line]


def test_explicit_modes(hs, monkeypatch):
    monkeypatch.setattr(hs, "tailscale_bind_addr", lambda: pytest.fail("Tailscale не опрашивается"))
    assert hs.resolve_bind("0.0.0.0") == "0.0.0.0"
    assert hs.resolve_bind("127.0.0.1") == "127.0.0.1"
    assert hs.resolve_bind("всё подряд") == "127.0.0.1", "непонятное значение — только эта машина, не все интерфейсы"
    assert not hs.BIND_STATE["fallback"]


def test_tailscale_missing_falls_back_to_loopback_not_all(hs, monkeypatch, capsys):
    monkeypatch.setattr(hs, "tailscale_bind_addr", lambda: "")
    t0 = time.time()
    assert hs.resolve_bind("tailscale", wait_s=0.4) == "127.0.0.1"
    assert time.time() - t0 >= 0.35, "сначала ждёт и повторяет"
    assert hs.BIND_STATE["fallback"] is True
    out = capsys.readouterr().out
    assert "ТОЛЬКО 127.0.0.1" in out and "0.0.0.0" in out and "жду" in out
    assert events(hs, "bind_fallback_loopback")


def test_tailscale_appears_while_waiting(hs, monkeypatch):
    calls = []

    def addr():
        calls.append(1)
        return "100.101.102.103" if len(calls) >= 4 else ""
    monkeypatch.setattr(hs, "tailscale_bind_addr", addr)
    assert hs.resolve_bind("tailscale", wait_s=30) == "100.101.102.103"
    assert len(calls) == 4 and not hs.BIND_STATE["fallback"]
    assert not events(hs, "bind_fallback_loopback")


def test_wait_setting_used(hs, monkeypatch):
    monkeypatch.setattr(hs, "tailscale_bind_addr", lambda: "")
    hs.config.settings["security"]["network"]["bind_wait_s"] = 0
    t0 = time.time()
    assert hs.resolve_bind("tailscale") == "127.0.0.1"
    assert time.time() - t0 < 5


def test_tailscale_bind_addr_requires_bindable_address(hs, monkeypatch):
    monkeypatch.setattr(hs.agentlib, "tailscale_status", lambda: {"available": True, "self": {"ips": ["100.64.250.250", "fd7a::1"]}})
    monkeypatch.setattr(hs.agentlib, "local_ips", lambda: [])
    assert hs.tailscale_bind_addr() == "", "адрес из статуса есть, но на интерфейсе его ещё нет — не готов"
    monkeypatch.setattr(hs.agentlib, "tailscale_status", lambda: {"available": False})
    monkeypatch.setattr(hs.agentlib, "local_ips", lambda: ["192.168.1.5"])
    assert hs.tailscale_bind_addr() == ""


def _free_port(ip):
    with socket.socket() as s:
        s.bind((ip, 0))
        return s.getsockname()[1]


def test_late_tailscale_opens_listener(hs, monkeypatch):
    """Хаб слушал только 127.0.0.1; Tailscale стал готов — второй слушатель на его адресе (здесь — 127.0.0.2 как подставной)."""
    late_ip = "127.0.0.2"
    try:
        port = _free_port(late_ip)
    except OSError:
        pytest.skip("127.0.0.2 недоступен на этой машине")
    state = {"ready": False}
    monkeypatch.setattr(hs, "TAILSCALE_WATCH_S", 0.05)
    monkeypatch.setattr(hs, "tailscale_bind_addr", lambda: late_ip if state["ready"] else "")
    hs.config.settings["connection"]["tunnel_host"] = "127.0.0.1"           # имя уже задано — ждём только адрес
    hs.BIND_STATE.update(mode="tailscale", addr="127.0.0.1", fallback=True)
    th = threading.Thread(target=hs.tailscale_watch_loop, args=(port,), daemon=True)
    th.start()
    time.sleep(0.3)
    assert th.is_alive() and hs.BIND_STATE["fallback"], "пока Tailscale не готов — ждём"
    state["ready"] = True
    th.join(10)
    assert not th.is_alive()
    srv = hs.BIND_STATE.get("late")
    try:
        assert hs.BIND_STATE["addr"] == late_ip and not hs.BIND_STATE["fallback"]
        with urllib.request.urlopen("http://%s:%d/api/auth/status" % (late_ip, port), timeout=10) as r:
            assert r.status == 200
        assert events(hs, "bind_tailscale_late")
    finally:
        if srv:
            srv.shutdown()
            srv.server_close()


def test_shield_reuses_resolved_address(hs, monkeypatch):
    """Контур не ждёт Tailscale повторно (запрос /api/security/shield не висит 2 минуты): берёт адрес основного порта."""
    hs.BIND_STATE.update(mode="tailscale", addr="127.0.0.1", fallback=True)
    hs.config.settings["security"]["bind"] = "tailscale"
    src = (ROOT / "hub_server.py").read_text(encoding="utf-8")
    body = src[src.index("def start_shield_server"):src.index("def stop_shield_server")]
    assert 'BIND_STATE["addr"]' in body and "wait_s=0" in body
    assert 'print("[!] Не удалось определить адрес Tailscale — слушаю 0.0.0.0")' not in src


def test_setup_reachable_on_loopback_when_bind_tailscale(tmp_path):
    """bind=tailscale слушает только адрес тейлнета, а первичная настройка — только с loopback: без пароля владельца
    (новый хаб, --reset-auth) хаб открывает порт и на 127.0.0.1, иначе его не настроить даже на своей машине.
    «Адрес Tailscale» здесь — адрес этой машины в LAN (подставной tailscale status)."""
    import json
    import re
    from _e1 import http, lan_ip, write_config
    from conftest import _spawn, free_port, wait_port
    fake = lan_ip()
    write_config(tmp_path, {"bind": "tailscale", "network": {"bind_wait_s": 0}})
    port = free_port()
    runner = tmp_path / "run_ts_hub.py"
    runner.write_text(
        "import runpy, sys\nsys.path.insert(0, %r)\nimport node_agent\n"
        "node_agent.tailscale_status = lambda: {'available': True, 'backend_state': 'Running', 'self': {'ips': [%r]}}\n"
        "sys.argv = ['hub_server.py', %r]\nrunpy.run_path(%r, run_name='__main__')\n"
        % (str(ROOT), fake, str(port), str(ROOT / "hub_server.py")), encoding="utf-8")
    log = tmp_path / "hub.log"
    proc = _spawn([str(runner)], {"BLACKFOX_DATA": str(tmp_path)}, log)
    try:
        assert wait_port(port), log.read_text(encoding="utf-8")
        text = log.read_text(encoding="utf-8")
        assert "bind %s" % fake in text and "127.0.0.1:%d" % port in text, text
        # с адреса «тейлнета» настройка закрыта, как и раньше
        st, r, _ = http("http://%s:%d" % (fake, port), "/api/auth/status")
        assert st == 200 and r["needs_setup"] and not r["can_setup"], r
        assert http("http://%s:%d" % (fake, port), "/api/state")[0] == 503
        # с loopback — можно: код BFS из консоли, пароль владельца
        base = "http://127.0.0.1:%d" % port
        st, r, _ = http(base, "/api/auth/status")
        assert st == 200 and r["can_setup"], r
        code = re.findall(r"BFS-[A-Z2-9]{4}-[A-Z2-9]{4}", log.read_text(encoding="utf-8"))[-1]
        st, r, _ = http(base, "/api/auth/setup", {"code": code, "password": "OwnerPass-123"}, {"X-BF-CSRF": "1"})
        assert st == 200 and r["role"] == "super_admin", r
        # после настройки — вход обязателен, loopback роли без входа не даёт
        st, r, _ = http(base, "/api/auth/status")
        assert not r["needs_setup"] and r["enabled"] and not r["authenticated"], r
        assert json.loads((tmp_path / "config.json").read_text(encoding="utf-8"))["settings"]["security"]["bind"] == "tailscale"
    finally:
        proc.kill()


def test_no_setup_loopback_when_password_set():
    """С паролем владельца второй слушатель на 127.0.0.1 при bind=tailscale не открывается (как до Э1 — только тейлнет)."""
    src = (ROOT / "hub_server.py").read_text(encoding="utf-8")
    body = src[src.index("def start_server"):src.index('if __name__ == "__main__":')]
    i = body.index("open_setup_loopback(")
    assert "security.needs_setup()" in body[max(0, i - 400):i] and 'bind not in ("0.0.0.0", "127.0.0.1")' in body[max(0, i - 400):i]


def test_setup_handler_rejects_non_loopback_itself(hs):
    """Вторая линия за _gate: сам r_auth_setup с не-loopback адреса (в том числе своего адреса машины) — 403, код не проверяется."""
    import email.message
    assert hs.security.needs_setup()
    code = hs.security.new_setup_code(10)
    for ip in ("100.64.1.2", "192.168.1.5", "10.0.0.7"):
        h = type("H", (), {"client_address": (ip, 1), "path": "/api/auth/setup", "headers": email.message.Message()})()
        st, r = hs.r_auth_setup({"code": code, "password": "OwnerPass-123"}, h, {})
        assert st == 403 and "localhost" in r["error"], (ip, st, r)
    assert hs.security.needs_setup() and hs.security.check_setup_code(code), "код не израсходован"
