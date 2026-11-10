'use strict';

const assert = require('node:assert/strict');
const math = require('../typesafe/js/ts-math.js');

const close = (actual, expected, tolerance = 1e-10) => {
  assert.ok(Math.abs(actual - expected) <= tolerance, `${actual} is not within ${tolerance} of ${expected}`);
};

// Choice confidence: uniform, deterministic, and an intermediate distribution.
close(math.choiceConfidence([0.5, 0.5]), 0);
close(math.choiceConfidence([1, 0, 0]), 1);
close(math.choiceConfidence([0.6, 0.3, 0.1]), 0.4);
close(math.choiceConfidence([0.1, 0.2, 0.3, 0.4]), 0.2);

// Score is the expected ordinal level, with levels numbered from zero.
close(math.scoreMean([0, 0, 1]), 2);
close(math.scoreMean([0.2, 0.3, 0.5]), 1.3);
close(math.scoreMean([0.1, 0.2, 0.3, 0.4]), 2);

// Noul threshold is inclusive; cost depends on which decision is selected.
const atThreshold = math.noulDecision(0.7, 0.7, 5, 2);
assert.equal(atThreshold.positive, true);
close(atThreshold.expectedErrorCost, 1.5);
const belowThreshold = math.noulDecision(0.4, 0.7, 5, 2);
assert.equal(belowThreshold.positive, false);
close(belowThreshold.expectedErrorCost, 0.8);
const noErrorCost = math.noulDecision(0.4, 0.7, 0, 0);
assert.equal(noErrorCost.positive, false);
close(noErrorCost.expectedErrorCost, 0);

for (const invalid of [[], [1], [0.4, 0.4], [0.5, -0.5, 1], [0.2, 0.3, 0.6], [0.5, Infinity]]) {
  assert.throws(() => math.choiceConfidence(invalid), RangeError);
  assert.throws(() => math.scoreMean(invalid), RangeError);
}
for (const args of [
  [1.01, 0.5, 1, 1],
  [0.5, -0.01, 1, 1],
  [0.5, 0.5, -1, 1],
  [0.5, 0.5, 1, NaN]
]) assert.throws(() => math.noulDecision(...args), RangeError);

// Calibration: Brier score, reliability bins, ECE.
close(math.brier([1, 0.5], [1, 0]), 0.125);
close(math.brier([1, 0], [1, 0]), 0);
close(math.brier([0, 1], [1, 0]), 1);
close(math.ece(Array(10).fill(0.8), [1, 1, 1, 1, 1, 1, 1, 1, 0, 0]), 0);
close(math.ece([0.9, 0.9, 0.9, 0.9], [1, 0, 0, 0]), 0.65);
close(math.ece([0.05, 0.95], [0, 1]), 0.05);
const bins = math.reliabilityBins([0.05, 0.15, 1], [0, 1, 1], 10);
assert.equal(bins.length, 10);
assert.equal(bins[9].count, 1);
assert.equal(bins[5].count, 0);
assert.equal(bins[5].accuracy, null);
close(bins[1].accuracy, 1);
for (const args of [[[], []], [[0.5], [1, 0]], [[1.2], [1]], [[0.5], [2]]]) {
  assert.throws(() => math.brier(...args), RangeError);
  assert.throws(() => math.ece(...args), RangeError);
}
assert.throws(() => math.reliabilityBins([0.5], [1], 0), RangeError);

// Synthetic simulator: deterministic, calibrated at 0, degrading monotonically with overconfidence.
const sim = k => math.simulateBinary(4000, k);
assert.deepEqual(sim(0.3), sim(0.3));
const eceCalibrated = math.ece(sim(0).p, sim(0).o), eceMild = math.ece(sim(0.3).p, sim(0.3).o), eceBad = math.ece(sim(0.7).p, sim(0.7).o);
assert.ok(eceCalibrated < 0.03, `calibrated ECE ${eceCalibrated}`);
assert.ok(eceCalibrated < eceMild && eceMild < eceBad);
assert.ok(math.brier(sim(0).p, sim(0).o) < math.brier(sim(0.7).p, sim(0.7).o));
assert.throws(() => math.simulateBinary(0, 0), RangeError);
assert.throws(() => math.simulateBinary(10, 1.5), RangeError);

// Mode dropping: sharpening narrows the distribution, lowering entropy; gamma = 1 is the identity.
close(math.sharpen([0.6, 0.4], 2)[0], 0.36 / 0.52);
close(math.sharpen([0.5, 0.3, 0.2], 1).reduce((a, b) => a + b, 0), 1);
close(math.sharpen([0.5, 0.3, 0.2], 1)[1], 0.3);
close(math.entropyBits([0.5, 0.5]), 1);
close(math.entropyBits([1, 0]), 0);
assert.ok(math.entropyBits(math.sharpen([0.5, 0.3, 0.2], 3)) < math.entropyBits([0.5, 0.3, 0.2]));
assert.throws(() => math.sharpen([0.5, 0.5], 0), RangeError);
assert.throws(() => math.entropyBits([0.7, 0.7]), RangeError);

