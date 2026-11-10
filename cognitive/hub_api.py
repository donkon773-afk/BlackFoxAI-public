"""Подключение функциональной сети к хабу (ADR §16): сервис и нормализация настроек.

Хаб вызывает только этот модуль; hub_server.py остаётся тонкой обвязкой маршрутов.
Режим выключен по умолчанию и доступен только администратору. Допуски исполнителей
задаются явно: settings.cognitive.executors (узел → операции, модель из конфига узла) или
settings.cognitive.profiles (шаблон имени модели → операции, на любом узле, где модель
загружена) — роль в промпте или размер модели допуска не дают (ADR §3, §8). Узлы и модели
синхронизирует registry.Registry: опрос раз в sync_s секунд, пропавшие выключаются, вернувшиеся
включаются. Вызовы узлов идут через транспорт хаба (node_urlopen / tcp_reachable — контур shield).
Пользователь выбирает шаблон, а не произвольный граф; входы шаблона проверяются.
Один фоновый цикл на процесс хаба.
"""
import concurrent.futures
import json
import re
import threading
import time
from pathlib import Path

from . import policies  # noqa: F401  (регистрирует program:*)
from .contracts import ContractError
from .program_exec import ProgramNode
from .receiver import Receiver
from . import calibrate
from .adapters import fingerprint_for
from .registry import NodeSpec, Registry, Transport, executor_name, normalize_profiles
from .scheduler import Dispatcher, Executor
from .sim import RealClock
from .store import Store
from .templates import KV_INPUT, LLM_OPERATIONS, PROGRAM_OPERATIONS, kv_fit

DEFAULTS = {"enabled": False, "executors": {}, "profiles": [], "jit_nodes": [], "sync_s": 20, "budget_calls": 20,
            "llm_tokens": 8000, "require_measured_checkers": False,
            "max_false_accept": calibrate.DEFAULT_GATE["max_false_accept"],
            "max_false_reject": calibrate.DEFAULT_GATE["max_false_reject"]}
ALLOWED_OPS = set(LLM_OPERATIONS) | {"check:*"}
OWNER_BAD = re.compile(r"[^A-Za-z0-9_.-]+")
MAX_INPUT_VALUE = 10 ** 15


def normalize_settings(body, current=None):
    """Проверка раздела settings.cognitive (по образцу sky.normalize_settings)."""
    cur = dict(DEFAULTS, **(current or {}))
    if "enabled" in body:
        cur["enabled"] = bool(body["enabled"])
    if "budget_calls" in body:
        v = body["budget_calls"]
        if not isinstance(v, int) or isinstance(v, bool) or not 1 <= v <= 200:
            raise ValueError("cognitive.budget_calls: 1..200")
        cur["budget_calls"] = v
    if "llm_tokens" in body:
        v = body["llm_tokens"]
        if not isinstance(v, int) or isinstance(v, bool) or not 100 <= v <= 32768:
            raise ValueError("cognitive.llm_tokens: 100..32768")
        cur["llm_tokens"] = v
    if "executors" in body:
        ex = body["executors"]
        if not isinstance(ex, dict):
            raise ValueError("cognitive.executors: {узел: [операции]}")
        clean = {}
        for node, ops in ex.items():
            if not isinstance(node, str) or not isinstance(ops, list) or not set(ops) <= ALLOWED_OPS:
                raise ValueError(f"cognitive.executors.{node}: допустимые операции {sorted(ALLOWED_OPS)}")
            if ops:
                clean[node] = sorted(set(ops))
        cur["executors"] = clean
    if "profiles" in body:
        cur["profiles"] = normalize_profiles(body["profiles"], ALLOWED_OPS)
    if "jit_nodes" in body:
        v = body["jit_nodes"]
        if not isinstance(v, list) or len(v) > 64 or not all(isinstance(x, str) and 0 < len(x) <= 128 for x in v):
            raise ValueError("cognitive.jit_nodes: список ключей узлов, которым разрешена загрузка модели по требованию")
        cur["jit_nodes"] = sorted(set(v))
    if "sync_s" in body:
        v = body["sync_s"]
        if not isinstance(v, int) or isinstance(v, bool) or not 5 <= v <= 600:
            raise ValueError("cognitive.sync_s: 5..600")
        cur["sync_s"] = v
    if "require_measured_checkers" in body:
        cur["require_measured_checkers"] = bool(body["require_measured_checkers"])
    for k in ("max_false_accept", "max_false_reject"):
        if k in body:
            v = body[k]
            if not isinstance(v, (int, float)) or isinstance(v, bool) or not 0 <= v <= 1:
                raise ValueError(f"cognitive.{k}: 0..1")
            cur[k] = float(v)
    return cur


