"""Схема синапсов (web/term_synapse.js): раскладка, обрывы, экранирование, подпись, пинги, пакеты — в node vm без DOM."""
import shutil
import subprocess
from pathlib import Path

import pytest


pytestmark = pytest.mark.skipif(not shutil.which("node"), reason="Node required for frontend regression")

ROOT = Path(__file__).resolve().parent.parent

PRELUDE = r"""
const fs = require('node:fs'), vm = require('node:vm'), assert = require('node:assert/strict');
const J = x => JSON.parse(JSON.stringify(x));      // объекты из vm — в объекты этого контекста (для deepEqual)
const esc = s => String(s ?? '').replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/>/g, '&gt;').replace(/"/g, '&quot;');   // как в app.js
const frames = [], timers = [];
const Term = {
  sub: 'panel', sky: null, skyErr: '', pings: {}, selected: '', list: [], emitted: [], handlers: {}, refreshed: 0, subs: [],
  on(e, f) { (this.handlers[e] || (this.handlers[e] = [])).push(f); },
  emit(e, a) { this.emitted.push(e); for (const f of this.handlers[e] || []) f(a); },
  neurons() { return this.list; },
  neuron(id) { return this.list.find(n => n.id === id) || null; },
  select(id) { this.selected = id || ''; this.emit('select', this.selected); },
  async refreshSky() { this.refreshed++; },
  showSub(s) { this.subs.push(s); },
};
const ctx = vm.createContext({
  esc, $: () => null, console, Term,
  fmtMs: ms => ms == null ? '—' : ms >= 1000 ? (ms / 1000).toFixed(1) + ' с' : ms + ' мс',
  UI: { tab: 'terminal', toasts: [], toast(m, k) { this.toasts.push([m, k]); } },
  api: async () => ({}),
  requestAnimationFrame: fn => { frames.push(fn); return frames.length; }, cancelAnimationFrame: () => {},
  setTimeout: fn => { timers.push(fn); return timers.length; }, clearTimeout: () => {},
  localStorage: { store: {}, getItem(k) { return this.store[k] ?? null; }, setItem(k, v) { this.store[k] = String(v); } },
});
vm.runInContext(fs.readFileSync('web/term_synapse.js', 'utf8'), ctx);
const Syn = vm.runInContext('Syn', ctx);
const mk = (side, i, o = {}) => Object.assign({
  id: (side === 'cloud' ? 'sky:a' : 'node:n') + i, side, key: (side === 'cloud' ? 'a' : 'n') + i, name: 'Узел ' + i, avatar: '',
  color: '#6d5efc', model: 'm', transport: side === 'cloud' ? 'api' : 'llm', enabled: true, status: side === 'cloud' ? 'ready' : 'online',
  why: '', latency_ms: 10, callable: true, exec: false, raw: { enabled: true } }, o);
const many = (nl, nc, o) => [...Array(nl)].map((_, i) => mk('local', i, o)).concat([...Array(nc)].map((_, i) => mk('cloud', i, o)));
"""


def run_js(scenario, prelude=PRELUDE):
    script = prelude + "\n(async () => {\n" + scenario + "\n})().catch(err => { console.error(err); process.exitCode = 1; });\n"
    result = subprocess.run([shutil.which("node"), "-e", script], cwd=ROOT,
                            capture_output=True, text=True, encoding="utf-8", timeout=20)
    assert result.returncode == 0, result.stderr + result.stdout


def test_loads_without_dom_and_globals():
    # голый контекст: ни DOM, ни Term, ни UI — модуль грузится, чистые функции и заглушки работают
    run_js(r"""
  const bare = vm.createContext({});
  vm.runInContext(fs.readFileSync('web/term_synapse.js', 'utf8'), bare);
  const S = vm.runInContext('Syn', bare);
  for (const f of ['mount', 'layout', 'svg', 'signature', 'render', 'ping', 'pingAll', 'activity']) assert.equal(typeof S[f], 'function', f);
  const g = S.layout([], {});
  assert.equal(Object.keys(g.nodes).length, 0);
  assert.equal(g.links.length, 1);
  assert.equal(g.links[0].id, 'bridge');
  assert.equal(g.links[0].broken, true, 'без облака мост оборван');
  S.render(); S.activity('node:x', 'send'); S.activity('node:x', 'idle'); S.finishAll();
  const r = await S.ping('node:nope');
  assert.equal(r.ok, false);
  assert.deepEqual(J(await S.pingAll({ cloud: true })), []);
""", prelude=r"""
const fs = require('node:fs'), vm = require('node:vm'), assert = require('node:assert/strict');
const J = x => JSON.parse(JSON.stringify(x));
""")


