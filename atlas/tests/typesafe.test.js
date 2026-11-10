'use strict';

const assert = require('node:assert/strict');
const fs = require('node:fs');
require('../typesafe/js/ts-validate.js');
const api = globalThis.TypeSafeValidate;

const validQuestions = JSON.stringify({
  answer: { type: 'noul', instructions: 'Is the statement true?' }
});

for (const state of ['42', 'true', 'null']) {
  const result = api.validate(state, validQuestions, 'text');
  assert.equal(result.valid, true, `text State ${state} should remain text`);
}

assert.equal(api.validate('42', validQuestions, 'json').valid, false,
  'JSON mode should reject a numeric State');

const duplicateQuestions = '{"answer":{"type":"noul","instructions":"First?"},"answer":{"type":"noul","instructions":"Second?"}}';
const duplicateResult = api.validate('context', duplicateQuestions, 'text');
assert.equal(duplicateResult.valid, false);
assert.ok(duplicateResult.errors.some(message => message.includes('Ключ вопроса «answer» повторяется')));

assert.deepEqual(api.lint(JSON.stringify({
  combined: { instructions: 'Is A true and is B false?' }
})), [], 'a conjunction alone should not trigger the multi-claim lint');
assert.ok(api.lint(JSON.stringify({
  combined: { instructions: 'Is A true? Is B false?' }
})).some(item => item.message.includes('несколько суждений')));

// --- Примеры документации (снимок examples.json): формулы совпадают с ответами API. ---
const path = require('node:path');
const math = require('../typesafe/js/ts-math.js');
const practice = require('../typesafe/js/ts-practice.js');
const examples = JSON.parse(fs.readFileSync(path.join(__dirname, '../typesafe/data/examples.json'), 'utf8')).examples;
let choiceChecked = 0, scoreChecked = 0;
for (const ex of examples) {
  for (const [key, a] of Object.entries(ex.response.answers)) {
    const p = Object.values(a.probabilities || {});
    if (a.type === 'choice') {
      const calc = (p.length * Math.max(...p) - 1) / (p.length - 1);
      assert.ok(Math.abs(calc - a.confidence) <= 0.011, `${ex.id}/${key}: Choice confidence ${a.confidence} vs ${calc}`);
      choiceChecked++;
    } else if (a.type === 'score') {
      const mean = p.reduce((sum, x, level) => sum + x * level, 0);
      assert.ok(Math.abs(mean - a.score) <= 0.011, `${ex.id}/${key}: Score ${a.score} vs ${mean}`);
      scoreChecked++;
    }
  }
}
assert.ok(choiceChecked > 0 && scoreChecked > 0, 'examples.json must contain Choice and Score answers');
// Score confidence: опубликованная формула (docs/confidence, снимок 31.10.2026) совпадает со всеми ответами Score.
let scoreConfChecked = 0;
for (const ex of examples) for (const [key, a] of Object.entries(ex.response.answers)) {
  if (a.type !== 'score') continue;
  const p = Object.keys(a.probabilities).sort((x, y) => x - y).map(k => a.probabilities[k]);
  const c = math.scoreConfidence(p);
  assert.ok(Math.abs(c - a.confidence) <= 0.011, `${ex.id}/${key}: Score confidence ${a.confidence} vs ${c}`);
  scoreConfChecked++;
}
assert.ok(scoreConfChecked >= 18, `Score confidence checked on ${scoreConfChecked} answers`);

