/* Обучение: сдвиг цели, кросс-энтропия, цикл шага, расписание η, калькулятор вычислений. */

/* ================= Target shift ================= */
Atlas.mod('tshift', () => {
  const A = Atlas;
  const svg = A.$('#ts-svg'); if (!svg) return;
  const T = ['Мозг', '▁вычис', 'ляет', ',', '▁а', '▁нейро', 'сеть', '▁пред'];
  const n = T.length - 1, cw = 104, ox = 50;
  let cur = 0;
  const draw = () => {
    A.clear(svg);
    svg.append(A.s('text', { x: 6, y: 50, style: 'font-size:12px;fill:var(--muted)', text: 'вход' }), A.s('text', { x: 6, y: 160, style: 'font-size:12px;fill:var(--muted)', text: 'цель' }));
    for (let i = 0; i < n; i++) {
      const x = ox + i * cw, on = i === cur, seen = i <= cur;
      svg.append(A.s('rect', { x, y: 28, width: cw - 10, height: 34, rx: 8, style: `fill:${seen ? 'color-mix(in srgb, var(--train) 20%, var(--surface))' : 'var(--surface-2)'};stroke:${on ? 'var(--train)' : 'var(--rule-strong)'};stroke-width:${on ? 2.5 : 1}` }));
      svg.append(A.s('text', { x: x + (cw - 10) / 2, y: 50, 'text-anchor': 'middle', style: 'font-size:13px;font-family:var(--font-mono);fill:var(--ink)', text: T[i] }));
      svg.append(A.s('rect', { x, y: 138, width: cw - 10, height: 34, rx: 8, style: `fill:${on ? 'var(--train)' : 'var(--surface)'};stroke:var(--train);stroke-width:1.5` }));
      svg.append(A.s('text', { x: x + (cw - 10) / 2, y: 160, 'text-anchor': 'middle', style: `font-size:13px;font-family:var(--font-mono);fill:${on ? '#fff' : 'var(--ink)'}`, text: T[i + 1] }));
      svg.append(A.s('line', { x1: x + (cw - 10) / 2, y1: 62, x2: x + (cw - 10) / 2, y2: 136, style: `stroke:var(--train);stroke-width:${on ? 3 : 1.2};stroke-opacity:${on ? 1 : 0.4}` }));
    }
    svg.append(A.s('text', { x: ox, y: 100, style: 'font-size:12.5px;fill:var(--ink)', text: `Позиция ${cur + 1}: по «${T.slice(0, cur + 1).join('').replace(/▁/g, ' ')}» предсказать «${T[cur + 1].replace('▁', ' ')}» · loss = −ln p(«${T[cur + 1].replace('▁', ' ')}»)` }));
  };
  let acc = 0;
  A.loop(svg, dt => { acc += dt; if (acc > 1.4) { acc = 0; cur = (cur + 1) % n; draw(); } }, { decorative: true });
  draw();
});

