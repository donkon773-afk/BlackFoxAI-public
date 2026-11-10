"""Kill-switch и тосты danger_exec в интерфейсе (web/security.js → Halt, web/app.js → Poll, web/index.html).

Кнопка в шапке — только супер-админу; при active — красная плашка с причиной (экранированной) и «Снять»;
тосты об опасном исполнении группируются по id, кнопки «Отозвать узел» и «Остановить всё» вешаются через
addEventListener, без инлайновых onclick с данными.
"""
import re
import shutil
import subprocess
from pathlib import Path

import pytest

pytestmark = pytest.mark.skipif(not shutil.which("node"), reason="Node required for frontend regression")

ROOT = Path(__file__).resolve().parent.parent


def run_js(scenario):
    script = r"""
const fs = require('node:fs'), vm = require('node:vm'), assert = require('node:assert/strict');
function mk(tag) {
  const e = {tag, children:[], style:{}, dataset:{}, hidden:false, disabled:false, textContent:'', isConnected:true, listeners:{}, _html:'', _q:{},
    set innerHTML(v) { this._html = String(v); this._q = {}; }, get innerHTML() { return this._html; },
    classList:{toggle(){}}, closest() { return null; },
    querySelector(sel) {
      if (this._q[sel]) return this._q[sel];
      const m = /\[data-act="(\w+)"\]/.exec(sel);
      if (m && this._html.includes('data-act="' + m[1] + '"')) return this._q[sel] = mk('button');
      if (sel[0] === '.' && this._html.includes('class="' + sel.slice(1) + '"')) return this._q[sel] = mk('span');
      return null;
    },
    addEventListener(ev, fn) { (this.listeners[ev] = this.listeners[ev] || []).push(fn); },
    click() { (this.listeners.click || []).forEach(f => f()); },
    appendChild(c) { this.children.push(c); c.parent = this; c.isConnected = true; },
    remove() { this.isConnected = false; if (this.parent) this.parent.children = this.parent.children.filter(x => x !== this); } };
  return e;
}
const els = {haltBtn: mk('button'), haltBar: mk('div'), toasts: mk('div'), secHalt: null};
const calls = [], toasts = [], modals = [];
const ctx = vm.createContext({
  $: id => els[id] || null,
  esc: s => String(s ?? '').replace(/&/g,'&amp;').replace(/</g,'&lt;').replace(/>/g,'&gt;').replace(/"/g,'&quot;'),
  fmtDate: s => s, console, encodeURIComponent,
  UI: {toast(m, k) { toasts.push([m, k]); }, modal(t, b, ok) { modals.push([t, b, ok]); }, confirm(){}},
  State: {isSuperAdmin: true, isAdmin: true, nodes: {n1: {name: 'Узел 1'}}, settings: {security: {notify: {danger_toast: true}}}},
  document: {createElement: mk},
  localStorage: {getItem(){return null}, setItem(){}, removeItem(){}},
  setTimeout: () => 1, clearTimeout(){},
  api: async (path, body) => { calls.push([path, body]); return path.endsWith('/halt') ? {killswitch: {active: true}, stopped: 2} : {}; },
});
vm.runInContext(fs.readFileSync('web/security.js', 'utf8'), ctx);
const Halt = vm.runInContext('Halt', ctx);
(async () => {
""" + scenario + r"""
})().catch(err => { console.error(err); process.exitCode = 1; });
"""
    result = subprocess.run([shutil.which("node"), "-e", script], cwd=ROOT, capture_output=True, text=True, encoding="utf-8", timeout=20)
    assert result.returncode == 0, result.stderr + result.stdout


