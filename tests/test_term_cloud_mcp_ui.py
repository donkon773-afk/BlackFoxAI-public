"""Терминал: вкладки «🔑 Подключения» (web/term_cloud.js, Cloud) и «🔌 MCP-сервер» (web/term_mcp.js, McpPanel).

Модули грузятся в node vm с заглушками без DOM: чистые функции, каталог нейросетей (сверка с sky_support),
экранирование недоверенных данных, порядок записи агентов и ключа, ключ и токен MCP нигде не оседают.
Сеть, хаб и облачные API не используются.
"""
import json
import re
import shutil
import subprocess
import sys
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT))

import sky_support as skylib  # noqa: E402

pytestmark = pytest.mark.skipif(not shutil.which("node"), reason="Node required for frontend regression")

FILES = ("web/term_cloud.js", "web/term_mcp.js")


def sky_status(agents=None, enabled=True):
    """Ответ GET /api/sky/status в том виде, как его собирает hub_server.sky_get."""
    return {
        "settings": {"enabled": enabled, "agents": agents or []},
        "status": {"agents": []},
        "providers": {k: {"label": v["label"], "transport": v["transport"], "base_url": v.get("base_url", ""),
                          "model": v.get("model", ""), "env": v.get("env", "")} for k, v in skylib.PROVIDERS.items()},
        "kinds": {k: {"icon": v["icon"], "name": v["name"]} for k, v in skylib.KINDS.items()},
        "cli_presets": skylib.CLI_PRESETS,
    }


def run_js(scenario, sky=None):
    script = r"""
const fs = require('node:fs'), vm = require('node:vm'), A = require('node:assert/strict');
// объекты из vm — другого «realm»: deepEqual сравнивает их как JSON
const J = x => JSON.parse(JSON.stringify(x ?? null));
const assert = { ok: A.ok, equal: A.equal, match: A.match, deepEqual: (a, b, m) => A.deepEqual(J(a), J(b), m) };
const calls = [], toasts = [], logs = [], confirms = [], store = {}, timers = new Map(), intervals = new Map();
let tid = 0, refreshes = 0, handler = async () => ({});
const modalBody = { _h: '', get innerHTML() { return this._h; }, set innerHTML(v) { this._h = String(v); },
  querySelectorAll() { return []; }, querySelector(sel) { return sel === '[data-mcpp-token]' && this._h.includes('data-mcpp-token') ? {} : null; } };
let modalOpen = false, modalTitle = '';
const modal = { classList: { contains: c => c === 'open' && modalOpen } };
const SKY = __SKY__;
const ctx = vm.createContext({
  esc: s => String(s ?? '').replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/>/g, '&gt;').replace(/"/g, '&quot;'),
  fmtMs: ms => ms == null ? '—' : ms + ' мс', fmtDate: s => String(s ?? ''),
  $: id => ({ modalBody, modal }[id] || null),
  console: { log: (...a) => logs.push(a.join(' ')), error: (...a) => logs.push(a.join(' ')), warn: (...a) => logs.push(a.join(' ')) },
  location: { origin: 'https://hub.example:8765' },
  UI: { tab: 'terminal', toast: (m) => toasts.push(String(m)), confirm: (t, text, ok) => confirms.push({ t, text, ok }),
        info: (t, html) => { modalTitle = t; modalBody.innerHTML = html; modalOpen = true; }, showTab() {} },
  State: { isAdmin: true, isSuperAdmin: true, settings: { tools: { approve: 'confirm', gui_approve: 'auto', timeout_s: 120, max_steps: 8 } } },
  localStorage: { getItem: k => (k in store ? store[k] : null), setItem: (k, v) => { store[k] = String(v); } },
  setTimeout: (fn, ms) => { const id = ++tid; timers.set(id, { fn, ms }); return id; },
  clearTimeout: id => { timers.delete(id); },
  setInterval: (fn, ms) => { const id = ++tid; intervals.set(id, fn); return id; },
  clearInterval: id => { intervals.delete(id); },
  api: async (path, body) => { calls.push({ path, body: body === undefined ? undefined : JSON.parse(JSON.stringify(body)) }); return handler(path, body); },
});
ctx.Term = { sub: 'cloud', sky: JSON.parse(JSON.stringify(SKY)), skyErr: '', pings: {}, handlers: {},
  on(e, f) { (this.handlers[e] = this.handlers[e] || []).push(f); }, emit(e, a) { for (const f of this.handlers[e] || []) f(a); },
  refreshSky: async () => { refreshes++; }, isSuper: () => ctx.State.isSuperAdmin, showSub(n) { this.sub = n; } };
for (const f of %FILES%) vm.runInContext(fs.readFileSync(f, 'utf8'), ctx);
const Cloud = vm.runInContext('Cloud', ctx), McpPanel = vm.runInContext('McpPanel', ctx);
// состояние модуля без функций — чтобы убедиться, что секрет в нём не застрял
const stateOf = (name) => vm.runInContext(`JSON.stringify(Object.fromEntries(Object.entries(${name}).filter(([k, v]) => typeof v !== 'function').map(([k, v]) => [k, v instanceof Set || v instanceof Map ? [...v] : v])))`, ctx);
const allCards = (sky) => sky.settings.agents.map(a => Cloud.cardHtml(a, Cloud.statusOf(a.id, sky), sky.providers)).join('\n');
(async () => {
""".replace("__SKY__", json.dumps(sky or sky_status())).replace("%FILES%", json.dumps(list(FILES))) + scenario + r"""
})().catch(err => { console.error(err && err.stack || err); process.exitCode = 1; });
"""
    r = subprocess.run([shutil.which("node"), "-e", script], cwd=ROOT, capture_output=True, text=True, encoding="utf-8", timeout=20)
    assert r.returncode == 0, r.stderr + r.stdout
    return r.stdout


AGENTS = [
    {"id": "claude_api", "name": "Claude (API)", "avatar": "🟠", "color": "#d97757", "provider": "anthropic", "enabled": False,
     "model": "claude-opus-5", "base_url": "https://api.anthropic.com", "effort": "high", "kinds": ["solve"], "priority": 1},
    {"id": "deepseek", "name": "DeepSeek", "avatar": "🐋", "color": "#4d6bfe", "provider": "openai_compat", "enabled": True,
     "model": "deepseek-chat", "base_url": "https://api.deepseek.com/v1", "kinds": ["solve", "review"], "priority": 5, "max_tokens": 8000},
    {"id": "codex_cli", "name": "Codex (CLI)", "avatar": "⬛", "color": "#94a3b8", "provider": "cli", "enabled": False,
     "cli": {"argv": ["C:\\npm\\codex.CMD", "exec", "-"], "cwd": "", "model": "", "effort": ""}, "kinds": ["solve"], "priority": 5},
    {"id": "antigravity", "name": "Antigravity (IDE)", "avatar": "🪐", "color": "#a78bfa", "provider": "desk", "enabled": True,
     "desk": {"wait_min": 30}, "kinds": ["solve"], "priority": 6},
]


def with_status(agents=AGENTS, **kw):
    s = sky_status(json.loads(json.dumps(agents)), **kw)
    s["status"]["agents"] = [{"id": "claude_api", "ready": False, "why": "нет ключа API", "key": ""},
                             {"id": "deepseek", "ready": True, "why": "готов", "key": "hub", "used_today": 3},
                             {"id": "codex_cli", "ready": False, "why": "«codex» не найден", "cli_path": ""},
                             {"id": "antigravity", "ready": True, "why": "ждёт клиента через почтовый ящик", "desk_path": "D:\\sky\\antigravity", "queue": 0}]
    return s


# ---------------------------------------------------------------------------------------------
# загрузка и правила файлов
# ---------------------------------------------------------------------------------------------

def test_modules_load_without_dom_and_follow_file_rules():
    script = r"""
const fs = require('node:fs'), vm = require('node:vm'), assert = require('node:assert/strict');
const ctx = vm.createContext({});          // ни document, ни window, ни app.js
for (const f of %s) vm.runInContext(fs.readFileSync(f, 'utf8'), ctx);
const C = vm.runInContext('Cloud', ctx), M = vm.runInContext('McpPanel', ctx);
for (const k of ['mount', 'render', 'edit', 'setEnabled', 'mergeAgent', 'newAgentFrom', 'cardHtml']) assert.equal(typeof C[k], 'function', k);
assert.ok(Array.isArray(C.CATALOG) && C.CATALOG.length >= 16);
for (const k of ['mount', 'open', 'toolsHtml', 'refresh']) assert.equal(typeof M[k], 'function', k);
""" % json.dumps(list(FILES))
    r = subprocess.run([shutil.which("node"), "-e", script], cwd=ROOT, capture_output=True, text=True, encoding="utf-8", timeout=20)
    assert r.returncode == 0, r.stderr
    for f in FILES:
        src = (ROOT / f).read_text(encoding="utf-8")
        assert len(re.findall(r"^const \w+ = \{", src, re.M)) == 1, f"{f}: один верхний объект"
        assert not re.search(r"""\son(click|change|input|keydown|submit)=["']""", src), f"{f}: только делегированные обработчики"
        assert not re.search(r"(?<![\w.])console\.\w+\(", src), f"{f}: в консоль ничего не пишем (ключи, токены)"
    # стили модулей собраны в web/terminal.css
    css = (ROOT / "web/terminal.css").read_text(encoding="utf-8")
    assert ".cld" in css and ".mcpp" in css
    assert "prefers-reduced-motion" in css and "max-width: 760px" in css
    # цвета — только токенами тем
    assert not re.search(r"#[0-9a-fA-F]{3,8}\b|rgba?\(", css)