def test_layout_coords_inside_viewbox_unique_and_sides():
    run_js(r"""
  const W = 1000, H = 560;
  for (const [nl, nc] of [[0, 0], [1, 0], [0, 1], [1, 1], [2, 2], [5, 0], [5, 5], [11, 3], [24, 24], [30, 30]]) {
    const ns = many(nl, nc);
    const g = Syn.layout(ns, { w: W, h: H });
    const ps = Object.entries(g.nodes);
    assert.equal(ps.length, nl + nc, `${nl}+${nc}`);
    assert.equal(g.links.length, nl + nc + 1);
    assert.deepEqual(J(Syn.layout(ns, { w: W, h: H })), J(g), 'раскладка детерминирована');
    for (const [id, p] of ps) {
      assert.ok(Number.isFinite(p.x) && Number.isFinite(p.y), id);
      assert.ok(p.x - p.r >= 0 && p.x + p.r <= W && p.y - p.r >= 0 && p.y + p.r <= H, `${id} вне схемы: ${p.x},${p.y}`);
      assert.equal(p.side, id.startsWith('sky:') ? 'cloud' : 'local');
      if (p.side === 'local') assert.ok(p.x < W / 2, `${id} локальный — слева`); else assert.ok(p.x > W / 2, `${id} облачный — справа`);
    }
    for (let i = 0; i < ps.length; i++) for (let j = i + 1; j < ps.length; j++) {
      const a = ps[i][1], b = ps[j][1];
      assert.ok(Math.hypot(a.x - b.x, a.y - b.y) >= a.r + b.r, `${ps[i][0]} и ${ps[j][0]} наложились`);
    }
    for (const l of g.links) {
      assert.match(l.d, /^M-?[\d.]+ -?[\d.]+ [QC]/, l.id);
      assert.ok(!/NaN|Infinity/.test(l.d), l.id);
    }
    assert.ok(g.hub.x < g.cloud.x);
  }
  // другой размер схемы — тоже в границах
  const g = Syn.layout(many(24, 24), { w: 500, h: 280 });
  for (const p of Object.values(g.nodes)) assert.ok(p.x - p.r >= 0 && p.x + p.r <= 500 && p.y - p.r >= 0 && p.y + p.r <= 280);
""")


def test_layout_labels_do_not_overlap_each_other_or_cores():
    # подпись: до p.max символов по ~6.6 px под сомой; для 0..24 узлов с каждой стороны ничто не слипается
    run_js(r"""
  const CH = 6.6, W = 1000, H = 560;
  const boxes = p => [{ x0: p.x - p.r, x1: p.x + p.r, y0: p.y - p.r, y1: p.y + p.r },
    { x0: p.x - p.max * CH / 2, x1: p.x + p.max * CH / 2, y0: p.y + p.r + 6, y1: p.y + p.r + 30 }];
  const hit = (a, b) => a.x0 < b.x1 && b.x0 < a.x1 && a.y0 < b.y1 && b.y0 < a.y1;
  for (let nl = 0; nl <= 24; nl++) for (const nc of [0, nl, 24 - nl, 24]) {
    const g = Syn.layout(many(nl, nc), { w: W, h: H });
    const cores = [g.hub, g.cloud].map(c => ({ x0: c.x - 50, x1: c.x + 50, y0: c.y - c.r - 10, y1: c.y + c.r + 36 }));
    const ps = Object.entries(g.nodes);
    for (const [id, p] of ps) {
      assert.ok(p.max >= 5 && p.max <= 14, id);
      for (const b of boxes(p)) {
        assert.ok(b.x0 >= 0 && b.x1 <= W && b.y0 >= 0 && b.y1 <= H, `${nl}+${nc}: подпись ${id} за краем`);
        for (const c of cores) assert.ok(!hit(b, c), `${nl}+${nc}: ${id} задевает ядро`);
      }
    }
    for (let i = 0; i < ps.length; i++) for (let j = i + 1; j < ps.length; j++) {
      const A = boxes(ps[i][1]), B = boxes(ps[j][1]);
      for (const a of A) for (const b of B) assert.ok(!hit(a, b), `${nl}+${nc}: ${ps[i][0]} и ${ps[j][0]} слиплись`);
    }
  }
""")