// Box-ответы из документации: схема openapi (края в [0, 1], left < right, top < bottom), Jev 1.14, запрос с изображением проходит валидатор.
const boxExamples = examples.filter(ex => Object.values(ex.response.answers).some(a => a.type === 'box'));
assert.ok(boxExamples.length >= 3, 'examples.json: Box answers present');
for (const ex of boxExamples) {
  assert.match(ex.response.model, /^jev-1\.14/, `${ex.id}: Box answered by Jev 1.14`);
  for (const [key, a] of Object.entries(ex.response.answers)) {
    assert.ok(math.boxValid(a.box), `${ex.id}/${key}: box edges`);
    assert.ok(a.confidence === null || (a.confidence >= 0 && a.confidence <= 1), `${ex.id}/${key}: confidence`);
  }
  const res = api.validate(JSON.stringify(ex.request.state), JSON.stringify(ex.request.questions), 'json', { assets: ex.request.assets, model: ex.request.model });
  assert.equal(res.valid, true, `${ex.id}: ${res.errors.join(' | ')}`);
  assert.equal(res.needsImages, true);
  assert.ok(ex.url.startsWith('https://docs.typesafe.ai/') && ex.snapshot === '2026-10-31', `${ex.id}: source`);
}
// Все документированные запросы (в том числе с criteria: null и уровнями-объектами) проходят валидатор.
for (const ex of examples.filter(e => e.request && e.request.questions)) {
  const st = ex.request.state;
  const res = api.validate(typeof st === 'string' ? st : JSON.stringify(st), JSON.stringify(ex.request.questions), typeof st === 'string' ? 'text' : 'json', { assets: ex.request.assets, model: ex.request.model });
  assert.equal(res.valid, true, `${ex.id}: ${res.errors.join(' | ')}`);
}
// ts-examples.js — та же база, что examples.json (пересборка: data/extract_box_examples.py).
const examplesJs = fs.readFileSync(path.join(__dirname, '../typesafe/js/ts-examples.js'), 'utf8');
assert.deepEqual(JSON.parse(examplesJs.replace(/^window\.TypeSafeExamples = /, '').replace(/;\s*$/, '')), JSON.parse(fs.readFileSync(path.join(__dirname, '../typesafe/data/examples.json'), 'utf8')));


// Score — взвешенное среднее уровней; Choice — нормированный запас над равномерным.
assert.equal(math.scoreMean([0, 1, 0]), 1);
assert.ok(Math.abs(math.scoreMean([0, 0.95, 0.05]) - 1.05) < 1e-12);
assert.equal(math.choiceConfidence([1, 0]), 1);
assert.equal(math.choiceConfidence([0.5, 0.5]), 0);

