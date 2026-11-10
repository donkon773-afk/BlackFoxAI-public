"""M6 (Э0a): доступ проверяется ДО чтения тела; /exec ≤ 1 МБ (413), /upload — свой предел и только с подписью;
/speedtest, /downloads, /actions — по подписи; одновременных соединений не больше MAX_THREADS."""
import json
import os
import socket
import threading
import time

import pytest

from _agent_server import SECRET, agent, models, node_agent  # noqa: F401


def raw_request(port, head_lines, send_body=b"", timeout=10):
    """Отправить только заголовки (и, может быть, кусок тела) и вернуть (статус, заголовки, тело, секунды до ответа).
    Тело целиком не шлём: если сервер ждал бы его, ответ не пришёл бы до тайм-аута."""
    s = socket.create_connection(("127.0.0.1", port), timeout=timeout)
    try:
        t0 = time.time()
        s.sendall(("\r\n".join(head_lines) + "\r\n\r\n").encode() + send_body)
        buf = b""
        while b"\r\n\r\n" not in buf:
            chunk = s.recv(65536)
            if not chunk:
                break
            buf += chunk
        head, _, rest = buf.partition(b"\r\n\r\n")
        lines = head.decode("latin-1").split("\r\n")
        hdrs = {k.strip().lower(): v.strip() for k, v in (l.split(":", 1) for l in lines[1:] if ":" in l)}
        n = int(hdrs.get("content-length", "0"))
        while len(rest) < n:
            chunk = s.recv(65536)
            if not chunk:
                break
            rest += chunk
        return int(lines[0].split()[1]), hdrs, rest, time.time() - t0
    finally:
        s.close()


def head(port, method, path, length, extra=()):
    return [f"{method} {path} HTTP/1.1", f"Host: 127.0.0.1:{port}", "Content-Type: application/octet-stream",
            f"Content-Length: {length}", *extra]


def sig_lines(method, path, body=b""):
    return [f"{k}: {v}" for k, v in node_agent.sign_headers(SECRET, method, path, body).items()]


def test_unauthenticated_50mb_upload_rejected_without_reading_body(agent):
    st, h, body, dt = raw_request(agent.port, head(agent.port, "POST", "/upload", 50_000_000), b"\0" * 1000)
    assert st == 403 and h.get("connection") == "close" and dt < 5, (st, h, body)


def test_signed_upload_kept_and_capped(agent):
    st, r, _ = agent.request("POST", "/upload", b"\0" * 300_000, sign=False, headers=dict(node_agent.sign_headers(SECRET, "POST", "/upload", b"")))
    assert st == 200 and r["received"] == 300_000, r
    st, h, body, dt = raw_request(agent.port, head(agent.port, "POST", "/upload", node_agent.UPLOAD_MAX_BODY + 1, sig_lines("POST", "/upload")))
    assert st == 413 and dt < 5


def test_exec_over_1mb_is_413_without_reading(agent):
    st, h, body, dt = raw_request(agent.port, head(agent.port, "POST", "/exec", 2 * 1024 * 1024, sig_lines("POST", "/exec", b"x")), b"{")
    assert st == 413 and h.get("connection") == "close" and dt < 5, body


def test_unsigned_exec_rejected_before_body(agent):
    st, h, body, dt = raw_request(agent.port, head(agent.port, "POST", "/exec", 900_000), b"{")
    assert st == 403 and dt < 5 and json.loads(body)["reason"] == "нет подписи"
    bad = ["X-BF-Ts: 1", "X-BF-Nonce: abcdefgh", "X-BF-Sig: " + "0" * 64]
    st, h, body, dt = raw_request(agent.port, head(agent.port, "POST", "/exec", 900_000, bad), b"{")
    assert st == 403 and dt < 5 and "устарела" in json.loads(body)["reason"]


def test_chunked_and_unknown_paths_not_read(agent):
    st, h, body, dt = raw_request(agent.port, [f"POST /exec HTTP/1.1", f"Host: 127.0.0.1:{agent.port}", "Transfer-Encoding: chunked"], b"5\r\nhello")
    assert st == 411 and dt < 5
    st, h, body, dt = raw_request(agent.port, head(agent.port, "POST", "/whatever", 10_000_000))
    assert st == 404 and dt < 5


def test_reads_require_signature_when_enrolled(agent):
    for path in ("/speedtest?bytes=2000", "/downloads", "/sysinfo"):
        st, r, _ = agent.request("GET", path, sign=False)
        assert st == 403, path
    st, data, _ = agent.request("GET", "/speedtest?bytes=2000")
    assert st == 200 and len(data) == 2000
    st, r, _ = agent.request("GET", "/downloads")
    assert st == 200 and "downloads" in r
    st, r, _ = agent.request("GET", "/actions")
    assert st == 200 and r["build"] == node_agent.BUILD
    # /actions с loopback — без подписи: так живость проверяют local_agent.ps1 и сам агент после обновления
    st, r, _ = agent.request("GET", "/actions", sign=False)
    assert st == 200 and "shell" in r["actions"]


