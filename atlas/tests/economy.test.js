/* Тесты станций 16–18 (TS-9): node tests/economy.test.js
   Цена и контекст — docs.typesafe.ai/models, ошибки — docs.typesafe.ai/api/errors и /images (снимок 31.10.2026).
   Лимиты скорости больше не публикуются: по умолчанию — пример со страницы models на 30.09.2026. */
'use strict';
const assert = require('assert');
const fs = require('fs');
const path = require('path');
const M = require('../typesafe/js/ts-math.js');
const E = require('../typesafe/js/ts-economy.js');
const near = (a, b, e = 1e-9) => assert.ok(Math.abs(a - b) <= e, `${a} ≉ ${b}`);

// цена: $42 за 1 млрд входных токенов = $0,042 за 1 млн
near(M.DOCS.pricePerMTok * 1000, 42);
near(M.inputCostUsd(1e6), 0.042);
near(M.inputCostUsd(3300), 3300 * 0.042 / 1e6);
near(M.inputCostUsd(1e9, 0.042), 42);
assert.strictEqual(M.inputCostUsd(0), 0);
assert.throws(() => M.inputCostUsd(-1), RangeError);
assert.throws(() => M.inputCostUsd(10, NaN), RangeError);

// цифры рецепта parallel_questions: 13 вызовов дороже одного в 12,2 раза (заявление авторов)
near(0.006090 / 0.000497, 12.25, 0.01);

// токены запроса и контекст
assert.strictEqual(M.requestTokens(3000, [60, 60, 60]), 3180);
assert.throws(() => M.requestTokens(1, 'x'), RangeError);
let fit = M.contextFit(30000, [1000, 3000]);
assert.deepStrictEqual([fit.total, fit.stateAndLongest, fit.fitsTotal, fit.fitsStateAndLongest], [34000, 33000, true, false]);
fit = M.contextFit(20000, Array(20).fill(2500));
assert.strictEqual(fit.total, 70000);
assert.strictEqual(fit.fitsTotal, false);
assert.strictEqual(fit.fitsStateAndLongest, true);
assert.strictEqual(M.contextFit(64000, []).fitsTotal, true); // граница включена
assert.strictEqual(M.contextFit(32000, [0]).fitsStateAndLongest, true);

// пропускная способность клиента
near(M.throughputRps(8, 100), 80);
assert.throws(() => M.throughputRps(0, 100), RangeError);

// запас до 429: оба лимита, binding — тот, что жёстче
let h = M.rateHeadroom({ tokensPerRequest: 1000, requestsPerSecond: 10 });
near(h.usedTokensPerSec, 10000); near(h.usedRequestsPerMin, 600);
near(h.tokenShare, 10000 / 100000); near(h.requestShare, 0.25);
near(h.maxRps, 40); assert.strictEqual(h.binding, 'requests'); near(h.headroom, 4); assert.strictEqual(h.over, false);
h = M.rateHeadroom({ tokensPerRequest: 50000, requestsPerSecond: 1.5 });
near(h.maxRps, 2); assert.strictEqual(h.binding, 'tokens'); assert.strictEqual(h.over, false); near(h.headroom, 2 / 1.5);
h = M.rateHeadroom({ tokensPerRequest: 50000, requestsPerSecond: 6 });
assert.strictEqual(h.over, true); assert.ok(h.headroom < 1);
h = M.rateHeadroom({ tokensPerRequest: 100, requestsPerSecond: 40 }); // ровно на пределе по запросам
assert.strictEqual(h.over, false); near(h.headroom, 1);
h = M.rateHeadroom({ tokensPerRequest: 1000, requestsPerSecond: 10, tokensPerSec: 5000, requestsPerMin: 60000 }); // свои лимиты
near(h.maxRps, 5); assert.strictEqual(h.binding, 'tokens'); assert.strictEqual(h.over, true);
assert.throws(() => M.rateHeadroom({ tokensPerRequest: 0, requestsPerSecond: 1 }), RangeError);
near(M.batchSeconds(1200, 20), 60);
assert.throws(() => M.batchSeconds(10, 0), RangeError);

