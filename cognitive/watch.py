"""Живая консоль функциональной сети: журнал событий и состояние запросов (только чтение).

    python -m cognitive.watch --data <папка с cognitive.db> [--bench-n 4] [--tail stdout.txt]

Открывает cognitive.db в режиме только чтения (SQLite mode=ro) и ничего не меняет, поэтому её можно
запускать рядом с работающим стендом (cognitive.bench), демо или хабом. Показывает уже накопленный
журнал, затем новые события по мере появления и раз в --status-every секунд — что сейчас выполняется.
Для стенда: --bench-n — число задач; строки результата берутся из --tail (по умолчанию <data>/stdout.txt).
Выход — Ctrl+C или автоматически, когда стенд записал bench_report.json.
"""
import argparse
import json
import os
import sqlite3
import sys
import time
from pathlib import Path

GOOD = ("pass", "accepted", "completed", "candidate")
BAD = ("fail", "failed", "rejected", "partial", "insufficient_evidence", "error", "unknown", "cancelled")
FIRST_KEYS = ("task", "kind", "executor", "attempt", "verdict", "outcome", "status", "reason", "error")
SKIP_KEYS = ("deadline_ms",)


class Painter:
    def __init__(self, on):
        self.on = on

    def __call__(self, text, code):
        return f"\033[{code}m{text}\033[0m" if self.on and code else text


def hhmmss(ms):
    return time.strftime("%H:%M:%S", time.localtime(ms / 1000))


def tone(kind, detail):
    values = [str(v) for v in detail.values()]
    if kind in ("executor_marked_unhealthy", "dispatch_error", "frame_rejected", "adapter_crash") or \
            any(v in BAD for v in values):
        return "31"
    if kind == "finished":
        return "1;32"
    if kind in ("verdict", "frame_applied") and any(v in GOOD for v in values):
        return "32"
    return {"submitted": "36", "leased": "33", "cancelled": "35"}.get(kind, "")


def format_event(row, number, paint):
    detail = json.loads(row["detail"])
    keys = [k for k in FIRST_KEYS if k in detail] + sorted(k for k in detail if k not in FIRST_KEYS)
    parts = [f"{k}={detail[k]}" for k in keys if k not in SKIP_KEYS]
    if row["kind"] == "leased" and "deadline_ms" in detail:
        parts.append(f"лимит {round((detail['deadline_ms'] - row['ts_ms']) / 1000)} с")
    who = f"#{number}" if number else "—"
    return f"{hhmmss(row['ts_ms'])} {who:>3} " + paint(f"{row['kind']:<14} {' '.join(parts)}", tone(row["kind"], detail))


class Watcher:
    def __init__(self, db_path, bench_n=None, paint=None, clock=time.time):
        self.conn = sqlite3.connect(f"file:{Path(db_path).as_posix()}?mode=ro", uri=True, timeout=2.0,
                                    isolation_level=None, check_same_thread=False)
        self.conn.row_factory = sqlite3.Row
        self.bench_n = bench_n
        self.paint = paint or Painter(False)
        self.clock = clock
        self.last_id = 0

    def close(self):
        self.conn.close()

    def _all(self, sql, args=()):
        return self.conn.execute(sql, args).fetchall()            # fetchall: чтение не держит блокировку

    def numbers(self):
        rows = self._all("SELECT request_id FROM requests ORDER BY created_ms, rowid")
        return {r["request_id"]: i + 1 for i, r in enumerate(rows)}

    def new_events(self):
        nums = self.numbers()
        rows = self._all("SELECT * FROM events WHERE id > ? ORDER BY id", (self.last_id,))
        if rows:
            self.last_id = rows[-1]["id"]
        return [format_event(r, nums.get(r["request_id"]), self.paint) for r in rows]

    def status(self):
        now = int(self.clock() * 1000)
        nums = self.numbers()
        reqs = self._all("SELECT * FROM requests ORDER BY created_ms, rowid")
        total = f"/{self.bench_n}" if self.bench_n else ""
        lines = []
        for r in reqs:
            if r["status"] != "running":
                continue
            tasks = self._all("SELECT task_id, state FROM tasks WHERE request_id=? ORDER BY ord", (r["request_id"],))
            atts = self._all("SELECT * FROM attempts WHERE request_id=? AND state='leased' ORDER BY created_ms",
                             (r["request_id"],))
            work = ", ".join(f"{a['task_id']} {a['kind']}@{a['executor']} {round((now - a['created_ms']) / 1000)} с"
                             f" из {round((a['deadline_ms'] - a['created_ms']) / 1000)}" for a in atts) or "ожидание выдачи"
            lines.append(f"  ⏳ #{nums[r['request_id']]}{total} {round((now - r['created_ms']) / 1000)} с | {work} | "
                         + " ".join(f"{t['task_id']}:{t['state']}" for t in tasks)
                         + f" | вызовов {r['used_calls']}/{r['budget_calls']}")
        if lines:
            return lines
        done = [r for r in reqs if r["finished_ms"] is not None]
        if self.bench_n and len(reqs) < self.bench_n:
            since = f", {round((now - done[-1]['finished_ms']) / 1000)} с" if done else ""
            return [f"  ⏳ задача {len(reqs) + 1}/{self.bench_n}: контрольный вызов Single Model"
                    f" (вне журнала сети){since}"]
        return [f"  · активных запросов нет (всего {len(reqs)})"]


