"""Вкладка «Агентные системы»: каталог agent_systems/registry.json, адаптер оптимизатора, маршрут /api/agents и интерфейс."""
import copy
import json
import shutil
import subprocess
import types
from pathlib import Path

import pytest

import agent_systems
from agent_systems import AgentError, hub_optimizer

ROOT = Path(__file__).resolve().parent.parent
WEB = ROOT / "web"

TELEMETRY = {
    "ts": "2026-11-08T23:41:23",
    "nodes": {
        "desktop": {"node_key": "desktop", "online": True, "hostname": "DESKTOP", "cpu": {"percent": 25.7}, "ram": {"percent": 53},
                    "gpus": [{"index": 0, "name": "NVIDIA GeForce RTX 3060", "mem_used_mb": 1448, "mem_total_mb": 12288,
                              "mem_percent": 11.8, "temp_c": 37}],
                    "net": {"llm_status": "offline", "llm_latency_ms": 0}, "has_error": False},
        "laptop": {"node_key": "laptop", "online": False, "cpu": None, "ram": None, "gpus": [],
                   "net": {"llm_status": "offline", "llm_latency_ms": 24}, "has_error": True},
    },
    "host": {},
}
NODES = [
    {"key": "laptop", "name": "Ноутбук RTX 3070", "model": "qwen3.5-9b", "enabled": True, "status": "offline", "vision": True,
     "exec_enabled": True, "hardware": "RTX 3070 Laptop 8GB"},
    {"key": "desktop", "name": "<img src=x onerror=alert(1)>", "model": "gpt-oss-20b", "enabled": True, "status": "offline",
     "vision": False, "exec_enabled": False, "hardware": "RTX 3060 12GB"},
]


def ctx():
    return types.SimpleNamespace(telemetry=lambda: copy.deepcopy(TELEMETRY), nodes=lambda: copy.deepcopy(NODES))


def codes(result):
    return {(a["node"], a["code"]) for a in result["report"]["anomalies"]}


def test_registry_entries_are_consistent():
    entries = agent_systems.load_registry()
    assert len({a["id"] for a in entries}) == len(entries)
    for a in entries:
        if a["type"] == "panel":
            assert (WEB / a["page"]).is_file(), a["page"]
            mod = agent_systems.module_for(a)
            assert set(a["actions"]) <= set(mod.ACTIONS)
        else:
            assert a["open"]["tab"] in (WEB / "index.html").read_text(encoding="utf-8"), a["open"]["tab"]
    cat = agent_systems.catalog()
    assert [a["id"] for a in cat][0] == "hub-optimizer"
    assert all(a["available"] for a in cat)
    assert not any("module" in a for a in cat)              # имя модуля интерфейсу не нужно


@pytest.mark.parametrize("bad", [
    {"id": "x1", "module": "../evil", "page": "agents/x1/index.html", "actions": ["plan"]},
    {"id": "x1", "module": "os.path", "page": "agents/x1/index.html", "actions": ["plan"]},
    {"id": "x1", "module": "ok_mod", "page": "../secrets.html", "actions": ["plan"]},
    {"id": "x1", "module": "ok_mod", "page": "agents/x1/index.html", "actions": []},
    {"id": "X!", "module": "ok_mod", "page": "agents/x1/index.html", "actions": ["plan"]},
    {"id": "x1", "type": "link", "open": {"tab": "javascript:alert(1)"}},
    {"id": "x1", "type": "link", "open": {"tab": "sky"}, "module": "hub_optimizer"},
    {"id": "x1", "type": "robot", "open": {"tab": "sky"}},
])
def test_registry_rejects_unsafe_entries(tmp_path, bad):
    path = tmp_path / "registry.json"
    path.write_text(json.dumps({"agents": [bad]}), encoding="utf-8")
    with pytest.raises(ValueError):
        agent_systems.load_registry(path)


def test_registry_rejects_duplicate_ids(tmp_path):
    entry = {"id": "dup", "type": "link", "open": {"tab": "sky"}}
    path = tmp_path / "registry.json"
    path.write_text(json.dumps({"agents": [entry, entry]}), encoding="utf-8")
    with pytest.raises(ValueError):
        agent_systems.load_registry(path)