/* ================= Кросс-энтропия ================= */
Atlas.mod('ce', () => {
  const A = Atlas;
  const cv = A.$('#ce-chart'); if (!cv) return;
  const lg = A.range('ce-p', v => A.fix(Math.pow(10, v), Math.pow(10, v) < 0.01 ? 4 : 2), () => { st.redraw(); upd(); });
  const upd = () => {
    const p = Math.pow(10, lg()), L = -Math.log(p);
    A.$('#ce-loss').textContent = A.fix(L, 3);
    A.$('#ce-ppl').textContent = A.fmt(Math.exp(L), 2);
    A.$('#ce-note').textContent = p > 0.9 ? 'Модель почти уверена в правильном токене: штраф почти нулевой.'
      : p > 0.3 ? `Модель дала правильному токену ${A.fmt(p * 100, 0)}%: умеренный штраф. Перплексия ${A.fmt(1 / p, 1)} — как выбор из ${A.fmt(1 / p, 1)} равновероятных вариантов.`
      : p > 0.01 ? 'Модель считала правильный токен маловероятным: штраф заметный. Градиент сильно потянет веса, чтобы поднять его вероятность.'
      : 'Модель была почти уверена в неправильном ответе: огромный штраф. Именно поэтому кросс-энтропия наказывает самоуверенные ошибки.';
  };
  const st = A.canvas(cv, () => {
    const { ctx, w, h } = st; if (!w) return;
    ctx.clearRect(0, 0, w, h);
    const P = A.plot(ctx, { w, h, xmin: 0, xmax: 1, ymin: 0, ymax: 9.5, yticks: [0, 2, 4, 6, 8], yfmt: String, xticks: [0, 0.25, 0.5, 0.75, 1], xfmt: v => A.fmt(v, 2), pad: { l: 30, b: 22 } });
    const pts = []; for (let i = 1; i <= 400; i++) { const p = i / 400; pts.push([P.X(p), P.Y(Math.min(9.5, -Math.log(p)))]); }
    const p0 = 1e-4; pts.unshift([P.X(p0), P.Y(9.5)]);
    A.path(ctx, pts, A.C.train, 2.5);
    const p = Math.pow(10, lg()), L = -Math.log(p);
    A.path(ctx, [[P.X(p), P.Y(0)], [P.X(p), P.Y(Math.min(9.5, L))]], A.C.muted, 1, [3, 3]);
    A.dot(ctx, P.X(p), P.Y(Math.min(9.5, L)), 6, A.C.train, A.C.surface, 2);
    A.text(ctx, 'loss = −ln p', P.x0 + P.w - 4, P.y0 + 12, { align: 'right', size: 12, color: A.C.muted });
    A.text(ctx, 'p', P.x0 + P.w, P.y0 + P.h - 6, { align: 'right', size: 11, color: A.C.muted });
  });
  upd();
});

/* ================= Цикл шага обучения ================= */
Atlas.mod('trainloop', () => {
  const A = Atlas;
  const svg = A.$('#loop-svg'); if (!svg) return;
  const STEPS = [
    ['Батч', 'Берём B последовательностей по T токенов (у больших моделей — миллионы токенов на шаг) и готовим вход и цели со сдвигом на один токен.'],
    ['Forward', 'Прямой проход через все слои в BF16. Промежуточные активации сохраняются (или частично пересчитываются потом, чтобы сэкономить память).'],
    ['Loss', 'Кросс-энтропия по всем позициям: −ln вероятности правильного следующего токена, усреднённая по батчу.'],
    ['Backward', 'Обратный проход: по правилу цепочки вычисляется градиент loss по каждому весу. Стоит примерно вдвое больше прямого прохода (отсюда 6·P FLOP на токен вместо 2·P).'],
    ['All-reduce', 'На кластере каждый GPU посчитал градиенты на своей части батча; GPU складывают их по сети, чтобы у всех был общий градиент.'],
    ['Clipping', 'Если норма градиента больше порога (обычно 1,0), градиент масштабируется вниз. Защита от редких «взрывов».'],
    ['AdamW', 'Для каждого веса обновляются m и v, вычисляется шаг m̂/(√v̂ + ε), добавляется weight decay. Скорость обучения η берётся из расписания.'],
    ['Обновление', 'Веса меняются, градиенты обнуляются. Каждые N шагов — чекпойнт на диск и оценка на валидационных данных.']
  ];
  let cur = 0;
  const cx = 260, cy = 210, R = 150;
  const draw = () => {
    A.clear(svg);
    svg.append(A.s('circle', { cx, cy, r: R, style: 'fill:none;stroke:var(--train);stroke-width:8;stroke-opacity:.35' }));
    STEPS.forEach(([t], i) => {
      const a = -Math.PI / 2 + i / STEPS.length * Math.PI * 2, x = cx + Math.cos(a) * R, y = cy + Math.sin(a) * R, on = i === cur;
      const g = A.s('g', { style: 'cursor:pointer', tabindex: '0', role: 'button', 'aria-label': t });
      g.append(A.s('circle', { cx: x, cy: y, r: on ? 16 : 11, style: `fill:${on ? 'var(--train)' : 'var(--surface)'};stroke:var(--train);stroke-width:4` }));
      const lx = x + Math.cos(a) * 34, ly = y + Math.sin(a) * 30 + 5;
      g.append(A.s('text', { x: lx, y: ly, 'text-anchor': Math.abs(Math.cos(a)) < 0.3 ? 'middle' : Math.cos(a) > 0 ? 'start' : 'end', style: `font-size:14px;font-weight:${on ? 700 : 500};fill:var(--ink)`, text: `${i + 1}. ${t}` }));
      const pick = () => { cur = i; draw(); };
      g.addEventListener('click', pick);
      g.addEventListener('keydown', e => { if (e.key === 'Enter' || e.key === ' ') { e.preventDefault(); pick(); } });
      svg.append(g);
    });
    svg.append(A.s('text', { x: cx, y: cy - 6, 'text-anchor': 'middle', style: 'font-size:15px;font-weight:700;fill:var(--train)', text: '1 шаг оптимизации' }));
    svg.append(A.s('text', { x: cx, y: cy + 16, 'text-anchor': 'middle', style: 'font-size:12px;fill:var(--muted)', text: 'повторить сотни тысяч раз' }));
    A.$('#loop-info').innerHTML = `<p><b>${cur + 1}. ${STEPS[cur][0]}</b></p><p>${STEPS[cur][1]}</p>`;
  };
  let acc = 0;
  const loop = A.loop(svg, dt => { acc += dt; if (acc > 2.2) { acc = 0; cur = (cur + 1) % STEPS.length; draw(); } }, { decorative: true });
  const btn = A.$('#loop-play');
  btn.textContent = loop.running ? '⏸ Пауза' : '▶ Пуск';
  btn.addEventListener('click', () => { btn.textContent = loop.toggle() ? '⏸ Пауза' : '▶ Пуск'; });
  draw();
});