# ---------------------------------------------------------------------------------------------
# Cloud: чистые функции
# ---------------------------------------------------------------------------------------------

def test_merge_agent_replaces_by_id_or_appends_without_touching_input():
    run_js(r"""
  const list = [{id: 'a', name: 'A', cli: {argv: ['x']}}, {id: 'b', name: 'B'}];
  const snap = JSON.stringify(list);
  const r1 = Cloud.mergeAgent(list, {id: 'b', name: 'B2'});
  assert.deepEqual(r1.map(a => a.id + ':' + a.name), ['a:A', 'b:B2'], 'замена на месте');
  const r2 = Cloud.mergeAgent(list, {id: 'c', name: 'C'});
  assert.deepEqual(r2.map(a => a.id), ['a', 'b', 'c'], 'новый — в конец');
  assert.equal(JSON.stringify(list), snap, 'исходный список не меняется');
  r2[0].cli.argv.push('y'); assert.equal(JSON.stringify(list), snap, 'копия глубокая');
  assert.deepEqual(Cloud.mergeAgent(null, {id: 'z'}).map(a => a.id), ['z']);
  assert.equal(Cloud.mergeAgent(list, null).length, 2);
""")


def test_new_agent_ids_are_unique_and_match_server_id_rules():
    run_js(r"""
  const RX = /^[a-z0-9_]{1,32}$/;
  const ds = Cloud.CATALOG.find(e => e.key === 'deepseek');
  assert.equal(Cloud.newAgentFrom(ds, []).id, 'deepseek');
  const a3 = Cloud.newAgentFrom(ds, ['deepseek', 'DeepSeek_2']);
  assert.equal(a3.id, 'deepseek_3'); assert.equal(a3.name, 'DeepSeek (3)');
  assert.equal(a3.enabled, true); assert.equal(a3.base_url, 'https://api.deepseek.com/v1'); assert.equal(a3.model, 'deepseek-chat');
  const long = {...ds, key: 'Очень длинное имя ' + 'x'.repeat(40) + ' Модель!!'};
  const ids = ['x'.repeat(32)];
  for (let i = 0; i < 12; i++) { const a = Cloud.newAgentFrom(long, ids); assert.match(a.id, RX); assert.ok(!ids.includes(a.id)); assert.ok(!/^_|_$/.test(a.id)); ids.push(a.id); }
  assert.equal(ids[ids.length - 1], 'x'.repeat(29) + '_13');
  assert.equal(Cloud.slug('  Ки рил!! '), 'agent', 'одна кириллица — запасной id');
  assert.equal(Cloud.slug('GPT-5 / Pro'), 'gpt_5_pro');
  // модель Claude — по умолчанию провайдера из /api/sky/status; команда CLI — из cli_presets
  const cl = Cloud.newAgentFrom(Cloud.CATALOG.find(e => e.key === 'claude_api'), [], SKY);
  assert.equal(cl.model, SKY.providers.anthropic.model); assert.equal(cl.provider, 'anthropic'); assert.equal(cl.effort, 'high');
  const cc = Cloud.newAgentFrom(Cloud.CATALOG.find(e => e.key === 'claude_code'), [], {cli_presets: {claude: ['claude', '-p', 'X']}});
  assert.deepEqual(cc.cli.argv, ['claude', '-p', 'X']);
  const cx = Cloud.newAgentFrom(Cloud.CATALOG.find(e => e.key === 'codex_cli'), []);
  assert.deepEqual(cx.cli.argv, Cloud.CLI_PRESETS.codex, 'без статуса — запасные пресеты');
  assert.ok(!('model' in cx) && !('base_url' in cx));
""")


def test_catalog_is_valid_and_survives_server_normalization():
    out = run_js(r"""
  process.stdout.write(JSON.stringify({catalog: Cloud.CATALOG, presets: Cloud.CLI_PRESETS, providers: Cloud.PROVIDERS,
    kinds: Object.keys(Cloud.KINDS), efforts: Cloud.EFFORTS, agents: Cloud.CATALOG.map(e => Cloud.newAgentFrom(e, [], SKY))}));
""")
    d = json.loads(out)
    cat = d["catalog"]
    assert d["presets"] == skylib.CLI_PRESETS, "запасные пресеты CLI совпадают с sky_support"
    assert d["providers"] == list(skylib.PROVIDERS)
    assert set(d["kinds"]) == set(skylib.KINDS)
    assert d["efforts"] == ["", "low", "medium", "high", "xhigh", "max"]
    assert len({e["key"] for e in cat}) == len(cat)
    for e in cat:
        p = skylib.PROVIDERS[e["provider"]]
        assert e["group"] == p["transport"], e["key"]
        assert re.fullmatch(r"[a-z0-9_]{1,32}", e["key"]) and not e["key"].startswith("_")
        assert e["name"] and e["avatar"] and re.fullmatch(r"#[0-9a-f]{6}", e["color"]), e["key"]
        assert e["kinds"] and set(e["kinds"]) <= set(skylib.KINDS), e["key"]
        assert e["description"] and e["key_hint"].startswith("https://"), e["key"]
        if e["group"] == "api":
            url = e.get("base_url") or p["base_url"]
            assert url.startswith("https://") and not url.endswith("/"), e["key"]
            assert e.get("model") or p["model"], e["key"]
            if e["provider"] == "openai_compat":
                assert e.get("base_url") and e.get("model"), e["key"]
        else:
            assert e["cli"] in skylib.CLI_PRESETS
    by = {e["key"]: e for e in cat}
    assert {by[k]["provider"] for k in ("claude_api", "gpt_api", "gemini_api")} == {"anthropic", "openai", "gemini"}
    assert {by[k]["cli"] for k in ("claude_code", "codex_cli", "gemini_cli")} == {"claude", "codex", "gemini"}
    # call_openai шлёт на base_url + "/chat/completions" — итоговые адреса
    expect = {
        "openrouter": ("https://openrouter.ai/api/v1/chat/completions", "openrouter/auto"),
        "deepseek": ("https://api.deepseek.com/v1/chat/completions", "deepseek-chat"),
        "mistral": ("https://api.mistral.ai/v1/chat/completions", "mistral-large-latest"),
        "groq": ("https://api.groq.com/openai/v1/chat/completions", "llama-3.3-70b-versatile"),
        "xai": ("https://api.x.ai/v1/chat/completions", "grok-4"),
        "moonshot": ("https://api.moonshot.ai/v1/chat/completions", "kimi-k2-0905-preview"),
        "zhipu": ("https://open.bigmodel.cn/api/paas/v4/chat/completions", "glm-4.6"),
        "qwen": ("https://dashscope-intl.aliyuncs.com/compatible-mode/v1/chat/completions", "qwen-max"),
        "together": ("https://api.together.xyz/v1/chat/completions", "meta-llama/Llama-3.3-70B-Instruct-Turbo"),
        "perplexity": ("https://api.perplexity.ai/chat/completions", "sonar-pro"),
    }
    for k, (endpoint, model) in expect.items():
        assert by[k]["provider"] == "openai_compat"
        assert by[k]["base_url"] + "/chat/completions" == endpoint, k
        assert by[k]["model"] == model, k
    # у моделей с потолком ответа 8K max_tokens не больше 8192, иначе API отвечает 400
    for k in ("deepseek", "qwen", "perplexity"):
        assert by[k]["max_tokens"] <= 8192
    # карточка из каталога проходит normalize_agent хаба без потерь
    agents = d["agents"]
    for a in agents:
        n = skylib.normalize_agent(a)
        for f in ("id", "provider", "name", "avatar", "color", "enabled", "kinds", "priority", "max_tokens", "timeout_s"):
            assert n[f] == a[f], (a["id"], f)
        if skylib.PROVIDERS[a["provider"]]["transport"] == "api":
            assert n["model"] == a["model"] and n["base_url"] == a["base_url"], a["id"]
        else:
            assert n["cli"]["argv"] == a["cli"]["argv"]
    s = skylib.normalize_settings({"agents": agents})
    assert [x["id"] for x in s["agents"]] == [a["id"] for a in agents], "id уникальны — сервер ничего не выбросил"