def holder(port, src="127.0.0.1", length=100):
    """Запрос, который держит слот: POST /exec с подписью верного формата (precheck проходит, HMAC — нет) и недосланным
    телом — слот занят, пока читается тело. -> сокет (закрыть — освободить)."""
    s = socket.create_connection(("127.0.0.1", port), timeout=10, source_address=(src, 0))
    forged = ["X-BF-Ts: %d" % int(time.time()), "X-BF-Nonce: " + os.urandom(8).hex(), "X-BF-Sig: " + "0" * 64]
    s.sendall(("\r\n".join(head(port, "POST", "/exec", length, forged)) + "\r\n\r\n{").encode())
    return s


def src_ok(addr):
    s = socket.socket()
    try:
        s.bind((addr, 0))
        return True
    except OSError:
        return False
    finally:
        s.close()


def test_connection_slots_bounded(agent, monkeypatch):
    assert node_agent.MAX_THREADS == 32 and isinstance(node_agent._CONN_SLOTS, type(threading.BoundedSemaphore(1)))
    monkeypatch.setattr(node_agent, "_CONN_SLOTS", threading.BoundedSemaphore(1))
    monkeypatch.setattr(node_agent, "SLOT_WAIT_S", 0.3)
    hold = holder(agent.port)                                                  # занят единственный слот (читается тело)
    try:
        time.sleep(0.5)
        st, h, body, dt = raw_request(agent.port, [f"GET /health HTTP/1.1", f"Host: 127.0.0.1:{agent.port}"])
        assert st == 503
    finally:
        hold.close()
    for _ in range(50):                                                         # слот вернулся
        st, h, body, dt = raw_request(agent.port, [f"GET /health HTTP/1.1", f"Host: 127.0.0.1:{agent.port}", "Connection: close"])
        if st == 200:
            break
        time.sleep(0.1)
    assert st == 200


def test_keepalive_idle_does_not_hold_slot(agent, monkeypatch):
    """Простаивающее keep-alive соединение между запросами слота не держит (ревью Э0, второй проход)."""
    monkeypatch.setattr(node_agent, "_CONN_SLOTS", threading.BoundedSemaphore(1))
    monkeypatch.setattr(node_agent, "SLOT_WAIT_S", 0.3)
    import http.client
    hold = http.client.HTTPConnection("127.0.0.1", agent.port, timeout=10)
    try:
        hold.request("GET", "/health")
        r = hold.getresponse()
        assert r.status == 200 and r.read()
        st, h, body, dt = raw_request(agent.port, [f"GET /health HTTP/1.1", f"Host: 127.0.0.1:{agent.port}"])
        assert st == 200
        sock = hold.sock
        hold.request("GET", "/health")                                         # то же соединение keep-alive живо
        r = hold.getresponse()
        assert r.status == 200 and r.read() and hold.sock is sock
    finally:
        hold.close()


def _signed_exec(port, src="127.0.0.1", timeout=10):
    import http.client
    import json as _json
    from _agent_server import SECRET
    raw = _json.dumps({"action": "disk_usage", "args": {}}).encode()
    h = {"Content-Type": "application/json", "Content-Length": str(len(raw)), **node_agent.sign_headers(SECRET, "POST", "/exec", raw)}
    c = http.client.HTTPConnection("127.0.0.1", port, timeout=timeout, source_address=(src, 0))
    try:
        t0 = time.time()
        c.request("POST", "/exec", body=raw, headers=h)
        r = c.getresponse()
        r.read()
        return r.status, time.time() - t0
    finally:
        c.close()


