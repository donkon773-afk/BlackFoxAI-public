"""Bastion Э1 (ADR L6, H11): connection.tunnel_host пуст (или прежнее умолчание localhost) — хаб берёт Self.DNSName из
tailscale status без завершающей точки и пишет tunnel_host_auto. Явно заданное имя не трогается; Tailscale не готов —
имя остаётся пустым, а фоновый поток повторит попытку."""
import importlib.util
import json

import pytest

from conftest import ROOT


def status(dns="hub.example.invalid.", state="Running"):
    # agentlib.tailscale_status сам срезает точку; здесь — «сырое» имя, как отдаёт CLI, чтобы проверить и запасной срез
    return {"available": True, "backend_state": state, "self": {"dns_name": dns, "ips": ["100.100.1.1"]}, "peers": []}


@pytest.fixture()
def hs(tmp_path, monkeypatch):
    monkeypatch.setenv("BLACKFOX_DATA", str(tmp_path))
    spec = importlib.util.spec_from_file_location("tunnel_hub_%d" % id(tmp_path), ROOT / "hub_server.py")
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


def events(hs, name):
    p = hs.DATA_DIR / "security.log"
    return [json.loads(l) for l in (p.read_text(encoding="utf-8").splitlines() if p.exists() else []) if '"%s"' % name in l]


@pytest.mark.parametrize("cur", ["", "localhost", "  ", "LOCALHOST"])
def test_empty_or_localhost_takes_dns_name(hs, monkeypatch, cur):
    monkeypatch.setattr(hs.agentlib, "tailscale_status", lambda: status())
    hs.config.settings["connection"]["tunnel_host"] = cur
    assert hs.ensure_tunnel_host() == "hub.example.invalid"
    assert hs.config.settings["connection"]["tunnel_host"] == "hub.example.invalid"
    saved = json.loads(hs.CONFIG_FILE.read_text(encoding="utf-8"))
    assert saved["settings"]["connection"]["tunnel_host"] == "hub.example.invalid", "сохраняется в config.json"
    ev = events(hs, "tunnel_host_auto")
    assert ev and ev[-1]["detail"] == "hub.example.invalid"
    assert hs.host_trusted("hub.example.invalid:8765"), "имя сразу считается своим для Host"
    assert hs.hub_public_url().split("://", 1)[1].startswith("hub.example.invalid:"), "команды установки — с этим именем"


def test_explicit_name_kept(hs, monkeypatch):
    monkeypatch.setattr(hs.agentlib, "tailscale_status", lambda: pytest.fail("при заданном имени Tailscale не опрашивается"))
    hs.config.settings["connection"]["tunnel_host"] = "my-hub.example"
    assert hs.ensure_tunnel_host() == "my-hub.example"
    assert not events(hs, "tunnel_host_auto")


@pytest.mark.parametrize("st", [{"available": False}, {"available": True, "error": "not running"},
                                status(state="NeedsLogin"), status(dns="")])
def test_tailscale_not_ready_leaves_empty(hs, monkeypatch, st):
    monkeypatch.setattr(hs.agentlib, "tailscale_status", lambda: st)
    hs.config.settings["connection"]["tunnel_host"] = ""
    assert hs.ensure_tunnel_host() == ""
    assert hs.config.settings["connection"]["tunnel_host"] == "" and not events(hs, "tunnel_host_auto")
    assert hs.tunnel_host_auto_needed()


def test_watch_loop_fills_name_later(hs, monkeypatch):
    """Tailscale после перезагрузки ещё не готов — имя подставит фоновый поток, когда станет готов."""
    ready = {"n": 0}

    def st():
        ready["n"] += 1
        return status() if ready["n"] >= 3 else {"available": True, "error": "starting"}
    monkeypatch.setattr(hs.agentlib, "tailscale_status", st)
    monkeypatch.setattr(hs.agentlib, "tailscale_cmd", lambda: ["tailscale"])
    monkeypatch.setattr(hs, "TAILSCALE_WATCH_S", 0.01)
    hs.BIND_STATE.update(fallback=False)
    hs.config.settings["connection"]["tunnel_host"] = ""
    hs.tailscale_watch_loop(1)            # возвращается, когда ждать больше нечего
    assert hs.config.settings["connection"]["tunnel_host"] == "hub.example.invalid"


def test_watch_loop_stops_without_cli(hs, monkeypatch):
    monkeypatch.setattr(hs.agentlib, "tailscale_cmd", lambda: None)
    hs.BIND_STATE.update(fallback=False)
    hs.config.settings["connection"]["tunnel_host"] = ""
    hs.tailscale_watch_loop(1)            # без CLI имя не появится — поток не крутится вечно
