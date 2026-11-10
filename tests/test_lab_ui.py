"""UI tests for test-lab AML configuration (web/lab.js)."""
import shutil
import subprocess
from pathlib import Path
import pytest


@pytest.mark.skipif(not shutil.which("node"), reason="Node required for frontend regression")
def test_lab_ui_moderator_sum_chars_and_fixed_drafts():
    root = Path(__file__).resolve().parent.parent
    script = r"""
const fs = require('node:fs'), vm = require('node:vm'), assert = require('node:assert/strict');
const els = {
  targetNode: { value: 'pc' },
  planSummary: { textContent: '' },
  'panel-lab': { innerHTML: '' },
};
const ctx = vm.createContext({
  $: id => els[id] || { innerHTML: '', textContent: '', style: {} },
  esc: s => s,
  document: {
    body: { classList: { toggle() {} } },
    querySelectorAll: () => []
  },
  State: {
    nodeList: () => [
      { key: 'pc', name: 'PC', enabled: true, status: 'online', avatar: '🖥️', color: '#888' },
      { key: 'laptop', name: 'Laptop', enabled: true, status: 'online', avatar: '💻', color: '#999' },
      { key: 'mac', name: 'Mac', enabled: true, status: 'online', avatar: '🍏', color: '#aaa' }
    ],
    nodes: {
      pc: { name: 'PC', avatar: '🖥️', color: '#888' },
      laptop: { name: 'Laptop', avatar: '💻', color: '#999' },
      mac: { name: 'Mac', avatar: '🍏', color: '#aaa' }
    }
  },
  Chat: {
    councilDraft: null,
    saveMeta(meta) { this.saved = meta; }
  },
  setTimeout: fn => { fn(); return 1; },
  clearTimeout: () => {}
});

vm.runInContext(fs.readFileSync('web/lab.js', 'utf8'), ctx);
const Lab = vm.runInContext('Lab', ctx);
const Chat = vm.runInContext('Chat', ctx);

const plain = obj => JSON.parse(JSON.stringify(obj));

// 1. sum_chars default is 400
assert.equal(Lab.DEFAULTS.sum_chars, 400, 'sum_chars default must be 400');

// 2. ensureDrafts: moderator separate from council nodes
Lab.ensureDrafts();
assert.equal(Chat.councilDraft.moderator, 'pc');
assert.deepEqual(plain(Chat.councilDraft.nodes), ['laptop', 'mac'], 'moderator must not be in councilDraft.nodes');

// 3. toggleNode cannot add moderator as participant
Lab.toggleNode('pc');
assert.deepEqual(plain(Chat.councilDraft.nodes), ['laptop', 'mac'], 'moderator cannot be added to participants');

// 4. toggleNode toggles other nodes while keeping canonical order
Lab.toggleNode('mac');
assert.deepEqual(plain(Chat.councilDraft.nodes), ['laptop']);
Lab.toggleNode('mac');
assert.deepEqual(plain(Chat.councilDraft.nodes), ['laptop', 'mac']);

// 5. setModerator restores previous moderator to participants and preserves valid quorum (>=2 nodes)
Lab.setModerator('mac');
assert.equal(Chat.councilDraft.moderator, 'mac');
assert.deepEqual(plain(Chat.councilDraft.nodes), ['pc', 'laptop'], 'former moderator must be restored to participants');
assert.ok(Chat.councilDraft.nodes.length >= 2, 'composition must have at least 2 participants');

// Switch moderator back to pc
Lab.setModerator('pc');
assert.equal(Chat.councilDraft.moderator, 'pc');
assert.deepEqual(plain(Chat.councilDraft.nodes), ['laptop', 'mac']);

// 6. fixed_drafts: bound to nodes and slots, preserved in canonical order
assert.equal(Lab.draft.fixed_drafts, null);
Lab.setFixedDraft('laptop', 'Текст для laptop');
Lab.setFixedDraft('mac', 'Текст для mac');
assert.equal(Lab.draft.fixed_drafts.laptop, 'Текст для laptop');
assert.equal(Lab.draft.fixed_drafts.D1, 'Текст для laptop');
assert.equal(Lab.draft.fixed_drafts.mac, 'Текст для mac');
assert.equal(Lab.draft.fixed_drafts.D2, 'Текст для mac');

// Toggle laptop off and back on: order must remain canonical ['laptop', 'mac'] and not flip
Lab.toggleNode('laptop');
assert.deepEqual(plain(Chat.councilDraft.nodes), ['mac']);
assert.equal(Lab.draft.fixed_drafts.mac, 'Текст для mac');
assert.equal(Lab.draft.fixed_drafts.D1, 'Текст для mac'); // now mac is slot D1

Lab.toggleNode('laptop');
assert.deepEqual(plain(Chat.councilDraft.nodes), ['laptop', 'mac'], 'order must remain canonical [laptop, mac]');

const s = Lab.summary();
assert.ok(s.includes('модератор 🖥️'), 'summary must include moderator: ' + s);
assert.ok(s.includes('📝 фикс. черновики'), 'summary must include fixed drafts indicator: ' + s);

// 7. clearing one draft then clearing all
Lab.setFixedDraft('laptop', '');
assert.equal(Lab.draft.fixed_drafts.laptop, undefined);
assert.equal(Lab.draft.fixed_drafts.mac, 'Текст для mac');
Lab.clearFixedDrafts();
assert.equal(Lab.draft.fixed_drafts, null);

// 8. renderPanel renders panel-lab with fixed drafts section and moderator select
Lab.renderPanel();
assert.ok(els['panel-lab'].innerHTML.includes('Фиксированные черновики (D1/D2 вручную)'));
assert.ok(els['panel-lab'].innerHTML.includes('value="400"'));

console.log('All Lab UI checks passed successfully!');
"""
    result = subprocess.run([shutil.which("node"), "-e", script], cwd=root,
                            capture_output=True, text=True, encoding="utf-8", timeout=15)
    assert result.returncode == 0, result.stderr


def test_hub_serves_updated_lab_js_and_sw(hub):
    """Isolated copy of hub serves updated lab.js and service worker."""
    client = hub["anon"]
    st, body = client.call("/lab.js", raw=True)
    assert st == 200
    text = body.decode("utf-8")
    assert "sum_chars: 400" in text
    assert "setModerator(" in text
    assert "setFixedDraft(" in text
    assert "syncFixedDrafts(" in text
    assert "Фиксированные черновики (D1/D2 вручную)" in text

    st_sw, body_sw = client.call("/sw.js", raw=True)
    assert st_sw == 200
    text_sw = body_sw.decode("utf-8")
    assert "blackfox-shell-v" in text_sw