/* ================= Расписание η и симуляция кривой ================= */
Atlas.mod('lrsim', () => {
  const A = Atlas;
  const ca = A.$('#lr-a'); if (!ca) return;
  const STEPS = 1000;
  const peak = A.range('lr-peak', v => A.fix(Math.pow(10, v) * 1e4, 1) + '·10⁻⁴', () => run());
  const warm = A.range('lr-warm', v => v + '%', () => run());
  const ep = A.range('lr-ep', v => String(v), () => run());
  const schedEl = A.$('#lr-sched');
  schedEl.addEventListener('change', () => run());
  let LR = [], TR = [], VA = [], diverged = -1;
  const lrAt = t => {
    const pk = Math.pow(10, peak()), tw = STEPS * warm() / 100, mn = pk * 0.1;
    if (t < tw) return pk * (t + 1) / tw;
    const f = (t - tw) / Math.max(1, STEPS - tw);
    if (schedEl.value === 'cos') return mn + 0.5 * (pk - mn) * (1 + Math.cos(Math.PI * f));
    if (schedEl.value === 'lin') return pk - (pk - mn) * f;
    return pk;
  };
  const run = () => {
    const r = A.rng(42), E = ep(), ref = 3e-4;
    let prog = 0, inst = 0; LR = []; TR = []; VA = []; diverged = -1;
    for (let t = 0; t < STEPS; t++) {
      const lr = lrAt(t); LR.push(lr);
      const crit = 6e-4 + 2.4e-3 * Math.min(1, t / 150);
      if (lr > crit) inst += (lr / crit - 1) * 0.6; else inst = Math.max(0, inst - 0.05);
      if (inst > 6 && diverged < 0) diverged = t;
      prog += lr / ref;
      let L = 1.6 + 9.5 * Math.pow(prog + 1, -0.35) + 0.5 * lr / ref * 0.3 + (r() - 0.5) * 0.04;
      if (inst > 0) L += inst * (0.6 + r() * 0.8);
      if (diverged >= 0) L = 7 + r() * 1.5;
      const epoch = t / (STEPS / E);
      const over = Math.max(0, epoch - 1);
      TR.push(Math.max(0.3, L - 0.09 * over * (E > 1 ? 1 : 0)));
      VA.push(diverged >= 0 ? L : L + 0.02 + 0.13 * over + (r() - 0.5) * 0.02);
    }
    sa.redraw(); sb.redraw();
    const minVal = Math.min(...VA), minAt = VA.indexOf(minVal);
    let note;
    if (diverged >= 0) note = `Обучение разошлось на шаге ${diverged}: слишком большая скорость обучения${warm() < 2 ? ' и нет разгона (warmup)' : ''}. На практике loss становится NaN, и обучение откатывают к чекпойнту с меньшей η.`;
    else if (ep() > 1 && minAt < STEPS - 50) note = `Переобучение: с шага ≈${minAt} loss на отложенных данных растёт, хотя на обучающих продолжает падать — модель запоминает повторяющиеся данные. Лучший чекпойнт — около шага ${minAt}.`;
    else if (schedEl.value === 'const') note = 'Без затухания loss остаётся выше: большие шаги не дают осесть в минимуме (виден «шумовой пол»).';
    else note = `Финальный loss на отложенных данных: ${A.fix(VA[STEPS - 1], 3)} (перплексия ${A.fmt(Math.exp(VA[STEPS - 1]), 1)}). Попробуйте убрать warmup и поднять η или повторять датасет несколько раз.`;
    A.$('#lr-note').textContent = note;
  };
  const sa = A.canvas(ca, () => {
    const { ctx, w, h } = sa; if (!w || !LR.length) return;
    ctx.clearRect(0, 0, w, h);
    const ym = Math.max(...LR) * 1.1;
    const P = A.plot(ctx, { w, h, xmin: 0, xmax: STEPS, ymin: 0, ymax: ym, yticks: [0, ym / 2, ym], yfmt: v => (v * 1e4).toFixed(1), xticks: [0, 250, 500, 750, 1000], xfmt: String, pad: { l: 36, b: 22, t: 14 } });
    A.path(ctx, LR.map((v, i) => [P.X(i), P.Y(v)]), A.C.train, 2.5);
    A.text(ctx, 'η ×10⁻⁴', P.x0 + 4, P.y0 - 2, { size: 11, color: A.C.muted });
  });
  const sb = A.canvas(A.$('#lr-b'), () => {
    const { ctx, w, h } = sb; if (!w || !TR.length) return;
    ctx.clearRect(0, 0, w, h);
    const P = A.plot(ctx, { w, h, xmin: 0, xmax: STEPS, ymin: 1.5, ymax: 9, yticks: [2, 4, 6, 8], yfmt: String, xticks: [0, 250, 500, 750, 1000], xfmt: String, pad: { l: 28, b: 22, t: 14 } });
    const c = v => P.Y(A.clamp(v, 1.5, 9));
    A.path(ctx, TR.map((v, i) => [P.X(i), c(v)]), A.C.train, 2);
    A.path(ctx, VA.map((v, i) => [P.X(i), c(v)]), A.C.dec, 2, [5, 4]);
    A.text(ctx, 'loss', P.x0 + 4, P.y0 - 2, { size: 11, color: A.C.muted });
    A.text(ctx, '— train', P.x0 + P.w - 120, P.y0 - 2, { size: 11, color: A.C.train, weight: 600 });
    A.text(ctx, '- - validation', P.x0 + P.w - 64, P.y0 - 2, { size: 11, color: A.C.dec, weight: 600 });
  });
  run();
});

