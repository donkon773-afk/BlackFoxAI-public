/* Тесты расчётов раздела 19 «Конструктор». Запуск: node tests/builder.test.js
   Движок берётся из того же файла neural/js/builder.js, что и на странице (DOM-часть в Node не выполняется). */
'use strict';
const fs = require('fs'), path = require('path'), vm = require('vm');

const ctx = { Atlas: { mod() {} }, console };
vm.createContext(ctx);
// как на странице: сначала hardware.js (список устройств раздела 13), потом builder.js
for (const f of ['hardware.js', 'builder.js']) vm.runInContext(fs.readFileSync(path.join(__dirname, '..', 'neural', 'js', f), 'utf8'), ctx, { filename: f });
const M = ctx.Atlas.mlp, TF = ctx.Atlas.tf, DEV = ctx.Atlas.DEVICES;

let pass = 0, fail = 0;
const ok = (cond, name, extra) => {
  if (cond) { pass++; console.log('  ✓ ' + name + (extra ? ' — ' + extra : '')); }
  else { fail++; console.log('  ✗ ' + name + (extra ? ' — ' + extra : '')); }
};
const near = (a, b, tol) => Math.abs(a - b) <= tol * Math.max(1, Math.abs(a), Math.abs(b));
const sci = x => x.toExponential(1);

/* ---------------- MLP: производные активаций ---------------- */
console.log('\nMLP · производные активаций (центральные разности, h = 1e-6)');
for (const [k, act] of Object.entries(M.ACTS)) {
  let worst = 0;
  for (let z = -4; z <= 4; z += 0.137) {
    if (Math.abs(z) < 1e-3) continue; // излом ReLU в нуле
    const num = (act.f(z + 1e-6) - act.f(z - 1e-6)) / 2e-6, ana = act.df(z, act.f(z));
    worst = Math.max(worst, Math.abs(num - ana));
  }
  ok(worst < 1e-8, act.t, 'макс. |Δ| = ' + sci(worst));
}

/* ---------------- MLP: проверка градиентов backprop ---------------- */
console.log('\nMLP · backprop против центральных разностей (все параметры сети)');
const data2 = M.makeData('circle', { n: 24, noise: 0.05, seed: 3 }).train;
const data3 = M.makeData('blobs3', { n: 24, noise: 0.05, seed: 3 }).train;
const allFeats = Object.keys(M.FEATURES);
for (const out of ['sigmoid', 'softmax']) {
  for (const act of Object.keys(M.ACTS)) {
    for (const extra of [{}, { l2: 0.01 }, { dropout: 0.3 }]) {
      const k = out === 'sigmoid' ? 2 : 3;
      const net = M.create({ feats: allFeats, hidden: [5, 4], act, out, k, init: 'glorot', seed: 5, ...extra });
      // немного обучаем, чтобы веса ушли от начальных
      const set = k === 2 ? data2 : data3;
      for (let i = 0; i < 5; i++) M.step(net, set);
      const g = M.gradCheck(net, set);
      const kink = act === 'relu' || act === 'leaky';
      // у ReLU есть излом: если z попадает в ±h от нуля, разность считает «среднюю» производную — допускаем единичные выбросы
      const good = kink ? g.median < 1e-7 && g.bad / g.n < 0.02 : g.bad === 0;
      ok(good, `${out.padEnd(7)} · ${M.ACTS[act].t.padEnd(12)} ${extra.l2 ? '+ L2     ' : extra.dropout ? '+ dropout' : '         '}`,
        `${g.n} парам., не сошлось ${g.bad}, медиана отн. ошибки ${sci(g.median)}, худший |Δ| ${sci(g.worst.diff)}`);
    }
  }
}
{
  const net = M.create({ feats: ['x', 'y'], hidden: [], act: 'tanh', out: 'sigmoid', seed: 2 });
  const g = M.gradCheck(net, data2);
  ok(g.bad === 0 && g.max < 1e-6 && g.n === 3, 'без скрытых слоёв (логистическая регрессия)', `${g.n} парам., макс ${sci(g.max)}`);
}
{
  // контроль самого теста: намеренно испорченная производная tanh должна ловиться
  const orig = M.ACTS.tanh.df;
  M.ACTS.tanh.df = (z, h) => 1 - 0.98 * h * h;
  const net = M.create({ feats: allFeats, hidden: [5, 4], act: 'tanh', out: 'sigmoid', seed: 5 });
  const g = M.gradCheck(net, data2);
  M.ACTS.tanh.df = orig;
  ok(g.bad > g.n / 3, 'контроль: ошибка 2% в производной tanh обнаруживается', `не сошлось ${g.bad} из ${g.n}`);
}

/* ---------------- MLP: оптимизаторы шаг в шаг ---------------- */
console.log('\nMLP · формулы оптимизаторов (атлас, раздел 04) на одном параметре');
{
  const mk = (opt, extra) => {
    const net = M.create({ feats: ['x'], hidden: [], out: 'sigmoid', init: 'zeros', opt, lr: 0.1, ...extra });
    net.W[0][0] = 0.5; return net;
  };
  const g1 = [new Float64Array([0.2])], g2 = [new Float64Array([-0.1])], zb = [new Float64Array([0])];
  let n = mk('sgd'); M.applyGrads(n, g1, zb); ok(near(n.W[0][0], 0.5 - 0.1 * 0.2, 1e-15), 'SGD: θ ← θ − η·g');
  n = mk('momentum'); M.applyGrads(n, g1, zb); M.applyGrads(n, g2, zb);
  { const v1 = 0.2, v2 = 0.9 * v1 - 0.1; ok(near(n.W[0][0], 0.5 - 0.1 * v1 - 0.1 * v2, 1e-15), 'Momentum: v ← β·v + g; θ ← θ − η·v (β = 0,9)'); }
  const adam = (theta, gs, lam) => {
    let m = 0, v = 0;
    gs.forEach((g, i) => {
      const t = i + 1; m = 0.9 * m + 0.1 * g; v = 0.999 * v + 0.001 * g * g;
      theta -= 0.1 * ((m / (1 - 0.9 ** t)) / (Math.sqrt(v / (1 - 0.999 ** t)) + 1e-8) + lam * theta);
    });
    return theta;
  };
  n = mk('adam'); M.applyGrads(n, g1, zb); M.applyGrads(n, g2, zb);
  ok(near(n.W[0][0], adam(0.5, [0.2, -0.1], 0), 1e-14), 'Adam с поправкой смещения m̂, v̂');
  n = mk('adamw', { l2: 0.05 }); M.applyGrads(n, g1, zb); M.applyGrads(n, g2, zb);
  ok(near(n.W[0][0], adam(0.5, [0.2, -0.1], 0.05), 1e-14), 'AdamW: развязанный weight decay η·λ·θ');
  n = mk('adamw', { l2: 0.05 }); n.b[0][0] = 0.5; M.applyGrads(n, [new Float64Array([0])], [new Float64Array([0])]);
  ok(n.b[0][0] === 0.5, 'AdamW не уменьшает смещения (decay только для весов)');
  n = mk('sgd', { clip: 1 }); const st = M.applyGrads(n, [new Float64Array([3])], [new Float64Array([4])]);
  ok(near(st.norm, 5, 1e-15) && st.clipped && near(n.W[0][0], 0.5 - 0.1 * 3 / 5, 1e-15) && near(n.b[0][0], -0.1 * 4 / 5, 1e-15), 'Gradient clipping: g ← g·min(1, c/‖g‖), норма по всем параметрам');
  n = mk('sgd', { l2: 0.1 });
  const lg = M.lossGrad(n, [[0.3, 0, 1]], null);
  const lgn = M.lossGrad(mk('sgd'), [[0.3, 0, 1]], null);
  ok(near(lg.gW[0][0] - lgn.gW[0][0], 0.1 * 0.5, 1e-15) && near(lg.loss - lgn.loss, 0.5 * 0.1 * 0.25, 1e-15), 'L2: +λ/2·ΣW² к потерям, +λ·W к градиенту');
}