def test_idle_and_slow_sockets_do_not_starve_hub(agent, monkeypatch):
    """Ревью Э0: простаивающие и медленные (заголовки по байту) сокеты слотов не занимают вовсе; занятые запросами
    слоты не отрезают хаб: запас HUB_RESERVE — по доказанной подписи. Сразу после перезапуска агента (адрес хаба ещё
    не доверенный) его делает доверенным первый подписанный GET (HMAC — по заголовкам), дальше и POST — из запаса."""
    if not all(src_ok(a) for a in ("127.0.0.2", "127.0.0.3", "127.0.0.4", "127.0.0.5")):
        pytest.skip("адреса 127.0.0.x недоступны для исходящих соединений")
    monkeypatch.setattr(node_agent, "_CONN_SLOTS", threading.BoundedSemaphore(4))
    monkeypatch.setattr(node_agent, "SLOT_WAIT_S", 0.3)
    socks = []
    try:
        for _ in range(40):                                                    # 40 сокетов без единого байта
            try:
                socks.append(socket.create_connection(("127.0.0.1", agent.port), timeout=10, source_address=("127.0.0.2", 0)))
            except OSError:
                pass
        for _ in range(6):                                                     # медленные: строка запроса без конца заголовков
            s = socket.create_connection(("127.0.0.1", agent.port), timeout=10, source_address=("127.0.0.3", 0))
            s.sendall(b"GET /health HTTP/1.1\r\n")
            socks.append(s)
        time.sleep(0.5)
        st, dt = _signed_exec(agent.port)
        assert st == 200 and dt < 3, (st, dt)
        s = socket.create_connection(("127.0.0.1", agent.port), timeout=10, source_address=("127.0.0.4", 0))
        try:                                                                  # слоты свободны и для неподписанного
            s.sendall(("GET /health HTTP/1.1\r\nHost: 127.0.0.1:%d\r\nConnection: close\r\n\r\n" % agent.port).encode())
            assert s.recv(65536).startswith(b"HTTP/1.1 200")
        finally:
            s.close()
        for _ in range(4):                                                     # 4 запроса заняли все общие слоты
            socks.append(holder(agent.port, "127.0.0.5"))
        time.sleep(0.5)
        s = socket.create_connection(("127.0.0.1", agent.port), timeout=10, source_address=("127.0.0.4", 0))
        try:
            s.sendall(("GET /health HTTP/1.1\r\nHost: 127.0.0.1:%d\r\nConnection: close\r\n\r\n" % agent.port).encode())
            assert s.recv(65536).startswith(b"HTTP/1.1 503"), "общие слоты заняты, неподписанному места нет"
        finally:
            s.close()
        node_agent._trusted_ips.clear()                                       # как после перезапуска агента
        st, r, _ = agent.request("GET", "/sysinfo?light=1")                   # GET хаба — из запаса по HMAC
        assert st == 200, r
        st, dt = _signed_exec(agent.port)                                     # POST — адрес уже доверенный
        assert st == 200 and dt < 3, (st, dt)
    finally:
        for s in socks:
            s.close()


def test_forged_post_gets_no_hub_reserve(agent, monkeypatch):
    """Ревью Э0, третий проход: подпись POST «верного формата» (precheck) подделывается без секрета — ни запаса
    HUB_RESERVE, ни снятия лимита на адрес она не даёт; доверенный хаб из запаса проходит."""
    if not all(src_ok(a) for a in ("127.0.0.2", "127.0.0.3")):
        pytest.skip("адреса 127.0.0.x недоступны для исходящих соединений")
    monkeypatch.setattr(node_agent, "_CONN_SLOTS", threading.BoundedSemaphore(2))
    monkeypatch.setattr(node_agent, "_HUB_SLOTS", threading.BoundedSemaphore(2))
    monkeypatch.setattr(node_agent, "SLOT_PER_IP", 2)
    monkeypatch.setattr(node_agent, "SLOT_WAIT_S", 0.3)
    st, r, _ = agent.request("GET", "/sysinfo?light=1")                       # 127.0.0.1 — доказанный хаб
    assert st == 200, r
    socks = []
    try:
        for src in ("127.0.0.2", "127.0.0.2", "127.0.0.2", "127.0.0.3", "127.0.0.3"):
            socks.append(holder(agent.port, src, 1_000_000))
            time.sleep(0.1)
        time.sleep(0.5)
        assert node_agent._HUB_SLOTS.acquire(timeout=0) and node_agent._HUB_SLOTS.acquire(timeout=0), \
            "поддельная подпись заняла запас хаба"
        node_agent._HUB_SLOTS.release()
        node_agent._HUB_SLOTS.release()
        assert closed_within_s(socks[2]) and closed_within_s(socks[3]) and closed_within_s(socks[4])   # 503
        st, dt = _signed_exec(agent.port)                                     # хаб — из запаса
        assert st == 200 and dt < 3, (st, dt)
        st, r, _ = agent.request("GET", "/sysinfo?light=1")
        assert st == 200, r
    finally:
        for s in socks:
            s.close()


def closed_within_s(s, seconds=2):
    """Сервер ответил и закрыл соединение (503) за seconds. -> bool."""
    s.settimeout(seconds)
    try:
        data = s.recv(65536)
        return not data or data.startswith(b"HTTP/1.1 503")
    except socket.timeout:
        return False
    except OSError:
        return True


def test_per_ip_cap(agent, monkeypatch):
    """Не больше SLOT_PER_IP занятых слотов с адреса; адрес, доказавший подпись хаба, этим пределом не ограничен."""
    monkeypatch.setattr(node_agent, "SLOT_PER_IP", 2)
    socks = []
    try:
        for _ in range(2):
            socks.append(holder(agent.port))
        time.sleep(0.5)
        st, h, body, dt = raw_request(agent.port, ["GET /health HTTP/1.1", "Host: 127.0.0.1:%d" % agent.port, "Connection: close"])
        assert st == 503
        st, r, _ = agent.request("GET", "/sysinfo?light=1")                   # подпись по HMAC — сверх предела
        assert st == 200, r
    finally:
        for s in socks:
            s.close()
