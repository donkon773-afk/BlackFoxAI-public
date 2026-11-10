/* Раздел 19 «Конструктор»: обучаемый MLP и конфигуратор Transformer. */

/* ================= Движок MLP (без DOM; проверяется тестами в Node: tests/builder.test.js) =================
   Веса слоя l: W[l][j·nin + i] — от входа i к нейрону j (как в разделе 04). Вся арифметика в Float64. */
(function (A) {
  'use strict';

  /* тот же генератор, что A.rng в core.js: движок не зависит от DOM и работает в Node */
  const rng = seed => {
    let s = seed >>> 0;
    return () => {
      s = (s + 0x6D2B79F5) | 0;
      let t = Math.imul(s ^ (s >>> 15), 1 | s);
      t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
      return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
    };
  };
  const randn = r => {
    let u = 0, v = 0;
    while (u === 0) u = r();
    while (v === 0) v = r();
    return Math.sqrt(-2 * Math.log(u)) * Math.cos(2 * Math.PI * v);
  };
  const shuffle = (arr, r) => {
    for (let i = arr.length - 1; i > 0; i--) { const j = Math.floor(r() * (i + 1)); const t = arr[i]; arr[i] = arr[j]; arr[j] = t; }
    return arr;
  };

  /* ---------- данные: точки в квадрате [−1, 1]², класс задаётся до добавления шума ---------- */
  const inBox = r => [r() * 2 - 1, r() * 2 - 1];
  const until = (r, ok) => { for (;;) { const p = inBox(r); if (ok(p[0], p[1])) return p; } };
  const spiral = k => (r, c) => {
    const t = r(), rad = 0.05 + 0.9 * t, th = t * 3.2 * Math.PI + 2 * Math.PI * c / k;
    return [rad * Math.sin(th), rad * Math.cos(th)];
  };
  const DATA = {
    gauss: { n: 'Два облака', k: 2, gen: (r, c) => { const m = c ? 0.45 : -0.45; return [m + 0.22 * randn(r), m + 0.22 * randn(r)]; } },
    circle: { n: 'Круг', k: 2, gen: (r, c) => {
      const th = r() * 2 * Math.PI, rad = c ? 0.5 * Math.sqrt(r()) : 0.65 + 0.3 * r();
      return [rad * Math.cos(th), rad * Math.sin(th)];
    } },
    xor: { n: 'XOR (четверти)', k: 2, gen: (r, c) => until(r, (x, y) => Math.abs(x) > 0.05 && Math.abs(y) > 0.05 && (x * y > 0) === (c === 1)) },
    moons: { n: 'Полумесяцы', k: 2, gen: (r, c) => {
      // make_moons из scikit-learn, сдвинутые и сжатые в квадрат
      const t = r() * Math.PI, X = c ? 1 - Math.cos(t) : Math.cos(t), Y = c ? 0.5 - Math.sin(t) : Math.sin(t);
      return [(X - 0.5) / 1.6, (Y - 0.25) / 1.6];
    } },
    spiral: { n: 'Спираль', k: 2, gen: spiral(2) },
    checker: { n: 'Шахматка 4×4', k: 2, gen: (r, c) => until(r, (x, y) => (Math.floor((x + 1) * 2) + Math.floor((y + 1) * 2)) % 2 === c) },
    blobs3: { n: 'Три облака (3 класса)', k: 3, gen: (r, c) => {
      const a = Math.PI / 2 + 2 * Math.PI * c / 3;
      return [0.55 * Math.cos(a) + 0.2 * randn(r), 0.55 * Math.sin(a) + 0.2 * randn(r)];
    } },
    spiral3: { n: 'Спираль (3 класса)', k: 3, gen: spiral(3) }
  };
  /* n точек поровну по классам; шум — гауссов сдвиг σ; testFrac — доля отложенной выборки */
  const makeData = (kind, o) => {
    o = Object.assign({ n: 200, noise: 0, testFrac: 0, seed: 1 }, o);
    const D = DATA[kind], r = rng(o.seed * 2654435761 + 17), pts = [];
    for (let i = 0; i < o.n; i++) {
      const c = i % D.k, p = D.gen(r, c);
      pts.push([p[0] + o.noise * randn(r), p[1] + o.noise * randn(r), c]);
    }
    shuffle(pts, r);
    const nt = Math.round(o.n * o.testFrac);
    return { k: D.k, test: pts.slice(0, nt), train: pts.slice(nt) };
  };

  /* ---------- входные признаки ---------- */
  const FEATURES = {
    x: { t: 'x', f: (x, y) => x },
    y: { t: 'y', f: (x, y) => y },
    x2: { t: 'x²', f: (x, y) => x * x },
    y2: { t: 'y²', f: (x, y) => y * y },
    xy: { t: 'x·y', f: (x, y) => x * y },
    sinx: { t: 'sin πx', f: (x, y) => Math.sin(Math.PI * x) },
    siny: { t: 'sin πy', f: (x, y) => Math.sin(Math.PI * y) }
  };
  const featurize = (feats, x, y) => { const v = new Float64Array(feats.length); feats.forEach((k, i) => { v[i] = FEATURES[k].f(x, y); }); return v; };

  /* ---------- активации: f(z) и производная df(z, h), где h = f(z) ---------- */
  const sigm = z => z >= 0 ? 1 / (1 + Math.exp(-z)) : Math.exp(z) / (1 + Math.exp(z));
  const GC = Math.sqrt(2 / Math.PI), GA = 0.044715, LEAK = 0.01;
  const ACTS = {
    relu: { t: 'ReLU', f: z => z > 0 ? z : 0, df: z => z > 0 ? 1 : 0 },
    leaky: { t: 'Leaky ReLU', f: z => z > 0 ? z : LEAK * z, df: z => z > 0 ? 1 : LEAK },
    tanh: { t: 'tanh', f: Math.tanh, df: (z, h) => 1 - h * h },
    sigmoid: { t: 'Сигмоида', f: sigm, df: (z, h) => h * (1 - h) },
    // GELU в приближении через tanh (Hendrycks, Gimpel, 2016; так она устроена в GPT-2)
    gelu: { t: 'GELU', f: z => 0.5 * z * (1 + Math.tanh(GC * (z + GA * z * z * z))),
      df: z => { const th = Math.tanh(GC * (z + GA * z * z * z)); return 0.5 * (1 + th) + 0.5 * z * (1 - th * th) * GC * (1 + 3 * GA * z * z); } },
    silu: { t: 'SiLU (Swish)', f: z => z * sigm(z), df: z => { const s = sigm(z); return s * (1 + z * (1 - s)); } }
  };

  /* ---------- инициализация весов (смещения всегда 0) ---------- */
  const INITS = {
    he: { t: 'He', sd: (nin) => Math.sqrt(2 / nin) },
    glorot: { t: 'Glorot (Xavier)', sd: (nin, nout) => Math.sqrt(2 / (nin + nout)) },
    lecun: { t: 'LeCun', sd: (nin) => Math.sqrt(1 / nin) },
    zeros: { t: 'Нули', sd: () => 0 },
    big: { t: 'Слишком крупная (σ = 1)', sd: () => 1 }
  };

  const OPTS = { sgd: 'SGD', momentum: 'Momentum', adam: 'Adam', adamw: 'AdamW' };
  const B1 = 0.9, B2 = 0.999, EPS = 1e-8, MOM = 0.9;

  const DEF = { feats: ['x', 'y'], hidden: [6, 6], act: 'tanh', out: 'sigmoid', k: 2, init: 'glorot', seed: 1,
    opt: 'adam', lr: 0.03, batch: 0, l2: 0, dropout: 0, clip: 0, sched: 'const', warmup: 100, tEnd: 3000 };

  /* ---------- сеть ---------- */
  const create = cfg => {
    cfg = Object.assign({}, DEF, cfg);
    if (cfg.out === 'sigmoid' && cfg.k !== 2) throw new Error('сигмоидный выход — только для двух классов');
    const nOut = cfg.out === 'sigmoid' ? 1 : cfg.k;
    const sizes = [cfg.feats.length].concat(cfg.hidden, [nOut]);
    const r = rng(cfg.seed * 7919 + 13), init = INITS[cfg.init];
    const W = [], b = [];
    for (let l = 0; l < sizes.length - 1; l++) {
      const nin = sizes[l], nout = sizes[l + 1], sd = init.sd(nin, nout), w = new Float64Array(nin * nout);
      for (let q = 0; q < w.length; q++) w[q] = sd ? sd * randn(r) : 0;
      W.push(w); b.push(new Float64Array(nout));
    }
    const zeros = () => W.map(w => new Float64Array(w.length)).concat(b.map(v => new Float64Array(v.length)));
    return { cfg, sizes, W, b, t: 0, epoch: 0, m: zeros(), v: zeros(), drng: rng(cfg.seed * 31 + 7), perm: null, cur: 0, diverged: false };
  };
  const paramCount = sizes => { let n = 0; for (let l = 0; l < sizes.length - 1; l++) n += sizes[l] * sizes[l + 1] + sizes[l + 1]; return n; };

  /* прямой проход одного примера. dr — генератор масок dropout (null — без dropout).
     Возвращает z (до активации), h (после активации, до dropout), a (вход следующего слоя), mask. */
  const forward = (net, inp, dr) => {
    const { sizes, W, b, cfg } = net, L = W.length, act = ACTS[cfg.act], p = dr ? cfg.dropout : 0, keep = 1 / (1 - p);
    const z = [], h = [], a = [inp], mask = [];
    for (let l = 0; l < L; l++) {
      const nin = sizes[l], nout = sizes[l + 1], Wl = W[l], bl = b[l], al = a[l];
      const zl = new Float64Array(nout);
      for (let j = 0; j < nout; j++) { let s = bl[j]; const o = j * nin; for (let i = 0; i < nin; i++) s += Wl[o + i] * al[i]; zl[j] = s; }
      z.push(zl);
      if (l === L - 1) break;
      const hl = new Float64Array(nout), an = new Float64Array(nout), ml = p ? new Float64Array(nout) : null;
      for (let j = 0; j < nout; j++) {
        hl[j] = act.f(zl[j]);
        if (p) { ml[j] = dr() < p ? 0 : keep; an[j] = hl[j] * ml[j]; } else an[j] = hl[j];
      }
      h.push(hl); a.push(an); mask.push(ml);
    }
    return { z, h, a, mask, logits: z[L - 1] };
  };
  /* вероятности классов по логитам: для сигмоидного выхода — [1 − p, p] */
  const probs = (net, logits) => {
    if (net.cfg.out === 'sigmoid') { const p = sigm(logits[0]); return [1 - p, p]; }
    let mx = -Infinity; for (const v of logits) if (v > mx) mx = v;
    let s = 0; const e = Array.from(logits, v => { const x = Math.exp(v - mx); s += x; return x; });
    return e.map(v => v / s);
  };
  const softplus = z => z > 0 ? z + Math.log1p(Math.exp(-z)) : Math.log1p(Math.exp(z));
  /* потери одного примера по логитам (устойчиво численно) и δ = ∂L/∂logits = p − y */
  const lossDelta = (net, logits, c) => {
    if (net.cfg.out === 'sigmoid') {
      const zz = logits[0];
      return { loss: softplus(zz) - c * zz, delta: new Float64Array([sigm(zz) - c]) };
    }
    let mx = -Infinity; for (const v of logits) if (v > mx) mx = v;
    let s = 0; for (const v of logits) s += Math.exp(v - mx);
    const lse = mx + Math.log(s), d = new Float64Array(logits.length);
    for (let j = 0; j < logits.length; j++) d[j] = Math.exp(logits[j] - lse) - (j === c ? 1 : 0);
    return { loss: lse - logits[c], delta: d };
  };
  const useL2 = cfg => cfg.l2 > 0 && cfg.opt !== 'adamw';
  const l2Term = net => { let s = 0; net.W.forEach(w => { for (const x of w) s += x * x; }); return 0.5 * net.cfg.l2 * s; };

  /* средние потери по батчу и градиенты (при L2 — вместе со штрафом λ/2·ΣW²).
     dr — генератор масок dropout (null — без dropout). */
  const lossGrad = (net, batch, dr) => {
    const { sizes, W, cfg } = net, L = W.length, act = ACTS[cfg.act];
    const gW = W.map(w => new Float64Array(w.length)), gb = net.b.map(v => new Float64Array(v.length));
    let loss = 0;
    for (const pt of batch) {
      const inp = featurize(cfg.feats, pt[0], pt[1]);
      const f = forward(net, inp, dr);
      const ld = lossDelta(net, f.logits, pt[2]);
      loss += ld.loss;
      let d = ld.delta;
      for (let l = L - 1; l >= 0; l--) {
        const nin = sizes[l], nout = sizes[l + 1], al = f.a[l], Wl = W[l], g = gW[l];
        for (let j = 0; j < nout; j++) { const dj = d[j], o = j * nin; gb[l][j] += dj; for (let i = 0; i < nin; i++) g[o + i] += dj * al[i]; }
        if (l === 0) break;
        const nd = new Float64Array(nin), zl = f.z[l - 1], hl = f.h[l - 1], ml = f.mask[l - 1];
        for (let i = 0; i < nin; i++) {
          let s = 0; for (let j = 0; j < nout; j++) s += Wl[j * nin + i] * d[j];
          nd[i] = s * (ml ? ml[i] : 1) * act.df(zl[i], hl[i]);
        }
        d = nd;
      }
    }
    const n = batch.length || 1;
    gW.forEach(g => { for (let q = 0; q < g.length; q++) g[q] /= n; });
    gb.forEach(g => { for (let q = 0; q < g.length; q++) g[q] /= n; });
    loss /= n;
    const data = loss;
    if (useL2(cfg)) {
      loss += l2Term(net);
      gW.forEach((g, l) => { const w = W[l]; for (let q = 0; q < g.length; q++) g[q] += cfg.l2 * w[q]; });
    }
    return { loss, data, gW, gb };
  };

  /* расписание скорости обучения: постоянная или warmup + косинус (η_min = 0,1·η_max) */
  const lrAt = (cfg, t) => {
    if (cfg.sched !== 'cosine') return cfg.lr;
    const mx = cfg.lr, mn = 0.1 * cfg.lr, tw = Math.max(1, cfg.warmup), te = Math.max(tw + 1, cfg.tEnd);
    if (t < tw) return mx * t / tw;
    if (t >= te) return mn;
    return mn + 0.5 * (mx - mn) * (1 + Math.cos(Math.PI * (t - tw) / (te - tw)));
  };

  /* шаг оптимизатора по готовым градиентам; возвращает норму градиента (до обрезки), нормы по слоям и η */
  const applyGrads = (net, gW, gb) => {
    const cfg = net.cfg;
    net.t++;
    const t = net.t, lr = lrAt(cfg, t);
    let ss = 0; const layerNorm = gW.map(g => { let s = 0; for (const x of g) s += x * x; ss += s; return Math.sqrt(s); });
    gb.forEach(g => { for (const x of g) ss += x * x; });
    const norm = Math.sqrt(ss), sc = cfg.clip > 0 && norm > cfg.clip ? cfg.clip / norm : 1;
    const P = net.W.concat(net.b), G = gW.concat(gb), nW = net.W.length;
    const c1 = 1 - Math.pow(B1, t), c2 = 1 - Math.pow(B2, t);
    for (let a = 0; a < P.length; a++) {
      const p = P[a], g = G[a], m = net.m[a], v = net.v[a], decay = cfg.opt === 'adamw' && a < nW ? cfg.l2 : 0;
      for (let q = 0; q < p.length; q++) {
        const gq = g[q] * sc;
        if (cfg.opt === 'sgd') p[q] -= lr * gq;
        else if (cfg.opt === 'momentum') { m[q] = MOM * m[q] + gq; p[q] -= lr * m[q]; }
        else {
          m[q] = B1 * m[q] + (1 - B1) * gq; v[q] = B2 * v[q] + (1 - B2) * gq * gq;
          p[q] -= lr * ((m[q] / c1) / (Math.sqrt(v[q] / c2) + EPS) + decay * p[q]);
        }
      }
    }
    return { norm, layerNorm, lr, clipped: sc < 1 };
  };

  /* один шаг обучения на очередном мини-батче (batch = 0 — весь набор) */
  const step = (net, train) => {
    const cfg = net.cfg, B = cfg.batch > 0 ? Math.min(cfg.batch, train.length) : train.length;
    if (!net.perm || net.perm.length !== train.length) { net.perm = train.map((_, i) => i); net.cur = train.length; }
    if (net.cur + B > train.length) { shuffle(net.perm, net.drng); net.cur = 0; }
    const batch = []; for (let q = 0; q < B; q++) batch.push(train[net.perm[net.cur + q]]);
    net.cur += B;
    const lg = lossGrad(net, batch, cfg.dropout > 0 ? net.drng : null);
    const st = applyGrads(net, lg.gW, lg.gb);
    net.epoch += B / train.length;
    let finite = Number.isFinite(lg.loss);
    if (finite) for (const w of net.W) { for (const x of w) if (!Number.isFinite(x)) { finite = false; break; } if (!finite) break; }
    if (!finite) net.diverged = true;
    return Object.assign(st, { loss: lg.loss, data: lg.data, diverged: !finite });
  };

  /* оценка без dropout: средние потери (без штрафа), точность, «мёртвые» ReLU-нейроны
     (выход 0 на всех примерах набора): доля и маски по слоям (1 — живой) */
  const evaluate = (net, set) => {
    const cfg = net.cfg, alive = cfg.act === 'relu' ? net.sizes.slice(1, -1).map(n => new Uint8Array(n)) : null;
    let loss = 0, ok = 0;
    for (const pt of set) {
      const f = forward(net, featurize(cfg.feats, pt[0], pt[1]), null);
      loss += lossDelta(net, f.logits, pt[2]).loss;
      const pr = probs(net, f.logits);
      let best = 0; for (let j = 1; j < pr.length; j++) if (pr[j] > pr[best]) best = j;
      if (best === pt[2]) ok++;
      if (alive) f.h.forEach((hl, l) => { for (let j = 0; j < hl.length; j++) if (hl[j] > 0) alive[l][j] = 1; });
    }
    const n = set.length || 1;
    let deadN = 0, hid = 0;
    if (alive) alive.forEach(d => { hid += d.length; for (const x of d) if (!x) deadN++; });
    return { loss: set.length ? loss / n : NaN, acc: set.length ? ok / n : NaN, dead: alive ? (hid ? deadN / hid : 0) : null, alive };
  };

  /* предсказание в точке плоскости: вероятности классов */
  const predict = (net, x, y) => probs(net, forward(net, featurize(net.cfg.feats, x, y), null).logits);
  /* выходы скрытого нейрона (l, j) в точке — для карт «что видит нейрон» */
  const neuron = (net, x, y, l, j) => forward(net, featurize(net.cfg.feats, x, y), null).h[l][j];

  /* проверка градиентов: backprop против центральных разностей по каждому параметру.
     Маски dropout фиксированы (тот же сид в каждом вычислении), штраф L2 входит в потери.
     Параметр «сходится», если |Δ| ≤ tol·max(|числ.|, |аналит.|) или |Δ| ниже порога округления 10·ε·|L|/h:
     у почти нулевых градиентов относительная ошибка измеряла бы шум double, а не backprop. */
  const gradCheck = (net, batch, o) => {
    o = Object.assign({ h: 1e-5, seed: 12345, tol: 1e-6, max: Infinity }, o);
    const dr = () => net.cfg.dropout > 0 ? rng(o.seed) : null;
    const an = lossGrad(net, batch, dr());
    const floor = 10 * Number.EPSILON * Math.max(1, Math.abs(an.loss)) / o.h;
    const P = net.W.concat(net.b), G = an.gW.concat(an.gb), errs = [];
    // при o.max меньше числа параметров — равномерная выборка по всем тензорам
    const all = []; P.forEach((p, a) => { for (let q = 0; q < p.length; q++) all.push([a, q]); });
    const stride = all.length > o.max ? all.length / o.max : 1, pick = [];
    for (let s = 0; s < all.length && pick.length < o.max; s += stride) pick.push(all[Math.floor(s)]);
    let worst = { rel: 0 }, bad = 0;
    for (const [a, q] of pick) {
      const keep = P[a][q];
      P[a][q] = keep + o.h; const lp = lossGrad(net, batch, dr()).loss;
      P[a][q] = keep - o.h; const lm = lossGrad(net, batch, dr()).loss;
      P[a][q] = keep;
      const num = (lp - lm) / (2 * o.h), ana = G[a][q], diff = Math.abs(num - ana), mag = Math.max(Math.abs(num), Math.abs(ana));
      const rel = diff / Math.max(mag, 1e-12);
      errs.push(rel);
      if (diff > o.tol * mag && diff > floor) bad++;
      if (rel > worst.rel) worst = { rel, diff, tensor: a, idx: q, num, ana };
    }
    errs.sort((x, y) => x - y);
    return { n: errs.length, total: all.length, bad, floor, max: errs[errs.length - 1], median: errs[errs.length >> 1], share: t => errs.filter(e => e > t).length / errs.length, worst };
  };

  /* ---------- состояние стенда → конфигурация сети ---------- */
  const STATE = { data: 'circle', n: 200, noise: 0.05, test: 0.25, dseed: 1, feats: ['x', 'y'], hidden: [6, 6], act: 'tanh', out: 'sigmoid',
    init: 'glorot', wseed: 1, opt: 'adam', lr: 0.03, batch: 0, l2: 0, dropout: 0, sched: 'const', tEnd: 3000, clip: 0 };
  const REC_INIT = { relu: 'he', leaky: 'he', gelu: 'he', silu: 'he', tanh: 'glorot', sigmoid: 'glorot' };
  const DEF_LR = { sgd: 0.3, momentum: 0.05, adam: 0.01, adamw: 0.01 };
  const LR_HI = { sgd: 2, momentum: 0.3, adam: 0.1, adamw: 0.1 }, LR_LO = { sgd: 0.003, momentum: 0.001, adam: 1e-4, adamw: 1e-4 };
  const toCfg = S => ({ feats: S.feats.slice(), hidden: S.hidden.slice(), act: S.act, out: S.out, k: DATA[S.data].k, init: S.init, seed: S.wseed,
    opt: S.opt, lr: S.lr, batch: S.batch, l2: S.l2, dropout: S.dropout, clip: S.clip, sched: S.sched, warmup: Math.max(1, Math.round(S.tEnd * 0.05)), tEnd: S.tEnd });
  const ru = (x, d) => Number(x).toLocaleString('ru-RU', { maximumFractionDigits: d == null ? 3 : d });
  const sup = n => String(n).split('').map(c => '⁰¹²³⁴⁵⁶⁷⁸⁹'[c]).join('');

  /* ---------- проверка совместимости настроек (до обучения) ----------
     lvl: bad — обучать нельзя; warn — будет плохо; info — полезно знать. fix — частичное состояние, которое исправляет. */
  const checks = S => {
    const out = [], D = DATA[S.data], k = D.k, H = S.hidden, nH = H.length, f = new Set(S.feats);
    const add = (id, lvl, text, fix, fixT) => out.push({ id, lvl, text, fix, fixT });
    if (!S.feats.length) add('nofeat', 'bad', 'Не выбран ни один входной признак: сети нечего получать на вход.', { feats: ['x', 'y'] }, 'Включить x и y');
    if (S.out === 'sigmoid' && k > 2) add('sigm3', 'bad', `Сигмоидный выход даёт одну вероятность и различает только два класса, а в наборе «${D.n}» их ${k}.`, { out: 'softmax' }, 'Выход softmax');
    if (S.init === 'zeros' && nH) {
      if (S.act === 'sigmoid') add('zeros', 'warn', 'Нулевые веса: все нейроны слоя получают одинаковые градиенты и навсегда остаются копиями друг друга. Сеть по сути сжимается до одного нейрона на слой.', { init: 'glorot' }, 'Инициализация Glorot');
      else add('zeros', 'warn', `Нулевые веса: все скрытые нейроны выдают ${ACTS[S.act].t}(0) = 0, поэтому градиенты по весам всех слоёв равны нулю. Учится только смещение выхода, и сеть везде предсказывает одно и то же.`, { init: REC_INIT[S.act] }, 'Инициализация ' + INITS[REC_INIT[S.act]].t);
    }
    if (S.act === 'sigmoid' && nH >= 3) add('deepSigm', 'warn', `Производная сигмоиды не больше 0,25. На пути к первому слою градиент ${nH} раз умножается на неё, то есть ослабевает минимум в 4${sup(nH)} = ${ru(Math.pow(4, nH), 0)} раз, если веса его не усиливают, — и первые слои почти не учатся.`, { act: 'tanh' }, 'Активация tanh');
    if ((S.act === 'relu' || S.act === 'leaky') && (S.init === 'glorot' || S.init === 'lecun') && nH >= 3) add('reluInit', 'warn', `ReLU обнуляет отрицательную половину сигнала, и при инициализации ${INITS[S.init].t} дисперсия активаций падает примерно вдвое на каждом слое (He и др., 2015). Для ReLU рассчитана инициализация He: σ² = 2/n.`, { init: 'he' }, 'Инициализация He');
    if (S.init === 'big' && nH) {
      if (S.act === 'tanh' || S.act === 'sigmoid') add('bigInit', 'warn', `При σ = 1 взвешенные суммы z велики (их разброс растёт как √n_вход), ${ACTS[S.act].t} уходит в насыщение, где производная почти ноль.`, { init: 'glorot' }, 'Инициализация Glorot');
      else add('bigInit', 'warn', 'При σ = 1 и ReLU-подобной активации дисперсия сигнала растёт примерно в n/2 раз на каждом слое: активации и градиенты взрываются.', { init: 'he' }, 'Инициализация He');
    }
    const lrHi = LR_HI[S.opt], lrLo = LR_LO[S.opt];
    if (S.lr > lrHi) add('lrHigh', 'warn', S.opt === 'sgd' ? `η = ${ru(S.lr)} велика для SGD: шаг может перепрыгивать минимум, и loss начнёт скакать или расти.`
      : S.opt === 'momentum' ? `η = ${ru(S.lr)} велика для Momentum: при β = 0,9 инерция увеличивает эффективный шаг примерно в 1/(1 − β) = 10 раз.`
      : `η = ${ru(S.lr)} велика для ${OPTS[S.opt]}: каждый вес сдвигается за шаг примерно на η, то есть на ${ru(S.lr)} — это грубые скачки для весов порядка единицы.`, { lr: DEF_LR[S.opt], _restart: true }, 'η = ' + ru(DEF_LR[S.opt]) + ', заново');
    if (S.lr < lrLo) add('lrLow', 'info', `η = ${ru(S.lr, 5)} очень мала для ${OPTS[S.opt]}: обучение пойдёт, но медленно.`, { lr: DEF_LR[S.opt] }, 'η = ' + ru(DEF_LR[S.opt]));
    if (!nH) {
      const lin = { gauss: f.has('x') || f.has('y'), blobs3: f.has('x') && f.has('y'), circle: f.has('x2') && f.has('y2'), xor: f.has('xy') }[S.data];
      if (!lin) {
        const hint = S.data === 'circle' ? { t: 'Круг становится прямой в координатах (x², y²): граница x² + y² = r².', fix: { feats: Array.from(new Set(S.feats.concat(['x2', 'y2']))) }, ft: 'Добавить x² и y²' }
          : S.data === 'xor' ? { t: 'XOR становится прямой в координате x·y: класс задаётся её знаком.', fix: { feats: Array.from(new Set(S.feats.concat(['xy']))) }, ft: 'Добавить x·y' }
          : { t: 'Для этого набора готового признака нет — нужны скрытые слои.', fix: { hidden: [8, 8] }, ft: 'Два слоя по 8' };
        add('linear', 'warn', 'Без скрытых слоёв граница решений — прямая в пространстве признаков. ' + hint.t, hint.fix, hint.ft);
      }
    }
    if (S.dropout > 0 && !nH) add('dropNoHidden', 'info', 'Dropout здесь выключает только скрытые нейроны: без скрытых слоёв он ни на что не влияет.');
    if (S.dropout >= 0.3 && nH && Math.min(...H) <= 4) {
      const n = Math.min(...H);
      add('dropNarrow', 'warn', `В слое из ${n} нейронов при p = ${ru(S.dropout, 2)} все они выключаются одновременно с вероятностью p^${n} ≈ ${ru(Math.pow(S.dropout, n) * 100, 2)}% — тогда сигнал не проходит вовсе. В среднем работают ${ru((1 - S.dropout) * n, 1)} нейрона из ${n}.`, { dropout: 0.1 }, 'p = 0,1');
    }
    if (S.opt === 'adam' && S.l2 > 0) add('l2Adam', 'info', 'С Adam штраф L2 проходит через адаптивный шаг: веса с большими градиентами он почти не трогает, а веса с маленькими тянет к нулю сильно. AdamW вместо этого уменьшает каждый вес на η·λ·w за шаг, одинаково для всех (Loshchilov, Hutter, 2019). Одинаковые λ у них не сравнимы: при η = 0,01 и λ = 0,01 AdamW уменьшает вес всего на 0,01% за шаг.');
    if (S.opt === 'adamw' && S.l2 > 0 && S.lr * S.l2 < 1e-4) add('wdWeak', 'info', `AdamW уменьшает веса на η·λ = ${ru(S.lr * S.l2 * 100, 4)}% за шаг — это слабая регуляризация. У LLM λ = 0,1 при η порядка 10⁻⁴, но и шагов сотни тысяч.`);
    if (S.out === 'softmax' && k === 2) add('softmax2', 'info', 'Для двух классов softmax эквивалентен сигмоиде от разности двух логитов, но параметров в выходном слое вдвое больше: 2·(n + 1) вместо n + 1.', { out: 'sigmoid' }, 'Выход сигмоида');
    if (S.test === 0) add('noTest', 'info', 'Нет отложенных точек: переобучение не будет видно, потому что loss на обучающих данных при обучении падает почти всегда.', { test: 0.25 }, 'Отложить 25%');
    const nTr = Math.round(S.n * (1 - S.test)), P = paramCount([S.feats.length].concat(H, [S.out === 'sigmoid' ? 1 : k]));
    if (S.noise > 0 && nTr > 0 && P > 3 * nTr) add('overparam', 'info', `Параметров (${ru(P, 0)}) в ${ru(P / nTr, 1)} раза больше, чем обучающих точек (${nTr}): сеть способна запомнить каждую точку вместе с шумом. Следите за loss на отложенных.`);
    return out;
  };

  /* ---------- сценарии «что попробовать»: каждое утверждение текста проверяется в tests/builder.test.js ---------- */
  const SCENARIOS = [
    { id: 'linear', t: 'Прямая против круга', s: { data: 'circle', feats: ['x', 'y'], hidden: [], act: 'tanh', opt: 'adam', lr: 0.05 },
      d: 'Без скрытых слоёв сеть — это логистическая регрессия: граница всегда прямая, и круг ею не отделить (около 54%, почти угадывание). Включите признаки x² и y²: в этих координатах круг становится прямой, и та же сеть без единого скрытого нейрона даёт около 99%.' },
    { id: 'spiral', t: 'Спираль: нужна глубина', s: { data: 'spiral', noise: 0.03, hidden: [12, 12, 12], act: 'tanh', init: 'glorot', opt: 'adam', lr: 0.02 },
      d: 'Спираль не отделить ни прямой, ни одним готовым признаком. Три слоя по 12 нейронов с tanh и Adam справляются за несколько сотен шагов. Посмотрите на карты нейронов: первый слой видит полосы, следующие собирают из них витки.' },
    { id: 'vanish', t: 'Затухание градиента', s: { hidden: [8, 8, 8, 8, 8, 8], act: 'sigmoid', init: 'glorot', opt: 'sgd', lr: 0.3 },
      d: 'Шесть сигмоидных слоёв и SGD. Производная сигмоиды не больше 0,25, и к первому слою градиент доходит ослабленным в десятки тысяч – миллионы раз (смотрите на столбики норм). Сеть застревает на угадывании: loss ≈ ln 2 ≈ 0,69. Каждое из трёх лекарств даёт 100%: активация tanh, оптимизатор Adam или ReLU с инициализацией He.' },
    { id: 'dead', t: 'Мёртвые ReLU', s: { hidden: [8, 8, 8], act: 'relu', init: 'he', opt: 'sgd', lr: 3 },
      d: 'ReLU, SGD и η = 3. Первые же большие шаги сдвигают веса так, что у половины нейронов и больше z < 0 на всех точках. Производная ReLU там равна нулю — такие нейроны уже не оживут, даже если потом уменьшить η (на схеме они перечёркнуты). Лечится с начала обучения: при η = 0,3 сеть учится до 100%. Leaky ReLU (0,01·z вместо нуля) не даёт нейронам умереть окончательно, но при η = 3 доучивается лишь за пару тысяч шагов.' },
    { id: 'bigstep', t: 'Слишком большой шаг', s: { hidden: [6, 6], act: 'tanh', init: 'glorot', opt: 'sgd', lr: 50 },
      d: 'SGD с η = 50: каждый шаг перелетает минимум, loss скачет в десятки раз выше стартового 0,69, точность около 50%. Уменьшайте η в 10 раз, пока кривая не станет гладкой.' },
    { id: 'overfit', t: 'Переобучение', s: { data: 'moons', n: 80, noise: 0.25, test: 0.5, hidden: [16, 16, 16], act: 'relu', init: 'he', opt: 'adam', lr: 0.01 },
      d: 'Обучающих точек 40, шум сильный, а параметров у сети 609. Скоро она безошибочно классифицирует обучающие точки вместе с шумом, а loss на отложенных растёт в разы: сеть сверхуверенно ошибается на новых точках. Включите L2 λ = 0,01 — loss на отложенных остановится около 0,6. Точность при этом почти не изменится: шум в данных не устранить.' },
    { id: 'zeros', t: 'Нулевые веса', s: { hidden: [6, 6], act: 'tanh', init: 'zeros', opt: 'adam', lr: 0.03 },
      d: 'Все веса равны нулю, активация tanh. Скрытые нейроны выдают tanh(0) = 0, градиенты по всем весам нулевые: учится только смещение выхода, и сеть везде предсказывает одно и то же. С сигмоидой картина другая: нейроны учатся, но остаются точными копиями друг друга. Смените инициализацию на Glorot.' }
  ];

  /* ---------- диагностика во время обучения ----------
     R: { S, hist: [{e, trL, teL, trA, teA}], gnRatio: {min, max}, dead, diverged, steps } */
  const diagnose = R => {
    const out = [], S = R.S, k = DATA[S.data].k, h = R.hist, cur = h[h.length - 1];
    const add = (id, lvl, text, fix, fixT) => out.push({ id, lvl, text, fix, fixT });
    if (R.diverged) { add('diverged', 'bad', 'Обучение разошлось: loss или веса стали бесконечными (NaN). Шаг был так велик, что веса улетели. Уменьшите η или включите обрезку градиента.', { lr: S.lr / 10, clip: 1 }, 'η ÷ 10 и обрезка c = 1'); return out; }
    if (R.dead != null && R.dead >= 0.5) add('dead', 'warn', `${ru(R.dead * 100, 0)}% ReLU-нейронов «мертвы»: на всех обучающих точках z < 0, производная ReLU равна 0, и такой нейрон больше не учится. Обычно причина — слишком большой шаг; уменьшение η на ходу мёртвых не оживит, нужно начать заново.`,
      { lr: S.lr / 10, _restart: true }, 'η ÷ 10 и заново');
    // gnRatio — наименьшее и наибольшее отношение ‖∇W первого слоя‖ / ‖∇W последнего‖ за время, пока последний слой ещё учился
    const gr = R.gnRatio;
    if (gr && S.hidden.length >= 2) {
      const sug = S.opt === 'sgd' || S.opt === 'momentum' ? { opt: 'adam', lr: 0.01 } : null;
      const satur = S.lr > LR_HI[S.opt] && (S.act === 'tanh' || S.act === 'sigmoid');
      if (gr.min < 1e-3 && satur) add('vanish', 'warn', `Затухание градиента: у первого слоя норма градиента была в ${ru(1 / gr.min, 0)} раз меньше, чем у последнего. Здесь причина — слишком большой шаг: веса выросли, взвешенные суммы z стали огромными, и ${ACTS[S.act].t} ушла в насыщение, где её производная почти ноль.`,
        { lr: DEF_LR[S.opt], _restart: true }, 'η = ' + ru(DEF_LR[S.opt]) + ', заново');
      else if (gr.min < 1e-3) add('vanish', 'warn', `Затухание градиента: у первого слоя норма градиента была в ${ru(1 / gr.min, 0)} раз меньше, чем у последнего. Первые слои почти стоят на месте.`
        + (sug ? ' Adam делит шаг каждого веса на его собственный масштаб градиента и поэтому двигает и такие слои.' : ''), sug, sug ? 'Adam, η = 0,01' : null);
      else if (gr.max > 1e3) add('explode', 'warn', `Взрыв градиента: у первого слоя норма градиента была в ${ru(gr.max, 0)} раз больше, чем у последнего.`, { clip: 1 }, 'Обрезка c = 1');
    }
    if (cur && Number.isFinite(cur.teL)) {
      let im = 0; h.forEach((p, i) => { if (p.teL < h[im].teL) im = i; });
      const m = h[im];
      if (cur.teL > 1.2 * m.teL && cur.e - m.e >= 20 && cur.trL < 0.9 * m.trL)
        add('overfit', 'warn', `Переобучение: loss на отложенных точках вырос с ${ru(m.teL, 3)} (эпоха ${ru(m.e, 0)}) до ${ru(cur.teL, 3)}, а на обучающих продолжает падать. Сеть запоминает шум обучающих точек и становится сверхуверенной там, где ошибается.`,
          S.opt === 'adamw' ? { l2: 0.1 } : { l2: 0.01 }, S.opt === 'adamw' ? 'Weight decay λ = 0,1' : 'L2 λ = 0,01');
    }
    if (cur && R.steps >= 1500 && cur.trA < 1 / k + 0.1) add('stuck', 'info', `После ${ru(R.steps, 0)} шагов точность на обучающих ${ru(cur.trA * 100, 0)}% — почти как у угадывания (${ru(100 / k, 0)}%). Сеть не учится: проверьте предупреждения выше, признаки и ёмкость.`);
    return out;
  };

  /* ---------- сессия обучения: данные + сеть + история; один и тот же код в интерфейсе и в тестах ---------- */
  const LIVE = ['lr', 'batch', 'l2', 'dropout', 'clip', 'sched', 'tEnd']; // меняются на лету, без перезапуска
  const session = S0 => {
    const S = JSON.parse(JSON.stringify(S0));
    const d = makeData(S.data, { n: S.n, noise: S.noise, testFrac: S.test, seed: S.dseed });
    const net = create(toCfg(S));
    const R = { S, d, net, hist: [], gnRatio: null, gnWorst: null, gnEma: null, dead: null, alive: null, last: null };
    R.train = n => {
      for (let i = 0; i < n && !net.diverged; i++) {
        const st = step(net, d.train), L = st.layerNorm, gl = L[L.length - 1];
        R.gnEma = R.gnEma ? R.gnEma.map((g, j) => 0.8 * g + 0.2 * L[j]) : L.slice();
        if (gl > 1e-4 && L.length >= 3) {
          const r = L[0] / gl;
          if (!R.gnRatio || r < R.gnRatio.min) R.gnWorst = L.slice();
          R.gnRatio = R.gnRatio ? { min: Math.min(R.gnRatio.min, r), max: Math.max(R.gnRatio.max, r) } : { min: r, max: r };
        }
        R.last = st;
      }
      return R.last;
    };
    R.record = () => {
      const a = evaluate(net, d.train), b = evaluate(net, d.test);
      R.hist.push({ e: net.epoch, s: net.t, trL: a.loss, teL: b.loss, trA: a.acc, teA: b.acc });
      if (R.hist.length > 1600) R.hist = R.hist.filter((_, i) => i % 2 === 0 || i === R.hist.length - 1);
      R.dead = a.dead; R.alive = a.alive;
      return { a, b };
    };
    R.set = (key, v) => { S[key] = v; const c = toCfg(S); LIVE.forEach(k => { net.cfg[k === 'tEnd' ? 'tEnd' : k] = c[k]; }); net.cfg.warmup = c.warmup; };
    R.diag = () => diagnose({ S, hist: R.hist, gnRatio: R.gnRatio, dead: R.dead, diverged: net.diverged, steps: net.t });
    return R;
  };

  A.mlp = { rng, randn, DATA, makeData, FEATURES, featurize, ACTS, INITS, OPTS, DEF, create, paramCount, forward, probs, session, LIVE,
    lossDelta, lossGrad, lrAt, applyGrads, step, evaluate, predict, neuron, gradCheck,
    STATE, REC_INIT, DEF_LR, toCfg, checks, diagnose, SCENARIOS };
})(Atlas);