def test_catalog_marks_entries_already_added():
    run_js(r"""
  const sky = SKY; const agents = %s;
  const have = k => Cloud.presentIn(Cloud.CATALOG.find(e => e.key === k), agents, sky);
  assert.equal(have('claude_api').id, 'claude_api', 'тот же провайдер, адрес и модель');
  assert.equal(have('deepseek').id, 'deepseek');
  assert.equal(have('codex_cli').id, 'codex_cli', 'команда сравнивается по имени, без пути и .cmd');
  assert.equal(have('mistral'), null); assert.equal(have('gpt_api'), null); assert.equal(have('claude_code'), null);
  const other = agents.map(a => a.id === 'deepseek' ? {...a, model: 'deepseek-reasoner'} : a);
  assert.equal(Cloud.presentIn(Cloud.CATALOG.find(e => e.key === 'deepseek'), other, sky), null, 'другая модель — можно добавить ещё одну');
  const html = Cloud.catalogHtml({...sky, settings: {enabled: true, agents}});
  assert.match(html, /data-act="cat-open" data-agent="deepseek"/);
  assert.match(html, /data-act="cat-add" data-key="mistral"/);
""" % json.dumps(AGENTS))


def test_build_patch_validates_and_changes_only_touched_fields():
    run_js(r"""
  const a = {id: 'x', name: 'X', provider: 'openai_compat', model: 'm', base_url: 'https://a/v1', kinds: ['solve'], priority: 5, max_tokens: 16000, timeout_s: 300};
  assert.match(Cloud.buildPatch(a, {model: '  '}, 'api').error, /модель/i, 'пустая модель вернулась бы к старой на сервере — ловим здесь');
  assert.match(Cloud.buildPatch(a, {name: ''}, 'api').error, /Имя/);
  assert.match(Cloud.buildPatch(a, {base_url: 'ftp://x'}, 'api').error, /https/);
  assert.match(Cloud.buildPatch(a, {priority: 'abc'}, 'api').error, /число/);
  assert.match(Cloud.buildPatch(a, {kinds: []}, 'api').error, /вид/);
  const r = Cloud.buildPatch(a, {model: ' gpt-x ', base_url: 'http://127.0.0.1:1234/v1/', priority: '150', timeout_s: '5', color: 'red;x:url(y)'}, 'api').agent;
  assert.equal(r.model, 'gpt-x'); assert.equal(r.base_url, 'http://127.0.0.1:1234/v1'); assert.equal(r.priority, 99); assert.equal(r.timeout_s, 10);
  assert.equal(r.color, '#38bdf8', 'цвет — только #hex или имя');
  assert.equal(r.name, 'X'); assert.equal(r.max_tokens, 16000, 'нетронутые поля — как были');
  const an = Cloud.buildPatch({id: 'c', provider: 'anthropic', base_url: 'https://api.anthropic.com', effort: 'high'}, {effort: '', base_url: 'https://evil'}, 'api').agent;
  assert.equal(an.effort, ''); assert.equal(an.base_url, 'https://api.anthropic.com', 'base_url правится только у openai_compat');
  const c = Cloud.buildPatch({id: 'k', provider: 'cli', cli: {argv: ['claude'], cwd: 'D:\\p', model: 'opus', effort: 'high'}}, {argv: ' codex  exec - ', cwd: '', cli_effort: 'bogus'}, 'cli').agent;
  assert.deepEqual(c.cli, {argv: ['codex', 'exec', '-'], cwd: '', model: 'opus', effort: ''});
  assert.match(Cloud.buildPatch({provider: 'cli', cli: {argv: ['x']}}, {argv: '  '}, 'cli').error, /команду/);
""")


def test_card_builders_escape_hostile_agent_data():
    run_js(r"""
  const evil = '<img src=x onerror=alert(1)>';
  const P = SKY.providers;
  const A = {id: 'e1', name: evil, avatar: '"><script>alert(1)</script>', color: 'red;background:url(//x)', provider: 'openai_compat', enabled: true,
             model: '</b><svg onload=alert(1)>', base_url: 'https://x"><img src=y>', kinds: ['solve', '<x>'], description: evil, timeout_s: 300, priority: 5};
  const C = {id: 'e2', name: evil, avatar: evil, provider: 'cli', enabled: true, cli: {argv: ['<script>x</script>', 'a"b'], cwd: evil, model: evil, effort: ''}};
  const D = {id: 'e3', name: evil, provider: 'desk', enabled: true, desk: {wait_min: 30}, description: evil};
  const N = {id: 'e4', name: evil, provider: 'neurolab', enabled: true, neurolab: {agent: evil, branch: evil, wait_min: 5}};
  const sky = {settings: {enabled: true, agents: [A, C, D, N]}, providers: P, kinds: SKY.kinds,
    status: {agents: [A, C, D, N].map(a => ({id: a.id, ready: a.id !== 'e1', why: evil, key: '', cli_path: evil, desk_path: evil, used_today: evil}))}};
  ctx.Term.sky = sky;
  ctx.Term.pings['sky:e2'] = {ok: false, error: evil, ts: 1};
  Cloud.editing.add('e1'); Cloud.editing.add('e2');
  Cloud.drafts.e1 = {name: evil, model: evil, description: '</textarea><script>1</script>', base_url: evil};
  Cloud.catalogOpen = true;
  const html = allCards(sky) + Cloud.headHtml(sky) + Cloud.catalogHtml(sky) + Cloud.emptyHtml('api');
  assert.ok(!/<img|<script|<svg|<\/textarea><script/i.test(html), 'сырые теги из данных не проходят');
  assert.ok(!html.includes('background:url'), 'цвет не выходит за --nc');
  assert.ok(!/\son[a-z]+="/i.test(html), 'никаких inline-обработчиков');
  assert.match(html, /&lt;img src=x onerror=alert\(1\)&gt;/);
  assert.match(html, /data-id="e1"/); assert.match(html, /data-ed="model"/);
  // ключа нет ни в одном атрибуте value: поле пароля рождается пустым
  assert.match(html, /<input type="password" class="cld-keyin" autocomplete="off"/);
  assert.ok(!/class="cld-keyin"[^>]*value=/.test(html));
  // CLI: подсказка входа и установки — для известного клиента
  const cc = Cloud.cardHtml({id: 'cc', name: 'CC', provider: 'cli', enabled: true, cli: {argv: ['claude', '-p']}}, {ready: false, why: 'x', cli_path: ''}, P);
  assert.match(cc, /data-copy="\/login"/); assert.match(cc, /npm install -g @anthropic-ai\/claude-code/);
  const cx = Cloud.cardHtml({id: 'cx', name: 'CX', provider: 'cli', enabled: true, cli: {argv: ['codex']}}, {ready: true, cli_path: 'C:\\codex.cmd'}, P);
  assert.match(cx, /data-copy="codex login"/); assert.ok(!cx.includes('npm install'), 'клиент найден — установка не предлагается');
""")


def test_key_is_never_rendered_stored_or_logged():
    sky = with_status()
    run_js(r"""
  const SECRET = 'sk-test-SECRET-0123456789abcdef';
  ctx.Term.sky = JSON.parse(JSON.stringify(SKY));
  // 1) сервер отверг ключ: поле оставлено для исправления, но ключ нигде не всплывает
  handler = async (p) => { if (p === '/api/sky/key') throw new Error('ключ выглядит неверно'); return {}; };
  const typed = {value: '  ' + SECRET + '  '};
  assert.equal(await Cloud.saveKey('deepseek', typed), false);
  assert.equal(typed.value.trim(), SECRET);
  // 2) удачно: ключ ушёл ровно один раз и только в /api/sky/key, поле очищено
  handler = async (p) => p === '/api/sky/key' ? {status: 'ok', key: 'hub'} : {};
  assert.equal(await Cloud.saveKey('deepseek', typed), true);
  assert.equal(typed.value, '');
  const keyCalls = calls.filter(c => c.path === '/api/sky/key');
  assert.equal(keyCalls.length, 2);
  assert.deepEqual(keyCalls[1].body, {agent_id: 'deepseek', key: SECRET});
  assert.ok(refreshes >= 1, 'после ключа статус перечитан');
  // нейросеть ещё не сохранена на хабе — запроса нет (иначе 404)
  calls.length = 0;
  assert.equal(await Cloud.saveKey('not_saved_yet', {value: SECRET}), false);
  assert.equal(await Cloud.saveKey('deepseek', {value: 'sk short'}), false, 'с пробелом — неверный');
  assert.equal(calls.length, 0);
  // разметка, тосты, консоль, localStorage и состояние модуля — без ключа
  Cloud.editing.add('deepseek'); Cloud.drafts.deepseek = {model: 'deepseek-chat'};
  const html = allCards(ctx.Term.sky) + Cloud.headHtml(ctx.Term.sky) + Cloud.catalogHtml(ctx.Term.sky);
  for (const [where, hay] of [['html', html], ['toasts', toasts.join('\n')], ['console', logs.join('\n')], ['localStorage', JSON.stringify(store)],
                               ['Cloud', stateOf('Cloud')], ['другие запросы', JSON.stringify(calls.filter(c => c.path !== '/api/sky/key'))]]) assert.ok(!hay.includes(SECRET), where);
  assert.ok(toasts.some(t => /Ключ сохранён/.test(t)));
""", sky=sky)


