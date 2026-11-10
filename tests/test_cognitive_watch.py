"""Живая консоль сети: читает журнал только на чтение и показывает события и текущую работу."""
import sqlite3
import sys
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT))

from cognitive import policies, templates  # noqa: E402,F401  (policies регистрирует программы приёмки)
from cognitive.scheduler import Dispatcher, Executor  # noqa: E402
from cognitive.sim import FakeClock  # noqa: E402
from cognitive.store import Store  # noqa: E402
from cognitive.watch import Tail, Watcher  # noqa: E402


def test_watch_shows_events_status_and_bench_lines(tmp_path):
    clock = FakeClock()
    store = Store(tmp_path / "cognitive.db", tmp_path / "artifacts")
    dp = Dispatcher(store, clock)
    dp.register(Executor("mac", "fp-mac", ("kv_expression", "compose"), "gpu-mac"))
    rid = dp.submit("bench", templates.kv_fit(), {"P1": templates.KV_INPUT}, budget_calls=20)
    dp.tick()
    w = Watcher(tmp_path / "cognitive.db", bench_n=4, clock=lambda: (clock() + 5000) / 1000)
    try:
        events = w.new_events()
        assert any("submitted" in e for e in events) and any("leased" in e and "executor=mac" in e for e in events)
        assert w.new_events() == []                                   # повторно не печатает
        st = w.status()
        assert st[0].startswith(f"  ⏳ #1/4") and "S1 solve@mac 5 с" in st[0] and rid not in st[0]
        with pytest.raises(sqlite3.OperationalError):                 # только чтение
            w.conn.execute("DELETE FROM events")
    finally:
        w.close()
        store.close()
    out = tmp_path / "stdout.txt"
    out.write_text('{"single": true, "network": "completed"}\n{"single": false, "network": "partial"}\nхво',
                   encoding="utf-8")
    t = Tail(out)
    assert t.lines() == ["  ★ задача 1: Single Model — верно; сеть — completed",
                         "  ★ задача 2: Single Model — неверно/нет ответа; сеть — partial"]
    assert t.lines() == []                                            # незаконченная строка ждёт перевода строки
