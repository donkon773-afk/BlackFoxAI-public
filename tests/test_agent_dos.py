"""Ревью Э0, второй проход (C0–C3): отказ в обслуживании агента узла.
C0+C1 — порт контура: сертификат узла (даже отозванного) слотов не занимает, хаб не ограничен SLOT_PER_IP;
C2 — ожидающие соединения ограничены на адрес и всего (до первого байта и до TLS-рукопожатия);
C3 — строка запроса и заголовки — за HEADER_S целиком, тело до проверки HMAC — со сроком. Всё на 127.0.0.x."""
import http.client
import http.server
import json
import os
import socket
import ssl
import threading
import time
from concurrent.futures import ThreadPoolExecutor

import pytest

from _agent_server import SECRET, agent, models, node_agent  # noqa: F401
from test_agent_body_limits import _signed_exec, holder, src_ok

import shield


def closed_within(s, seconds):
    """-> секунд до закрытия сокета сервером или None, если он ещё открыт через seconds."""
    t0 = time.time()
    s.settimeout(seconds)
    try:
        while True:
            if not s.recv(65536):
                return time.time() - t0
    except socket.timeout:
        return None
    except OSError:
        return time.time() - t0


def need(*addrs):
    if not all(src_ok(a) for a in addrs):
        pytest.skip("адреса 127.0.0.x недоступны для исходящих соединений")


# --- C2: ожидающие соединения ---------------------------------------------------------------------------------------
def test_pending_gate_limits():
    g = node_agent.PendingGate(per_ip=2, total=3)
    a1, a2 = g.enter("10.0.0.1"), g.enter("10.0.0.1")
    assert a1 and a2 and g.enter("10.0.0.1") is None                                   # на адрес
    b1 = g.enter("10.0.0.2")
    assert b1 and g.n == 3
    c1 = g.enter("10.0.0.3")              # предел заполнен: новый адрес вытесняет старейшее у адреса, где их больше всех
    assert c1 and g.evicted(a1) and not g.evicted(a2) and not g.evicted(b1)
    assert g.enter("10.0.0.2") is None    # у 10.0.0.2 одно — вытеснять у 10.0.0.1 (одно живое) ему нечего
    d1 = g.enter("10.0.0.4")              # новый адрес: живых по одному, у него 0 — вытесняет старейшее (a2)
    assert d1 and g.evicted(a2)
    assert g.enter("10.0.0.5") and g.enter("10.0.0.6") is None    # с вытесненными, но не закрытыми — не больше 2*total
    g.leave(a1)
    g.leave(a2)
    assert "10.0.0.1" not in g.by_ip and g.enter("10.0.0.7")
    node_agent._mark_trusted("10.0.0.9")                    # адрес хаба: общий предел не действует, на адрес — total
    try:
        hub = [g.enter("10.0.0.9") for _ in range(4)]
        assert all(hub[:3]) and hub[3] is None and not any(g.evicted(k) for k in hub[:3])
    finally:
        node_agent._trusted_ips.pop("10.0.0.9", None)


def test_pending_per_ip_closed_at_once(agent, monkeypatch):
    """Сверх PENDING_PER_IP соединений без единого байта с адреса — закрываются сразу, хаб с другого адреса работает."""
    need("127.0.0.2")
    monkeypatch.setattr(node_agent, "PENDING_PER_IP", 3)
    socks = [socket.create_connection(("127.0.0.1", agent.port), timeout=10, source_address=("127.0.0.2", 0))
             for _ in range(8)]
    try:
        closed = [s for s in socks if closed_within(s, 1.0) is not None]
        assert len(closed) == 5, len(closed)
        st, dt = _signed_exec(agent.port)
        assert st == 200 and dt < 3
    finally:
        for s in socks:
            s.close()


