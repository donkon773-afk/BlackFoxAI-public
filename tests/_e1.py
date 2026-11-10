"""Обвязка тестов Bastion Э1 (сессии, первичная настройка, окно login_enforce_at, lockout): своя копия хаба
с заранее заданными config.json и паролями, запросы с loopback и с адреса этой машины в LAN (как «удалённый» клиент),
сырые HTTP-ответы с заголовками (Set-Cookie). Живой хаб 8765 не трогается."""
import json
import socket
import urllib.error
import urllib.request

import pytest

from conftest import _spawn, free_port, setup_code, wait_port

NODES = {key: {"endpoint": "http://127.0.0.1:1/v1/chat/completions", "enabled": True,
               "telemetry": {"type": "local" if key == "pc_primary" else "none"}}
         for key in ("pc_primary", "macbook", "laptop_3070", "gtx_1060")}


def write_config(data, security=None):
    """config.json копии: узлы-заглушки (как conftest) и свой раздел security."""
    settings = {"connection": {"tunnel_host": "127.0.0.1"}, "telemetry": {"speedtest_interval_s": 0}}
    if security is not None:
        settings["security"] = security
    (data / "config.json").write_text(json.dumps({"nodes": NODES, "settings": settings}), encoding="utf-8")


def seed_passwords(data, **passwords):
    """secrets.json с паролями ролей до старта копии (super_admin=…, admin=…, user=…)."""
    from security_store import SecurityStore
    st = SecurityStore(data)
    for which, pw in passwords.items():
        st.set_password(which, pw)
    return st


def spawn(data, port=None):
    port = port or free_port()
    log = data / ("hub-%d.log" % port)
    proc = _spawn(["hub_server.py", str(port)], {"BLACKFOX_DATA": str(data)}, log)
    assert wait_port(port), log.read_text(encoding="utf-8")
    return {"base": "http://127.0.0.1:%d" % port, "port": port, "data": data, "proc": proc, "log": log}


def code_of(hub):
    return setup_code(hub["port"])


def lan_ip():
    """Адрес этой машины в частной сети — запрос с него хаб видит как не-loopback. Нет такого — тест пропускается."""
    try:
        s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
        s.connect(("10.255.255.255", 1))
        ip = s.getsockname()[0]
        s.close()
    except OSError:
        ip = ""
    import ipaddress
    if not ip or ip.startswith("127.") or not ipaddress.ip_address(ip).is_private:
        pytest.skip("нет адреса машины в частной сети для «удалённого» клиента")
    return ip


def remote_base(hub):
    return "http://%s:%d" % (lan_ip(), hub["port"])


def http(base, path, body=None, headers=None, method=None):
    """-> (код, тело JSON|bytes, заголовки ответа)."""
    data = json.dumps(body).encode() if body is not None else None
    h = {"Content-Type": "application/json"} if data is not None else {}
    h.update(headers or {})
    req = urllib.request.Request(base + path, data=data, method=method or ("POST" if data is not None else "GET"), headers=h)
    try:
        with urllib.request.urlopen(req, timeout=30) as r:          # копии в тестах — по http
            raw, code, hdrs = r.read(), r.status, r.headers
    except urllib.error.HTTPError as e:
        raw, code, hdrs = e.read(), e.code, e.headers
    try:
        return code, json.loads(raw or b"{}"), hdrs
    except ValueError:
        return code, raw, hdrs


def cookie_of(hdrs):
    """Пара имя=значение cookie сессии из Set-Cookie ответа и сама строка Set-Cookie."""
    for line in hdrs.get_all("Set-Cookie") or []:
        name_val = line.split(";", 1)[0]
        if name_val.split("=", 1)[0] in ("bf_s", "__Host-bf_s"):
            return name_val, line
    return "", ""
