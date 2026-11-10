/* Лаборатории разделов «Свёрточные сети», «Рекуррентные сети и LSTM», «Генеративные модели».
   Всё считается по показанным формулам; где модель упрощена, это сказано в подписи. */

/* ================= Свёртка: один фильтр 3 × 3 ================= */
Atlas.mod('conv', () => {
  const A = Atlas;
  const inBox = A.$('#cv-in'); if (!inBox) return;
  const N = 8;
  const KERNELS = {
    edgev: { t: 'Вертикальная граница', k: [-1, 0, 1, -1, 0, 1, -1, 0, 1], why: 'Слева минус, справа плюс: фильтр откликается там, где слева темно, а справа светло.' },
    edgeh: { t: 'Горизонтальная граница', k: [-1, -1, -1, 0, 0, 0, 1, 1, 1], why: 'Сверху минус, снизу плюс: отклик там, где сверху темно, а снизу светло.' },
    blur: { t: 'Размытие (среднее)', k: Array(9).fill(1 / 9), why: 'Все веса одинаковы: каждая клетка выхода — среднее окна 3 × 3, мелкие детали сглаживаются.' },
    sharp: { t: 'Резкость', k: [0, -1, 0, -1, 5, -1, 0, -1, 0], why: 'Центр усиливается, соседи вычитаются: края становятся контрастнее.' },
    diag: { t: 'Диагональ', k: [2, -1, -1, -1, 2, -1, -1, -1, 2], why: 'Плюс на главной диагонали: фильтр ищет линии, идущие из левого верхнего угла в правый нижний.' }
  };
  const SHAPES = {
    cross: (r, c) => r === 3 || c === 4,
    square: (r, c) => r >= 2 && r <= 5 && c >= 2 && c <= 5,
    letter: (r, c) => (c === 2 && r >= 1 && r <= 6) || (c === 5 && r >= 1 && r <= 6) || (r === 3 && c >= 2 && c <= 5),
    diag: (r, c) => r === c || r === c + 1,
    half: (r, c) => c >= 4
  };
  let img = [], sel = 0;
  const setShape = k => { img = Array.from({ length: N * N }, (_, i) => SHAPES[k](Math.floor(i / N), i % N) ? 1 : 0); };
  setShape('letter');
  const kSel = A.$('#cv-kernel'), sSel = A.$('#cv-stride'), pSel = A.$('#cv-pad'), shSel = A.$('#cv-shape');
  Object.entries(KERNELS).forEach(([k, o]) => kSel.append(A.el('option', { value: k, text: o.t })));
  kSel.value = 'edgev';
  const kBox = A.$('#cv-k'), outBox = A.$('#cv-out'), calc = A.$('#cv-calc');
  const compute = () => {
    const k = KERNELS[kSel.value].k, s = +sSel.value, p = +pSel.value;
    const n = Math.floor((N + 2 * p - 3) / s) + 1;
    const at = (r, c) => (r >= 0 && r < N && c >= 0 && c < N) ? img[r * N + c] : 0;
    const out = [];
    for (let i = 0; i < n; i++) for (let j = 0; j < n; j++) {
      let v = 0; for (let a = 0; a < 3; a++) for (let b = 0; b < 3; b++) v += at(i * s - p + a, j * s - p + b) * k[a * 3 + b];
      out.push(v);
    }
    return { k, s, p, n, out, at };
  };
  const shade = (v, m) => {
    if (!m || Math.abs(v) < 1e-9) return 'var(--surface)';
    const t = Math.min(1, Math.abs(v) / m);
    return `color-mix(in srgb, var(${v > 0 ? '--hw' : '--inf'}) ${Math.round(12 + t * 70)}%, var(--surface))`;
  };
  const draw = () => {
    const R = compute();
    sel = Math.min(sel, R.n * R.n - 1);
    const si = Math.floor(sel / R.n), sj = sel % R.n;
    const r0 = si * R.s - R.p, c0 = sj * R.s - R.p;
    // вход с рамкой паддинга
    const M = N + 2 * R.p;
    A.clear(inBox); inBox.style.gridTemplateColumns = `repeat(${M}, 30px)`;
    for (let r = -R.p; r < N + R.p; r++) for (let c = -R.p; c < N + R.p; c++) {
      const pad = r < 0 || c < 0 || r >= N || c >= N;
      const win = r >= r0 && r < r0 + 3 && c >= c0 && c < c0 + 3;
      const v = pad ? 0 : img[r * N + c];
      const b = A.el('button', { type: 'button', class: 'cv-cell' + (pad ? ' pad' : (v ? ' on' : '')) + (win ? ' win' : ''), text: String(v),
        'aria-label': pad ? 'Добавленная рамка из нулей' : `Пиксель: строка ${r + 1}, столбец ${c + 1}, значение ${v}`, disabled: pad });
      if (!pad) b.addEventListener('click', () => { img[r * N + c] = 1 - img[r * N + c]; draw(); });
      inBox.append(b);
    }
    A.clear(kBox); kBox.style.gridTemplateColumns = 'repeat(3, 38px)';
    R.k.forEach(v => kBox.append(A.el('span', { class: 'cv-cell k', style: `background:${shade(v, 2)}`, text: Math.abs(v - 1 / 9) < 1e-9 ? '1/9' : A.fmt(v, 2) })));
    const m = Math.max(1e-9, ...R.out.map(Math.abs));
    A.clear(outBox); outBox.style.gridTemplateColumns = `repeat(${R.n}, 38px)`;
    R.out.forEach((v, i) => {
      const b = A.el('button', { type: 'button', class: 'cv-cell out' + (i === sel ? ' sel' : ''), style: `background:${shade(v, m)}`, text: A.fmt(v, 1), 'aria-label': `Выход ${Math.floor(i / R.n) + 1}, ${i % R.n + 1}: ${A.fmt(v, 2)}` });
      b.addEventListener('click', () => { sel = i; draw(); });
      b.addEventListener('pointerenter', () => { if (sel !== i) { sel = i; draw(); } });
      outBox.append(b);
    });
    // разбор выбранной клетки
    const terms = [];
    for (let a = 0; a < 3; a++) for (let b = 0; b < 3; b++) { const x = R.at(r0 + a, c0 + b), w = R.k[a * 3 + b]; if (x && w) terms.push(`${x}·${A.fmt(w, 2)}`); }
    calc.innerHTML = `<b>Клетка выхода (${si + 1}, ${sj + 1})</b> = сумма «пиксель × вес» по окну 3 × 3 = ${terms.length ? terms.join(' + ').replace(/\+ -/g, '− ') : '0 (в окне нет закрашенных пикселей с ненулевым весом)'} = <b>${A.fmt(R.out[sel], 2)}</b>. ${A.esc(KERNELS[kSel.value].why)}`;
    A.$('#cv-size').textContent = `${R.n} × ${R.n}`;
    A.$('#cv-formula').textContent = `⌊(${N} + 2·${R.p} − 3) / ${R.s}⌋ + 1 = ${R.n}`;
  };
  [kSel, sSel, pSel].forEach(e => e.addEventListener('change', draw));
  shSel.addEventListener('change', () => { setShape(shSel.value); draw(); });
  A.$('#cv-clear').addEventListener('click', () => { img = img.map(() => 0); draw(); });
  draw();
});

