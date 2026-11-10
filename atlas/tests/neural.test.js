/* Атлас нейросети: целостность собранной страницы.
   Уникальные id, якоря и меню ведут на существующее, сквозная нумерация разделов, станции метро и вопросы теста
   ссылаются на настоящие разделы, у каждого события истории и каждой архитектуры есть первоисточник.
   Запуск: node tests/neural.test.js */
'use strict';
const fs = require('fs');
const path = require('path');
const vm = require('vm');
const assert = require('assert/strict');

const dir = path.join(__dirname, '..', 'neural');
const html = fs.readFileSync(path.join(dir, 'index.html'), 'utf8');
const pub = fs.readFileSync(path.join(dir, 'index.publish.html'), 'utf8');
let n = 0;
const ok = (cond, msg) => { assert.ok(cond, msg); n++; };
const load = (file, name) => { const w = {}; vm.runInNewContext(fs.readFileSync(path.join(dir, 'js', file), 'utf8'), { window: w, console }); return w[name]; };

// id уникальны, якоря и меню ведут на существующие элементы
const idList = [...html.matchAll(/\sid="([^"]+)"/g)].map(m => m[1]);
const ids = new Set(idList);
ok(idList.length === ids.size, 'повторяющиеся id: ' + idList.filter((x, i) => idList.indexOf(x) !== i).join(', '));
for (const h of new Set([...html.matchAll(/href="#([^"]+)"/g)].map(m => m[1]))) ok(ids.has(h), 'битый якорь #' + h);

// разделы идут по порядку с номерами 00, 01, …, меню повторяет тот же порядок и номера
const secs = [...html.matchAll(/<section id="([^"]+)" class="sec[^"]*">\s*<div class="sec-head">\s*<p class="eyebrow">.*?<span class="num">(\d+)<\/span>/gs)].map(m => [m[1], m[2]]);
ok(secs.length === [...html.matchAll(/<section id="[^"]+" class="sec/g)].length, 'не у всех разделов есть номер');
secs.forEach(([id, num], i) => ok(+num === i, `раздел ${id}: номер ${num}, ожидался ${String(i).padStart(2, '0')}`));
const rail = [...html.matchAll(/<li><a href="#([^"]+)"[^>]*><span class="dot"><\/span><span class="n">(\d+)<\/span>/g)].map(m => [m[1], m[2]]);
ok(JSON.stringify(rail) === JSON.stringify(secs), 'боковое меню не совпадает с порядком и номерами разделов');
const sections = secs.map(s => s[0]);
const numOf = Object.fromEntries(secs.map(([id, num]) => [id, num]));

// ссылки «раздел NN» с гиперссылкой показывают номер той секции, куда ведут
for (const m of html.matchAll(/<a href="#([a-z0-9-]+)"[^>]*>[^<]*?раздел[аеуы]?\s+(\d{2})/g)) ok(numOf[m[1]] === m[2], `ссылка на #${m[1]} подписана «раздел ${m[2]}», а это ${numOf[m[1]]}`);
for (const m of html.matchAll(/<a href="#([a-z0-9-]+)"[^>]*>(\d{2})<\/a>/g)) ok(numOf[m[1]] === m[2], `ссылка-номер на #${m[1]} показывает ${m[2]}, а это ${numOf[m[1]]}`);

// подключённые файлы существуют, в publish-версии те же
const refs = s => [...s.matchAll(/(?:src|href)="((?:js\/)?[\w.-]+\.(?:js|css))"/g)].map(m => m[1]);
for (const r of refs(html)) ok(fs.existsSync(path.join(dir, r)), 'нет файла ' + r);
ok(JSON.stringify(refs(html)) === JSON.stringify(refs(pub)), 'publish-версия подключает другие файлы');

// станции метро ведут на разделы
const metro = fs.readFileSync(path.join(dir, 'js', 'metro-data.js'), 'utf8');
for (const s of new Set([...metro.matchAll(/sec:\s*'([^']+)'/g)].map(m => m[1]))) ok(sections.includes(s), 'станция метро ведёт на несуществующий раздел ' + s);

// вопросы теста
const Q = load('quiz-data.js', 'QUIZ');
ok(Q.length >= 40, 'вопросов мало: ' + Q.length);
for (const q of Q) {
  ok(sections.includes(q.s), 'вопрос ссылается на несуществующий раздел ' + q.s);
  ok(q.q && q.why && Array.isArray(q.o) && q.o.length >= 2 && Number.isInteger(q.a) && q.a >= 0 && q.a < q.o.length, 'неполный вопрос: ' + q.q);
  ok(new Set(q.o).size === q.o.length, 'повторяются варианты: ' + q.q);
}

// история и карта архитектур: у каждого пункта первоисточник с адресом, ссылки на разделы атласа живые
const H = load('history-data.js', 'HISTORY_DATA');
ok(H.EVENTS.length >= 40, 'событий в ленте мало');
for (const e of H.EVENTS) {
  ok(typeof e.x === 'string' && e.x.length > 20 && e.t && e.d, 'неполное событие: ' + e.t);
  ok(Array.isArray(e.src) && e.src.length && e.src.every(s => /^https:\/\//.test(s.u) && s.a && s.w), 'нет первоисточника у события ' + e.t);
  ok(!e.sec || sections.includes(e.sec), `событие ${e.t} ссылается на раздел ${e.sec}`);
  ok(H.FAMS[e.f], `у события ${e.t} неизвестное семейство ${e.f}`);
}
const AR = load('arch-data.js', 'ARCH_DATA');
for (const a of AR.ARCHS) {
  ok(a.t && a.idea && a.like && a.plus && a.plus.length, 'неполная архитектура ' + a.id);
  const urls = JSON.stringify(a).match(/https:\/\/[^"]+/g) || [];
  ok(urls.length > 0, 'нет первоисточника у архитектуры ' + a.id);
  if (a.sec) ok(sections.includes(a.sec), `архитектура ${a.id} ссылается на раздел ${a.sec}`);
}

// словарь сносок
const T = load('terms-data.js', 'TERMS');
const names = new Set();
for (const t of T) {
  ok(t[1] && typeof t[3] === 'string' && t[4] && t[4].length > 15, 'неполная запись словаря: ' + t[1]);
  ok(!names.has(t[1].toLowerCase()), 'термин повторяется: ' + t[1]);
  names.add(t[1].toLowerCase());
  assert.doesNotThrow(() => new RegExp('(?:' + t[3] + ')', 'iu'), 'плохой шаблон у ' + t[1]); n++;
}

console.log(`neural: ${n} проверок пройдено, разделов ${sections.length}, вопросов ${Q.length}, событий ${H.EVENTS.length}, терминов ${T.length}`);