/* ================= Калькулятор вычислений ================= */
Atlas.mod('computecalc', () => {
  const A = Atlas;
  const out = A.$('#cc-out'); if (!out) return;
  const N = A.range('cc-n', v => A.big(Math.pow(10, v) * 1e9), () => upd());
  const Dt = A.range('cc-d', v => A.big(Math.pow(10, v) * 1e12), () => upd());
  const MFU = A.range('cc-mfu', v => v + '%', () => upd());
  const G = A.range('cc-g', v => A.int(Math.pow(2, v)), () => upd());
  const upd = () => {
    const n = Math.pow(10, N()) * 1e9, d = Math.pow(10, Dt()) * 1e12, g = Math.pow(2, G());
    const C = 6 * n * d, eff = 989e12 * MFU() / 100, gpuh = C / eff / 3600, days = gpuh / g / 24;
    const chin = 20 * n;
    const stat = (k, v) => A.el('div', { class: 'stat' }, A.el('span', { text: k }), A.el('b', { text: v }));
    A.clear(out).append(
      stat('Вычисления C = 6·N·D', A.sci(C) + ' FLOP'),
      stat('GPU-часов H100', A.big(gpuh)),
      stat(`Время на ${A.int(g)} GPU`, A.dur(days * 86400)),
      stat('Токенов на параметр', A.fmt(d / n, 0)),
      stat('Оптимум Chinchilla (20·N)', A.big(chin) + ' ток.'),
      stat('Энергия (700 Вт на GPU)', A.fmt(gpuh * 0.7 / 1000, 0) + ' МВт·ч'));
  };
  upd();
});
