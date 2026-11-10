"""Внутренний контур (docs/SHIELD.md): ЦС кластера, mTLS, спаривание по отпечатку,
маршрутизация хаб -> узел через контур, отзыв, строгий режим.

Отдельная копия хаба и ядра на свободных портах: контур включается только здесь,
общий сеансовый хаб из conftest не трогается.
"""
import http.client
import http.server
import json
import socket
import ssl
import subprocess
import sys
import threading
import os
import time
import urllib.request
from pathlib import Path

import pytest

from conftest import ADMIN_PW, USER_PW, Client, _spawn, free_port, wait_port

ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT))
import shield  # noqa: E402

CT = {"X-Control-Token": "t-shield"}


# ---------------------------------------------------------------------------
# модуль shield без сети
# ---------------------------------------------------------------------------
def test_pin_rules():
    full = "AB" * 32
    assert shield.pin_matches(full, full)
    assert shield.pin_matches("ab:ab:ab:ab:ab:ab:ab:ab:ab:ab", full)        # 20 hex префикса, любые разделители
    assert not shield.pin_matches(full[:19], full)                          # короче 80 бит — не принимаем
    assert not shield.pin_matches("CD" * 10, full)
    assert shield.normalise_pin("xyz") == ""


def test_ca_issue_revoke_constraints(tmp_path):
    ca = shield.ShieldCA(tmp_path)
    if not ca.openssl:
        pytest.skip("openssl не найден")
    assert ca.ensure(["100.101.1.2", "8.8.8.8"])
    assert not ca.ensure(["100.101.1.2"])                  # повторно ничего не выпускается
    import subprocess
    txt = subprocess.run([ca.openssl, "x509", "-in", str(ca.hub_crt), "-noout", "-ext", "subjectAltName"],
                         capture_output=True, text=True).stdout
    assert "100.101.1.2" in txt and "8.8.8.8" not in txt   # публичный адрес в лист хаба не попадает
    txt = subprocess.run([ca.openssl, "x509", "-in", str(ca.ca_crt), "-noout", "-ext", "nameConstraints"],
                         capture_output=True, text=True).stdout
    assert "100.64.0.0" in txt and "blackfox.internal" in txt
    pem, key = ca.issue("node:pc_9")
    der = shield.pem_to_der(pem)
    assert ca.is_active("node:pc_9", der)
    assert not ca.is_active("hub", der)
    pem2, _ = ca.issue("node:pc_9")                        # перевыпуск гасит старый сертификат
    assert not ca.is_active("node:pc_9", der) and ca.is_active("node:pc_9", shield.pem_to_der(pem2))
    assert ca.revoke("node:pc_9") and not ca.is_active("node:pc_9", shield.pem_to_der(pem2))
    with pytest.raises(shield.ShieldError):
        ca.issue("bad id with spaces")


# ---------------------------------------------------------------------------
# nameConstraints корня: соблюдают ли их клиенты контура (docs/SHIELD.md §3)
# ---------------------------------------------------------------------------
# RFC 6818 §4: ограничения в самоподписанном корне клиент вправе не применять,
# поэтому гарантия проверяется для каждого клиента отдельно. Листы выпускаются
# ключом ЦС в обход ShieldCA.issue (та чужих имён не пропустит) — как сделал бы
# укравший ca.key.
NC_CASES = [
    # (CN, subjectAltName, пройдёт ли проверку)
    ("example.com", "DNS:example.com", False),                      # чужой сайт
    ("example.com", "", False),                                     # чужой сайт только в CN (откат на CN)
    ("node:x", "IP:8.8.8.8", False),                                # публичный адрес
    ("www.blackfox.internal", "DNS:www.blackfox.internal", True),   # контроль: внутренняя зона
    ("node:x", "IP:100.101.1.2", True),                             # контроль: адрес тейлнета
    ("hub", "", True),                                              # CN «hub» ограничения не задевают: ключ ЦС = подмена хаба
]


@pytest.fixture(scope="module")
def nc_ca(tmp_path_factory):
    ca = shield.ShieldCA(tmp_path_factory.mktemp("nc"))
    if not ca.openssl:
        pytest.skip("openssl не найден")
    ca.ensure([])                  # тот же ЦС и те же nameConstraints, что на хабе
    return ca