/* ================= Сколько весов: полносвязный слой против свёрточного ================= */
Atlas.mod('convparams', () => {
  const A = Atlas;
  if (!A.$('#pc-out')) return;
  const side = A.range('pc-s', v => `${v} × ${v}`, () => upd());
  const f = A.range('pc-f', v => String(v), () => upd());
  const ch = A.$('#pc-c');
  const upd = () => {
    const s = side(), c = +ch.value, n = f();
    const dense = s * s * c * n + n, conv = n * (c * 9) + n;
    A.clear(A.$('#pc-out')).append(
      A.el('div', { class: 'stat' }, A.el('span', { text: `Полносвязный слой: ${n} нейронов` }), A.el('b', { text: A.big(dense) })),
      A.el('div', { class: 'stat' }, A.el('span', { text: `Свёрточный слой: ${n} фильтров 3 × 3` }), A.el('b', { text: A.big(conv) })),
      A.el('div', { class: 'stat' }, A.el('span', { text: 'Разница' }), A.el('b', { text: 'в ' + A.big(Math.round(dense / conv)) + ' раз' })));
    A.$('#pc-note').textContent = `Полносвязному слою нужен свой вес на каждую пару «пиксель × нейрон»: ${A.int(s * s * c)} входов × ${n} = ${A.int(s * s * c * n)} весов плюс ${n} смещений. Свёрточному — только 3 × 3 × ${c} весов на фильтр, и это число не зависит от размера картинки.`;
  };
  ch.addEventListener('change', upd);
  upd();
});