// сравнение: цены другой модели задаёт пользователь, по умолчанию ничего не подставляется
let c = M.compareCostUsd({ tsInputTokens: 1e6, otherInputTokens: 1e6, otherOutputTokens: 1e5, otherInPricePerMTok: 1, otherOutPricePerMTok: 5 });
near(c.tsUsd, 0.042); near(c.otherUsd, 1.5); near(c.ratio, 1.5 / 0.042);
assert.strictEqual(M.compareCostUsd({ tsInputTokens: 0, otherInputTokens: 10, otherOutputTokens: 0, otherInPricePerMTok: 1, otherOutPricePerMTok: 1 }).ratio, null);
assert.throws(() => M.compareCostUsd({ tsInputTokens: 10, otherInputTokens: 10, otherOutputTokens: 10 }), RangeError);

// повторы: экспонента, потолок, retry-after
assert.deepStrictEqual(M.backoffDelaysMs({ baseMs: 500, factor: 2, capMs: 30000, retries: 4 }), [500, 1000, 2000, 4000]);
assert.deepStrictEqual(M.backoffDelaysMs({ baseMs: 1000, factor: 10, capMs: 5000, retries: 3 }), [1000, 5000, 5000]);
assert.deepStrictEqual(M.backoffDelaysMs({ baseMs: 500, retries: 3, retryAfterMs: [2000] }), [2000, 1000, 2000]);
assert.deepStrictEqual(M.backoffDelaysMs({ retries: 0 }), []);
assert.throws(() => M.backoffDelaysMs({ factor: 0.5 }), RangeError);
assert.throws(() => M.backoffDelaysMs({ retries: 1.5 }), RangeError);

// ошибки API: 400 (правила запроса, max_tokens_exceeded, картинки), 413, 415 добавились к 401/422/429/529
assert.deepStrictEqual(E.ERRORS.map(e => e.code), [400, 401, 413, 415, 422, 429, 529]);
assert.ok(E.isRetryable(429) && E.isRetryable(529));
assert.ok([400, 401, 413, 415, 422, 500].every(c => !E.isRetryable(c)));

// карта рецептов: 25 из индекса docs, без повторов, с корректными примитивами и станциями
const listed = fs.readFileSync(path.join(__dirname, '../typesafe/data/pages.txt'), 'utf8').split(/\r?\n/).filter(s => s.startsWith('cookbooks/')).map(s => s.slice('cookbooks/'.length));
assert.strictEqual(E.COOKBOOKS.length, 25); // 31.10.2026; на 30.09 было 18
assert.deepStrictEqual(E.COOKBOOKS.map(x => x.slug).sort(), listed.slice().sort(), 'рецепты совпадают с pages.txt');
E.COOKBOOKS.forEach(x => {
  assert.ok(x.primitives.length >= 1 && x.primitives.every(p => E.PRIMITIVES.includes(p)), x.slug);
  assert.strictEqual(new Set(x.primitives).size, x.primitives.length, x.slug);
  assert.ok((Number.isInteger(x.station) && x.station >= 1 && x.station <= 22) || x.station === '06b', x.slug);
  assert.ok(x.title && x.pattern && x.note, x.slug);
  assert.ok(E.SECTIONS.includes(x.section), x.slug + ': раздел');
  assert.ok(/^#s(\d\d|06b)$/.test(E.stationAnchor(x)), x.slug);
  if (x.primitives.includes('Box')) assert.strictEqual(x.section, 'Изображения', x.slug);
  assert.strictEqual(E.cookbookUrl(x), 'https://docs.typesafe.ai/cookbooks/' + x.slug);
});
assert.strictEqual(E.filterCookbooks([]).length, 25);
assert.ok(E.filterCookbooks(['Score']).every(x => x.primitives.includes('Score')));
assert.deepStrictEqual(E.filterCookbooks(['Noul', 'Choice', 'Score']).map(x => x.slug), ['parallel_questions']);
assert.strictEqual(E.filterCookbooks(['Score']).length, 5);
assert.deepStrictEqual(E.filterCookbooks(['Box']).map(x => x.slug).sort(), ['feeder_watch', 'ocr_confidence_bounding_boxes', 'reading_scanned_documents']);
assert.deepStrictEqual(E.filterCookbooks(['Box', 'Choice']).map(x => x.slug).sort(), ['feeder_watch', 'reading_scanned_documents']);
for (const sec of E.SECTIONS) assert.ok(E.COOKBOOKS.some(x => x.section === sec), sec);

console.log('economy: checks passed');
