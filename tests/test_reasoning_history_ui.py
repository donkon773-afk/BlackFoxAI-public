"""Reasoning history isolation, live updates, and safe text rendering."""
import shutil
import subprocess
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parent.parent
pytestmark = pytest.mark.skipif(not shutil.which("node"), reason="Node required for UI regression")


def test_reasoning_history_behaviour():
    script = r"""
const fs = require('node:fs'), vm = require('node:vm'), assert = require('node:assert/strict');
const listeners = {}, elements = new Map();
class Element {
  constructor(tag = 'div') {
    this.tagName = tag; this.children = []; this.parentElement = null; this.hidden = false;
    this.textContent = ''; this.className = ''; this.attrs = {}; this.classes = new Set();
    this.classList = {remove: c => this.classes.delete(c), toggle: (c, on) => on ? this.classes.add(c) : this.classes.delete(c)};
  }
  get firstElementChild() { return this.children[0] || null; }
  get previousElementSibling() { const a = this.parentElement?.children || []; return a[a.indexOf(this) - 1] || null; }
  get nextElementSibling() { const a = this.parentElement?.children || []; return a[a.indexOf(this) + 1] || null; }
  append(...nodes) { for (const node of nodes) this.insertBefore(node, null); }
  insertBefore(node, before) { node.remove(); let index = before ? this.children.indexOf(before) : this.children.length; this.children.splice(index, 0, node); node.parentElement = this; }
  remove() { if (this.parentElement) { const a = this.parentElement.children; a.splice(a.indexOf(this), 1); this.parentElement = null; } }
  replaceChildren(...nodes) { for (const node of [...this.children]) node.remove(); this.append(...nodes); }
  querySelector(selector) { return this.children.find(node => '.' + node.className === selector) || null; }
  setAttribute(key, value) { this.attrs[key] = value; }
  contains(node) { return node === this || this.children.some(child => child.contains(node)); }
  focus() { document.activeElement = this; for (const fn of listeners.focusin || []) fn({target: this}); }
}
const el = id => { if (!elements.has(id)) elements.set(id, new Element()); return elements.get(id); };
const document = {activeElement: null, createElement: tag => new Element(tag), addEventListener: (event, fn) => (listeners[event] ||= []).push(fn)};
const ctx = vm.createContext({$: el, document, State: {currentThreadId: 'one', thread: null, ui: {reasoning: false}}});
const panel = el('reasoningHistory'); panel.hidden = true;
panel.append(el('reasoningHistoryClose'), el('reasoningHistoryList'));
vm.runInContext(fs.readFileSync('web/reasoning_history.js', 'utf8'), ctx);
const history = vm.runInContext('ReasoningHistory', ctx);
const first = {id: 'one', messages: [{id: 'a', node_name: '<script>bad</script>', model: 'Qwen', status: 'done', reasoning: '<img src=x onerror=bad()>old'},
  {id: 'b', node_name: 'Mac', model: 'Qwen', status: 'streaming', reasoning: 'new'}]};
ctx.State.thread = first;
history.update(first);
assert.equal(el('reasoningHistoryCount').textContent, '2');
assert.equal(el('reasoningHistoryList').children.length, 0, 'closed panel avoids rendering long reasoning');
history.toggle();
assert.equal(panel.hidden, false); assert.equal(el('btnReasoningHistory').attrs['aria-expanded'], 'true');
assert.equal(document.activeElement, el('reasoningHistoryClose'));
assert.equal(history.entries.get('a').text.textContent, '<img src=x onerror=bad()>old');
assert.equal(history.entries.get('a').text.children.length, 0, 'reasoning is plain text');
assert.equal(history.entries.get('a').title.textContent, '<script>bad</script> · Qwen');
assert.equal(el('reasoningHistoryList').firstElementChild, history.entries.get('b').item, 'newest first');
const item = history.entries.get('b').item; item.open = false;
first.messages[1].reasoning = 'a longer streamed thought'; history.update(first);
assert.equal(history.entries.get('b').item, item, 'streaming retains the existing DOM and disclosure state');
assert.equal(item.open, false); assert.equal(history.entries.get('b').text.textContent, 'a longer streamed thought');
first.messages.shift(); history.update(first); assert.equal(history.entries.has('a'), false, 'deleted messages disappear');
for (const fn of listeners.keydown) fn({key: 'Escape', preventDefault(){}});
assert.equal(panel.hidden, true); assert.equal(document.activeElement, el('btnReasoningHistory'));
history.toggle();
for (const fn of listeners.pointerdown) fn({target: new Element()});
assert.equal(panel.hidden, true, 'outside click closes');
history.toggle();
for (const fn of listeners.focusin) fn({target: new Element()});
assert.equal(panel.hidden, true, 'keyboard focus leaving closes');
ctx.State.currentThreadId = 'two'; history.reset();
history.update(first); history.toggle();
assert.equal(panel.hidden, true); assert.equal(el('reasoningHistoryCount').textContent, '0', 'stale thread response is ignored');
const second = {id:'two', messages:[]}; ctx.State.thread = second; history.update(second); history.toggle();
assert.equal(history.entries.size, 0); assert.match(el('reasoningHistoryList').firstElementChild.textContent, /пока нет/);
second.messages.push({id:'c', discussion:[{reasoning:'council thought', node_name:'Worker', status:'done'}]}); history.update(second);
assert.equal(el('reasoningHistoryCount').textContent, '1'); assert.equal(history.entries.get('c:discussion:0').text.textContent, 'council thought');
"""
    result = subprocess.run([shutil.which("node"), "-e", script], cwd=ROOT,
                            capture_output=True, text=True, encoding="utf-8", timeout=20)
    assert result.returncode == 0, result.stderr + result.stdout


def test_chat_moves_reasoning_out_of_message_flow():
    app = (ROOT / "web/app.js").read_text(encoding="utf-8")
    assert 'class="reasoning" data-k="r"' not in app
    assert "ReasoningHistory.update(t)" in app
    assert "ReasoningHistory.reset()" in app
    index = (ROOT / "web/index.html").read_text(encoding="utf-8")
    assert 'aria-controls="reasoningHistory"' in index
    assert '/reasoning_history.js?' in index
    assert '"/reasoning_history.js"' in (ROOT / "web/sw.js").read_text(encoding="utf-8")