def test_broken_links_mirror_statuses_and_bridge():
    run_js(r"""
  const sts = ['online', 'offline', 'unknown', 'disabled', 'notready', 'ready'];
  const ns = sts.map((s, i) => mk(i % 2 ? 'cloud' : 'local', i, { status: s, enabled: s !== 'disabled' }));
  const g = Syn.layout(ns, { skyOn: true });
  for (const n of ns) {
    const l = g.links.find(x => x.id === n.id);
    assert.equal(l.broken, ['offline', 'disabled', 'notready'].includes(n.status), n.status);
    assert.equal(l.from, n.side === 'cloud' ? 'cloud' : 'hub');
    assert.equal(l.to, n.id);
  }
  const bridge = gg => gg.links.find(x => x.id === 'bridge').broken;
  assert.equal(bridge(g), false, 'есть готовый облачный — мост цел');
  assert.equal(bridge(Syn.layout(ns, { skyOn: false })), true, 'Sky выключен — мост оборван');
  assert.equal(bridge(Syn.layout(many(2, 2, { status: 'notready' }), { skyOn: true })), true, 'нет готовых — мост оборван');
  assert.equal(bridge(Syn.layout(many(2, 0), { skyOn: true })), true, 'нет облака — мост оборван');
  assert.equal(bridge(Syn.layout(many(1, 1, { status: 'online' }), {})), false, 'skyOn по включённым агентам');
  assert.equal(bridge(Syn.layout(many(1, 1, { enabled: false, status: 'disabled' }), {})), true);
  assert.equal(Syn.layout(many(1, 0), {}).cloud.empty, true);
""")


def test_svg_and_plate_escape_untrusted_text():
    run_js(r"""
  const evil = mk('local', 0, { id: 'node:a"b<x>', name: '<script>alert("x")</script>', avatar: '"><img src=x onerror=alert(1)>',
    model: '</title><script>1</script>', color: 'red;}</style><script>', why: '<img src=y>', status: 'offline', callable: false });
  const cl = mk('cloud', 0, { name: "O'Reilly \"q\" & <b>", transport: 'cli', color: 'url(http://evil/x)' });
  const ns = [evil, cl];
  const g = Syn.layout(ns, { skyOn: true });
  const html = Syn.svg(ns, g, { selected: evil.id, known: new Set() });
  assert.ok(!/<script/i.test(html), 'script'); assert.ok(!/<img/i.test(html), 'img'); assert.ok(!html.includes('<b>'));
  assert.equal((html.match(/<title>/g) || []).length, (html.match(/<\/title>/g) || []).length, 'модель не закрывает title');
  assert.match(html, /&lt;\/title&gt;&lt;script&gt;1/);
  assert.match(html, /&lt;script&gt;alert\(&quot;x&quot;\)/);
  assert.ok(html.includes('data-id="node:a&quot;b&lt;x&gt;"'));
  assert.ok(!html.includes('red;}') && !html.includes('url(http'), 'цвет узла фильтруется');
  assert.equal((html.match(/<g class="syn-n /g) || []).length, 2);
  assert.match(html, /class="syn-n st-offline is-sel is-new"/);
  assert.match(html, /⌨/, 'значок транспорта CLI');
  assert.ok(!/ is-new/.test(Syn.svg(ns, g, { known: new Set(ns.map(n => n.id)) })), 'известные узлы не анимируются повторно');
  assert.match(html, /tabindex="0" role="button" aria-label="/);
  for (const id of [evil.id, cl.id, 'hub', 'cloud']) {
    const p = Syn.plateHtml(id, ns);
    assert.ok(p.length > 0, id);
    assert.ok(!/<script|<img/i.test(p), 'плашка ' + id);
    assert.ok(!/onclick=/i.test(p), 'без inline-обработчиков');
  }
  assert.match(Syn.plateHtml(cl.id, ns), /<b>O'Reilly &quot;q&quot; &amp; &lt;b&gt;<\/b>/);
  assert.match(Syn.plateHtml(evil.id, ns), /&lt;img src=y&gt;/, 'пояснение (why) экранировано');
  assert.match(Syn.plateHtml(evil.id, ns), /data-act="ping"[\s\S]*data-act="console" disabled[\s\S]*data-act="toggle"[\s\S]*data-act="config"/);
""")


