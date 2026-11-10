"""Интерфейс Студии и md(): настоящие web/app.js и web/term_studio.js в node vm, DOM — заглушки.
Раскладку, закрепление и настоящие клики проверяет безголовый Chrome (docs/STUDIO.md), здесь — логика."""
import shutil
import subprocess
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parent.parent

pytestmark = pytest.mark.skipif(not shutil.which("node"), reason="Node required for frontend regression")

PRELUDE = r"""
const fs = require('node:fs'), vm = require('node:vm'), assert = require('node:assert/strict');
const app = fs.readFileSync('web/app.js', 'utf8');
const escLine = app.slice(app.indexOf('const esc = '), app.indexOf('\n', app.indexOf('const esc = ')));
const mdSource = app.slice(app.indexOf('function md(src'), app.indexOf('function copyCode(id, btn)'));
const els = {}, toasts = [], calls = [], made = [];
const classes = () => { const set = new Set(); return { add: (...x) => x.forEach(c => set.add(c)), remove: (...x) => x.forEach(c => set.delete(c)), contains: c => set.has(c), toggle(c, on) { if (on ?? !set.has(c)) set.add(c); else set.delete(c); } }; };
const stub = (id) => ({ id, value: '', hidden: false, disabled: false, style: { setProperty(k, v) { this[k] = v; }, removeProperty(k) { delete this[k]; } }, dataset: {}, classList: classes(), clientWidth: 1000, clientHeight: 700, scrollHeight: 0, open: false, focus() {}, blur() {}, close() { this.open = false; }, showModal() { this.open = true; }, addEventListener() {}, contains: () => false, closest: () => null, querySelector: () => null, querySelectorAll: () => [], replaceChildren() {} });
const $ = id => els[id] ||= stub(id);
class SR { constructor() { made.push(this); this.log = []; } start() { this.log.push('start'); } stop() { this.log.push('stop'); this.onend?.(); } abort() { this.log.push('abort'); this.onerror?.({ error: 'aborted' }); this.onend?.(); } }
const ctx = vm.createContext({ $, console, setTimeout, clearTimeout, Promise, Math, Node: {}, NodeFilter: { SHOW_TEXT: 4 }, CSS: { escape: x => x },
  UI: { tab: 'off', toast: (m, k) => toasts.push(m) }, Term: {}, HubWorkspace: {}, State: { isSuperAdmin: true },
  api: async (path, body) => { calls.push(body); if (ctx.refuse === body.action) throw Object.assign(new Error('отказ'), { status: 500 }); return ctx.answer?.(body) || {}; } });
ctx.window = ctx; ctx.SpeechRecognition = SR;
ctx.document = { activeElement: null, querySelector: () => null, createElement: tag => tag === 'template' ? template() : Object.assign(stub(tag), { tag, before() {} }), createTreeWalker: content => { let at = -1; return { get currentNode() { return content.texts[at]; }, nextNode() { return content.texts[++at] || null; } }; } };
// Шаблон: разбирает разметку на теги и текст, как настоящий, и знает, какой текст лежит внутри ссылки.
function template() {
  let parts = [];
  const box = {
    content: { texts: [] },
    set innerHTML(html) { let inLink = false; parts = html.split(/(<[^>]*>)/).map((data, i) => { if (i % 2) { if (/^<a[\s>]/.test(data)) inLink = true; if (data === '</a>') inLink = false; return { tag: data }; } const inside = inLink; return { data, outer: null, parentElement: { closest: () => inside ? {} : null }, replaceWith(...items) { this.outer = items; } }; }); box.content.texts = parts.filter(p => !p.tag); },
    get innerHTML() { return parts.map(p => p.tag || (p.outer ? p.outer.map(x => typeof x === 'string' ? x : `<button artifact="${x.dataset.artifact}" version="${x.dataset.version}">${x.textContent}</button>`).join('') : p.data)).join(''); },
  };
  return box;
}
vm.runInContext(escLine + '\n' + mdSource + '\n' + fs.readFileSync('web/term_studio.js', 'utf8') + '\nObject.assign(this, { md, mdHead, mdNote, mdMore, mdLong, MD_SHOW, StudioUI, StudioGraph, StudioVoice, StudioDialogs });', ctx);
const { md, mdHead, mdNote, mdMore, mdLong, MD_SHOW, StudioUI: ui, StudioGraph: graph, StudioVoice: voice, StudioDialogs: dialogs } = ctx;
Object.assign(ui, { data: { models: [{ engine: 'own:a', model: '', name: 'А', efforts: [] }], chats: [{ id: 'c', participants: [], links: [] }], projects: [], registry: { commands: [{ name: 'help', kind: 'builtin', enabled: true }] }, settings: { voice: {} } },
  chat: { id: 'c', participants: [{ id: 'x', engine: 'own:a', model: '', name: 'М', role: '' }], links: [] },
  poll: async () => {}, renderChips() {}, renderList() {}, hidePalette() {}, grow() {} });
const realDraw = graph.draw; graph.state = graph.fireCore = graph.draw = () => {}; graph.ui = voice.ui = ui;
$('stDialog').querySelector = () => stub('x');
const best = fn => { let t = 1e9; for (let i = 0; i < 3; i++) { const a = process.hrtime.bigint(); fn(); t = Math.min(t, Number(process.hrtime.bigint() - a) / 1e6); } return t; };
(async () => {
"""
POSTLUDE = "\n})().catch(e => { console.error(e); process.exit(1); });"