/* ---------------- MLP: расписание η ---------------- */
console.log('\nMLP · warmup + косинус (формула раздела 12)');
{
  const c = { lr: 0.1, sched: 'cosine', warmup: 100, tEnd: 1100 };
  ok(near(M.lrAt(c, 50), 0.05, 1e-15) && near(M.lrAt(c, 100), 0.1, 1e-15) && near(M.lrAt(c, 600), 0.055, 1e-14) && near(M.lrAt(c, 1100), 0.01, 1e-15) && near(M.lrAt(c, 5000), 0.01, 1e-15),
    'η(50) = 0,05; η(100) = 0,1; η(600) = 0,055; η(1100) = η(5000) = 0,01');
  ok(M.lrAt({ lr: 0.1, sched: 'const' }, 777) === 0.1, 'постоянная η');
}

/* ---------------- MLP: данные ---------------- */
console.log('\nMLP · генераторы данных');
for (const [k, D] of Object.entries(M.DATA)) {
  const d = M.makeData(k, { n: 300, noise: 0, testFrac: 0.2, seed: 9 });
  const all = d.train.concat(d.test), cnt = Array(D.k).fill(0);
  all.forEach(p => cnt[p[2]]++);
  const inside = all.every(p => Math.abs(p[0]) <= 1.6 && Math.abs(p[1]) <= 1.6);
  ok(d.test.length === 60 && d.train.length === 240 && cnt.every(c => c === 300 / D.k) && inside, D.n, `классы ${cnt.join('/')}, обучение ${d.train.length}, отложено ${d.test.length}`);
}
{
  const d = M.makeData('xor', { n: 200, seed: 4 }).train;
  ok(d.every(p => (p[0] * p[1] > 0) === (p[2] === 1)), 'XOR без шума: класс = знак x·y');
  const c = M.makeData('checker', { n: 200, seed: 4 }).train;
  ok(c.every(p => (Math.floor((p[0] + 1) * 2) + Math.floor((p[1] + 1) * 2)) % 2 === p[2]), 'шахматка без шума: класс = чётность клетки');
  const a = JSON.stringify(M.makeData('spiral', { n: 50, noise: 0.1, seed: 7 })), b = JSON.stringify(M.makeData('spiral', { n: 50, noise: 0.1, seed: 7 }));
  ok(a === b, 'один сид — одни и те же точки');
}

/* ---------------- MLP: обучение ---------------- */
console.log('\nMLP · сеть действительно учится');
const trainFor = (kind, cfg, steps, dopt) => {
  const d = M.makeData(kind, Object.assign({ n: 200, noise: 0.03, testFrac: 0.25, seed: 1 }, dopt));
  const k = M.DATA[kind].k;
  const net = M.create(Object.assign({ k, out: k === 2 ? 'sigmoid' : 'softmax' }, cfg));
  for (let i = 0; i < steps; i++) M.step(net, d.train);
  return { net, tr: M.evaluate(net, d.train), te: M.evaluate(net, d.test) };
};
{
  let r = trainFor('circle', { hidden: [6, 6], act: 'tanh', opt: 'adam', lr: 0.03 }, 400);
  ok(r.tr.acc >= 0.97 && r.te.acc >= 0.95, 'Круг · 2×6 tanh · Adam', `обучение ${(r.tr.acc * 100).toFixed(0)}%, отложено ${(r.te.acc * 100).toFixed(0)}%`);
  r = trainFor('circle', { feats: ['x', 'y'], hidden: [], opt: 'adam', lr: 0.05 }, 400);
  const lin = r.tr.acc;
  r = trainFor('circle', { feats: ['x', 'y', 'x2', 'y2'], hidden: [], opt: 'adam', lr: 0.05 }, 400);
  ok(lin < 0.8 && r.tr.acc >= 0.97, 'Круг без скрытых слоёв: не решается на x, y; решается с x², y²', `${(lin * 100).toFixed(0)}% → ${(r.tr.acc * 100).toFixed(0)}%`);
  r = trainFor('spiral', { hidden: [12, 12, 12], act: 'tanh', opt: 'adam', lr: 0.02 }, 1500);
  ok(r.tr.acc >= 0.95, 'Спираль · 3×12 tanh · Adam', `обучение ${(r.tr.acc * 100).toFixed(0)}%`);
  r = trainFor('spiral3', { hidden: [16, 16], act: 'relu', init: 'he', opt: 'adam', lr: 0.01 }, 1500);
  ok(r.tr.acc >= 0.9, 'Спираль 3 класса · softmax · 2×16 ReLU', `обучение ${(r.tr.acc * 100).toFixed(0)}%`);
  r = trainFor('xor', { hidden: [4], act: 'tanh', opt: 'sgd', lr: 0.5, batch: 16 }, 1500);
  ok(r.tr.acc >= 0.95, 'XOR · 1×4 tanh · SGD, батч 16', `обучение ${(r.tr.acc * 100).toFixed(0)}%, эпох ${r.net.epoch.toFixed(0)}`);
  r = trainFor('moons', { hidden: [8, 8], act: 'gelu', opt: 'adamw', lr: 0.02, l2: 0.01, dropout: 0.1, sched: 'cosine', warmup: 50, tEnd: 800, clip: 1 }, 800);
  ok(r.tr.acc >= 0.97, 'Полумесяцы · GELU · AdamW + dropout + косинус + clipping', `обучение ${(r.tr.acc * 100).toFixed(0)}%`);
}

