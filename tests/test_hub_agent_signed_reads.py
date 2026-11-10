"""Ревью Э0 — «возможность сохранена»: хаб с секретом кластера против настоящего агента Э0a (node_agent.Handler, без
контура mTLS) получает список загрузок, замер скорости (GET /speedtest, POST /upload) и телеметрию. До исправления хаб
не подписывал эти запросы, агент отвечал 403, и в интерфейсе пропадали загрузки и скорость узла. Всё — в одном процессе
на 127.0.0.1, дочерних процессов нет."""
import importlib.util

import pytest

from _agent_server import SECRET, agent, models, node_agent  # noqa: F401
from conftest import ROOT


@pytest.fixture()
def hs(tmp_path, monkeypatch, agent):
    monkeypatch.setenv("BLACKFOX_DATA", str(tmp_path / "hub"))
    spec = importlib.util.spec_from_file_location("signed_reads_hub", ROOT / "hub_server.py")
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    monkeypatch.setattr(mod.security, "agent_secret", lambda: SECRET)
    url = "http://127.0.0.1:%d" % agent.port
    mod.config.nodes = {"n": {"name": "n", "endpoint": url + "/v1/chat/completions", "telemetry": {"type": "agent", "url": url}}}
    return mod, url


def test_downloads_list_signed(hs, monkeypatch):
    mod, _ = hs
    monkeypatch.setattr(node_agent.downloads, "list", lambda: [{"id": "dl-marker", "status": "running"}])
    assert mod.node_downloads("n") == [{"id": "dl-marker", "status": "running"}]


def test_speedtest_and_upload_signed(hs):
    mod, url = hs
    mod.node_telemetry._speedtest("n", url, 20000)
    sp = mod.node_telemetry.last_speed["n"]
    assert sp["down_mbps"] is not None and sp["up_mbps"] is not None, sp


def test_unsigned_reads_still_refused(agent):
    """Обход отвергнут по-прежнему: без подписи агент Э0a эти пути не отдаёт."""
    for path in ("/downloads", "/speedtest?bytes=2000"):
        assert agent.request("GET", path, sign=False)[0] == 403, path
    assert agent.request("POST", "/upload", b"\0" * 100, sign=False, headers={"Content-Type": "application/octet-stream"})[0] == 403


def test_agent_refusal_is_explained(hs, monkeypatch):
    """Отказ агента — понятным текстом с действием, а не «agent HTTP 403»."""
    mod, _ = hs
    monkeypatch.setattr(node_agent, "AGENT_SECRET", "")                       # узел без секрета (не зачислен)
    r = mod.node_exec("n", "disk_usage", {})
    assert not r["ok"] and "не зачислен" in r["error"] and "Установить агент" in r["error"], r
    monkeypatch.setattr(node_agent, "AGENT_SECRET", SECRET)
    monkeypatch.setattr(mod.security, "agent_secret", lambda: "другой-секрет")
    r = mod.node_exec("n", "disk_usage", {})
    assert not r["ok"] and "подпись не совпадает" in r["error"], r