/* ================= Память: простая RNN против ячейки LSTM ================= */
Atlas.mod('rnnmem', () => {
  const A = Atlas;
  const cvA = A.$('#mem-a'); if (!cvA) return;
  const U = 1.5;
  const w = A.range('mem-w', v => A.fix(v, 2), () => run());
  const fg = A.range('mem-f', v => A.fix(v, 3), () => run());
  const ig = A.range('mem-i', v => A.fix(v, 2), () => run());
  const T = A.range('mem-t', v => String(v), () => run());
  const noiseEl = A.$('#mem-noise');
  noiseEl.addEventListener('change', () => run());
  let R = null;
  const run = () => {
    const n = T(), r = A.rng(11), noisy = noiseEl.checked;
    const x = Array.from({ length: n + 1 }, (_, t) => t === 1 ? 1 : (noisy && t > 1 ? 0.25 * A.randn(r) : 0));
    const h = [0], c = [0], gh = [1], gc = [1];
    for (let t = 1; t <= n; t++) {
      h[t] = Math.tanh(w() * h[t - 1] + U * x[t]);
      c[t] = fg() * c[t - 1] + ig() * Math.tanh(U * x[t]);
      if (t >= 2) { gh[t] = gh[t - 1] * w() * (1 - h[t] * h[t]); gc[t] = gc[t - 1] * fg(); } else { gh[t] = 1; gc[t] = 1; }
    }
    R = { n, h, c, gh, gc };
    stA.redraw(); stB.redraw();
    const k = Math.min(50, n);
    const half = fg() >= 1 ? '∞' : A.fmt(Math.log(0.5) / Math.log(fg()), 1) + ' шага';
    A.clear(A.$('#mem-stats')).append(
      A.el('div', { class: 'stat' }, A.el('span', { text: `Сигнал ошибки RNN через ${k} шагов` }), A.el('b', { text: A.sci(Math.abs(gh[k]) || 1e-300, 1) })),
      A.el('div', { class: 'stat' }, A.el('span', { text: `То же у LSTM: f^${k - 1}` }), A.el('b', { text: A.sci(Math.abs(gc[k]) || 1e-300, 1) })),
      A.el('div', { class: 'stat' }, A.el('span', { text: 'LSTM забывает половину за' }), A.el('b', { text: half })));
    const maxC = Math.max(...c.map(Math.abs));
    A.$('#mem-note').textContent = noisy && fg() > 0.995
      ? `Вентиль забывания почти открыт (f ≈ 1), а на вход идёт шум: ячейка копит всё подряд, и её содержимое уже достигло ${A.fmt(maxC, 2)}. Поэтому в LSTM добавили вентиль забывания: без сброса память на бесконечном потоке растёт неограниченно.`
      : w() > 1.05
        ? 'При весе больше 1 простая RNN «залипает» в насыщении tanh: значение держится, но производная tanh почти нулевая, и сигнал ошибки всё равно гаснет. Учиться на далёких связях сеть не может.'
        : 'Сигнал ошибки простой RNN умножается на каждом шаге на w·(1 − h²) < 1 и быстро гаснет. У ячейки LSTM он умножается только на f: при f, близком к 1, память живёт сотни шагов.';
  };
  const chart = (st, which) => {
    const { ctx, w: W, h: Hh } = st; if (!W || !R) return;
    ctx.clearRect(0, 0, W, Hh);
    const n = R.n;
    if (which === 'val') {
      const m = Math.max(1, ...R.c.map(Math.abs), ...R.h.map(Math.abs));
      const P = A.plot(ctx, { w: W, h: Hh, xmin: 0, xmax: n, ymin: -m, ymax: m, yticks: [-m, 0, m], yfmt: v => A.fmt(v, 1), xticks: [0, Math.round(n / 2), n], pad: { l: 34, b: 22 } });
      A.path(ctx, R.h.map((v, t) => [P.X(t), P.Y(v)]), A.C.train, 2);
      A.path(ctx, R.c.map((v, t) => [P.X(t), P.Y(v)]), A.C.mem, 2.2);
      A.text(ctx, 'что хранит память', P.x0 + 4, P.y0 + 11, { size: 11, color: A.C.muted });
    } else {
      const lo = 1e-12;
      const P = A.plot(ctx, { w: W, h: Hh, xmin: 1, xmax: n, ymin: lo, ymax: 1, ylog: true, yticks: [1e-12, 1e-8, 1e-4, 1], yfmt: v => '10' + A.sup(Math.round(Math.log10(v))), xticks: [1, Math.round(n / 2), n], pad: { l: 42, b: 22 } });
      const pts = arr => arr.slice(1).map((v, i) => [P.X(i + 1), P.Y(A.clamp(Math.abs(v), lo, 1))]);
      A.path(ctx, pts(R.gh), A.C.train, 2);
      A.path(ctx, pts(R.gc), A.C.mem, 2.2);
      A.text(ctx, 'сигнал ошибки до шага 1', P.x0 + 4, P.y0 + 11, { size: 11, color: A.C.muted });
    }
  };
  const stA = A.canvas(cvA, () => chart(stA, 'val'));
  const stB = A.canvas(A.$('#mem-b'), () => chart(stB, 'grad'));
  run();
});