// --- Валидатор: правильные и ошибочные запросы по схеме API. ---
const okRequests = [
  { noul: { type: 'noul', instructions: 'Is it urgent?' } },
  { noul: { type: 'noul', instructions: 'Is it urgent?', criteria: { true: 'yes', false: 'no' } } },
  { dep: { type: 'choice', instructions: 'Which team?', criteria: { billing: 'Money', tech: 'Bugs' } } },
  { mood: { type: 'score', instructions: 'How angry?', criteria: ['Calm', 'Angry'] } },
  // структура (docs/primitives/advanced): описания вариантов null, объекты и массивы; уровни-объекты
  { tone: { type: 'choice', instructions: 'What is the tone?', criteria: { calm: null, angry: { what: 'Hostile', examples: ['You are useless'] } } } },
  { sev: { type: 'score', instructions: { question: 'How severe?', focus: 'impact' }, criteria: [{ what: 'Cosmetic' }, 'Broken', ['Blocking', 'no workaround']] } },
  { noul: { type: 'noul', instructions: 'Is it spam?', criteria: { true: { description: 'Ads', examples: ['Buy now'] }, false: null } } },
  { ten: { type: 'score', instructions: 'Rate it', criteria: Array.from({ length: 10 }, (_, i) => `level ${i}`) } }
];
for (const q of okRequests) {
  const r = api.validate('ticket text', JSON.stringify(q), 'text');
  assert.equal(r.valid, true, JSON.stringify(r.errors));
}
// instructions по openapi.json необязателен: запрос без него допустим, но валидатор предупреждает.
for (const q of [{ q: { type: 'noul' } }, { q: { type: 'noul', instructions: '  ' } }]) {
  const res = api.validate('s', JSON.stringify(q), 'text');
  assert.equal(res.valid, true, JSON.stringify(q));
  assert.ok(res.warnings.some(w => w.includes('instructions')), 'предупреждение об instructions');
}
const badRequests = {
  'неизвестный type': { q: { type: 'rank', instructions: 'x?' } },
  'instructions-число': { q: { type: 'noul', instructions: 42 } },
  'Choice без criteria': { q: { type: 'choice', instructions: 'x?' } },
  'Choice: описание-число': { q: { type: 'choice', instructions: 'x?', criteria: { a: 1 } } },
  'Choice: 256 вариантов': { q: { type: 'choice', instructions: 'x?', criteria: Object.fromEntries(Array.from({ length: 256 }, (_, i) => ['o' + i, null])) } },
  'Score: 11 уровней': { q: { type: 'score', instructions: 'x?', criteria: Array.from({ length: 11 }, (_, i) => 'l' + i) } },
  'Score: уровень null': { q: { type: 'score', instructions: 'x?', criteria: ['a', null] } },
  'Box с criteria': { q: { type: 'box', instructions: 'the mug', criteria: { a: 'b' } } },
  'Box без изображения': { q: { type: 'box', instructions: 'the mug' } },
  'Choice с массивом criteria': { q: { type: 'choice', instructions: 'x?', criteria: ['a'] } },
  'Score с объектом criteria': { q: { type: 'score', instructions: 'x?', criteria: { a: 'b' } } },
  'Score с пустым уровнем': { q: { type: 'score', instructions: 'x?', criteria: ['a', ''] } },
  'пустой набор вопросов': {},
  'вопрос не объект': { q: 'text' }
};
for (const [name, q] of Object.entries(badRequests)) {
  assert.equal(api.validate('s', JSON.stringify(q), 'text').valid, false, name);
}
assert.equal(api.validate('s', '[]', 'text').valid, false, 'Questions-массив недопустим');
assert.equal(api.validate('s', '{oops', 'text').valid, false, 'битый JSON');
assert.equal(api.validate(JSON.stringify([1, 2]), validQuestions, 'json').valid, false, 'массив State с числами');
assert.equal(api.validate(JSON.stringify(['a', 'b']), validQuestions, 'json').valid, true, 'массив строк State');
const built = api.buildRequest('s', validQuestions);
assert.equal(built.model, 'jev-latest');
assert.deepEqual(Object.keys(built).sort(), ['model', 'questions', 'state']);
// --- Box и изображения (docs/primitives/box, docs/images, openapi.json; снимок 31.10.2026). ---
const ref = '6e1d0b7c-kitchen';
const boxQ = JSON.stringify({ mug_visible: { type: 'noul', instructions: 'Is there a coffee mug in `photo`?' }, mug: { type: 'box', instructions: 'the coffee mug in `photo`' } });
const boxState = JSON.stringify({ photo: ref });
const partAsset = { [ref]: { type: 'image', part: 'kitchen-photo' } };
const vb = (assets, model, state = boxState, q = boxQ) => api.validate(state, q, 'json', { assets, model });
let r = vb(partAsset, 'jev-latest');
assert.equal(r.valid, true, r.errors.join(' | '));
assert.equal(r.needsImages, true);
assert.deepEqual(r.boxes, ['mug']);
assert.ok(r.warnings.some(w => w.includes('TypeSafe-Danger-Zone-Images')), 'предупреждение о заголовке');
assert.equal(vb(partAsset, 'jev-1.14.0').valid, true);
assert.equal(vb(partAsset, 'jev-1.13.0').valid, false, 'Box требует Jev 1.14');
assert.equal(vb(JSON.stringify(partAsset), 'jev-latest').valid, true, 'assets строкой JSON');
assert.equal(vb('', 'jev-latest').valid, false, 'Box без assets');
// Изображения без Box работают и на 1.13; ссылка может стоять внутри instructions и criteria.
r = api.validate('A support ticket', JSON.stringify({ same: { type: 'noul', instructions: `Is this the same dog as ${ref}?` } }), 'text', { assets: partAsset, model: 'jev-1.13.0' });
assert.equal(r.valid, true, r.errors.join(' | '));
r = api.validate('s', JSON.stringify({ g: { type: 'choice', instructions: 'Which gesture?', criteria: { thumbs_up: ref, none: 'No hand' } } }), 'text', { assets: partAsset });
assert.equal(r.valid, true, 'ссылка в описании варианта');
// Ошибки assets: не упомянута; упомянута только ключом; base64 без format; data:-префикс; чужой type; пустая ссылка.
const badAssets = {
  'ссылка не встречается': [{ 'aaaaaaaa-1111': { part: 'p1' } }, boxState],
  'ссылка только в ключе': [{ thumbs_up_ref: { part: 'p1' } }, JSON.stringify({ thumbs_up_ref: 'text' })],
  'base64 без format': [{ [ref]: { data_base64: 'iVBORw0KGgo=' } }, boxState],
  'data:-префикс': [{ [ref]: { format: 'png', data_base64: 'data:image/png;base64,iVBORw0KGgo=' } }, boxState],
  'base64 с пробелом': [{ [ref]: { format: 'png', data_base64: 'iVBO Rw0KGgo=' } }, boxState],
  'формат gif': [{ [ref]: { format: 'gif', data_base64: 'iVBORw0KGgo=' } }, boxState],
  'type не image': [{ [ref]: { type: 'video', part: 'p' } }, boxState],
  'нет part и data': [{ [ref]: { type: 'image' } }, boxState],
  'part = request': [{ [ref]: { part: 'request' } }, boxState],
  'пустая ссылка': [{ '  ': { part: 'p' } }, boxState],
  'assets — массив': [[{ part: 'p' }], boxState]
};
for (const [name, [assets, state]] of Object.entries(badAssets)) assert.equal(vb(assets, 'jev-latest', state).valid, false, name);
r = vb({ [ref]: { part: 'a' }, 'ffffffff-2222': { part: 'a' } }, 'jev-latest', JSON.stringify({ photo: ref, other: 'ffffffff-2222' }));
assert.equal(r.valid, false, 'две картинки с одним part');
assert.equal(vb({ [ref]: { format: 'jpeg', data_base64: '/9j/4AAQSkZJRg==' } }, 'jev-latest').valid, true, 'base64 + format jpeg');
assert.ok(vb({ cat: { part: 'p' } }, 'jev-latest', JSON.stringify({ photo: 'cat' })).warnings.some(w => w.includes('UUID')), 'короткая ссылка — предупреждение');
const big = 'word '.repeat(70000);
assert.ok(api.validate(big, validQuestions, 'text').warnings.some(w => w.includes('выше ориентира 64')), 'без long context — выше 64 000');
assert.ok(api.validate(big, validQuestions, 'text', { longContext: true }).warnings.every(w => !w.includes('выше ориентира')), 'long context: 262 000');
assert.equal(api.buildRequest('s', boxQ, 'jev-latest', partAsset).assets[ref].part, 'kitchen-photo');
assert.equal(api.buildRequest('s', boxQ, 'jev-latest', '').assets, undefined, 'пустые assets не попадают в тело');