def node(body):
    run = subprocess.run(["node", "-e", PRELUDE + body + POSTLUDE], cwd=ROOT, capture_output=True, text=True, encoding="utf-8", timeout=60)
    assert run.returncode == 0, run.stderr


@pytest.mark.parametrize("gen", ["'a|b\\n' + ' '.repeat(n) + 'x'", "'a|b\\n' + ' '.repeat(n) + '--x'", "'['.repeat(n)", "'[x](http://a'.repeat(n / 12)", "'](http://'.repeat(n / 9)", "'` a'.repeat(n / 3)",
                                 "' *a'.repeat(n / 3)", "'**a'.repeat(n / 3)", "'| \\n'.repeat(n / 3)", "'a|b\\n|--|--\\n'.repeat(n / 11)", "'- a\\n'.repeat(n / 4)", "'```\\n'.repeat(n / 4)", "' '.repeat(n) + 'x'"])
def test_md_is_linear_on_hostile_text(gen):
    node("""const gen = n => %s;
const shown = best(() => md(gen(1e6))), one = best(() => md(gen(1e6), true)), two = best(() => md(gen(2e6), true));
assert.ok(shown <= 200, 'показ 1 МБ: ' + shown);
assert.ok(two <= one * 3.5 + 30, 'весь текст: ' + one + ' -> ' + two);
""" % gen)


def test_md_keeps_rendering_of_ordinary_text():
    node(r"""
const a = (url, text) => `<a href="${url}" target="_blank" rel="noopener">${text}</a>`;
const rows = [['| a |\n  |---|---|  \n| b |', '<table><thead><tr><th>a</th></tr></thead><tbody><tr><td>b</td></tr></tbody></table>'],
  ['| a |\n| :-- | --: |\n', '<table><thead><tr><th>a</th></tr></thead><tbody></tbody></table>'], ['a|b\n--- x', '<p>a|b<br>--- x</p>'],
  ['[a[b](http://x)', '<p>' + a('http://x', 'a[b') + '</p>'], ['[v6](http://[::1]:80/a[]=1)', '<p>' + a('http://[::1]:80/a[]=1', 'v6') + '</p>'],
  ['[](http://x)', '<p>[](' + a('http://x', 'http://x') + ')</p>'], ['[x](ftp://a)', '<p>[x](ftp://a)</p>'], ['[x](http://a b)', '<p>[x](' + a('http://a', 'http://a') + ' b)</p>'],
  ['[x](http://)', '<p>[x](http://)</p>'], ['[a] http://b.c [d](http://e)', '<p>[a] ' + a('http://b.c', 'http://b.c') + ' ' + a('http://e', 'd') + '</p>'],
  ['**ж** *к* `к` ~~з~~', '<p><strong>ж</strong> <em>к</em> <code>к</code> <del>з</del></p>'], ['# h\n- a\n- b\n\n> q', '<h1>h</h1>\n<ul><li>a</li><li>b</li></ul>\n<blockquote>q</blockquote>']];
for (const [src, want] of rows) assert.equal(md(src), want, src);
assert.equal(md(''), ''); assert.equal(md(null), '');
assert.ok(!md('обычный ответ').includes('md-cut'));
""")