/* ---------------- MLP: поведение, которое показывает стенд ---------------- */
console.log('\nMLP · эффекты, которые демонстрирует стенд');
{
  const a = trainFor('circle', { hidden: [6, 6], seed: 4, dropout: 0.2 }, 60), b = trainFor('circle', { hidden: [6, 6], seed: 4, dropout: 0.2 }, 60);
  ok(a.tr.loss === b.tr.loss && a.net.W[1][7] === b.net.W[1][7], 'детерминизм: тот же сид — побитово те же веса');
  const z = trainFor('circle', { hidden: [5], act: 'tanh', init: 'zeros', opt: 'adam', lr: 0.03 }, 200);
  // нулевые веса: tanh(0) = 0 и градиенты по W первого слоя нулевые — сеть застревает
  const W0 = z.net.W[0], allZero = Array.from(W0).every(x => x === 0);
  ok(allZero && z.tr.acc < 0.8, 'нулевая инициализация + tanh: веса первого слоя не сдвигаются', `точность ${(z.tr.acc * 100).toFixed(0)}%`);
  const s = trainFor('circle', { hidden: [5], act: 'sigmoid', init: 'zeros', opt: 'adam', lr: 0.03 }, 200);
  const rows = [0, 1, 2, 3, 4].map(j => Array.from(s.net.W[0].slice(j * 2, j * 2 + 2)).map(x => x.toFixed(12)).join());
  ok(new Set(rows).size === 1 && Math.abs(s.net.W[0][0]) > 0, 'нулевая инициализация + сигмоида: все нейроны слоя одинаковы (симметрия)');
  const d = trainFor('circle', { hidden: [8, 8, 8], act: 'relu', init: 'he', opt: 'sgd', lr: 3 }, 200);
  ok(d.net.diverged || d.tr.dead > 0.3, 'ReLU и слишком большая η: расходится или «умирают» нейроны', d.net.diverged ? 'расхождение' : `мёртвых ${(d.tr.dead * 100).toFixed(0)}%`);
  const x = trainFor('circle', { hidden: [8], act: 'tanh', init: 'big', opt: 'sgd', lr: 200 }, 50);
  ok(x.net.diverged || !Number.isFinite(x.tr.loss) || x.tr.loss > 1, 'SGD с η = 200 не сходится', x.net.diverged ? 'помечено: diverged' : `loss ${x.tr.loss.toFixed(2)}`);
  ok(M.paramCount([2, 6, 6, 1]) === 2 * 6 + 6 + 6 * 6 + 6 + 6 + 1, 'число параметров: Σ(n_in·n_out + n_out)');
}

/* ---------------- MLP: правила совместимости ---------------- */
console.log('\nMLP · проверка совместимости настроек');
{
  const S0 = M.STATE, ids = S => M.checks(Object.assign({}, S0, S)).map(c => c.id);
  ok(ids({}).length === 0, 'настройки по умолчанию — без замечаний');
  const cases = [
    ['nofeat', { feats: [] }], ['sigm3', { data: 'spiral3', out: 'sigmoid' }], ['zeros', { init: 'zeros' }], ['zeros', { init: 'zeros', act: 'sigmoid' }],
    ['deepSigm', { act: 'sigmoid', hidden: [4, 4, 4] }], ['reluInit', { act: 'relu', init: 'glorot', hidden: [8, 8, 8] }], ['bigInit', { init: 'big' }],
    ['lrHigh', { opt: 'sgd', lr: 5 }], ['lrHigh', { opt: 'adam', lr: 0.3 }], ['lrHigh', { opt: 'momentum', lr: 0.5 }], ['lrLow', { opt: 'sgd', lr: 0.001 }],
    ['linear', { hidden: [] }], ['linear', { data: 'xor', hidden: [] }], ['linear', { data: 'spiral', hidden: [] }],
    ['dropNoHidden', { dropout: 0.2, hidden: [] }], ['dropNarrow', { dropout: 0.5, hidden: [3] }], ['l2Adam', { l2: 0.01 }], ['wdWeak', { opt: 'adamw', l2: 0.001, lr: 0.01 }],
    ['softmax2', { out: 'softmax' }], ['noTest', { test: 0 }], ['overparam', { n: 50, hidden: [16, 16] }]
  ];
  cases.forEach(([id, s]) => ok(ids(s).includes(id), `срабатывает «${id}»`, JSON.stringify(s)));
  ok(!ids({ hidden: [], feats: ['x', 'y', 'x2', 'y2'] }).includes('linear') && !ids({ data: 'gauss', hidden: [] }).includes('linear') && !ids({ data: 'xor', hidden: [], feats: ['xy'] }).includes('linear'),
    'нет ложного «linear»: круг с x², y²; облака; XOR с x·y');
  ok(!ids({ init: 'zeros', hidden: [] }).includes('zeros'), 'нулевые веса без скрытых слоёв допустимы (задача выпуклая)');
  // «Исправить» действительно снимает замечание
  let fixedAll = true, tried = 0;
  cases.forEach(([id, s]) => {
    const S = Object.assign({}, S0, s), c = M.checks(S).find(x => x.id === id);
    if (!c || !c.fix) return;
    tried++;
    if (M.checks(Object.assign({}, S, c.fix)).some(x => x.id === id)) { fixedAll = false; console.log('    не снялось:', id); }
  });
  ok(fixedAll, `кнопка «Исправить» снимает своё замечание (${tried} правил с исправлением)`);
  ok(M.checks(Object.assign({}, S0, { dropout: 0.5, hidden: [3] })).find(c => c.id === 'dropNarrow').text.includes('12,5%'), 'текст dropNarrow: 0,5³ = 12,5%');
}

