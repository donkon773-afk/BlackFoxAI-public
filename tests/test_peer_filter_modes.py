"""Bastion Э1 (ADR L0, §2.11, §6.1): фильтр пиров security.network.peer_filter = audit | enforce.
Модель «loopback плюс пиры тейлнета» (+allow_cidrs, LAN — только allow_lan). audit пропускает прежний круг (частные сети)
и пишет peer_filter_would_block; enforce отвечает 403. Новый хаб — enforce; существующий data/ без ключа — audit, через
7 суток без срабатываний — enforce сам (peer_filter_enforced). Публичный адрес не пропускается ни в одном режиме."""
import importlib.util
import ipaddress
import json
import os
import time

import pytest

from _e1 import http, lan_ip, seed_passwords, spawn, write_config
from conftest import ROOT

TS = {"available": True, "self": {"ips": ["100.100.1.1"], "dns_name": "hub.example.invalid"},
      "peers": [{"ips": ["100.100.2.2", "fd7a:115c:a1e0::2"]}], "magic_dns": "tail1234.ts.net"}


@pytest.fixture()
def hs(tmp_path, monkeypatch):
    monkeypatch.setenv("BLACKFOX_DATA", str(tmp_path))
    spec = importlib.util.spec_from_file_location("peer_hub_%d" % id(tmp_path), ROOT / "hub_server.py")
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    monkeypatch.setattr(mod, "tailscale_cached", lambda: TS)
    monkeypatch.setattr(mod.agentlib, "tailscale_status", lambda: TS)
    mod.agentlib._cache.pop("ts", None)
    return mod


def events(hs, name):
    p = hs.DATA_DIR / "security.log"
    return [json.loads(l) for l in (p.read_text(encoding="utf-8").splitlines() if p.exists() else []) if '"%s"' % name in l]


def test_peer_model(hs):
    ok = hs.peer_ok
    assert ok("127.0.0.1") and ok("::1") and ok("::ffff:127.0.0.1")
    assert ok("100.100.1.1") and ok("100.100.2.2") and ok("fd7a:115c:a1e0::2"), "сама машина и пиры тейлнета"
    assert not ok("100.99.9.9"), "адрес CGNAT, которого нет среди пиров, — не пир"
    assert not ok("192.168.1.50") and not ok("10.0.0.5"), "LAN выключен (allow_lan=false)"
    assert not ok("8.8.8.8")
    hs.config.settings["security"]["network"]["allow_lan"] = True
    assert ok("192.168.1.50") and not ok("8.8.8.8")
    hs.config.settings["security"]["network"]["allow_lan"] = False
    hs.config.settings["security"]["allow_cidrs"] = ["203.0.113.0/24"]
    assert ok("203.0.113.7")


def test_without_cli_only_tailscale_ranges(hs, monkeypatch):
    monkeypatch.setattr(hs, "tailscale_cached", lambda: {"available": False})
    assert hs.peer_ok("100.99.9.9") and hs.peer_ok("fd7a:115c:a1e0::77")
    assert not hs.peer_ok("192.168.1.50")


def test_new_peer_triggers_one_refresh(hs, monkeypatch):
    fresh = dict(TS, peers=TS["peers"] + [{"ips": ["100.100.3.3"]}])
    monkeypatch.setattr(hs.agentlib, "tailscale_status", lambda: fresh)
    hs._peer["ts_refresh"] = 0
    assert hs.peer_ok("100.100.3.3"), "только что вошедший в тейлнет узел — внеочередной опрос"


def test_audit_mode_passes_lan_and_logs(hs):
    hs.config.settings["security"]["network"]["peer_filter"] = "audit"
    assert hs.network_allowed("192.168.1.50", "/api/state")
    assert hs.network_allowed("192.168.1.50", "/api/state")
    ev = events(hs, "peer_filter_would_block")
    assert len(ev) == 1 and ev[0]["ip"] == "192.168.1.50" and "/api/state" in ev[0]["detail"], "одна запись на адрес раз в 10 минут"
    st = json.loads((hs.DATA_DIR / "peer_filter.json").read_text(encoding="utf-8"))
    assert "192.168.1.50" in st["hits"], "адрес — на диске (решение о переходе переживает перезапуск)"
    assert hs._peer["hits"]["192.168.1.50"]["n"] == 2, "счётчик в памяти; на диск — не чаще раза в 10 минут на адрес"
    assert not hs.network_allowed("8.8.8.8"), "audit не расширяет прежний круг: публичный адрес — отказ"
    assert hs.network_allowed("100.100.2.2") and len(events(hs, "peer_filter_would_block")) == 1


