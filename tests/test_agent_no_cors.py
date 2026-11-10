"""H2 на агенте (Э0a): нет Access-Control-Allow-Origin — страница в браузере не прочитает ответ агента;
Host проверяется — DNS-rebinding (чужое имя, указывающее на узел) получает 421."""
import socket

import pytest

from _agent_server import agent, models, node_agent  # noqa: F401


@pytest.fixture(autouse=True)
def fake_tailscale(monkeypatch):
    """Имя узла в тейлнете — без вызова настоящего tailscale."""
    monkeypatch.setattr(node_agent, "tailscale_status", lambda: {"available": True, "self": {
        "dns_name": "hub.example.invalid", "hostname": "My-Node"}})
    node_agent._cache.pop("ts", None)
    monkeypatch.setattr(node_agent, "_names_cache", {"t": 0.0, "ttl": 0, "names": {"localhost"}})
    yield
    node_agent._cache.pop("ts", None)


def test_no_acao_anywhere(agent):
    for method, path, kw in (("GET", "/telemetry", {}), ("GET", "/health", {}), ("GET", "/nope", {}),
                             ("GET", "/sysinfo", {"sign": False}), ("POST", "/exec", {}), ("POST", "/exec", {"sign": False})):
        body = {"action": "disk_usage", "args": {}} if method == "POST" else None
        st, r, h = agent.request(method, path, body, **kw)
        assert not any(k.lower().startswith("access-control-") for k in h), (method, path, h)


def test_preflight_not_answered(agent):
    st, r, h = agent.request("OPTIONS", "/exec", sign=False, headers={"Origin": "https://evil.example", "Access-Control-Request-Method": "POST"})
    assert st >= 400 and "Access-Control-Allow-Origin" not in h


@pytest.mark.parametrize("host", ["evil.example", "evil.example:8766", "hub.example.invalid", "hub.example.invalid",
                                  "127.0.0.1.nip.io", "localhost.evil.example"])
def test_rebinding_hosts_get_421(agent, host):
    # страница в браузере подписи секретом кластера не имеет
    st, r, h = agent.request("GET", "/telemetry", host=host, sign=False)
    assert st == 421, host
    st, r, h = agent.request("POST", "/exec", {"action": "disk_usage", "args": {}}, host=host, sign=False)
    assert st == 421, host
    st, r, h = agent.request("GET", "/sysinfo", host=host, sign=False)
    assert st == 421, host


@pytest.mark.parametrize("host", ["desktop-x.lan", "my-node.lan:8766", "my-node.fritz.box", "evil.example", "other-node.corp.example"])
def test_signed_request_with_unknown_host_kept(agent, host):
    """Ревью Э0: хаб зовёт узел именем из DNS роутера — подписанный запрос (браузер подпись не подделает) проходит."""
    assert agent.request("GET", "/telemetry", host=host)[0] == 200, host
    st, r, _ = agent.request("GET", "/sysinfo?light=1", host=host)
    assert st == 200, (host, r)
    st, r, _ = agent.exec("disk_usage", host=host)
    assert st == 200 and r["ok"], (host, r)
    # подпись проверена, а не просто заголовок: поддельная — 421 на чтении и 403 на исполнении
    bad = {"X-BF-Ts": "1", "X-BF-Nonce": "abcdefgh12", "X-BF-Sig": "0" * 64}
    assert agent.request("GET", "/sysinfo", host=host, sign=False, headers=bad)[0] == 421
    assert agent.request("POST", "/exec", {"action": "disk_usage", "args": {}}, host=host, sign=False, headers=bad)[0] == 403


def test_router_dns_name_reads_telemetry_without_signature(agent):
    """Чтение (телеметрия, здоровье) — и по первой метке имени (desktop-x.lan), как у хаба; исполнение — нет."""
    for host in ("my-node.lan", "MY-NODE.fritz.box:8766", "my-node.corp.example"):
        assert agent.request("GET", "/telemetry", host=host, sign=False)[0] == 200, host
        assert agent.request("GET", "/health", host=host, sign=False)[0] == 200, host
        assert agent.request("POST", "/exec", {"action": "disk_usage", "args": {}}, host=host, sign=False)[0] == 421, host
        assert agent.request("GET", "/sysinfo", host=host, sign=False)[0] == 421, host
    st, r, _ = agent.request("GET", "/health")
    assert st == 200 and any(x["host"] == "my-node.corp.example" for x in r["rejected_hosts"]), r


def test_failed_tailscale_is_not_cached_for_five_minutes(agent, monkeypatch):
    """Ревью Э0: tailscaled после загрузки ещё не готов — имена без MagicDNS кэшируются на 20 с, а не на 300."""
    state = {"up": False}
    monkeypatch.setattr(node_agent, "tailscale_status", lambda: {"available": True, "self": {
        "dns_name": "hub.example.invalid", "hostname": "late-node"}} if state["up"] else {"available": False})
    node_agent._cache.pop("ts", None)
    assert agent.request("GET", "/sysinfo", host="hub.example.invalid", sign=False)[0] == 421
    assert node_agent._names_cache["ttl"] == 20
    state["up"] = True
    node_agent._cache.pop("ts", None)
    node_agent._names_cache["t"] -= 21                          # прошло 21 с
    assert agent.request("GET", "/telemetry", host="hub.example.invalid", sign=False)[0] == 200
    assert node_agent._names_cache["ttl"] == 300


@pytest.mark.parametrize("host", ["127.0.0.1", "127.0.0.1:8766", "[::1]:8766", "100.101.102.103:8766", "192.168.1.5", "localhost",
                                  "localhost:8766", "hub.example.invalid", "hub.example.invalid:8766", "my-node", "MY-NODE:8766", ""])
def test_own_names_allowed(agent, host):
    st, r, h = agent.request("GET", "/telemetry", host=host)
    assert st == 200, host


def test_machine_hostname_and_override_allowed(agent, monkeypatch):
    name = socket.gethostname()
    assert agent.request("GET", "/telemetry", host=name)[0] == 200
    assert agent.request("GET", "/telemetry", host=name.split(".")[0].lower() + ".local:8766")[0] == 200
    assert agent.request("GET", "/telemetry", host="agent.lan", sign=False)[0] == 421
    monkeypatch.setenv("BLACKFOX_ALLOWED_HOSTS", "agent.lan, other.example")
    node_agent._names_cache["ttl"] = 0
    assert agent.request("GET", "/telemetry", host="agent.lan", sign=False)[0] == 200
    assert agent.request("POST", "/exec", {"action": "disk_usage", "args": {}}, host="agent.lan", sign=False)[0] != 421