def test_md_shows_one_portion_and_gives_the_rest():
    node(r"""
const line = i => 'строка ' + i, text = Array.from({ length: 45000 }, (_, i) => line(i)).join('\n');
const html = md(text);
assert.ok(html.includes('class="md-cut"') && html.includes('Показано') && html.includes(text.length.toLocaleString('ru')), html.slice(-300));
assert.ok(html.length < MD_SHOW * 1.5 && !html.includes(line(44999)));
assert.ok(md(text, true).includes(line(44999)) && !md(text, true).includes('md-cut'));
assert.equal(md('я'.repeat(MD_SHOW)).includes('md-cut'), false);
assert.equal(mdHead('a'.repeat(MD_SHOW - 1) + '\ud83d\ude00хвост').length, MD_SHOW - 1, 'пара не разрезана');
const head = mdHead(text), id = html.match(/mdMore\('(m\w+)'/)[1], pre = [], label = { textContent: '' };
const box = { firstElementChild: label, before: p => pre.push(p.textContent) }, btn = { parentElement: box, remove() { btn.gone = true; } };
ctx.document.createElement = () => ({});
for (let i = 0; i < 10 && !btn.gone; i++) mdMore(id, btn);
assert.ok(btn.gone && pre.every(p => p.length <= MD_SHOW));
assert.equal(head + pre.join(''), text);
assert.ok(label.textContent.includes('Показано ' + text.length.toLocaleString('ru')), label.textContent);
for (let i = 0; i < 70; i++) mdNote('x', 0);
assert.ok(mdLong.size <= 64);
const stale = { firstElementChild: { textContent: '' } };
mdMore('нет', { parentElement: stale });
assert.ok(stale.firstElementChild.textContent.includes('откройте сообщение заново'));
""")


def test_md_download_gives_the_whole_text():
    node(r"""
let got = null, clicked = 0, link = null;
ctx.Blob = function (parts) { got = parts.join(''); };
ctx.URL = { createObjectURL: () => 'blob:x', revokeObjectURL() {} };
ctx.setTimeout = () => 0;
ctx.document.createElement = () => (link = { click() { clicked++; } });
const text = 'строка\n'.repeat(60000), id = md(text).match(/mdSave\('(m\w+)'/)[1];
ctx.mdSave(id, { parentElement: { firstElementChild: {} } });
assert.equal(got, text);
assert.equal(clicked, 1);
assert.equal(link.href, 'blob:x');
assert.ok(link.download.endsWith('.txt'));
const stale = { firstElementChild: { textContent: '' } };
ctx.mdSave('нет', { parentElement: stale });
assert.ok(stale.firstElementChild.textContent.includes('откройте сообщение заново'));
""")


def test_artifact_button_needs_the_hub_list_and_a_text_node():
    node(r"""
const link = /<a href="[^"]*" target="_blank" rel="noopener">/;
// модель написала метку сама
let html = ui.answerHtml('[о](https://e.x/\u27e6a:ab:1:t\u27e7) и \u27e6a:ab:1:подделка\u27e7', false);
assert.ok(link.test(html) && !html.includes('<button'), html);
assert.ok(ui.answerHtml('идёт \u27e6a:ab:1:t\u27e7', true).includes('\u27e6a:ab:1:t\u27e7'));
// настоящая: название с разметкой целиком, ссылка с меткой в адресе остаётся ссылкой, внутри ссылки кнопки нет
const mark = '\u27e6a:ab:2:Отчёт **итог**\u27e7', arts = [{ mark, id: 'ab', version: 2, title: 'Отчёт **итог**' }];
html = ui.answerHtml(`до ${mark} [о](https://e.x/${mark}) [${mark}](https://a.b/c)`, false, arts);
assert.equal(html.match(/<button/g).length, 1, html);
assert.ok(html.includes('<button artifact="ab" version="2">\u25c7 Отчёт **итог** \u00b7 версия 2</button>'), html);
assert.equal(html.match(/<a href/g).length, 2, html);
assert.ok(!/[\ue000\ue001]/.test(html) && html.includes('<a href="https://e.x/" target="_blank" rel="noopener">о</a>'), html);
assert.ok(html.includes('\u25c7 Отчёт **итог** \u00b7 версия 2</a>'), html);
// заполнитель в тексте модели кнопкой не становится
assert.ok(!ui.answerHtml('\ue0000\ue001', false, arts).includes('<button'));
// длинный текст: пометка на месте и продолжение из настоящего текста
const long = mark + '\n' + 'строка\n'.repeat(60000);
html = ui.answerHtml(long, false, arts);
assert.ok(html.includes('<button artifact') && html.includes('class="md-cut"'));
const rec = [...mdLong.values()].at(-1);
assert.equal(rec.text, long);
""")