/* ================= Расчётное ядро Transformer (без DOM; tests/builder.test.js) =================
   Формулы памяти и скорости — те же, что у стенда раздела 20 (hardware.js, модуль hwcalc):
   70% пропускной способности памяти, 60% пика на decode, 50% на prefill, 40% на обучение,
   служебные 0,8 / 1,5 / 0,5 ГБ (GPU / Apple / CPU), AdamW 16 байт на параметр, активации с пересчётом.
   Обобщения: MoE, скользящее окно, h·d_head ≠ D, смещения, LayerNorm, обучаемые позиции. */
(function (A) {
  'use strict';
  const GiB = 1073741824;
  const clamp = (x, a, b) => Math.min(b, Math.max(a, x));
  const ru = (x, d) => Number(x).toLocaleString('ru-RU', { maximumFractionDigits: d == null ? 2 : d });

  /* форматы весов и KV-cache: бит на число с учётом масштабов групп */
  const WFMT = {
    fp32: { t: 'FP32', bits: 32 }, bf16: { t: 'BF16 / FP16', bits: 16 }, fp8: { t: 'FP8', bits: 8 }, q8: { t: 'INT8 · Q8_0', bits: 8.5 },
    q5km: { t: 'Q5_K_M', bits: 5.7 }, q4km: { t: 'Q4_K_M', bits: 4.85 }, int4: { t: 'INT4 (как в разделе 20)', bits: 4.5 }, mxfp4: { t: 'MXFP4', bits: 4.25 }
  };
  const KVFMT = { fp16: { t: 'FP16 / BF16', bits: 16 }, fp8: { t: 'FP8', bits: 8 }, q8: { t: 'Q8_0', bits: 8.5 }, q4: { t: 'Q4_0', bits: 4.5 } };

  /* пресеты: размерности из config.json на Hugging Face; ref — число параметров в safetensors.
     d_head не задан: у всех этих моделей head_dim = D/h, и при смене h он пересчитывается */
  const base = { dh: null, mlp: 'swiglu', norm: 'rms', bias: 'none', pos: 'rope', npos: 0, E: 1, k: 1, shared: 0, W: 0, swaEvery: 1, tied: false };
  const P0 = (o) => Object.assign({}, base, o);
  const PRESETS = {
    gpt2: P0({ n: 'GPT-2 small (124M)', L: 12, D: 768, h: 12, kv: 12, ff: 3072, V: 50257, tied: true, mlp: 'gelu', norm: 'ln', bias: 'all', pos: 'learned', npos: 1024, ctx: 1024, ropeBase: 0, ref: 124439808 }),
    l1b: P0({ n: 'Llama 3.2 1B', L: 16, D: 2048, h: 32, kv: 8, ff: 8192, V: 128256, tied: true, ctx: 131072, ropeBase: 500000, ref: 1235814400 }),
    l3b: P0({ n: 'Llama 3.2 3B', L: 28, D: 3072, h: 24, kv: 8, ff: 8192, V: 128256, tied: true, ctx: 131072, ropeBase: 500000, ref: 3212749824 }),
    l8: P0({ n: 'Llama 3.1 8B', L: 32, D: 4096, h: 32, kv: 8, ff: 14336, V: 128256, ctx: 131072, ropeBase: 500000, ref: 8030261248 }),
    m7: P0({ n: 'Mistral 7B v0.1', L: 32, D: 4096, h: 32, kv: 8, ff: 14336, V: 32000, W: 4096, ctx: 32768, ropeBase: 10000, ref: 7241732096 }),
    q7: P0({ n: 'Qwen2.5 7B', L: 28, D: 3584, h: 28, kv: 4, ff: 18944, V: 152064, bias: 'qkv', ctx: 131072, ropeBase: 1000000, ref: 7615616512 }),
    q14: P0({ n: 'Qwen2.5 14B', L: 48, D: 5120, h: 40, kv: 8, ff: 13824, V: 152064, bias: 'qkv', ctx: 131072, ropeBase: 1000000, ref: 14770033664 }),
    mx: P0({ n: 'Mixtral 8×7B', L: 32, D: 4096, h: 32, kv: 8, ff: 14336, V: 32000, E: 8, k: 2, ctx: 32768, ropeBase: 1000000, ref: 46702792704 }),
    l70: P0({ n: 'Llama 3.1 70B', L: 80, D: 8192, h: 64, kv: 8, ff: 28672, V: 128256, ctx: 131072, ropeBase: 500000, ref: 70553706496 }),
    l405: P0({ n: 'Llama 3.1 405B', L: 126, D: 16384, h: 128, kv: 8, ff: 53248, V: 128256, ctx: 131072, ropeBase: 500000, ref: 405853388800 })
  };
  const RUN = { mode: 'inf', T: 8192, B: 1, wFmt: 'bf16', kvFmt: 'fp16', dev: 'rtx4090', loraR: 16, recompute: 'full', mfu: 40, gpus: 1024, tokens: 0 };

  const headDim = c => c.dh || c.D / c.h;
  /* число параметров: точная сумма по тензорам (сверено с safetensors десяти моделей) */
  const params = c => {
    const D = c.D, dh = headDim(c), q = c.h * dh, kvd = c.kv * dh, E = Math.max(1, c.E), S = c.shared || 0, k = Math.min(c.k || 1, E);
    const attnW = D * q + 2 * D * kvd + q * D;
    const attnB = c.bias === 'qkv' ? q + 2 * kvd : c.bias === 'all' ? q + 2 * kvd + D : 0;
    const expW = (c.mlp === 'gelu' ? 2 : 3) * D * c.ff;
    const expB = c.bias === 'all' ? (c.mlp === 'gelu' ? c.ff + D : 2 * c.ff + D) : 0;
    const exp = expW + expB, router = E > 1 ? D * E : 0, normP = c.norm === 'ln' ? 2 * D : D;
    const layer = attnW + attnB + (E + S) * exp + router + 2 * normP;
    const emb = c.V * D, head = c.tied ? 0 : c.V * D, pos = c.pos === 'learned' ? c.npos * D : 0;
    const total = c.L * layer + emb + head + pos + normP;
    const active = total - c.L * (E - k) * exp;
    return { dh, q, kvd, E, k, S, attn: attnW + attnB, attnW, attnB, exp, experts: (E + S) * exp, router, norms: 2 * normP, normP, layer,
      emb, head, pos, total, active, nonEmb: total - emb - head - pos };
  };

  /* скользящее окно: сколько слоёв локальные (swaEvery = 2 — каждый второй слой) */
  const layersSplit = c => { const nSwa = c.W > 0 ? (c.swaEvery === 2 ? Math.floor(c.L / 2) : c.L) : 0; return { nSwa, nFull: c.L - nSwa }; };
  /* пар «запрос — ключ» в причинном внимании длины T с окном W */
  const pairs = (T, W) => (!W || W >= T) ? T * T / 2 : T * W - W * W / 2;
  /* FLOP внимания на одну последовательность (прямой проход): QKᵀ и A·V по 2·d_q FLOP на пару */
  const attnFlops = (c, T) => { const { nSwa, nFull } = layersSplit(c), q = c.h * headDim(c); return 4 * q * (nFull * pairs(T, 0) + nSwa * pairs(T, c.W)); };
  /* «токено-слоёв» в KV-cache при длине T и в среднем за генерацию от 0 до T */
  const kvTok = (c, T) => { const { nSwa, nFull } = layersSplit(c); return nFull * T + nSwa * Math.min(T, c.W || T); };
  const kvAvg = (c, T) => { const { nSwa, nFull } = layersSplit(c), W = c.W; return nFull * T / 2 + nSwa * (!W || W >= T ? T / 2 : W - W * W / (2 * T)); };

  const devCount = d => { const m = /^(\d+)\s*×/.exec(d.n); return m ? +m[1] : 1; };

  /* ---------- главный расчёт ---------- */
  const calc = (c, r) => {
    const P = params(c), d = A.DEVICES.find(x => x.id === r.dev) || A.DEVICES[0];
    const { T, B, mode } = r, D = c.D, L = c.L, V = c.V;
    const wb = WFMT[r.wFmt].bits / 8, kvb = KVFMT[r.kvFmt].bits / 8;
    const kvTokLayer = 2 * P.kvd * kvb;           // байт KV на токен на слой
    const ffEff = c.ff * (P.k + P.S);             // ширина MLP, через которую проходит токен
    const m = { w: 0, kv: 0, act: 0, grad: 0, opt: 0, oh: (d.kind === 'apple' ? 1.5 : d.kind === 'cpu' ? 0.5 : 0.8) * GiB };
    const actTrain = r.recompute === 'none' ? 34 * B * T * D * L + B * T * V * 4 : 2 * B * T * D * L + 34 * B * T * D + B * T * V * 4;
    const mlpLora = c.mlp === 'gelu' ? (D + c.ff) + (c.ff + D) : 2 * (D + c.ff) + (c.ff + D);
    const loraP = L * r.loraR * ((D + P.q) + 2 * (D + P.kvd) + (P.q + D) + (P.E + P.S) * mlpLora);
    if (mode === 'inf') {
      m.w = P.total * wb;
      m.kv = kvTokLayer * kvTok(c, T) * B;
      m.act = Math.min(B * T, 8192) * (4 * D + 2 * ffEff) * 2 + B * V * 4;
    } else if (mode === 'full') { m.w = P.total * 2; m.grad = P.total * 2; m.opt = P.total * 12; m.act = actTrain; }
    else { m.w = P.total * wb; m.opt = loraP * 16; m.act = actTrain; }
    const total = m.w + m.kv + m.act + m.grad + m.opt + m.oh, cap = A.devUsable(d) * GiB;
    // decode: читаются все веса, кроме входной таблицы эмбеддингов; из экспертов — только задействованные B токенами
    const u = P.E > 1 ? 1 - Math.pow(1 - P.k / P.E, B) : 1;
    const readP = P.total - (c.tied ? 0 : V * D) - L * P.E * P.exp + L * P.E * u * P.exp;
    const readW = readP * wb, kvRead = kvTokLayer * kvAvg(c, T) * B;
    const prefillFlops = (2 * P.active * T + attnFlops(c, T)) * B;
    const compT = 2 * P.active * B / (d.tf * 1e12 * 0.6);
    let tps = NaN, ttft = NaN, step = NaN, bottleneck = '', verdict = 'good', vtxt = 'Помещается', frac = 1, offl = 0, memT = NaN;
    if (mode === 'inf') {
      if (total <= cap) {
        memT = (readW + kvRead) / (d.bw * 1e9 * 0.7);
        tps = B / Math.max(memT, compT);
        bottleneck = memT >= compT ? 'пропускная способность памяти' : 'вычисления';
        ttft = prefillFlops / (d.tf * 1e12 * 0.5);
        if (total > cap * 0.9) { verdict = 'warn'; vtxt = 'Помещается впритык'; }
      } else if (d.kind === 'gpu' && !d.multi) {
        const gpuFree = cap - m.kv - m.act - m.oh, hostCap = (d.host || 32) * GiB * 0.85;
        frac = clamp(gpuFree / m.w, 0, 1);
        offl = (1 - frac) * m.w;
        if (offl > hostCap) { verdict = 'bad'; vtxt = 'Не поместится даже в ОЗУ'; }
        else {
          verdict = 'warn'; vtxt = `Частично: ${ru(frac * 100, 0)}% весов в VRAM, остальное в ОЗУ`;
          memT = (frac * readW + kvRead) / (d.bw * 1e9 * 0.7) + (1 - frac) * readW / (d.hbw * 1e9 * 0.7);
          tps = B / Math.max(memT, compT);
          bottleneck = 'оперативная память и CPU (выгруженные слои)';
          ttft = prefillFlops / (d.tf * 1e12 * 0.5) + Math.ceil(T * B / 512) * offl / (32e9 * 0.8);
        }
      } else { verdict = 'bad'; vtxt = 'Не помещается'; }
    } else {
      if (total > cap) { verdict = 'bad'; vtxt = 'Не помещается'; }
      else if (total > cap * 0.9) { verdict = 'warn'; vtxt = 'Помещается впритык'; }
      const trainFlops = ((mode === 'full' ? 6 : 4) * P.active * T + 3 * attnFlops(c, T)) * B;
      step = trainFlops / (d.tf * 1e12 * 0.4);
      tps = verdict === 'bad' ? NaN : B * T / step;
      bottleneck = 'вычисления (Tensor Cores)';
    }
    // предобучение: C = 6·N·D (раздел 18), N — активные параметры, D по умолчанию = 20·N (Chinchilla)
    const N = P.active, tokens = r.tokens > 0 ? r.tokens : 20 * N, C = 6 * N * tokens, nd = devCount(d);
    const gpuH = C / (d.tf / nd * 1e12 * r.mfu / 100) / 3600;
    return {
      P, d, m, total, cap, verdict, vtxt, frac, offl, tps, ttft, step, bottleneck, memT, compT, readW, kvRead, prefillFlops, loraP,
      kvPerToken: kvTokLayer * kvTok(c, 1), kvTokLayer, flopsPerToken: 2 * P.active + attnFlops(c, T) / T,
      intensity: 2 * P.active * B / (readW + kvRead),
      train: { N, tokens, C, gpuH, days: gpuH / r.gpus / 24, perGpu: d.tf / nd }
    };
  };

  /* ---------- совместимость параметров ---------- */
  const divisorNear = (n, target, ok) => { let best = null; for (let x = 1; x <= n; x++) if (n % x === 0 && ok(x) && (best == null || Math.abs(x - target) < Math.abs(best - target))) best = x; return best; };
  const checks = (c, r) => {
    const out = [], add = (id, lvl, text, fix, fixT) => out.push({ id, lvl, text, fix, fixT });
    const dh = headDim(c), q = c.h * dh;
    if (!c.dh && c.D % c.h) {
      const h2 = divisorNear(c.D, c.h, x => x % c.kv === 0 && (c.D / x) % 2 === 0);
      add('dh', 'bad', `D = ${c.D} не делится на h = ${c.h}: размер головы d_head = D/h получился бы дробным (${ru(c.D / c.h, 3)}).`, h2 ? { h: h2 } : null, h2 ? 'h = ' + h2 : null);
    }
    if (c.kv > c.h) add('kvh', 'bad', `Голов K/V (${c.kv}) больше, чем голов запросов (${c.h}): в GQA несколько голов запросов делят одну голову K/V, а не наоборот.`, { kv: c.h }, 'n_kv = ' + c.h);
    else if (c.h % c.kv) { const k2 = divisorNear(c.h, c.kv, () => true); add('gqa', 'bad', `h = ${c.h} не делится на n_kv = ${c.kv}: в GQA каждая голова K/V обслуживает группу из h/n_kv голов запросов, и группы должны быть равными.`, { kv: k2 }, 'n_kv = ' + k2); }
    if (c.pos === 'rope' && Number.isInteger(dh) && dh % 2) add('ropeOdd', 'bad', `RoPE поворачивает пары координат, а d_head = ${dh} нечётный.`, { dh: dh + 1 }, 'd_head = ' + (dh + 1));
    if (c.E > 1 && c.k > c.E) add('topk', 'bad', `Роутер выбирает top-${c.k} из ${c.E} экспертов: k не может быть больше E.`, { k: c.E }, 'k = ' + c.E);
    if (c.pos === 'learned' && r.T > c.npos) add('npos', 'bad', `Обучаемые позиции есть только для ${ru(c.npos, 0)} позиций, а контекст T = ${ru(r.T, 0)}: для позиций дальше просто нет векторов.`, { _run: { T: c.npos } }, 'T = ' + ru(c.npos, 0));
    if (dh > 256) add('fa', 'warn', `d_head = ${ru(dh, 1)}: FlashAttention-2 поддерживает размер головы до 256 — без неё attention пойдёт медленным путём и с матрицей T×T в памяти.`);
    else if (dh > 192 && r.mode !== 'inf' && !/H100|A100/.test(A.DEVICES.find(x => x.id === r.dev).n)) add('fa192', 'info', `d_head = ${ru(dh, 0)}: обратный проход FlashAttention-2 для голов больше 192 требует A100 или H100.`);
    const odd8 = [['D', c.D], ['d_ff', c.ff], ['h·d_head', q], ['n_kv·d_head', c.kv * dh], ['|V|', c.V]].filter(([, v]) => !Number.isInteger(v) || v % 8);
    const odd64 = [['D', c.D], ['d_ff', c.ff], ['|V|', c.V]].filter(([, v]) => v % 64);
    const vFix = c.V % 64 ? { V: Math.ceil(c.V / 64) * 64 } : null, vFixT = vFix ? '|V| = ' + ru(vFix.V, 0) : null;
    const nano = ' Поэтому nanoGPT дополняет словарь GPT-2 с 50 257 до 50 304 — до кратного 64.';
    if (odd8.length) add('mul8', 'warn', `Не кратны 8: ${odd8.map(([n, v]) => `${n} = ${ru(v, 2)}`).join(', ')}. Tensor Cores работают эффективнее всего, когда размеры матриц в FP16/BF16 кратны 8, а на A100 — 64 (NVIDIA).` + (vFix ? nano : ''), vFix, vFixT);
    else if (odd64.length) add('mul64', 'info', `Не кратны 64: ${odd64.map(([n, v]) => `${n} = ${ru(v, 0)}`).join(', ')}. На A100 кратность 64 элементам ещё немного ускоряет умножение матриц (NVIDIA).` + (vFix ? nano : ''), vFix, vFixT);
    const ratio = c.ff / c.D;
    if (c.mlp === 'swiglu' && (ratio < 2 || ratio > 6)) add('ffr', 'info', `d_ff/D = ${ru(ratio, 2)}. В SwiGLU три матрицы вместо двух, поэтому d_ff обычно берут около 8/3·D ≈ 2,67·D, чтобы параметров было как у обычного MLP с 4·D (Shazeer, 2020); у Llama 3 — 3,5·D.`);
    if (c.mlp === 'gelu' && (ratio < 2 || ratio > 8)) add('ffr', 'info', `d_ff/D = ${ru(ratio, 2)}. В классическом Transformer и GPT-2 d_ff = 4·D.`);
    const ar = c.D / c.L;
    if (ar < 16 || ar > 1000) add('shape', 'info', `D/L = ${ru(ar, 1)} — необычная форма. По Kaplan и др. (2020) форма влияет на качество слабо: сети 6 × 4288 и 48 × 1600 с одинаковым числом параметров различаются по loss лишь на 3%. У Llama, Qwen, GPT-2 D/L ≈ 64–130.`);
    if (c.kv === 1 && c.h > 1) add('mqa', 'info', 'Одна голова K/V на все головы запросов (MQA): KV-cache минимален, но качество обычно чуть ниже, чем у GQA с несколькими группами (Ainslie и др., 2023).');
    if (c.kv === c.h && c.h >= 16 && r.mode === 'inf') add('mha', 'info', `Каждой голове запросов — своя голова K/V (MHA): KV-cache в ${ru(c.h / 8, 0)} раз больше, чем у GQA с 8 группами, как у Llama 3.`, { kv: 8 }, 'n_kv = 8');
    if (c.pos === 'rope' && c.ctx && r.T > c.ctx) add('ctx', 'warn', `Контекст T = ${ru(r.T, 0)} длиннее, чем модель видела при обучении (${ru(c.ctx, 0)}): без интерполяции позиций (PI, YaRN) качество на хвосте резко падает.`, { _run: { T: c.ctx } }, 'T = ' + ru(c.ctx, 0));
    if (c.W > 0 && c.W >= r.T) add('winT', 'info', `Окно внимания ${ru(c.W, 0)} не меньше контекста ${ru(r.T, 0)}: сейчас скользящее окно ни на что не влияет.`);
    if (c.E > 1 && c.k === c.E) add('dense', 'info', 'Роутер включает всех экспертов: это не разреженная модель, а просто очень широкий MLP.');
    if (r.mode === 'full' && r.wFmt !== 'bf16') add('fullPrec', 'info', 'Полное обучение считается в смешанной точности BF16 + FP32 (16 байт на параметр); формат весов для хранения здесь не применяется.', { _run: { wFmt: 'bf16' } }, 'BF16');
    if (r.mode === 'inf' && r.kvFmt === 'q4') add('kv4', 'info', 'KV-cache в 4 битах вчетверо меньше FP16, но ошибки квантования приходятся на каждый токен контекста — проверяйте качество на своих задачах.');
    if (r.mode === 'lora' && r.wFmt === 'fp32') add('loraFp32', 'info', 'Замороженную базу для LoRA обычно держат в BF16, а в QLoRA — в 4 битах: FP32 удваивает память без выигрыша в качестве.', { _run: { wFmt: 'bf16' } }, 'BF16');
    return out;
  };

  /* ---------- экспорт в формат config.json Hugging Face ---------- */
  const toHF = c => {
    const dh = headDim(c);
    if (c.pos === 'learned' && c.norm === 'ln' && c.mlp === 'gelu' && c.E === 1)
      return { exact: c.bias === 'all' && c.tied, config: { architectures: ['GPT2LMHeadModel'], model_type: 'gpt2', n_layer: c.L, n_embd: c.D, n_head: c.h, n_inner: c.ff === 4 * c.D ? null : c.ff, n_positions: c.npos, vocab_size: c.V, activation_function: 'gelu_new', tie_word_embeddings: c.tied } };
    const common = { hidden_size: c.D, intermediate_size: c.ff, num_hidden_layers: c.L, num_attention_heads: c.h, num_key_value_heads: c.kv, vocab_size: c.V,
      max_position_embeddings: c.ctx || 4096, rope_theta: c.ropeBase || 10000, tie_word_embeddings: c.tied, hidden_act: 'silu', rms_norm_eps: 1e-5, torch_dtype: 'bfloat16' };
    if (c.dh && c.dh !== c.D / c.h) common.head_dim = c.dh;
    const exact = c.pos === 'rope' && c.norm === 'rms' && c.mlp === 'swiglu' && !c.shared && c.swaEvery === 1;
    if (c.E > 1) return { exact: exact && c.bias === 'none', config: Object.assign({ architectures: ['MixtralForCausalLM'], model_type: 'mixtral' }, common, { num_local_experts: c.E, num_experts_per_tok: c.k, sliding_window: c.W || null }) };
    if (c.bias === 'qkv') return { exact, config: Object.assign({ architectures: ['Qwen2ForCausalLM'], model_type: 'qwen2' }, common, { use_sliding_window: c.W > 0, sliding_window: c.W || null }) };
    if (c.W > 0) return { exact: exact && c.bias === 'none', config: Object.assign({ architectures: ['MistralForCausalLM'], model_type: 'mistral' }, common, { sliding_window: c.W }) };
    return { exact, config: Object.assign({ architectures: ['LlamaForCausalLM'], model_type: 'llama' }, common, { attention_bias: c.bias !== 'none', mlp_bias: c.bias === 'all' }) };
  };

  A.tf = { WFMT, KVFMT, PRESETS, RUN, headDim, params, pairs, attnFlops, kvTok, kvAvg, layersSplit, calc, checks, toHF, devCount };
})(Atlas);