// Score confidence — формула TypeSafe (docs.typesafe.ai/confidence, снимок 31.10.2026) и её примеры со страницы.
close(math.scoreConfidence([0, 0.5, 0.5]), 0.25);          // соседние уровни
close(math.scoreConfidence([0.5, 0, 0.5]), 0);             // края шкалы: пол 0
close(math.choiceConfidence([0.5, 0, 0.5]), 0.25);         // а формула Choice не различает эти случаи
close(math.scoreConfidence([0, 0.57, 0.43]), 1 - 0.43 / (2 / 3)); // разбор bug_severity на странице: ≈ 0,35
close(math.scoreConfidence([0, 0, 0, 1]), 1);
close(math.scoreConfidence([0.2, 0.2, 0.2, 0.2, 0.2]), 0); // равномерное — 0
close(math.scoreConfidence([0, 0.14, 0.86, 0, 0]), 1 - 0.14 / 1.2, 1e-12); // MAD_unif для пяти уровней = 1,2 (демо на странице)
close(math.scoreConfidence([0.5, 0.5]), 0);                // два уровня: совпадает с |2p − 1|
close(math.scoreConfidence([0.8, 0.2]), math.noulConfidence(0.8));
assert.throws(() => math.scoreConfidence([0.5, 0.6]), RangeError);
// Noul: |2p − 1| — «confidence-подобная» мера из документации; совпадает с Choice на двух вариантах.
close(math.noulConfidence(0.5), 0); close(math.noulConfidence(0), 1); close(math.noulConfidence(0.85), 0.7);
close(math.noulConfidence(0.85), math.choiceConfidence([0.85, 0.15]));
assert.throws(() => math.noulConfidence(1.2), RangeError);

// Box: края — доли изображения; пиксели, запас, площадь, перекрытие (docs/primitives/box, cookbooks/feeder_watch).
const mug = { top: 0.25, bottom: 0.82, left: 0.44, right: 0.84 };
assert.ok(math.boxValid(mug));
assert.ok(!math.boxValid({ top: 0.5, bottom: 0.4, left: 0, right: 1 }), 'top < bottom');
assert.ok(!math.boxValid({ top: 0, bottom: 1, left: 0.6, right: 0.6 }), 'left < right');
assert.ok(!math.boxValid({ top: -0.1, bottom: 1, left: 0, right: 1 }), 'в пределах [0, 1]');
assert.ok(!math.boxValid(null) && !math.boxValid({ top: 0, bottom: 1, left: 0 }));
assert.deepEqual(math.boxPixels(mug, 1000, 500), { left: 440, top: 125, right: 840, bottom: 410 });
assert.deepEqual(math.boxPixels(mug, 1568, 1176), { left: 690, top: 294, right: 1317, bottom: 964 });
assert.throws(() => math.boxPixels(mug, 0, 10), RangeError);
assert.throws(() => math.boxPixels(mug, 10.5, 10), RangeError);
const padded = math.boxPad({ top: 0.02, bottom: 0.98, left: 0.4, right: 0.6 }, 0.05); // как в примере страницы: PAD = 0.05, внутри изображения
close(padded.top, 0); close(padded.bottom, 1); close(padded.left, 0.35); close(padded.right, 0.65);
assert.throws(() => math.boxPad(mug, -0.1), RangeError);
close(math.boxArea(mug), 0.4 * 0.57);
const left = { top: 0.58, bottom: 0.91, left: 0.13, right: 0.42 }, right = { top: 0.40, bottom: 0.88, left: 0.13, right: 0.41 };
const cardinal = { top: 0.58, bottom: 0.92, left: 0.13, right: 0.42 }, woodpecker = { top: 0.40, bottom: 0.88, left: 0.59, right: 0.73 };
assert.ok(math.boxIoU(left, right) > 0.5, 'рамки «по положению» легли на одну птицу');
close(math.boxIoU(cardinal, woodpecker), 0, 1e-12);
close(math.boxIoU(mug, mug), 1);
// Пределы изображений: 280–1568 пикселей на сторону, площадь 78 400–2 458 624, границы включены.
assert.ok(math.imageFits(280, 280).fits && math.imageFits(1568, 1568).fits);
assert.ok(!math.imageFits(279, 600).fits && !math.imageFits(1569, 600).fits);
assert.deepEqual(math.fitImage(4032, 3024), { width: 1568, height: 1176, scaled: true }); // 12 Мп с телефона → пример из docs/images
assert.deepEqual(math.fitImage(800, 600), { width: 800, height: 600, scaled: false });

// Экономика: лимиты организации (по умолчанию — пример 30.09.2026), запросы в секунду; long context.
assert.deepEqual([math.EXAMPLE_LIMITS.tokensPerSec, math.EXAMPLE_LIMITS.requestsPerSec], [100000, 40]);
close(math.rateHeadroom({ tokensPerRequest: 1000, requestsPerSecond: 10, requestsPerSec: 5 }).maxRps, 5);
close(math.rateHeadroom({ tokensPerRequest: 1000, requestsPerSecond: 10, requestsPerMin: 300 }).maxRps, 5); // старый вызов
const huge = math.contextFit(200000, [1000]);
assert.equal(huge.fitsTotal, false);
assert.equal(math.contextFit(200000, [1000], math.LONG_CONTEXT).fitsTotal, true);
assert.equal(math.contextFit(262000, [1], math.LONG_CONTEXT).fitsStateAndLongest, false);

console.log('typesafe-math: checks passed');