/* ================= Схема ячейки LSTM ================= */
Atlas.mod('lstmcell', () => {
  const A = Atlas;
  const svg = A.$('#lstm-svg'); if (!svg) return;
  const info = A.$('#lstm-info');
  const PARTS = [
    { id: 'f', t: 'Вентиль забывания f', x: 150, c: 'dec', d: 'Решает, какую долю старой памяти c сохранить: 1 — оставить всё, 0 — стереть. Его добавили в 1999–2000 годах (Gers и др.); в исходной LSTM 1997 года его не было.' },
    { id: 'i', t: 'Вентиль записи i', x: 250, c: 'train', d: 'Решает, сколько нового материала записать в память. Смотрит на текущий вход и прошлый выход.' },
    { id: 'g', t: 'Кандидат g', x: 340, c: 'inf', d: 'Что именно предлагается записать: новое содержимое, сжатое функцией tanh в диапазон от −1 до 1.' },
    { id: 'o', t: 'Вентиль чтения o', x: 450, c: 'hw', d: 'Решает, какую часть памяти выдать наружу как выход h. Память c при этом не меняется.' },
    { id: 'c', t: 'Лента памяти c', x: 80, c: 'mem', d: 'Главная дорога ячейки. Вдоль неё есть только умножение на f и сложение: сигнал ошибки идёт назад почти без потерь, если f близок к 1.' }
  ];
  let cur = 'c';
  const draw = () => {
    A.clear(svg);
    const on = id => id === cur;
    svg.append(A.s('rect', { x: 40, y: 20, width: 520, height: 200, rx: 18, style: 'fill:var(--surface-2);stroke:var(--rule-strong)' }));
    // лента памяти
    svg.append(A.s('path', { d: 'M10,60 H590', style: `stroke:var(--mem);stroke-width:${on('c') ? 7 : 5};fill:none` }));
    svg.append(A.s('text', { x: 14, y: 50, style: 'font-size:13px;fill:var(--mem);font-weight:700', text: 'c (прошлое)' }));
    svg.append(A.s('text', { x: 586, y: 50, 'text-anchor': 'end', style: 'font-size:13px;fill:var(--mem);font-weight:700', text: 'c (новое)' }));
    // вход снизу
    svg.append(A.s('path', { d: 'M10,190 H120 M120,190 V150', style: 'stroke:var(--muted);stroke-width:2;fill:none' }));
    svg.append(A.s('text', { x: 14, y: 210, style: 'font-size:12.5px;fill:var(--muted)', text: 'h прошлое + вход x' }));
    svg.append(A.s('path', { d: 'M120,150 H470', style: 'stroke:var(--muted);stroke-width:2;fill:none' }));
    // операции на ленте
    const op = (x, sym, col) => { svg.append(A.s('circle', { cx: x, cy: 60, r: 13, style: `fill:var(--surface);stroke:var(--${col});stroke-width:2.5` }), A.s('text', { x, y: 65, 'text-anchor': 'middle', style: 'font-size:15px;font-weight:700;fill:var(--ink)', text: sym })); };
    // вентили
    PARTS.filter(p => p.id !== 'c').forEach(p => {
      const g = A.s('g', { tabindex: '0', role: 'button', 'aria-label': p.t, style: 'cursor:pointer' });
      g.append(A.s('path', { d: `M${p.x},150 V${p.id === 'o' ? 128 : 128}`, style: 'stroke:var(--muted);stroke-width:2' }));
      g.append(A.s('rect', { x: p.x - 26, y: 100, width: 52, height: 28, rx: 8, style: `fill:${on(p.id) ? 'var(--' + p.c + ')' : 'var(--surface)'};stroke:var(--${p.c});stroke-width:2.5` }));
      g.append(A.s('text', { x: p.x, y: 119, 'text-anchor': 'middle', style: `font-size:14px;font-weight:700;fill:${on(p.id) ? '#fff' : 'var(--ink)'}`, text: p.id === 'g' ? 'tanh' : 'σ  ' + p.id }));
      const pick = () => { cur = p.id; draw(); };
      g.addEventListener('click', pick);
      g.addEventListener('keydown', e => { if (e.key === 'Enter' || e.key === ' ') { e.preventDefault(); pick(); } });
      svg.append(g);
    });
    svg.append(A.s('path', { d: 'M150,100 V73', style: 'stroke:var(--dec);stroke-width:2' }));
    op(150, '×', 'dec');
    svg.append(A.s('path', { d: 'M250,100 V88 H340 V100 M295,88 V73', style: 'stroke:var(--train);stroke-width:2;fill:none' }));
    svg.append(A.s('circle', { cx: 295, cy: 88, r: 8, style: 'fill:var(--surface);stroke:var(--train);stroke-width:2' }), A.s('text', { x: 295, y: 92, 'text-anchor': 'middle', style: 'font-size:11px;font-weight:700;fill:var(--ink)', text: '×' }));
    op(295, '+', 'train');
    svg.append(A.s('path', { d: 'M510,60 V100 M450,100 V92 H510', style: 'stroke:var(--hw);stroke-width:2;fill:none' }));
    svg.append(A.s('rect', { x: 488, y: 72, width: 44, height: 20, rx: 6, style: 'fill:var(--surface);stroke:var(--hw);stroke-width:2' }), A.s('text', { x: 510, y: 86, 'text-anchor': 'middle', style: 'font-size:11px;fill:var(--ink)', text: 'tanh' }));
    svg.append(A.s('path', { d: 'M510,100 V190 H590', style: 'stroke:var(--hw);stroke-width:2;fill:none' }));
    svg.append(A.s('text', { x: 586, y: 210, 'text-anchor': 'end', style: 'font-size:12.5px;fill:var(--hw);font-weight:700', text: 'выход h' }));
    // клик по ленте
    const band = A.s('rect', { x: 10, y: 48, width: 580, height: 24, style: 'fill:transparent;cursor:pointer', tabindex: '0', role: 'button', 'aria-label': 'Лента памяти c' });
    band.addEventListener('click', () => { cur = 'c'; draw(); });
    band.addEventListener('keydown', e => { if (e.key === 'Enter' || e.key === ' ') { e.preventDefault(); cur = 'c'; draw(); } });
    svg.append(band);
    const p = PARTS.find(x => x.id === cur);
    info.innerHTML = `<p><b style="color:var(--${p.c})">${p.t}</b></p><p>${p.d}</p>`;
  };
  draw();
});