def owner_id(user_id):
    o = OWNER_BAD.sub("_", str(user_id or "")).strip("_.-")[:64]
    return o or "anon"


def kv_inputs(overrides):
    """Входы шаблона kv_fit: умолчания ADR §14, поля можно заменить положительными целыми."""
    p = dict(KV_INPUT)
    for k, v in (overrides or {}).items():
        if k not in KV_INPUT:
            raise ContractError(f"unknown input field {k}")
        if not isinstance(v, int) or isinstance(v, bool) or not 0 < v <= MAX_INPUT_VALUE:
            raise ContractError(f"{k} must be a positive integer")
        p[k] = v
    return {"P1": p}


class CognitiveService:
    def __init__(self, data_dir, nodes_fn, settings_fn, clock=None, busy_fn=None, urlopen=None, reachable=None):
        """nodes_fn() -> {node_key: cfg хаба}; settings_fn() -> settings.cognitive;
        busy_fn() -> ключи узлов, которые сейчас заняты обычными задачами хаба (их GPU не трогаем);
        urlopen/reachable — транспорт хаба к узлам (node_urlopen, tcp_reachable); None — напрямую."""
        data_dir = Path(data_dir)
        data_dir.mkdir(parents=True, exist_ok=True)
        self.clock = clock or RealClock()
        self.store = Store(data_dir / "cognitive.db", data_dir / "artifacts")
        self.dp = Dispatcher(self.store, self.clock,
                             external_busy=(lambda: {owner_id(k) for k in busy_fn()}) if busy_fn else None)
        self.rc = Receiver(self.store, self.dp)
        self.nodes_fn = nodes_fn
        self.settings_fn = settings_fn
        self.registry = Registry(self.dp, Transport(urlopen, reachable))
        calc = Executor("calc", "program-calc-v1", set(PROGRAM_OPERATIONS), "cpu-hub")
        self.dp.register(calc)
        self.calc = ProgramNode(calc)
        self._last_sync = 0.0
        self._last_sig = None
        self.measures_path = data_dir / "profiles.json"     # замеры проверяющих (cognitive.calibrate)
        self._calib = {}                                     # (узел, модель) -> состояние калибровки
        self._lock = threading.Lock()
        self._thread = None
        # вызовы разных узлов идут параллельно; на один узел диспетчер выдаёт не больше одной аренды (§9)
        self._pool = concurrent.futures.ThreadPoolExecutor(max_workers=8, thread_name_prefix="cognitive-call")
        self.sync()
        if self._running():
            self._ensure_loop()             # после перезапуска хаба граф продолжается из БД

    def _running(self):
        return self.store.one("SELECT COUNT(*) AS n FROM requests WHERE status='running'")["n"] > 0

    @property
    def nodes(self):
        return dict(self.registry.adapters, calc=self.calc)

    def _inputs(self):
        """Конфигурация хаба -> (узлы, pinned, profiles) для реестра."""
        cfg = self.settings_fn()
        jit = set(cfg.get("jit_nodes") or [])
        specs = [NodeSpec(owner_id(k), n.get("endpoint") or "", n.get("model") or "", owner_id(k),
                          True if k in jit else None, bool(n.get("enabled", True)))
                 for k, n in (self.nodes_fn() or {}).items()]
        pinned = {owner_id(k): ops for k, ops in (cfg.get("executors") or {}).items()}
        return specs, pinned, list(cfg.get("profiles") or [])

    def _probe(self):
        specs, pinned, profiles = self._inputs()
        return specs, pinned, profiles, self.registry.probe_all(specs)

    def _gate(self):
        """Допуск на проверку только по замеру (settings.cognitive.require_measured_checkers), иначе None."""
        cfg = self.settings_fn()
        if not cfg.get("require_measured_checkers"):
            return None
        measured = calibrate.load_profiles(self.measures_path)
        th = {"max_false_accept": cfg.get("max_false_accept", 0.1), "max_false_reject": cfg.get("max_false_reject", 0.34)}
        return lambda fp: calibrate.admitted(measured.get(fp), th)

    def _signature(self, specs, pinned, profiles):
        cfg = self.settings_fn()
        try:
            mtime = self.measures_path.stat().st_mtime_ns
        except OSError:
            mtime = 0
        gate = [cfg.get("require_measured_checkers"), cfg.get("max_false_accept"), cfg.get("max_false_reject"), mtime]
        return json.dumps([[vars(x) for x in specs], pinned, profiles, gate], sort_keys=True, default=str)

    def _stale(self):
        """Пора опрашивать: прошёл sync_s или администратор изменил узлы/допуски (тогда — сразу)."""
        if time.time() - self._last_sync > int(self.settings_fn().get("sync_s", 20)):
            return True
        return self._signature(*self._inputs()) != self._last_sig

    def _applied(self, specs, pinned, profiles, probes):
        self.registry.sync(specs, pinned, profiles, probes=probes, gate=self._gate())
        self._last_sync, self._last_sig = time.time(), self._signature(specs, pinned, profiles)

    def sync(self):
        """Синхронный опрос узлов — только пока фоновый цикл не идёт (иначе синхронизирует он)."""
        with self._lock:
            if self._thread is not None:
                return False
            self._applied(*self._probe())
            return True

    def nodes_view(self, refresh=False):
        if refresh or self._stale():
            self.sync()
        out = self.registry.snapshot()
        out["measures"] = {fp: {k: v for k, v in p.items() if k != "rows"} | {"admitted": calibrate.admitted(p, {
            "max_false_accept": self.settings_fn().get("max_false_accept", 0.1),
            "max_false_reject": self.settings_fn().get("max_false_reject", 0.34)})}
            for fp, p in calibrate.load_profiles(self.measures_path).items()}
        out["calibrations"] = [dict(v, node=k[0], model=k[1]) for k, v in self._calib.items()]
        return out

    def calibrate(self, node, model, variants=2):
        """Замер модели как проверяющего (в фоне, через транспорт хаба). Результат — в profiles.json, после чего
        реестр пересинхронизируется. Вызовы занимают GPU узла: запускать, когда узел не нужен чатам."""
        pr = self.registry.probes.get(node)
        spec = next((s for s in self._inputs()[0] if s.name == node), None)
        if not spec or not pr or not pr["reachable"] or not any(m["id"] == model for m in pr["models"]):
            raise ContractError("узел или модель не найдены в последнем опросе")
        key = (node, model)
        if (self._calib.get(key) or {}).get("state") == "running":
            return "running"
        ex = Executor(executor_name(node, model), fingerprint_for(model), {"check:*"}, spec.group or node)
        adapter = self.registry.make_node(ex, spec.endpoint, model, self.registry.transport)
        self._calib[key] = {"state": "running", "started_ms": int(time.time() * 1000), "done": 0, "total": variants * 6}

        def log(_line):
            self._calib[key]["done"] += 1

        def job():
            try:
                prof = calibrate.measure(adapter, variants, log=log)
                calibrate.save_profiles(self.measures_path, [prof])
                self._calib[key].update(state="done", finished_ms=int(time.time() * 1000))
            except Exception as exc:                        # замер не удался — видно во вкладке
                self._calib[key].update(state="error", error=repr(exc)[:200])
        self._pool.submit(job)
        return "started"

    def start(self, user_id, template="kv_fit", inputs=None):
        cfg = self.settings_fn()
        if template != "kv_fit":
            raise ContractError("unknown template")
        if self._stale():
            self.sync()
        rid = self.dp.submit(owner_id(user_id), kv_fit(llm_tokens=int(cfg.get("llm_tokens", 8000))), kv_inputs(inputs),
                             budget_calls=int(cfg.get("budget_calls", 20)))
        self._ensure_loop()
        return rid

    def _ensure_loop(self):
        with self._lock:
            if self._thread is None:
                self._thread = threading.Thread(target=self._loop, name="cognitive-loop", daemon=True)
                self._thread.start()

    def _handle(self, d):
        node = self.nodes.get(d.executor)
        if node is None:
            return                                    # исполнитель исчез из реестра: аренда истечёт, будет повтор
        resp = node.respond(d, self.clock())
        if resp is not None:
            self.rc.receive(resp[0], node.name, resp[1])

    def _loop(self):
        """Один цикл на процесс; вызовы узлов — параллельно в пуле. Решение о выходе — под тем же
        замком, что и запуск: новый запрос не останется без цикла."""
        inflight = set()
        probing = None
        try:
            while True:
                # опрос узлов — в пуле (сеть), применение к диспетчеру — здесь, в потоке tick
                if probing is None and self._stale():
                    probing = self._pool.submit(self._probe)
                if probing is not None and probing.done():
                    try:
                        self._applied(*probing.result())
                    except Exception as exc:                   # сбой опроса не останавливает граф
                        self._last_sync = time.time()
                        with self.store.tx():
                            self.store.log(None, self.clock(), "registry_error", error=repr(exc)[:200])
                    probing = None
                for d in self.dp.tick():
                    inflight.add(self._pool.submit(self._handle, d))
                for f in [f for f in inflight if f.done()]:
                    inflight.discard(f)
                    if f.exception() is not None:          # сбой адаптера: попытка истечёт по аренде
                        with self.store.tx():
                            self.store.log(None, self.clock(), "adapter_crash", error=repr(f.exception())[:200])
                if not inflight:
                    with self._lock:
                        if not self._running():
                            self._thread = None
                            return
                time.sleep(0.05 if inflight else 0.2)
        except BaseException:
            with self._lock:
                self._thread = None
            raise

    def status(self, rid, user_id, events=200):
        s = self.dp.summary(rid, owner_id(user_id))
        s["events"] = [{"ts_ms": r["ts_ms"], "kind": r["kind"], "detail": r["detail"]} for r in self.store.all(
            "SELECT ts_ms, kind, detail FROM events WHERE request_id=? ORDER BY id DESC LIMIT ?", (rid, int(events)))][::-1]
        s["calls"] = [c for n in self.nodes.values() for c in getattr(n, "calls", []) if c.get("request_id") == rid][-50:]
        return s

    def recent(self, user_id, limit=10):
        """Последние запросы этого владельца (для вкладки «Сеть»)."""
        return [dict(r) for r in self.store.all(
            "SELECT request_id, status, reason, used_calls, budget_calls, created_ms, finished_ms FROM requests"
            " WHERE owner=? ORDER BY created_ms DESC LIMIT ?", (owner_id(user_id), int(limit)))]

    def cancel(self, rid, user_id):
        return self.dp.cancel(rid, owner_id(user_id))

    def wait(self, timeout_s=30):
        """Для тестов: дождаться остановки фонового цикла."""
        t = self._thread
        if t is not None:
            t.join(timeout_s)
        return self._thread is None
