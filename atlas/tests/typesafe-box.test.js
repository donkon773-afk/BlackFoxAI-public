/* Станция 06b (Box и изображения): дымовой тест ts-box.js на минимальной подделке DOM.
   node tests/typesafe-box.test.js — проверяет, что рамки из документации загружаются без правок,
   пиксели и запас считаются, ползунки превращают ответ в «ваш пример». Вёрстку не проверяет. */
'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');

class El {
  constructor(tag) { this.tag = tag; this.attrs = {}; this.kids = []; this.ls = {}; this.text = ''; this.value = ''; }
  setAttribute(k, v) { this.attrs[k] = String(v); }
  append(...cs) { cs.forEach(c => this.kids.push(typeof c === 'string' ? { str: c } : c)); }
  replaceChildren(...cs) { this.kids = []; this.append(...cs); }
  addEventListener(e, f) { (this.ls[e] = this.ls[e] || []).push(f); }
  set textContent(v) { this.text = String(v); this.kids = []; }
  get textContent() { return this.text + this.kids.map(k => (k.str !== undefined ? k.str : k.textContent)).join(''); }
  fire(e) { (this.ls[e] || []).forEach(f => f()); }
  find(pred, out = []) { if (pred(this)) out.push(this); this.kids.forEach(k => k instanceof El && k.find(pred, out)); return out; }
}
const ids = ['ts-box-lab', 'ts-box-preset', 'ts-box-active', 'ts-box-figure', 'ts-box-out', 'ts-box-json', 'ts-box-src',
  'ts-box-top', 'ts-box-top-out', 'ts-box-bottom', 'ts-box-bottom-out', 'ts-box-left', 'ts-box-left-out', 'ts-box-right', 'ts-box-right-out',
  'ts-box-conf', 'ts-box-conf-out', 'ts-box-thr', 'ts-box-thr-out', 'ts-box-pad', 'ts-box-pad-out', 'ts-box-w', 'ts-box-h'];
const reg = Object.fromEntries(ids.map(id => [id, new El(id.endsWith('-out') ? 'output' : 'input')]));
reg['ts-box-thr'].value = '0.6'; reg['ts-box-pad'].value = '0.05'; reg['ts-box-w'].value = '1568'; reg['ts-box-h'].value = '1176';
// select: value — выбранный option
for (const id of ['ts-box-preset', 'ts-box-active']) {
  const s = reg[id]; s.tag = 'select';
  Object.defineProperty(s, 'value', { get() { return this._v !== undefined ? this._v : (this.kids.find(k => k.tag === 'option') || {}).value; }, set(v) { this._v = v; } });
  const rc = s.replaceChildren.bind(s); s.replaceChildren = (...cs) => { s._v = undefined; rc(...cs); };
}
global.document = { getElementById: id => reg[id] || null, createElement: t => new El(t), createElementNS: (n, t) => new El(t) };
global.window = { document: global.document };
window.TSMath = require('../typesafe/js/ts-math.js');
window.TypeSafeExamples = JSON.parse(fs.readFileSync(path.join(__dirname, '../typesafe/data/examples.json'), 'utf8'));
require('../typesafe/js/ts-box.js');

const out = () => reg['ts-box-out'].textContent;
const json = () => JSON.parse(reg['ts-box-json'].textContent);
const rects = () => reg['ts-box-figure'].find(e => e.tag === 'rect' && /ts-box-rect/.test(e.attrs.class || ''));
const choose = (id, v) => { reg[id].value = v; reg[id].fire('change'); };

// 1. По умолчанию — кружка со страницы Box: ответ jev-1.14.0 без изменений, пиксели по примеру docs.
const presets = reg['ts-box-preset'].kids.filter(k => k.tag === 'option').map(k => k.value);
assert.deepEqual(presets, ['primitives_box#mug', 'cookbooks_feeder_watch#position', 'cookbooks_feeder_watch#species', 'own']);
assert.deepEqual(json().answers.mug, { type: 'box', box: { top: 0.25, bottom: 0.82, left: 0.44, right: 0.84 }, confidence: 0.92 });
assert.equal(json().model, 'jev-1.14.0');
assert.match(out(), /\(690, 294\) до \(1\s?317, 964\)/, 'пиксели 1568 × 1176');
assert.match(out(), /не ниже вашего порога/, '0,92 ≥ 0,6');
assert.match(out(), /ответ jev-1\.14\.0 из документации/);
assert.equal(rects().length, 1);
assert.match(reg['ts-box-src'].textContent, /docs\.typesafe\.ai\/primitives\/box/);
const svg = reg['ts-box-figure'].kids[0];
assert.equal(svg.attrs.role, 'img');
assert.ok(svg.find(e => e.tag === 'title').length && svg.find(e => e.tag === 'desc').length, 'svg: title и desc');

// 2. Кормушка «по положению»: две рамки на одной птице (IoU > 0,5), у правой confidence 0,32 < 0,6 — запас.
choose('ts-box-preset', 'cookbooks_feeder_watch#position');
assert.deepEqual(Object.keys(json().answers), ['leftmost', 'rightmost']);
assert.match(out(), /обе рамки легли на один предмет/);
assert.equal(rects().length, 2);
choose('ts-box-active', 'rightmost');
assert.match(out(), /Confidence 0,32 ниже вашего порога/);
assert.equal(reg['ts-box-figure'].find(e => e.attrs.class === 'ts-box-pad').length, 1, 'пунктир запаса');

// 3. По виду: рамки не пересекаются.
choose('ts-box-preset', 'cookbooks_feeder_watch#species');
assert.match(out(), /разные предметы/);

// 4. Ползунок меняет рамку — это уже не ответ модели; рамку нельзя «перевернуть».
reg['ts-box-top'].value = '0.9'; reg['ts-box-top'].fire('input');
const edited = json().answers.cardinal_male.box;
assert.ok(edited.top < edited.bottom && edited.bottom <= 1, 'top < bottom после правки');
assert.match(out(), /изменены вами/);
assert.equal(json().model, '…');

// 5. Размер снимка вне пределов API — подсказка уменьшить; неверный размер — просьба ввести целые числа.
choose('ts-box-preset', 'primitives_box#mug');
reg['ts-box-w'].value = '4032'; reg['ts-box-h'].value = '3024'; reg['ts-box-w'].fire('input');
assert.match(out(), /отклонит/); assert.match(out(), /1\s?568 × 1\s?176/);
reg['ts-box-w'].value = '200'; reg['ts-box-w'].fire('input');
assert.match(out(), /слишком вытянут/, '200 × 3024: после уменьшения короткая сторона < 280');
reg['ts-box-h'].value = '1176'; reg['ts-box-h'].fire('input');
assert.match(out(), /не меньше 280/);
reg['ts-box-w'].value = '1568'; reg['ts-box-w'].fire('input');
assert.doesNotMatch(out(), /отклонит/, '1568 × 1176 в пределах');
reg['ts-box-w'].value = 'abc'; reg['ts-box-w'].fire('input');
assert.match(out(), /целыми числами/);

// 6. Свои значения — честная пометка.
choose('ts-box-preset', 'own');
assert.match(out(), /изменены вами|учебный пример/);

console.log('typesafe-box: checks passed');
