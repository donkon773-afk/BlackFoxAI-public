"""Адаптер агента-оптимизатора к вкладке «Агентные системы».

Сам агент — hub_optimizer_agent.py (автор — Mistral, hub-optimizer 1.1.0) лежит рядом без изменений; здесь только
перевод его ответа в форму для интерактивной страницы web/agents/hub-optimizer/:

  plan      — отчёт по живому состоянию кластера: оценки узлов, аномалии, маршрут под класс задачи, тренды и решения
              политики агента. Решения — рекомендации: исполнитель не подключён (как dry-run в автономном режиме агента).
  simulate  — то же для состояния, изменённого вручную в песочнице «что если» (узел упал, перегрелся, LLM включилась).
              Изменения применяются к копии и в хаб не попадают.
"""
import copy
import threading
import time

from . import AgentError
from . import hub_optimizer_agent as core

ACTIONS = ("plan", "simulate")
# поля песочницы и допустимые значения
OVERRIDE_LIMITS = {"gpu_temp_c": (0, 120), "gpu_mem_percent": (0, 100), "llm_latency_ms": (0, 60000),
                   "cpu_percent": (0, 100), "ram_percent": (0, 100)}
OVERRIDE_FLAGS = ("online", "llm_online")
MAX_OVERRIDE_NODES = 32
HISTORY_EVERY_S = 20                    # реже — тренды по окну агента, чаще — снимки почти одинаковы
_history = core.StateHistory(size=16)
_history_lock = threading.Lock()
_last_push = [0.0]


def normalize(telemetry):
    """Форма телеметрии, на которую рассчитан агент: cpu/ram/net — объекты, gpus — список объектов.

    Хаб отдаёт null, пока агент узла не прислал показания, а hub-optimizer 1.1.0 на онлайн-узле с ram: null падает
    (score_nodes: .get у None). Файл агента не правим — нормализуем здесь, на входе."""
    for t in (telemetry.get("nodes") or {}).values():
        if isinstance(t, dict):
            for part in ("cpu", "ram", "net"):
                if not isinstance(t.get(part), dict):
                    t[part] = {}
            t["gpus"] = [g for g in t.get("gpus") or [] if isinstance(g, dict)] if isinstance(t.get("gpus"), list) else []
    return telemetry


def _task_class(args):
    tc = args.get("task_class") or "chat"
    if not isinstance(tc, str) or tc not in core.TASK_CLASSES:
        raise AgentError("Неизвестный класс задачи", 400)
    return tc


def _number(field, value):
    lo, hi = OVERRIDE_LIMITS[field]
    if isinstance(value, bool) or not isinstance(value, (int, float)) or not lo <= value <= hi:
        raise AgentError("%s: число от %s до %s" % (field, lo, hi), 400)
    return value


def apply_overrides(telemetry, nodes, overrides):
    """Копии телеметрии и реестра узлов с ручными изменениями песочницы. Входные данные не меняются."""
    if not isinstance(overrides, dict) or len(overrides) > MAX_OVERRIDE_NODES:
        raise AgentError("overrides: ожидается объект {узел: {поле: значение}}", 400)
    tel, nds = copy.deepcopy(telemetry), copy.deepcopy(nodes)
    by_key = {n.get("key"): n for n in nds if isinstance(n, dict)}
    tnodes = tel.setdefault("nodes", {})
    for key, changes in overrides.items():
        if key not in by_key and key not in tnodes:
            raise AgentError("Неизвестный узел в песочнице", 400)
        if not isinstance(changes, dict):
            raise AgentError("Изменения узла — объект {поле: значение}", 400)
        t = tnodes.setdefault(key, {"node_key": key, "online": False, "gpus": [], "net": {}})
        net = t["net"] = dict(t.get("net") or {})
        gpus = t.get("gpus") or []
        for field, value in changes.items():
            if field in OVERRIDE_FLAGS:
                if not isinstance(value, bool):
                    raise AgentError("%s: true или false" % field, 400)
                if field == "online":
                    t["online"] = value
                    if key in by_key:
                        by_key[key]["status"] = "online" if value else "offline"
                else:
                    net["llm_status"] = "online" if value else "offline"
            elif field in ("gpu_temp_c", "gpu_mem_percent"):
                if not gpus or not isinstance(gpus[0], dict):
                    raise AgentError("У узла нет данных GPU", 400)
                gpus[0]["temp_c" if field == "gpu_temp_c" else "mem_percent"] = _number(field, value)
            elif field == "llm_latency_ms":
                net["llm_latency_ms"] = _number(field, value)
            elif field in ("cpu_percent", "ram_percent"):
                part = "cpu" if field == "cpu_percent" else "ram"
                t[part] = dict(t.get(part) or {}, percent=_number(field, value))
            else:
                raise AgentError("Неизвестное поле песочницы: %s" % str(field)[:40], 400)
    return tel, nds


