"""Реестр узлов функциональной сети: обнаружение моделей, допуски, синхронизация с диспетчером.

    python -m cognitive.registry --nodes nodes.json      # что сеть видит сейчас (только чтение)

Узел — любой OpenAI-совместимый сервер: LM Studio, Ollama, llama.cpp server, vLLM. Модели на узлах
меняются, узлы уходят в офлайн и возвращаются. Registry.sync() опрашивает узлы (параллельно),
строит желаемый набор исполнителей «узел × модель» и приводит к нему реестр диспетчера:
  * новые — регистрирует (со своим адаптером);
  * пропавшие (узел недоступен, модель выгружена) — после miss_limit промахов подряд выключает
    (диспетчер отзывает аренды, задачи уходят на повтор к другим);
  * вернувшиеся — включает обратно, в том числе после ERR UNREACHABLE от самого узла;
  * лишённые допуска администратором — выключает сразу.

Допуск даёт администратор, а не модель (ADR §3, §8) — два способа:
  pinned   — {узел: [операции]}: узел с моделью из его конфигурации (как было до реестра);
  profiles — [{"match": "qwen3.5*", "operations": ["check:*"]}]: допуск по имени модели на любом
             узле, где она доступна; первое совпадение выигрывает. Узел с pinned-записью в
             обнаружении не участвует.
Модель годна, если загружена или сервер сам отдаёт всё, что перечислил (llama.cpp, vLLM).
Невыгруженную модель реестр берёт, только если узлу разрешена загрузка по требованию (allow_jit;
по умолчанию да для Ollama, нет для LM Studio — на ПК 3060 загрузка по API сломана, см. HANDOFF).

Отпечаток модели нормализуется (без издателя и квантования): одна модель на двух узлах или в
двух квантованиях — один отпечаток, и она не станет «независимым» проверяющим самой себя (ADR §8).
Транспорт внедряется: в хабе — node_urlopen/tcp_reachable (контур shield), вне хаба — прямой.
Только stdlib.
"""
import argparse
import concurrent.futures
import fnmatch
import hashlib
import json
import re
import socket
import sys
import urllib.error
import urllib.parse
import urllib.request
from dataclasses import dataclass
from pathlib import Path

from .adapters import OpenAICompatNode, fingerprint_for, model_family
from .scheduler import Executor

JIT_DEFAULT = {"ollama": True, "lmstudio": False, "llamacpp": False, "openai": False}
MAX_PROFILES = 32
GLOB_RE = re.compile(r"^[A-Za-z0-9_.:/@*?\[\]-]{1,100}$")


def base_url(endpoint):
    m = re.match(r"^(https?://[^/]+)", (endpoint or "").strip())
    return m.group(1) if m else (endpoint or "").rstrip("/")


class Transport:
    """urlopen + проверка доступности. В хабе — функции хаба (через контур), иначе — напрямую."""

    def __init__(self, urlopen=None, reachable=None, connect_timeout_s=3.0):
        self.urlopen = urlopen or urllib.request.urlopen
        self._reachable = reachable
        self.connect_timeout_s = connect_timeout_s

    def reachable(self, url):
        """None — доступен, иначе строка-причина (как tcp_reachable в хабе)."""
        if self._reachable is not None:
            return self._reachable(url)
        u = urllib.parse.urlsplit(url)
        try:
            with socket.create_connection((u.hostname, u.port or (443 if u.scheme == "https" else 80)),
                                          timeout=self.connect_timeout_s):
                return None
        except OSError as exc:
            return str(exc) or type(exc).__name__

    def get_json(self, url, timeout=4.0):
        req = urllib.request.Request(url, method="GET", headers={"User-Agent": "BlackFoxCognitive/1"})
        with self.urlopen(req, timeout=timeout) as r:
            return json.loads(r.read().decode("utf-8"))