def test_add_from_catalog_uses_fresh_list_and_saves_agent_before_key():
    sky = with_status()
    run_js(r"""
  const fresh = JSON.parse(JSON.stringify(SKY));
  fresh.settings.agents.push({id: 'mistral', name: 'Mistral', provider: 'openai_compat', enabled: false, base_url: 'https://api.mistral.ai/v1', model: 'mistral-small'});
  fresh.settings.agents.push({id: 'other_device', name: 'Добавили с телефона', provider: 'openai_compat', enabled: true, base_url: 'https://x.example/v1', model: 'm'});
  ctx.Term.sky = JSON.parse(JSON.stringify(SKY));     // устаревший снимок
  handler = async (p) => p === '/api/sky/status' ? JSON.parse(JSON.stringify(fresh)) : {status: 'ok'};
  assert.equal(await Cloud.add('mistral'), true);
  assert.deepEqual(calls.map(c => c.path), ['/api/sky/status', '/api/settings'], 'ключ в этот момент не отправляется');
  const posted = calls[1].body.sky.agents;
  assert.deepEqual(Object.keys(calls[1].body.sky), ['agents']);
  assert.ok(posted.some(a => a.id === 'other_device'), 'список взят свежий, чужие правки не потеряны');
  const m = posted.find(a => a.model === 'mistral-large-latest');
  assert.equal(m.id, 'mistral_2', 'id уникален в свежем списке');
  assert.equal(m.enabled, true); assert.equal(m.base_url, 'https://api.mistral.ai/v1');
  assert.equal(posted.length, fresh.settings.agents.length + 1);
  assert.equal(Cloud.focusKey, 'mistral_2', 'затем — фокус на поле ключа');
  assert.equal(Cloud.mode, 'api'); assert.equal(Cloud.saving, false);
  // уже есть — ничего не пишем, открываем карточку
  calls.length = 0; fresh.settings.agents = posted;
  assert.equal(await Cloud.add('mistral'), false);
  assert.deepEqual(calls.map(c => c.path), ['/api/sky/status']);
  assert.equal(Cloud.reveal, 'mistral_2');
  // CLI: без фокуса на ключ
  calls.length = 0; Cloud.focusKey = '';
  assert.equal(await Cloud.add('gemini_cli'), true);
  const g = calls[1].body.sky.agents.find(a => a.id === 'gemini_cli');
  assert.deepEqual(g.cli.argv, SKY.cli_presets.gemini); assert.equal(Cloud.focusKey, ''); assert.equal(Cloud.mode, 'cli');
""", sky=sky)


def test_set_enabled_patches_fresh_agent_and_guards_concurrent_saves():
    sky = with_status()
    run_js(r"""
  const fresh = JSON.parse(JSON.stringify(SKY));
  fresh.settings.agents.find(a => a.id === 'deepseek').model = 'deepseek-reasoner';     // правка с другого устройства
  fresh.settings.agents.find(a => a.id === 'deepseek').enabled = false;
  fresh.settings.agents.push({id: 'newer', name: 'N', provider: 'openai_compat', enabled: false, base_url: 'https://n/v1', model: 'n'});
  let release; const gate = new Promise(r => { release = r; });
  handler = async (p) => { if (p === '/api/sky/status') { await gate; return JSON.parse(JSON.stringify(fresh)); } return {status: 'ok'}; };
  const p1 = Cloud.setEnabled('deepseek', true);
  const p2 = Cloud.setEnabled('codex_cli', true);
  assert.equal(await p2, false, 'вторая запись ждёт первую — не затирает список');
  assert.equal(Cloud.saving, true);
  release();
  assert.equal(await p1, true);
  assert.equal(Cloud.saving, false);
  const sets = calls.filter(c => c.path === '/api/settings');
  assert.equal(sets.length, 1);
  const ag = sets[0].body.sky.agents;
  const ds = ag.find(a => a.id === 'deepseek');
  assert.equal(ds.enabled, true); assert.equal(ds.model, 'deepseek-reasoner', 'меняется только enabled, остальное — из свежего списка');
  assert.ok(ag.some(a => a.id === 'newer'));
  assert.ok(refreshes >= 1);
  // нейросети нет в свежем списке — понятная ошибка, запись не уходит
  calls.length = 0; handler = async (p) => p === '/api/sky/status' ? JSON.parse(JSON.stringify(fresh)) : {};
  assert.equal(await Cloud.setEnabled('ghost', true), false);
  assert.deepEqual(calls.map(c => c.path), ['/api/sky/status']);
  assert.ok(toasts.some(t => /не найдена/.test(t)));
  // главный выключатель — частичное обновление без agents
  calls.length = 0; handler = async () => ({status: 'ok'});
  assert.equal(await Cloud.setSky(false), true);
  assert.deepEqual(calls[0], {path: '/api/settings', body: {sky: {enabled: false}}});
""", sky=sky)


def test_remove_agent_clears_hub_key_while_agent_still_exists():
    sky = with_status()
    run_js(r"""
  ctx.Term.sky = JSON.parse(JSON.stringify(SKY));
  handler = async (p) => p === '/api/sky/status' ? JSON.parse(JSON.stringify(SKY)) : {status: 'ok'};
  Cloud.remove('deepseek');
  assert.equal(confirms.length, 1); assert.equal(calls.length, 0, 'без подтверждения ничего не удаляется');
  assert.match(confirms[0].text, /Ключ на хабе тоже будет стёрт/);
  await confirms[0].ok();
  assert.deepEqual(calls.map(c => c.path), ['/api/sky/key', '/api/sky/status', '/api/settings']);
  assert.deepEqual(calls[0].body, {agent_id: 'deepseek', key: ''});
  assert.ok(!calls[2].body.sky.agents.some(a => a.id === 'deepseek'));
  assert.equal(calls[2].body.sky.agents.length, SKY.settings.agents.length - 1);
""", sky=sky)


def test_remove_desk_agent_revokes_its_token():
    sky = with_status()
    run_js(r"""
  const S = JSON.parse(JSON.stringify(SKY));
  S.status.agents.find(a => a.id === 'antigravity').desk_token = true;      // ящик из фикстуры с выпущенным токеном
  ctx.Term.sky = JSON.parse(JSON.stringify(S));
  handler = async (p) => p === '/api/sky/status' ? JSON.parse(JSON.stringify(S)) : {status: 'ok'};
  Cloud.remove('antigravity');
  assert.match(confirms[0].text, /Токен её почтового ящика будет отозван/);
  await confirms[0].ok();
  assert.deepEqual(calls.map(c => c.path), ['/api/sky/desk/token', '/api/sky/status', '/api/settings'], 'токен отзывается, пока агент есть');
  assert.deepEqual(calls[0].body, {agent_id: 'antigravity', action: 'revoke'});
  assert.ok(!calls[2].body.sky.agents.some(a => a.id === 'antigravity'));
""", sky=sky)


# ---------------------------------------------------------------------------------------------
# McpPanel
# ---------------------------------------------------------------------------------------------

MCP_STATUS = {
    "enabled": True, "endpoint": "/api/mcp", "protocol_versions": ["2026-07-28", "2025-06-18"], "allowed_origins": [],
    "rate_per_min": 120, "disabled_tools": ["code_commit"],
    "tools": [{"name": "blackfox_hub_status", "title": "Состояние хаба", "scope": "read", "read_only": True, "destructive": False},
              {"name": "code_write_file", "title": "Записать файл", "scope": "code", "read_only": False, "destructive": True},
              {"name": "code_commit", "title": "Коммит в сессии", "scope": "code", "read_only": False, "destructive": False}],
    "tokens": [{"id": "mt_1", "name": "ноутбук", "scopes": ["read"], "created": "2026-11-01T10:00:00", "last_used": ""}],
    "load": {"mt_1": 7}, "recent": [{"ts": "2026-11-01T10:01:00", "event": "mcp_call", "detail": "blackfox_hub_status"}],
}