def _stolen_key_leaf(ca, cn, san, td):
    key, csr, crt, ext = td / "leaf.key", td / "leaf.csr", td / "leaf.crt", td / "leaf.cnf"
    ca._genkey(key)
    ca._ossl(["req", "-new", "-key", str(key), "-subj", "/O=BlackFox/CN=" + cn, "-out", str(csr)])
    ext.write_text("basicConstraints=critical,CA:FALSE\nkeyUsage=critical,digitalSignature\n"
                   "extendedKeyUsage=serverAuth,clientAuth\n" + ("subjectAltName=%s\n" % san if san else ""),
                   encoding="ascii")
    ca._ossl(["x509", "-req", "-in", str(csr), "-CA", str(ca.ca_crt), "-CAkey", str(ca.ca_key),
              "-set_serial", "0x01", "-days", "30", "-sha256", "-extfile", str(ext), "-out", str(crt)])
    return crt, key


def _handshake(client_ctx, server_ctx, server_hostname=None):
    """TLS-рукопожатие в памяти (MemoryBIO): без сокетов, портов и хаба.
    -> (клиент, сервер, {сторона: ошибка})."""
    c_in, c_out, s_in, s_out = (ssl.MemoryBIO() for _ in range(4))
    ends = {"client": (client_ctx.wrap_bio(c_in, c_out, server_hostname=server_hostname), c_out, s_in),
            "server": (server_ctx.wrap_bio(s_in, s_out, server_side=True), s_out, c_in)}
    done, errors = set(), {}
    for _ in range(10):
        for side, (obj, out, peer_in) in ends.items():
            if side in done or side in errors:
                continue
            try:
                obj.do_handshake()
                done.add(side)
            except ssl.SSLWantReadError:
                pass
            except ssl.SSLError as e:
                errors[side] = e
            peer_in.write(out.read())
        if errors or len(done) == 2:
            break
    return ends["client"][0], ends["server"][0], errors


@pytest.mark.parametrize("cn,san,allowed", NC_CASES,
                         ids=["dns-example.com", "cn-example.com", "ip-8.8.8.8", "dns-blackfox.internal", "ip-tailnet", "hub-no-san"])
def test_name_constraints_enforced(nc_ca, tmp_path, cn, san, allowed):
    ca, ca_pem = nc_ca, nc_ca.ca_pem()
    crt, key = _stolen_key_leaf(ca, cn, san, tmp_path)
    host = san.split(":", 1)[1] if san else cn
    # 1) openssl CLI — тот, которым хаб выпускает сертификаты
    r = subprocess.run([ca.openssl, "verify", "-CAfile", str(ca.ca_crt), str(crt)], capture_output=True, text=True, errors="replace")
    out = r.stdout + r.stderr
    assert (r.returncode == 0 and ": OK" in out) if allowed else (r.returncode != 0 and "permitted subtree violation" in out), out
    # 2) Python ssl, клиент контура (приложение -> хаб, хаб -> узел): shield.client_context проверяет сервер
    c1, _, e1 = _handshake(shield.client_context(ca_pem), shield.server_context(crt, key, ca_pem))
    # 3) Python ssl, обычная программа, доверяющая корню: проверка имени включена, идём «на example.com»
    generic = ssl.SSLContext(ssl.PROTOCOL_TLS_CLIENT)
    generic.load_verify_locations(cadata=ca_pem)
    c3, _, e3 = _handshake(generic, shield.server_context(crt, key, ca_pem), server_hostname=host)
    # 4) Python ssl, сервер контура с mTLS (порт узла, NodeCreds.server_ctx) проверяет клиента
    _, s4, e4 = _handshake(shield.client_context(ca_pem, crt, key),
                           shield.server_context(ca.hub_crt, ca.hub_key, ca_pem, require_client=True))
    if allowed:
        assert not (e1 or e3 or e4), (e1, e3, e4)
        assert shield.peer_identity(c1) == shield.peer_identity(c3) == shield.peer_identity(s4) == cn
    else:
        for e in (e1.get("client"), e3.get("client"), e4.get("server")):
            assert isinstance(e, ssl.SSLCertVerificationError) and e.verify_message == "permitted subtree violation", (e1, e3, e4)


