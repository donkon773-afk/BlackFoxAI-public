"""Каркас панели «Терминал» (web/terminal.js): модель нейронов, шина событий, статусы связи."""
import shutil
import subprocess
from pathlib import Path

import pytest


pytestmark = pytest.mark.skipif(not shutil.which("node"), reason="Node required for frontend regression")

ROOT = Path(__file__).resolve().parent.parent


def run_js(scenario, files=("web/terminal.js",)):
    loads = "\n".join(f"vm.runInContext(fs.readFileSync({f!r}, 'utf8'), ctx);" for f in files)
    script = r"""
const fs = require('node:fs'), vm = require('node:vm'), assert = require('node:assert/strict');
const elements = new Map();
const el = id => { if (!elements.has(id)) elements.set(id, {textContent:'', innerHTML:'', checked:true, dataset:{}, style:{}, className:'',
  classList:{toggle(){}}, querySelector(){return null}, addEventListener(){}}); return elements.get(id); };
const ctx = vm.createContext({
  $: el, esc: s => String(s ?? '').replace(/&/g,'&amp;').replace(/</g,'&lt;').replace(/>/g,'&gt;').replace(/"/g,'&quot;'),
  fmtDate: s => s, fmtMs: s => s, console,
  UI: {tab:'terminal', toast(){}},
  State: {isAdmin:true, isSuperAdmin:false, nodes:{}},
  localStorage: {getItem(){return null}, setItem(){}},
  document: {hidden:false, querySelectorAll(){return []}},
  setTimeout: () => 0, clearTimeout(){},
  api: async () => ({}),
});
""" + loads + r"""
const Term = vm.runInContext('Term', ctx);
(async () => {
""" + scenario + r"""
})().catch(err => { console.error(err); process.exitCode = 1; });
"""
    result = subprocess.run([shutil.which("node"), "-e", script], cwd=ROOT,
                            capture_output=True, text=True, encoding="utf-8", timeout=20)
    assert result.returncode == 0, result.stderr + result.stdout


SKY = r"""
const SKY = {settings:{enabled:true, agents:[
    {id:'claude_api', name:'Claude', avatar:'C', color:'#d97757', provider:'anthropic', enabled:true, model:'claude-opus-5'},
    {id:'gpt_api', name:'GPT', provider:'openai', enabled:false, model:'gpt-5'},
    {id:'claude_code', name:'Claude Code', provider:'cli', enabled:true, cli:{argv:['claude'], model:'opus'}},
    {id:'antigravity', name:'Antigravity', provider:'desk', enabled:true}]},
  status:{agents:[{id:'claude_api', ready:true, why:'готов'}, {id:'gpt_api', ready:false, why:'нет ключа API'},
    {id:'claude_code', ready:false, why:'«claude» не найден'}, {id:'antigravity', ready:true, why:'ждёт клиента'}]},
  providers:{anthropic:{transport:'api'}, openai:{transport:'api'}, cli:{transport:'cli'}, desk:{transport:'desk'}}};
"""


def test_neurons_merge_local_nodes_and_cloud_agents():
    run_js(SKY + r"""
  ctx.State.nodes = {
    pc: {key:'pc', name:'ПК', enabled:true, status:'online', latency_ms:12, exec_enabled:true, is_local:true},
    mac: {key:'mac', name:'Mac', enabled:true, status:'offline', last_error:'timeout'},
    off: {key:'off', name:'Off', enabled:false, status:'online'}};
  Term.sky = SKY;
  const ns = Term.neurons();
  const by = Object.fromEntries(ns.map(n => [n.id, n]));
  assert.equal(ns.length, 7);
  assert.equal(by['node:pc'].status, 'online'); assert.equal(by['node:pc'].callable, true); assert.equal(by['node:pc'].exec, true);
  assert.equal(by['node:mac'].status, 'offline'); assert.equal(by['node:mac'].callable, false); assert.equal(by['node:mac'].why, 'timeout');
  assert.equal(by['node:off'].status, 'disabled');
  assert.equal(by['sky:claude_api'].status, 'ready'); assert.equal(by['sky:claude_api'].callable, true); assert.equal(by['sky:claude_api'].side, 'cloud');
  assert.equal(by['sky:gpt_api'].status, 'disabled');
  assert.equal(by['sky:claude_code'].status, 'notready'); assert.equal(by['sky:claude_code'].transport, 'cli');
  assert.equal(by['sky:claude_code'].model, 'opus');
  assert.equal(by['sky:antigravity'].callable, false, 'почтовый ящик в консоль не зовётся');
""")