/* ---------------- MLP: сценарии — проверяем обещания текстов ---------------- */
console.log('\nMLP · сценарии «что попробовать»: утверждения текстов');
{
  const sc = id => Object.assign({}, M.STATE, M.SCENARIOS.find(s => s.id === id).s);
  const go = (S, steps, every) => { const R = M.session(S); for (let i = 0; i < steps; i += every) { R.train(every); R.record(); } return R; };
  const last = R => R.hist[R.hist.length - 1];
  let R = go(sc('linear'), 600, 50);
  const lin = last(R).trA;
  R = go(Object.assign(sc('linear'), { feats: ['x', 'y', 'x2', 'y2'] }), 600, 50);
  ok(lin > 0.5 && lin < 0.6 && last(R).trA >= 0.98, 'linear: ≈54% → ≈99% с x², y²', `${(lin * 100).toFixed(0)}% → ${(last(R).trA * 100).toFixed(1)}%`);
  R = go(sc('spiral'), 1500, 50);
  const hit = R.hist.find(p => p.trA >= 0.95);
  ok(hit && hit.s <= 700 && last(R).trA >= 0.99, 'spiral: ≥95% за несколько сотен шагов', `95% на шаге ${hit ? hit.s : '—'}, в конце ${(last(R).trA * 100).toFixed(0)}%`);
  R = go(sc('vanish'), 1500, 50);
  ok(last(R).trA < 0.6 && Math.abs(last(R).trL - Math.LN2) < 0.01 && R.gnRatio.min < 1e-4 && R.diag().some(x => x.id === 'vanish'),
    'vanish: застревает на ln 2, градиент первого слоя слабее в ≥10⁴ раз, диагностика видит', `loss ${last(R).trL.toFixed(3)}, отношение ${R.gnRatio.min.toExponential(1)}`);
  for (const [n, fx] of [['tanh', { act: 'tanh' }], ['Adam', { opt: 'adam', lr: 0.01 }], ['ReLU + He', { act: 'relu', init: 'he' }]]) {
    const r = go(Object.assign(sc('vanish'), fx), 1500, 50);
    ok(last(r).trA >= 0.99, 'vanish: лекарство «' + n + '» даёт 100%', `${(last(r).trA * 100).toFixed(0)}%`);
  }
  for (const seed of [2, 3]) {
    const r = go(Object.assign(sc('vanish'), { dseed: seed, wseed: seed }), 600, 50);
    ok(r.gnRatio.min < 1e-4 && last(r).trA < 0.6, `vanish устойчив к сиду ${seed}`, `отношение ${r.gnRatio.min.toExponential(1)}`);
  }
  R = go(sc('dead'), 300, 50);
  ok(R.dead >= 0.5 && R.diag().some(x => x.id === 'dead'), 'dead: половина и больше нейронов мертвы, диагностика видит', `мёртвых ${(R.dead * 100).toFixed(0)}%`);
  const small = go(Object.assign(sc('dead'), { lr: 0.3 }), 300, 50);
  ok(last(small).trA >= 0.99, 'dead: при η = 0,3 сеть учится до 100%', `мёртвых ${(small.dead * 100).toFixed(0)}%`);
  const lk3 = go(Object.assign(sc('dead'), { act: 'leaky' }), 300, 50), lk2k = go(Object.assign(sc('dead'), { act: 'leaky' }), 2000, 50);
  ok(last(lk3).trA < 0.7 && last(lk2k).trA >= 0.99, 'dead: Leaky ReLU при η = 3 доучивается лишь за пару тысяч шагов', `300 шагов ${(last(lk3).trA * 100).toFixed(0)}%, 2000 шагов ${(last(lk2k).trA * 100).toFixed(0)}%`);
  const live = M.session(sc('dead')); live.train(300); live.record(); const d0 = live.dead; live.set('lr', 0.3); live.train(500); live.record();
  ok(live.dead >= d0 - 0.05, 'dead: уменьшение η на ходу мёртвых не оживляет', `${(d0 * 100).toFixed(0)}% → ${(live.dead * 100).toFixed(0)}%`);
  for (const s of [2, 3, 4]) { const r = go(Object.assign(sc('dead'), { dseed: s, wseed: s }), 300, 50); ok(r.dead >= 0.5, `dead устойчив к сиду ${s}`, `мёртвых ${(r.dead * 100).toFixed(0)}%`); }
  R = go(sc('bigstep'), 300, 10);
  const mx = Math.max(...R.hist.map(p => p.trL)), accs = R.hist.map(p => p.trA);
  ok(mx > 10 * 0.69 && Math.max(...accs) < 0.65, 'bigstep: loss в десятки раз выше 0,69, точность около 50%', `макс. loss ${mx.toFixed(1)}, точность ≤ ${(Math.max(...accs) * 100).toFixed(0)}%`);
  const bs = go(sc('bigstep'), 40, 10), bv = bs.diag().find(x => x.id === 'vanish');
  ok(bv && bv.text.includes('насыщение') && bv.fix.lr === 0.3 && bv.fix._restart, 'bigstep: затухание объяснено насыщением tanh, исправление — η = 0,3 заново');
  const vv = go(sc('vanish'), 300, 50).diag().find(x => x.id === 'vanish');
  ok(vv && !vv.text.includes('насыщение') && vv.fix.opt === 'adam', 'vanish: при нормальной η диагноз — затухание от сигмоиды, совет — Adam');
  R = go(sc('overfit'), 4000, 50);
  const P = M.paramCount(R.net.sizes), trN = R.d.train.length;
  const minTe = Math.min(...R.hist.map(p => p.teL));
  ok(P === 609 && trN === 40, 'overfit: 609 параметров, 40 обучающих точек');
  ok(last(R).trA === 1 && last(R).teL > 3 * minTe && R.diag().some(x => x.id === 'overfit'), 'overfit: 100% на обучении, loss на отложенных растёт в разы, диагностика видит',
    `min ${minTe.toFixed(2)} → ${last(R).teL.toFixed(2)}`);
  const rg = go(Object.assign(sc('overfit'), { l2: 0.01 }), 4000, 50);
  ok(last(rg).teL < 0.8 && Math.abs(last(rg).teA - last(R).teA) <= 0.1, 'overfit: с L2 0,01 loss на отложенных ≈0,6, точность почти та же',
    `loss ${last(rg).teL.toFixed(2)}, точность ${(last(R).teA * 100).toFixed(0)}% → ${(last(rg).teA * 100).toFixed(0)}%`);
  R = go(sc('zeros'), 500, 50);
  const W = R.net.W, moved = W.slice(0, -1).some(w => Array.from(w).some(x => x !== 0)) || Array.from(W[W.length - 1]).some(x => x !== 0);
  ok(!moved && last(R).trA < 0.6, 'zeros: все веса остались нулевыми, предсказание одно', `точность ${(last(R).trA * 100).toFixed(0)}%`);
  R = go(M.STATE, 800, 50);
  ok(R.diag().length === 0 && last(R).trA >= 0.99 && last(R).teA >= 0.97, 'по умолчанию: учится без диагностических замечаний', `${(last(R).trA * 100).toFixed(0)}% / ${(last(R).teA * 100).toFixed(0)}%`);
  const dv = M.diagnose({ S: M.STATE, hist: [], diverged: true, steps: 5 });
  ok(dv.length === 1 && dv[0].id === 'diverged' && dv[0].fix.clip === 1, 'расхождение (NaN) даёт ошибку с исправлением');
}