def test_speech_cleanup_is_linear():
    node(r"""
let said = null;
ctx.speechSynthesis = { cancel() {}, speak(u) { said = u.text; }, getVoices: () => [] };
ctx.SpeechSynthesisUtterance = function (t) { this.text = t; };
const t = best(() => voice.speak('\u27e6a:1:1:'.repeat(170000)));
assert.ok(t < 200, 'озвучка ' + t);
voice.speak('до \u27e6a:1:1:t\u27e7 после');
assert.ok(said.includes('Артефакт') && !said.includes('\u27e6'), said);
""")


def test_local_command_keeps_the_talk_listener():
    node(r"""
voice.talk(); const rec = made[0];
$('stInput').value = '/help';
await ui.send();
assert.ok(voice.talking && voice.rec === rec && !rec.log.includes('abort'), String(rec.log));
assert.equal($('stInput').value, '');
// та же команда голосом: слушатель уже снят, поднимается новый
rec.onresult({ results: [[{ transcript: '/help' }]], resultIndex: 0 }); voice.rec = null; rec.onend();
await ui.send(true);
assert.ok(voice.talking && voice.rec && voice.rec !== rec && made.length === 2, 'нового слушателя нет');
""")


def test_failed_chat_creation_turns_the_talk_off():
    node(r"""
ui.chat = null; ctx.refuse = 'chat_create'; voice.talk();
$('stInput').value = 'текст';
await assert.rejects(ui.send(), /отказ/);
assert.ok(!voice.talking && !voice.rec && !ui.sending && !$('stTalk').classList.contains('on'));
assert.equal($('stInput').value, 'текст');
""")


def test_dictation_keeps_manual_edit():
    node(r"""
const say = (r, ...t) => r.onresult({ results: t.map(x => [{ transcript: x }]), resultIndex: t.length - 1 });
$('stInput').value = 'начало'; voice.dictate(); const r = made[0];
say(r, 'раз'); assert.equal($('stInput').value, 'начало раз');
say(r, 'раз', ' два'); assert.equal($('stInput').value, 'начало раз два');
$('stInput').value += ' ПРАВКА';
say(r, 'раз', ' два', ' три'); assert.equal($('stInput').value, 'начало раз два ПРАВКА  три');
say(r, 'раз', ' два', ' три четыре'); assert.equal($('stInput').value, 'начало раз два ПРАВКА  три четыре');
$('stInput').value = '';
say(r, 'раз', ' два', ' три четыре', 'пять'); assert.equal($('stInput').value, 'пять');
""")


def test_dictation_waits_for_the_send_to_finish():
    node(r"""
let release; ctx.answer = b => b.action === 'send' ? new Promise(ok => { release = ok; }) : {};
$('stInput').value = 'просьба';
const going = ui.send(); await new Promise(r => setTimeout(r, 5));
assert.ok(ui.sending && $('stDictate').disabled && $('stVoiceMsg').disabled);
voice.dictate(); voice.message();
assert.equal(made.length, 0);
release({}); await going;
assert.ok(!ui.sending && !$('stDictate').disabled && !$('stVoiceMsg').disabled);
""")


def test_inspector_can_be_closed_and_does_not_open_on_a_phone():
    node(r"""
ui.selected = 'x'; const box = $('stInspect');
graph.inspector(true);
assert.ok(box.innerHTML.includes('data-f="close"') && box.innerHTML.includes('Закрыть настройки модели'));
box.onclick({ target: { closest: s => s.includes('close') ? {} : null, dataset: {} } });
assert.equal(ui.selected, '');
const click = hit => ui.onClick({ target: { closest: s => hit && s.includes(hit) ? {} : null } });
$('stRoot').clientWidth = 360; ui.command = async () => {};
ui.selected = 'x'; click('.st-inspect'); assert.equal(ui.selected, 'x');
click('#stMap'); assert.equal(ui.selected, 'x');
click(''); assert.equal(ui.selected, '');
ui.saveGraph = () => {};
ui.addSeat(0); assert.equal(ui.selected, '');
$('stRoot').clientWidth = 1000;
ui.selected = 'x'; click(''); assert.equal(ui.selected, 'x');
ui.selected = ''; ui.addSeat(0); assert.ok(ui.selected);
""")


