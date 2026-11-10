"""Ревью C7/C8, интерфейс повторного пароля.

* api() (web/app.js) узнаёт stepup_required по error на любом коде: на 403 — окно пароля и один повтор, сессия не
  сбрасывается; обычный 401 по-прежнему ведёт ко входу.
* «🔐 Подтвердить пароль» (web/security.js → Stepup): кнопка в шапке видна только супер-админу при включённом входе,
  после пароля показывает «до ЧЧ:ММ» по stepup_left_s хаба; карточка в «Безопасности» с той же кнопкой.
* window.BlackFoxEmbed.stepup (web/neurolab.js) — то же окно для площадки NeuroLaB во фрейме.
* NeuroLab.guard (web/neurolab.js): площадка сама окна не открывает и на 403 stepup_required показала бы только код —
  её запрос с таким ответом хаб перехватывает: окно пароля и один повтор; отмена — исходный ответ площадке.
"""
import json
import re
import shutil
import subprocess
from pathlib import Path

import pytest

pytestmark = pytest.mark.skipif(not shutil.which("node"), reason="Node required for frontend regression")

ROOT = Path(__file__).resolve().parent.parent


def api_source():
    js = (ROOT / "web" / "app.js").read_text(encoding="utf-8")
    m = re.search(r"\nasync function api\(path, body, opt\) \{.*?\n\}\r?\n", js, re.S)
    assert m, "api() не найдена в web/app.js"
    return m.group(0)


def run_js(scenario):
    script = r"""
const fs = require('node:fs'), vm = require('node:vm'), assert = require('node:assert/strict');
function mk(tag) {
  const e = {tag, style: {}, dataset: {}, textContent: '', _html: '', _q: {}, listeners: {},
    set innerHTML(v) { this._html = String(v); this._q = {}; }, get innerHTML() { return this._html; },
    querySelector(sel) {
      if (this._q[sel]) return this._q[sel];
      const m = /\[data-act="(\w+)"\]/.exec(sel);
      if (m && this._html.includes('data-act="' + m[1] + '"')) return this._q[sel] = mk('button');
      if (sel === '.bl' && this.tag === 'stepupBtn') return this._q[sel] = this._bl || (this._bl = mk('span'));
      return null;
    },
    addEventListener(ev, fn) { (this.listeners[ev] = this.listeners[ev] || []).push(fn); },
    click() { return Promise.all((this.listeners.click || []).map(f => f())); } };
  return e;
}
const els = {stepupBtn: mk('stepupBtn'), secStepup: null, stepupPass: {value: 'pw'}, stepupErr: mk('err')};
const toasts = [], calls = [];
let ok = null, stepupReply = {status: 'ok', stepup: true, stepup_left_s: 300};
const UI = {
  modal(t, body, onOk) { ok = onOk; }, closeModal() {}, toast(m, k) { toasts.push([m, k]); }, confirm() {},
};
const State = {you: {is_super_admin: true, auth_enabled: true}, get isSuperAdmin() { return !!(this.you && this.you.is_super_admin); },
               nodes: {}, settings: {}};
const window = {};
const ctx = vm.createContext({
  $: id => els[id] || null, esc: s => String(s ?? ''), fmtDate: s => s, console, encodeURIComponent, UI, State, window,
  document: {createElement: mk, createDocumentFragment: () => mk('frag'), getElementById: id => els[id] || null},
  localStorage: {getItem() { return null; }, setItem() {}, removeItem() {}},
  setTimeout: () => 1, clearTimeout() {},
  api: async (path, body) => { calls.push(path); if (body && body.password !== 'pw') throw new Error('неверный пароль'); return stepupReply; },
});
vm.runInContext(fs.readFileSync('web/security.js', 'utf8'), ctx);
vm.runInContext(fs.readFileSync('web/neurolab.js', 'utf8'), ctx);
const Stepup = vm.runInContext('Stepup', ctx);
(async () => {
""" + scenario + r"""
})().catch(err => { console.error(err); process.exitCode = 1; });
"""
    result = subprocess.run([shutil.which("node"), "-e", script], cwd=ROOT, capture_output=True, text=True, encoding="utf-8", timeout=20)
    assert result.returncode == 0, result.stderr + result.stdout