def test_pending_total_but_hub_passes(agent, monkeypatch):
    """Общий предел ожидающих: чужие адреса сверх PENDING_TOTAL — закрыты; адрес хаба (доверенный) — проходит."""
    need("127.0.0.2", "127.0.0.3")
    monkeypatch.setattr(node_agent, "PENDING_PER_IP", 3)
    monkeypatch.setattr(node_agent, "PENDING_TOTAL", 4)
    socks = []
    try:
        for src in ("127.0.0.2", "127.0.0.3"):
            for _ in range(3):
                socks.append(socket.create_connection(("127.0.0.1", agent.port), timeout=10, source_address=(src, 0)))
        closed = [s for s in socks if closed_within(s, 1.0) is not None]
        assert len(closed) == 2, len(closed)
        node_agent._mark_trusted("127.0.0.1")
        st, dt = _signed_exec(agent.port)
        assert st == 200 and dt < 3
    finally:
        for s in socks:
            s.close()


def test_pending_total_untrusted_hub_passes(agent, monkeypatch):
    """Ревью Э0, третий проход: сразу после перезапуска агента адрес хаба ещё не доверенный — общий предел ожидающих,
    занятый чужими адресами, его не отрезает: вытесняется самое старое соединение адреса, у которого их больше всех."""
    need("127.0.0.2", "127.0.0.3")
    monkeypatch.setattr(node_agent, "PENDING_PER_IP", 3)
    monkeypatch.setattr(node_agent, "PENDING_TOTAL", 5)
    socks = []
    try:
        for src in ("127.0.0.2", "127.0.0.2", "127.0.0.2", "127.0.0.3", "127.0.0.3"):
            socks.append(socket.create_connection(("127.0.0.1", agent.port), timeout=10, source_address=(src, 0)))
            time.sleep(0.05)
        time.sleep(0.3)
        assert node_agent._PENDING.n == 5
        node_agent._trusted_ips.clear()
        st, dt = _signed_exec(agent.port)                                     # POST хаба, адрес не доверенный
        assert st == 200 and dt < 3, (st, dt)
        assert closed_within(socks[0], 2) is not None                         # вытеснено старейшее у 127.0.0.2
        assert all(closed_within(s, 0.2) is None for s in socks[1:])
        st, r, _ = agent.request("GET", "/sysinfo?light=1")
        assert st == 200, r
    finally:
        for s in socks:
            s.close()


def test_raise_nofile_limit():
    try:
        import resource
    except ImportError:
        assert node_agent.raise_nofile_limit() is None            # Windows: модуля нет — ничего не делаем
        return
    before = resource.getrlimit(resource.RLIMIT_NOFILE)[0]
    node_agent.raise_nofile_limit()
    assert resource.getrlimit(resource.RLIMIT_NOFILE)[0] >= before


def test_no_select_for_first_byte():
    """select() не берёт дескрипторы ≥1024 — ожидание первого байта без него."""
    import inspect
    assert "select" not in inspect.getsource(node_agent.Handler._first_byte).split('"""')[-1]


# --- C3: slowloris ---------------------------------------------------------------------------------------------------
def test_slow_headers_cut_by_total_deadline(agent, monkeypatch):
    """Заголовки по байту: раньше таймаут — на каждый recv (120 с), соединение жило вечно; теперь HEADER_S целиком."""
    monkeypatch.setattr(node_agent, "HEADER_S", 1.0)
    s = socket.create_connection(("127.0.0.1", agent.port), timeout=10)
    try:
        s.sendall(b"GET /health HTTP/1.1\r\n")
        t0 = time.time()
        while time.time() - t0 < 6:
            try:
                s.sendall(b"X")
            except OSError:
                break
            if closed_within(s, 0.3) is not None:
                break
        assert time.time() - t0 < 4, "медленные заголовки не оборваны"
    finally:
        s.close()