def test_project_without_folder_can_get_one():
    node(r"""
ctx.answer = b => b.action === 'project_update' ? { project: { id: b.id, name: b.name, path: b.path || '' } } : {};
const save = async () => { $('pjSave').onclick(); await new Promise(r => setTimeout(r, 5)); return calls.at(-1); };
ui.data.projects = [{ id: 'p', name: 'П', path: '', instructions: '' }];
const dlg = $('stDialog');
dialogs.project('p');
assert.ok(dlg.innerHTML.includes('id="pjKind"') && typeof $('pjKind').onchange === 'function');
$('pjKind').onchange({ target: { value: 'path' } }); assert.equal($('pjPathRow').hidden, false);
$('pjName').value = 'П'; $('pjKind').value = 'path'; $('pjPath').value = '';
await save(); assert.ok(toasts.at(-1).includes('Укажите путь') && !calls.length, toasts.at(-1));
$('pjPath').value = 'C:/r';
let sent = await save(); assert.equal(sent.action, 'project_update'); assert.equal(sent.path, 'C:/r');
ui.data.projects = [{ id: 'p', name: 'П', path: '', instructions: '' }]; $('pjKind').value = 'new'; $('pjPath').value = 'C:/родитель';
dialogs.project('p'); sent = await save(); assert.equal(sent.new_repo, true); assert.equal(sent.parent, 'C:/родитель');
ui.data.projects = [{ id: 'p', name: 'П', path: 'C:/r', instructions: '' }]; els.pjKind = undefined;
dialogs.project('p');
assert.ok(!dlg.innerHTML.includes('id="pjKind"'));
sent = await save(); assert.equal(sent.action, 'project_update'); assert.ok(!('path' in sent) && !('new_repo' in sent));
""")


def test_studio_height_starts_at_its_real_top():
    node(r"""
const root = $('stRoot'), panel = stub('panel'), tp = stub('tp'), css = {};
const rect = (top, bottom) => ({ getBoundingClientRect: () => ({ top, bottom }) });
root.closest = s => s === '.tp' ? tp : panel; root.style.setProperty = (k, v) => { css[k] = v; };
ctx.getComputedStyle = () => ({ paddingTop: '12', paddingBottom: '14' });
root.getBoundingClientRect = () => ({ top: 254 }); panel.getBoundingClientRect = () => ({ bottom: 849 }); panel.scrollTop = 0;
ui.fit();
assert.equal(css['--st-h'], '595px'); assert.ok(!tp.classList.contains('st-compact'));
// мало места: полосы уезжают вверх, Студия занимает всю панель
panel.getBoundingClientRect = () => ({ bottom: 574 }); tp.clientHeight = 531; tp.scrollTop = 0; tp.getBoundingClientRect = () => ({ top: 53 });
ui.fit();
assert.equal(css['--st-h'], '505px'); assert.ok(tp.classList.contains('st-compact')); assert.equal(tp.scrollTop, 254 - 53 - 12);
ui.leave();
assert.ok(!tp.classList.contains('st-compact'));
// вне панели хаба и в скрытом разделе высота не считается
root.closest = () => null; delete css['--st-h']; ui.fit(); assert.ok(!('--st-h' in css));
""")


def test_height_is_counted_on_every_show_and_every_panel_resize():
    node(r"""
let fits = 0, seen = null, watched = null;
ctx.ResizeObserver = class { constructor(fn) { seen = fn; } observe(x) { watched = x; } };
const panel = stub('panel'), host = stub('host');
host.closest = s => s === '.tp-sub' ? panel : null;
ui.mount(host);
assert.equal(watched, panel, 'панель раздела под наблюдением');
ui.fit = () => { fits++; };
seen();
assert.equal(fits, 1, 'изменение размера панели');
ui.show();
assert.equal(fits, 2, 'показ раздела');
""")


def test_markdown_artifact_shows_one_portion():
    node(r"""
const doc = ui.frameDoc({ kind: 'markdown', content: 'строка\n'.repeat(60000) });
assert.ok(doc.length < MD_SHOW * 1.5 && doc.includes('Весь текст: кнопки') && !doc.includes('mdMore'), doc.length);
assert.ok(!ui.frameDoc({ kind: 'markdown', content: 'коротко' }).includes('Весь текст'));
""")