def test_signature_changes_only_on_relevant_fields():
    run_js(r"""
  const base = many(2, 1);
  const s0 = Syn.signature(base, '', true);
  const variant = fn => { const ns = J(base); fn(ns); return Syn.signature(ns, '', true); };
  assert.equal(variant(ns => { ns[0].latency_ms = 999; ns[0].why = 'таймаут'; ns[0].raw = { q: 1 }; ns[0].callable = false; ns[1].exec = true; }), s0,
    'задержка, пояснение и сырой объект перерисовку не вызывают');
  const relevant = [ns => { ns[0].status = 'offline'; }, ns => { ns[0].enabled = false; }, ns => { ns[1].name = 'Новое'; },
    ns => { ns.push(mk('local', 9)); }, ns => { ns.pop(); }, ns => { ns[0].color = '#ffffff'; }, ns => { ns[2].transport = 'cli'; },
    ns => { ns[0].avatar = '🦊'; }];
  for (const fn of relevant) assert.notEqual(variant(fn), s0, fn.toString());
  assert.notEqual(Syn.signature(base, 'node:n0', true), s0, 'выбор');
  assert.notEqual(Syn.signature(base, '', false), s0, 'Sky вкл/выкл');
""")


def test_ping_writes_pings_emits_data_and_handles_errors():
    run_js(r"""
  const calls = [];
  ctx.api = async (path, body) => {
    calls.push([path, body]);
    if (path === '/api/node/ping') return body.node_key === 'n0' ? { result: { status: 'online', latency_ms: 12 } } : { result: { status: 'offline', error: 'timeout' } };
    if (path === '/api/sky/test') return { ok: true, latency_ms: 800, content: 'готов' };
    throw new Error('неожиданный путь ' + path);
  };
  Term.list = many(2, 1);
  let r = await Syn.ping('node:n0');
  assert.deepEqual(J(r), { ok: true, latency_ms: 12, error: '' });
  assert.deepEqual(J(calls[0]), ['/api/node/ping', { node_key: 'n0' }]);
  assert.equal(Term.pings['node:n0'].ok, true); assert.equal(Term.pings['node:n0'].latency_ms, 12); assert.ok(Term.pings['node:n0'].ts > 0);
  assert.ok(Term.emitted.includes('data'));
  r = await Syn.ping('node:n1');
  assert.equal(r.ok, false); assert.equal(r.error, 'timeout'); assert.equal(Term.pings['node:n1'].ok, false);
  r = await Syn.ping('sky:a0');
  assert.equal(r.ok, true); assert.equal(r.latency_ms, 800);
  assert.deepEqual(J(calls[2]), ['/api/sky/test', { agent_id: 'a0' }]);
  // повторный пинг того же узла, пока идёт первый, — тот же Promise
  const p1 = Syn.ping('node:n0'), p2 = Syn.ping('node:n0');
  assert.equal(p1, p2); await p1;
  // сеть упала
  ctx.api = async () => { throw new Error('HTTP 500'); };
  r = await Syn.ping('node:n0');
  assert.equal(r.ok, false); assert.equal(r.error, 'HTTP 500'); assert.equal(Term.pings['node:n0'].ok, false);
  // выключенную облачную сеть вызовом не тратим
  let hit = 0; ctx.api = async () => { hit++; return {}; };
  Term.list = [mk('cloud', 5, { enabled: false, status: 'disabled', why: 'облако (Sky) выключено' })];
  r = await Syn.ping('sky:a5');
  assert.equal(r.ok, false); assert.equal(r.error, 'облако (Sky) выключено'); assert.equal(hit, 0);
  assert.equal((await Syn.ping('node:nope')).ok, false);
  assert.deepEqual(Object.keys(Syn.wait), [], 'после ответов никто не «ждёт»');
  assert.deepEqual(Object.keys(Syn.pinging), []);
""")