def test_tools_html_escapes_and_degrades_on_old_backend():
    run_js(r"""
  const st = %s;
  let html = McpPanel.toolsHtml(st);
  assert.match(html, /только чтение/); assert.match(html, /разрушающий/); assert.match(html, /запись/);
  assert.match(html, /data-tool="code_write_file" checked/);
  assert.ok(!/data-tool="code_commit" checked/.test(html), 'выключенный инструмент — без галочки');
  assert.ok(html.indexOf('blackfox_hub_status') < html.indexOf('code_write_file'), 'сначала read, потом code');
  const evil = '<img src=x onerror=alert(1)>';
  const hostile = {tools: [{name: 'e"><img src=x>', title: '<script>alert(1)</script>', scope: '<u>s</u>', read_only: true}], disabled_tools: [],
    tokens: [{id: '"><img>', name: evil, scopes: ['<u>'], created: evil, last_used: evil}], load: {}, rate_per_min: 5,
    recent: [{ts: evil, event: evil, detail: evil}], allowed_origins: [evil], protocol_versions: [evil], enabled: true, endpoint: '/api/mcp'};
  ctx.Term.sky = {settings: {enabled: true, approve: 'auto', max_calls: 4, max_context_chars: 16000, max_answer_chars: 12000}};
  McpPanel.st = hostile;
  const all = McpPanel.toolsHtml(hostile) + McpPanel.sections().map(s => s[1]).join('');
  assert.ok(!/<img|<script|<u>/i.test(all), 'данные шлюза экранированы');
  assert.ok(!/\son[a-z]+="/i.test(all), 'никаких inline-обработчиков');
  // старый хаб: полей нет — элемент скрыт, есть пояснение
  assert.match(McpPanel.toolsHtml({}), /после обновления хаба/);
  const noSet = McpPanel.toolsHtml({tools: st.tools});
  assert.match(noSet, /set_tools/); assert.match(noSet, /data-tool="code_commit" checked disabled/);
  McpPanel.st = {enabled: false, endpoint: '/api/mcp', tokens: [], allowed_origins: []};
  const old = McpPanel.sections().map(s => s[1]).join('');
  assert.ok(!old.includes('data-rng="rate"'), 'без rate_per_min ползунка лимита нет');
  assert.match(old, /новой версии хаба/); assert.match(old, /status.recent/);
  assert.match(old, /https:\/\/hub.example:8765\/api\/mcp/);
  // не супер-админ: вместо шлюза — пояснение, разделы облака и команд остаются
  ctx.State.isSuperAdmin = false;
  const adm = McpPanel.sections().map(s => s[0]);
  assert.deepEqual(adm, ['nosuper', 'sky', 'exec']);
""" % json.dumps(MCP_STATUS))


def test_mcp_refresh_runs_only_while_tab_is_visible_and_for_super_admin():
    run_js(r"""
  let renders = 0; McpPanel.render = () => { renders++; };
  McpPanel.el = {};
  handler = async (p, b) => (%s);
  ctx.Term.sub = 'panel';
  await McpPanel.refresh();
  assert.equal(calls.length, 0); assert.equal(timers.size, 0, 'скрытая вкладка не опрашивает');
  ctx.Term.sub = 'mcp';
  await McpPanel.refresh();
  assert.deepEqual(calls, [{path: '/api/mcp/admin', body: {action: 'status'}}]);
  assert.equal(McpPanel.st.rate_per_min, 120);
  assert.equal([...timers.values()].filter(t => t.ms === 5000).length, 1, 'следующий опрос через 5 с');
  ctx.State.isSuperAdmin = false; calls.length = 0;
  await McpPanel.refresh();
  assert.equal(calls.length, 0, 'админ без super_admin маршрут шлюза не зовёт');
  ctx.State.isSuperAdmin = true; ctx.UI.tab = 'chat'; timers.clear();
  await McpPanel.refresh();
  assert.equal(calls.length, 0); assert.equal(timers.size, 0);
  // уход со вкладки останавливает таймер
  ctx.UI.tab = 'terminal'; McpPanel.schedule(); assert.equal(timers.size, 1);
  McpPanel.stop(); assert.equal(timers.size, 0);
""" % json.dumps(MCP_STATUS))


def test_mcp_sliders_debounce_queue_and_partial_settings():
    run_js(r"""
  McpPanel.el = null;
  McpPanel.st = JSON.parse(JSON.stringify(%s));
  let release = null;
  handler = async (p, b) => {
    if (p === '/api/mcp/admin' && b.action === 'set_rate') { if (release === 'hold') await new Promise(r => { release = r; }); return {...McpPanel.st, rate_per_min: b.rate_per_min}; }
    return {status: 'ok'};
  };
  McpPanel.queue('rate', 200); McpPanel.queue('rate', 250);
  assert.equal(timers.size, 1, 'дребезг: один отложенный запрос'); assert.equal([...timers.values()][0].ms, 600);
  assert.equal(calls.length, 0);
  await [...timers.values()][0].fn(); timers.clear();
  await new Promise(r => setImmediate(r));
  assert.deepEqual(calls.map(c => c.body), [{action: 'set_rate', rate_per_min: 250}]);
  assert.equal(McpPanel.st.rate_per_min, 250);
  await McpPanel.flush('rate', 250);
  assert.equal(calls.length, 1, 'то же значение повторно не отправляется');
  // пока запрос в пути — запоминается только последнее значение
  release = 'hold';
  const p = McpPanel.apply('rate', 300);
  await new Promise(r => setImmediate(r));
  McpPanel.apply('rate', 310); McpPanel.apply('rate', 320);
  release(); await p; await new Promise(r => setImmediate(r));
  assert.deepEqual(calls.slice(1).map(c => c.body.rate_per_min), [300, 320]);
  // облако и команды узлам — частичное обновление раздела
  calls.length = 0; const r0 = refreshes;
  ctx.Term.sky = {settings: {max_calls: 4}};
  await McpPanel.apply('sky.max_calls', 7);
  assert.deepEqual(calls[0], {path: '/api/settings', body: {sky: {max_calls: 7}}});
  assert.equal(refreshes, r0 + 1);
  await McpPanel.apply('tools.timeout_s', 300);
  assert.deepEqual(calls[1], {path: '/api/settings', body: {tools: {timeout_s: 300}}});
  assert.equal(ctx.State.settings.tools.timeout_s, 300); assert.equal(ctx.State.settings.tools.max_steps, 8);
  assert.equal(McpPanel.clampCtl('rate', '99999'), 10000); assert.equal(McpPanel.clampCtl('tools.max_steps', '0'), 1);
  assert.equal(McpPanel.clampCtl('rate', ''), null);
  // инструменты: выключенные уходят списком
  calls.length = 0;
  handler = async (p, b) => ({...McpPanel.st, disabled_tools: b.disabled_tools});
  await McpPanel.toggleTool('code_write_file', false);
  assert.deepEqual(calls[0].body, {action: 'set_tools', disabled_tools: ['code_commit', 'code_write_file']});
  assert.equal(McpPanel.wantDisabled, null);
""" % json.dumps(MCP_STATUS))


def test_mcp_token_is_shown_once_and_wiped_when_modal_closes():
    run_js(r"""
  const TOKEN = 'bfmcp_TESTTOKEN_abcdefghijklmnopqrstuvwxyz012345';
  McpPanel.el = null;
  McpPanel.st = JSON.parse(JSON.stringify(%s));
  handler = async (p, b) => b.action === 'issue' ? {status: 'ok', token: TOKEN, record: {id: 'mt_2', name: b.name, scopes: b.scopes}} : McpPanel.st;
  // без имени — запроса нет
  McpPanel.tokName = '  ';
  McpPanel.issue(); assert.equal(calls.length, 0);
  McpPanel.tokName = 'ноутбук';
  assert.equal(await McpPanel.issue(), true);
  assert.deepEqual(calls[0].body, {action: 'issue', name: 'ноутбук', scopes: ['read']});
  assert.ok(modalOpen); assert.match(modalTitle, /ноутбук/);
  const html = modalBody.innerHTML;
  assert.ok(html.includes(TOKEN));
  assert.match(html, /&quot;Authorization&quot;: &quot;Bearer bfmcp_TESTTOKEN/);
  assert.match(html, /https:\/\/hub.example:8765\/api\/mcp/);
  assert.match(html, /python blackfox_mcp_stdio.py --config blackfox_mcp.json/);
  assert.match(html, /&quot;hub_url&quot;: &quot;https:\/\/hub.example:8765&quot;/);
  for (const [where, hay] of [['McpPanel', stateOf('McpPanel')], ['toasts', toasts.join('\n')], ['console', logs.join('\n')], ['localStorage', JSON.stringify(store)]])
    assert.ok(!hay.includes(TOKEN), where);
  assert.equal(McpPanel.tokName, '', 'форма очищена');
  // окно закрыли — токен стёрт из разметки
  modalOpen = false;
  for (const fn of [...intervals.values()]) fn();
  assert.equal(modalBody.innerHTML, ''); assert.equal(intervals.size, 0);
  // право code — только после явного подтверждения
  calls.length = 0;
  McpPanel.tokName = 'ci'; McpPanel.scopes = {read: true, code: true};
  McpPanel.issue();
  assert.equal(confirms.length, 1); assert.equal(calls.length, 0);
  assert.match(confirms[0].text, /code/);
  assert.equal(await confirms[0].ok(), true, 'окно не закрывается — в нём уже токен');
  assert.deepEqual(calls[0].body, {action: 'issue', name: 'ci', scopes: ['read', 'code']});
""" % json.dumps(MCP_STATUS))