def test_broken_panel_is_listed_as_unavailable(tmp_path):
    path = tmp_path / "registry.json"
    path.write_text(json.dumps({"agents": [{"id": "ghost", "module": "no_such_agent", "page": "agents/ghost/index.html", "actions": ["plan"]}]}),
                    encoding="utf-8")
    [item] = agent_systems.catalog(path)
    assert item["available"] is False and "ModuleNotFoundError" in item["problem"]
    with pytest.raises(AgentError) as e:
        agent_systems.call("ghost", "plan", {}, ctx(), path)
    assert e.value.status == 503


def test_plan_on_sample_state():
    r = agent_systems.call("hub-optimizer", "plan", {"task_class": "code"}, ctx())
    assert r["agent"] == "hub-optimizer" and r["action"] == "plan" and r["simulated"] is False
    assert r["report"]["cluster"] == {"nodes_total": 2, "nodes_online": 1, "llm_online": 0}
    assert ("desktop", "llm_offline") in codes(r) and ("laptop", "node_offline") in codes(r)
    assert {d["action"] for d in r["decisions"]} >= {"restart_llm", "notify"}
    assert r["report"]["routing"]["task_class"] == "code"
    assert {t["id"] for t in r["task_classes"]} == set(hub_optimizer.core.TASK_CLASSES)
    assert {n["key"] for n in r["nodes"]} == {"desktop", "laptop"}
    assert isinstance(r["trends"], list)


def test_online_node_without_readings_does_not_crash_agent():
    # hub-optimizer 1.1.0 падает на онлайн-узле с ram: null; адаптер нормализует телеметрию на входе
    tel = copy.deepcopy(TELEMETRY)
    tel["nodes"]["laptop"].update(online=True, ram=None, cpu=None, gpus=None, net=None)
    live = types.SimpleNamespace(telemetry=lambda: copy.deepcopy(tel), nodes=lambda: copy.deepcopy(NODES))
    r = agent_systems.call("hub-optimizer", "plan", {}, live)
    assert r["report"]["cluster"]["nodes_online"] == 2
    with pytest.raises(AttributeError):                     # исходный агент без нормализации — падает
        hub_optimizer.core.HubOptimizer(telemetry=tel, nodes=NODES).plan("chat")


def test_simulate_changes_only_a_copy():
    live = ctx()
    r = agent_systems.call("hub-optimizer", "simulate", {"task_class": "chat", "overrides": {
        "desktop": {"llm_online": True, "gpu_temp_c": 95}, "laptop": {"online": True}}}, live)
    assert r["simulated"] is True and r["trends"] == []
    assert ("desktop", "llm_offline") not in codes(r)
    assert any(code.startswith("gpu_overheat") for node, code in codes(r) if node == "desktop")
    assert r["report"]["cluster"]["llm_online"] == 1
    tel, nodes = copy.deepcopy(TELEMETRY), copy.deepcopy(NODES)
    hub_optimizer.apply_overrides(tel, nodes, {"desktop": {"cpu_percent": 99}})
    assert tel == TELEMETRY and nodes == NODES               # входные данные песочница не трогает


@pytest.mark.parametrize("overrides, text", [
    ({"nobody": {"online": True}}, "Неизвестный узел"),
    ({"desktop": {"gpu_temp_c": 500}}, "gpu_temp_c"),
    ({"desktop": {"online": "yes"}}, "true или false"),
    ({"desktop": {"endpoint": "http://evil"}}, "Неизвестное поле"),
    ({"laptop": {"gpu_mem_percent": 50}}, "нет данных GPU"),
    (["desktop"], "overrides"),
])
def test_simulate_rejects_bad_overrides(overrides, text):
    with pytest.raises(AgentError) as e:
        agent_systems.call("hub-optimizer", "simulate", {"overrides": overrides}, ctx())
    assert e.value.status == 400 and text in str(e.value)