/* ================= Переключение режимов ================= */
Atlas.mod('builder-tabs', () => {
  const A = Atlas;
  const tabs = A.$$('#builder .bd-tab'); if (!tabs.length) return;
  const select = (tab, focus) => {
    tabs.forEach(t => {
      const on = t === tab;
      t.setAttribute('aria-selected', String(on));
      t.tabIndex = on ? 0 : -1;
      document.getElementById(t.getAttribute('aria-controls')).hidden = !on;
    });
    if (focus) tab.focus();
  };
  tabs.forEach((t, i) => {
    t.addEventListener('click', () => select(t));
    t.addEventListener('keydown', e => {
      const d = { ArrowRight: 1, ArrowLeft: -1 }[e.key];
      if (e.key === 'Home' || e.key === 'End') { e.preventDefault(); select(tabs[e.key === 'Home' ? 0 : tabs.length - 1], true); }
      else if (d) { e.preventDefault(); select(tabs[(i + d + tabs.length) % tabs.length], true); }
    });
  });
});

/* ================= Стенд MLP: интерфейс ================= */
Atlas.mod('builder-mlp', () => {
  const A = Atlas, M = A.mlp;
  const root = A.$('#bm'); if (!root) return;
  const L2 = 'https://arxiv.org/abs/2307.09288';
  const HELP = {
    data: { t: 'Набор данных', h: '<p>Точки на плоскости двух или трёх классов. Сеть видит только координаты (и признаки, вычисленные из них) и должна провести границу между классами.</p><p><b>Два облака</b> и <b>Три облака</b> разделяются прямыми. <b>Круг</b> и <b>XOR</b> прямой не разделить, но с признаками x², y² или x·y они становятся простыми. <b>Полумесяцы</b>, <b>Спираль</b> и <b>Шахматка</b> требуют скрытых слоёв: чем сложнее граница, тем больше нужно нейронов.</p>',
      src: [['Smilkov et al., 2017 (TensorFlow Playground)', 'https://arxiv.org/abs/1708.03788']] },
    n: { t: 'Число точек', h: '<p>Сколько примеров сгенерировать, поровну на каждый класс. Больше точек — граница определена точнее и переобучиться труднее, но шаг по всему набору считается дольше.</p><p>Для сравнения: в MNIST 60 000 обучающих картинок, а Llama 3 обучали примерно на 15 трлн токенов (раздел 18).</p>' },
    noise: { t: 'Шум σ', h: '<p>К каждой координате прибавляется случайное число из нормального распределения со стандартным отклонением σ (сторона квадрата равна 2). Точки заходят на чужую территорию, и безошибочной границы больше нет.</p><p>Если на шумных данных сеть всё же добилась 100% на обучении, она запомнила шум — это переобучение. Смотрите на отложенные точки.</p>' },
    test: { t: 'Отложенная выборка', h: '<p>Доля точек, на которых сеть <b>не</b> учится. На них проверяют обобщение: работает ли правило, найденное на обучающих точках, на новых. На поле они нарисованы кольцами, на графике — пунктиром.</p><p>В больших проектах так же: обучающая, валидационная и тестовая выборки. Если loss на обучающих падает, а на отложенных растёт — сеть переобучается.</p>' },
    feats: { t: 'Входные признаки', h: '<p>Что подаётся на вход сети. x и y — сами координаты; x², y², x·y, sin πx, sin πy — готовые нелинейные функции от них.</p><p>Удачный признак делает задачу линейной: круг x² + y² &lt; r² — это прямая в координатах (x², y²), а класс в XOR задаётся знаком x·y. Скрытые слои учатся строить такие признаки сами — посмотрите на карты нейронов. В LLM ручных признаков нет: на вход идут только эмбеддинги токенов (раздел 11).</p>' },
    hidden: { t: 'Скрытые слои', h: '<p>Сколько слоёв между входом и выходом и сколько нейронов в каждом (до 6 слоёв по 16). Кнопки − и + у слоя меняют его ширину.</p><p>В слое n<sub>вход</sub>·n<sub>выход</sub> весов и n<sub>выход</sub> смещений; формула с числами — под схемой сети. Ширина даёт больше «кусочков» для границы, глубина позволяет собирать сложные формы из простых. Без скрытых слоёв сеть — логистическая регрессия: её граница — прямая в пространстве признаков.</p>' },
    act: { t: 'Функция активации', h: '<p>Нелинейность после каждого скрытого слоя (раздел 03).</p><ul><li><b>ReLU</b> max(0, z) — быстрая, граница складывается из отрезков прямых; нейрон «умирает», если z &lt; 0 на всех примерах.</li><li><b>Leaky ReLU</b> — 0,01·z вместо нуля: градиент не пропадает совсем.</li><li><b>tanh</b> — гладкая, от −1 до 1, производная до 1.</li><li><b>Сигмоида</b> — от 0 до 1, производная не больше 0,25: в глубокой сети градиент затухает.</li><li><b>GELU</b> и <b>SiLU</b> — гладкие версии ReLU из Transformer: GELU — в GPT-2 и BERT, SiLU — внутри SwiGLU у Llama.</li></ul>',
      src: [['Maas et al., 2013 (Leaky ReLU)', 'https://ai.stanford.edu/~amaas/papers/relu_hybrid_icml2013_final.pdf'], ['Hendrycks & Gimpel, 2016 (GELU)', 'https://arxiv.org/abs/1606.08415'], ['Ramachandran et al., 2017 (SiLU)', 'https://arxiv.org/abs/1710.05941']] },
    out: { t: 'Выход и функция потерь', h: '<p><b>Сигмоида</b>: один выход — вероятность класса 1; потери — бинарная кросс-энтропия −[y·ln p + (1 − y)·ln(1 − p)].</p><p><b>Softmax</b>: по выходу на класс, вероятности в сумме дают 1; потери — кросс-энтропия −ln p<sub>правильного класса</sub>. Так же устроен выход LLM, только «классов» — весь словарь: 128 256 токенов у Llama 3 (раздел 15).</p><p>В обоих случаях градиент по логитам равен p − y, поэтому обучение устойчиво.</p>' },
    init: { t: 'Инициализация весов', h: '<p>Начальные веса — случайные числа из N(0, σ²), смещения — нули.</p><ul><li><b>He</b>: σ² = 2/n<sub>вход</sub> — для ReLU: половина сигнала обнуляется, поэтому дисперсия вдвое больше.</li><li><b>Glorot (Xavier)</b>: σ² = 2/(n<sub>вход</sub> + n<sub>выход</sub>) — для tanh и сигмоиды.</li><li><b>LeCun</b>: σ² = 1/n<sub>вход</sub>.</li><li><b>Нули</b>: все нейроны слоя одинаковы и остаются одинаковыми — симметрию нечем нарушить.</li><li><b>σ = 1</b>: сигнал растёт от слоя к слою, tanh и сигмоида насыщаются.</li></ul><p>Правильный масштаб держит дисперсию сигнала примерно постоянной по глубине.</p>',
      src: [['Glorot & Bengio, 2010', 'https://proceedings.mlr.press/v9/glorot10a.html'], ['He et al., 2015', 'https://arxiv.org/abs/1502.01852']] },
    opt: { t: 'Оптимизатор', h: '<ul><li><b>SGD</b>: θ ← θ − η·g.</li><li><b>Momentum</b>: v ← 0,9·v + g; θ ← θ − η·v. Инерция разгоняет по пологим долинам и гасит колебания поперёк них.</li><li><b>Adam</b>: сглаженный градиент делится на корень из сглаженного квадрата (β₁ = 0,9, β₂ = 0,999, ε = 10⁻⁸), поэтому каждый вес сдвигается за шаг примерно на η, как бы мал ни был его градиент.</li><li><b>AdamW</b> — Adam с развязанным weight decay; стандарт обучения LLM (у Llama 2 — β₂ = 0,95).</li></ul><p>При смене оптимизатора η ставится в удобное для него значение. Формулы — в разделе 05 и в «Всех формулах».</p>',
      src: [['Kingma & Ba, 2014 (Adam)', 'https://arxiv.org/abs/1412.6980'], ['Loshchilov & Hutter, 2019 (AdamW)', 'https://arxiv.org/abs/1711.05101'], ['Touvron et al., 2023 (Llama 2)', L2]] },
    lr: { t: 'Скорость обучения η', h: '<p>Во сколько раз градиент умножается перед шагом. Маленькая η — сеть учится медленно; большая — loss скачет или растёт.</p><p>Удобный диапазон зависит от оптимизатора. У Adam каждый вес сдвигается за шаг примерно на η, поэтому обычно хватает 0,001–0,03. У SGD шаг пропорционален самому градиенту, и η нужна больше. У LLM пиковая η порядка 10⁻⁴: у Llama 2 7B — 3·10⁻⁴.</p><p>Меняется на лету.</p>',
      src: [['Touvron et al., 2023 (Llama 2)', L2]] },
    batch: { t: 'Размер батча', h: '<p>Сколько примеров участвует в одном шаге. <b>Весь набор</b> — точный градиент, но один шаг за эпоху. <b>Маленький батч</b> — градиент шумный, зато шагов за эпоху много, и шум помогает выбираться из неудачных мест. <b>1</b> — классический стохастический спуск.</p><p>Эпоха — один проход по всем обучающим точкам. У LLM батч — миллионы токенов (4 млн у Llama 2). Меняется на лету.</p>' },
    l2: { t: 'L2 и weight decay λ', h: '<p>Штраф за большие веса; смещения не штрафуются.</p><p>С <b>SGD, Momentum и Adam</b> к потерям прибавляется λ/2·ΣW², а к градиенту — λ·W. С <b>AdamW</b> каждый вес на каждом шаге просто уменьшается на η·λ·w, отдельно от адаптивного шага (развязанный weight decay). Это разные регуляризации, и одинаковые λ у них не сравнимы.</p><p>Маленькие веса дают более гладкую границу и не дают сети стать сверхуверенной там, где она ошибается. У LLM λ = 0,1 с AdamW (Llama 2). Меняется на лету.</p>',
      src: [['Loshchilov & Hutter, 2019', 'https://arxiv.org/abs/1711.05101']] },
    dropout: { t: 'Dropout p', h: '<p>На каждом шаге обучения каждый скрытый нейрон выключается с вероятностью p, а оставшиеся усиливаются в 1/(1 − p) раз, чтобы среднее не менялось. Сеть не может полагаться на отдельный нейрон и учит избыточные признаки. При проверке, на поле решений и в статистике dropout выключен.</p><p>В конфигурациях Llama 3 dropout равен нулю (attention_dropout = 0,0): при триллионах токенов модель видит почти каждый пример один раз, и переобучиться ей трудно. Меняется на лету.</p>',
      src: [['Srivastava et al., 2014', 'https://jmlr.org/papers/v15/srivastava14a.html']] },
    sched: { t: 'Расписание η', h: '<p><b>Постоянная</b> — η не меняется. <b>Warmup + косинус</b> — первые 5% шагов расписания η линейно растёт от нуля, затем плавно падает по косинусу до 0,1·η и дальше не меняется (формула в разделе 18). Так обучали Llama 2: разгон 2000 шагов и спад до 10% от пика.</p><p>Разгон бережёт от больших шагов в начале, пока статистики Adam ещё не накоплены; затухание позволяет в конце точнее «сесть» в минимум. Текущая η видна в статистике. Меняется на лету.</p>',
      src: [['Loshchilov & Hutter, 2017 (SGDR)', 'https://arxiv.org/abs/1608.03983'], ['Touvron et al., 2023 (Llama 2)', L2]] },
    clip: { t: 'Обрезка градиента', h: '<p>Если норма всего градиента больше c, он масштабируется до нормы c: g ← g·min(1, c/‖g‖). Направление шага сохраняется, меняется только длина.</p><p>Страхует от редких огромных градиентов, которые одним шагом ломают веса. У LLM обычно c = 1 (Llama 2). Меняется на лету.</p>',
      src: [['Pascanu et al., 2013', 'https://arxiv.org/abs/1211.5063']] },
    speed: { t: 'Шагов за кадр', h: '<p>Сколько шагов оптимизатора выполняется между перерисовками экрана. На результат не влияет — только на скорость анимации. Если компьютер не успевает, стенд сам ограничивает обучение 10 мс на кадр.</p>' },
    field: { t: 'Поле решений', h: '<p>Для каждой точки плоскости сеть выдаёт вероятности классов. Цвет фона — предсказанный класс, насыщенность — уверенность. Граница между цветами — то, что сеть «поняла» о данных.</p><p>Закрашенные точки — обучающие, кольца — отложенные: их сеть не видела. Пунктир — квадрат [−1, 1]²; точки за ним появляются из-за шума.</p>' },
    curve: { t: 'Кривые обучения', h: '<p>Средняя кросс-энтропия на обучающих (сплошная) и отложенных (пунктир) точках по эпохам. Шкала логарифмическая: каждое деление — в 10 раз.</p><p>Стартовое значение около ln 2 ≈ 0,69 для двух классов и ln 3 ≈ 1,10 для трёх — это loss «угадывания». Кривые расходятся — признак переобучения. Loss здесь без штрафа L2.</p>' },
    grad: { t: 'Норма градиента по слоям', h: '<p>Длина вектора ∂L/∂W для каждой матрицы весов, от первого слоя W1 до выходного, сглаженная по последним шагам. Шкала логарифмическая.</p><p>Если столбики к началу сети падают на порядки — градиент затухает, и первые слои почти не учатся (сценарий «Затухание градиента»). Если растут — градиент взрывается. Без скрытых слоёв столбик один.</p>' },
    net: { t: 'Сеть изнутри', h: '<p>Каждый квадрат — карта одного нейрона: его выход в каждой точке плоскости (синий — плюс, оранжевый — минус, насыщенность — величина относительно максимума этого нейрона). Слева — входные признаки, справа — выход сети.</p><p>Линии — веса: толщина растёт с |w|, цвет — знак. Перечёркнутый квадрат — мёртвый ReLU-нейрон: на всех обучающих точках его выход равен 0. Наведите курсор на нейрон, чтобы увидеть подробности.</p>' },
    gc: { t: 'Проверка градиентов', h: '<p>Контроль правильности обратного распространения. Для каждого проверяемого параметра θ потери считаются ещё дважды — при θ + h и θ − h (h = 10⁻⁵), и разность (L₊ − L₋)/2h сравнивается с градиентом, который нашёл backprop. Проверяется до 300 параметров, равномерно по всем слоям, на 16 обучающих точках.</p><p>Параметр «сходится», если расхождение меньше 10⁻⁶ от величины градиента или ниже предела точности чисел double (≈ 10·ε·|L|/h). У ReLU возможны единичные расхождения: если z попал в ±h от излома в нуле, разность считает «среднюю» производную. Маски dropout на время проверки фиксируются, штраф L2 входит в потери.</p>' }
  };

  const S = JSON.parse(JSON.stringify(M.STATE));
  const MAX_RUN = 6000, G = 40, RV = 1.2, CLS = ['hw', 'inf', 'train'];
  let R = null, blocked = false, runUntil = 0, grid = null, speed = 5, statics = [], wantRun = !A.reduced, showTest = true;
  const fmtLr = v => A.fmt(v, 6);
  const fmtL = v => !Number.isFinite(v) ? '∞' : v === 0 ? '0' : v < 0.001 ? A.sci(v, 1) : A.fix(v, 3);
  const pct = v => Number.isFinite(v) ? A.fmt(v * 100, 1) + '%' : '—';
  const sciz = v => v > 0 ? A.sci(v, 1) : '0';
  const fmtAxis = v => v >= 1 ? A.fmt(v, 0) : v >= 0.01 ? A.fmt(v, 2) : A.sci(v, 0);
  const outN = () => S.out === 'sigmoid' ? 1 : M.DATA[S.data].k;
  const sizes = () => [S.feats.length].concat(S.hidden, [outN()]);

  /* ---------- пояснения «?» ---------- */
  const helpEl = A.el('div', { class: 'bd-help', id: 'bm-help', role: 'region', 'aria-label': 'Пояснение', hidden: true });
  let helpKey = null;
  const qBtn = (key, label) => A.el('button', { class: 'bd-q', type: 'button', 'data-help': key, 'aria-label': 'Пояснение: ' + label, 'aria-expanded': 'false', 'aria-controls': 'bm-help', text: '?' });
  const closeHelp = () => { helpKey = null; helpEl.hidden = true; A.$$('.bd-q', root).forEach(b => b.setAttribute('aria-expanded', 'false')); };
  const openHelp = (key, btn) => {
    if (helpKey === key) { closeHelp(); return; }
    const H = HELP[key]; if (!H) return;
    helpKey = key;
    A.clear(helpEl).append(
      A.el('h5', { text: H.t }), A.el('div', { html: H.h }),
      H.src ? A.el('p', { class: 'src', html: '<b>Источники:</b> ' + H.src.map(([t, u]) => `<a href="${u}" target="_blank" rel="noopener">${A.esc(t)}</a>`).join(' · ') }) : null,
      A.el('button', { class: 'btn sm bd-help-x', type: 'button', 'aria-label': 'Закрыть пояснение', text: '✕', onclick: () => { closeHelp(); btn.focus(); } }));
    (btn.closest('.bd-group, .bd-anchor') || root).after(helpEl);
    helpEl.hidden = false;
    A.$$('.bd-q', root).forEach(b => b.setAttribute('aria-expanded', String(b.dataset.help === key)));
  };
  root.addEventListener('click', e => { const b = e.target.closest('.bd-q'); if (b) openHelp(b.dataset.help, b); });
  helpEl.addEventListener('keydown', e => { if (e.key === 'Escape') { const b = A.$(`.bd-q[data-help="${helpKey}"]`, root); closeHelp(); if (b) b.focus(); } });

  /* ---------- ручки ---------- */
  const ctl = {};
  const lbl = (help, text, forId, out) => A.el('div', { class: 'bd-lbl' }, forId ? A.el('label', { for: forId, text }) : A.el('span', { text }), qBtn(help, text), out || null);
  const selectCtl = (key, text, opts, conv) => {
    const id = 'bm-' + key, s = A.el('select', { id });
    opts.forEach(([v, t]) => s.append(A.el('option', { value: String(v), text: t })));
    s.addEventListener('change', () => onCtl(key, conv ? conv(s.value) : s.value));
    ctl[key] = { set: v => { s.value = String(v); } };
    return A.el('div', { class: 'ctrl' }, lbl(key, text, id), s);
  };
  const rangeCtl = (key, text, o) => {
    const id = 'bm-' + key, inp = A.el('input', { type: 'range', id, min: o.min, max: o.max, step: o.step }), out = A.el('output', { for: id });
    inp.addEventListener('input', () => { const v = o.to(parseFloat(inp.value)); out.textContent = o.fmt(v); if (o.live) onCtl(key, v); });
    if (!o.live) inp.addEventListener('change', () => onCtl(key, o.to(parseFloat(inp.value))));
    ctl[key] = { set: v => { inp.value = o.from(v); out.textContent = o.fmt(v); } };
    return A.el('div', { class: 'ctrl' }, lbl(o.help || key, text, id, out), inp);
  };
  const id1 = x => x;
  const featBox = A.el('div', { class: 'chips', role: 'group', 'aria-label': 'Входные признаки' });
  Object.entries(M.FEATURES).forEach(([k, F]) => {
    const b = A.el('button', { class: 'chip plain', type: 'button', 'aria-pressed': 'false', text: F.t, 'data-f': k });
    b.addEventListener('click', () => { const on = S.feats.includes(k); onCtl('feats', Object.keys(M.FEATURES).filter(x => x === k ? !on : S.feats.includes(x))); });
    featBox.append(b);
  });
  ctl.feats = { set: v => A.$$('button', featBox).forEach(b => b.setAttribute('aria-pressed', String(v.includes(b.dataset.f)))) };
  const layBox = A.el('div', { class: 'bd-layers' });
  ctl.hidden = { set: h => {
    const foc = layBox.contains(document.activeElement) ? document.activeElement.getAttribute('aria-label') : null;
    A.clear(layBox);
    h.forEach((n, i) => {
      const ch = d => { const x = S.hidden.slice(); x[i] = A.clamp(n + d, 1, 16); onCtl('hidden', x); };
      layBox.append(A.el('span', { class: 'bd-layer' }, A.el('span', { class: 'bd-ln', text: 'С' + (i + 1) }),
        A.el('button', { type: 'button', 'aria-label': `Слой ${i + 1}: меньше нейронов`, text: '−', disabled: n <= 1, onclick: () => ch(-1) }),
        A.el('b', { text: n }),
        A.el('button', { type: 'button', 'aria-label': `Слой ${i + 1}: больше нейронов`, text: '+', disabled: n >= 16, onclick: () => ch(1) })));
    });
    layBox.append(
      A.el('button', { class: 'btn sm', type: 'button', 'aria-label': 'Добавить слой', text: '+ слой', disabled: h.length >= 6, onclick: () => onCtl('hidden', S.hidden.concat([S.hidden[S.hidden.length - 1] || 4])) }),
      A.el('button', { class: 'btn sm', type: 'button', 'aria-label': 'Убрать слой', text: '− слой', disabled: !h.length, onclick: () => onCtl('hidden', S.hidden.slice(0, -1)) }));
    if (foc) { const b = A.$$('button', layBox).find(x => x.getAttribute('aria-label') === foc && !x.disabled); if (b) b.focus(); }
  } };
  const paramOut = A.el('output');
  const group = (title, ...kids) => A.el('div', { class: 'bd-group' }, A.el('h4', { text: title }), A.el('div', { class: 'ctrls' }, ...kids));
  const wide = el => { el.classList.add('wide'); return el; };
  const tEndBox = rangeCtl('tEnd', 'Длина расписания', { min: 500, max: 6000, step: 250, to: id1, from: id1, fmt: v => A.int(v) + ' шагов', live: true, help: 'sched' });
  A.$('#bm-ctrls').append(
    group('Данные и признаки',
      selectCtl('data', 'Набор', Object.entries(M.DATA).map(([k, D]) => [k, D.n])),
      rangeCtl('n', 'Точек', { min: 40, max: 400, step: 20, to: id1, from: id1, fmt: v => String(v) }),
      rangeCtl('noise', 'Шум σ', { min: 0, max: 0.3, step: 0.01, to: x => +x.toFixed(2), from: id1, fmt: v => A.fix(v, 2) }),
      rangeCtl('test', 'Отложено', { min: 0, max: 0.5, step: 0.05, to: x => +x.toFixed(2), from: id1, fmt: v => A.fmt(v * 100, 0) + '%' }),
      A.el('div', { class: 'ctrl', style: 'align-content:end' }, A.el('button', { class: 'btn sm', type: 'button', text: 'Новая выборка', onclick: () => { S.dseed++; restart(); } })),
      wide(A.el('div', { class: 'ctrl' }, lbl('feats', 'Входные признаки'), featBox))),
    group('Архитектура',
      wide(A.el('div', { class: 'ctrl' }, lbl('hidden', 'Скрытые слои', null, paramOut), layBox)),
      selectCtl('act', 'Активация', Object.entries(M.ACTS).map(([k, a]) => [k, a.t])),
      selectCtl('out', 'Выход', [['sigmoid', 'Сигмоида + BCE'], ['softmax', 'Softmax + CE']]),
      selectCtl('init', 'Инициализация', Object.entries(M.INITS).map(([k, a]) => [k, a.t]))),
    group('Обучение',
      selectCtl('opt', 'Оптимизатор', Object.entries(M.OPTS)),
      rangeCtl('lr', 'Скорость η', { min: -4, max: 2, step: 0.05, to: x => +Math.pow(10, x).toPrecision(2), from: v => Math.log10(v), fmt: fmtLr, live: true }),
      selectCtl('batch', 'Батч', [[0, 'Весь набор'], [64, '64'], [32, '32'], [16, '16'], [8, '8'], [1, '1']], Number),
      selectCtl('l2', 'L2 / weight decay λ', [[0, 'выкл.'], [1e-4, '0,0001'], [1e-3, '0,001'], [0.01, '0,01'], [0.1, '0,1']], Number),
      rangeCtl('dropout', 'Dropout p', { min: 0, max: 0.6, step: 0.05, to: x => +x.toFixed(2), from: id1, fmt: v => A.fix(v, 2), live: true }),
      selectCtl('clip', 'Обрезка ‖g‖ ≤ c', [[0, 'выкл.'], [5, '5'], [1, '1'], [0.5, '0,5'], [0.1, '0,1']], Number),
      selectCtl('sched', 'Расписание η', [['const', 'Постоянная'], ['cosine', 'Warmup + косинус']]),
      tEndBox,
      rangeCtl('speed', 'Шагов за кадр', { min: 1, max: 20, step: 1, to: id1, from: id1, fmt: v => String(v), live: true })));

  const onCtl = (key, v) => {
    if (key === 'speed') { speed = v; return; }
    if (key === 'opt') { applyState({ opt: v, lr: M.DEF_LR[v] }); return; }
    applyState({ [key]: v });
  };
  const scenBtns = [];
  const applyState = (p, keepScen) => {
    let need = !R || !!p._restart;
    for (const k in p) {
      if (k[0] === '_') continue;
      S[k] = Array.isArray(p[k]) ? p[k].slice() : p[k];
      if (!M.LIVE.includes(k)) need = true;
    }
    if (!keepScen) A.pressGroup(scenBtns, null);
    sync();
    if (need) restart();
    else { for (const k in p) if (k[0] !== '_') R.set(k, S[k]); statics = M.checks(S); refreshChecks(true); drawSmall(); }
  };
  const sync = () => {
    for (const k in ctl) ctl[k].set(k === 'speed' ? speed : S[k]);
    tEndBox.hidden = S.sched !== 'cosine';
    paramOut.textContent = 'P = ' + A.int(M.paramCount(sizes()));
    renderLegend(); renderFormula();
  };

  /* ---------- сценарии ---------- */
  const scenNote = A.$('#bm-scen-note');
  [{ id: 'default', t: 'Исходные настройки', s: {}, d: '' }].concat(M.SCENARIOS).forEach(sc => {
    const b = A.el('button', { class: 'chip plain', type: 'button', 'aria-pressed': 'false', text: sc.t });
    b.addEventListener('click', () => {
      const next = Object.assign(JSON.parse(JSON.stringify(M.STATE)), JSON.parse(JSON.stringify(sc.s)));
      Object.keys(S).forEach(k => { delete S[k]; });
      Object.assign(S, next);
      A.pressGroup(scenBtns, b);
      scenNote.textContent = sc.d; scenNote.hidden = !sc.d;
      wantRun = true;
      applyState({ _restart: true }, true);
    });
    scenBtns.push(b); A.$('#bm-scen').append(b);
  });

  /* ---------- замечания ---------- */
  const chkBox = A.$('#bm-checks'), LV = { bad: 'Ошибка', warn: 'Внимание', info: 'Заметка' };
  let chkIds = null;
  const refreshChecks = force => {
    const list = statics.concat(R ? R.diag() : []), ids = list.map(c => c.id).join(',');
    if (!force && ids === chkIds) {
      A.$$('.bd-check p', chkBox).forEach((p, i) => { if (list[i] && p.textContent !== list[i].text) p.textContent = list[i].text; });
      return;
    }
    chkIds = ids; A.clear(chkBox);
    if (!list.length) { chkBox.append(A.el('p', { class: 'bd-ok', text: '✓ Настройки совместимы, замечаний нет.' })); return; }
    list.forEach(c => chkBox.append(A.el('div', { class: 'bd-check ' + c.lvl }, A.el('span', { class: 'pill ' + c.lvl, text: LV[c.lvl] }), A.el('p', { text: c.text }),
      c.fix ? A.el('button', { class: 'btn sm', type: 'button', text: 'Исправить: ' + c.fixT, onclick: () => applyState(c.fix) }) : null)));
  };

  /* ---------- сетка предсказаний: одно вычисление на поле и карты нейронов ---------- */
  const computeGrid = () => {
    if (!R) { grid = null; return; }
    const net = R.net, k = R.d.k, fs = R.S.feats, ws = net.sizes.slice(1, -1), N = G * G;
    const p = new Float32Array(N * k), hs = ws.map(n => new Float32Array(N * n)), fv = fs.map(() => new Float32Array(N));
    for (let gy = 0; gy < G; gy++) for (let gx = 0; gx < G; gx++) {
      const c = gy * G + gx, x = -RV + (gx + 0.5) / G * 2 * RV, y = RV - (gy + 0.5) / G * 2 * RV;
      const inp = M.featurize(fs, x, y); for (let i = 0; i < inp.length; i++) fv[i][c] = inp[i];
      const f = M.forward(net, inp, null), pr = M.probs(net, f.logits);
      for (let j = 0; j < k; j++) p[c * k + j] = pr[j];
      f.h.forEach((hl, l) => { const n = ws[l]; for (let j = 0; j < n; j++) hs[l][c * n + j] = hl[j]; });
    }
    const hsN = hs.map((a, l) => { const n = ws[l], m = new Float64Array(n); for (let q = 0; q < a.length; q++) { const v = Math.abs(a[q]); if (v > m[q % n]) m[q % n] = v; } return m; });
    const fvN = fv.map(a => { let m = 0; for (const v of a) m = Math.max(m, Math.abs(v)); return m; });
    grid = { k, p, hs, hsN, fv, fvN };
  };

  /* ---------- поле решений ---------- */
  const off = document.createElement('canvas'); off.width = off.height = G;
  const offCtx = off.getContext('2d'), img = offCtx.createImageData(G, G);
  const toPx = (v, w) => (v + RV) / (2 * RV) * w;
  const fieldSt = A.canvas(A.$('#bm-field'), () => {
    const { ctx, w, h } = fieldSt; if (!w) return;
    const C = A.C;
    ctx.clearRect(0, 0, w, h);
    if (!grid) {
      ctx.fillStyle = C.sunken; ctx.fillRect(0, 0, w, h);
      A.text(ctx, blocked ? 'Исправьте ошибку в настройках' : '…', w / 2, h / 2, { align: 'center', color: C.muted, size: 13 });
      return;
    }
    const k = grid.k, sf = A.rgb(C.surface), cc = CLS.map(c => A.rgb(C[c])), d = img.data;
    for (let c = 0; c < G * G; c++) {
      let b = 0; for (let j = 1; j < k; j++) if (grid.p[c * k + j] > grid.p[c * k + b]) b = j;
      const pm = grid.p[c * k + b], t = (pm - 1 / k) / (1 - 1 / k), a = 0.08 + 0.5 * t, col = cc[b], o = c * 4;
      d[o] = sf[0] + (col[0] - sf[0]) * a; d[o + 1] = sf[1] + (col[1] - sf[1]) * a; d[o + 2] = sf[2] + (col[2] - sf[2]) * a; d[o + 3] = 255;
    }
    offCtx.putImageData(img, 0, 0);
    ctx.imageSmoothingEnabled = true; ctx.drawImage(off, 0, 0, w, h);
    ctx.save(); ctx.strokeStyle = A.alpha(C.ink, 0.3); ctx.setLineDash([4, 4]); ctx.lineWidth = 1;
    const a0 = toPx(-1, w), a1 = toPx(1, w), b0 = h - toPx(1, h), b1 = h - toPx(-1, h);
    ctx.strokeRect(a0, b0, a1 - a0, b1 - b0); ctx.restore();
    const cols = CLS.map(c => C[c]);
    if (showTest) R.d.test.forEach(q => A.dot(ctx, toPx(q[0], w), h - toPx(q[1], h), 3.8, C.surface, cols[q[2]], 2));
    R.d.train.forEach(q => A.dot(ctx, toPx(q[0], w), h - toPx(q[1], h), 3.6, cols[q[2]], C.surface, 1.2));
  });
  const legend = A.$('#bm-legend');
  const showCb = A.el('input', { type: 'checkbox', checked: true });
  showCb.addEventListener('change', () => { showTest = showCb.checked; fieldSt.redraw(); });
  const renderLegend = () => {
    A.clear(legend);
    for (let j = 0; j < M.DATA[S.data].k; j++) legend.append(A.el('span', null, A.el('i', { style: `background:var(--${CLS[j]});width:11px;height:11px;border-radius:50%` }), 'класс ' + j));
    legend.append(A.el('span', { text: '● обучающие · ○ отложенные' }), A.el('label', { class: 'check' }, showCb, 'показывать отложенные'));
  };

  /* ---------- кривые loss ---------- */
  const curveLegTest = A.$('#bm-curve-leg-test');
  const curveSt = A.canvas(A.$('#bm-curve'), () => {
    const { ctx, w, h } = curveSt; if (!w) return;
    ctx.clearRect(0, 0, w, h);
    if (!R || !R.hist.length) return;
    const H = R.hist, C = A.C;
    let lo = Infinity, hi = 0;
    H.forEach(q => [q.trL, q.teL].forEach(v => { if (Number.isFinite(v) && v > 0) { lo = Math.min(lo, v); hi = Math.max(hi, v); } }));
    if (!Number.isFinite(lo)) return;
    const e0 = Math.floor(Math.log10(Math.max(lo, 1e-4))); let e1 = Math.ceil(Math.log10(hi)); if (e1 <= e0) e1 = e0 + 1;
    const yt = [], se = Math.ceil((e1 - e0) / 4); for (let e = e0; e <= e1; e += se) yt.push(Math.pow(10, e));
    const ymin = Math.pow(10, e0), ymax = Math.pow(10, e1), xmax = Math.max(H[H.length - 1].e, 1);
    const P = A.plot(ctx, { w, h, xmin: 0, xmax, ymin, ymax, ylog: true, yticks: yt, yfmt: fmtAxis, xticks: [0, xmax / 2, xmax], xfmt: v => A.fmt(v, xmax < 10 ? 1 : 0), pad: { l: 50, r: 18, b: 22, t: 8 } });
    const pts = key => H.filter(q => Number.isFinite(q[key])).map(q => [P.X(q.e), P.Y(A.clamp(q[key], ymin, ymax))]);
    A.path(ctx, pts('trL'), C.ink, 2);
    if (R.d.test.length) A.path(ctx, pts('teL'), C.hw, 2, [5, 4]);
    curveLegTest.hidden = !R.d.test.length;
  });

  /* ---------- нормы градиента ---------- */
  const gradLeg = A.$('#bm-grad-leg');
  const gradSt = A.canvas(A.$('#bm-grad'), () => {
    const { ctx, w, h } = gradSt; if (!w) return;
    ctx.clearRect(0, 0, w, h);
    const C = A.C;
    if (!R || !R.gnEma) { A.text(ctx, R ? 'появится после первого шага' : '', w / 2, h / 2, { align: 'center', size: 12, color: C.muted }); return; }
    const g = R.gnEma, n = g.length, worst = R.gnRatio && R.gnRatio.min < 1e-2 ? R.gnWorst : null;
    const pos = g.concat(worst || []).filter(v => v > 0);
    gradLeg.hidden = !worst;
    if (!pos.length) { A.text(ctx, 'все градиенты равны нулю', w / 2, h / 2, { align: 'center', size: 12, color: C.muted }); return; }
    const e1 = Math.ceil(Math.log10(Math.max(...pos))); let e0 = Math.floor(Math.log10(Math.min(...pos))); if (e1 - e0 < 2) e0 = e1 - 2;
    const yt = [], se = Math.ceil((e1 - e0) / 4); for (let e = e0; e <= e1; e += se) yt.push(Math.pow(10, e));
    const ymin = Math.pow(10, e0), P = A.plot(ctx, { w, h, xmin: 0, xmax: n, ymin, ymax: Math.pow(10, e1), ylog: true, yticks: yt, yfmt: fmtAxis, xticks: [], pad: { l: 50, b: 20, t: 8 } });
    for (let i = 0; i < n; i++) {
      const x0 = P.X(i + 0.2), x1 = P.X(i + 0.8), y = P.Y(Math.max(g[i], ymin));
      ctx.fillStyle = C.train; ctx.fillRect(x0, y, x1 - x0, P.y0 + P.h - y);
      if (worst) {
        const yw = P.Y(Math.max(worst[i], ymin));
        ctx.save(); ctx.strokeStyle = C.hw; ctx.lineWidth = 2; ctx.setLineDash([4, 3]); ctx.strokeRect(x0 + 1, yw, x1 - x0 - 2, P.y0 + P.h - yw); ctx.restore();
      }
      A.text(ctx, 'W' + (i + 1), (x0 + x1) / 2, P.y0 + P.h + 14, { align: 'center', size: 11, color: C.muted });
    }
  });

  /* ---------- схема сети с картами нейронов ---------- */
  const netCv = A.$('#bm-net');
  const tOff = document.createElement('canvas'); tOff.width = tOff.height = G;
  const tCtx = tOff.getContext('2d'), tImg = tCtx.createImageData(G, G);
  let rects = [];
  const paint = (ctx, x, y, s, get, norm, pc, nc, sf) => {
    const d = tImg.data;
    for (let c = 0; c < G * G; c++) {
      const v = norm > 1e-12 ? get(c) / norm : 0, col = v >= 0 ? pc : nc, a = Math.min(1, Math.abs(v)) * 0.85, o = c * 4;
      d[o] = sf[0] + (col[0] - sf[0]) * a; d[o + 1] = sf[1] + (col[1] - sf[1]) * a; d[o + 2] = sf[2] + (col[2] - sf[2]) * a; d[o + 3] = 255;
    }
    tCtx.putImageData(tImg, 0, 0);
    ctx.imageSmoothingEnabled = true; ctx.drawImage(tOff, x, y, s, s);
  };
  const netH = () => { const m = Math.max(1, ...sizes()); return A.clamp(m * 31 + 40, 150, 480); };
  const netSt = A.canvas(netCv, () => {
    const { ctx, w, h } = netSt; if (!w) return;
    const C = A.C;
    ctx.clearRect(0, 0, w, h); rects = [];
    if (!R || !grid) return;
    const net = R.net, sz = net.sizes, cols = sz.length, feats = R.S.feats;
    const padL = 58, padR = 14, top = 6, bot = 22, maxN = Math.max(...sz);
    const span = w - padL - padR, colGap = cols > 1 ? span / (cols - 1) : span;
    const s = A.clamp(Math.min((h - top - bot) / maxN - 5, colGap - 28), 12, 34);
    const cx = l => padL + s / 2 + l * (span - s) / Math.max(1, cols - 1);
    const cy = (i, n) => top + (h - top - bot) / 2 + (i - (n - 1) / 2) * (s + 5);
    // рёбра
    for (let l = 0; l < cols - 1; l++) {
      const nin = sz[l], nout = sz[l + 1], W = net.W[l];
      for (let j = 0; j < nout; j++) for (let i = 0; i < nin; i++) {
        const wv = W[j * nin + i], a = Math.abs(wv);
        ctx.strokeStyle = A.alpha(wv >= 0 ? C.inf : C.hw, 0.18 + Math.min(0.6, a * 0.3));
        ctx.lineWidth = 0.5 + Math.min(3.5, a * 1.2);
        ctx.beginPath(); ctx.moveTo(cx(l) + s / 2, cy(i, nin)); ctx.lineTo(cx(l + 1) - s / 2, cy(j, nout)); ctx.stroke();
      }
    }
    const sf = A.rgb(C.surface), pi = A.rgb(C.inf), ph = A.rgb(C.hw), k = grid.k;
    const frame = (x, y) => { ctx.strokeStyle = C.ruleStrong; ctx.lineWidth = 1; ctx.strokeRect(x + 0.5, y + 0.5, s - 1, s - 1); };
    // входы
    feats.forEach((f, i) => {
      const x = cx(0) - s / 2, y = cy(i, feats.length) - s / 2;
      paint(ctx, x, y, s, c => grid.fv[i][c], grid.fvN[i], pi, ph, sf); frame(x, y);
      A.text(ctx, M.FEATURES[f].t, x - 6, y + s / 2 + 4, { align: 'right', size: 11.5, color: C.ink2, mono: true });
      rects.push({ x, y, s, tip: () => `<b>Вход: ${A.esc(M.FEATURES[f].t)}</b><br>признак, вычисленный из координат точки` });
    });
    // скрытые слои
    for (let l = 0; l < cols - 2; l++) {
      const n = sz[l + 1], alive = R.alive && R.alive[l];
      for (let j = 0; j < n; j++) {
        const x = cx(l + 1) - s / 2, y = cy(j, n) - s / 2;
        paint(ctx, x, y, s, c => grid.hs[l][c * n + j], grid.hsN[l][j], pi, ph, sf); frame(x, y);
        const dead = alive && !alive[j];
        if (dead) { ctx.save(); ctx.strokeStyle = C.bad; ctx.lineWidth = 1.5; ctx.beginPath(); ctx.moveTo(x + 3, y + 3); ctx.lineTo(x + s - 3, y + s - 3); ctx.moveTo(x + s - 3, y + 3); ctx.lineTo(x + 3, y + s - 3); ctx.stroke(); ctx.restore(); }
        rects.push({ x, y, s, tip: () => `<b>Слой ${l + 1}, нейрон ${j + 1}</b><br>смещение b = ${A.fix(net.b[l][j], 3)}<br>входящих весов: ${sz[l]}${dead ? '<br>мёртвый: выход 0 на всех обучающих точках' : ''}` });
      }
    }
    // выход
    const nO = sz[cols - 1];
    for (let j = 0; j < nO; j++) {
      const x = cx(cols - 1) - s / 2, y = cy(j, nO) - s / 2;
      if (nO === 1) paint(ctx, x, y, s, c => grid.p[c * k + 1] - 0.5, 0.5, pi, ph, sf);
      else { const pc = A.rgb(C[CLS[j]]); paint(ctx, x, y, s, c => grid.p[c * k + j], 1, pc, pc, sf); }
      frame(x, y);
      rects.push({ x, y, s, tip: () => nO === 1 ? '<b>Выход</b><br>вероятность класса 1 (сигмоида)' : `<b>Выход ${j}</b><br>вероятность класса ${j} (softmax)` });
    }
    // подписи столбцов
    for (let l = 0; l < cols; l++) A.text(ctx, l === 0 ? 'вход' : l === cols - 1 ? 'выход' : 'слой ' + l, cx(l), h - 5, { align: 'center', size: 11, color: C.muted });
  });
  A.tipOn(netCv, e => {
    const r = netCv.getBoundingClientRect(), x = e.clientX - r.left, y = e.clientY - r.top;
    const q = rects.find(t => x >= t.x && x <= t.x + t.s && y >= t.y && y <= t.y + t.s);
    return q ? q.tip() : null;
  });

  /* ---------- статистика и формула ---------- */
  const stEl = {};
  [['ep', 'Эпоха'], ['st', 'Шаг'], ['trL', 'Loss обуч.'], ['teL', 'Loss отлож.'], ['trA', 'Точность обуч.'], ['teA', 'Точность отлож.'], ['lr', 'η сейчас'], ['dead', 'Мёртвых ReLU']].forEach(([k, t]) => {
    const b = A.el('b', { text: '—' }), box = A.el('div', { class: 'stat' }, A.el('span', { text: t }), b);
    stEl[k] = b; if (k === 'dead') stEl.deadBox = box;
    A.$('#bm-stats').append(box);
  });
  const updStats = () => {
    const q = R && R.hist[R.hist.length - 1], set = (k, v) => { if (stEl[k].textContent !== v) stEl[k].textContent = v; };
    set('ep', q ? A.fmt(q.e, q.e < 10 ? 2 : 0) : '—'); set('st', R ? A.int(R.net.t) : '—');
    set('trL', q ? fmtL(q.trL) : '—'); set('teL', q && R.d.test.length ? fmtL(q.teL) : '—');
    set('trA', q ? pct(q.trA) : '—'); set('teA', q && R.d.test.length ? pct(q.teA) : '—');
    set('lr', R ? fmtLr(+M.lrAt(R.net.cfg, Math.max(1, R.net.t)).toPrecision(3)) : '—');
    stEl.deadBox.hidden = !(R && R.dead != null);
    if (R && R.dead != null) set('dead', A.fmt(R.dead * 100, 0) + '%');
  };
  const renderFormula = () => {
    const sz = sizes(), terms = [];
    for (let l = 0; l < sz.length - 1; l++) terms.push(`${sz[l]}·${sz[l + 1]} + ${sz[l + 1]}`);
    A.$('#bm-formula').innerHTML = `Параметров = Σ (n<sub>вход</sub>·n<sub>выход</sub> + n<sub>выход</sub>) = ${terms.join(' + ')} = <b>${A.int(M.paramCount(sz))}</b>`;
  };

  /* ---------- цикл обучения ---------- */
  const runBtn = A.$('#bm-run'), stepBtn = A.$('#bm-step'), gcBtn = A.$('#bm-gc');
  const setRun = () => {
    runBtn.textContent = loop.running ? '⏸ Пауза' : '▶ Учить';
    [runBtn, stepBtn, gcBtn, A.$('#bm-reset')].forEach(b => { b.disabled = blocked; });
  };
  const drawSmall = () => { curveSt.redraw(); gradSt.redraw(); updStats(); };
  const drawAll = () => { fieldSt.redraw(); netSt.redraw(); drawSmall(); };
  // оценка на выборках — не чаще раза в 60 мс; карты — не чаще раза в 200 мс и не дольше ~1/6 времени кадра
  let lastGrid = 0, lastChk = 0, lastRec = 0, gridEvery = 200;
  const loop = A.loop(root, () => {
    if (!R) return false;
    const t0 = performance.now();
    for (let n = 0; n < speed && R.net.t < runUntil && !R.net.diverged; n++) { R.train(1); if (performance.now() - t0 > 10) break; }
    const done = R.net.diverged || R.net.t >= runUntil;
    if (done || t0 - lastRec > 60) { R.record(); lastRec = t0; }
    const now = performance.now();
    if (done || now - lastGrid > gridEvery) {
      computeGrid(); fieldSt.redraw(); netSt.redraw();
      const cost = performance.now() - now; lastGrid = performance.now(); gridEvery = Math.max(200, 6 * cost);
    }
    drawSmall();
    if (done || now - lastChk > 1000) { refreshChecks(); lastChk = now; }
    if (done) return false;
  }, { autostart: false });
  loop.onstop = setRun;
  const restart = () => {
    statics = M.checks(S);
    blocked = statics.some(c => c.lvl === 'bad');
    if (blocked) { R = null; grid = null; loop.stop(); }
    else { R = M.session(S); R.record(); runUntil = R.net.t + MAX_RUN; computeGrid(); if (wantRun) loop.start(); }
    A.$('#bm-gc-out').textContent = '';
    netCv.style.height = netH() + 'px';
    setRun(); refreshChecks(true); drawAll();
  };
  runBtn.addEventListener('click', () => {
    if (!R) return;
    if (loop.running) { loop.stop(); wantRun = false; }
    else {
      if (R.net.diverged) { wantRun = true; restart(); return; }
      if (R.net.t >= runUntil) runUntil = R.net.t + MAX_RUN;
      wantRun = true; loop.start();
    }
    setRun();
  });
  stepBtn.addEventListener('click', () => {
    if (!R) return;
    loop.stop(); wantRun = false;
    if (!R.net.diverged) R.train(1);
    R.record(); computeGrid(); drawAll(); refreshChecks(); setRun();
  });
  A.$('#bm-reset').addEventListener('click', () => { S.wseed++; restart(); });
  gcBtn.addEventListener('click', () => {
    if (!R) return;
    const batch = R.d.train.slice(0, 16), g = M.gradCheck(R.net, batch, { max: 300 });
    const kink = S.act === 'relu' || S.act === 'leaky';
    A.$('#bm-gc-out').innerHTML = `Проверено ${A.int(g.n)} из ${A.int(g.total)} параметров на ${batch.length} обучающих точках, шаг ${A.int(R.net.t)}: <b>${g.bad ? 'не сошлось ' + g.bad : 'все сошлись'}</b>. `
      + `Медиана относительной ошибки ${sciz(g.median)}, худшее абсолютное расхождение ${sciz(g.worst.diff)} при пределе округления ≈ ${sciz(g.floor)}.`
      + (g.bad && kink ? ' Единичные расхождения у ReLU — излом в нуле, попавший в ±h, а не ошибка обратного прохода.' : '');
  });

  sync();
  restart();
});