def test_feed_passes_the_hub_list_of_artifacts():
    node(r"""
const mark = '\u27e6a:ab:1:Отчёт\u27e7', it = { id: 't', kind: 'text', status: 'done', text: 'см. ' + mark, arts: [{ mark, id: 'ab', version: 1, title: 'Отчёт' }] };
assert.ok(ui.itemHtml(it).includes('<button artifact="ab" version="1">'));
assert.ok(!ui.itemHtml({ ...it, arts: [] }).includes('<button artifact'));
""")


def test_low_studio_closes_the_schema_at_first():
    node(r"""
const root = $('stRoot');
root.clientWidth = 772; root.clientHeight = 258; ui.brainOpen = true; ui.brainFitted = false; ui.fitBrain();
assert.equal(ui.brainOpen, false);
root.clientHeight = 700; ui.brainOpen = true; ui.brainFitted = false; ui.fitBrain();
assert.equal(ui.brainOpen, true);
""")


def test_approval_card_shows_lines_and_keeps_buttons_above_the_body():
    node(r"""
const it = { id: 'a', kind: 'approval', status: 'pending', tool: 'Команда', summary: 'Remove-Item x', input: 'Remove-Item x\n' + '#\n'.repeat(600), whole: true, lines: 602, request_id: 'r' };
const html = ui.itemHtml(it), head = html.indexOf('st-approval-head'), allow = html.indexOf('data-approve="1"'), body = html.indexOf('<pre');
const count = html.indexOf('Строк в команде: 602');
assert.ok(head >= 0 && head < allow && allow < body && count > head && count < body, html.slice(0, 400));
assert.ok(!ui.itemHtml({ ...it, lines: 1 }).includes('Строк в команде'));
const css = fs.readFileSync('web/term_studio.css', 'utf8');
assert.match(css, /\.st-approval-head \{ position: sticky; top: 0;/);
""")


def test_tall_approval_card_opens_from_its_start():
    node(r"""
const log = $('stLog'), node = { offsetHeight: 3000, querySelector: () => null, getBoundingClientRect: () => ({ top: 900 }) };
Object.assign(log, { scrollHeight: 5000, scrollTop: 4400, clientHeight: 600, querySelector: () => null, getBoundingClientRect: () => ({ top: 100 }) });
ui.itemNode = () => node;
$('stEmpty').remove = () => {};
const card = { id: 'a', kind: 'approval', status: 'pending', tool: 'т', summary: 'с', input: 'в', request_id: 'r' };
ui.renderItem(card);
assert.equal(log.scrollTop, 5200);
node.offsetHeight = 200; log.scrollTop = 4400;
ui.renderItem(card);
assert.equal(log.scrollTop, 5000, 'короткая карточка: лента идёт к концу');
node.offsetHeight = 3000; log.scrollTop = 100;
ui.renderItem(card);
assert.equal(log.scrollTop, 100, 'пролистанная лента остаётся на месте');
log.scrollTop = 4400;
ui.renderItem({ ...card, status: 'allowed' });
assert.equal(log.scrollTop, 5000, 'решённая карточка не держит ленту');
""")


def test_layout_rules_of_the_low_screen_stay():
    css = (ROOT / "web" / "term_studio.css").read_text(encoding="utf-8")
    assert "height: var(--st-h, calc(100dvh - 150px))" in css and "height: var(--st-h, calc(100dvh - 130px))" in css
    assert ".tp.st-compact { display: block; overflow-y: auto; }" in css
    assert ".st-root .st-main { display: flex; flex-direction: column; min-width: 0; min-height: 0; overflow-y: auto; }" in css
    assert ".md .md-cut {" in css