def test_idle_connection_cut_after_first_byte_wait(agent, monkeypatch):
    monkeypatch.setattr(node_agent, "FIRST_BYTE_S", 0.5)
    s = socket.create_connection(("127.0.0.1", agent.port), timeout=10)
    try:
        dt = closed_within(s, 4)
        assert dt is not None and dt < 3, dt
    finally:
        s.close()


def test_slow_body_before_hmac_cut(agent, monkeypatch):
    """Подпись верного формата (precheck) без верного HMAC: тело по байту не держит слот (и запас хаба) вечно."""
    monkeypatch.setattr(node_agent, "HEADER_S", 1.0)
    s = holder(agent.port, length=1000)
    try:
        t0 = time.time()
        while time.time() - t0 < 6:
            try:
                s.sendall(b" ")
            except OSError:
                break
            if closed_within(s, 0.3) is not None:
                break
        assert time.time() - t0 < 4, "медленное тело не оборвано"
    finally:
        s.close()


def test_signed_body_still_read_normally(agent, monkeypatch):
    """Возможность сохранена: подписанная команда с телом в несколько сотен КБ проходит."""
    st, r, _ = agent.exec("disk_usage", {"pad": "x" * 600_000})
    assert st == 200 and r["ok"], r


# --- C0+C1: порт контура -----------------------------------------------------------------------------------------------
@pytest.fixture(scope="module")
def pki(tmp_path_factory):
    hub = shield.ShieldCA(tmp_path_factory.mktemp("hubca"))
    if not hub.openssl:
        pytest.skip("openssl не найден")
    hub.ensure([])
    ca_pem = hub.ca_pem()
    node_dir = tmp_path_factory.mktemp("node")
    pem, key = hub.issue("node:test", ips=["127.0.0.1"])
    shield.NodeCreds(node_dir).save({"ca_pem": ca_pem, "cert_pem": pem, "key_pem": key, "identity": "node:test"},
                                    "https://127.0.0.1:1")
    evil = tmp_path_factory.mktemp("evil")
    epem, ekey = hub.issue("node:evil", ips=["127.0.0.1"])
    hub.revoke("node:evil")                                  # отозванный узел: сертификат нашего ЦС остаётся
    (evil / "e.crt").write_text(epem, encoding="ascii")
    (evil / "e.key").write_text(ekey, encoding="ascii")
    return {"node_dir": node_dir, "hub": shield.client_context(ca_pem, hub.hub_crt, hub.hub_key),
            "evil": shield.client_context(ca_pem, evil / "e.crt", evil / "e.key")}


@pytest.fixture()
def shield_agent(pki, agent, monkeypatch):
    monkeypatch.setattr(node_agent, "_SHIELD_PENDING", node_agent.PendingGate())
    srv = node_agent.start_shield(pki["node_dir"], 0, "127.0.0.1")
    try:
        yield srv
    finally:
        srv.shutdown()
        srv.server_close()


def shield_get(pki, port, path, who="hub", src="127.0.0.1", timeout=20):
    c = shield.ShieldHTTPSConnection("127.0.0.1", port=port, context=pki[who], timeout=timeout, source_address=(src, 0))
    try:
        c.request("GET", path)
        r = c.getresponse()
        return r.status, r.read()
    finally:
        c.close()


def tls_connect(pki, port, who, src="127.0.0.1"):
    s = socket.create_connection(("127.0.0.1", port), timeout=10, source_address=(src, 0))
    s.sendall(shield.MAGIC)
    return pki[who].wrap_socket(s, server_hostname=None)


def test_shield_node_cert_takes_no_slot(pki, shield_agent, monkeypatch):
    """C0: сертификат узла (отозванного) — рвётся сразу после рукопожатия, слотов контура не занимает."""
    monkeypatch.setattr(node_agent, "_SHIELD_SLOTS", threading.BoundedSemaphore(2))
    port = shield_agent.server_address[1]
    for accept_peer in (shield_agent.accept_peer, None):   # None — вторая линия: проверка личности в handle()
        shield_agent.accept_peer = accept_peer
        evil = []
        try:
            for _ in range(6):
                try:
                    evil.append(tls_connect(pki, port, "evil"))
                except (OSError, ValueError):
                    pass
            time.sleep(0.5)
            for s in evil:
                assert closed_within(s, 2) is not None, "соединение узла не закрыто"
            st, body = shield_get(pki, port, "/health")
            assert st == 200 and json.loads(body)["ok"]
        finally:
            for s in evil:
                s.close()