/* ================= Диффузия: прямой процесс зашумления ================= */
Atlas.mod('diffusion', () => {
  const A = Atlas;
  const cvs = ['df-x0', 'df-xt', 'df-or'].map(id => A.$('#' + id));
  if (!cvs[0]) return;
  const N = 40, T = 1000;
  const sched = { lin: [], cos: [] };
  { // линейное расписание DDPM: β от 10⁻⁴ до 0,02 при T = 1000 (Ho и др., 2020)
    let a = 1; for (let t = 1; t <= T; t++) { a *= 1 - (1e-4 + (0.02 - 1e-4) * (t - 1) / (T - 1)); sched.lin[t] = a; } sched.lin[0] = 1;
  }
  { // косинусное расписание (Nichol, Dhariwal, 2021): ᾱ_t = f(t)/f(0), f(t) = cos²((t/T + s)/(1 + s) · π/2), s = 0,008; β ≤ 0,999
    const s = 0.008, f = t => Math.pow(Math.cos((t / T + s) / (1 + s) * Math.PI / 2), 2);
    let a = 1; sched.cos[0] = 1;
    for (let t = 1; t <= T; t++) { const b = Math.min(0.999, 1 - (f(t) / f(0)) / (f(t - 1) / f(0))); a *= 1 - b; sched.cos[t] = a; }
  }
  const shapes = {
    circle: (x, y) => (x - 19.5) ** 2 + (y - 19.5) ** 2 < 150,
    ring: (x, y) => { const d = Math.hypot(x - 19.5, y - 19.5); return d > 9 && d < 15; },
    letter: null, smile: null
  };
  const raster = txt => {
    const c = document.createElement('canvas'); c.width = N; c.height = N;
    const g = c.getContext('2d'); g.fillStyle = '#000'; g.fillRect(0, 0, N, N);
    g.fillStyle = '#fff'; g.font = '700 34px ' + A.FONT; g.textAlign = 'center'; g.textBaseline = 'middle'; g.fillText(txt, N / 2, N / 2 + 2);
    const d = g.getImageData(0, 0, N, N).data;
    return Array.from({ length: N * N }, (_, i) => d[i * 4] > 120 ? 1 : -1);
  };
  let x0 = [], eps = [], eta = [], seed = 17;
  const setShape = k => {
    if (k === 'letter') x0 = raster('Я');
    else if (k === 'smile') x0 = raster('☺');
    else x0 = Array.from({ length: N * N }, (_, i) => shapes[k](i % N, Math.floor(i / N)) ? 1 : -1);
  };
  const reseed = () => { const r = A.rng(seed), r2 = A.rng(seed + 101); eps = x0.map(() => A.randn(r)); eta = x0.map(() => A.randn(r2)); };
  const shSel = A.$('#df-shape'), scSel = A.$('#df-sched');
  setShape(shSel.value); reseed();
  const tR = A.range('df-t', v => String(v), () => draw());
  const errR = A.range('df-err', v => v + '%', () => draw());
  const paint = (cv, arr) => {
    cv.width = N; cv.height = N;
    const g = cv.getContext('2d'), im = g.createImageData(N, N);
    if (arr) arr.forEach((v, i) => { const q = Math.round(A.clamp(127 + v * 100, 0, 255)); im.data[i * 4] = q; im.data[i * 4 + 1] = q; im.data[i * 4 + 2] = q; im.data[i * 4 + 3] = 255; });
    g.putImageData(im, 0, 0);
  };
  let chartSt = null;
  const draw = () => {
    const t = tR(), ab = sched[scSel.value][t], sa = Math.sqrt(ab), sn = Math.sqrt(1 - ab), e = errR() / 100;
    const xt = x0.map((v, i) => sa * v + sn * eps[i]);
    // «оракул» знает настоящий шум; ошибку сети имитируем, добавляя к оценке шума независимый шум силой e
    const rec = sa > 1e-4 ? xt.map((v, i) => (v - sn * (eps[i] + e * eta[i])) / sa) : null;
    paint(cvs[0], x0); paint(cvs[1], xt); paint(cvs[2], rec);
    const amp = sa > 1e-4 ? e * sn / sa : Infinity;
    A.clear(A.$('#df-stats')).append(
      A.el('div', { class: 'stat' }, A.el('span', { text: 'ᾱ — доля сигнала (в квадрате)' }), A.el('b', { text: A.fix(ab, 4) })),
      A.el('div', { class: 'stat' }, A.el('span', { text: 'Множитель картинки √ᾱ' }), A.el('b', { text: A.fix(sa, 3) })),
      A.el('div', { class: 'stat' }, A.el('span', { text: 'Множитель шума √(1 − ᾱ)' }), A.el('b', { text: A.fix(sn, 3) })),
      A.el('div', { class: 'stat' }, A.el('span', { text: 'Ошибка восстановления' }), A.el('b', { text: Number.isFinite(amp) ? A.fix(amp, 3) : '∞' })));
    A.$('#df-note').textContent = !rec
      ? 'На последнем шаге от картинки почти ничего не осталось: деление на √ᾱ ≈ 0 невозможно. Поэтому настоящая генерация идёт маленькими шагами, а не одним прыжком.'
      : e > 0 && amp > 0.5
        ? `Даже небольшая ошибка в оценке шума (${errR()}%) на этом шаге умножается на √(1 − ᾱ)/√ᾱ = ${A.fix(sn / sa, 2)} и портит восстановление. Чем больше шума, тем точнее должна угадывать сеть.`
        : 'Если знать добавленный шум, картинку можно восстановить по формуле. Обученная сеть этот шум не знает, а угадывает, и ошибается тем сильнее, чем больше шума.';
    if (chartSt) chartSt.redraw();
  };
  chartSt = A.canvas(A.$('#df-chart'), () => {
    const { ctx, w, h } = chartSt; if (!w) return;
    ctx.clearRect(0, 0, w, h);
    const P = A.plot(ctx, { w, h, xmin: 0, xmax: T, ymin: 0, ymax: 1, yticks: [0, 0.5, 1], yfmt: v => A.fmt(v, 1), xticks: [0, 250, 500, 750, 1000], pad: { l: 30, b: 22 } });
    ['lin', 'cos'].forEach(k => {
      const on = k === scSel.value, a = sched[k];
      const s1 = [], s2 = [];
      for (let t = 0; t <= T; t += 5) { s1.push([P.X(t), P.Y(Math.sqrt(a[t]))]); s2.push([P.X(t), P.Y(Math.sqrt(1 - a[t]))]); }
      A.path(ctx, s1, A.alpha(A.C.mem, on ? 1 : 0.25), on ? 2.4 : 1.4, on ? null : [4, 4]);
      A.path(ctx, s2, A.alpha(A.C.muted, on ? 1 : 0.3), on ? 2 : 1.2, on ? null : [4, 4]);
    });
    const t = tR();
    A.path(ctx, [[P.X(t), P.y0], [P.X(t), P.y0 + P.h]], A.C.hw, 1.5, [3, 3]);
    A.text(ctx, '√ᾱ (картинка)', P.x0 + 6, P.y0 + 12, { size: 11, color: A.C.mem });
    A.text(ctx, '√(1 − ᾱ) (шум)', P.x0 + P.w - 4, P.y0 + 12, { size: 11, color: A.C.muted, align: 'right' });
  });
  shSel.addEventListener('change', () => { setShape(shSel.value); reseed(); draw(); });
  scSel.addEventListener('change', draw);
  A.$('#df-new').addEventListener('click', () => { seed++; reseed(); draw(); });
  draw();
});