def run_api(scenario):
    script = r"""
const vm = require('node:vm'), assert = require('node:assert/strict');
const log = [];
let replies = [];
const ctx = vm.createContext({
  console, JSON,
  Client: {headers: () => ({})},
  Auth: {headers: () => ({'X-BF-Auth': 'tok'}), stepup: async (m) => log.push(['stepup', m]), required: async (t) => log.push(['required', t])},
  fetch: async (path) => { log.push(['fetch', path]); const [status, data] = replies.shift(); return {status, ok: status < 400, json: async () => data}; },
});
vm.runInContext(""" + json.dumps(api_source(), ensure_ascii=False) + r""", ctx);
(async () => {
""" + scenario + r"""
})().catch(err => { console.error(err); process.exitCode = 1; });
"""
    result = subprocess.run([shutil.which("node"), "-e", script], cwd=ROOT, capture_output=True, text=True, encoding="utf-8", timeout=20)
    assert result.returncode == 0, result.stderr + result.stdout


def test_api_403_stepup_asks_password_and_retries_once():
    run_api(r"""
  replies = [[403, {error: 'stepup_required', message: 'нужен пароль', stepup: true}], [200, {status: 'ok'}]];
  assert.deepEqual(await ctx.api('/api/terminal/exec', {}), {status: 'ok'});
  assert.deepEqual(log, [['fetch', '/api/terminal/exec'], ['stepup', 'нужен пароль'], ['fetch', '/api/terminal/exec']]);
  // повтор тоже отказан — второй раз окно не открывается, ошибка с message, вход не сбрасывается
  log.length = 0;
  replies = [[403, {error: 'stepup_required', message: 'нужен пароль'}], [403, {error: 'stepup_required', message: 'снова'}]];
  await assert.rejects(ctx.api('/api/x', {}), /снова/);
  assert.equal(log.filter(x => x[0] === 'stepup').length, 1);
  assert.ok(!log.some(x => x[0] === 'required'), 'stepup_required не сбрасывает вход');
""")


def test_api_old_hub_401_stepup_and_plain_401():
    run_api(r"""
  replies = [[401, {error: 'stepup_required', message: 'старый хаб'}], [200, {ok: 1}]];
  assert.deepEqual(await ctx.api('/api/x', {}), {ok: 1});
  assert.ok(!log.some(x => x[0] === 'required'));
  log.length = 0;
  replies = [[401, {error: 'Требуется вход', auth_required: true}]];
  await assert.rejects(ctx.api('/api/x'), /Требуется вход/);
  assert.deepEqual(log[1], ['required', 'tok']);
""")


def test_header_button_visibility():
    run_js(r"""
  Stepup.sync({you: {is_super_admin: true, auth_enabled: true, stepup_left_s: 0, stepup_until: ''}});
  assert.equal(els.stepupBtn.style.display, '', 'супер-админу при включённом входе — видна');
  assert.equal(els.stepupBtn._bl.textContent, ' Подтвердить пароль');
  for (const you of [{is_super_admin: false, auth_enabled: true}, {is_super_admin: true, auth_enabled: false}]) {
    State.you = you;
    Stepup.sync({you});
    assert.equal(els.stepupBtn.style.display, 'none', JSON.stringify(you));
  }
""")


def test_header_button_confirms_and_shows_until():
    run_js(r"""
  Stepup.sync({you: State.you});
  const p = els.stepupBtn.click();                 // кнопка → окно пароля хаба
  assert.ok(ok, 'открыто окно пароля');
  await ok(); await p;
  assert.deepEqual(calls, ['/api/auth/stepup']);
  assert.ok(Stepup.remaining() >= 299, Stepup.remaining());
  assert.match(els.stepupBtn._bl.textContent, /^ до \d\d:\d\d$/);
  assert.match(els.stepupBtn.title, /действует до \d\d:\d\d/);
  assert.ok(toasts.some(([m, k]) => /Пароль подтверждён до \d\d:\d\d/.test(m) && k === 'ok'), JSON.stringify(toasts));
  // опрос приносит истёкший повторный пароль — кнопка снова зовёт подтвердить
  Stepup.sync({you: {is_super_admin: true, auth_enabled: true, stepup_left_s: 0}});
  assert.equal(els.stepupBtn._bl.textContent, ' Подтвердить пароль');
""")