def test_shield_hub_parallel_llm_not_capped(pki, shield_agent, monkeypatch):
    """C1: 12 параллельных запросов хаба к LLM через /llm/<порт> (больше SLOT_PER_IP=8) — все проходят."""
    class SlowLLM(http.server.BaseHTTPRequestHandler):
        protocol_version = "HTTP/1.1"

        def log_message(self, *a):
            pass

        def do_GET(self):
            time.sleep(1.0)
            body = b'{"data": []}'
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

    llm = http.server.ThreadingHTTPServer(("127.0.0.1", 0), SlowLLM)
    llm.daemon_threads = True
    threading.Thread(target=llm.serve_forever, daemon=True).start()
    try:
        lport = llm.server_address[1]
        monkeypatch.setattr(node_agent, "LLM_PROXY_PORTS", node_agent.LLM_PROXY_PORTS | {lport})
        port = shield_agent.server_address[1]
        with ThreadPoolExecutor(12) as ex:
            res = list(ex.map(lambda _: shield_get(pki, port, "/llm/%d/v1/models" % lport), range(12)))
        assert [st for st, _ in res] == [200] * 12, res
    finally:
        llm.shutdown()
        llm.server_close()


def test_shield_pending_limit_before_handshake(pki, shield_agent, monkeypatch):
    """C2: на порту контура — тот же предел ожидающих на адрес ДО TLS-рукопожатия; C3: рукопожатие со сроком целиком."""
    need("127.0.0.2")
    monkeypatch.setattr(node_agent, "PENDING_PER_IP", 3)
    monkeypatch.setattr(node_agent, "FIRST_BYTE_S", 1.0)
    monkeypatch.setattr(node_agent, "HEADER_S", 0.5)
    port = shield_agent.server_address[1]
    socks = [socket.create_connection(("127.0.0.1", port), timeout=10, source_address=("127.0.0.2", 0)) for _ in range(7)]
    try:
        time.sleep(0.3)
        st, body = shield_get(pki, port, "/health")              # хаб с другого адреса — проходит
        assert st == 200
        t0 = time.time()
        closed = [closed_within(s, 0.5) for s in socks]
        assert sum(c is not None for c in closed) >= 4, closed  # сверх предела — сразу
        slow = socks[[i for i, c in enumerate(closed) if c is None][0]] if None in closed else None
        if slow is not None:                                      # оставшиеся — по общему сроку, даже если капают байты
            for b in shield.MAGIC[:3]:
                try:
                    slow.sendall(bytes([b]))
                except OSError:
                    break
                if closed_within(slow, 0.4) is not None:
                    break
            assert closed_within(slow, 3) is not None and time.time() - t0 < 5
    finally:
        for s in socks:
            s.close()


def client_hello(ctx):
    """Первый кадр TLS-клиента хаба (ClientHello) — отправлять вручную, по частям."""
    out = ssl.MemoryBIO()
    o = ctx.wrap_bio(ssl.MemoryBIO(), out, server_side=False)
    try:
        o.do_handshake()
    except ssl.SSLWantReadError:
        pass
    return out.read()