/* ================= Конструктор Transformer: интерфейс ================= */
Atlas.mod('builder-tf', () => {
  const A = Atlas, TF = A.tf;
  const root = A.$('#bt'); if (!root || !TF || !A.DEVICES) return;
  const L2 = 'https://arxiv.org/abs/2307.09288', L3 = 'https://arxiv.org/abs/2407.21783';
  const HELP = {
    preset: { t: 'Готовые модели', h: '<p>Конфигурации из файлов config.json на Hugging Face. Число параметров для каждой совпадает с файлами весов (safetensors) до единицы. Любое изменение архитектурной ручки переводит конструктор в режим «своя архитектура».</p>' },
    L: { t: 'Число слоёв L', h: '<p>Сколько Transformer-блоков стоит друг за другом (раздел 14). Каждый блок добавляет attention и MLP, поэтому параметры, KV-cache и время почти пропорциональны L. У Llama 3: 16 слоёв у 1B, 32 у 8B, 80 у 70B, 126 у 405B.</p>' },
    D: { t: 'Размер модели D', h: '<p>Длина вектора, которым представлен каждый токен в residual stream (разделы 11 и 14). Параметры слоя растут примерно как D²: удвоение D даёт в 4 раза больше весов attention и MLP.</p><p>Размеры матриц лучше делать кратными 64: так Tensor Cores работают эффективнее.</p>', src: [['NVIDIA: Matrix Multiplication Background', 'https://docs.nvidia.com/deeplearning/performance/dl-performance-matrix-multiplication/index.html']] },
    h: { t: 'Головы запросов h', h: '<p>На сколько независимых «взглядов» делится attention (раздел 13). Каждая голова ищет свой тип связей между токенами.</p><p>Если d_head считается автоматически как D/h, число голов не меняет число параметров — только размер каждой головы. D должно делиться на h.</p>' },
    kv: { t: 'Головы K/V n_kv', h: '<p>Сколько голов у ключей и значений. n_kv = h — классическое многоголовое внимание (MHA), n_kv = 1 — MQA, между ними — GQA: группа голов запросов делит одну голову K/V. h должно делиться на n_kv.</p><p>KV-cache пропорционален n_kv: у Llama 3 8 голов K/V на 32 головы запросов, и кэш в 4 раза меньше, чем был бы при MHA (раздел 13).</p>', src: [['Ainslie et al., 2023 (GQA)', 'https://arxiv.org/abs/2305.13245'], ['Shazeer, 2019 (MQA)', 'https://arxiv.org/abs/1911.02150']] },
    dh: { t: 'Размер головы d_head', h: '<p>Сколько чисел в векторе одной головы. Обычно d_head = D/h (64 или 128). Некоторые модели, например Gemma, задают его отдельно — тогда h·d_head может не равняться D.</p><p>RoPE поворачивает пары координат, поэтому d_head должен быть чётным. FlashAttention-2 поддерживает головы до 256; обратный проход для голов больше 192 требует A100 или H100.</p>', src: [['FlashAttention', 'https://github.com/Dao-AILab/flash-attention']] },
    ff: { t: 'Ширина MLP d_ff', h: '<p>Размер внутреннего слоя MLP. В SwiGLU три матрицы D×d_ff, и d_ff обычно около 8/3·D ≈ 2,67·D, чтобы параметров было столько же, сколько в обычном MLP с 4·D (Shazeer, 2020); у Llama 3 — 3,5·D. В GPT-2 две матрицы и d_ff = 4·D.</p><p>MLP — большая часть слоя: у Llama 3.1 8B около 81% его параметров.</p>', src: [['Shazeer, 2020 (SwiGLU)', 'https://arxiv.org/abs/2002.05202']] },
    V: { t: 'Размер словаря |V|', h: '<p>Сколько разных токенов знает токенизатор (раздел 10). Словарь даёт две большие матрицы: таблицу эмбеддингов |V|×D на входе и выходную D×|V|. У Llama 3.1 8B это 2 × 525 млн — 13% всех параметров.</p><p>Словарь, кратный 64, ускоряет выходной слой; nanoGPT поэтому дополняет словарь GPT-2 с 50 257 до 50 304.</p>', src: [['nanoGPT', 'https://github.com/karpathy/nanoGPT']] },
    tied: { t: 'Общая матрица входа и выхода', h: '<p>Одна и та же матрица и превращает номер токена в вектор, и превращает вектор обратно в логиты. Экономит |V|·D параметров — так сделано у GPT-2 и Llama 3.2 1B/3B. При инференсе из входной таблицы читается одна строка на токен, а выходная матрица читается целиком, поэтому раздельные матрицы увеличивают память, но почти не замедляют decode.</p>' },
    mlp: { t: 'Тип MLP', h: '<p><b>SwiGLU</b> (Llama, Mistral, Qwen): (SiLU(x·W<sub>gate</sub>) ⊙ x·W<sub>up</sub>)·W<sub>down</sub> — три матрицы. <b>GELU</b> (GPT-2, BERT): GELU(x·W<sub>1</sub>)·W<sub>2</sub> — две матрицы. Устройство — в разделе 14.</p>' },
    norm: { t: 'Нормализация', h: '<p><b>RMSNorm</b> делит вектор на его среднеквадратичное значение и умножает на γ — D параметров. <b>LayerNorm</b> ещё вычитает среднее и добавляет сдвиг β — 2·D параметров. На общий размер почти не влияет. В каждом слое две нормы и ещё одна в конце.</p>' },
    bias: { t: 'Смещения', h: '<p>Прибавляются ли смещения b в линейных слоях. У Llama и Mistral их нет вовсе, у Qwen2.5 — только у проекций Q, K, V, у GPT-2 — везде, включая MLP.</p>' },
    pos: { t: 'Позиции', h: '<p><b>RoPE</b> поворачивает Q и K на угол, пропорциональный позиции (раздел 12); параметров нет. <b>Обучаемые позиции</b> (GPT-2) — таблица n_pos×D: для позиций дальше n_pos векторов просто нет, и длиннее контекст не сделать.</p>' },
    ctx: { t: 'Обученный контекст', h: '<p>Длина текста, на которой модель обучали (max_position_embeddings). На более длинном контексте без интерполяции позиций (PI, YaRN) качество резко падает. База RoPE задаёт частоты поворота: у Llama 3 — 500 000, у Mistral 7B — 10 000; в расчётах она не участвует и нужна для экспорта config.json.</p>', src: [['Chen et al., 2023 (PI)', 'https://arxiv.org/abs/2306.15595'], ['Peng et al., 2023 (YaRN)', 'https://arxiv.org/abs/2309.00071']] },
    E: { t: 'Mixture of Experts', h: '<p>Вместо одного MLP в слое — E экспертов; роутер (матрица D×E) выбирает для каждого токена k из них. Хранить в памяти нужно всех экспертов, а считать — только k: у Mixtral 8×7B 46,7 млрд параметров, из них активных на токен 12,9 млрд.</p><p>Общие эксперты работают для каждого токена, помимо выбранных роутером (так устроены модели DeepSeek). E = 1 — обычная плотная модель.</p>', src: [['Shazeer et al., 2017', 'https://arxiv.org/abs/1701.06538'], ['Jiang et al., 2024 (Mixtral)', 'https://arxiv.org/abs/2401.04088']] },
    W: { t: 'Скользящее окно', h: '<p>Каждый токен смотрит только на W предыдущих. KV-cache перестаёт расти после W токенов, а стоимость attention растёт с длиной линейно, а не квадратично. У Mistral 7B v0.1 окно 4096 во всех слоях. «Каждый второй слой» — чередование локальных и глобальных слоёв, как у Gemma 2 и gpt-oss. 0 — окна нет.</p>', src: [['Jiang et al., 2023 (Mistral 7B)', 'https://arxiv.org/abs/2310.06825']] },
    mode: { t: 'Режим', h: '<p><b>Инференс</b> — веса, KV-cache и немного активаций. <b>LoRA / QLoRA</b> — база заморожена в выбранном формате, обучаются маленькие матрицы. <b>Полное обучение</b> — AdamW в смешанной точности: 16 байт на параметр плюс активации. Формулы — те же, что у стенда раздела 20.</p>' },
    dev: { t: 'Устройство', h: '<p>Тот же список, что в разделе 20: объём памяти, пропускная способность и пиковые FLOPS в BF16 по спецификациям производителей. Для Apple доступно около 75% единой памяти. «8 × H100» считается как одно устройство с суммарной памятью и скоростью (идеальный тензорный параллелизм).</p>' },
    wFmt: { t: 'Формат весов', h: '<p>Сколько бит в среднем занимает один вес с учётом масштабов групп: Q8_0 — 8,5, Q5_K_M — 5,7, Q4_K_M — 4,85, MXFP4 — 4,25 (блоки по 32 числа с общим 8-битным масштабом), INT4 — 4,5, как в разделе 20. Квантизация — в разделе 21.</p>' },
    kvFmt: { t: 'Формат KV-cache', h: '<p>В чём хранятся ключи и значения: FP16 — 2 байта, FP8 — 1, Q8_0 — 8,5 бита, Q4_0 — 4,5 бита (форматы llama.cpp: блоки по 32 числа с масштабом FP16).</p>', src: [['llama.cpp', 'https://github.com/ggml-org/llama.cpp']] },
    T: { t: 'Контекст T', h: '<p>Сколько токенов в последовательности. Для инференса — длина KV-cache (вопрос плюс ответ); скорость decode считается в среднем за генерацию, когда заполнена половина кэша. Для обучения — длина обучающей последовательности.</p>' },
    B: { t: 'Батч B', h: '<p>Сколько последовательностей обрабатывается одновременно. При decode веса читаются один раз на весь батч, поэтому суммарная скорость растёт почти пропорционально B, пока не упрётся в вычисления или память под KV-cache (раздел 20).</p>' },
    loraR: { t: 'Ранг LoRA r', h: '<p>Размер маленьких матриц поправки: на каждую матрицу d<sub>вход</sub>×d<sub>выход</sub> обучается r·(d<sub>вход</sub> + d<sub>выход</sub>) параметров (раздел 19). Здесь LoRA стоит на всех семи матрицах слоя (у MoE — на всех экспертах), 16 байт на обучаемый параметр.</p>', src: [['Hu et al., 2021 (LoRA)', 'https://arxiv.org/abs/2106.09685']] },
    recompute: { t: 'Пересчёт активаций', h: '<p><b>С пересчётом</b> (как в разделе 20) хранятся только входы слоёв и один слой целиком: 2·B·T·D·L + 34·B·T·D байт плюс логиты. Остальное пересчитывается при обратном проходе — ценой ещё одного прямого прохода, который здесь в оценке времени не учтён. <b>Без пересчёта</b> — около 34·B·T·D байт на каждый слой (оценка для BF16 и FlashAttention).</p>', src: [['Korthikanti et al., 2023', 'https://arxiv.org/abs/2205.05198']] },
    mfu: { t: 'MFU', h: '<p>Доля пиковой производительности, которую реально получает обучение на кластере. У Llama 3 405B — 38–43% (раздел 18).</p>', src: [['Llama Team, 2024', L3]] },
    gpus: { t: 'GPU для предобучения', h: '<p>Сколько устройств выбранного типа работает параллельно. GPU-часы от этого не зависят, меняется только календарное время. Llama 3 405B обучали на кластере до 16 384 H100.</p>', src: [['Llama Team, 2024', L3]] },
    tokens: { t: 'Токенов обучения', h: '<p>По правилу Chinchilla вычислительно оптимально примерно 20 токенов на параметр (Hoffmann и др., 2022). Современные модели обучают гораздо дольше: Llama 3 8B — на 15 трлн токенов, это почти 1900 токенов на параметр. Вычисления C = 6·N·D (раздел 18); для MoE N — активные параметры.</p>', src: [['Hoffmann et al., 2022', 'https://arxiv.org/abs/2203.15556'], ['Llama Team, 2024', L3]] },
    mem: { t: 'Память на устройстве', h: '<p>Из чего складывается нужная память и где проходит граница доступного объёма. Служебная часть — 0,8 ГБ на GPU, 1,5 ГБ на Apple, 0,5 ГБ на CPU (среда выполнения, буферы). Если модель не помещается в видеокарту, но помещается в ОЗУ, часть весов выгружается, как в llama.cpp, и скорость падает — это учтено.</p>' },
    parts: { t: 'Разбивка параметров', h: '<p>Сколько параметров приходится на эмбеддинги, attention, MLP или экспертов, роутер, нормы, выходную матрицу и позиции. У малых моделей заметную долю занимает словарь, у больших почти всё — MLP.</p>' },
    formulas: { t: 'Формулы', h: '<p>Те же формулы, что в разделах 16, 20 и в «Всех формулах», с подставленными числами текущей конфигурации. Эффективность: 70% пропускной способности памяти, 60% пика на decode, 50% на prefill, 40% на обучение — как у стенда раздела 20.</p>' }
  };

  /* ---------- состояние ---------- */
  const C = Object.assign({}, TF.PRESETS.l8), Rn = Object.assign({}, TF.RUN);
  let preset = 'l8', prev = null;
  const ARCH = ['L', 'D', 'h', 'kv', 'dh', 'ff', 'V', 'tied', 'mlp', 'norm', 'bias', 'pos', 'npos', 'ctx', 'ropeBase', 'E', 'k', 'shared', 'W', 'swaEvery'];

  /* ---------- пояснения ---------- */
  const helpEl = A.el('div', { class: 'bd-help', id: 'bt-help', role: 'region', 'aria-label': 'Пояснение', hidden: true });
  let helpKey = null;
  const closeHelp = () => { helpKey = null; helpEl.hidden = true; A.$$('.bd-q', root).forEach(b => b.setAttribute('aria-expanded', 'false')); };
  const openHelp = (key, btn) => {
    if (helpKey === key) { closeHelp(); return; }
    const H = HELP[key]; if (!H) return;
    helpKey = key;
    A.clear(helpEl).append(A.el('h5', { text: H.t }), A.el('div', { html: H.h }),
      H.src ? A.el('p', { class: 'src', html: '<b>Источники:</b> ' + H.src.map(([t, u]) => `<a href="${u}" target="_blank" rel="noopener">${A.esc(t)}</a>`).join(' · ') }) : null,
      A.el('button', { class: 'btn sm bd-help-x', type: 'button', 'aria-label': 'Закрыть пояснение', text: '✕', onclick: () => { closeHelp(); btn.focus(); } }));
    (btn.closest('.bd-group, .bd-anchor, .viz-head') || root).after(helpEl);
    helpEl.hidden = false;
    A.$$('.bd-q', root).forEach(b => b.setAttribute('aria-expanded', String(b.dataset.help === key)));
  };
  root.addEventListener('click', e => { const b = e.target.closest('.bd-q'); if (b) openHelp(b.dataset.help, b); });
  helpEl.addEventListener('keydown', e => { if (e.key === 'Escape') { const b = A.$(`.bd-q[data-help="${helpKey}"]`, root); closeHelp(); if (b) b.focus(); } });
  const qBtn = (key, label) => A.el('button', { class: 'bd-q', type: 'button', 'data-help': key, 'aria-label': 'Пояснение: ' + label, 'aria-expanded': 'false', 'aria-controls': 'bt-help', text: '?' });

  /* ---------- ручки ---------- */
  const ctl = {};
  const lbl = (help, text, forId, out) => A.el('div', { class: 'bd-lbl' }, A.el('label', { for: forId, text }), qBtn(help, text), out || null);
  const numCtl = (key, text, min, max, step, help, obj) => {
    const id = 'bt-' + key, inp = A.el('input', { type: 'number', id, min, max, step: step || 1, inputmode: 'numeric', style: 'width:100%' });
    inp.addEventListener('change', () => {
      let v = Math.round(parseFloat(inp.value));
      if (!Number.isFinite(v)) { inp.value = (obj || C)[key]; return; }
      v = A.clamp(v, min, max); inp.value = v; set(key, v, obj);
    });
    ctl[key] = { set: v => { inp.value = v; }, obj: obj || C };
    return A.el('div', { class: 'ctrl' }, lbl(help || key, text, id), inp);
  };
  const selCtl = (key, text, opts, conv, help, obj) => {
    const id = 'bt-' + key, s = A.el('select', { id });
    opts.forEach(([v, t]) => s.append(A.el('option', { value: String(v), text: t })));
    s.addEventListener('change', () => set(key, conv ? conv(s.value) : s.value, obj));
    ctl[key] = { set: v => { s.value = String(v); }, obj: obj || C };
    return A.el('div', { class: 'ctrl' }, lbl(help || key, text, id), s);
  };
  const logCtl = (key, text, min, max, help, obj) => {
    obj = obj || Rn;
    const id = 'bt-' + key, inp = A.el('input', { type: 'range', id, min, max, step: 1 }), out = A.el('output', { for: id });
    const on = () => { const v = Math.pow(2, +inp.value); out.textContent = A.int(v); set(key, v, obj); };
    inp.addEventListener('input', on); inp.addEventListener('change', on);
    ctl[key] = { set: v => { inp.value = Math.round(Math.log2(v)); out.textContent = A.int(v); }, obj: obj || Rn };
    return A.el('div', { class: 'ctrl' }, lbl(help || key, text, id, out), inp);
  };
  const rngCtl = (key, text, min, max, step, fmt, help, obj) => {
    obj = obj || Rn;
    const id = 'bt-' + key, inp = A.el('input', { type: 'range', id, min, max, step }), out = A.el('output', { for: id });
    inp.addEventListener('input', () => { out.textContent = fmt(+inp.value); set(key, +inp.value, obj); });
    ctl[key] = { set: v => { inp.value = v; out.textContent = fmt(v); }, obj: obj || Rn };
    return A.el('div', { class: 'ctrl' }, lbl(help || key, text, id, out), inp);
  };
  const dhAuto = A.el('input', { type: 'checkbox', id: 'bt-dhauto' });
  const dhBox = numCtl('dh', 'd_head', 8, 512, 2);
  dhBox.append(A.el('label', { class: 'check', for: 'bt-dhauto' }, dhAuto, 'авто = D/h'));
  const dhInp = A.$('input[type=number]', dhBox);
  dhAuto.addEventListener('change', () => set('dh', dhAuto.checked ? null : Math.round(C.D / C.h) || 64));
  ctl.dh = { set: v => { dhAuto.checked = v == null; dhInp.disabled = v == null; dhInp.value = v == null ? +(C.D / C.h).toFixed(2) : v; }, obj: C };
  const tiedBox = A.el('input', { type: 'checkbox', id: 'bt-tied' });
  tiedBox.addEventListener('change', () => set('tied', tiedBox.checked));
  ctl.tied = { set: v => { tiedBox.checked = !!v; }, obj: C };
  const nposBox = numCtl('npos', 'n_pos (позиций)', 16, 1048576, 1, 'pos');
  const kBox = numCtl('k', 'top-k', 1, 256, 1, 'E'), shBox = numCtl('shared', 'Общих экспертов', 0, 8, 1, 'E');
  const swaBox = selCtl('swaEvery', 'Окно на слоях', [[1, 'во всех'], [2, 'в каждом втором']], Number, 'W');
  const loraBox = selCtl('loraR', 'Ранг LoRA r', [4, 8, 16, 32, 64, 128, 256].map(x => [x, String(x)]), Number, null, Rn);
  const recBox = selCtl('recompute', 'Активации', [['full', 'с пересчётом'], ['none', 'без пересчёта']], null, null, Rn);
  const group = (title, ...kids) => A.el('div', { class: 'bd-group' }, A.el('h4', { text: title }), A.el('div', { class: 'ctrls' }, ...kids));
  A.$('#bt-ctrls').append(
    group('Размеры',
      numCtl('L', 'Слоёв L', 1, 256), numCtl('D', 'Размер D', 64, 65536, 64), numCtl('h', 'Голов h', 1, 256), numCtl('kv', 'Голов K/V n_kv', 1, 256),
      dhBox, numCtl('ff', 'd_ff', 64, 262144, 64), numCtl('V', 'Словарь |V|', 256, 1048576),
      A.el('div', { class: 'ctrl', style: 'align-content:end' }, A.el('div', { class: 'bd-lbl' }, A.el('label', { class: 'check', for: 'bt-tied' }, tiedBox, 'общая матрица входа и выхода'), qBtn('tied', 'общая матрица')))),
    group('Устройство блока',
      selCtl('mlp', 'MLP', [['swiglu', 'SwiGLU / GeGLU'], ['gelu', 'GELU (2 матрицы)']]), selCtl('norm', 'Нормализация', [['rms', 'RMSNorm'], ['ln', 'LayerNorm']]),
      selCtl('bias', 'Смещения', [['none', 'нет'], ['qkv', 'только Q, K, V'], ['all', 'везде']]), selCtl('pos', 'Позиции', [['rope', 'RoPE'], ['learned', 'обучаемые']]),
      nposBox, numCtl('ctx', 'Обученный контекст', 128, 16777216, 1, 'ctx'), numCtl('ropeBase', 'База RoPE', 1, 1e9, 1, 'ctx'),
      numCtl('E', 'Экспертов E', 1, 512), kBox, shBox, numCtl('W', 'Окно W (0 — нет)', 0, 1048576), swaBox),
    group('Запуск',
      selCtl('mode', 'Режим', [['inf', 'Инференс'], ['lora', 'LoRA / QLoRA'], ['full', 'Полное обучение (AdamW)']], null, null, Rn),
      selCtl('dev', 'Устройство', A.DEVICES.map(d => [d.id, d.n]), null, null, Rn),
      selCtl('wFmt', 'Формат весов', Object.entries(TF.WFMT).map(([k, f]) => [k, `${f.t} · ${A.fmt(f.bits, 2)} бит`]), null, null, Rn),
      selCtl('kvFmt', 'Формат KV-cache', Object.entries(TF.KVFMT).map(([k, f]) => [k, `${f.t} · ${A.fmt(f.bits, 1)} бит`]), null, null, Rn),
      logCtl('T', 'Контекст T', 7, 20), logCtl('B', 'Батч B', 0, 8), loraBox, recBox),
    group('Предобучение с нуля',
      rngCtl('mfu', 'MFU', 10, 60, 1, v => v + '%'), logCtl('gpus', 'GPU', 0, 17),
      selCtl('tokens', 'Токенов', [[0, '20·N (Chinchilla)'], [1e11, '100 млрд'], [1e12, '1 трлн'], [2e12, '2 трлн'], [1.5e13, '15 трлн']], Number, null, Rn)));

  /* ---------- пресеты ---------- */
  const psel = A.$('#bt-preset');
  Object.entries(TF.PRESETS).forEach(([k, p]) => psel.append(A.el('option', { value: k, text: p.n })));
  psel.append(A.el('option', { value: 'custom', text: 'Своя архитектура' }));
  psel.addEventListener('change', () => {
    if (psel.value === 'custom') return;
    const wasLearned = C.pos === 'learned';
    preset = psel.value; Object.assign(C, TF.PRESETS[preset]);
    if (C.pos === 'learned' && Rn.T > C.npos) Rn.T = C.npos;
    else if (wasLearned && C.pos !== 'learned') Rn.T = TF.RUN.T;
    update();
  });

  const set = (key, v, obj) => {
    (obj || C)[key] = v;
    if (ARCH.includes(key)) preset = 'custom';
    if (key === 'E' && v > 1 && C.k > v) C.k = Math.min(2, v);
    update();
  };

  /* ---------- вывод ---------- */
  const GiB = A.GiB, LV = { bad: 'Ошибка', warn: 'Внимание', info: 'Заметка' };
  const stat = (k, v, sub) => A.el('div', { class: 'stat' }, A.el('span', { text: k }), A.el('b', { text: v }), sub ? A.el('span', { text: sub }) : null);
  const tpsTxt = v => Number.isFinite(v) ? A.fmt(v, v < 10 ? 1 : 0) + ' ток/с' : '—';
  const SEG = [['w', 'Веса', 'mem'], ['kv', 'KV-cache', 'dec'], ['act', 'Активации', 'inf'], ['grad', 'Градиенты', 'train'], ['opt', 'Оптимизатор / LoRA', 'hw'], ['oh', 'Служебное', 'base']];
  const PARTS = [['emb', 'Эмбеддинги', 'inf'], ['attn', 'Attention', 'ring'], ['mlp', 'MLP / эксперты', 'train'], ['router', 'Роутер', 'hw'], ['norms', 'Нормы', 'base'], ['head', 'Выходная матрица', 'mem'], ['pos', 'Позиции', 'ext']];
  const bar = (svg, items, W, max, capX, capTxt) => {
    A.clear(svg); let x = 0;
    items.forEach(([v, name, c]) => {
      if (!v) return;
      const w = v / max * W, r = A.s('rect', { x, y: 12, width: Math.max(0.6, w), height: 30, style: `fill:var(--${c})` });
      A.tipOn(r, () => name); svg.append(r);
      x += w;
    });
    if (capX != null) {
      svg.append(A.s('line', { x1: capX, y1: 4, x2: capX, y2: 50, style: 'stroke:var(--ink);stroke-width:2.5' }));
      svg.append(A.s('text', { x: Math.min(capX, W - 4), y: 68, 'text-anchor': capX > W - 150 ? 'end' : 'middle', style: 'font-size:12px;fill:var(--ink);font-weight:600', text: capTxt }));
    }
  };
  const nearest = (P) => {
    const same = Object.entries(TF.PRESETS).find(([, p]) => ARCH.every(k => (p[k] == null ? null : p[k]) === (C[k] == null ? null : C[k])));
    if (same) return `совпадает с ${same[1].n}`;
    let best = null;
    Object.values(TF.PRESETS).forEach(p => { const d = Math.abs(Math.log(TF.params(p).total / P.total)); if (!best || d < best.d) best = { d, p }; });
    return `по числу параметров ближе всего к ${best.p.n} (${A.big(TF.params(best.p).total)})`;
  };

  const update = () => {
    for (const k in ctl) ctl[k].set(ctl[k].obj[k]);
    psel.value = preset;
    dhInp.disabled = C.dh == null;
    nposBox.hidden = C.pos !== 'learned';
    kBox.hidden = shBox.hidden = C.E <= 1;
    swaBox.hidden = !(C.W > 0);
    loraBox.hidden = Rn.mode !== 'lora'; recBox.hidden = Rn.mode === 'inf';
    A.$('#bt-kvFmt').closest('.ctrl').hidden = Rn.mode !== 'inf';
    A.$('#bt-wFmt').closest('.ctrl').hidden = Rn.mode === 'full';

    const list = TF.checks(C, Rn), blocked = list.some(c => c.lvl === 'bad');
    const box = A.clear(A.$('#bt-checks'));
    if (!list.length) box.append(A.el('p', { class: 'bd-ok', text: '✓ Параметры совместимы, замечаний нет.' }));
    list.forEach(c => box.append(A.el('div', { class: 'bd-check ' + c.lvl }, A.el('span', { class: 'pill ' + c.lvl, text: LV[c.lvl] }), A.el('p', { text: c.text }),
      c.fix ? A.el('button', { class: 'btn sm', type: 'button', text: 'Исправить: ' + c.fixT, onclick: () => {
        const f = Object.assign({}, c.fix), fr = f._run || {}; delete f._run;
        Object.assign(C, f); Object.assign(Rn, fr); if (Object.keys(f).length) preset = 'custom'; update();
      } }) : null)));

    const st = A.clear(A.$('#bt-stats'));
    ['#bt-mem', '#bt-parts', '#bt-formulas'].forEach(q => { A.$(q).closest('.bd-anchor').hidden = blocked; });
    A.$('#bt-export').hidden = blocked;
    if (blocked) {
      A.$('#bt-verdict').innerHTML = '<span class="pill bad">Исправьте ошибку в параметрах</span>';
      A.$('#bt-near').textContent = ''; A.$('#bt-delta').textContent = '';
      A.clear(A.$('#bt-mem')); A.clear(A.$('#bt-parts')); A.clear(A.$('#bt-mem-leg')); A.clear(A.$('#bt-parts-leg'));
      A.$('#bt-formulas').textContent = '—'; A.$('#bt-json').textContent = ''; prev = null;
      return;
    }
    const r = TF.calc(C, Rn), P = r.P, d = r.d, moe = P.E > 1;
    A.$('#bt-verdict').innerHTML = `<span class="pill ${r.verdict}">${A.esc(r.vtxt)}</span>`;
    A.$('#bt-near').textContent = nearest(P);
    st.append(stat('Параметров', A.big(P.total), moe ? 'активных ' + A.big(P.active) : 'без эмбеддингов ' + A.big(P.nonEmb)),
      stat('Нужно памяти', A.gb(r.total)), stat('Доступно', A.gb(r.cap), d.n));
    if (Rn.mode === 'inf') {
      st.append(stat(Rn.B > 1 ? `Генерация, всего на ${Rn.B}` : 'Генерация', tpsTxt(r.tps), r.bottleneck || ''),
        stat(`Prefill ${A.int(Rn.T)} ток.${Rn.B > 1 ? ' × ' + Rn.B : ''}`, Number.isFinite(r.ttft) ? A.dur(r.ttft) : '—'),
        stat('KV-cache на токен', A.fmt(r.kvPerToken / 1024, 1) + ' КБ'));
    } else {
      st.append(stat('Скорость обучения', Number.isFinite(r.tps) ? A.big(r.tps) + ' ток/с' : '—'), stat('Шаг', A.dur(r.step)),
        Rn.mode === 'lora' ? stat(`Обучаемых (r = ${Rn.loraR})`, A.big(r.loraP), A.fmt(r.loraP / P.total * 100, 2) + '% модели') : stat('1 млрд токенов', Number.isFinite(r.tps) ? A.dur(1e9 / r.tps) : '—'));
    }
    st.append(stat('FLOP на токен', A.sci(r.flopsPerToken), `при T = ${A.int(Rn.T)}`),
      stat('Предобучение', A.big(r.train.gpuH) + ' GPU-ч', `${A.dur(r.train.days * 86400)} на ${A.int(Rn.gpus)} × ${d.n.replace(/^8 × /, '')}`));

    // что изменилось
    if (prev) {
      const dv = (a, b, f) => { const x = a - b; return (x > 0 ? '+' : x < 0 ? '−' : '±') + f(Math.abs(x)); };
      const parts = [];
      if (P.total !== prev.P) parts.push('параметров ' + dv(P.total, prev.P, A.big));
      if (Math.abs(r.total - prev.mem) > 1) parts.push('памяти ' + dv(r.total, prev.mem, v => A.gb(v)));
      if (Number.isFinite(r.tps) && Number.isFinite(prev.tps) && Math.abs(r.tps / prev.tps - 1) > 1e-6) parts.push('скорости ' + (r.tps > prev.tps ? '+' : '−') + A.fmt(Math.abs(r.tps / prev.tps - 1) * 100, 1) + '%');
      A.$('#bt-delta').textContent = parts.length ? 'Что изменилось: ' + parts.join(', ') + '.' : '';
    }
    prev = { P: P.total, mem: r.total, tps: r.tps };

    // стек памяти
    const W = 1200, max = Math.max(r.total, r.cap) * 1.04;
    bar(A.$('#bt-mem'), SEG.map(([k, n, c]) => [r.m[k], `${n}: ${A.gb(r.m[k])}`, c]), W, max, r.cap / max * W, `${d.n}: ${A.gb(r.cap, 0)} доступно`);
    const ml = A.clear(A.$('#bt-mem-leg'));
    SEG.forEach(([k, n, c]) => { if (r.m[k]) ml.append(A.el('span', { style: `--c:var(--${c})` }, A.el('i'), `${n} ${A.gb(r.m[k])}`)); });
    // разбивка параметров
    const pv = { emb: P.emb, attn: C.L * P.attn, mlp: C.L * P.experts, router: C.L * P.router, norms: C.L * P.norms + P.normP, head: P.head, pos: P.pos };
    bar(A.$('#bt-parts'), PARTS.map(([k, n, c]) => [pv[k], `${n}: ${A.big(pv[k])} (${A.fmt(pv[k] / P.total * 100, 1)}%)`, c]), W, P.total, null);
    const pl = A.clear(A.$('#bt-parts-leg'));
    PARTS.forEach(([k, n, c]) => { if (pv[k]) pl.append(A.el('span', { style: `--c:var(--${c})` }, A.el('i'), `${n} ${pv[k] / P.total < 1e-4 ? '< 0,01' : A.fmt(pv[k] / P.total * 100, pv[k] / P.total < 0.01 ? 2 : 1)}%`)); });

    // формулы
    const b = Rn.mode === 'full' ? 2 : TF.WFMT[Rn.wFmt].bits / 8, dh = P.dh, F = [];
    F.push(`d_head = ${A.fmt(dh, 2)}; attention: 2·D·h·d_head + 2·D·n_kv·d_head${P.attnB ? ' + смещения' : ''} = ${A.big(P.attn)}; ${moe ? `эксперты: ${P.E + P.S} × ${C.mlp === 'gelu' ? 2 : 3}·D·d_ff` : `MLP: ${C.mlp === 'gelu' ? 2 : 3}·D·d_ff`} = ${A.big(P.experts)}${moe ? `; роутер D·E = ${A.big(P.router)}` : ''}; нормы ${A.int(P.norms)} → слой = <b>${A.big(P.layer)}</b>`);
    F.push(`P = L·слой + |V|·D·${C.tied ? '1' : '2'}${P.pos ? ' + n_pos·D' : ''} + норма = ${C.L}·${A.big(P.layer)} + … = <b>${A.int(P.total)}</b>${moe ? `; активных: <b>${A.int(P.active)}</b>` : ''}`);
    if (Rn.mode === 'inf') {
      F.push(`Веса = P × ${A.fmt(b, 4)} байт = <b>${A.gb(r.m.w)}</b>; KV = 2 × n_kv·d_head × ${A.fmt(TF.KVFMT[Rn.kvFmt].bits / 8, 4)} Б × токено-слоёв ${A.int(TF.kvTok(C, Rn.T))} × B ${Rn.B} = <b>${A.gb(r.m.kv)}</b>${C.W ? ` (окно ${A.int(C.W)})` : ''}`);
      if (Number.isFinite(r.tps)) {
        // объёмы в формулах скорости — в 10⁹ байт, как и ГБ/с: так строку можно пересчитать вручную
        const g9 = v => A.fmt(v / 1e9, 2), pc = f => A.fmt(f * 100, 0) + '%', off = r.frac < 1;
        const tV = (r.frac * r.readW + r.kvRead) / (d.bw * 1e9 * 0.7);
        const ram = off ? ` + ${pc(1 - r.frac)} × ${g9(r.readW)} ÷ (0,7 × ${A.int(d.hbw)} ГБ/с ОЗУ) = ${A.dur((1 - r.frac) * r.readW / (d.hbw * 1e9 * 0.7))}` : '';
        F.push(`Decode: память = (${off ? pc(r.frac) + ' × ' : ''}${g9(r.readW)} весов${moe ? ' задействованных экспертов' : ''} без входной таблицы + ${g9(r.kvRead)} KV в среднем) ÷ (0,7 × ${A.int(d.bw)} ГБ/с${off ? ' VRAM' : ''}) = ${A.dur(tV)}${ram}; вычисления = 2·P${moe ? '_акт' : ''}·B ÷ (60% от ${A.fmt(d.tf, 0)} TFLOPS) = ${A.dur(r.compT)}. Скорость = B ÷ max(память, вычисления) → <b>${tpsTxt(r.tps)}</b> <span class="muted">(объёмы — в 10⁹ байт)</span>`);
        const nCh = Math.ceil(Rn.T * Rn.B / 512);
        const pcie = off ? ` + подкачка выгруженных весов по PCIe: ${nCh} порций по 512 токенов × ${g9(r.offl)} ÷ (0,8 × 32 ГБ/с) = ${A.dur(nCh * r.offl / (32e9 * 0.8))}` : '';
        F.push(`Prefill = (2·P${moe ? '_акт' : ''}·T + FLOP внимания ${A.sci(TF.attnFlops(C, Rn.T))})·B = ${A.sci(r.prefillFlops)} FLOP ÷ (50% от ${A.fmt(d.tf, 0)} TFLOPS) = ${A.dur(r.prefillFlops / (d.tf * 1e12 * 0.5))}${pcie} → <b>${A.dur(r.ttft)}</b>`);
      }
    } else {
      F.push(Rn.mode === 'full' ? `AdamW: 2 + 2 + 12 = 16 байт × P = <b>${A.gb(16 * P.total)}</b>; активации ${Rn.recompute === 'full' ? '2·B·T·D·L + 34·B·T·D' : '34·B·T·D·L'} + логиты B·T·|V|·4 = <b>${A.gb(r.m.act)}</b>`
        : `База: P × ${A.fmt(b, 4)} Б = ${A.gb(r.m.w)}; LoRA r = ${Rn.loraR}: ${A.big(r.loraP)} × 16 Б = ${A.gb(r.m.opt)}; активации = <b>${A.gb(r.m.act)}</b>`);
      F.push(`Шаг = (${Rn.mode === 'full' ? 6 : 4}·P${moe ? '_акт' : ''}·T + 3 × FLOP внимания)·B ÷ (40% от ${A.fmt(d.tf, 0)} TFLOPS) = <b>${A.dur(r.step)}</b>`);
    }
    F.push(`Предобучение: C = 6·N·D = 6 × ${A.big(r.train.N)} × ${A.big(r.train.tokens)} ток. = ${A.sci(r.train.C)} FLOP ÷ (${Rn.mfu}% от ${A.fmt(r.train.perGpu, 0)} TFLOPS на GPU) = <b>${A.big(r.train.gpuH)} GPU-ч</b>`);
    A.$('#bt-formulas').innerHTML = F.join('<br>');

    // config.json
    const ex = TF.toHF(C);
    A.$('#bt-json').textContent = JSON.stringify(ex.config, null, 2);
    A.$('#bt-export-note').textContent = ex.exact ? `Поля совпадают с форматом ${ex.config.architectures[0]} библиотеки transformers.` : `Точного аналога в transformers нет (${[C.shared ? 'общие эксперты' : '', C.swaEvery === 2 && C.W ? 'окно через слой' : '', C.norm === 'ln' && C.pos === 'rope' ? 'LayerNorm с RoPE' : '', C.mlp === 'gelu' && C.pos === 'rope' ? 'GELU с RoPE' : '', C.bias === 'all' && C.pos === 'rope' ? 'смещения в MLP' : ''].filter(Boolean).join(', ') || 'сочетание настроек'}); поля даны по образцу ${ex.config.architectures[0]}.`;
  };
  A.$('#bt-copy').addEventListener('click', async () => {
    const txt = A.$('#bt-json').textContent, st = A.$('#bt-copy-st');
    try { await navigator.clipboard.writeText(txt); st.textContent = 'Скопировано.'; }
    catch (e) { const r = document.createRange(); r.selectNodeContents(A.$('#bt-json')); const s = getSelection(); s.removeAllRanges(); s.addRange(r); st.textContent = 'Текст выделен — нажмите Ctrl+C.'; }
  });
  update();
});