def _model(mid, loaded=None, mtype="", quant="", ctx=None):
    return {"id": mid, "loaded": loaded, "type": mtype or "", "quant": quant or "", "ctx": ctx}


def probe(endpoint, transport, timeout=4.0):
    """-> {"reachable", "backend", "models": [...], "error"}. Ошибка опроса — данные, не исключение."""
    base = base_url(endpoint)
    why = transport.reachable(base)
    if why:
        return {"reachable": False, "backend": None, "models": [], "error": f"unreachable: {why}"[:200]}
    errors = []
    try:                                                   # LM Studio: состояние загрузки каждой модели
        v0 = transport.get_json(base + "/api/v0/models", timeout)
        rows = v0.get("data") if isinstance(v0, dict) else None
        # это LM Studio, только если у моделей есть state (иначе сервер просто отдал что-то на любой путь)
        if isinstance(rows, list) and all(isinstance(m, dict) and "state" in m for m in rows):
            return {"reachable": True, "backend": "lmstudio", "error": "", "models": [
                _model(m["id"], m.get("state") == "loaded", m.get("type"), m.get("quantization"),
                       m.get("max_context_length")) for m in v0["data"] if isinstance(m, dict) and m.get("id")]}
    except (urllib.error.URLError, OSError, ValueError) as exc:
        errors.append(f"v0: {type(exc).__name__}")
    try:                                                   # Ollama: установленные + загруженные (/api/ps)
        tags = transport.get_json(base + "/api/tags", timeout)
        if isinstance(tags, dict) and isinstance(tags.get("models"), list):
            try:
                ps = {m.get("name") for m in transport.get_json(base + "/api/ps", timeout).get("models") or []}
            except (urllib.error.URLError, OSError, ValueError, AttributeError):
                ps = set()
            return {"reachable": True, "backend": "ollama", "error": "", "models": [
                _model(m["name"], m["name"] in ps, "", (m.get("details") or {}).get("quantization_level"))
                for m in tags["models"] if isinstance(m, dict) and m.get("name")]}
    except (urllib.error.URLError, OSError, ValueError) as exc:
        errors.append(f"tags: {type(exc).__name__}")
    try:                                                   # llama.cpp server, vLLM, прочие OpenAI-совместимые
        data = transport.get_json(base + "/v1/models", timeout)
        rows = data.get("data") if isinstance(data, dict) else None
        if isinstance(rows, list):
            llamacpp = any(isinstance(m, dict) and m.get("meta") for m in rows)
            return {"reachable": True, "backend": "llamacpp" if llamacpp else "openai", "error": "", "models": [
                _model(m["id"], True if llamacpp else None, "", "", (m.get("meta") or {}).get("n_ctx"))
                for m in rows if isinstance(m, dict) and m.get("id")]}
    except (urllib.error.URLError, OSError, ValueError) as exc:
        errors.append(f"v1: {type(exc).__name__}")
    return {"reachable": True, "backend": None, "models": [], "error": ("no model listing: " + ", ".join(errors))[:200]}


def is_chat_model(m):
    return m["type"] not in ("embeddings", "embedding") and "embed" not in m["id"].lower()


def usable(m, backend, allow_jit):
    """Модель можно вызывать сейчас: загружена, сервер отдаёт всё перечисленное, или разрешена загрузка."""
    if not is_chat_model(m):
        return False
    if m["loaded"] is None or m["loaded"]:
        return True
    return bool(JIT_DEFAULT.get(backend, False) if allow_jit is None else allow_jit)


def match_profile(profiles, model_id):
    mid, fam = model_id.lower(), model_family(model_id)
    for p in profiles or []:
        pat = p["match"].lower()
        if fnmatch.fnmatchcase(mid, pat) or fnmatch.fnmatchcase(fam, pat):
            return sorted(set(p["operations"]))
    return []


