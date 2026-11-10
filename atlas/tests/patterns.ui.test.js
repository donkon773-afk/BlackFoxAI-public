/* Дымовой тест интерактивов 09–12 на минимальной подделке DOM: node tests/patterns.ui.test.js
   Проверяет, что виджеты строятся без исключений и пишут результат. Вёрстку не проверяет. */
'use strict';
const assert = require('assert');

class El {
  constructor(tag) { this.tag = tag; this.attrs = {}; this.kids = []; this.ls = {}; this.innerHTML = ''; this.textContent = ''; this.className = ''; this.style = {}; }
  setAttribute(k, v) { this.attrs[k] = String(v); if (k === 'id') reg[v] = this; }
  getAttribute(k) { return this.attrs[k]; }
  appendChild(c) { this.kids.push(c); return c; }
  append(...cs) { cs.forEach(c => this.kids.push(c)); }
  addEventListener(e, f) { (this.ls[e] = this.ls[e] || []).push(f); }
  get value() {
    if (this.tag === 'select' && this.attrs.value === undefined) { const o = this.kids.find(k => k.attrs && k.attrs.selected !== undefined) || this.kids[0]; return o.attrs.value; }
    return this.attrs.value;
  }
  set value(v) { this.attrs.value = String(v); }
  get checked() { return !!this.attrs.checked; }
  walk(fn) { fn(this); this.kids.forEach(k => k instanceof El && k.walk(fn)); }
  querySelectorAll(sel) { const tags = sel.split(',').map(s => s.trim()); const out = []; this.walk(e => { if (e !== this && tags.includes(e.tag)) out.push(e); }); return out; }
  querySelector(sel) { return sel[0] === '#' ? reg[sel.slice(1)] || null : this.querySelectorAll(sel)[0] || null; }
}
const reg = {};
const html = new El('html');
global.document = {
  documentElement: html, fonts: null,
  createElement: t => new El(t), createElementNS: (n, t) => new El(t), createTextNode: s => ({ text: s }),
  getElementById: id => reg[id] || null,
  querySelector: s => (s[0] === '#' ? reg[s.slice(1)] || null : null), querySelectorAll: () => []
};
const win = { document: global.document };
global.window = win;
global.getComputedStyle = () => ({ getPropertyValue: () => '#888888' });
global.matchMedia = () => ({ matches: false, addEventListener() {} });
global.requestAnimationFrame = f => 0; global.cancelAnimationFrame = () => {};
global.MutationObserver = class { observe() {} };
global.IntersectionObserver = class { observe() {} };
html.setAttribute = El.prototype.setAttribute;

// ядро: только нужные утилиты (настоящий core.js тянет много DOM; здесь — то, что использует ts-patterns.js)
const A = win.Atlas = {
  el: (tag, attrs, ...kids) => { const e = new El(tag); for (const k in attrs || {}) { const v = attrs[k]; if (v == null || v === false) continue; if (k === 'class') e.className = v; else e.setAttribute(k, v === true ? '' : v); } kids.flat().forEach(c => e.append(typeof c === 'string' ? { text: c } : c)); return e; },
  $: (s, r) => (r || global.document).querySelector(s),
  $$: (s, r) => Array.from((r || global.document).querySelectorAll(s)),
  mod: (name, fn) => fn(),
  fmt: n => String(n), fix: (n, d = 2) => Number(n).toFixed(d), int: n => String(Math.round(n)),
  clamp: (x, a, b) => Math.min(b, Math.max(a, x))
};

for (const id of ['tsp-fanout', 'tsp-triage', 'tsp-bank', 'tsp-composite', 'tsp-intent', 'tsp-skytriage']) { const h = new El('div'); h.setAttribute('id', id); }
require('../typesafe/js/ts-patterns.js');

const out = id => reg[id].innerHTML;
assert.ok(/1 вызов|Один вызов/.test(out('tsp-f-out')), 'fan-out: таблица построена');
assert.ok(/escalate|эскалация/.test(out('tsp-t-out')), 'тикет: результат есть');
assert.ok(/подтверждение/.test(out('tsp-b-out')), 'банкинг: 0,72 для перевода — подтверждение');
assert.ok(/Порядок/.test(out('tsp-c-out')), 'составная оценка: порядок показан');
assert.ok(/LLM для разбора жалоб/.test(out('tsp-i-out')), 'намерение: жалоба со средней сложностью — LLM');

// реакция на ввод: поднять confidence перевода выше 0,85
reg['tsp-b-conf'].value = 0.9;
reg['tsp-b-conf'].ls.input.forEach(f => f());
assert.ok(/одобрить перевод сразу/.test(out('tsp-b-out')));
// станция 19: триаж Sky — по умолчанию локально, recall — в облако
assert.ok(/на своём узле/.test(out('tsp-s-out')), 'триаж: 0,2 и 0,1 — локально');
reg['tsp-s-kind'].value = 'recall';
reg['tsp-s-kind'].ls.change.forEach(f => f());
assert.ok(/облачному агенту, вид работы — recall/.test(out('tsp-s-out')), 'триаж: recall — облако');
console.log('ok: интерактивы 09–12 и 19 строятся и отвечают на ввод');