/* ================= Transformer: число параметров ================= */
console.log('\nTransformer · число параметров против safetensors на Hugging Face');
for (const [k, c] of Object.entries(TF.PRESETS)) {
  const P = TF.params(c);
  ok(P.total === c.ref, c.n, `${P.total.toLocaleString('ru-RU')}${P.total === c.ref ? '' : ' ≠ ' + c.ref.toLocaleString('ru-RU')}`);
}
{
  const mx = TF.params(TF.PRESETS.mx);
  ok(mx.active === 12879925248, 'Mixtral 8×7B: активных 12 879 925 248 (Mistral AI: «12,9B активных»)');
  const g = TF.params(TF.PRESETS.gpt2);
  ok(g.total + 12 * 1024 * 1024 === 137022720, 'GPT-2: + 12 причинных масок 1024×1024 = 137 022 720 (столько показывает HF, маски — не веса)');
  const l8 = TF.params(TF.PRESETS.l8);
  ok(l8.layer === 218112000, 'Llama 3.1 8B: 218 112 000 параметров на слой (карточка «Параметры слоя» раздела 20: «218 млн»)');
}

/* ================= Transformer: KV-cache ================= */
console.log('\nTransformer · KV-cache на токен (таблица раздела 15 и формула раздела 11)');
{
  const K = 1024, kv = k => TF.calc(TF.PRESETS[k], Object.assign({}, TF.RUN, { T: 1 })).kvPerToken;
  [['l1b', 32 * K], ['l3b', 112 * K], ['l8', 128 * K], ['q14', 192 * K], ['l70', 320 * K], ['mx', 128 * K]].forEach(([k, v]) =>
    ok(kv(k) === v, TF.PRESETS[k].n + ': ' + v / K + ' КБ на токен'));
  const r = TF.calc(TF.PRESETS.l8, Object.assign({}, TF.RUN, { T: 8192, B: 1 }));
  ok(r.m.kv === 1073741824, 'Llama 3.1 8B, 8192 токена, FP16: KV = 2·32·8192·8·128·2 = 1 ГиБ ровно');
  const m7 = TF.PRESETS.m7, full = Object.assign({}, m7, { W: 0 });
  const a = TF.calc(m7, Object.assign({}, TF.RUN, { T: 32768 })), b = TF.calc(full, Object.assign({}, TF.RUN, { T: 32768 }));
  ok(a.m.kv === 536870912 && b.m.kv / a.m.kv === 8, 'Mistral 7B, T = 32 768: окно 4096 режет KV в 8 раз (4 ГиБ → 0,5 ГиБ)');
  const alt = TF.calc(Object.assign({}, m7, { swaEvery: 2 }), Object.assign({}, TF.RUN, { T: 32768 }));
  ok(alt.m.kv === (b.m.kv + a.m.kv) / 2, 'окно на каждом втором слое: KV — среднее между полным и оконным');
  // непрерывные формулы пар и среднего окна против точных дискретных сумм
  const exactPairs = (T, W) => { let s = 0; for (let i = 1; i <= T; i++) s += Math.min(i, W || T); return s; };
  const exactAvg = (T, W) => { let s = 0; for (let t = 0; t <= T; t++) s += Math.min(t, W || T); return s / (T + 1); };
  let worst = 0;
  [[8192, 0], [8192, 4096], [32768, 4096], [131072, 8192], [4096, 128]].forEach(([T, W]) => {
    worst = Math.max(worst, Math.abs(TF.pairs(T, W) / exactPairs(T, W) - 1), Math.abs((W && W < T ? W - W * W / (2 * T) : T / 2) / exactAvg(T, W) - 1));
  });
  ok(worst < 0.02, 'формулы пар внимания и среднего KV совпадают с точными суммами', `макс. отклонение ${(worst * 100).toFixed(3)}%`);
}