class Tail:
    def __init__(self, path):
        self.path, self.pos, self.k = Path(path), 0, 0

    def lines(self):
        if not self.path.exists():
            return []
        with open(self.path, "rb") as f:
            f.seek(self.pos)
            data = f.read()
        end = data.rfind(b"\n") + 1                                   # только целые строки
        self.pos += end
        out = []
        for raw in data[:end].decode("utf-8", "replace").splitlines():
            try:
                obj = json.loads(raw)
            except ValueError:
                out.append(raw)
                continue
            if isinstance(obj, dict) and "single" in obj and "network" in obj:
                self.k += 1
                out.append(f"  ★ задача {self.k}: Single Model — {'верно' if obj['single'] else 'неверно/нет ответа'};"
                           f" сеть — {obj['network']}")
            else:
                out.append(raw)
        return out


def main(argv=None):
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--data", required=True, help="папка с cognitive.db")
    ap.add_argument("--bench-n", type=int, default=None, help="число задач стенда (для «задача k/n»)")
    ap.add_argument("--tail", default=None, help="файл вывода стенда; по умолчанию <data>/stdout.txt")
    ap.add_argument("--interval", type=float, default=1.0)
    ap.add_argument("--status-every", type=float, default=10.0)
    ap.add_argument("--no-color", action="store_true")
    a = ap.parse_args(argv)
    sys.stdout.reconfigure(encoding="utf-8", errors="replace")
    if os.name == "nt":
        os.system("")                     # постоянная пустая команда: включает ANSI-цвета в консоли Windows
    data = Path(a.data)
    db = data / "cognitive.db"
    while not db.exists():
        print(f"жду {db} …", flush=True)
        time.sleep(2)
    w = Watcher(db, a.bench_n, Painter(not a.no_color))
    tail = Tail(a.tail or data / "stdout.txt")
    report = data / "bench_report.json"
    print(f"Живая консоль: {db} (только чтение). Ctrl+C — выход.", flush=True)
    last_status = 0.0
    try:
        while True:
            try:
                out = w.new_events()
                if out or time.time() - last_status >= a.status_every:
                    out += w.status()
                    last_status = time.time()
            except sqlite3.OperationalError as exc:                  # база занята записью — следующий круг
                out = [f"  (база занята: {exc})"]
            out += tail.lines()
            if out:
                print("\n".join(out), flush=True)
            if report.exists():
                time.sleep(2)                                        # стенд допечатывает итоговую таблицу
                rest = tail.lines() + w.new_events()
                if rest:
                    print("\n".join(rest), flush=True)
                if not tail.path.exists() and (data / "BENCHMARK_REPORT.md").exists():
                    print((data / "BENCHMARK_REPORT.md").read_text(encoding="utf-8"), flush=True)
                print("Стенд завершён: bench_report.json записан.", flush=True)
                break
            time.sleep(a.interval)
    except KeyboardInterrupt:
        pass
    finally:
        w.close()


if __name__ == "__main__":
    main()