def test_header_button_and_banner():
    run_js(r"""
  Halt.sync({killswitch: {active: false}});
  assert.equal(els.haltBtn.style.display, '', 'кнопка видна супер-админу');
  assert.equal(els.haltBar.hidden, true);
  assert.equal(toasts.length, 0, 'первый опрос без тоста о состоянии');
  // кнопка шапки → одно окно подтверждения → halt без пароля
  els.haltBtn.click();
  assert.equal(modals.length, 1);
  els.haltReason = {value: 'подозрение'};
  await modals[0][2]();
  assert.equal(JSON.stringify(calls[0]), JSON.stringify(['/api/security/halt', {reason: 'подозрение'}]));
  // опрос приносит включённый kill-switch: плашка с причиной (экранированной) и кнопкой «Снять»
  Halt.known = false;
  Halt.sync({killswitch: {active: true, since: '2026-11-02T10:00:00', reason: '<img src=x>', by: 'Олег'}});
  assert.equal(els.haltBar.hidden, false);
  assert.match(els.haltBar.innerHTML, /остановлено/);
  assert.match(els.haltBar.innerHTML, /&lt;img src=x&gt;/);
  assert.doesNotMatch(els.haltBar.innerHTML, /<img/);
  assert.equal(els.haltBtn.style.display, 'none');
  assert.ok(toasts.some(t => /Kill-switch включён/.test(t[0])));
  const resume = els.haltBar.querySelector('[data-act="resume"]');
  assert.ok(resume && resume.listeners.click.length === 1, 'Снять — через addEventListener');
  resume.click(); await new Promise(r => setImmediate(r));
  assert.equal(calls.at(-1)[0], '/api/security/resume');
  // не супер-админ: плашка есть, кнопки «Снять» нет
  ctx.State.isSuperAdmin = false;
  Halt.sync({killswitch: {active: true, since: 's2'}});
  assert.equal(els.haltBar.hidden, false);
  assert.equal(els.haltBar.querySelector('[data-act="resume"]'), null);
  assert.equal(els.haltBtn.style.display, 'none');
  Halt.sync({killswitch: {active: false}});
  assert.equal(els.haltBar.hidden, true);
  assert.ok(toasts.some(t => /снят/.test(t[0])));
""")


def test_danger_toasts_grouped_with_actions():
    run_js(r"""
  assert.equal(Halt.query(), '');
  const ev = {id: 'd5', seq: 5, count: 1, channel: 'terminal', kind: 'человек', who: 'Олег', role: 'super_admin', node: 'n1',
              action: 'shell', sha: 'abcdef123456', len: 12, result: 'ok'};
  Halt.sync({killswitch: {active: false}, danger: {cursor: 5, items: [ev]}});
  assert.equal(Halt.query(), '?danger_after=5');
  assert.equal(els.toasts.children.length, 1);
  const t = els.toasts.children[0];
  assert.match(t.querySelector('.dt-d').textContent, /Узел 1 · shell · #abcdef123456/);
  Halt.sync({killswitch: {active: false}, danger: {cursor: 7, items: [Object.assign({}, ev, {seq: 7, count: 3})]}});
  assert.equal(els.toasts.children.length, 1, 'та же группа — тот же тост');
  assert.equal(t.querySelector('.dt-n').textContent, '×3');
  t.querySelector('[data-act="node"]').click(); await new Promise(r => setImmediate(r));
  assert.equal(JSON.stringify(calls.at(-1)), JSON.stringify(['/api/security/node_off', {node_key: 'n1'}]));
  t.querySelector('[data-act="halt"]').click();
  assert.equal(modals.length, 1, '«Остановить всё» — то же подтверждение, что и в шапке');
  // событие на хабе (узла нет в реестре) — без кнопки отзыва
  Halt.sync({killswitch: {active: false}, danger: {cursor: 8, items: [Object.assign({}, ev, {id: 'd8', seq: 8, node: 'hub', channel: 'code'})]}});
  assert.equal(els.toasts.children.length, 2);
  assert.equal(els.toasts.children[1].querySelector('[data-act="node"]'), null);
  t.querySelector('[data-act="close"]').click();
  assert.equal(els.toasts.children.length, 1);
  // тосты выключены настройкой — курсор сбрасывается, при включении старые не всплывут
  Halt.sync({killswitch: {active: false}});
  assert.equal(Halt.query(), '');
""")


def test_no_inline_handlers_and_polling_wired():
    sec = (ROOT / "web" / "security.js").read_text(encoding="utf-8")
    halt = sec[sec.index("const Halt = {"):sec.index("// Settings → Security")]
    assert "onclick" not in halt and "addEventListener" in halt
    html = (ROOT / "web" / "index.html").read_text(encoding="utf-8")
    btn = re.search(r'<button[^>]*id="haltBtn"[^>]*>', html).group(0)
    assert "onclick" not in btn
    assert 'id="haltBar"' in html
    app = (ROOT / "web" / "app.js").read_text(encoding="utf-8")
    assert "Halt.query()" in app and "Halt.sync(s)" in app
    assert "halt-bar" in (ROOT / "web" / "mobile.css").read_text(encoding="utf-8")