# ---------------------------------------------------------------------------
# хаб + ядро узла
# ---------------------------------------------------------------------------
class FakeLLM(http.server.BaseHTTPRequestHandler):
    """OpenAI-совместимый сервер: слушает только 127.0.0.1 — достучаться можно лишь через прокси контура."""
    protocol_version = "HTTP/1.1"

    def log_message(self, *a):
        pass

    def do_GET(self):
        b = json.dumps({"data": [{"id": "fake-model"}]}).encode()
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(b)))
        self.end_headers()
        self.wfile.write(b)

    def do_POST(self):
        n = int(self.headers.get("Content-Length") or 0)
        req = json.loads(self.rfile.read(n) or b"{}")
        if req.get("stream"):
            self.send_response(200)
            self.send_header("Content-Type", "text/event-stream")
            self.send_header("Connection", "close")
            self.end_headers()
            for piece in ("через ", "контур"):
                self.wfile.write(b"data: " + json.dumps({"choices": [{"delta": {"content": piece}}]}).encode() + b"\n\n")
                self.wfile.flush()
            self.wfile.write(b"data: [DONE]\n\n")
            self.close_connection = True
            return
        b = json.dumps({"choices": [{"message": {"content": "через контур"}}], "usage": {"completion_tokens": 2}}).encode()
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(b)))
        self.end_headers()
        self.wfile.write(b)


def _second_loopback_ok():
    try:
        with socket.socket() as s:
            s.bind(("127.0.0.2", 0))
        return True
    except OSError:
        return False


@pytest.fixture(scope="module")
def env(tmp_path_factory):
    hdata = tmp_path_factory.mktemp("shieldhub")
    hport, sport, nport = free_port(), free_port(), free_port()
    hub = _spawn(["hub_server.py", str(hport)], {"BLACKFOX_DATA": str(hdata)}, hdata / "hub.log")
    assert wait_port(hport), (hdata / "hub.log").read_text(encoding="utf-8")
    anon = Client(f"http://127.0.0.1:{hport}")
    st, r = anon.call("/api/auth/setup", {"admin_password": ADMIN_PW, "user_password": USER_PW})
    assert st == 200, r
    admin = Client(anon.base, cid="shield-admin")
    st, r = admin.call("/api/auth/login", {"password": ADMIN_PW, "role": "admin"})
    admin.token = r["token"]
    admin.password = ADMIN_PW          # Bastion Э0b: опасные маршруты просят повторный пароль — клиент даёт его сам, как интерфейс

    llm = http.server.ThreadingHTTPServer(("127.0.0.1", 0), FakeLLM)
    threading.Thread(target=llm.serve_forever, daemon=True).start()
    llm_port = llm.server_address[1]

    cdata = tmp_path_factory.mktemp("shieldcore")
    cport, aport = free_port(), free_port()
    core = _spawn(["blackfox_core.py", "--mode", "node", "--hub", anon.base, "--agent-port", str(aport), "--shield-port", str(nport),
                   "--control", str(cport), "--control-token", CT["X-Control-Token"], "--data", str(cdata)],
                  {"BLACKFOX_LLM_PORTS": str(llm_port)}, cdata / "core.out")
    assert wait_port(cport), (cdata / "core.out").read_text(encoding="utf-8")
    yield {"hub": hub, "anon": anon, "admin": admin, "hport": hport, "sport": sport, "nport": nport, "hdata": hdata,
           "core": Client(f"http://127.0.0.1:{cport}"), "cport": cport, "aport": aport, "cdata": cdata, "llm_port": llm_port}
    core.kill()
    hub.kill()
    llm.shutdown()


def test_shield_off_by_default(env):
    st, r = env["anon"].call("/shield/info")
    assert st == 404
    st, r = env["admin"].call("/api/security/shield", {"action": "status"})
    assert st == 200 and not r["shield"]["enabled"] and "checks" in r["tailscale"]


