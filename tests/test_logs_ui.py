"""Logs survive page reload, temporary failures, and auto-refresh toggles."""
import shutil
import subprocess
from pathlib import Path

import pytest


pytestmark = pytest.mark.skipif(not shutil.which("node"), reason="Node required for frontend regression")


def run_js(scenario):
    script = r"""
const fs = require('node:fs'), vm = require('node:vm'), assert = require('node:assert/strict');
const elements = new Map(), timers = new Map();
let nextTimer = 0;
const ctx = vm.createContext({
  $: id => { if (!elements.has(id)) elements.set(id, {textContent:'', innerHTML:'', checked:true}); return elements.get(id); },
  esc: s => String(s || ''), fmtDate: s => s,
  UI: {tab:'logs', toast(){}},
  setTimeout: fn => { const id = ++nextTimer; timers.set(id, fn); return id; },
  clearTimeout: id => timers.delete(id),
  api: async () => ({cursor:5, events:[]}),
});
vm.runInContext(fs.readFileSync('web/logs.js', 'utf8'), ctx);
const Logs = vm.runInContext('Logs', ctx);
(async () => {
""" + scenario + r"""
})().catch(err => { console.error(err); process.exitCode = 1; });
"""
    root = Path(__file__).resolve().parent.parent
    result = subprocess.run([shutil.which("node"), "-e", script], cwd=root,
                            capture_output=True, text=True, encoding="utf-8", timeout=15)
    assert result.returncode == 0, result.stderr


def test_logs_retry_after_initial_request_failure():
    run_js(r"""
  let online = false;
  ctx.api = async (path, body) => {
    if (!online) throw new Error('temporary outage');
    return body.after === null ? {cursor:5, events:[]} :
      {cursor:6, events:[{event:'test_message', detail:'synthetic', comment:{cat:'msg',label:'test'}}]};
  };
  await Logs.open();
  assert.equal(timers.size, 1, 'initial failure must retain a retry');
  online = true;
  await [...timers.values()][0]();
  assert.equal(Logs.cursor, 5);
  await Logs.poll();
  assert.equal(Logs.rows.length, 1);
  assert.match(elements.get('logsListMsg').innerHTML, /synthetic/);
""")


def test_logs_auto_refresh_can_be_enabled_again():
    run_js(r"""
  await Logs.open();
  elements.get('logsAuto').checked = false;
  Logs.autoChanged();
  assert.equal(timers.size, 0);
  elements.get('logsAuto').checked = true;
  await Logs.autoChanged();
  assert.equal(timers.size, 1, 'enabling auto must start polling without reopening the tab');
""")


def test_logs_concurrent_refresh_does_not_duplicate_events():
    run_js(r"""
  Logs.cursor = 5;
  let calls = 0, finish;
  ctx.api = () => { calls++; return new Promise(resolve => {finish = resolve;}); };
  const first = Logs.poll();
  const second = Logs.poll();
  assert.equal(calls, 1);
  finish({cursor:6, events:[{event:'test_message', comment:{cat:'msg',label:'test'}}]});
  await Promise.all([first, second]);
  assert.equal(Logs.rows.length, 1);
  assert.equal(timers.size, 1);
""")


def test_boot_loads_saved_login_before_opening_logs():
    run_js(r"""
  ctx.localStorage = {getItem:key => key === 'bf.auth' ? 'saved-session' : null};
  ctx.window = {addEventListener(){}};
  ctx.location = {hash:'#logs'};
  ctx.document = {getElementById:id => elements.get(id)};
  ctx.Users = {init(){}};
  vm.runInContext(fs.readFileSync('web/app.js', 'utf8'), ctx);
  vm.runInContext(fs.readFileSync('web/security.js', 'utf8'), ctx);
  const Auth = vm.runInContext('Auth', ctx), Boot = vm.runInContext('Boot', ctx);
  const UI = vm.runInContext('UI', ctx), Client = vm.runInContext('Client', ctx);
  Client.init = () => {};
  Client.deviceInfo = async () => ({});
  UI.init = () => {
    assert.equal(Auth.token, 'saved-session', 'restored tab must have saved login before its first request');
  };
  vm.runInContext('Chat.init = Chat.initAttach = Users.init = Poll.tick = () => {};', ctx);
  Auth.refreshStatus = async () => ({enabled:true, authenticated:true});
  await Boot.start();
""")