def test_palette_hides_what_this_chat_cannot_call():
    node("""
const rows = names => names.map(n => ({ name: n, description: '', enabled: true }));
ui.data.registry = { commands: [{ name: 'help', kind: 'builtin', enabled: true }, { name: 'tmpl', kind: 'prompt', enabled: true, user_invocable: false }], skills: [...rows(['shown', 'off-here']), { name: 'hidden', description: '', enabled: true, user_invocable: false }, { name: 'disabled', description: '', enabled: false }, { name: 'hint', description: '', enabled: true, argument_hint: '[файл]' }] };
ui.data.projects = [{ id: 'p', disabled_skills: ['off-here'] }];
ui.hidePalette = () => {};
const pal = () => { $('stInput').value = '/'; ui.updatePalette(); return [...ui.palette.map(x => x.name)]; };
ui.chat.project_id = 'p';
assert.deepEqual(pal(), ['help', 'shown', 'hint']);
assert.ok($('stPalette').innerHTML.includes('<i>[файл]</i>'));
ui.chat.project_id = '';
assert.deepEqual(pal(), ['help', 'shown', 'off-here', 'hint']);
ui.chat = null;
assert.deepEqual(pal(), ['help', 'shown', 'off-here', 'hint']);
""")


def test_project_dialog_sends_only_unchecked_and_keeps_unlisted():
    node("""
const boxes = [{ checked: true, dataset: { skillOn: 'a' } }, { checked: false, dataset: { skillOn: 'b' } }];
$('stDialog').querySelectorAll = () => boxes;
$('stDialog').close = () => {}; $('stDialog').open = true;
$('stDialog').querySelector = () => stub('x');
ui.data.registry = { skills: [{ name: 'a' }, { name: 'b' }] };
ui.data.projects = [{ id: 'p', name: 'П', path: 'C:/x', instructions: '', disabled_skills: ['a', 'plugin:gone'] }];
ctx.answer = body => body.action === 'project_update' ? { project: { id: 'p', name: 'П', disabled_skills: body.disabled_skills } } : {};
dialogs.project('p');
assert.ok($('stDlgBody') !== undefined);
$('pjName').value = 'П';
await $('pjSave').onclick();
await new Promise(r => setTimeout(r, 5));
const sent = calls.find(c => c.action === 'project_update');
assert.deepEqual([...sent.disabled_skills], ['plugin:gone', 'b']);
assert.deepEqual([...ui.data.projects[0].disabled_skills], ['plugin:gone', 'b']);
""")


NOT_READY = "{ engine: 'cli:claude', model: 'opus', name: 'Claude · Opus', side: 'cli', ready: false, authed: false, why: 'истёк вход: выполните claude auth login', efforts: [] }"
READY = "{ engine: 'own:a', model: '', name: 'А', side: 'own', ready: true, why: 'лишнее', efforts: [] }"


def test_add_list_says_why_a_model_is_not_ready():
    node("""
Object.assign(ui.data, { modes: [], computer_nodes: [], models: [%s, %s, { engine: 'sky:b', model: '', name: 'Б', side: 'cloud', ready: false, efforts: [] }] });
ui.fillControls();
const html = $('stAdd').innerHTML;
assert.ok(html.includes('disabled>Claude · Opus — истёк вход: выполните claude auth login</option>'), html);
assert.ok(html.includes('>А</option>') && html.includes('disabled>Б</option>'), html);
""" % (NOT_READY, READY))


def test_inspector_says_why_a_model_is_not_ready():
    node("""
ui.data.models = [%s, %s];
ui.selected = 'x'; ui.chat = { id: 'c', links: [], participants: [{ id: 'x', engine: 'cli:claude', model: 'opus', name: 'М', role: '' }] };
graph.inspector(true);
assert.ok($('stInspect').innerHTML.includes('<div class="small muted">истёк вход: выполните claude auth login</div>'));
ui.chat.participants[0].engine = 'own:a'; ui.chat.participants[0].model = '';
graph.inspector(true);
assert.ok(!$('stInspect').innerHTML.includes('лишнее'));
""" % (NOT_READY, READY))


def test_neuron_says_why_its_model_is_not_ready():
    node("""
ctx.Syn = { color: x => x, dendrites: () => '', short: x => x, curve: () => 'M0 0 Q1 1 2 2' };
ui.data.models = [%s, %s];
Object.assign(ui, { seats: {}, flows: {}, running: false, selected: '', chat: { id: 'c', links: [], participants: [{ id: 'x', engine: 'cli:claude', model: 'opus', name: 'М', role: '', x: .5, y: .4 }, { id: 'y', engine: 'own:a', model: '', name: 'Н', role: '', x: .2, y: .4 }] } });
graph.inspector = () => {};
realDraw.call(graph);
const html = $('stMap').innerHTML;
assert.ok(html.includes('<title>М: истёк вход: выполните claude auth login</title>'), html);
assert.ok(!html.includes('лишнее'), html);
""" % (NOT_READY, READY))
