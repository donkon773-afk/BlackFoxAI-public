"""Учёт использования моделей (usage_stats.py): счётчик за всё время, корзины по периодам, оценка токенов,
свёртка часов в сутки, срезы и запись на диск. Плюс маршруты хаба /api/usage*."""
import json
from datetime import datetime

import pytest

import usage_stats as U


class Clock:
    def __init__(self, t):
        self.t = datetime(*t).timestamp()

    def __call__(self):
        return self.t

    def at(self, *t):
        self.t = datetime(*t).timestamp()


def make(tmp_path, t=(2026, 11, 2, 15, 30)):
    clock = Clock(t)
    return U.UsageStats(tmp_path / "usage.json", clock=clock, flush_s=0), clock


def test_add_totals_and_estimates(tmp_path):
    u, _ = make(tmp_path)
    u.add("node:pc", "ПК", "local", "qwen", 100, 50)
    u.add("node:pc", "ПК", "local", "qwen", None, 20, in_chars=300)           # запрос оценён: 300 / 3
    u.add("sky:claude", "Claude", "cloud", "claude-x", 0, 0, ok=False)
    r = u.report("day")
    assert r["all_time"]["node:pc"]["tokens_in"] == 200
    assert r["all_time"]["node:pc"]["tokens_out"] == 70
    assert r["all_time"]["node:pc"]["calls"] == 2 and r["all_time"]["node:pc"]["est"] == 1
    assert r["all_time"]["sky:claude"] == dict(calls=1, ok=0, tokens_in=0, tokens_out=0, est=0, name="Claude", side="cloud")
    assert r["all_grand"]["tokens_in"] == 200 and r["all_grand"]["calls"] == 3
    assert r["labels"][-1] == "15:00" and len(r["keys"]) == 24
    assert r["series"]["node:pc"][-1] == [200, 70, 2]
    assert r["models"][0] == dict(calls=2, ok=2, tokens_in=200, tokens_out=70, est=1, neuron="node:pc", model="qwen")
    u.add("", "x", "local", "m", 1, 1)                                         # без нейрона — не пишется
    assert u.report("day")["all_grand"]["calls"] == 3


def test_periods_and_compaction(tmp_path):
    u, clock = make(tmp_path, (2026, 1, 10, 12))
    u.add("node:a", "A", "local", "m", 10, 5)
    clock.at(2026, 11, 1, 9)
    u.add("node:a", "A", "local", "m", 1, 1)
    clock.at(2026, 11, 2, 15)
    u.add("node:b", "B", "local", "m2", 2, 3)
    assert all(not k.startswith("2026-01") for k in u.hours), "старые часы свёрнуты в сутки"
    assert u.days["2026-01-10"]["node:a"]["m"] == [1, 1, 10, 5, 0]
    w = u.report("week")
    assert len(w["keys"]) == 7 and w["keys"][-1] == "2026-11-02" and w["labels"][-1] == "02.11"
    assert w["series"]["node:a"][-2] == [1, 1, 1] and w["series"]["node:b"][-1] == [2, 3, 1]
    assert w["period_grand"]["tokens_in"] == 3
    assert len(u.report("month")["keys"]) == 30
    y = u.report("year")
    assert len(y["keys"]) == 12 and y["keys"][0] == "2025-12" and y["keys"][-1] == "2026-11"
    assert y["series"]["node:a"][1] == [10, 5, 1], "январь — из суточных корзин"
    a = u.report("all")
    assert a["keys"][0] == "2026-01" and a["keys"][-1] == "2026-11" and len(a["keys"]) == 11
    assert a["period_grand"] == a["all_grand"]
    with pytest.raises(ValueError):
        u.report("decade")


def test_persist_snapshots_and_bad_file(tmp_path):
    u, clock = make(tmp_path)
    u.add("node:pc", "ПК", "local", "qwen", 10, 20)
    s = u.save_snapshot("до теста", "admin")
    assert s["name"] == "до теста" and s["totals"]["node:pc"]["tokens_out"] == 20 and s["grand"]["calls"] == 1
    u.add("node:pc", "ПК", "local", "qwen", 5, 5)
    u.flush()
    raw = json.loads((tmp_path / "usage.json").read_text(encoding="utf-8"))
    assert "content" not in json.dumps(raw), "на диске только числа"
    v = U.UsageStats(tmp_path / "usage.json", clock=clock, flush_s=0)
    assert v.report("day")["all_time"]["node:pc"]["tokens_in"] == 15
    assert v.report("day")["snapshots"][0]["name"] == "до теста"
    assert v.snapshot(s["id"])["totals"]["node:pc"]["tokens_in"] == 10
    assert v.delete_snapshot(s["id"]) and not v.delete_snapshot(s["id"])
    auto = v.save_snapshot("")
    assert auto["name"].startswith("Срез 02.11.2026")
    (tmp_path / "bad.json").write_text('{"hours": {"x": {"node:a": {"m": [1, "2", -3, true, 4]}}}, "total": [1], "snapshots": "no"}', encoding="utf-8")
    b = U.UsageStats(tmp_path / "bad.json", clock=clock, flush_s=0)
    assert b.hours == {"x": {"node:a": {"m": [1, 0, 0, 0, 4]}}} and b.total == {} and b.snapshots == []


def test_hub_routes(tmp_path, monkeypatch):
    import hub_server as hs
    u, _ = make(tmp_path)
    monkeypatch.setattr(hs, "USAGE", u)
    hs._usage_local("missing", [{"role": "user", "content": "x" * 30}], {"content": "ответ", "tokens": 7, "prompt_tokens": None, "model": "m"})
    hs._usage_local("missing", [], {"error": "нет связи"})
    hs._sky_usage({"id": "cli", "name": "Codex"}, True, 0, 0, "codex", 90, 30)
    r = u.report("day")
    assert r["all_time"]["node:missing"]["calls"] == 2 and r["all_time"]["node:missing"]["ok"] == 1
    assert r["all_time"]["node:missing"]["tokens_in"] == 10 and r["all_time"]["node:missing"]["tokens_out"] == 7
    assert r["all_time"]["sky:cli"]["tokens_in"] == 30 and r["all_time"]["sky:cli"]["est"] == 1, "CLI без usage — оценка"
    code, data = hs.usage_view({"period": ["month"]})
    assert code == 200 and len(data["keys"]) == 30
    assert hs.usage_view({"period": ["x"]})[0] == 400
    assert hs.usage_view({"period": ["day"], "since": ["nope"]})[0] == 404

    class H:
        client_address = ("127.0.0.1", 1)
        role = "admin"
    monkeypatch.setattr(hs.security, "audit", lambda *a, **k: None)
    code, data = hs.r_usage_snapshot({"name": "срез"}, H(), {"name": "Олег"})
    assert code == 200 and data["snapshot"]["by"] == "Олег"
    sid = data["snapshot"]["id"]
    assert hs.usage_view({"period": ["day"], "since": [sid]})[1]["since"]["totals"]["sky:cli"]["calls"] == 1
    assert hs.r_usage_snapshot({"name": 5}, H(), {})[0] == 400
    assert hs.r_usage_snapshot_delete({"id": sid}, H(), {})[0] == 200
    assert hs.r_usage_snapshot_delete({"id": sid}, H(), {})[0] == 404
    assert "/api/usage/snapshot" in hs.ADMIN_ROUTES and "/api/usage/snapshot_delete" in hs.ADMIN_ROUTES