def test_ping_all_limits_concurrency_and_respects_cloud_switch():
    run_js(r"""
  let inflight = 0, peak = 0;
  const seen = [];
  ctx.api = (path, body) => {
    inflight++; peak = Math.max(peak, inflight); seen.push(path + ':' + (body.node_key || body.agent_id));
    return new Promise(res => setImmediate(() => { inflight--; res(path === '/api/node/ping' ? { result: { status: 'online', latency_ms: 5 } } : { ok: true, latency_ms: 50 }); }));
  };
  Term.list = many(10, 3).concat([mk('cloud', 7, { status: 'notready' }), mk('cloud', 8, { enabled: false, status: 'disabled' })]);
  let res = await Syn.pingAll({ cloud: false });
  assert.equal(res.length, 10);
  assert.ok(peak <= 6, 'не больше 6 одновременно: ' + peak); assert.ok(peak >= 2, 'пинги идут параллельно');
  assert.ok(seen.every(s => s.startsWith('/api/node/ping')), 'облако без переключателя не трогаем');
  assert.ok(res.every(r => r.ok && r.id.startsWith('node:')));
  assert.equal(Term.refreshed, 0);
  peak = 0; seen.length = 0;
  res = await Syn.pingAll({ cloud: true });
  assert.equal(res.length, 13); assert.ok(peak <= 6);
  assert.equal(seen.filter(s => s.startsWith('/api/sky/test')).length, 3, 'только включённые и готовые облачные');
  assert.equal(Term.refreshed, 1);
  seen.length = 0;
  assert.equal((await Syn.pingAll()).length, 10, 'по умолчанию облако не пингуется');
  // ядра: хаб — все локальные; облако без «облако вызовом» — только обновить готовность
  Syn.cloudPing = false; seen.length = 0;
  let c = await Syn.ping('cloud');
  assert.equal(c.skipped, true); assert.equal(seen.length, 0); assert.equal(Term.refreshed, 2);
  Syn.cloudPing = true;
  c = await Syn.ping('cloud');
  assert.equal(c.results.length, 3); assert.equal(c.ok, true);
  const h = await Syn.ping('hub');
  assert.equal(h.results.length, 10); assert.equal(h.ok, true);
""")


def test_cloud_signal_route_goes_through_cloud_core_and_bridge():
    run_js(r"""
  Term.list = many(2, 2);
  Syn.geo = Syn.layout(Term.list, { skyOn: true });
  assert.deepEqual(J(Syn.route('sky:a0', 'up')), [{ lk: 'sky:a0', rev: true }, { lk: 'bridge', rev: true }]);
  assert.deepEqual(J(Syn.route('sky:a0', 'down')), [{ lk: 'bridge', rev: false }, { lk: 'sky:a0', rev: false }]);
  assert.deepEqual(J(Syn.route('node:n1', 'up')), [{ lk: 'node:n1', rev: true }]);
  assert.deepEqual(J(Syn.route('node:n1', 'down')), [{ lk: 'node:n1', rev: false }]);
  assert.deepEqual(J(Syn.route('nope', 'up')), []);
""")