def test_call_errors():
    with pytest.raises(AgentError) as e:
        agent_systems.call("nobody", "plan", {}, ctx())
    assert e.value.status == 404
    for agent, action, args in (("hub-optimizer", "run_shell", {}), ("hub-optimizer", "plan", {"task_class": "mining"}),
                                ("hub-optimizer", "plan", ["x"]), ("studio-team", "plan", {})):
        with pytest.raises(AgentError) as e:
            agent_systems.call(agent, action, args, ctx())
        assert e.value.status == 400, (agent, action)
    with pytest.raises(AgentError) as e:
        agent_systems.call("hub-optimizer", "plan", {"task_class": "x" * 30000}, ctx())
    assert e.value.status == 413


def test_vendored_agent_is_unchanged_and_stdlib_only():
    src = (ROOT / "agent_systems" / "hub_optimizer_agent.py").read_text(encoding="utf-8")
    assert 'AGENT_VERSION = "1.1.0"' in src
    for banned in ("import subprocess", "import socket", "urllib", "requests", "os.system", "eval(", "exec("):
        assert banned not in src, banned


def test_hub_route(hub):
    admin = hub["admin"]
    st, r = admin.call("/api/agents", {"action": "list"})
    assert st == 200, r
    assert "hub-optimizer" in {a["id"] for a in r["agents"]}
    st, r = admin.call("/api/agents", {"action": "call", "id": "hub-optimizer", "op": "plan", "args": {"task_class": "chat"}})
    assert st == 200, r
    assert {"report", "decisions", "nodes", "task_classes"} <= set(r)
    st, r = admin.call("/api/agents", {"action": "call", "id": "hub-optimizer", "op": "plan", "args": {"task_class": "mining"}})
    assert st == 400 and "класс" in r["error"]
    st, r = admin.call("/api/agents", {"action": "dance"})
    assert st == 400
    assert hub["user"].call("/api/agents", {"action": "list"})[0] == 403


@pytest.mark.skipif(not shutil.which("node"), reason="Node required for frontend regression")
def test_catalog_tab_renders():
    cat = agent_systems.catalog()
    script = r"""
const fs = require('node:fs'), vm = require('node:vm'), assert = require('node:assert/strict');
const els = new Map(), store = {}, posted = [], shown = [];
const el = id => { if (!els.has(id)) els.set(id, { innerHTML: '', classList: { add(){}, remove(){} }, addEventListener(){}, focus(){},
  contentWindow: { postMessage: (m) => posted.push(m) } }); return els.get(id); };
const ctx = vm.createContext({
  $: el, esc: s => String(s ?? '').replace(/[&<>"']/g, c => ({'&':'&amp;','<':'&lt;','>':'&gt;','"':'&quot;',"'":'&#39;'}[c])),
  UI: { applyUi(){}, showTab: t => shown.push(t), toast(){} }, document: { documentElement: { dataset: { theme: 'amber' } } },
  location: { origin: 'https://hub' }, localStorage: { getItem: k => store[k] ?? null, setItem: (k, v) => { store[k] = v; } },
  api: async () => ({ agents: CATALOG }),
});
vm.runInContext(fs.readFileSync('web/agentsys.js', 'utf8') + ';globalThis.AgentSys = AgentSys;', ctx);
const A = ctx.AgentSys;
(async () => {
  await A.open();
  let html = el('agentsWrap').innerHTML;
  assert.equal((html.match(/class="atlas-card agent-card/g) || []).length, CATALOG.length);
  assert.match(html, /Оптимизатор хаба/); assert.match(html, /Перейти: Терминал → Разработка → Студия/);
  A.setFilter('panel');
  assert.equal((el('agentsWrap').innerHTML.match(/class="atlas-card agent-card/g) || []).length, CATALOG.filter(a => a.type === 'panel').length);
  assert.match(el('agentsWrap').innerHTML, /Mistral Dev/);
  A.read('hub-optimizer');
  assert.equal(store['bf.agentsys'], 'hub-optimizer');
  assert.match(el('agentsWrap').innerHTML, /src="\/agents\/hub-optimizer\/index.html"/);
  A.leave();
  assert.equal(posted.at(-1).type, 'bf-agent-visibility'); assert.equal(posted.at(-1).visible, false);   // объект из vm: сравнение по полям
  // ссылка ведёт на вкладку хаба, панели не открывает
  A.activate('sky-agents'); assert.equal(shown.at(-1), 'sky');
  A.read('sky-agents'); assert.match(el('agentsWrap').innerHTML, /Агентные системы/);
  // следующий заход — сразу последняя открытая панель (возврат к каталогу её сбрасывает)
  A.read('hub-optimizer'); A.list = null; await A.open(); assert.match(el('agentsWrap').innerHTML, /agentFrame/);
  // каталог не загрузился — понятное сообщение
  ctx.api = async () => { throw new Error('HTTP 403'); };
  await A.reload(); assert.match(el('agentsWrap').innerHTML, /не загрузился/);
})().catch(e => { console.error(e); process.exitCode = 1; });
""".replace("CATALOG", json.dumps(cat, ensure_ascii=False))
    r = subprocess.run([shutil.which("node"), "-e", script], cwd=ROOT, capture_output=True, text=True, encoding="utf-8", timeout=15)
    assert r.returncode == 0, r.stderr


