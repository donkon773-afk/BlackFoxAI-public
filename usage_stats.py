"""Учёт использования моделей: вызовы и токены по нейронам кластера — локальным узлам ("node:<key>")
и облачным нейросетям Sky ("sky:<agent_id>"). Источник — хаб: каждый ответ локальной модели (query_llm)
и каждый вызов Sky (Sky.on_usage). Всё время работы хаба, в том числе чат, консилиум, конвейер и консоль.

Хранение — data/usage.json (без текстов запросов и ответов, только числа):
  hours     — почасовые корзины "YYYY-MM-DDTHH" за последние HOURLY_DAYS дней (графики «день» и «неделя»);
  days      — суточные корзины "YYYY-MM-DD": старые часы сворачиваются сюда;
  total     — счётчик за всё время по нейронам (быстрый ответ без обхода корзин);
  names     — последние известные имя и сторона нейрона (узел могли удалить — история остаётся);
  snapshots — сохранённые срезы счётчика (имя, время, кто, итоги по нейронам) — от них считается «с момента среза».
Корзина: {neuron: {model: [calls, ok, tokens_in, tokens_out, est]}}, est — сколько вызовов с оценёнными токенами
(модель не сообщила usage — считаем по длине текста). Запись на диск — не чаще раза в FLUSH_S секунд.
"""
import copy
import json
import os
import threading
import time
from datetime import datetime, timedelta
from pathlib import Path

HOURLY_DAYS = 8
FLUSH_S = 10
SNAPSHOTS_MAX = 100
PERIODS = ("day", "week", "month", "year", "all")
F = ("calls", "ok", "tokens_in", "tokens_out", "est")


def est_tokens(chars):
    """Грубая оценка токенов по длине текста (смешанный русский/английский текст и код): ~3 символа на токен."""
    return max(0, int(round((chars or 0) / 3)))


def _int(v):
    return v if isinstance(v, int) and not isinstance(v, bool) and v >= 0 else None


def _row(v):
    if not isinstance(v, list) or len(v) != 5:
        return None
    out = [x if isinstance(x, int) and not isinstance(x, bool) and x >= 0 else 0 for x in v]
    return out


def _add_row(dst, src):
    for i in range(5):
        dst[i] += src[i]


def _as_dict(row):
    return dict(zip(F, row))