def test_sky_master_switch_disables_all_cloud_neurons():
    run_js(SKY + r"""
  Term.sky = JSON.parse(JSON.stringify(SKY)); Term.sky.settings.enabled = false;
  for (const n of Term.neurons()) { assert.equal(n.status, 'disabled'); assert.equal(n.callable, false); assert.match(n.why, /выключено/); }
""")


def test_ping_results_overlay_status_until_background_status_changes():
    run_js(SKY + r"""
  ctx.State.nodes = {pc: {key:'pc', name:'ПК', enabled:true, status:'online', latency_ms:12}};
  Term.sky = SKY;
  Term.checkData();
  Term.pings['node:pc'] = {ok:false, error:'нет ответа', ts: Date.now() + 1};
  Term.pings['sky:claude_api'] = {ok:true, latency_ms:900, ts: Date.now()};
  let n = Term.neuron('node:pc');
  assert.equal(n.status, 'offline'); assert.equal(n.callable, false);
  assert.equal(Term.neuron('sky:claude_api').status, 'online');
  assert.equal(Term.neuron('sky:claude_api').latency_ms, 900);
  // фоновый опрос сообщил новый статус после пинга — он главнее
  const t0 = Date.now(); while (Date.now() - t0 < 5) {}
  ctx.State.nodes.pc.status = 'offline'; Term.checkData();
  ctx.State.nodes.pc.status = 'online'; Term.checkData();
  assert.equal(Term.neuron('node:pc').status, 'online');
""")


def test_event_bus_and_data_signature():
    run_js(SKY + r"""
  let data = 0, sel = [];
  Term.on('data', () => data++);
  Term.on('select', id => sel.push(id));
  Term.on('data', () => { throw new Error('плохой подписчик не ломает остальных'); });
  ctx.State.nodes = {pc: {key:'pc', name:'ПК', enabled:true, status:'online'}};
  Term.checkData(); Term.checkData();
  assert.equal(data, 1, 'без изменений событие не повторяется');
  ctx.State.nodes.pc.name = 'ПК-2'; Term.checkData();
  assert.equal(data, 2);
  Term.select('node:pc'); Term.select('');
  assert.deepEqual(sel, ['node:pc', '']);
  assert.equal(Term.selected, '');
""")


def test_summary_counts_and_pending_badge_escape_nothing_untrusted():
    run_js(SKY + r"""
  ctx.State.nodes = {pc: {key:'pc', name:'<b>x</b>', enabled:true, status:'online'}, m: {key:'m', name:'m', enabled:true, status:'offline'}};
  Term.sky = SKY;
  Term.events.set('a', {id:'a', status:'pending'}); Term.order.push('a');
  Term.renderSummary();
  const html = elements.get('tpSummary').innerHTML;
  assert.match(html, /🖥 1\/2/); assert.match(html, /☁ 2\/4/); assert.match(html, /⏳ 1/);
  assert.ok(!html.includes('<b>x</b>'));
  assert.equal(elements.get('tpLogsBadge').textContent, '1');
""")


def test_index_wires_panel_modules_in_order():
    html = (ROOT / "web" / "index.html").read_text(encoding="utf-8")
    order = [html.index(f"/{name}?v=") for name in ("app.js", "terminal.js", "term_synapse.js", "term_console.js",
                                                     "term_cloud.js", "term_mcp.js", "shell.js")]
    assert order == sorted(order)
    for box in ("tpTabs", "synBox", "conBox", "tpCloud", "tpMcp", "tpLogs", "termOut", "termChips", "termStat", "termAuto"):
        assert f'id="{box}"' in html
    assert "/terminal.css?v=" in html
    sw = (ROOT / "web" / "sw.js").read_text(encoding="utf-8")
    for f in ("/terminal.css", "/term_synapse.js", "/term_console.js", "/term_cloud.js", "/term_mcp.js"):
        assert f'"{f}"' in sw
        assert (ROOT / "web" / f.lstrip("/")).is_file(), f


def test_failed_cloud_ping_expires_when_agent_readiness_changes():
    # ревью 01.11: неудачный пинг облака «залипал» после ввода ключа — агент оставался в обрыве и не вызывался
    run_js(SKY + r"""
  const sky = JSON.parse(JSON.stringify(SKY));
  sky.status.agents[1].ready = false; sky.settings.agents[1].enabled = true;
  Term.sky = sky; Term.checkData();
  Term.pings['sky:gpt_api'] = {ok:false, error:'нет ключа API', ts: Date.now()};
  assert.equal(Term.neuron('sky:gpt_api').status, 'notready');
  const t0 = Date.now(); while (Date.now() - t0 < 3) {}
  sky.status.agents[1].ready = true; sky.status.agents[1].key = 'hub';   // ключ вписан
  Term.checkData();
  const n = Term.neuron('sky:gpt_api');
  assert.equal(n.status, 'ready'); assert.equal(n.callable, true);
""")