def test_packet_loop_runs_only_while_packets_and_panel_visible():
    run_js(r"""
  const mkEl = () => ({ attrs: {}, kids: [], setAttribute(k, v) { this.attrs[k] = v; }, appendChild(c) { this.kids.push(c); return c; },
    remove() { this.removed = true; }, classList: { add() {}, remove() {}, toggle() {} } });
  ctx.document = { hidden: false, createElementNS: () => mkEl() };
  const fakePath = len => ({ getTotalLength: () => len, getPointAtLength: d => ({ x: d, y: 1 }) });
  Term.list = many(1, 1);
  Syn.geo = Syn.layout(Term.list, { skyOn: true });
  Syn.layer = mkEl();
  Syn.paths = new Map([['node:n0', fakePath(110)], ['sky:a0', fakePath(110)], ['bridge', fakePath(440)]]);
  let t = 0;
  const run = dt => { t += dt; for (const f of frames.splice(0)) f(t); };
  let done = false;
  const p = Syn.send('sky:a0', 'up', 'ping').then(() => { done = true; });
  assert.equal(Syn.packets.length, 1); assert.equal(frames.length, 1);
  run(0); run(100);
  const pk = Syn.packets[0];
  assert.equal(pk.seg, 0); assert.ok(pk.el.head.attrs.cx !== undefined, 'пакет движется по пути');
  assert.match(pk.el.g.attrs.class, /syn-pkt pk-ping/);
  run(200);
  assert.equal(pk.seg, 1, 'второй отрезок — мост');
  for (let i = 0; i < 30 && Syn.packets.length; i++) run(100);
  await p;
  assert.ok(done); assert.equal(Syn.packets.length, 0); assert.ok(pk.el.g.removed);
  assert.equal(frames.length, 0, 'без пакетов rAF-цикл остановлен');
  // ушли с вкладки — пакет «доходит» мгновенно на ближайшем кадре
  const p2 = Syn.send('node:n0', 'down', 'send');
  assert.equal(Syn.packets.length, 1);
  ctx.UI.tab = 'chat'; run(16);
  await p2; assert.equal(Syn.packets.length, 0); assert.equal(frames.length, 0);
  // невидимая панель — пакет не создаётся вовсе
  await Syn.send('node:n0', 'up', 'ok'); assert.equal(Syn.packets.length, 0);
  ctx.UI.tab = 'terminal'; Term.sub = 'logs';
  await Syn.send('node:n0', 'up', 'ok'); assert.equal(Syn.packets.length, 0);
  Term.sub = 'panel';
  // prefers-reduced-motion — без движения
  ctx.matchMedia = () => ({ matches: true });
  await Syn.send('node:n0', 'up', 'ok'); assert.equal(Syn.packets.length, 0); assert.equal(frames.length, 0);
  // finishAll закрывает пакеты в полёте
  ctx.matchMedia = () => ({ matches: false });
  const p3 = Syn.send('node:n0', 'up', 'ok'); assert.equal(Syn.packets.length, 1);
  Syn.finishAll(); await p3; assert.equal(Syn.packets.length, 0);
""")


def test_activity_states_and_cloud_ping_switch_storage():
    run_js(r"""
  const id = 'node:n0';
  Syn.activity(id, 'send');
  assert.equal(Syn.act[id], 'send'); assert.match(Syn.cls(id), /is-wait/);
  Syn.activity(id, 'stream');
  assert.match(Syn.cls(id), /is-stream/); assert.doesNotMatch(Syn.cls(id), /is-wait/);
  Syn.activity(id, 'done');
  assert.equal(Syn.act[id], undefined); assert.match(Syn.cls(id), /fl-ok/);
  Syn.activity(id, 'error'); assert.match(Syn.cls(id), /fl-err/);
  Syn.activity(id, 'idle'); assert.doesNotMatch(Syn.cls(id), /is-wait|is-stream/);
  for (const f of timers.splice(0)) f();
  assert.equal(Syn.cls(id), '', 'вспышка гаснет');
  Syn.setCloudPing(true);
  assert.equal(ctx.localStorage.store['bf.syn.cloudping'], '1'); assert.equal(Syn.cloudPing, true);
  ctx.localStorage = { getItem() { throw new Error('denied'); }, setItem() { throw new Error('denied'); } };
  Syn.setCloudPing(false);
  assert.equal(Syn.cloudPing, false, 'хранилище недоступно — переключатель всё равно работает');
""")