// Код запроса: заголовок images и multipart для part; без картинок — JSON без заголовка; long context — свой заголовок.
let sn = api.snippets(JSON.parse(boxState), JSON.parse(boxQ), 'jev-latest', { assets: partAsset });
assert.equal(sn.multipart, true);
for (const lang of ['curl', 'python', 'javascript']) {
  assert.match(sn[lang], /TypeSafe-Danger-Zone-Images/, lang);
  assert.match(sn[lang], /kitchen-photo/, lang);
  assert.doesNotMatch(sn[lang], /Bearer [A-Za-z0-9]{12}/, `${lang}: без ключа`);
}
assert.match(sn.curl, /-F 'request=\{/);
assert.match(sn.curl, /-F 'kitchen-photo=@kitchen-photo\.jpg;type=image\/jpeg'/);
assert.match(sn.python, /files=\{/);
assert.match(sn.javascript, /new FormData\(\)/);
sn = api.snippets(JSON.parse(boxState), JSON.parse(boxQ), 'jev-latest', { assets: { [ref]: { format: 'png', data_base64: 'iVBORw0KGgo=' } } });
assert.equal(sn.multipart, false);
assert.match(sn.curl, /-d '/);
assert.match(sn.curl, /TypeSafe-Danger-Zone-Images: true/);
sn = api.snippets('s', JSON.parse(validQuestions), 'jev-latest');
assert.doesNotMatch(sn.curl + sn.python + sn.javascript, /Danger-Zone/);
assert.match(api.snippets('s', JSON.parse(validQuestions), 'jev-latest', { longContext: true }).curl, /TypeSafe-Danger-Zone-Long-Context: true/);


// --- Линтер: каждое правило срабатывает, чистый вопрос — нет. ---
const lintOf = text => api.lint(JSON.stringify({ q: { type: 'noul', instructions: text } }));
assert.deepEqual(lintOf('Is the customer asking for a refund?'), []);
assert.ok(lintOf('How many items are listed?').length > 0, 'счёт');
assert.ok(lintOf('Was it sent before the deadline?').length > 0, 'даты');
assert.ok(lintOf('Is it not paid and not refunded?').length > 0, 'отрицания');
assert.ok(lintOf('Is A true; is B true?').length > 0, 'несколько суждений');
// Box: без парного Noul — совет; несколько предметов и «по положению» — предупреждения; парный Noul снимает совет.
const lintQ = q => api.lint(JSON.stringify(q));
assert.ok(lintQ({ mug: { type: 'box', instructions: 'the coffee mug in `photo`' } }).some(f => f.severity === 'hint' && f.message.includes('Noul')), 'Box без Noul');
assert.deepEqual(lintQ({ seen: { type: 'noul', instructions: 'Is there a coffee mug in `photo`?' }, mug: { type: 'box', instructions: 'the coffee mug in `photo`' } }), [], 'Box с парным Noul');
assert.ok(lintQ({ b: { type: 'box', instructions: 'every bird in `frame`' }, n: { type: 'noul', instructions: 'Is there a bird?' } }).some(f => f.message.includes('одну рамку')), 'Box: несколько предметов');
assert.ok(lintQ({ b: { type: 'box', instructions: 'The leftmost bird in `frame`' }, n: { type: 'noul', instructions: 'Is there a bird?' } }).some(f => f.message.includes('по положению')), 'Box: по положению');
// Choice: «ничего из перечисленного» — совет про парный Noul (docs/primitives/choice, навык v0.6.2); позиционные имена — предупреждение.
assert.ok(lintQ({ p: { type: 'choice', instructions: 'Which product?', criteria: { phone: null, laptop: null, none_of_the_above: null } } }).some(f => f.message.includes('парный Noul')), 'none of the above');
assert.ok(lintQ({ p: { type: 'choice', instructions: 'Which product?', criteria: { phone: null, other: 'A product that fits none of the above' } } }).some(f => f.message.includes('парный Noul')), 'описание «none of the above»');
assert.ok(lintQ({ p: { type: 'choice', instructions: 'Which option?', criteria: { A: 'x', B: 'y' } } }).some(f => f.message.includes('позиционные')), 'позиционные имена');
assert.deepEqual(lintQ({ p: { type: 'choice', instructions: 'Which team?', criteria: { billing: null, technical: null } } }), []);


// --- Практикум: ключи ответов и подсчёт. ---
const ids = practice.questions.map(q => q.id);
assert.equal(new Set(ids).size, ids.length, 'id заданий уникальны');
for (const q of practice.questions) {
  const optionIds = q.options.map(o => o[0]);
  assert.equal(new Set(optionIds).size, optionIds.length, `${q.id}: варианты уникальны`);
  assert.ok(optionIds.includes(q.answer), `${q.id}: ответ среди вариантов`);
  assert.ok(q.explanation && q.explanation.length > 10, `${q.id}: есть разбор`);
  assert.equal(practice.checkAnswer(q.id, q.answer).correct, true, q.id);
  for (const o of optionIds.filter(id => id !== q.answer)) assert.equal(practice.checkAnswer(q.id, o).correct, false, `${q.id}/${o}`);
  assert.equal(practice.checkAnswer(q.id, 'no-such').valid, false);
}
assert.equal(practice.checkAnswer('no-such', 'a').valid, false);
const everyKey = Object.fromEntries(practice.questions.map(q => [q.id, q.answer]));
assert.equal(practice.scoreAnswers(everyKey).correct, practice.questions.length);
assert.equal(practice.scoreAnswers({}).correct, 0);
assert.equal(practice.scoreAnswers(null).correct, 0);
const positions = practice.questions.map(q => q.options.findIndex(o => o[0] === q.answer));
assert.ok(new Set(positions).size >= 3, 'правильные ответы стоят на разных позициях');

const trainerSource = fs.readFileSync(require.resolve('../typesafe/js/ts-trainer.js'), 'utf8');
assert.match(trainerSource, /function boxView\(/, 'answer viewer draws Box answers');
assert.match(trainerSource, /lastNeedsImages \|\|/, 'live mode refuses images and Box (the proxy forwards JSON only)');
assert.match(trainerSource, /if \(!answer \|\| typeof answer !== 'object' \|\| Array\.isArray\(answer\)\)/,
  'answer viewer should handle null, primitive, and array answer values');

console.log('TypeSafe validator regression tests passed');