def test_user_cannot_touch_shield_or_security(env):
    u = Client(env["anon"].base, cid="shield-user")
    st, r = u.call("/api/auth/login", {"password": USER_PW, "role": "user"})
    u.token = r["token"]
    st, r = u.call("/api/security/shield", {"action": "enable"})
    assert st == 403
    # B21: контур не включается через общие настройки. Bastion Э0b: раздел security супер-админ меняет и через
    # /api/settings (с повторным паролем), но только проверяемые ключи — запрос с shield отклонён целиком (400)
    st, r = env["admin"].call("/api/settings", {"security": {"shield": {"enabled": True}, "restrict_network": False}})
    assert st == 400, r
    st, r = env["admin"].call("/api/settings")
    assert not r["settings"]["security"].get("shield", {}).get("enabled")
    assert r["settings"]["security"]["restrict_network"] is True


def test_enable_and_info(env):
    st, r = env["admin"].call("/api/security/shield", {"action": "enable", "port": env["sport"], "node_port": env["nport"]})
    assert st == 200 and r["shield"]["active"] and r["shield"]["running"], r
    env["pin"] = r["shield"]["pin"]
    assert wait_port(env["sport"])
    st, info = env["anon"].call("/shield/info")
    assert st == 200 and shield.cert_pin(info["ca_pem"]) == env["pin"] and info["port"] == env["sport"]
    st, code = env["admin"].call("/api/security/pair_code", {"minutes": 5})
    assert st == 200 and code["shield"]["pin"] == env["pin"] and ("pin=" + env["pin"]) in code["link"]


def test_pair_wrong_pin_refused(env):
    st, code = env["admin"].call("/api/security/pair_code", {"minutes": 5})
    st, r = env["core"].call("/control/pair", {"hub_url": env["anon"].base, "code": code["code"], "ca_pin": "0" * 24}, headers=CT)
    assert st == 409 and r.get("mitm_suspected"), r
    st, r = env["core"].call("/control/pair", {"hub_url": env["anon"].base, "code": code["code"], "ca_pin": "ABC"}, headers=CT)
    assert st == 400                                             # слишком короткий отпечаток
    assert not (env["cdata"] / "shield" / "node.key").exists()


def test_pair_with_pin(env):
    st, code = env["admin"].call("/api/security/pair_code", {"minutes": 5})
    st, r = env["core"].call("/control/pair", {"hub_url": env["anon"].base, "code": code["code"], "ca_pin": env["pin"][:20]}, headers=CT)
    assert st == 200 and r["shield"] and not r["tofu"], r
    time.sleep(1.5)                                              # ядро перезапускается (exec) с портом контура
    assert wait_port(env["cport"]) and wait_port(env["nport"])
    for _ in range(40):
        try:
            st, s = env["core"].call("/control/status", headers=CT)
            if st == 200 and s["shield"]["running"]:
                break
        except OSError:
            pass
        time.sleep(0.25)
    assert s["shield"]["paired"] and s["shield"]["running"] and s["shield"]["identity"].startswith("node:"), s
    assert s["hub_url"].startswith("https://") and s["hub_url"].endswith(":%d" % env["sport"])
    env["identity"] = s["shield"]["identity"]
    env["node_key"] = s["node_key"]
    # открытый агент больше не слушает тейлнет: 0.0.0.0 -> 127.0.0.1
    with pytest.raises(OSError):
        socket.create_connection(("127.0.0.2", env["aport"]), timeout=1).close()


def test_ui_and_login_through_shield(env):
    st, body = env["core"].call("/", raw=True)
    assert st == 200 and b"BlackFox" in body
    st, r = env["core"].call("/control/login", {"role": "admin", "password": ADMIN_PW}, headers=CT)
    assert st == 200 and r.get("token"), r
    st, r = env["core"].call("/api/auth/status", {}, headers={"X-BF-Auth": r["token"]})
    assert st == 200 and r["authenticated"]