@pytest.mark.skipif(not shutil.which("node"), reason="Node required for frontend regression")
def test_optimizer_panel_renders_agent_report():
    data = agent_systems.call("hub-optimizer", "plan", {"task_class": "redteam"}, ctx())
    sim = agent_systems.call("hub-optimizer", "simulate", {"task_class": "chat", "overrides": {"desktop": {"llm_online": True}}}, ctx())
    script = r"""
const fs = require('node:fs'), vm = require('node:vm'), assert = require('node:assert/strict');
const ctx = vm.createContext({});
vm.runInContext(fs.readFileSync('web/agents/hub-optimizer/app.js', 'utf8'), ctx);
const V = ctx.HubOptView, D = DATA, S = SIM;
const st = { taskClass: 'redteam', history: { desktop: [10, 40, 60.9], laptop: [0, 0, 0] }, sandbox: null };
const html = V.page(D, st);
assert.match(html, /Ноутбук RTX 3070/);
assert.ok(!html.includes('<img src=x'), 'имя узла не экранировано');
assert.match(html, /&lt;img src=x onerror=alert\(1\)&gt;/);
assert.match(html, /data-tc="redteam"/); assert.match(html, /class="active" data-tc="redteam"/);
assert.match(html, /не исполняются/); assert.match(html, /перезапустить LLM-сервер/);
assert.match(html, /<polyline/); assert.match(html, /data-act="simulate"/);
assert.match(html, /с работающей LLM/);
const simHtml = V.page(S, { taskClass: 'chat', history: {}, sandbox: { desktop: { llm_online: true } } });
assert.match(simHtml, /Вернуться к живым данным/); assert.match(simHtml, /В песочнице тренды не считаются/);
assert.match(simHtml, /data-f="llm_online" data-k="desktop" checked/);
})();
""".replace("DATA", json.dumps(data, ensure_ascii=False)).replace("SIM", json.dumps(sim, ensure_ascii=False))
    script = script.replace("})();\n", "\n")
    r = subprocess.run([shutil.which("node"), "-e", script], cwd=ROOT, capture_output=True, text=True, encoding="utf-8", timeout=15)
    assert r.returncode == 0, r.stderr


def test_shell_wires_the_tab():
    html = (WEB / "index.html").read_text(encoding="utf-8")
    assert 'data-tab="agents"' in html and 'id="view-agents"' in html and 'id="agentsWrap"' in html
    assert '/agentsys.js?v=' in html and '/agentsys.css?v=' in html
    sw = (WEB / "sw.js").read_text(encoding="utf-8")
    assert '"/agentsys.js"' in sw and '"/agentsys.css"' in sw
    app = (WEB / "app.js").read_bytes()
    assert b"agents: () => AgentSys.open()" in app and b"AgentSys.leave()" in app
