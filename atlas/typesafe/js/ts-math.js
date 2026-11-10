/* Pure calculations for TypeSafe stations 02, 04–08 (incl. 06b Box) and 16–17.
   Confidence formulas for Noul, Choice and Score are the ones TypeSafe publishes on docs.typesafe.ai/confidence
   (snapshot 31.10.2026); Box confidence has no published formula, so nothing here computes it. */
(function (root) {
  'use strict';
  const M = {};
  const positiveInt = (x, name) => { if (!Number.isInteger(x) || x <= 0) throw new RangeError(name + ' must be a positive integer'); };
  const validDistribution = values => {
    if (!Array.isArray(values) || values.length < 2 || values.some(x => !Number.isFinite(x) || x < 0 || x > 1)) return false;
    return Math.abs(values.reduce((a, b) => a + b, 0) - 1) < 1e-8;
  };
  M.choiceConfidence = probabilities => {
    if (!validDistribution(probabilities)) throw new RangeError('probabilities must be a normalized array with at least two entries');
    const n = probabilities.length;
    return (n * Math.max(...probabilities) - 1) / (n - 1);
  };
  // Score confidence as published on docs.typesafe.ai/confidence («How confidence is calculated», snapshot 31.10.2026):
  // 1 − (Σ p_i·|i − m|) / MAD_unif, floored at 0; m — the most likely level (first one on a tie),
  // MAD_unif = (1/n)·Σ|i − (n − 1)/2|. Checked against all 18 Score answers in examples.json (error ≤ 0.007).
  M.scoreConfidence = probabilities => {
    if (!validDistribution(probabilities)) throw new RangeError('probabilities must be a normalized array with at least two entries');
    const n = probabilities.length, m = probabilities.indexOf(Math.max(...probabilities));
    const spread = probabilities.reduce((s, p, i) => s + p * Math.abs(i - m), 0);
    const even = probabilities.reduce((s, _, i) => s + Math.abs(i - (n - 1) / 2), 0) / n;
    return Math.max(0, 1 - spread / even);
  };
  // Noul has no confidence field; the docs suggest |2p − 1| when one gate must serve Nouls and Choices alike.
  M.noulConfidence = p => {
    if (!Number.isFinite(p) || p < 0 || p > 1) throw new RangeError('probability must be between 0 and 1');
    return Math.abs(2 * p - 1);
  };
  M.scoreMean = probabilities => {
    if (!validDistribution(probabilities)) throw new RangeError('probabilities must be a normalized array with at least two entries');
    return probabilities.reduce((sum, p, level) => sum + p * level, 0);
  };
  M.noulDecision = (probability, threshold, falsePositiveCost, falseNegativeCost) => {
    if (![probability, threshold].every(Number.isFinite) || probability < 0 || probability > 1 || threshold < 0 || threshold > 1) throw new RangeError('probability and threshold must be between 0 and 1');
    if (![falsePositiveCost, falseNegativeCost].every(Number.isFinite) || falsePositiveCost < 0 || falseNegativeCost < 0) throw new RangeError('error costs must be non-negative numbers');
    const positive = probability >= threshold;
    return { positive, expectedErrorCost: positive ? (1 - probability) * falsePositiveCost : probability * falseNegativeCost };
  };

  /* Calibration (station 02). Outcomes are 1 when the predicted answer was right, else 0. */
  const validPairs = (p, o) => Array.isArray(p) && Array.isArray(o) && p.length > 0 && p.length === o.length &&
    p.every(x => Number.isFinite(x) && x >= 0 && x <= 1) && o.every(x => x === 0 || x === 1);
  const checkPairs = (p, o) => { if (!validPairs(p, o)) throw new RangeError('probabilities in [0, 1] and outcomes 0/1 must be equal-length non-empty arrays'); };
  M.brier = (p, o) => { checkPairs(p, o); return p.reduce((s, x, i) => s + (x - o[i]) ** 2, 0) / p.length; };
  // Equal-width bins on [0, 1]; p = 1 falls into the last bin. Empty bins are kept with count 0.
  M.reliabilityBins = (p, o, binCount = 10) => {
    checkPairs(p, o);
    if (!Number.isInteger(binCount) || binCount < 1) throw new RangeError('binCount must be a positive integer');
    const bins = Array.from({ length: binCount }, (_, i) => ({ from: i / binCount, to: (i + 1) / binCount, count: 0, sumP: 0, sumO: 0 }));
    p.forEach((x, i) => { const b = bins[Math.min(binCount - 1, Math.floor(x * binCount))]; b.count++; b.sumP += x; b.sumO += o[i]; });
    return bins.map(b => ({ from: b.from, to: b.to, count: b.count, meanConfidence: b.count ? b.sumP / b.count : null, accuracy: b.count ? b.sumO / b.count : null }));
  };
  M.ece = (p, o, binCount = 10) => {
    const bins = M.reliabilityBins(p, o, binCount);
    return bins.reduce((s, b) => s + (b.count ? (b.count / p.length) * Math.abs(b.accuracy - b.meanConfidence) : 0), 0);
  };
  // Deterministic generator so the synthetic simulator shows the same picture on every load.
  M.mulberry32 = seed => {
    let a = seed >>> 0;
    return () => { a = (a + 0x6D2B79F5) >>> 0; let t = a; t = Math.imul(t ^ (t >>> 15), t | 1); t ^= t + Math.imul(t ^ (t >>> 7), t | 61); return ((t ^ (t >>> 14)) >>> 0) / 4294967296; };
  };
  // Synthetic predictor: confidence in [0.5, 1]; true hit rate = 0.5 + (confidence - 0.5) * (1 - overconfidence).
  // overconfidence = 0 is calibrated; 1 means the stated confidence carries no information.
  M.simulateBinary = (count, overconfidence, seed = 7) => {
    if (!Number.isInteger(count) || count < 1) throw new RangeError('count must be a positive integer');
    if (!Number.isFinite(overconfidence) || overconfidence < 0 || overconfidence > 1) throw new RangeError('overconfidence must be between 0 and 1');
    const rnd = M.mulberry32(seed), p = [], o = [];
    for (let i = 0; i < count; i++) {
      const confidence = 0.5 + 0.5 * Math.pow(rnd(), 0.6);
      p.push(confidence);
      o.push(rnd() < 0.5 + (confidence - 0.5) * (1 - overconfidence) ? 1 : 0);
    }
    return { p, o };
  };
  // Mode dropping illustration: raising probabilities to a power gamma > 1 and renormalising narrows a distribution.
  M.sharpen = (probabilities, gamma) => {
    if (!validDistribution(probabilities)) throw new RangeError('probabilities must be a normalized array with at least two entries');
    if (!Number.isFinite(gamma) || gamma <= 0) throw new RangeError('gamma must be positive');
    const raised = probabilities.map(x => Math.pow(x, gamma)), total = raised.reduce((a, b) => a + b, 0);
    return raised.map(x => x / total);
  };
  M.entropyBits = probabilities => {
    if (!validDistribution(probabilities)) throw new RangeError('probabilities must be a normalized array with at least two entries');
    return probabilities.reduce((s, x) => s - (x > 0 ? x * Math.log2(x) : 0), 0);
  };
  /* Box (station 06b). A Box answer is four edges as fractions of the image (docs.typesafe.ai/primitives/box, snapshot 31.10.2026):
     left/right — of the width, top/bottom — of the height, measured from the top-left corner; left < right, top < bottom. */
  const EDGES = ['top', 'bottom', 'left', 'right'];
  M.boxValid = box => !!box && typeof box === 'object' && EDGES.every(k => Number.isFinite(box[k]) && box[k] >= 0 && box[k] <= 1) &&
    box.left < box.right && box.top < box.bottom;
  const checkBox = box => { if (!M.boxValid(box)) throw new RangeError('box must have top < bottom and left < right, all within [0, 1]'); };
  // Pixels for drawing or cropping, rounded like the docs' Pillow example: (left·w, top·h, right·w, bottom·h).
  M.boxPixels = (box, width, height) => {
    checkBox(box); positiveInt(width, 'width'); positiveInt(height, 'height');
    return { left: Math.round(box.left * width), top: Math.round(box.top * height), right: Math.round(box.right * width), bottom: Math.round(box.bottom * height) };
  };
  // Pad every edge outward by `pad` (a fraction of the image) and keep the box inside the image — the docs' recipe for low confidence.
  M.boxPad = (box, pad) => {
    checkBox(box);
    if (!Number.isFinite(pad) || pad < 0 || pad > 1) throw new RangeError('pad must be between 0 and 1');
    return { top: Math.max(0, box.top - pad), bottom: Math.min(1, box.bottom + pad), left: Math.max(0, box.left - pad), right: Math.min(1, box.right + pad) };
  };
  // Share of the image area the box covers (our arithmetic, not an API field).
  M.boxArea = box => { checkBox(box); return (box.right - box.left) * (box.bottom - box.top); };
  // Intersection over union of two boxes: the overlap measure the feeder-cam cookbook uses to tell boxes apart.
  M.boxIoU = (a, b) => {
    checkBox(a); checkBox(b);
    const w = Math.max(0, Math.min(a.right, b.right) - Math.max(a.left, b.left)), h = Math.max(0, Math.min(a.bottom, b.bottom) - Math.max(a.top, b.top));
    const inter = w * h, union = M.boxArea(a) + M.boxArea(b) - inter;
    return union > 0 ? inter / union : 0;
  };
  // Image limits from docs.typesafe.ai/images: each side 280–1568 px, area 78 400–2 458 624 px, both ends included.
  M.IMAGE_LIMITS = Object.freeze({ minSide: 280, maxSide: 1568, minPixels: 78400, maxPixels: 2458624, maxFileMiB: 16, maxRequestMiB: 32 });
  M.imageFits = (width, height, limits = M.IMAGE_LIMITS) => {
    positiveInt(width, 'width'); positiveInt(height, 'height');
    const px = width * height;
    return { fits: width >= limits.minSide && height >= limits.minSide && width <= limits.maxSide && height <= limits.maxSide && px >= limits.minPixels && px <= limits.maxPixels, pixels: px };
  };
  // Longest side scaled down to maxSide with the aspect ratio kept (Pillow's thumbnail((1568, 1568)) in the docs); never upscales.
  M.fitImage = (width, height, maxSide = M.IMAGE_LIMITS.maxSide) => {
    positiveInt(width, 'width'); positiveInt(height, 'height');
    const k = Math.min(1, maxSide / Math.max(width, height));
    return { width: Math.max(1, Math.round(width * k)), height: Math.max(1, Math.round(height * k)), scaled: k < 1 };
  };

  /* Economics and limits (station 16). Price and context limits are as published on docs.typesafe.ai/models (snapshot 31.10.2026).
     Rate limits are no longer published: they are set per organization and shown in console.typesafe.ai/rate-limits.
     M.EXAMPLE_LIMITS keeps the last published numbers (models page, 30.09.2026) only as editable defaults; every function takes limits as arguments.
     Output tokens are free. */
  M.DOCS = Object.freeze({ pricePerMTok: 0.042, requestTokens: 64000, stateAndQuestionTokens: 32000, longContextTokens: 262000, latencyMs: 100 });
  M.LONG_CONTEXT = Object.freeze({ requestTokens: 262000, stateAndQuestionTokens: 262000 });
  M.EXAMPLE_LIMITS = Object.freeze({ tokensPerSec: 100000, requestsPerSec: 40, snapshot: '2026-09-30' });
  const nonNeg = (x, name) => { if (!Number.isFinite(x) || x < 0) throw new RangeError(name + ' must be a non-negative number'); };
  const positive = (x, name) => { if (!Number.isFinite(x) || x <= 0) throw new RangeError(name + ' must be a positive number'); };
  M.inputCostUsd = (inputTokens, pricePerMTok = M.DOCS.pricePerMTok) => {
    nonNeg(inputTokens, 'inputTokens'); nonNeg(pricePerMTok, 'pricePerMTok');
    return inputTokens * pricePerMTok / 1e6;
  };
  // Tokens of one request: state + every question. The real count is usage.input_tokens in the response; this is an estimate.
  M.requestTokens = (stateTokens, questionTokens) => {
    nonNeg(stateTokens, 'stateTokens');
    if (!Array.isArray(questionTokens)) throw new RangeError('questionTokens must be an array');
    questionTokens.forEach(q => nonNeg(q, 'questionTokens item'));
    return stateTokens + questionTokens.reduce((a, b) => a + b, 0);
  };
  M.contextFit = (stateTokens, questionTokens, limits = M.DOCS) => {
    const total = M.requestTokens(stateTokens, questionTokens);
    const stateAndLongest = stateTokens + Math.max(0, ...questionTokens);
    return { total, stateAndLongest, fitsTotal: total <= limits.requestTokens, fitsStateAndLongest: stateAndLongest <= limits.stateAndQuestionTokens };
  };
  // Calls per second a client can sustain: `concurrency` requests in flight, each taking `latencyMs`.
  M.throughputRps = (concurrency, latencyMs) => { positive(concurrency, 'concurrency'); positive(latencyMs, 'latencyMs'); return concurrency * 1000 / latencyMs; };
  // Headroom before 429: both limits apply, the tighter one binds. headroom > 1 means room to grow; < 1 means expect 429.
  // The request limit is per second in the 31.10.2026 docs; requestsPerMin is still accepted (divided by 60) for older callers.
  M.rateHeadroom = ({ tokensPerRequest, requestsPerSecond, tokensPerSec = M.EXAMPLE_LIMITS.tokensPerSec, requestsPerSec, requestsPerMin }) => {
    if (requestsPerSec === undefined) requestsPerSec = requestsPerMin === undefined ? M.EXAMPLE_LIMITS.requestsPerSec : requestsPerMin / 60;
    positive(tokensPerRequest, 'tokensPerRequest'); positive(requestsPerSecond, 'requestsPerSecond');
    positive(tokensPerSec, 'tokensPerSec'); positive(requestsPerSec, 'requestsPerSec');
    const usedTokensPerSec = tokensPerRequest * requestsPerSecond, usedRequestsPerMin = requestsPerSecond * 60;
    const maxByTokens = tokensPerSec / tokensPerRequest, maxByRequests = requestsPerSec;
    const maxRps = Math.min(maxByTokens, maxByRequests);
    return {
      usedTokensPerSec, usedRequestsPerSec: requestsPerSecond, usedRequestsPerMin, tokenShare: usedTokensPerSec / tokensPerSec, requestShare: requestsPerSecond / requestsPerSec,
      maxRps, binding: maxByTokens < maxByRequests ? 'tokens' : 'requests', headroom: maxRps / requestsPerSecond, over: requestsPerSecond > maxRps
    };
  };
  // Lower bound on the time to push `requests` calls through at the sustainable rate (ignores latency and retries).
  M.batchSeconds = (requests, rps) => { nonNeg(requests, 'requests'); positive(rps, 'rps'); return requests / rps; };
  // Price comparison: the other model's prices are supplied by the user (nothing is assumed). Returns null ratio when the other cost is zero.
  M.compareCostUsd = ({ tsInputTokens, tsPricePerMTok = M.DOCS.pricePerMTok, otherInputTokens, otherOutputTokens, otherInPricePerMTok, otherOutPricePerMTok }) => {
    // the default price of inputCostUsd is TypeSafe's, so a missing price of the other model must not fall through to it
    if (!Number.isFinite(otherInPricePerMTok) || !Number.isFinite(otherOutPricePerMTok)) throw new RangeError('the other model prices must be provided');
    const ts = M.inputCostUsd(tsInputTokens, tsPricePerMTok);
    const other = M.inputCostUsd(otherInputTokens, otherInPricePerMTok) + M.inputCostUsd(otherOutputTokens, otherOutPricePerMTok);
    return { tsUsd: ts, otherUsd: other, ratio: ts > 0 && other > 0 ? other / ts : null };
  };

  /* Retry schedule (station 17). Illustration of exponential backoff for 429/529: TypeSafe documents "exponential backoff"
     and honouring retry-after, but not its constants, so base/factor/cap here are ours. */
  M.backoffDelaysMs = ({ baseMs = 500, factor = 2, capMs = 30000, retries = 5, retryAfterMs = [] } = {}) => {
    positive(baseMs, 'baseMs'); positive(capMs, 'capMs');
    if (!Number.isFinite(factor) || factor < 1) throw new RangeError('factor must be at least 1');
    if (!Number.isInteger(retries) || retries < 0) throw new RangeError('retries must be a non-negative integer');
    return Array.from({ length: retries }, (_, i) => {
      const hint = retryAfterMs[i];
      return Number.isFinite(hint) && hint >= 0 ? hint : Math.min(capMs, baseMs * Math.pow(factor, i));
    });
  };

  if (typeof module !== 'undefined' && module.exports) module.exports = M;
  root.TSMath = M;
})(typeof globalThis !== 'undefined' ? globalThis : this);