def test_enforce_mode_blocks_lan(hs):
    hs.config.settings["security"]["network"]["peer_filter"] = "enforce"
    assert not hs.network_allowed("192.168.1.50")
    assert hs.network_allowed("100.100.2.2") and hs.network_allowed("127.0.0.1")
    assert not events(hs, "peer_filter_would_block")
    hs.config.settings["security"]["restrict_network"] = False
    assert hs.network_allowed("8.8.8.8"), "restrict_network=false — явная настройка «отовсюду»"


def test_defaults_new_vs_existing_data(hs):
    assert hs.DEFAULT_SETTINGS["security"]["network"]["peer_filter"] == "enforce"
    hs.CONFIG_FILE.unlink(missing_ok=True)
    fresh = hs.ConfigStore()
    assert fresh.settings["security"]["network"]["peer_filter"] == "enforce" and not fresh.peer_filter_migrated
    hs.CONFIG_FILE.write_text(json.dumps({"nodes": {}, "settings": {"security": {"enabled": True, "bind": "tailscale"}}}), encoding="utf-8")
    old = hs.ConfigStore()
    assert old.settings["security"]["network"]["peer_filter"] == "audit" and old.peer_filter_migrated, "старый data/ — наблюдение"
    hs.CONFIG_FILE.write_text(json.dumps({"nodes": {}, "settings": {"security": {"network": {"peer_filter": "enforce"}}}}), encoding="utf-8")
    assert hs.ConfigStore().settings["security"]["network"]["peer_filter"] == "enforce"


def test_auto_enforce_after_quiet_week(hs):
    hs.config.settings["security"]["network"]["peer_filter"] = "audit"
    hs.config.peer_filter_migrated = True
    t0 = time.time()
    hs.peer_filter_tick(t0)
    assert hs._peer["since"] == t0 and hs._peer["auto"]
    hs.peer_filter_tick(t0 + 6 * 86400)
    assert hs.peer_filter_mode() == "audit"
    hs.peer_filter_tick(t0 + 7 * 86400 + 1)
    assert hs.peer_filter_mode() == "enforce"
    assert events(hs, "peer_filter_enforced")
    saved = json.loads(hs.CONFIG_FILE.read_text(encoding="utf-8"))
    assert saved["settings"]["security"]["network"]["peer_filter"] == "enforce"


def test_hits_keep_audit(hs):
    hs.config.settings["security"]["network"]["peer_filter"] = "audit"
    hs.config.peer_filter_migrated = True
    t0 = time.time()
    hs.peer_filter_tick(t0)
    hs.network_allowed("192.168.1.77", "/")
    hs.peer_filter_tick(t0 + 8 * 86400)
    assert hs.peer_filter_mode() == "audit", "были срабатывания — остаётся наблюдение, решает владелец"
    assert not events(hs, "peer_filter_enforced")


def test_owner_chosen_audit_is_not_auto_switched(hs):
    hs.config.settings["security"]["network"]["peer_filter"] = "audit"
    hs.config.peer_filter_migrated = False            # audit выбрал владелец, а не миграция
    t0 = time.time()
    hs.peer_filter_tick(t0)
    hs.peer_filter_tick(t0 + 30 * 86400)
    assert hs.peer_filter_mode() == "audit"


# ---- по сети: та же машина по адресу LAN — «чужой» для фильтра ---------------------------------------------------
def _hub(tmp_path_factory, name, mode):
    data = tmp_path_factory.mktemp(name)
    write_config(data, {"enabled": True, "network": {"peer_filter": mode}})
    seed_passwords(data, super_admin="Peer-Super-1")
    return spawn(data)


def _lan_or_skip():
    ip = lan_ip()
    if ipaddress.ip_address(ip) in ipaddress.ip_network("100.64.0.0/10"):
        pytest.skip("адрес машины — в диапазоне Tailscale, «чужого» LAN-адреса нет")
    return ip


def test_http_enforce_403_audit_200(tmp_path_factory):
    ip = _lan_or_skip()
    enf = _hub(tmp_path_factory, "peer_enf", "enforce")
    aud = _hub(tmp_path_factory, "peer_aud", "audit")
    try:
        st, r, _ = http("http://%s:%d" % (ip, enf["port"]), "/api/auth/status")
        assert st == 403, r
        st, _, _ = http(enf["base"], "/api/auth/status")
        assert st == 200, "loopback проходит и в enforce"
        st, r, _ = http("http://%s:%d" % (ip, aud["port"]), "/api/auth/status")
        assert st == 200, r
        log = (aud["data"] / "security.log").read_text(encoding="utf-8")
        assert '"peer_filter_would_block"' in log and ip in log
    finally:
        enf["proc"].kill()
        aud["proc"].kill()