def gate_ops(ops, fingerprint, gate):
    """Допуск на проверку — только по замеру (ADR §8): check-операции снимаются, если gate(отпечаток) ложь.
    -> (оставшиеся операции, снятые операции)."""
    if gate is None or gate(fingerprint):
        return list(ops), []
    held = [o for o in ops if o.startswith("check:")]
    return [o for o in ops if o not in held], held


def executor_name(node, model_id):
    name = f"{node}.{fingerprint_for(model_id)}"
    if len(name) > 64:
        h = hashlib.sha256(name.encode("utf-8")).hexdigest()[:8]
        name = f"{node[:24]}.{fingerprint_for(model_id)[:30].rstrip('_.-')}.{h}"
    return name


def normalize_profiles(value, allowed_ops):
    """Проверка settings.cognitive.profiles: список {"match": glob, "operations": [...]}."""
    if not isinstance(value, list) or len(value) > MAX_PROFILES:
        raise ValueError(f"cognitive.profiles: список до {MAX_PROFILES} записей")
    out = []
    for p in value:
        if not isinstance(p, dict) or set(p) != {"match", "operations"}:
            raise ValueError('cognitive.profiles: запись {"match": "...", "operations": [...]}')
        if not isinstance(p["match"], str) or not GLOB_RE.fullmatch(p["match"]):
            raise ValueError("cognitive.profiles.match: шаблон имени модели (буквы, цифры, _ . : / @ - * ? [ ])")
        ops = p["operations"]
        if not isinstance(ops, list) or not ops or not set(ops) <= allowed_ops:
            raise ValueError(f"cognitive.profiles.operations: непустой список из {sorted(allowed_ops)}")
        out.append({"match": p["match"], "operations": sorted(set(ops))})
    return out


@dataclass
class NodeSpec:
    name: str                     # имя узла в сети (безопасный идентификатор)
    endpoint: str
    model: str = ""               # модель из конфигурации узла (для pinned)
    group: str = ""               # общая GPU; по умолчанию — сам узел
    allow_jit: object = None      # None — по типу сервера (JIT_DEFAULT)
    enabled: bool = True
    reasoning: str = ""           # reasoning_effort для моделей узла ("none" — без рассуждений)