def test_mount_rerenders_only_on_signature_change_and_hint():
    run_js(r"""
  const fake = () => { const el = { _html: '', sets: 0, dataset: {}, style: { setProperty() {} }, hidden: false, kids: new Map(), textContent: '',
    get innerHTML() { return this._html; }, set innerHTML(v) { this._html = v; this.sets++; },
    querySelector(s) { if (!this.kids.has(s)) this.kids.set(s, fake()); return this.kids.get(s); }, querySelectorAll() { return []; },
    addEventListener() {}, contains() { return false; }, classList: { add() {}, remove() {}, toggle() {} } }; return el; };
  const box = fake();
  Term.list = many(2, 1); Term.sky = { settings: { enabled: true } };
  Syn.mount(box);
  const canvas = box.querySelector('.syn-canvas'), plate = box.querySelector('.syn-plate'), hint = box.querySelector('.syn-hint');
  assert.equal(canvas.sets, 1); assert.match(canvas.innerHTML, /class="syn-svg"/);
  assert.equal(box.querySelector('.syn-count').textContent, 'локальных 2/2 · облачных 1/1');
  assert.ok(Term.handlers.data.length === 1 && Term.handlers.select.length === 1 && Term.handlers.sub.length === 1 && Term.handlers.leave.length === 1);
  Term.list[0].latency_ms = 77; Term.emit('data');
  assert.equal(canvas.sets, 1, 'новая задержка не перерисовывает SVG');
  Term.list[0].status = 'offline'; Term.emit('data');
  assert.equal(canvas.sets, 2);
  assert.equal(box.querySelector('.syn-count').textContent, 'локальных 1/2 · облачных 1/1');
  Term.select('node:n1');
  assert.equal(canvas.sets, 3); assert.match(canvas.innerHTML, /class="syn-n st-online is-sel"/);
  assert.equal(plate.hidden, false); assert.match(plate.innerHTML, /⟲ Пинг/);
  assert.equal(hint.hidden, true);
  Syn.action('close'); assert.equal(plate.hidden, true);
  Syn.mount(box); assert.equal(Term.handlers.data.length, 1, 'повторный mount — без двойных подписок');
  // облака нет — ядро тусклое, подсказка с кнопкой во вкладку подключений
  Term.list = many(2, 0); Term.emit('data');
  assert.match(canvas.innerHTML, /syn-core syn-cloud dim/);
  assert.equal(hint.hidden, false);
  assert.match(hint.innerHTML, /одключите нейросеть во вкладке <button class="btn sm" data-act="open-cloud">🔑 Подключения<\/button>/);
  Syn.action('open-cloud'); assert.deepEqual(J(Term.subs), ['cloud']);
  Term.emit('sub', 'logs'); Term.emit('leave');
""")


def test_plate_actions_call_nodes_cloud_and_console():
    run_js(r"""
  const log = [];
  ctx.Nodes = { async toggle(k, on) { log.push(['toggle', k, on]); }, menu(k) { log.push(['menu', k]); }, remove(k) { log.push(['rm-node', k]); } };
  ctx.Cloud = { async setEnabled(k, on) { log.push(['cloud', k, on]); }, edit(k) { log.push(['edit', k]); }, remove(k) { log.push(['rm-cloud', k]); } };
  ctx.Con = { mode: 'all', setMode(m) { this.mode = m; log.push(['mode', m]); }, focus() { log.push(['focus']); } };
  Term.list = [mk('local', 0), mk('cloud', 0, { raw: { enabled: true } })];
  Syn.plateFor = 'node:n0';
  await Syn.action('toggle'); Syn.action('config'); Syn.action('console');
  Syn.plateFor = 'sky:a0';
  await Syn.action('toggle'); Syn.action('config');
  Syn.action('link-all');
  assert.deepEqual(J(log), [['toggle', 'n0', false], ['menu', 'n0'], ['mode', 'one'], ['focus'], ['cloud', 'a0', false], ['edit', 'a0'], ['mode', 'all'], ['focus']]);
  assert.equal(Term.selected, 'node:n0', '«В консоль» выбирает узел');
  assert.ok(Term.emitted.includes('data'), 'после вкл/выкл узла схема обновляется');
  assert.deepEqual(J(Term.subs), ['cloud'], '«Настроить» облачную сеть открывает вкладку подключений');
  log.length = 0;
  Syn.plateFor = 'node:n0'; Syn.action('remove');
  Syn.plateFor = 'sky:a0'; Syn.action('remove');
  Syn.plateFor = 'hub'; Syn.action('remove');
  assert.deepEqual(J(log), [['rm-node', 'n0'], ['rm-cloud', 'a0']], '«Удалить» — узел из кластера, нейросеть из облака; хаб не удаляется');
  assert.match(Syn.plateHtml('node:n0', Term.list), /data-act="remove"/);
  assert.doesNotMatch(Syn.plateHtml('hub', Term.list), /data-act="remove"/);
""")
