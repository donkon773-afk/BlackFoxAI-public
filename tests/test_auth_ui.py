"""Запоздалый отказ старой сессии не открывает вход поверх новой."""
import shutil
import subprocess
from pathlib import Path

import pytest


@pytest.mark.skipif(not shutil.which("node"), reason="Node required for frontend regression")
def test_auth_required_rechecks_session_after_status_refresh():
    root = Path(__file__).resolve().parent.parent
    script = r"""
const fs = require('node:fs'), vm = require('node:vm'), assert = require('node:assert/strict');
const ctx = vm.createContext({localStorage: {setItem(){}, removeItem(){}}});
vm.runInContext(fs.readFileSync('web/security.js', 'utf8'), ctx);
const Auth = vm.runInContext('Auth', ctx);
(async () => {
  let shown = 0, finish;
  Auth.show = () => { shown++; };
  Auth.token = 'expired';
  Auth.refreshStatus = () => new Promise(resolve => { finish = resolve; });
  const rejection = Auth.required('expired');
  assert.equal(Auth.token, null);
  // Login completes while the old request is still refreshing auth status.
  Auth.save('new-session');
  finish({enabled: true, authenticated: false});
  await rejection;
  assert.equal(shown, 0, 'stale status must not open another password overlay');
  assert.equal(Auth.token, 'new-session');
  await Auth.required('expired');
  assert.equal(Auth.token, 'new-session', 'stale 401 must not clear a new session');
  // A real expired session still prompts for login.
  Auth.refreshStatus = async () => ({enabled: true, authenticated: false});
  await Auth.required('new-session');
  assert.equal(shown, 1);
  assert.equal(Auth.token, null);
})().catch(err => { console.error(err); process.exitCode = 1; });
"""
    result = subprocess.run([shutil.which("node"), "-e", script], cwd=root,
                            capture_output=True, text=True, encoding="utf-8", timeout=15)
    assert result.returncode == 0, result.stderr


@pytest.mark.skipif(not shutil.which("node"), reason="Node required for frontend regression")
def test_sky_recovers_when_initial_tab_load_precedes_login():
    root = Path(__file__).resolve().parent.parent
    script = r"""
const fs = require('node:fs'), vm = require('node:vm'), assert = require('node:assert/strict');
let authorized = false, rendered = 0;
const wrap = {innerHTML:''};
const ctx = vm.createContext({
  $: () => wrap, esc: s => s, UI: {tab:'sky'},
  clearInterval(){}, setInterval(){return 1;},
  api: async path => {
    if (!authorized) throw new Error('login required');
    if (path.includes('/status')) return {settings:{agents:[]}, status:{agents:[]}};
    if (path.includes('/desk')) return {requests:[]};
    return {entries:[]};
  },
});
vm.runInContext(fs.readFileSync('web/sky.js', 'utf8'), ctx);
const Sky = vm.runInContext('Sky', ctx);
Sky.render = () => {rendered++;};
(async () => {
  await Sky.open();
  assert.match(wrap.innerHTML, /login required/);
  assert.equal(rendered, 0);
  authorized = true;
  await Sky.refreshLive();
  assert.equal(rendered, 1, 'Sky must reload after login without changing tabs');
  assert.ok(Sky.draft);
})().catch(err => {console.error(err); process.exitCode = 1;});
"""
    result = subprocess.run([shutil.which("node"), "-e", script], cwd=root,
                            capture_output=True, text=True, encoding="utf-8", timeout=15)
    assert result.returncode == 0, result.stderr


@pytest.mark.skipif(not shutil.which("node"), reason="Node required for frontend regression")
def test_csrf_header_and_cookie_credentials():
    """Bastion Э1: Auth.headers() и BlackFoxEmbed.headers() несут X-BF-CSRF своей сессии; api() шлёт cookie (same-origin),
    на 503 setup_required открывает окно первичной настройки; выход стирает и токен, и CSRF."""
    root = Path(__file__).resolve().parent.parent
    script = r"""
const fs = require('node:fs'), vm = require('node:vm'), assert = require('node:assert/strict');
const store = {};
const ls = {getItem: k => (k in store ? store[k] : null), setItem: (k, v) => { store[k] = String(v); }, removeItem: k => { delete store[k]; }};
const sent = [];
let reply = {status: 200, body: {ok: 1}};
const ctx = vm.createContext({localStorage: ls, window: {}, document: {getElementById: () => null}, crypto: {}, navigator: {}, screen: {},
  fetch: async (path, opts) => { sent.push({path, opts}); return {ok: reply.status < 400, status: reply.status, json: async () => reply.body}; }});
vm.runInContext(fs.readFileSync('web/app.js', 'utf8').split('const $ = ')[0], ctx);
vm.runInContext(fs.readFileSync('web/security.js', 'utf8') + '\nthis.Auth = Auth;', ctx);
vm.runInContext(fs.readFileSync('web/neurolab.js', 'utf8'), ctx);
const Auth = ctx.Auth;
(async () => {
  Auth.save('tok-1', 'csrf-1');
  const plain = o => JSON.stringify(o);          // объекты из контекста vm — сравниваем по JSON
  assert.equal(plain(Auth.headers()), plain({'X-BF-Auth': 'tok-1', 'X-BF-CSRF': 'csrf-1'}));
  assert.equal(store['bf.csrf'], 'csrf-1');
  assert.equal(ctx.window.BlackFoxEmbed.headers()['X-BF-CSRF'], 'csrf-1');
  await vm.runInContext('api("/api/threads/create", {title: "x"})', ctx);
  assert.equal(sent[0].opts.credentials, 'same-origin');
  assert.equal(sent[0].opts.headers['X-BF-CSRF'], 'csrf-1');
  assert.equal(sent[0].opts.headers['X-BF-Auth'], 'tok-1');
  // старая вкладка без CSRF получает его опросом /api/state (you.csrf)
  Auth.load(); Auth.setCsrf('csrf-2'); assert.equal(Auth.headers()['X-BF-CSRF'], 'csrf-2');
  // хаб ждёт первичной настройки — окно с объяснением, а не «нет связи»
  let setup = 0; Auth.setupRequired = async () => { setup++; };
  reply = {status: 503, body: {error: 'setup_required', message: 'Хаб ждёт первичной настройки'}};
  await assert.rejects(vm.runInContext('api("/api/state")', ctx), /первичной настройки/);
  assert.equal(setup, 1);
  Auth.save(null);
  assert.equal(plain(Auth.headers()), '{}');
  assert.equal(store['bf.csrf'], undefined);
})().catch(err => { console.error(err); process.exitCode = 1; });
"""
    result = subprocess.run([shutil.which("node"), "-e", script], cwd=root,
                            capture_output=True, text=True, encoding="utf-8", timeout=15)
    assert result.returncode == 0, result.stderr


def test_setup_form_asks_code_and_owner_password():
    """Окно первичной настройки (Э1): код BFS-… и пароль супер-админа; удалённым — объяснение, а не форма."""
    root = Path(__file__).resolve().parent.parent
    js = (root / "web" / "security.js").read_text(encoding="utf-8")
    assert 'id="auSetupCode"' in js and "BFS-XXXX-XXXX" in js
    assert '{ code, password: a, user_password: u }' in js
    assert "Хаб ждёт первичной настройки" in js
    assert 'value="false"' not in js.split("Вход обязателен", 1)[1].split("</div>", 1)[0], "вход больше не выключается из интерфейса"
    html = (root / "web" / "index.html").read_text(encoding="utf-8")
    assert 'id="enforceBar"' in html
    assert "Опасные действия уже сейчас доступны после входа владельца, без входа — только чаты" in js