class Registry:
    def __init__(self, dp, transport=None, miss_limit=2, make_node=None, probe_timeout_s=4.0):
        self.dp = dp
        self.transport = transport or Transport()
        self.miss_limit = miss_limit
        self.probe_timeout_s = probe_timeout_s
        self.make_node = make_node or (lambda ex, endpoint, model, transport, reasoning="": OpenAICompatNode(
            ex, endpoint, model, clock=dp.clock, opener=transport.urlopen, reachable=transport.reachable,
            reasoning_effort=reasoning))
        self.managed = {}          # имя исполнителя -> желаемая запись (node, model, endpoint, fp, ops, kind)
        self.adapters = {}         # имя исполнителя -> адаптер; заменяется целиком (читают потоки вызовов)
        self.misses = {}
        self.probes = {}           # узел -> результат последнего опроса
        self.synced_ms = None

    # ---- чистая часть: опрос -> желаемый набор
    def probe_all(self, specs):
        live = [s for s in specs if s.enabled and s.endpoint]
        if not live:
            return {}
        with concurrent.futures.ThreadPoolExecutor(max_workers=min(8, len(live))) as pool:
            futs = {s.name: pool.submit(probe, s.endpoint, self.transport, self.probe_timeout_s) for s in live}
        return {k: f.result() for k, f in futs.items()}

    @staticmethod
    def plan(specs, probes, pinned, profiles, gate=None):
        """-> (desired {имя: запись}, visible {(узел, модель)}). up=False — узел/модель сейчас недоступны.
        gate(отпечаток) -> bool — есть ли у модели годный замер для допуска на проверку (None — не требуется)."""
        desired, visible = {}, set()
        for s in specs:
            pr = probes.get(s.name)
            if not s.enabled or pr is None:
                continue
            group = s.group or s.name
            for m in pr["models"]:
                if usable(m, pr["backend"], s.allow_jit):
                    visible.add((s.name, m["id"]))
            if s.name in pinned:
                if not s.model:
                    continue
                listed = [m for m in pr["models"] if m["id"] == s.model or model_family(m["id"]) == model_family(s.model)]
                # нет списка моделей (сервер его не отдаёт) — судим только по доступности узла
                ok = pr["reachable"] and (not pr["models"] or any(usable(m, pr["backend"], s.allow_jit) for m in listed))
                if ok:
                    visible.add((s.name, s.model))
                ops, held = gate_ops(sorted(set(pinned[s.name])), fingerprint_for(s.model), gate)
                if ops:
                    desired[s.name] = {"node": s.name, "model": s.model, "endpoint": s.endpoint, "group": group,
                                       "fingerprint": fingerprint_for(s.model), "operations": ops, "gated": held,
                                       "kind": "pinned", "up": ok, "reasoning": s.reasoning}
                continue
            for m in pr["models"]:
                ops, held = gate_ops(match_profile(profiles, m["id"]), fingerprint_for(m["id"]), gate)
                if not ops or not usable(m, pr["backend"], s.allow_jit):
                    continue
                desired[executor_name(s.name, m["id"])] = {
                    "node": s.name, "model": m["id"], "endpoint": s.endpoint, "group": group,
                    "fingerprint": fingerprint_for(m["id"]), "operations": ops, "gated": held, "kind": "discovered",
                    "up": True, "reasoning": s.reasoning}
        return desired, visible

    # ---- применение к диспетчеру (вызывать из того же потока, что и dp.tick)
    def apply(self, desired, visible):
        now = self.dp.clock()
        changes = []
        adapters = dict(self.adapters)                     # копия при записи: self.adapters читают без замка

        def log(event, name, **kw):
            changes.append(dict(kw, event=event, executor=name))

        for name, d in desired.items():
            cur = self.managed.get(name)
            same = cur is not None and all(cur.get(k) == d.get(k) for k in ("model", "endpoint", "group", "fingerprint",
                                                                             "operations", "reasoning"))
            if not same:
                if name in self.dp.executors and name not in self.managed:
                    log("node_name_conflict", name, node=d["node"])
                    continue
                ex = Executor(name, d["fingerprint"], set(d["operations"]), d["group"])
                self.dp.register(ex)
                adapters[name] = self.make_node(ex, d["endpoint"], d["model"], self.transport,
                                                **({"reasoning": d["reasoning"]} if d.get("reasoning") else {}))
                self.managed[name] = d
                self.misses[name] = 0
                if not d["up"]:
                    self.dp.set_health(name, False)          # и отзыв аренд прежней версии исполнителя
                log("node_added" if cur is None else "node_updated", name, node=d["node"], model=d["model"],
                    operations=d["operations"], up=d["up"])
                continue
            self.managed[name] = d
            ex = self.dp.executors[name]
            if d["up"]:
                self.misses[name] = 0
                if not ex.healthy:
                    self.dp.set_health(name, True)
                    log("node_restored", name, node=d["node"])
            else:
                self._miss(name, log, "unavailable")
        for name in [n for n in self.managed if n not in desired]:
            d = self.managed[name]
            if (d["node"], d["model"]) in visible:         # модель на месте, а допуска больше нет — сразу
                if self.dp.executors[name].healthy:
                    self.dp.set_health(name, False)
                    log("node_revoked", name, node=d["node"])
                self.managed[name] = dict(d, operations=[], up=False)
            else:
                self._miss(name, log, "gone")
        self.adapters = adapters
        self.synced_ms = now
        if changes:
            with self.dp.store.tx():
                for c in changes:
                    self.dp.store.log(None, now, c.pop("event"), **c)
        return changes

    def _miss(self, name, log, reason):
        self.misses[name] = self.misses.get(name, 0) + 1
        if self.misses[name] >= self.miss_limit and self.dp.executors[name].healthy:
            self.dp.set_health(name, False)
            log("node_lost", name, node=self.managed[name]["node"], reason=reason, misses=self.misses[name])

    def sync(self, specs, pinned=None, profiles=None, probes=None, gate=None):
        self.probes = self.probe_all(specs) if probes is None else probes
        desired, visible = self.plan(specs, self.probes, pinned or {}, profiles or [], gate)
        return self.apply(desired, visible)

    def snapshot(self):
        """Состояние для оператора: узлы, модели, исполнители. Без адресов узлов (они в конфигурации)."""
        by_model = {(d["node"], d["model"]): n for n, d in self.managed.items()}
        nodes = []
        for node, pr in sorted(self.probes.items()):
            nodes.append({"node": node, "reachable": pr["reachable"], "backend": pr["backend"], "error": pr["error"],
                          "models": [dict(m, family=model_family(m["id"]), fingerprint=fingerprint_for(m["id"]),
                                          executor=by_model.get((node, m["id"])))
                                     for m in pr["models"]]})
        execs = [{"executor": n, "node": d["node"], "model": d["model"], "fingerprint": d["fingerprint"],
                  "operations": d["operations"], "gated": d.get("gated", []), "kind": d["kind"],
                  "healthy": self.dp.executors[n].healthy,
                  "misses": self.misses.get(n, 0)} for n, d in sorted(self.managed.items())]
        return {"synced_ms": self.synced_ms, "nodes": nodes, "executors": execs}