/* ================= Transformer: паритет с разделом 13 ================= */
console.log('\nTransformer · совпадение со стендом раздела 13 (копия формул hwcalc из hardware.js)');
{
  // дословная копия расчёта hwcalc (hardware.js, calc): если там поменяют формулы — обновить и здесь
  const hwRef = (p, dev, mode, prec, kvp, T, B) => {
    const L = p.L, D = p.D, H = p.H, KV = Math.min(p.KV, H), V = p.V, tied = !!p.tied, dh = D / H, FF = Math.round(D * p.FF / 64) * 64;
    const attnP = 2 * D * H * dh + 2 * D * KV * dh, mlpP = 3 * D * FF, layer = attnP + mlpP + 2 * D;
    const P = L * layer + V * D * (tied ? 1 : 2) + D, GiB = 1073741824;
    const m = { w: 0, kv: 0, act: 0, grad: 0, opt: 0, oh: (dev.kind === 'apple' ? 1.5 : dev.kind === 'cpu' ? 0.5 : 0.8) * GiB };
    const actTrain = 2 * B * T * D * L + 34 * B * T * D + B * T * V * 4;
    let loraP = 0;
    if (mode === 'inf') { m.w = P * prec; m.kv = 2 * L * T * KV * dh * kvp * B; m.act = Math.min(B * T, 8192) * (4 * D + 2 * FF) * 2 + B * V * 4; }
    else if (mode === 'full') { m.w = P * 2; m.grad = P * 2; m.opt = P * 12; m.act = actTrain; }
    else { loraP = L * 16 * ((D + H * dh) + 2 * (D + KV * dh) + (H * dh + D) + 2 * (D + FF) + (FF + D)); m.w = P * prec; m.opt = loraP * 16; m.act = actTrain; }
    const total = m.w + m.kv + m.act + m.grad + m.opt + m.oh, cap = ctx.Atlas.devUsable(dev) * GiB;
    let tps = NaN, ttft = NaN, verdict = 'good';
    const compT = 2 * P * B / (dev.tf * 1e12 * 0.6), prefillFlops = (2 * P * T + 2 * L * T * T * D) * B, readW = m.w - (tied ? 0 : V * D * prec);
    if (mode === 'inf') {
      const kvRead = m.kv / 2;
      if (total <= cap) { const memT = (readW + kvRead) / (dev.bw * 1e9 * 0.7); tps = B / Math.max(memT, compT); ttft = prefillFlops / (dev.tf * 1e12 * 0.5); if (total > cap * 0.9) verdict = 'warn'; }
      else if (dev.kind === 'gpu' && !dev.multi) {
        const gpuFree = cap - m.kv - m.act - m.oh, hostCap = (dev.host || 32) * GiB * 0.85, frac = Math.min(1, Math.max(0, gpuFree / m.w)), offl = (1 - frac) * m.w;
        if (offl > hostCap) verdict = 'bad';
        else { verdict = 'warn'; const memT = (frac * readW + kvRead) / (dev.bw * 1e9 * 0.7) + (1 - frac) * readW / (dev.hbw * 1e9 * 0.7); tps = B / Math.max(memT, compT); ttft = prefillFlops / (dev.tf * 1e12 * 0.5) + Math.ceil(T * B / 512) * offl / (32e9 * 0.8); }
      } else verdict = 'bad';
    } else {
      if (total > cap) verdict = 'bad'; else if (total > cap * 0.9) verdict = 'warn';
      const trainFlops = ((mode === 'full' ? 6 : 4) * P * T + 6 * L * T * T * D) * B;
      ttft = trainFlops / (dev.tf * 1e12 * 0.4); tps = verdict === 'bad' ? NaN : B * T / ttft;
    }
    return { P, m, total, tps, ttft, verdict, loraP };
  };
  // пресеты hwcalc (hardware.js)
  const HW = {
    l8: { L: 32, D: 4096, H: 32, KV: 8, FF: 3.5, V: 128256 }, l3b: { L: 28, D: 3072, H: 24, KV: 8, FF: 8192 / 3072, V: 128256, tied: true },
    m7: { L: 32, D: 4096, H: 32, KV: 8, FF: 3.5, V: 32000 }, q14: { L: 48, D: 5120, H: 40, KV: 8, FF: 13824 / 5120, V: 152064 },
    l70: { L: 80, D: 8192, H: 64, KV: 8, FF: 3.5, V: 128256 }, l405: { L: 126, D: 16384, H: 128, KV: 8, FF: 53248 / 16384, V: 128256 },
    odd: { L: 20, D: 2560, H: 40, KV: 5, FF: 2.75, V: 50000 }
  };
  const precToFmt = { 4: 'fp32', 2: 'bf16', 1: 'fp8', 0.5625: 'int4' }, kvToFmt = { 2: 'fp16', 1: 'fp8' };
  const same = (a, b) => (Number.isNaN(a) && Number.isNaN(b)) || a === b || Math.abs(a - b) <= 1e-12 * Math.max(Math.abs(a), Math.abs(b));
  let n = 0, bad = 0, firstBad = '';
  for (const [key, p] of Object.entries(HW)) {
    const c = Object.assign({}, TF.PRESETS.l8, { L: p.L, D: p.D, h: p.H, kv: Math.min(p.KV, p.H), dh: null, ff: Math.round(p.D * p.FF / 64) * 64, V: p.V, tied: !!p.tied, W: 0, bias: 'none', E: 1, k: 1 });
    for (const dev of DEV) for (const mode of ['inf', 'lora', 'full']) for (const prec of [4, 2, 1, 0.5625]) for (const kvp of [2, 1]) for (const T of [512, 8192, 131072]) for (const B of [1, 8, 64]) {
      if (mode !== 'inf' && kvp === 1) continue;
      const ref = hwRef(p, dev, mode, prec, kvp, T, B);
      const r = TF.calc(c, Object.assign({}, TF.RUN, { mode, T, B, dev: dev.id, wFmt: precToFmt[prec], kvFmt: kvToFmt[kvp], loraR: 16, recompute: 'full' }));
      n++;
      const pairs = [['P', r.P.total, ref.P], ['total', r.total, ref.total], ['w', r.m.w, ref.m.w], ['kv', r.m.kv, ref.m.kv], ['act', r.m.act, ref.m.act], ['opt', r.m.opt, ref.m.opt],
        ['tps', r.tps, ref.tps], ['ttft', mode === 'inf' ? r.ttft : r.step, ref.ttft], ['verdict', r.verdict, ref.verdict]];
      const diff = pairs.find(([, a, b]) => typeof a === 'string' ? a !== b : !same(a, b));
      if (diff) { bad++; if (!firstBad) firstBad = `${key}/${dev.id}/${mode}/${prec}/${kvp}/${T}/${B}: ${diff[0]} ${diff[1]} ≠ ${diff[2]}`; }
    }
  }
  ok(bad === 0, `все поля совпадают с hwcalc до 10⁻¹² (${n.toLocaleString('ru-RU')} конфигураций: 7 моделей × 10 устройств × 3 режима × форматы × T × B)`, bad ? firstBad : '');
}

/* Строки формул разделов 13 и 19 показывают слагаемые: память VRAM, память ОЗУ (при выгрузке), вычисления, prefill, PCIe.
   Проверяем, что из этих слагаемых собирается итог — иначе читатель не сможет пересчитать формулу вручную. */