def test_shield_port_rejects_strangers(env):
    ca_pem = env["anon"].call("/shield/info")[1]["ca_pem"]
    url = "https://127.0.0.1:%d/api/auth/status" % env["sport"]
    # без сертификата клиента (браузер/новый узел) API доступно как обычно — по паролю
    post = lambda: urllib.request.Request(url, data=b"{}", method="POST", headers={"Content-Type": "application/json"})
    r = shield.opener(ca_pem, "hub").open(post(), timeout=10)
    assert r.status == 200 and "authenticated" in json.loads(r.read())
    # к порту узла без сертификата хаба — отказ на уровне TLS
    with pytest.raises(Exception):
        shield.opener(ca_pem, env["identity"]).open("https://127.0.0.1:%d/telemetry" % env["nport"], timeout=10).read()
    # чужой ЦС не принимается
    other = shield.ShieldCA(env["hdata"] / "other")
    other.ensure([])
    with pytest.raises(Exception):
        shield.opener(other.ca_pem(), "hub").open(post(), timeout=10).read()


@pytest.mark.skipif(not _second_loopback_ok(), reason="нет 127.0.0.2")
def test_hub_to_node_via_shield(env):
    """Узел «на другом адресе» 127.0.0.2: и агент, и LLM там закрыты (слушают 127.0.0.1),
    поэтому ответ возможен только через порт контура узла."""
    key = env["node_key"]
    st, r = env["admin"].call("/api/node/update", {"node_key": key, "endpoint": "http://127.0.0.2:%d/v1/chat/completions" % env["llm_port"],
                                                   "model": "fake-model", "enabled": True,
                                                   "telemetry": {"type": "agent", "url": "http://127.0.0.2:%d" % env["aport"]}})
    assert st == 200, r
    st, r = env["admin"].call("/api/node/test", {"node_key": key, "prompt": "hi"})
    assert st == 200 and r.get("content") == "через контур", r
    ok = False
    for _ in range(40):
        st, t = env["admin"].call("/api/telemetry")
        n = (t.get("nodes") or t).get(key) if isinstance(t, dict) else None
        if n and n.get("online"):
            ok = True
            break
        time.sleep(0.25)
    assert ok, t


def test_strict_mode_blocks_legacy_api(env):
    st, r = env["admin"].call("/api/security/shield", {"action": "strict", "on": True})
    assert st == 200 and r["shield"]["strict"]
    try:
        if _second_loopback_ok():
            c = http.client.HTTPConnection("127.0.0.1", env["hport"], timeout=10, source_address=("127.0.0.2", 0))
            c.request("POST", "/api/auth/status", body=b"{}", headers={"Content-Type": "application/json"})
            resp = c.getresponse()
            data = json.loads(resp.read() or b"{}")
            assert resp.status == 403 and data.get("shield_required"), data
        st, r = env["admin"].call("/api/auth/status", {})         # с loopback хаба — по-прежнему можно
        assert st == 200
    finally:
        env["admin"].call("/api/security/shield", {"action": "strict", "on": False})


def test_revoke_cuts_node(env):
    st, r = env["admin"].call("/api/security/shield", {"action": "revoke", "identity": env["identity"]})
    assert st == 200 and env["identity"] in r["shield"]["revoked"]
    st, r = env["core"].call("/api/auth/status", {})
    assert st == 502, r                                          # хаб рвёт соединение с отозванным сертификатом


@pytest.mark.skipif(os.name != "nt", reason="icacls — Windows")
def test_key_acl_uses_token_sid_not_username(tmp_path, monkeypatch):
    """B22 critic 02.10: _restrict брал USERNAME (наследуется от родителя) и не проверял icacls —
    под другой учётной записью ключ ЦС становился нечитаемым, а ошибка терялась."""
    import shield as sh
    monkeypatch.setenv("USERNAME", "SYSTEM")        # существующая чужая учётная запись — старый код отрезал бы нас
    key = tmp_path / "ca.key"
    key.write_text("secret", encoding="ascii")
    sh._restrict(key)
    assert key.read_text(encoding="ascii") == "secret", "владелец процесса читает свой ключ"
    with pytest.raises(sh.ShieldError, match="icacls"):
        sh._restrict(tmp_path / "нет-такого-файла.key")
