"""Ревью Э0, интерфейс: окно повторного пароля (Auth.stepup) не затирает открытое окно, а лента «Терминала»
не показывает admin кнопки подтверждения (/api/tools/approve — только супер-админу).

«Установить агент» открывает окно с #agent-cmds и внутри него вызывает маршрут со step-up: после пароля (или отмены)
прежнее окно возвращается теми же узлами, и команда установки пишется в видимый элемент, а не в отсоединённый.
"""
import shutil
import subprocess
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parent.parent


def run_js(scenario):
    script = r"""
const fs = require('node:fs'), vm = require('node:vm'), assert = require('node:assert/strict');
function mk(tag) {
  const e = {tag, kids: [], parent: null, _cls: new Set(), textContent: '', _html: '', value: '',
    get firstChild() { return this.kids[0] || null; },
    appendChild(c) {
      if (c.isFrag) { while (c.kids.length) this.appendChild(c.kids[0]); return c; }
      if (c.parent) c.parent.kids = c.parent.kids.filter(x => x !== c);
      this.kids.push(c); c.parent = this; return c;
    },
    set innerHTML(v) { this._html = String(v); this.kids.forEach(k => k.parent = null); this.kids = []; },
    get innerHTML() { return this._html; },
    addEventListener() {}, focus() {} };
  e.classList = {add: c => e._cls.add(c), remove: c => e._cls.delete(c), contains: c => e._cls.has(c),
                 toggle: (c, on) => on ? e._cls.add(c) : e._cls.delete(c)};
  return e;
}
const els = {modal: mk('modal'), modalTitle: mk('t'), modalBox: mk('box'), modalBody: mk('body'), modalFoot: mk('foot'),
             stepupPass: {value: 'pw'}, stepupErr: mk('err')};
let ok = null;
const calls = [];
const UI = {
  modal(t, body, onOk) { els.modalTitle.textContent = t; els.modalBody.innerHTML = body; els.modalBody.appendChild(mk('stepup-input'));
                         els.modalFoot.innerHTML = '<ok>'; els.modal.classList.add('open'); ok = onOk; },
  closeModal() { els.modal.classList.remove('open'); }, toast() {}, confirm() {},
};
const ctx = vm.createContext({
  $: id => els[id] || null, esc: s => String(s ?? ''), fmtDate: s => s, console, encodeURIComponent, UI,
  State: {isSuperAdmin: true, isAdmin: true, nodes: {}, settings: {}},
  document: {createElement: mk, createDocumentFragment: () => Object.assign(mk('frag'), {isFrag: true})},
  localStorage: {getItem() { return null; }, setItem() {}, removeItem() {}},
  setTimeout: () => 1, clearTimeout() {},
  api: async (path, body) => { calls.push(path); if (path === '/api/auth/stepup' && body.password !== 'pw') throw new Error('неверный пароль'); return {}; },
});
vm.runInContext(fs.readFileSync('web/security.js', 'utf8'), ctx);
const Auth = vm.runInContext('Auth', ctx);
function openInstall() {
  els.modalTitle.textContent = '📡 Установка агента';
  const box = mk('agent-cmds'), close = mk('close');
  els.modalBody.appendChild(box); els.modalFoot.appendChild(close); els.modal.classList.add('open');
  return {box, close};
}
(async () => {
""" + scenario + r"""
})().catch(err => { console.error(err); process.exitCode = 1; });
"""
    result = subprocess.run([shutil.which("node"), "-e", script], cwd=ROOT, capture_output=True, text=True, encoding="utf-8", timeout=20)
    assert result.returncode == 0, result.stderr + result.stdout


needs_node = pytest.mark.skipif(not shutil.which("node"), reason="Node required for frontend regression")


@needs_node
def test_stepup_restores_open_modal_after_password():
    run_js(r"""
  const {box, close} = openInstall();
  const p = Auth.stepup('ключ установки');
  assert.notEqual(els.modalBody.kids[0], box, 'поверх — окно пароля');
  assert.equal(await ok(), true, 'окно пароля само решает, что показать дальше');
  await p;
  assert.equal(els.modalBody.kids[0], box, 'прежнее окно вернулось теми же узлами');
  assert.equal(els.modalFoot.kids[0], close);
  assert.equal(els.modalTitle.textContent, '📡 Установка агента');
  assert.ok(els.modal.classList.contains('open'));
  assert.deepEqual(calls, ['/api/auth/stepup']);
  box.innerHTML = 'irm …';                                   // результат пишется в видимый элемент
  assert.equal(els.modalBody.kids[0].innerHTML, 'irm …');
""")


@needs_node
def test_stepup_cancel_restores_and_rejects():
    run_js(r"""
  const {box} = openInstall();
  const p = Auth.stepup('x');
  UI.closeModal();
  await assert.rejects(p, /пароль супер-админа/);
  assert.equal(els.modalBody.kids[0], box);
  assert.ok(els.modal.classList.contains('open'), 'прежнее окно не закрыто — в нём появится ошибка вызывающего');
  UI.closeModal();                                            // обычное закрытие снова работает
  assert.ok(!els.modal.classList.contains('open'));
""")


@needs_node
def test_stepup_without_prior_modal_closes():
    run_js(r"""
  const p = Auth.stepup('x');
  els.stepupPass.value = 'плохой';
  assert.equal(await ok(), true, 'неверный пароль — окно остаётся');
  assert.ok(els.modal.classList.contains('open'));
  els.stepupPass.value = 'pw';
  await ok(); await p;
  assert.ok(!els.modal.classList.contains('open'));
""")


def test_terminal_feed_approve_buttons_only_for_super_admin():
    js = (ROOT / "web" / "terminal.js").read_text(encoding="utf-8")
    body = js.split("  approve(e) {", 1)[1].split("\n  },", 1)[0]
    head = body.split('data-act="approve"', 1)[0]           # до первой кнопки «Выполнить»
    assert "if (!this.isSuper())" in head and "ждёт подтверждения супер-админа" in head, body