def bio_get(ctx, port, path, pause):
    """GET через контур, ClientHello — двумя частями с паузой pause. -> строка статуса ответа."""
    s = socket.create_connection(("127.0.0.1", port), timeout=10)
    inc, out = ssl.MemoryBIO(), ssl.MemoryBIO()
    o = ctx.wrap_bio(inc, out, server_side=False)

    def pump(fn, *a):
        while True:
            try:
                return fn(*a)
            except ssl.SSLWantReadError:
                if out.pending:
                    s.sendall(out.read())
                chunk = s.recv(65536)
                if not chunk:
                    raise OSError("контур закрыл соединение")
                inc.write(chunk)
    try:
        try:
            o.do_handshake()
        except ssl.SSLWantReadError:
            pass
        hello = out.read()
        s.sendall(shield.MAGIC + hello[:20])
        time.sleep(pause)
        s.sendall(hello[20:])
        pump(o.do_handshake)
        o.write(("GET %s HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n" % path).encode())
        s.sendall(out.read())
        return pump(o.read, 65536).split(b"\r\n")[0]
    finally:
        s.close()


def test_shield_tls_handshake_total_deadline(pki, shield_agent, monkeypatch):
    """Ревью Э0, третий проход: срок FIRST_BYTE_S + HEADER_S — и на само TLS-рукопожатие (раньше wrap_socket отсоединял
    сокет, и shutdown по сроку его не доставал: ClientHello по байту держал соединение по 10 с на каждый recv)."""
    monkeypatch.setattr(node_agent, "FIRST_BYTE_S", 1.0)
    monkeypatch.setattr(node_agent, "HEADER_S", 0.5)
    port = shield_agent.server_address[1]
    hello = client_hello(pki["hub"])
    s = socket.create_connection(("127.0.0.1", port), timeout=10)
    try:
        s.sendall(shield.MAGIC)
        t0 = time.time()
        for i in range(len(hello)):
            try:
                s.sendall(hello[i:i + 1])
            except OSError:
                break
            if closed_within(s, 0.3) is not None:
                break
        assert time.time() - t0 < 3, "ClientHello по байту не оборван сроком"
        assert closed_within(s, 1) is not None
    finally:
        s.close()
    st, body = shield_get(pki, port, "/health")
    assert st == 200 and node_agent._SHIELD_PENDING.n == 0


def test_shield_slow_hub_handshake_resumes(pki, shield_agent):
    """Возможность сохранена: рукопожатие идёт кусками по PENDING_POLL_S — пауза хаба посреди ClientHello дольше куска
    его не рвёт (do_handshake после таймаута продолжается), пока не вышел общий срок."""
    port = shield_agent.server_address[1]
    assert bio_get(pki["hub"], port, "/health", node_agent.PENDING_POLL_S * 2.5) == b"HTTP/1.1 200 OK"


def test_shield_pending_total_untrusted_hub_passes(pki, shield_agent, monkeypatch):
    """Ревью Э0, третий проход: после перезапуска агента хаб ещё не доверенный — чужие адреса, заняв общий предел
    ожидающих рукопожатий (MAGIC и начало ClientHello, дальше тишина), его не отрезают."""
    need("127.0.0.2", "127.0.0.3")
    monkeypatch.setattr(node_agent, "PENDING_PER_IP", 3)
    monkeypatch.setattr(node_agent, "PENDING_TOTAL", 4)
    port = shield_agent.server_address[1]
    part = shield.MAGIC + client_hello(pki["hub"])[:5]
    socks = []
    try:
        for src in ("127.0.0.2", "127.0.0.2", "127.0.0.2", "127.0.0.3"):
            s = socket.create_connection(("127.0.0.1", port), timeout=10, source_address=(src, 0))
            s.sendall(part)
            socks.append(s)
            time.sleep(0.05)
        time.sleep(0.3)
        assert node_agent._SHIELD_PENDING.n == 4
        node_agent._trusted_ips.clear()
        st, body = shield_get(pki, port, "/health", timeout=5)
        assert st == 200
        assert closed_within(socks[0], 2) is not None                         # вытеснено старейшее у 127.0.0.2
        assert all(closed_within(s, 0.2) is None for s in socks[1:])
    finally:
        for s in socks:
            s.close()