console.log('\nTransformer · формула скорости пересчитывается по показанным слагаемым');
{
  const terms = (r, d, T, B) => {
    const tV = (r.frac * r.readW + r.kvRead) / (d.bw * 1e9 * 0.7);
    const tR = r.frac < 1 ? (1 - r.frac) * r.readW / (d.hbw * 1e9 * 0.7) : 0;
    const tP = r.prefillFlops / (d.tf * 1e12 * 0.5) + (r.frac < 1 ? Math.ceil(T * B / 512) * r.offl / (32e9 * 0.8) : 0);
    return { tV, tR, tps: B / Math.max(tV + tR, r.compT), ttft: tP };
  };
  // конфигурация раздела 13 по умолчанию: Llama 3.1 8B, FP16, RTX 3060, T = 8192, B = 1
  const c = Object.assign({}, TF.PRESETS.l8, { W: 0 });
  const d = DEV.find(x => x.id === 'rtx3060');
  const r = TF.calc(c, Object.assign({}, TF.RUN, { mode: 'inf', T: 8192, B: 1, dev: 'rtx3060', wFmt: 'bf16', kvFmt: 'fp16' }));
  const t = terms(r, d, 8192, 1);
  ok(r.verdict === 'warn' && near(r.frac, 0.636, 0.002), `по умолчанию модель выгружается частично: ${(r.frac * 100).toFixed(1)}% весов в VRAM`);
  ok(near(t.tV, 0.0400, 0.01) && near(t.tR, 0.1735, 0.01), `слагаемые: VRAM ${(t.tV * 1e3).toFixed(1)} мс + ОЗУ ${(t.tR * 1e3).toFixed(1)} мс`);
  ok(near(r.tps, 4.68, 0.005) && same2(t.tps, r.tps), `1 ÷ (VRAM + ОЗУ) = ${t.tps.toFixed(3)} ток/с = итог стенда ${r.tps.toFixed(3)}`);
  ok(0.7 * d.bw * 1e9 / (r.readW + r.kvRead) > 3 * r.tps, 'без слагаемого ОЗУ формула дала бы в 3+ раза больше — прежняя ошибка раздела 13');
  // все конфигурации инференса: показанные слагаемые дают итог
  let n = 0, bad = 0, off = 0, first = '';
  for (const key of Object.keys(TF.PRESETS)) for (const dev of DEV) for (const wFmt of ['bf16', 'fp8', 'int4']) for (const T of [2048, 32768]) for (const B of [1, 16]) {
    const rr = TF.calc(TF.PRESETS[key], Object.assign({}, TF.RUN, { mode: 'inf', T, B, dev: dev.id, wFmt, kvFmt: 'fp16' }));
    if (!Number.isFinite(rr.tps)) continue;
    n++; if (rr.frac < 1) off++;
    const tt = terms(rr, dev, T, B);
    if (!same2(tt.tps, rr.tps) || !same2(tt.ttft, rr.ttft)) { bad++; if (!first) first = `${key}/${dev.id}/${wFmt}/${T}/${B}`; }
  }
  ok(bad === 0 && off > 0, `${n} конфигураций (из них с выгрузкой ${off}): скорость и prefill собираются из слагаемых формулы`, first);
}
function same2(a, b) { return Math.abs(a - b) <= 1e-9 * Math.max(Math.abs(a), Math.abs(b)); }

/* ================= Transformer: расчёт вручную ================= */
console.log('\nTransformer · контрольные расчёты вручную');
{
  const c = TF.PRESETS.l8, dev = DEV.find(d => d.id === 'rtx4090');
  const r = TF.calc(c, Object.assign({}, TF.RUN, { dev: 'rtx4090', T: 8192, B: 1, wFmt: 'bf16', kvFmt: 'fp16' }));
  const readW = (8030261248 - 128256 * 4096) * 2, kvRead = 1073741824 / 2, tps = 1 / ((readW + kvRead) / (1008e9 * 0.7));
  ok(r.readW === 15009849344 && r.kvRead === kvRead && near(r.tps, tps, 1e-12), 'Llama 3.1 8B на RTX 4090: decode ≈ ' + tps.toFixed(1) + ' ток/с = 0,7·1008 ГБ/с ÷ (15,0 ГБ весов + 0,5 ГиБ KV)');
  const pf = 2 * 8030261248 * 8192 + 2 * 32 * 8192 * 8192 * 4096;
  ok(near(r.prefillFlops, pf, 1e-12) && near(r.ttft, pf / (165e12 * 0.5), 1e-12), 'prefill 8192 токенов: (2·P·T + 2·L·T²·D) ÷ 50% от 165 TFLOPS ≈ ' + (pf / (165e12 * 0.5)).toFixed(2) + ' с');
  const fl = TF.calc(c, Object.assign({}, TF.RUN, { mode: 'full', dev: 'h100x8', T: 4096, B: 8 }));
  ok(fl.m.w + fl.m.grad + fl.m.opt === 16 * 8030261248, 'полное обучение: веса + градиенты + AdamW = 16 байт × P');
  const tr = TF.calc(c, TF.RUN).train;
  const Cc = 6 * 8030261248 * 20 * 8030261248, gh = Cc / (989e12 * 0.4) / 3600;
  const trH = TF.calc(c, Object.assign({}, TF.RUN, { dev: 'h100' })).train, tr8 = TF.calc(c, Object.assign({}, TF.RUN, { dev: 'h100x8' })).train;
  ok(near(trH.C, Cc, 1e-15) && near(trH.gpuH, gh, 1e-12) && near(tr8.gpuH, gh, 1e-12), 'предобучение по Chinchilla: C = 6·N·20N, GPU-часы H100 при MFU 40% — как калькулятор раздела 12', `${Math.round(gh).toLocaleString('ru-RU')} GPU-ч`);
  ok(tr.tokens === 20 * 8030261248, 'D по умолчанию = 20·N');
  // MoE: при B = 1 читаются только активные эксперты, при большом B — почти все
  const mx = TF.PRESETS.mx, P = TF.params(mx);
  const r1 = TF.calc(mx, Object.assign({}, TF.RUN, { dev: 'h100x8', B: 1 })), r64 = TF.calc(mx, Object.assign({}, TF.RUN, { dev: 'h100x8', B: 64 }));
  ok(near(r1.readW, (P.active - 32000 * 4096) * 2, 1e-12), 'Mixtral, B = 1: читаются активные веса (2 эксперта из 8) без таблицы эмбеддингов');
  ok(near(r64.readW, (P.total - 32000 * 4096 - 32 * 8 * P.exp * Math.pow(0.75, 64)) * 2, 1e-12) && r64.readW / r1.readW > 3, 'Mixtral, B = 64: вероятность, что эксперт не нужен ни одному токену, — (6/8)⁶⁴, читаются почти все', `×${(r64.readW / r1.readW).toFixed(2)}`);
  ok(near(r1.compT, 2 * P.active / (7912e12 * 0.6), 1e-12), 'MoE: вычисления decode — по активным параметрам');
  const lr = TF.calc(c, Object.assign({}, TF.RUN, { mode: 'lora', loraR: 16 }));
  ok(lr.loraP === 32 * 16 * ((4096 + 4096) + 2 * (4096 + 1024) + (4096 + 4096) + 2 * (4096 + 14336) + (14336 + 4096)), 'LoRA r = 16: та же формула, что в разделе 14', lr.loraP.toLocaleString('ru-RU') + ' параметров');
  const fpt = TF.calc(c, Object.assign({}, TF.RUN, { T: 8192 })).flopsPerToken;
  ok(near(fpt, 2 * 8030261248 + 2 * 32 * 8192 * 4096, 1e-12), 'FLOP на токен = 2·P + 2·L·T·D (карточка «Вычисления на токен»)');
  const nr = TF.calc(c, Object.assign({}, TF.RUN, { mode: 'full', recompute: 'none', T: 4096, B: 1 }));
  ok(nr.m.act === 34 * 4096 * 4096 * 32 + 4096 * 128256 * 4, 'активации без пересчёта: 34·B·T·D на слой + логиты (Korthikanti и др., 2023)');
}