def test_mcp_dangerous_settings_require_confirmation():
    run_js(r"""
  McpPanel.el = null;
  ctx.Term.sky = {settings: {enabled: true, redact: true, approve: 'auto'}};
  handler = async () => ({status: 'ok'});
  McpPanel.setSeg('tools.approve', 'auto');
  assert.equal(confirms.length, 1); assert.equal(calls.length, 0);
  await confirms[0].ok();
  assert.deepEqual(calls[0], {path: '/api/settings', body: {tools: {approve: 'auto'}}});
  await McpPanel.setSeg('tools.approve', 'confirm');
  assert.equal(confirms.length, 1, 'назад к подтверждению — без вопросов');
  assert.deepEqual(calls[1].body, {tools: {approve: 'confirm'}});
  McpPanel.setSeg('tools.approve', 'evil'); McpPanel.setSeg('other.key', 'auto');
  assert.equal(calls.length, 2, 'неизвестные значения и ключи не отправляются');
  // выключение вычистки секретов — тоже через подтверждение, переключатель возвращается
  const box = {dataset: {sw: 'sky.redact'}, checked: false};
  McpPanel.onSwitch(box);
  assert.equal(box.checked, true); assert.equal(confirms.length, 2); assert.equal(calls.length, 2);
  await confirms[1].ok();
  assert.deepEqual(calls[2].body, {sky: {redact: false}});
  // включение — сразу
  McpPanel.onSwitch({dataset: {sw: 'sky.redact_ips'}, checked: true});
  await new Promise(r => setImmediate(r));
  assert.deepEqual(calls[3].body, {sky: {redact_ips: true}});
""")


# ---------------------------------------------------------------------------------------------
# отрисовка на минимальном DOM: фокус, черновики, порядок записи, ползунок под рукой
# ---------------------------------------------------------------------------------------------