def test_security_card_has_confirm_button():
    run_js(r"""
  els.secStepup = mk('card');
  Stepup.note({stepup_left_s: 0});
  assert.match(els.secStepup.innerHTML, /🔐 Подтвердить пароль \(5 мин\)/);
  assert.match(els.secStepup.innerHTML, /не подтверждён/);
  const b = els.secStepup.querySelector('[data-act="stepup"]');
  const p = b.click();
  await ok(); await p;
  assert.match(els.secStepup.innerHTML, /пароль подтверждён до \d\d:\d\d/);
""")


def test_embed_stepup_for_neurolab_frame():
    run_js(r"""
  const E = window.BlackFoxEmbed;
  assert.equal(typeof E.stepup, 'function');
  assert.ok(Object.isFrozen(E));
  const p = E.stepup('исполнение на площадке');
  await ok();
  const r = await p;
  assert.equal(r.stepup, true);
  assert.ok(r.stepup_left_s >= 299);
  // вход выключен — пароль не нужен, окна нет
  ok = null; State.you = {is_super_admin: true, auth_enabled: false};
  assert.deepEqual(JSON.parse(JSON.stringify(await E.stepup('x'))), {stepup: false, stepup_left_s: 0});
  assert.equal(ok, null);
  // не супер-админ — отказ
  State.you = {is_super_admin: false, auth_enabled: true};
  await assert.rejects(E.stepup('x'), /только супер-админ/);
""")


def test_neurolab_frame_stepup_guard():
    """Ревью C8: подсказка доходит до пользователя площадки — окно пароля открывает хаб, запрос повторяется один раз."""
    run_js(r"""
  const NL = vm.runInContext('NeuroLab', ctx);
  const sent = [];
  let replies = [];
  const resp = (status, data) => ({status, ok: status < 400, clone() { return {json: async () => data}; }});
  const w = {fetch: async (url, init) => { sent.push([url, init && init.body]); return resp(...replies.shift()); }};
  const modal = async () => { for (let i = 0; i < 100 && !ok; i++) await new Promise(r => setImmediate(r)); assert.ok(ok, 'окно пароля открыто'); };
  NL.guard(w);
  const first = w.fetch;
  NL.guard(w);                                       // фрейм перезагрузился — обёртка не двойная
  assert.equal(w.fetch, first);
  assert.ok(w.fetch.bfStepup);
  // 403 stepup_required -> окно пароля хаба -> тот же запрос ещё раз
  replies = [[403, {error: 'stepup_required', message: 'нажмите 🔐', stepup: true}], [201, {id: 'run1'}]];
  let p = w.fetch('/lab/api/runs', {method: 'POST', body: '{"agent":"x"}'});
  await modal(); await ok();
  assert.equal((await p).status, 201);
  assert.deepEqual(sent, [['/lab/api/runs', '{"agent":"x"}'], ['/lab/api/runs', '{"agent":"x"}']]);
  assert.deepEqual(calls, ['/api/auth/stepup']);
  // отмена окна — площадке исходный ответ, повтора нет
  ok = null; sent.length = 0;
  replies = [[403, {error: 'stepup_required', message: 'm'}]];
  p = w.fetch('/lab/api/runs', {method: 'POST', body: '{}'});
  await modal(); UI.closeModal();
  assert.equal((await p).status, 403);
  assert.equal(sent.length, 1);
  // прочие ответы — без окна
  ok = null;
  replies = [[403, {error: 'Доступно только супер-админу'}], [200, {tasks: []}]];
  assert.equal((await w.fetch('/lab/api/runs', {method: 'POST', body: '{}'})).status, 403);
  assert.equal((await w.fetch('/lab/api/state')).status, 200);
  assert.equal(ok, null);
""")