/* ================= Transformer: совместимость ================= */
console.log('\nTransformer · проверка совместимости');
{
  const ids = (c, r) => TF.checks(Object.assign({}, TF.PRESETS.l8, c), Object.assign({}, TF.RUN, r)).map(x => x.id);
  Object.entries(TF.PRESETS).forEach(([k, c]) => {
    const list = TF.checks(c, Object.assign({}, TF.RUN, { T: Math.min(8192, c.pos === 'learned' ? c.npos : 8192) })), bad = list.filter(x => x.lvl === 'bad');
    ok(!bad.length && (k !== 'gpt2' || list.some(x => x.id === 'mul8')), `${c.n}: без ошибок${k === 'gpt2' ? ', есть предупреждение |V| = 50 257 не кратно 8' : ''}`, list.map(x => x.id).join(', ') || 'замечаний нет');
  });
  const cases = [
    ['dh', { h: 30 }], ['kvh', { kv: 64 }], ['gqa', { kv: 6 }], ['ropeOdd', { dh: 63 }], ['topk', { E: 4, k: 6 }], ['npos', {}, { T: 4096 }, 'gpt2'],
    ['fa', { h: 8, dh: null }], ['mul8', { ff: 14340 }], ['mul64', { V: 128200 }], ['ffr', { ff: 4096 }], ['shape', { L: 2 }], ['mqa', { kv: 1 }], ['mha', { kv: 32 }],
    ['ctx', {}, { T: 262144 }], ['winT', { W: 16384 }], ['dense', { E: 4, k: 4 }], ['fullPrec', {}, { mode: 'full', wFmt: 'q4km' }], ['kv4', {}, { kvFmt: 'q4' }], ['loraFp32', {}, { mode: 'lora', wFmt: 'fp32' }]
  ];
  let fixed = true, tried = 0;
  cases.forEach(([id, c, r, base]) => {
    const C = Object.assign({}, TF.PRESETS[base || 'l8'], c), Rn = Object.assign({}, TF.RUN, r || {});
    const hit = TF.checks(C, Rn).find(x => x.id === id);
    ok(!!hit, `срабатывает «${id}»`, JSON.stringify(Object.assign({}, c, r || {})));
    if (hit && hit.fix) {
      tried++;
      const f = Object.assign({}, hit.fix), fr = f._run || {}; delete f._run;
      if (TF.checks(Object.assign({}, C, f), Object.assign({}, Rn, fr)).some(x => x.id === id)) { fixed = false; console.log('    не снялось:', id); }
    }
  });
  ok(fixed, `«Исправить» снимает своё замечание (${tried} правил с исправлением)`);
  ok(!ids({ h: 32 }).includes('dh') && ids({ h: 30 }).includes('dh') && !ids({ h: 30, dh: 128 }).includes('dh'), 'явный d_head снимает требование D ⋮ h (как у Gemma)');
}

/* ================= Transformer: экспорт config.json ================= */
console.log('\nTransformer · экспорт config.json против оригиналов на Hugging Face');
{
  const HFREF = {
    l8: { model_type: 'llama', hidden_size: 4096, intermediate_size: 14336, num_hidden_layers: 32, num_attention_heads: 32, num_key_value_heads: 8, vocab_size: 128256, max_position_embeddings: 131072, rope_theta: 500000, tie_word_embeddings: false },
    l1b: { model_type: 'llama', hidden_size: 2048, intermediate_size: 8192, num_hidden_layers: 16, num_attention_heads: 32, num_key_value_heads: 8, vocab_size: 128256, tie_word_embeddings: true },
    m7: { model_type: 'mistral', hidden_size: 4096, intermediate_size: 14336, num_key_value_heads: 8, vocab_size: 32000, max_position_embeddings: 32768, rope_theta: 10000, sliding_window: 4096 },
    q7: { model_type: 'qwen2', hidden_size: 3584, intermediate_size: 18944, num_hidden_layers: 28, num_attention_heads: 28, num_key_value_heads: 4, vocab_size: 152064, rope_theta: 1000000 },
    mx: { model_type: 'mixtral', num_local_experts: 8, num_experts_per_tok: 2, intermediate_size: 14336, vocab_size: 32000, rope_theta: 1000000 },
    gpt2: { model_type: 'gpt2', n_layer: 12, n_embd: 768, n_head: 12, n_positions: 1024, vocab_size: 50257, n_inner: null }
  };
  Object.entries(HFREF).forEach(([k, ref]) => {
    const e = TF.toHF(TF.PRESETS[k]), miss = Object.entries(ref).filter(([f, v]) => e.config[f] !== v);
    ok(e.exact && !miss.length, TF.PRESETS[k].n + ': поля совпадают с config.json оригинала', miss.map(([f, v]) => `${f}: ${e.config[f]} ≠ ${v}`).join('; '));
  });
  ok(!TF.toHF(Object.assign({}, TF.PRESETS.l8, { shared: 1, E: 8, k: 2 })).exact, 'общие эксперты: помечено как неточный аналог');
}

console.log(`\nИтог: ${pass} прошло, ${fail} не прошло`);
process.exit(fail ? 1 : 0);