RENDER_CHECK = r"""
const fs = require("node:fs"), vm = require("node:vm"), A = require("node:assert/strict");
const { El, doc, fire } = (() => {
// Минимальный DOM для проверки render(): разбор нашей разметки, простые селекторы, всплытие событий.
// Свойство value у input отделено от атрибута — как в браузере.
const VOID = new Set(["input", "br", "img", "hr", "meta", "link"]);
const ENT = { "&lt;": "<", "&gt;": ">", "&quot;": '"', "&#39;": "'", "&amp;": "&" };
const decode = s => s.replace(/&(lt|gt|quot|#39|amp);/g, m => ENT[m]);
const kebab = k => k.replace(/[A-Z]/g, c => "-" + c.toLowerCase());
const doc = { activeElement: null, hidden: false, createElement: t => new El(t) };
class N {
  constructor() { this.parentNode = null; this.childNodes = []; }
  get children() { return this.childNodes.filter(n => n.nodeType === 1); }
  get firstChild() { return this.childNodes[0] || null; }
  get firstElementChild() { return this.children[0] || null; }
  get nextSibling() { const p = this.parentNode; return p ? p.childNodes[p.childNodes.indexOf(this) + 1] || null : null; }
  appendChild(n) { if (n.parentNode) n.remove(); n.parentNode = this; this.childNodes.push(n); return n; }
  insertBefore(n, ref) { if (!ref) return this.appendChild(n); if (n.parentNode) n.remove(); n.parentNode = this; this.childNodes.splice(this.childNodes.indexOf(ref), 0, n); return n; }
  remove() { const p = this.parentNode; if (!p) return; p.childNodes.splice(p.childNodes.indexOf(this), 1); this.parentNode = null; if (this.contains(doc.activeElement)) doc.activeElement = null; }
  replaceWith(n) { const p = this.parentNode; if (n.parentNode) n.remove(); p.childNodes.splice(p.childNodes.indexOf(this), 1, n); n.parentNode = p; this.parentNode = null; if (this.contains(doc.activeElement)) doc.activeElement = null; }
  contains(n) { for (let x = n; x; x = x.parentNode) if (x === this) return true; return false; }
}
class T extends N { constructor(t) { super(); this.nodeType = 3; this.text = t; } }
class El extends N {
  constructor(tag) {
    super(); this.nodeType = 1; this.tagName = tag.toUpperCase(); this.attrs = {}; this.listeners = {}; this._value = null; this._checked = null;
    const self = this;
    this.dataset = new Proxy({}, {
      get: (_, k) => typeof k === "string" ? self.attrs["data-" + kebab(k)] : undefined,
      set: (_, k, v) => { self.attrs["data-" + kebab(k)] = String(v); return true; },
      deleteProperty: (_, k) => { delete self.attrs["data-" + kebab(k)]; return true; },
      has: (_, k) => ("data-" + kebab(k)) in self.attrs,
    });
    this.classList = {
      list: () => (self.attrs.class || "").split(/\s+/).filter(Boolean),
      contains: c => self.classList.list().includes(c),
      add: c => { const l = self.classList.list(); if (!l.includes(c)) l.push(c); self.attrs.class = l.join(" "); },
      remove: c => { self.attrs.class = self.classList.list().filter(x => x !== c).join(" "); },
      toggle: (c, on) => { const has = self.classList.contains(c); if (on === undefined) on = !has; on ? self.classList.add(c) : self.classList.remove(c); return on; },
    };
  }
  get type() { return this.attrs.type || ""; }
  get value() { return this._value !== null ? this._value : this.tagName === "TEXTAREA" ? this.textContent : (this.attrs.value || ""); }
  set value(v) { this._value = String(v); }
  get checked() { return this._checked !== null ? this._checked : "checked" in this.attrs; }
  set checked(v) { this._checked = !!v; }
  get disabled() { return "disabled" in this.attrs; }
  set disabled(v) { if (v) this.attrs.disabled = ""; else delete this.attrs.disabled; }
  get className() { return this.attrs.class || ""; }
  set className(v) { this.attrs.class = v; }
  get textContent() { return this.childNodes.map(n => n.nodeType === 3 ? decode(n.text) : n.textContent).join(""); }
  set textContent(v) { this.childNodes = []; this.appendChild(new T(String(v).replace(/&/g, "&amp;").replace(/</g, "&lt;"))); }
  get innerHTML() { return this.childNodes.map(ser).join(""); }
  set innerHTML(h) { for (const c of [...this.childNodes]) c.remove(); parse(String(h), this); }
  querySelectorAll(sel) { const out = []; const walk = n => { for (const c of n.children) { if (matches(c, sel)) out.push(c); walk(c); } }; walk(this); return out; }
  querySelector(sel) { return this.querySelectorAll(sel)[0] || null; }
  closest(sel) { for (let x = this; x && x.nodeType === 1; x = x.parentNode) if (matches(x, sel)) return x; return null; }
  matches(sel) { return matches(this, sel); }
  addEventListener(t, f) { (this.listeners[t] = this.listeners[t] || []).push(f); }
  focus() { doc.activeElement = this; }
  scrollIntoView() {}
  replaceChildren() { this.innerHTML = ""; }
}
function ser(n) {
  if (n.nodeType === 3) return n.text;
  const tag = n.tagName.toLowerCase();
  const a = Object.entries(n.attrs).map(([k, v]) => v === "" ? " " + k : ` ${k}="${v.replace(/"/g, "&quot;")}"`).join("");
  return VOID.has(tag) ? `<${tag}${a}>` : `<${tag}${a}>${n.childNodes.map(ser).join("")}</${tag}>`;
}
function parse(h, root) {
  const rx = /<!--[\s\S]*?-->|<\/([a-zA-Z0-9]+)\s*>|<([a-zA-Z0-9]+)((?:\s+[^\s=>\/]+(?:\s*=\s*(?:"[^"]*"|'[^']*'|[^\s>]+))?)*)\s*\/?>|([^<]+)/g;
  let m, cur = root;
  while ((m = rx.exec(h))) {
    if (m[1]) { const t = m[1].toUpperCase(); let x = cur; while (x !== root && x.tagName !== t) x = x.parentNode; if (x !== root) cur = x.parentNode; }
    else if (m[2]) {
      const el = new El(m[2]);
      const ra = /([^\s=>\/]+)(?:\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s>]+)))?/g; let a;
      while ((a = ra.exec(m[3] || ""))) el.attrs[a[1]] = decode(a[2] ?? a[3] ?? a[4] ?? "");
      cur.appendChild(el);
      if (!VOID.has(m[2].toLowerCase())) cur = el;
    } else if (m[4]) cur.appendChild(new T(m[4]));
  }
}
function matches(el, sel) {
  return sel.split(",").some(s => {
    s = s.trim();
    const m = /^([a-zA-Z0-9]*)((?:\.[\w-]+|\[[^\]]+\])*)$/.exec(s);
    if (!m) throw new Error("селектор не поддержан: " + s);
    if (m[1] && el.tagName !== m[1].toUpperCase()) return false;
    const parts = m[2].match(/\.[\w-]+|\[[^\]]+\]/g) || [];
    return parts.every(p => {
      if (p[0] === ".") return el.classList.contains(p.slice(1));
      const q = /^\[([\w-]+)(?:="([^"]*)")?\]$/.exec(p);
      if (!q) throw new Error("селектор не поддержан: " + p);
      return q[2] === undefined ? q[1] in el.attrs : el.attrs[q[1]] === q[2];
    });
  });
}
// событие всплывает от цели к корню; обработчики — те, что повесили модули
function fire(target, type, extra) {
  const ev = { type, target, defaultPrevented: false, preventDefault() { this.defaultPrevented = true; }, stopPropagation() { this.stopped = true; }, ...(extra || {}) };
  for (let x = target; x && !ev.stopped; x = x.parentNode) for (const f of (x.listeners && x.listeners[type]) || []) f(ev);
  return ev;
}
return { El, doc, fire };

})();
const J = x => JSON.parse(JSON.stringify(x ?? null));
const calls = [], toasts = [], confirms = [];
let handler = async () => ({});
const P = { anthropic: { label: "Anthropic API (Claude)", transport: "api", base_url: "https://api.anthropic.com", model: "claude-opus-5", env: "ANTHROPIC_API_KEY" },
  openai: { label: "OpenAI", transport: "api", base_url: "https://api.openai.com/v1", model: "gpt-5", env: "OPENAI_API_KEY" },
  gemini: { label: "Gemini", transport: "api", base_url: "https://generativelanguage.googleapis.com/v1beta", model: "gemini-2.5-pro", env: "GEMINI_API_KEY" },
  openai_compat: { label: "OpenAI-совместимый", transport: "api", base_url: "", model: "", env: "" },
  cli: { label: "CLI", transport: "cli" }, desk: { label: "Ящик", transport: "desk" }, neurolab: { label: "NeuroLaB", transport: "neurolab" } };
const mk = () => ({
  settings: { enabled: true, agents: [
    { id: "claude_api", name: "Claude", avatar: "🟠", color: "#d97757", provider: "anthropic", enabled: false, model: "claude-opus-5", base_url: "https://api.anthropic.com", effort: "high", kinds: ["solve"], priority: 1, max_tokens: 16000, timeout_s: 300, daily_limit: 0 },
    { id: "deepseek", name: "DeepSeek", avatar: "🐋", color: "#4d6bfe", provider: "openai_compat", enabled: true, model: "deepseek-chat", base_url: "https://api.deepseek.com/v1", kinds: ["solve"], priority: 5, max_tokens: 8000, timeout_s: 300, daily_limit: 0 },
    { id: "codex_cli", name: "Codex", avatar: "⬛", color: "#94a3b8", provider: "cli", enabled: false, cli: { argv: ["codex", "exec", "-"], cwd: "", model: "", effort: "" }, kinds: ["solve"], priority: 5 },
    { id: "antigravity", name: "Antigravity", avatar: "🪐", color: "#a78bfa", provider: "desk", enabled: true, desk: { wait_min: 30 }, kinds: ["solve"], priority: 6 }] },
  status: { agents: [{ id: "claude_api", ready: false, why: "нет ключа API", key: "" }, { id: "deepseek", ready: true, why: "готов", key: "" },
    { id: "codex_cli", ready: false, why: "не найден", cli_path: "" }, { id: "antigravity", ready: true, why: "ждёт клиента", desk_path: "D:\\sky\\a", queue: 0 }] },
  providers: P, kinds: { solve: { icon: "🧩", name: "Решить" }, research: { icon: "🔎", name: "Поиск" } },
  cli_presets: { claude: ["claude", "-p"], codex: ["codex", "exec", "-"], gemini: ["gemini"] } });
const ctx = vm.createContext({
  document: doc, setTimeout: (f) => 0, clearTimeout() {}, matchMedia: () => ({ matches: true }),
  esc: s => String(s ?? "").replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;").replace(/"/g, "&quot;"),
  fmtMs: ms => ms + " мс", fmtDate: s => String(s ?? ""),
  UI: { tab: "terminal", toast: m => toasts.push(String(m)), confirm: (t, x, ok) => confirms.push(ok), showTab() {} },
  State: { isSuperAdmin: true, settings: { tools: { approve: "confirm", gui_approve: "auto", timeout_s: 120, max_steps: 8 } } },
  localStorage: { getItem: () => null, setItem() {} },
  location: { origin: "https://hub.example:8765" },
  api: async (p, b) => { calls.push({ p, b: J(b) }); return handler(p, b); },
});
ctx.Term = { sub: "cloud", sky: mk(), skyErr: "", pings: {}, h: {}, on(e, f) { (this.h[e] = this.h[e] || []).push(f); }, emit(e, a) { for (const f of this.h[e] || []) f(a); },
  refreshSky: async () => { ctx.Term.emit("data"); }, isSuper: () => true, showSub(n) { this.sub = n; this.emit("sub", n); } };
for (const f of ["web/term_cloud.js", "web/term_mcp.js"]) vm.runInContext(fs.readFileSync(f, "utf8"), ctx);
const Cloud = vm.runInContext("Cloud", ctx), McpPanel = vm.runInContext("McpPanel", ctx);
const SECRET = "sk-test-SECRET-0123456789";

(async () => {
  const box = new El("div");
  Cloud.mount(box);
  const card = id => [...box.querySelector(".cld-list").children].find(c => c.dataset.id === id);
  A.deepEqual(box.querySelector(".cld-list").children.map(c => c.dataset.id), ["claude_api", "deepseek"]);
  A.match(box.querySelector(".cld-head").innerHTML, /data-seg="cli"/);
  A.match(box.querySelector(".cld-head").innerHTML, /cld-cnt">1\/2/);

  // печатаем ключ; фоновая перерисовка с новым статусом — карточка та же, статус обновлён на месте
  const ds = card("deepseek"), inp = ds.querySelector(".cld-keyin");
  inp.value = SECRET; inp.focus();
  ctx.Term.sky.status.agents[1].why = "готов к работе"; ctx.Term.emit("data");
  A.equal(card("deepseek"), ds, "карточку с фокусом в поле не заменили");
  A.match(ds.querySelector(".cld-st").innerHTML, /готов к работе/);
  // фокус ушёл — карточка перерисована, недопечатанный ключ перенесён только в свойство поля
  doc.activeElement = null; ctx.Term.sky.status.agents[1].used_today = 2; ctx.Term.emit("data");
  A.notEqual(card("deepseek"), ds);
  A.equal(card("deepseek").querySelector(".cld-keyin").value, SECRET);
  A.ok(!box.innerHTML.includes(SECRET), "ключа нет в разметке");

  // сохранение ключа: Enter в поле
  handler = async (p) => p === "/api/sky/key" ? (ctx.Term.sky.status.agents[1].key = "hub", { status: "ok", key: "hub" }) : {};
  const k2 = card("deepseek").querySelector(".cld-keyin"); k2.focus();
  fire(k2, "keydown", { key: "Enter" });
  await new Promise(r => setImmediate(r));
  A.deepEqual(calls.map(c => c.p), ["/api/sky/key"]);
  A.equal(card("deepseek").querySelector(".cld-keyin").value, "", "после сохранения поле пустое");
  A.match(card("deepseek").innerHTML, /ключ в хабе/); A.match(card("deepseek").innerHTML, /data-act="key-del"/);
  A.ok(!box.innerHTML.includes(SECRET));

  // ✎: форма открывается, ввод в поле модели — в черновик; фоновая перерисовка форму не трогает
  fire(card("deepseek").querySelector('button[data-act="edit"]'), "click");
  const ed = card("deepseek").querySelector('[data-ed="model"]');
  A.ok(ed, "форма открыта"); A.ok(card("deepseek").classList.contains("editing"));
  ed.value = "deepseek-reasoner"; ed.focus(); fire(ed, "input");
  ctx.Term.sky.status.agents[1].used_today = 3; ctx.Term.emit("data");
  A.equal(card("deepseek").querySelector('[data-ed="model"]'), ed, "печатают в форме — карточка на месте");
  fire(card("deepseek").querySelector('button[data-act="ed-kind"][data-kind="research"]'), "click");   // явное действие — перерисовка
  A.equal(card("deepseek").querySelector('[data-ed="model"]').value, "deepseek-reasoner", "черновик пережил перерисовку");
  A.match(card("deepseek").querySelector('[data-kind="research"]').className, /\bon\b/);
  // сохранить: свежий статус -> settings -> refresh
  calls.length = 0;
  const fresh = mk(); fresh.settings.agents.push({ id: "other", name: "O", provider: "openai_compat", enabled: false, base_url: "https://o/v1", model: "o" });
  handler = async (p, b) => { if (p === "/api/sky/status") return J(fresh); if (p === "/api/settings") { ctx.Term.sky.settings.agents = J(b.sky.agents); } return { status: "ok" }; };
  fire(card("deepseek").querySelector('button[data-act="ed-save"]'), "click");
  await new Promise(r => setImmediate(r)); await new Promise(r => setImmediate(r));
  A.deepEqual(calls.map(c => c.p), ["/api/sky/status", "/api/settings"]);
  const saved = calls[1].b.sky.agents.find(a => a.id === "deepseek");
  A.equal(saved.model, "deepseek-reasoner"); A.deepEqual(saved.kinds, ["solve", "research"]);
  A.ok(calls[1].b.sky.agents.some(a => a.id === "other"));
  A.ok(!card("deepseek").querySelector('[data-ed="model"]'), "форма закрыта после сохранения");

  // переключатель «Подключено»: во время записи кнопки неактивны
  calls.length = 0;
  let release; const gate = new Promise(r => { release = r; });
  handler = async (p, b) => { if (p === "/api/sky/status") { await gate; return J(ctx.Term.sky); } if (p === "/api/settings") ctx.Term.sky.settings.agents = J(b.sky.agents); return {}; };
  const sw = card("claude_api").querySelector('input[data-sw="enable"]'); sw.checked = true; fire(sw, "change");
  A.ok(box.querySelector('button[data-act="catalog"]').disabled, "запись идёт — кнопки неактивны");
  release(); await new Promise(r => setImmediate(r)); await new Promise(r => setImmediate(r));
  A.ok(!box.querySelector('button[data-act="catalog"]').disabled);
  A.equal(ctx.Term.sky.settings.agents.find(a => a.id === "claude_api").enabled, true);
  A.ok(!card("claude_api").classList.contains("off"));

  // вкладки: CLI и ящик
  fire(box.querySelector('button[data-seg="cli"]'), "click");
  A.deepEqual(box.querySelector(".cld-list").children.map(c => c.dataset.id), ["codex_cli"]);
  A.match(card("codex_cli").innerHTML, /data-copy="codex login"/);
  fire(box.querySelector('button[data-seg="desk"]'), "click");
  A.deepEqual(box.querySelector(".cld-list").children.map(c => c.dataset.id), ["antigravity"]);
  A.match(card("antigravity").innerHTML, /data-act="to-sky"/);

  // каталог: добавить Mistral -> карточка, фокус на поле ключа
  fire(box.querySelector('button[data-act="catalog"]'), "click");
  A.match(box.querySelector(".cld-cat").innerHTML, /data-act="cat-open" data-agent="claude_api"/); A.match(box.querySelector(".cld-cat").innerHTML, /data-act="cat-add" data-key="deepseek"/);
  calls.length = 0;
  handler = async (p, b) => { if (p === "/api/sky/status") return J(ctx.Term.sky); if (p === "/api/settings") ctx.Term.sky.settings.agents = J(b.sky.agents); return {}; };
  fire(box.querySelector('button[data-act="cat-add"][data-key="mistral"]'), "click");
  await new Promise(r => setImmediate(r)); await new Promise(r => setImmediate(r));
  A.equal(box.querySelector(".cld-cat").innerHTML, "", "каталог закрыт");
  A.equal(Cloud.mode, "api");
  A.ok(card("mistral"), "новая карточка на месте");
  A.equal(doc.activeElement, card("mistral").querySelector(".cld-keyin"), "фокус на поле ключа");

  // Cloud.edit со схемы: карточка CLI, форма открыта
  doc.activeElement = null;
  Cloud.edit("codex_cli");
  A.equal(Cloud.mode, "cli"); A.ok(card("codex_cli").querySelector('[data-ed="argv"]'));
  const pre = card("codex_cli").querySelector('select[data-ed="preset"]'); pre.value = "claude"; fire(pre, "change");
  A.equal(card("codex_cli").querySelector('[data-ed="argv"]').value, "claude -p");

  // вкладка не видна — перерисовки нет, при возврате — полная
  ctx.Term.sub = "mcp"; ctx.Term.sky.settings.agents[0].name = "Claude NEW"; ctx.Term.emit("data");
  A.ok(!box.innerHTML.includes("Claude NEW"));
  ctx.Term.showSub("cloud"); Cloud.setMode("api");
  A.ok(box.innerHTML.includes("Claude NEW"));

  // ---------------- McpPanel
  const mbox = new El("div");
  const ST = { enabled: true, endpoint: "/api/mcp", protocol_versions: ["2026-07-28"], allowed_origins: ["https://a.example"], rate_per_min: 120,
    disabled_tools: [], tools: [{ name: "blackfox_hub_status", title: "Состояние", scope: "read", read_only: true }, { name: "code_commit", title: "Коммит", scope: "code", read_only: false }],
    tokens: [{ id: "mt_1", name: "ноутбук", scopes: ["read"], created: "c", last_used: "" }], load: { mt_1: 30 }, recent: [] };
  calls.length = 0;
  handler = async (p, b) => { if (p === "/api/mcp/admin") { if (b.action === "set_rate") ST.rate_per_min = b.rate_per_min; if (b.action === "set_tools") ST.disabled_tools = b.disabled_tools; return J(ST); } return { status: "ok" }; };
  ctx.Term.sky.settings = { ...ctx.Term.sky.settings, redact: true, approve: "auto", max_calls: 4, max_context_chars: 16000, max_answer_chars: 12000 };
  ctx.Term.sub = "mcp";
  McpPanel.mount(mbox);
  await new Promise(r => setImmediate(r));
  A.deepEqual(calls.map(c => c.b.action), ["status"]);
  const secs = () => mbox.querySelector(".mcpp-grid").children.map(c => c.dataset.sec);
  A.deepEqual(secs(), ["gate", "tools", "tokens", "origins", "sky", "exec", "recent"]);
  A.match(mbox.innerHTML, /https:\/\/hub.example:8765\/api\/mcp/);
  // тянем ползунок: значение видно сразу, секция не перерисовывается, запрос — по отпусканию
  const rng = mbox.querySelector('input[data-rng="rate"]'), gateSec = mbox.querySelector(".mcpp-grid").children[0];
  rng.focus(); rng.value = "300"; fire(rng, "input");
  A.equal(mbox.querySelector('input[data-num="rate"]').value, "300");
  A.match(mbox.querySelector('[data-out="rate"]').textContent, /300/);
  ST.load.mt_1 = 31; await McpPanel.refresh();
  A.equal(mbox.querySelector(".mcpp-grid").children[0], gateSec, "секцию с ползунком под рукой не перерисовали");
  fire(rng, "change"); await new Promise(r => setImmediate(r));
  A.equal(ST.rate_per_min, 300);
  // выключить инструмент
  const tsw = mbox.querySelector('input[data-tool="code_commit"]'); tsw.checked = false; fire(tsw, "change");
  await new Promise(r => setImmediate(r)); await new Promise(r => setImmediate(r));
  A.deepEqual(J(ST.disabled_tools), ["code_commit"]);
  A.ok(!mbox.querySelector('input[data-tool="code_commit"]').checked);
  // Origin: правка списка
  fire(mbox.querySelector('button[data-act="origin-edit"]'), "click");
  const o = mbox.querySelector('input[data-origin="0"]'); A.equal(o.value, "https://a.example");
  o.value = "https://b.example/"; fire(o, "input");
  handler = async (p, b) => { if (b.action === "set_origins") ST.allowed_origins = b.allowed_origins; return J(ST); };
  fire(mbox.querySelector('button[data-act="origin-save"]'), "click"); await new Promise(r => setImmediate(r));
  A.deepEqual(J(ST.allowed_origins), ["https://b.example"]);
  A.ok(!mbox.querySelector('input[data-origin="0"]'), "редактор закрыт");
  // команды без подтверждения — только после «да»
  fire(mbox.querySelector('button[data-key="tools.approve"][data-val="auto"]'), "click");
  A.equal(confirms.length, 1);
  console.log("render_check: ok");
})().catch(e => { console.error(e); process.exitCode = 1; });
"""


def test_render_on_minimal_dom_keeps_typing_focus_and_save_order():
    r = subprocess.run([shutil.which("node"), "-e", RENDER_CHECK], cwd=ROOT, capture_output=True, text=True, encoding="utf-8", timeout=30)
    assert r.returncode == 0, r.stderr + r.stdout
    assert "render_check: ok" in r.stdout