def _node_cards(telemetry, nodes):
    """Сводка по узлу для карточек и песочницы: реестр + последние показания."""
    tnodes = telemetry.get("nodes") or {}
    keys = [n.get("key") for n in nodes if isinstance(n, dict) and n.get("key")]
    keys += [k for k in tnodes if k not in keys]
    by_key = {n.get("key"): n for n in nodes if isinstance(n, dict)}
    out = []
    for key in keys:
        n, t = by_key.get(key) or {}, tnodes.get(key) or {}
        net, gpus = t.get("net") or {}, t.get("gpus") or []
        g = gpus[0] if gpus and isinstance(gpus[0], dict) else {}
        out.append({"key": key, "name": n.get("name") or t.get("hostname") or key, "model": n.get("model", ""),
                    "hardware": n.get("hardware", ""), "status": n.get("status", ""), "vision": bool(n.get("vision")),
                    "exec_enabled": bool(n.get("exec_enabled")), "online": bool(t.get("online")),
                    "llm_status": net.get("llm_status"), "latency_ms": net.get("llm_latency_ms"),
                    "cpu": (t.get("cpu") or {}).get("percent"), "ram": (t.get("ram") or {}).get("percent"),
                    "gpu": g.get("name"), "gpu_mem": g.get("mem_percent"), "gpu_mem_total_mb": g.get("mem_total_mb"),
                    "gpu_temp": g.get("temp_c"), "has_gpu": bool(g), "updated_at": t.get("updated_at")})
    return out


def _trends(telemetry, nodes):
    with _history_lock:
        now = time.monotonic()
        if now - _last_push[0] >= HISTORY_EVERY_S:
            _history.push(copy.deepcopy(telemetry), copy.deepcopy(nodes))
            _last_push[0] = now
        return [t.as_dict() for key in (telemetry.get("nodes") or {}) for t in _history.trends(key)]


def _run(telemetry, nodes, task_class, simulated):
    opt = core.HubOptimizer(telemetry=telemetry, nodes=nodes)
    report = opt.plan(task_class)
    decisions = [d.as_dict() for d in core.PolicyEngine().decide(opt, report, tick=0)]
    return {"simulated": simulated, "telemetry_ts": telemetry.get("ts"), "report": report, "decisions": decisions,
            "nodes": _node_cards(telemetry, nodes), "agent_version": core.AGENT_VERSION,
            "task_classes": [{"id": k, "desc": v["desc"], "mode": v["mode"], "requires": list(v["requires"])}
                             for k, v in core.TASK_CLASSES.items()]}


def handle(action, args, ctx):
    task_class = _task_class(args)
    telemetry, nodes = normalize(copy.deepcopy(ctx.telemetry() or {})), ctx.nodes() or []
    if action == "plan":
        out = _run(telemetry, nodes, task_class, False)
        out["trends"] = _trends(telemetry, nodes)
        return out
    if action == "simulate":
        tel, nds = apply_overrides(telemetry, nodes, args.get("overrides") or {})
        return dict(_run(tel, nds, task_class, True), trends=[])
    raise AgentError("Неизвестное действие агента", 400)