class UsageStats:
    def __init__(self, path, clock=time.time, hourly_days=HOURLY_DAYS, flush_s=FLUSH_S):
        self.path = Path(path)
        self.clock = clock
        self.hourly_days = int(hourly_days)
        self.flush_s = float(flush_s)
        self.lock = threading.Lock()
        self.hours, self.days, self.total, self.names, self.snapshots = {}, {}, {}, {}, []
        self.dirty = False
        self.timer = None
        self._load()

    # ---- хранение -------------------------------------------------------------------------------
    def _load(self):
        try:
            raw = json.loads(self.path.read_text(encoding="utf-8"))
        except (OSError, ValueError):
            return
        if not isinstance(raw, dict):
            return
        for name in ("hours", "days"):
            src, dst = raw.get(name), getattr(self, name)
            if not isinstance(src, dict):
                continue
            for key, bucket in src.items():
                if not isinstance(bucket, dict):
                    continue
                for nid, models in bucket.items():
                    if not isinstance(models, dict):
                        continue
                    for model, row in models.items():
                        row = _row(row)
                        if row:
                            dst.setdefault(str(key), {}).setdefault(str(nid), {})[str(model)] = row
        if isinstance(raw.get("total"), dict):
            for nid, row in raw["total"].items():
                row = _row(row)
                if row:
                    self.total[str(nid)] = row
        if isinstance(raw.get("names"), dict):
            for nid, v in raw["names"].items():
                if isinstance(v, dict):
                    self.names[str(nid)] = {"name": str(v.get("name") or nid)[:80], "side": "cloud" if v.get("side") == "cloud" else "local"}
        if isinstance(raw.get("snapshots"), list):
            self.snapshots = [s for s in raw["snapshots"] if isinstance(s, dict) and isinstance(s.get("id"), str)][-SNAPSHOTS_MAX:]

    def flush(self):
        with self.lock:
            if self.timer:
                self.timer.cancel()
                self.timer = None
            if not self.dirty:
                return
            data = {"version": 1, "hours": self.hours, "days": self.days, "total": self.total, "names": self.names, "snapshots": self.snapshots}
            text = json.dumps(data, ensure_ascii=False, separators=(",", ":"))
            self.dirty = False
        try:
            self.path.parent.mkdir(parents=True, exist_ok=True)
            tmp = self.path.with_suffix(".tmp")
            tmp.write_text(text, encoding="utf-8", errors="replace")
            os.replace(tmp, self.path)
        except OSError:
            with self.lock:
                self.dirty = True

    def _later(self):
        """Под self.lock: отложенная запись."""
        self.dirty = True
        if self.timer is None and self.flush_s > 0:
            self.timer = threading.Timer(self.flush_s, self.flush)
            self.timer.daemon = True
            self.timer.start()

    # ---- запись ------------------------------------------------------------------------------------
    def add(self, neuron, name="", side="local", model="", tokens_in=None, tokens_out=None, ok=True, in_chars=0, out_chars=0, ts=None):
        """Один вызов модели. Не сообщённые моделью токены оцениваются по длине текста (est += 1)."""
        neuron = str(neuron or "")[:90]
        if not neuron:
            return
        tin, tout = _int(tokens_in), _int(tokens_out)
        est = 0
        if tin is None:
            tin, est = est_tokens(in_chars), 1
        if tout is None:
            tout, est = est_tokens(out_chars), 1
        row = [1, 1 if ok else 0, tin, tout, est]
        t = datetime.fromtimestamp(self.clock() if ts is None else ts)
        hour = t.strftime("%Y-%m-%dT%H")
        model = str(model or "—")[:120]
        with self.lock:
            _add_row(self.hours.setdefault(hour, {}).setdefault(neuron, {}).setdefault(model, [0] * 5), row)
            _add_row(self.total.setdefault(neuron, [0] * 5), row)
            self.names[neuron] = {"name": str(name or self.names.get(neuron, {}).get("name") or neuron)[:80], "side": "cloud" if side == "cloud" else "local"}
            self._compact(t)
            self._later()

    def _compact(self, now):
        """Под self.lock: часы старше hourly_days сворачиваются в суточные корзины."""
        edge = (now - timedelta(days=self.hourly_days)).strftime("%Y-%m-%dT%H")
        for hour in [h for h in self.hours if h < edge]:
            day = self.days.setdefault(hour[:10], {})
            for nid, models in self.hours.pop(hour).items():
                for model, row in models.items():
                    _add_row(day.setdefault(nid, {}).setdefault(model, [0] * 5), row)

    # ---- отчёты -----------------------------------------------------------------------------------
    def _day_bucket(self, day):
        """Под self.lock: суточная корзина = свёрнутые сутки + ещё не свёрнутые часы этих суток."""
        out = copy.deepcopy(self.days.get(day, {}))
        for hour, bucket in self.hours.items():
            if hour[:10] == day:
                for nid, models in bucket.items():
                    for model, row in models.items():
                        _add_row(out.setdefault(nid, {}).setdefault(model, [0] * 5), row)
        return out

    def _first_day(self):
        keys = [k[:10] for k in self.hours] + list(self.days)
        return min(keys) if keys else None

    def buckets(self, period, now=None):
        """-> [(ключ, подпись, корзина)] по возрастанию времени. Под self.lock."""
        now = datetime.fromtimestamp(self.clock()) if now is None else now
        out = []
        if period == "day":
            for i in range(23, -1, -1):
                t = now - timedelta(hours=i)
                k = t.strftime("%Y-%m-%dT%H")
                out.append((k, t.strftime("%H:00"), copy.deepcopy(self.hours.get(k, {}))))
            return out
        if period in ("week", "month"):
            n = 7 if period == "week" else 30
            for i in range(n - 1, -1, -1):
                t = now - timedelta(days=i)
                k = t.strftime("%Y-%m-%d")
                out.append((k, t.strftime("%d.%m"), self._day_bucket(k)))
            return out
        # year / all — по месяцам
        months = []
        if period == "year":
            y, m = now.year, now.month
            for _ in range(12):
                months.append((y, m))
                y, m = (y, m - 1) if m > 1 else (y - 1, 12)
            months.reverse()
        else:
            first = self._first_day()
            y, m = (int(first[:4]), int(first[5:7])) if first else (now.year, now.month)
            while (y, m) <= (now.year, now.month):
                months.append((y, m))
                y, m = (y, m + 1) if m < 12 else (y + 1, 1)
        days = set(k[:10] for k in self.hours) | set(self.days)
        for y, m in months:
            k = "%04d-%02d" % (y, m)
            bucket = {}
            for day in sorted(d for d in days if d.startswith(k)):
                for nid, models in self._day_bucket(day).items():
                    for model, row in models.items():
                        _add_row(bucket.setdefault(nid, {}).setdefault(model, [0] * 5), row)
            out.append((k, "%02d.%04d" % (m, y), bucket))
        return out

    def report(self, period="week", now=None):
        if period not in PERIODS:
            raise ValueError("period: " + " | ".join(PERIODS))
        with self.lock:
            bs = self.buckets(period, now)
            names = dict(self.names)
            total = {k: list(v) for k, v in self.total.items()}
            snaps = [{k: s.get(k) for k in ("id", "name", "ts", "by", "grand")} for s in self.snapshots]
        neurons = sorted({nid for _, _, b in bs for nid in b})
        series = {nid: [] for nid in neurons}
        per, models = {}, {}
        for _, _, b in bs:
            for nid in neurons:
                row = [0] * 5
                for model, r in b.get(nid, {}).items():
                    _add_row(row, r)
                    _add_row(models.setdefault((nid, model), [0] * 5), r)
                series[nid].append([row[2], row[3], row[0]])
                _add_row(per.setdefault(nid, [0] * 5), row)
        grand = [0] * 5
        for row in per.values():
            _add_row(grand, row)
        grand_all = [0] * 5
        for row in total.values():
            _add_row(grand_all, row)

        def who(nid):
            n = names.get(nid) or {}
            return {"id": nid, "name": n.get("name") or nid, "side": n.get("side") or ("cloud" if nid.startswith("sky:") else "local")}
        return {
            "period": period,
            "keys": [k for k, _, _ in bs], "labels": [lab for _, lab, _ in bs],
            "neurons": [who(nid) for nid in neurons],
            "series": series,                                                   # nid -> [[in, out, calls], …] по корзинам
            "period_totals": {nid: _as_dict(r) for nid, r in per.items()},
            "period_grand": _as_dict(grand),
            "models": sorted([dict(_as_dict(r), neuron=nid, model=model) for (nid, model), r in models.items()],
                             key=lambda m: -(m["tokens_in"] + m["tokens_out"])),
            "all_time": {nid: dict(_as_dict(r), **{k: v for k, v in who(nid).items() if k != "id"}) for nid, r in total.items()},
            "all_grand": _as_dict(grand_all),
            "snapshots": snaps,
        }

    # ---- срезы счётчика ----------------------------------------------------------------------------
    def save_snapshot(self, name, by=""):
        with self.lock:
            totals = {nid: _as_dict(r) for nid, r in self.total.items()}
            grand = [0] * 5
            for r in self.total.values():
                _add_row(grand, r)
            snap = {"id": "s%x" % int(self.clock() * 1000), "name": str(name or "").strip()[:60] or datetime.fromtimestamp(self.clock()).strftime("Срез %d.%m.%Y %H:%M"),
                    "ts": datetime.fromtimestamp(self.clock()).isoformat(timespec="seconds"), "by": str(by or "")[:60],
                    "totals": totals, "grand": _as_dict(grand)}
            while any(s["id"] == snap["id"] for s in self.snapshots):
                snap["id"] += "x"
            self.snapshots.append(snap)
            self.snapshots = self.snapshots[-SNAPSHOTS_MAX:]
            self._later()
        return copy.deepcopy(snap)

    def snapshot(self, sid):
        with self.lock:
            s = next((s for s in self.snapshots if s.get("id") == sid), None)
            return copy.deepcopy(s)

    def delete_snapshot(self, sid):
        with self.lock:
            n = len(self.snapshots)
            self.snapshots = [s for s in self.snapshots if s.get("id") != sid]
            if len(self.snapshots) == n:
                return False
            self._later()
            return True