def test_log_source_switch_during_request_reloads_new_source():
    run_js(r"""
  ctx.State.isSuperAdmin = true; Term.sub = 'logs';
  const calls = []; let release;
  ctx.api = (path) => { calls.push(path); if (calls.length === 1) return new Promise(r => release = () => r({text:'a\n', offset:2, size:2})); return Promise.resolve({text:'b\n', offset:2, size:2}); };
  Term.logSrc = 'hub';
  const first = Term.logPoll();
  Term.logSrc = 'control'; Term.logPoll();          // переключили источник, пока идёт запрос
  release(); await first; await new Promise(r => setImmediate(r));
  assert.ok(calls.some(c => c.includes('src=control')), calls.join(' '));
""")

def test_dev_graph_context_stays_within_dependencies_and_rejects_cycles():
    run_js(r"""
  const Dev = vm.runInContext('Dev', ctx);
  ctx.localStorage.getItem = key => key === 'bf.dev.chains.v1' ? '[{"name":"Old","steps":[]}]' : null;
  assert.equal(Dev.load()[0].name, 'Old');
  Dev.steps = ['root', 'sibling', 'middle', 'end'].map((key, i) => ({
    ...Dev.normalize([1, key, 'deepseek', 'inspect', 'last'], key), content: 'RESULT' + i
  }));
  assert.equal(Dev.connect('root', 'middle'), '');
  assert.equal(Dev.connect('middle', 'end'), '');
  assert.match(Dev.connect('end', 'root'), /цикл/);
  assert.equal(Dev.steps[0].parents.length, 0);
  const levels = Dev.levels(Dev.steps);
  assert.equal(levels.get('sibling'), 1);
  assert.equal(levels.get('end'), 3);

  const end = Dev.steps[3];
  const direct = Dev.prompt('inspect', end, Dev.steps);
  assert.match(direct, /RESULT2/);
  assert.doesNotMatch(direct, /RESULT[01]/);
  end.context = 'all';
  const ancestors = Dev.prompt('inspect', end, Dev.steps);
  assert.match(ancestors, /RESULT0/);
  assert.match(ancestors, /RESULT2/);
  assert.doesNotMatch(ancestors, /RESULT1/);
  end.context = 'none';
  assert.doesNotMatch(Dev.prompt('inspect', end, Dev.steps), /RESULT/);
""", files=("web/terminal.js", "web/term_console.js", "web/term_flow.js", "web/term_dev.js"))


def test_pending_command_keeps_buttons_at_its_start():
    run_js(r"""
  ctx.State.isSuperAdmin = true;
  const command = 'Remove-Item x\n' + '#\n'.repeat(600) + 'git status', card = { kind: 'command', status: 'pending', command, shell: 'powershell' };
  let html = Term.body({ ...card, lines: 602 });
  const body = html.indexOf('Remove-Item x'), allow = html.indexOf('data-act="approve"'), count = html.indexOf('Строк в команде: 602');
  assert.ok(allow >= 0 && allow < body && count >= 0 && count < body, html.slice(0, 300));
  assert.ok(html.startsWith('<div class="term-wait">'));
  assert.ok(Term.body(card).includes('Строк в команде: 602'), 'число строк считается и без поля lines');
  assert.ok(!Term.body({ ...card, command: 'git status', lines: 1 }).includes('Строк в команде'));
  assert.ok(Term.body({ ...card, status: 'done', ok: true, output: '' }).startsWith('<div class="term-cmd">'));
  assert.match(require('node:fs').readFileSync('web/terminal.css', 'utf8'), /\.term-wait \{ position: sticky; top: 0;/);
""")


def test_feed_does_not_follow_the_tail_of_a_tall_pending_command():
    run_js(r"""
  const out = ctx.$('termOut'), tall = { offsetHeight: 3000, getBoundingClientRect: () => ({ top: 900 }) }, small = { offsetHeight: 100 };
  let pending = [small, tall];
  Object.assign(out, { children: [], scrollHeight: 5000, scrollTop: 4400, clientHeight: 600, querySelector: () => ({ remove() {} }), querySelectorAll: () => pending, getBoundingClientRect: () => ({ top: 100 }) });
  Term.render();
  assert.equal(out.scrollTop, 5200, 'лента открывает карточку с начала');
  pending = [small]; out.scrollTop = 4400;
  Term.render();
  assert.equal(out.scrollTop, 5000, 'короткая карточка: лента идёт к концу, как раньше');
  pending = [tall]; out.scrollTop = 100;
  Term.render();
  assert.equal(out.scrollTop, 100, 'пролистанная лента остаётся на месте');
""")