def load_nodes_file(path):
    """nodes.json: список узлов (как у demo) или {"nodes": [...], "profiles": [...]}.
    Узел с "operations" и "model" — pinned; без "operations" — участвует в обнаружении по profiles."""
    return parse_nodes(json.loads(Path(path).read_text(encoding="utf-8")))


def parse_nodes(raw):
    rows, profiles = (raw, []) if isinstance(raw, list) else (raw.get("nodes") or [], raw.get("profiles") or [])
    specs, pinned = [], {}
    for n in rows:
        specs.append(NodeSpec(n["name"], n["endpoint"], n.get("model", ""), n.get("group", ""), n.get("allow_jit"),
                              n.get("enabled", True), n.get("reasoning", "")))
        if n.get("operations"):
            pinned[n["name"]] = list(n["operations"])
    return specs, pinned, profiles


def main(argv=None):
    from .scheduler import Dispatcher
    from .store import Store
    import tempfile
    ap = argparse.ArgumentParser(description="Что видит функциональная сеть: узлы, модели, допуски")
    ap.add_argument("--nodes", required=True)
    a = ap.parse_args(argv)
    sys.stdout.reconfigure(encoding="utf-8", errors="replace")
    specs, pinned, profiles = load_nodes_file(a.nodes)
    with tempfile.TemporaryDirectory() as tmp:
        store = Store(Path(tmp) / "c.db", Path(tmp) / "a")
        reg = Registry(Dispatcher(store))
        reg.sync(specs, pinned, profiles)
        snap = reg.snapshot()
        store.close()
    for n in snap["nodes"]:
        state = f"{n['backend'] or '?'}" if n["reachable"] else "офлайн"
        print(f"\n[{n['node']}] {state} {n['error']}".rstrip())
        for m in n["models"]:
            mark = "загружена" if m["loaded"] else ("отдаётся" if m["loaded"] is None else "не загружена")
            print(f"   {m['id']:<48} {mark:<13} {m['quant']:<10} → {m['executor'] or '—'}")
    print("\nИсполнители:")
    for e in snap["executors"]:
        print(f"   {e['executor']:<44} {'ok ' if e['healthy'] else 'off'} {e['kind']:<10} {','.join(e['operations'])}")
    if not snap["executors"]:
        print("   нет: узлы офлайн, нужные модели не загружены или нет допуска (operations у узла / profiles)")


if __name__ == "__main__":
    main()
