/* Дымовой тест интерактивов 16–18 на минимальной подделке DOM: node tests/economy.ui.test.js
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

// ядро: только нужные утилиты (настоящий core.js тянет много DOM; здесь — то, что использует ts-economy.js)
const A = win.Atlas = {
  el: (tag, attrs, ...kids) => { const e = new El(tag); for (const k in attrs || {}) { const v = attrs[k]; if (v == null || v === false) continue; if (k === 'class') e.className = v; else e.setAttribute(k, v === true ? '' : v); } kids.flat().forEach(c => e.append(typeof c === 'string' ? { text: c } : c)); return e; },
  $: (s, r) => (r || global.document).querySelector(s),
  $$: (s, r) => Array.from((r || global.document).querySelectorAll(s)),
  mod: (name, fn) => fn(),
  fmt: n => String(n), fix: (n, d = 2) => Number(n).toFixed(d), int: n => String(Math.round(n)),
  clamp: (x, a, b) => Math.min(b, Math.max(a, x))
};

for (const id of ['tsp-economy', 'tsp-backoff', 'tsp-api-code', 'tsp-cookbook']) { const h = new El('div'); h.setAttribute('id', id); }
win.TSMath = require('../typesafe/js/ts-math.js');
require('../typesafe/js/ts-validate.js');
win.TypeSafeValidate = globalThis.TypeSafeValidate;
require('../typesafe/js/ts-economy.js');

const out = id => reg[id].innerHTML;
const fire = (id, v) => { reg[id].value = v; (reg[id].ls.input || []).forEach(f => f()); };

// станция 16: значения по умолчанию — 3300 токенов на запрос, цена по docs
assert.ok(/3300/.test(out('tse-out')) && /укладывается/.test(out('tse-out')), 'цена: токены и контекст');
assert.ok(/Введите обе цены/.test(out('tse-cmp')), 'сравнение не считается без цен пользователя');
assert.ok(/Запас/.test(out('tse-lim')) && /запр\.\/с \(/.test(out('tse-lim')), 'лимиты: запас показан, запросы — в секунду');
fire('tse-opin', 1); fire('tse-opout', 5);
assert.ok(/дороже/.test(out('tse-cmp')), 'сравнение считается после ввода цен');
fire('tse-opin', 0.021); fire('tse-opout', 0); // вдвое дешевле TypeSafe: «в 2 раза дешевле», не «в 0,5»
assert.ok(/дешевле/.test(out('tse-cmp')) && !/0[.,]5/.test(out('tse-cmp')) && /<b>2<\/b>|<b>2[.,]0<\/b>/.test(out('tse-cmp')), 'дешевле: обратное отношение');
fire('tse-opin', 1); fire('tse-opout', 5);
fire('tse-conc', 1000); // 10 000 запросов/с — заведомо выше лимита
assert.ok(/429/.test(out('tse-lim')) && /выше потолка/.test(out('tse-lim')), 'превышение лимита предупреждает');
fire('tse-state', 70000);
assert.ok(/выходит за лимит контекста/.test(out('tse-out')) && /длинный контекст/.test(out('tse-out')), 'большой state не помещается, предложен длинный контекст');
reg['tse-long'].attrs.checked = '1'; fire('tse-state', 70000);
assert.ok(/укладывается в длинный контекст/.test(out('tse-out')), 'длинный контекст: 262 000');
reg['tse-long'].attrs.checked = ''; fire('tse-state', 70000);
fire('tse-n', -5);
assert.ok(/Проверьте/.test(reg['tse-out'].textContent), 'плохой ввод не роняет виджет');

// станция 17: повторы и код
assert.ok(/500<\/b> мс → <b>1000/.test(out('tsb-out')), 'экспоненциальные паузы');
fire('tsb-ra', 2000);
assert.ok(/<b>2000<\/b> мс → <b>1000/.test(out('tsb-out')), 'retry-after заменяет первую паузу');
fire('tsb-factor', 0.5);
assert.ok(/Проверьте/.test(out('tsb-out')), 'множитель < 1 отклонён');
const code = reg['tsa-lang'];
assert.ok(code && reg['tsa-code'].kids.length === 1, 'код: пример построен');
// подделка DOM не очищает детей при textContent = '', поэтому читаем последний добавленный <code>
const codeText = () => reg['tsa-code'].kids[reg['tsa-code'].kids.length - 1].kids.map(k => k.text).join('');
assert.ok(/curl https:\/\/api\.typesafe\.ai\/v1\/systemone/.test(codeText()) && !/sk-|Bearer [A-Za-z0-9]{8}/.test(codeText()), 'cURL без ключа');
code.value = 'py-sdk'; code.ls.change.forEach(f => f());
assert.ok(/typesafe_sdk/.test(codeText()), 'вариант SDK переключается');
code.value = 'js-sdk'; code.ls.change.forEach(f => f());
assert.ok(/client\.systemOne\(/.test(codeText()) && /noul\(/.test(codeText()), 'JS SDK: вызов по документации');
code.value = 'py-box'; code.ls.change.forEach(f => f());
assert.ok(/Box\(/.test(codeText()) && /TypeSafe-Danger-Zone-Images/.test(codeText()) && /jev-1\.14\.0/.test(codeText()), 'Box через SDK: заголовок и версия');

// станция 18: фильтр по примитивам
assert.ok(/Рецептов: 25 из 25/.test(out('tsc-list')));
assert.ok(/href="#s06b"/.test(out('tsc-list')) && /Изображения/.test(out('tsc-list')), 'рецепты Box ведут на станцию 06b');
reg['tsc-Score'].attrs.checked = '1'; reg['tsc-Score'].ls.change.forEach(f => f());
assert.ok(/Рецептов: 5 из 25/.test(out('tsc-list')) && /parallel_questions/.test(out('tsc-list')));
reg['tsc-Score'].attrs.checked = ''; reg['tsc-Box'].attrs.checked = '1'; reg['tsc-Box'].ls.change.forEach(f => f());
assert.ok(/Рецептов: 3 из 25/.test(out('tsc-list')) && /feeder_watch/.test(out('tsc-list')), 'фильтр Box');
console.log('ok: интерактивы 16–18 строятся и отвечают на ввод');
