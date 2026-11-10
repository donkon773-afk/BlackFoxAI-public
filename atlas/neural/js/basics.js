/* Основы: живой конвейер, вычисления на обучение, нейрон, обучающаяся сеть, градиентный спуск. */

/* ================= Живой конвейер ================= */
Atlas.mod('pipeline', () => {
  const A = Atlas;
  const box = A.$('#pl-stages'); if (!box) return;
  const vis = A.$('#pl-vis'), txt = A.$('#pl-text');
  const TOK = ['Мозг', ' вычис', 'ляет', ',', ' а', ' нейро', 'сеть'];
  const IDS = [41, 728, 19, 11, 257, 3021, 944];
  const CAND = [[' предсказывает', 3.1], [' считает', 2.5], [' угадывает', 1.9], [' учится', 1.6], [' тоже', 1.0], [' работает', 0.8]];
  const ST = [
    { k: '01 · DATA', t: 'Текст', s: 'строка', c: 'base' },
    { k: '02 · TOKENIZER', t: 'Токены', s: 'T = 7', c: 'inf' },
    { k: '03 · IDS', t: 'Token IDs', s: 'B×T = 1×7', c: 'inf' },
    { k: '04 · LOOKUP', t: 'Эмбеддинги', s: '1×7×4096', c: 'inf' },
    { k: '05 · ×32 LAYERS', t: 'Transformer', s: 'Attention + MLP', c: 'ring' },
    { k: '06 · PROJECTION', t: 'LM Head', s: 'D → |V| = 128 256', c: 'inf' },
    { k: '07 · SOFTMAX', t: 'Вероятности', s: 'Σ p = 1', c: 'inf' },
    { k: '08 · DECODE', t: 'Выбор токена', s: 'T · top-k · top-p', c: 'dec' }
  ];
  const TEXT = [
    '<p><b>Текст.</b> Модель получает обычную строку: системный промпт, историю и вопрос. Пока это символы, с которыми нейросеть работать не умеет.</p><p class="note">Форма: строка из 27 символов.</p>',
    '<p><b>Токенизация.</b> Токенизатор режет текст на частые кусочки. Пробел приклеен к началу следующего слова. «нейросеть» разбита на два токена, потому что целиком она встречалась в обучающих данных реже, чем её части.</p><p class="note">Форма: список из T = 7 токенов.</p>',
    '<p><b>Номера.</b> Каждый токен заменяется своим номером в словаре из 128 256 элементов. Номера условные: у реального токенизатора они другие.</p><p class="note">Форма: B × T = 1 × 7 целых чисел.</p>',
    '<p><b>Эмбеддинги.</b> По каждому номеру из таблицы берётся строка — вектор из 4096 чисел. Теперь у каждого токена есть «координаты смысла». Показаны первые 32 числа каждого вектора.</p><p class="note">Форма: B × T × D = 1 × 7 × 4096 = 28 672 числа.</p>',
    '<p><b>32 Transformer-блока.</b> В каждом блоке attention позволяет токенам обмениваться информацией (матрица слева: кто на кого смотрит, будущее закрыто), а MLP перерабатывает каждый токен отдельно. Форма тензора не меняется, меняется содержание векторов.</p><p class="note">Форма: 1 × 7 × 4096 на входе и выходе каждого блока. Около 8 млрд умножений-сложений на токен.</p>',
    '<p><b>LM Head.</b> Берётся вектор последнего токена («сеть») и умножается на матрицу 4096 × 128 256. Получается оценка (логит) для каждого токена словаря.</p><p class="note">Форма: 1 × 128 256 логитов (показаны 6 крупнейших).</p>',
    '<p><b>Softmax.</b> Логиты превращаются в вероятности: экспонента от каждого, делённая на сумму всех. Большие логиты получают почти всю вероятность.</p><p class="note">Форма: 128 256 вероятностей с суммой 1.</p>',
    '<p><b>Выбор.</b> Сэмплер с учётом температуры и top-p выбирает токен « предсказывает». Он дописывается в текст, его K и V идут в KV-cache, и весь путь повторяется для следующего токена — это авторегрессия.</p><p class="note">Цикл возвращается на этап 04 с одним новым токеном.</p>'
  ];
  let cur = 0, timer = 0;
  const btns = ST.map((s, i) => {
    const b = A.el('button', { type: 'button', 'aria-pressed': 'false', style: `--c:var(--${s.c})` },
      A.el('span', { class: 'k', text: s.k }), A.el('span', { class: 't', text: s.t }), A.el('span', { class: 's', text: s.s }));
    b.addEventListener('click', () => { stop(); show(i); });
    box.append(b);
    return b;
  });
  const heat = (rows, cols, seedBase, cell) => {
    const svg = A.s('svg', { viewBox: `0 0 ${cols * cell + 70} ${rows * cell}`, style: 'width:100%;max-width:520px' });
    for (let r = 0; r < rows; r++) {
      const rnd = A.rng(seedBase + r * 17);
      svg.append(A.s('text', { x: 64, y: r * cell + cell * 0.72, 'text-anchor': 'end', style: 'font-size:11px;fill:var(--muted);font-family:var(--font-mono)', text: TOK[r].replace(' ', '▁') }));
      for (let c = 0; c < cols; c++) {
        const v = Math.tanh(A.randn(rnd) * 0.9);
        svg.append(A.s('rect', { x: 70 + c * cell, y: r * cell + 1, width: cell - 2, height: cell - 2, rx: 2,
          style: `fill:${v > 0 ? 'var(--hw)' : 'var(--inf)'};fill-opacity:${(Math.abs(v) * 0.85 + 0.08).toFixed(2)}` }));
      }
    }
    return svg;
  };
  const chips = (arr, fn) => A.el('div', null, arr.map((t, i) => A.el('span', { class: 'tok' },
    A.el('span', { style: `background:${i % 2 ? 'color-mix(in srgb, var(--inf) 16%, transparent)' : 'color-mix(in srgb, var(--hw) 16%, transparent)'}`, text: fn(t, i) }),
    A.el('span', { text: i }))));
  const bars = (items, fmtv, max) => {
    const wrap = A.el('div', { style: 'display:grid;gap:5px' });
    items.forEach(([t, v]) => wrap.append(A.el('div', { style: 'display:grid;grid-template-columns:120px 1fr 60px;gap:8px;align-items:center;font-size:13px' },
      A.el('span', { class: 'mono', text: t.replace(' ', '▁') }),
      A.el('div', { class: 'bar-track' }, A.el('div', { class: 'bar-fill', style: `width:${Math.max(2, v / max * 100)}%` })),
      A.el('span', { class: 'mono', style: 'text-align:right', text: fmtv(v) }))));
    return wrap;
  };
  const probs = () => { const e = CAND.map(([, z]) => Math.exp(z)); const s = e.reduce((a, b) => a + b, 0) * 1.35; return CAND.map(([t], i) => [t, e[i] / s]); };
  const show = i => {
    cur = i;
    btns.forEach((b, j) => b.setAttribute('aria-pressed', String(j === i)));
    A.clear(vis);
    if (i === 0) vis.append(A.el('p', { class: 'mono', style: 'font-size:22px;margin:8px 0', text: '«Мозг вычисляет, а нейросеть»' }));
    if (i === 1) vis.append(chips(TOK, t => t.replace(' ', '▁')));
    if (i === 2) vis.append(chips(IDS, t => String(t)));
    if (i === 3) vis.append(heat(7, 32, 101, 14));
    if (i === 4) {
      const n = 7, c = 30, svg = A.s('svg', { viewBox: `0 0 ${n * c + 80} ${n * c + 10}`, style: 'width:100%;max-width:330px' });
      const r = A.rng(7);
      for (let q = 0; q < n; q++) {
        svg.append(A.s('text', { x: 72, y: q * c + c * 0.66, 'text-anchor': 'end', style: 'font-size:11px;fill:var(--muted);font-family:var(--font-mono)', text: TOK[q].replace(' ', '▁') }));
        const w = []; for (let k = 0; k <= q; k++) w.push(Math.exp((k === 0 ? 1.2 : 0) + (k === q - 1 ? 1.5 : 0) + r() * 1.4));
        const s = w.reduce((a, b) => a + b, 0);
        for (let k = 0; k < n; k++) svg.append(A.s('rect', { x: 80 + k * c, y: q * c, width: c - 3, height: c - 3, rx: 4,
          style: k <= q ? `fill:var(--ring);fill-opacity:${(0.12 + 0.88 * w[k] / s).toFixed(2)}` : 'fill:var(--sunken)' }));
      }
      vis.append(svg, A.el('p', { class: 'note', text: 'Матрица внимания одной головы: строка — кто смотрит, столбец — на кого. Серые клетки — закрытое маской будущее.' }));
    }
    if (i === 5) vis.append(bars(CAND, v => A.fix(v, 1), 3.4));
    if (i === 6) vis.append(bars(probs(), v => A.fix(v * 100, 1) + '%', 0.5), A.el('p', { class: 'note', text: 'Оставшиеся ≈26% вероятности распределены по остальным 128 250 токенам.' }));
    if (i === 7) vis.append(A.el('p', { class: 'mono', style: 'font-size:20px;margin:8px 0' }, '«Мозг вычисляет, а нейросеть', A.el('b', { style: 'color:var(--dec)', text: ' предсказывает' }), '»'),
      A.el('p', { class: 'note', text: '↺ новый токен → снова этап 04, K и V прошлых токенов берутся из кэша' }));
    txt.innerHTML = TEXT[i];
  };
  const stop = () => { clearInterval(timer); timer = 0; A.$('#pl-play').textContent = '▶ Пройти путь'; };
  A.$('#pl-play').addEventListener('click', () => {
    if (timer) { stop(); return; }
    if (cur === ST.length - 1) show(0);
    A.$('#pl-play').textContent = '⏸ Пауза';
    timer = setInterval(() => { if (cur >= ST.length - 1) { stop(); return; } show(cur + 1); }, 2600);
  });
  A.$('#pl-prev').addEventListener('click', () => { stop(); show(Math.max(0, cur - 1)); });
  A.$('#pl-next').addEventListener('click', () => { stop(); show(Math.min(ST.length - 1, cur + 1)); });
  show(3);
});

/* ================= Вычисления на обучение ================= */
Atlas.mod('compute', () => {
  const A = Atlas;
  const cv = A.$('#compute-chart'); if (!cv) return;
  const D = [
    { n: 'Transformer (big)', y: 2017.5, p: 213e6, d: null, c: 2.3e19, rep: true, src: 'Vaswani et al., 2017, табл. 2' },
    { n: 'GPT-3 175B', y: 2020.4, p: 175e9, d: 300e9, c: 3.14e23, rep: true, src: 'Brown et al., 2020, прил. D' },
    { n: 'Chinchilla 70B', y: 2022.2, p: 70e9, d: 1.4e12, c: 5.76e23, rep: true, src: 'Hoffmann et al., 2022' },
    { n: 'Llama 2 70B', y: 2023.5, p: 70e9, d: 2e12, c: 6 * 70e9 * 2e12, rep: false, src: 'оценка 6·N·D по Touvron et al., 2023' },
    { n: 'Llama 3 8B', y: 2024.3, p: 8e9, d: 15e12, c: 6 * 8e9 * 15e12, rep: false, src: 'оценка 6·N·D по Llama 3, 2024' },
    { n: 'Llama 3 70B', y: 2024.3, p: 70e9, d: 15e12, c: 6 * 70e9 * 15e12, rep: false, src: 'оценка 6·N·D по Llama 3, 2024' },
    { n: 'Llama 3.1 405B', y: 2024.55, p: 405e9, d: 15.6e12, c: 3.8e25, rep: true, src: 'Llama 3, 2024 (указано авторами)' },
    { n: 'DeepSeek-V3 (37B акт.)', y: 2024.95, p: 671e9, d: 14.8e12, c: 6 * 37e9 * 14.8e12, rep: false, src: 'оценка 6·N_акт·D по DeepSeek-AI, 2024' }
  ];
  const tb = A.$('#compute-table tbody');
  D.forEach(m => tb.append(A.el('tr', null,
    A.el('td', { text: m.n }), A.el('td', { text: String(Math.floor(m.y)) }),
    A.el('td', { class: 'num', text: A.big(m.p) }), A.el('td', { class: 'num', text: m.d ? A.big(m.d) : '—' }),
    A.el('td', { class: 'num', text: A.sci(m.c) }), A.el('td', { class: 'small', text: m.src }))));
  const LABEL_DY = { 'Llama 3 8B': 16, 'Llama 3 70B': -12, 'Llama 3.1 405B': -12, 'DeepSeek-V3 (37B акт.)': 18, 'Llama 2 70B': -12, 'Chinchilla 70B': 16 };
  const st = A.canvas(cv, () => {
    const { ctx, w, h } = st; const C = A.C;
    ctx.clearRect(0, 0, w, h);
    const P = A.plot(ctx, { w, h, xmin: 2016.8, xmax: 2025.6, ymin: 1e18, ymax: 1e26, ylog: true,
      yticks: [1e18, 1e19, 1e20, 1e21, 1e22, 1e23, 1e24, 1e25, 1e26], yfmt: v => '10' + A.sup(Math.round(Math.log10(v))),
      xticks: [2017, 2018, 2019, 2020, 2021, 2022, 2023, 2024, 2025], xfmt: v => String(v), pad: { l: 44, b: 24 } });
    const pts = D.map(m => [P.X(m.y), P.Y(m.c)]);
    A.path(ctx, pts, A.alpha(C.base, 0.35), 1.5, [4, 4]);
    D.forEach((m, i) => {
      const [x, y] = pts[i];
      A.dot(ctx, x, y, 6, m.rep ? C.train : C.surface, C.train, 2.5);
      const right = x < P.x0 + P.w * 0.72;
      A.text(ctx, m.n, x + (right ? 10 : -10), y + (LABEL_DY[m.n] || -10), { align: right ? 'left' : 'right', size: 12, weight: 600, color: C.ink, halo: C.surface });
    });
    A.text(ctx, 'FLOP', P.x0 + 4, P.y0 + 10, { size: 11, color: C.muted });
  });
});

/* ================= Нейрон ================= */
Atlas.mod('neuron', () => {
  const A = Atlas;
  const box = A.$('#nr-ctrls'); if (!box) return;
  const V = { x1: 1, x2: 0.5, x3: -1.2, w1: 0.8, w2: -1.5, w3: -0.6, b: 0.2 };
  const LBL = { x1: 'Вход x₁', x2: 'Вход x₂', x3: 'Вход x₃', w1: 'Вес w₁', w2: 'Вес w₂', w3: 'Вес w₃', b: 'Смещение b' };
  const ACT = {
    relu: { n: 'ReLU', f: z => Math.max(0, z), y: [-1, 4], note: 'ReLU пропускает положительные значения без изменений и обнуляет отрицательные. Простая, быстрая, но «мёртвые» нейроны с отрицательным входом не получают градиента.' },
    gelu: { n: 'GELU', f: z => 0.5 * z * (1 + Math.tanh(Math.sqrt(2 / Math.PI) * (z + 0.044715 * z * z * z))), y: [-1, 4], note: 'GELU — гладкая версия ReLU: небольшие отрицательные значения слегка пропускаются. Использовалась в BERT и GPT-2.' },
    silu: { n: 'SiLU', f: z => z / (1 + Math.exp(-z)), y: [-1, 4], note: 'SiLU (Swish) = z·σ(z). Именно она стоит в «вентиле» SwiGLU внутри Llama, Mistral, Qwen.' },
    sigmoid: { n: 'Сигмоида', f: z => 1 / (1 + Math.exp(-z)), y: [-0.2, 1.2], note: 'Сигмоида сжимает любое число в диапазон (0; 1). Удобна для вероятности и для «вентилей», но на краях почти плоская, и градиент затухает.' },
    tanh: { n: 'tanh', f: Math.tanh, y: [-1.2, 1.2], note: 'tanh сжимает в (−1; 1) и симметрична относительно нуля. Классика рекуррентных сетей.' },
    lin: { n: 'Без активации', f: z => z, y: [-4, 4], note: 'Без нелинейности нейрон — просто взвешенная сумма. Сеть из таких нейронов, сколько слоёв ни ставь, равна одному линейному слою.' }
  };
  let act = 'relu';
  Object.keys(V).forEach(k => {
    const c = A.el('div', { class: 'ctrl' },
      A.el('label', { for: 'nr-' + k }, LBL[k], A.el('output', { id: 'nr-' + k + '-o' })),
      A.el('input', { type: 'range', id: 'nr-' + k, min: -2, max: 2, step: 0.05, value: V[k] }));
    box.append(c);
    A.range('nr-' + k, v => A.fix(v, 2), v => { V[k] = v; draw(); });
  });
  const sel = A.el('select', { id: 'nr-act', 'aria-label': 'Функция активации' }, Object.entries(ACT).map(([k, a]) => A.el('option', { value: k, text: a.n })));
  box.append(A.el('div', { class: 'ctrl' }, A.el('span', { class: 'lbl', text: 'Активация f' }), sel));
  sel.addEventListener('change', () => { act = sel.value; draw(); });
  const svg = A.$('#nr-svg'), plot = A.$('#nr-plot');
  const draw = () => {
    const xs = [V.x1, V.x2, V.x3], ws = [V.w1, V.w2, V.w3];
    const z = xs[0] * ws[0] + xs[1] * ws[1] + xs[2] * ws[2] + V.b;
    const a = ACT[act], y = a.f(z);
    A.clear(svg);
    const ys = [60, 150, 240], nx = 340, ny = 150;
    ys.forEach((yy, i) => {
      const w = ws[i], col = w >= 0 ? 'var(--inf)' : 'var(--dec)';
      svg.append(A.s('line', { x1: 102, y1: yy, x2: nx - 58, y2: ny, style: `stroke:${col};stroke-width:${(1 + Math.abs(w) * 4).toFixed(1)};stroke-opacity:.8` }));
      const mx = (102 + nx - 58) / 2, my = (yy + ny) / 2;
      svg.append(A.s('text', { x: mx, y: my - 8, 'text-anchor': 'middle', style: `font-size:13px;font-family:var(--font-mono);fill:${col};paint-order:stroke;stroke:var(--surface);stroke-width:4px`, text: `w${'₁₂₃'[i]}=${A.fix(w, 2)}` }));
      svg.append(A.s('circle', { cx: 76, cy: yy, r: 26, style: 'fill:var(--surface);stroke:var(--ink);stroke-width:2' }));
      svg.append(A.s('text', { x: 76, y: yy + 5, 'text-anchor': 'middle', style: 'font-size:14px;font-family:var(--font-mono);fill:var(--ink)', text: A.fix(xs[i], 2) }));
      svg.append(A.s('text', { x: 36, y: yy + 5, 'text-anchor': 'end', style: 'font-size:13px;fill:var(--muted)', text: `x${'₁₂₃'[i]}` }));
    });
    svg.append(A.s('circle', { cx: nx, cy: ny, r: 58, style: 'fill:var(--surface-2);stroke:var(--ink);stroke-width:2.5' }));
    svg.append(A.s('text', { x: nx, y: ny - 12, 'text-anchor': 'middle', style: 'font-size:16px;font-weight:700;fill:var(--ink)', text: 'Σ + b' }));
    svg.append(A.s('text', { x: nx, y: ny + 14, 'text-anchor': 'middle', style: 'font-size:14px;font-family:var(--font-mono);fill:var(--ink)', text: 'z=' + A.fix(z, 2) }));
    svg.append(A.s('text', { x: nx, y: ny + 90, 'text-anchor': 'middle', style: 'font-size:12px;fill:var(--muted)', text: 'b = ' + A.fix(V.b, 2) }));
    svg.append(A.s('line', { x1: nx + 58, y1: ny, x2: 446, y2: ny, style: 'stroke:var(--ink);stroke-width:2' }));
    svg.append(A.s('rect', { x: 446, y: ny - 22, width: 50, height: 44, rx: 8, style: 'fill:var(--surface);stroke:var(--ring);stroke-width:2.5' }));
    svg.append(A.s('text', { x: 471, y: ny + 6, 'text-anchor': 'middle', style: 'font-size:17px;font-style:italic;fill:var(--ring);font-weight:700', text: 'f' }));
    svg.append(A.s('text', { x: 471, y: ny - 32, 'text-anchor': 'middle', style: 'font-size:11.5px;fill:var(--muted)', text: a.n }));
    svg.append(A.s('line', { x1: 496, y1: ny, x2: 534, y2: ny, style: 'stroke:var(--ink);stroke-width:2' }));
    svg.append(A.s('circle', { cx: 568, cy: ny, r: 32, style: 'fill:var(--ink)' }));
    svg.append(A.s('text', { x: 568, y: ny + 5, 'text-anchor': 'middle', style: 'font-size:14px;font-family:var(--font-mono);fill:var(--bg);font-weight:600', text: A.fix(y, 2) }));
    svg.append(A.s('text', { x: 568, y: ny + 52, 'text-anchor': 'middle', style: 'font-size:13px;fill:var(--muted)', text: 'выход y' }));
    // график активации
    A.clear(plot);
    const L = 34, R = 310, T = 12, B = 200, [y0, y1] = a.y;
    const X = v => L + (v + 4) / 8 * (R - L), Y = v => B - (v - y0) / (y1 - y0) * (B - T);
    [-4, -2, 0, 2, 4].forEach(v => { plot.append(A.s('line', { x1: X(v), y1: T, x2: X(v), y2: B, style: 'stroke:var(--rule)' })); plot.append(A.s('text', { x: X(v), y: B + 16, 'text-anchor': 'middle', style: 'font-size:11px;fill:var(--muted)', text: v })); });
    [y0, 0, y1].forEach(v => { plot.append(A.s('line', { x1: L, y1: Y(v), x2: R, y2: Y(v), style: `stroke:${v === 0 ? 'var(--rule-strong)' : 'var(--rule)'}` })); plot.append(A.s('text', { x: L - 6, y: Y(v) + 4, 'text-anchor': 'end', style: 'font-size:11px;fill:var(--muted)', text: A.fmt(v, 1) })); });
    let d = '';
    for (let i = 0; i <= 160; i++) { const v = -4 + i / 20; const fy = A.clamp(a.f(v), y0, y1); d += (i ? 'L' : 'M') + X(v).toFixed(1) + ',' + Y(fy).toFixed(1); }
    plot.append(A.s('path', { d, style: 'fill:none;stroke:var(--ring);stroke-width:2.5' }));
    const zc = A.clamp(z, -4, 4);
    plot.append(A.s('line', { x1: X(zc), y1: B, x2: X(zc), y2: Y(A.clamp(a.f(zc), y0, y1)), style: 'stroke:var(--ink);stroke-dasharray:3 3' }));
    plot.append(A.s('circle', { cx: X(zc), cy: Y(A.clamp(a.f(zc), y0, y1)), r: 6, style: 'fill:var(--ink);stroke:var(--surface);stroke-width:2' }));
    plot.append(A.s('text', { x: R, y: T + 12, 'text-anchor': 'end', style: 'font-size:12px;fill:var(--ink);font-weight:600', text: a.n + '(z)' }));
    A.$('#nr-actnote').textContent = a.note;
    const term = (w, x) => `${w < 0 ? '(' + A.fix(w, 2) + ')' : A.fix(w, 2)}·${x < 0 ? '(' + A.fix(x, 2) + ')' : A.fix(x, 2)}`;
    A.$('#nr-formula').innerHTML = `z = ${term(ws[0], xs[0])} + ${term(ws[1], xs[1])} + ${term(ws[2], xs[2])} + ${V.b < 0 ? '(' + A.fix(V.b, 2) + ')' : A.fix(V.b, 2)} = <b>${A.fix(z, 3)}</b>;&nbsp;&nbsp; y = ${a.n}(${A.fix(z, 3)}) = <b>${A.fix(y, 3)}</b>`;
  };
  draw();
});

/* ================= Обучающаяся сеть ================= */
Atlas.mod('playground', () => {
  const A = Atlas;
  const fieldCv = A.$('#pg-field'); if (!fieldCv) return;
  const cfg = { data: 'circle', layers: 2, width: 6, act: 'tanh', opt: 'adam', lr: Math.pow(10, -1.52) };
  let data = [], net = null, epoch = 0, hist = [], last = { loss: NaN, acc: NaN }, seed = 3;

  const makeData = (kind, s) => {
    const r = A.rng(s), pts = [];
    if (kind === 'circle') { while (pts.length < 200) { const x = r() * 2 - 1, y = r() * 2 - 1, rad = Math.hypot(x, y); if (Math.abs(rad - 0.55) < 0.06) continue; pts.push([x, y, rad < 0.55 ? 1 : 0]); } }
    else if (kind === 'xor') { while (pts.length < 200) { const x = r() * 2 - 1, y = r() * 2 - 1; if (Math.abs(x) < 0.08 || Math.abs(y) < 0.08) continue; pts.push([x, y, x * y > 0 ? 1 : 0]); } }
    else { for (let i = 0; i < 100; i++) { const t = i / 100, rr = 0.08 + t * 0.85, th = t * 3.2 * Math.PI; for (const c of [0, 1]) { const a = th + c * Math.PI; pts.push([rr * Math.sin(a) + (r() - 0.5) * 0.06, rr * Math.cos(a) + (r() - 0.5) * 0.06, c]); } } }
    return pts;
  };
  const makeNet = () => {
    const r = A.rng(seed * 7919 + 13);
    const sizes = [2].concat(Array(cfg.layers).fill(cfg.width), [1]);
    const L = [];
    for (let l = 0; l < sizes.length - 1; l++) {
      const nin = sizes[l], nout = sizes[l + 1], n = nin * nout;
      const sc = (cfg.act === 'relu' && l < sizes.length - 2) ? Math.sqrt(2 / nin) : Math.sqrt(1 / nin);
      const W = new Float64Array(n); for (let k = 0; k < n; k++) W[k] = A.randn(r) * sc;
      L.push({ W, b: new Float64Array(nout), gW: new Float64Array(n), gb: new Float64Array(nout), mW: new Float64Array(n), vW: new Float64Array(n), mb: new Float64Array(nout), vb: new Float64Array(nout) });
    }
    return { sizes, L, t: 0 };
  };
  const actf = z => cfg.act === 'relu' ? (z > 0 ? z : 0) : Math.tanh(z);
  const dact = (z, a) => cfg.act === 'relu' ? (z > 0 ? 1 : 0) : 1 - a * a;
  const forward = (x, y, keep) => {
    let a = new Float64Array([x, y]);
    const as = [a], zs = [];
    for (let l = 0; l < net.L.length; l++) {
      const Ly = net.L[l], nin = net.sizes[l], nout = net.sizes[l + 1], last_ = l === net.L.length - 1;
      const z = new Float64Array(nout), an = new Float64Array(nout);
      for (let j = 0; j < nout; j++) {
        let s = Ly.b[j];
        for (let i = 0; i < nin; i++) s += Ly.W[j * nin + i] * a[i];
        z[j] = s; an[j] = last_ ? 1 / (1 + Math.exp(-s)) : actf(s);
      }
      if (keep) { zs.push(z); as.push(an); }
      a = an;
    }
    return keep ? { as, zs } : a[0];
  };
  const trainEpoch = () => {
    net.L.forEach(Ly => { Ly.gW.fill(0); Ly.gb.fill(0); });
    let loss = 0, ok = 0;
    for (const [x, y, lab] of data) {
      const { as, zs } = forward(x, y, true);
      const p = as[as.length - 1][0], pc = Math.min(1 - 1e-7, Math.max(1e-7, p));
      loss += -(lab * Math.log(pc) + (1 - lab) * Math.log(1 - pc));
      if ((p > 0.5) === (lab === 1)) ok++;
      let delta = new Float64Array([p - lab]);
      for (let l = net.L.length - 1; l >= 0; l--) {
        const Ly = net.L[l], nin = net.sizes[l], nout = net.sizes[l + 1], ain = as[l];
        for (let j = 0; j < nout; j++) { Ly.gb[j] += delta[j]; for (let i = 0; i < nin; i++) Ly.gW[j * nin + i] += delta[j] * ain[i]; }
        if (l > 0) {
          const nd = new Float64Array(nin);
          for (let i = 0; i < nin; i++) { let s = 0; for (let j = 0; j < nout; j++) s += Ly.W[j * nin + i] * delta[j]; nd[i] = s * dact(zs[l - 1][i], as[l][i]); }
          delta = nd;
        }
      }
    }
    const n = data.length; net.t++;
    const lr = cfg.lr, b1 = 0.9, b2 = 0.999, c1 = 1 - Math.pow(b1, net.t), c2 = 1 - Math.pow(b2, net.t);
    const upd = (P, G, M, Vv) => {
      for (let k = 0; k < P.length; k++) {
        const g = G[k] / n;
        if (cfg.opt === 'adam') { M[k] = b1 * M[k] + (1 - b1) * g; Vv[k] = b2 * Vv[k] + (1 - b2) * g * g; P[k] -= lr * (M[k] / c1) / (Math.sqrt(Vv[k] / c2) + 1e-8); }
        else P[k] -= lr * g;
      }
    };
    net.L.forEach(Ly => { upd(Ly.W, Ly.gW, Ly.mW, Ly.vW); upd(Ly.b, Ly.gb, Ly.mb, Ly.vb); });
    epoch++;
    return { loss: loss / n, acc: ok / n };
  };

  const fieldSt = A.canvas(fieldCv, () => drawField());
  const netSt = A.canvas(A.$('#pg-net'), () => drawNet());
  const curveSt = A.canvas(A.$('#pg-curve'), () => drawCurve());
  const G = 46;
  function drawField() {
    const { ctx, w, h } = fieldSt; if (!w || !net) return;
    const C = A.C, cw = w / G, ch = h / G;
    for (let gy = 0; gy < G; gy++) for (let gx = 0; gx < G; gx++) {
      const x = (gx + 0.5) / G * 2 - 1, y = 1 - (gy + 0.5) / G * 2;
      const p = forward(x, y, false), conf = Math.abs(p - 0.5) * 2;
      ctx.fillStyle = A.mix(C.surface, p > 0.5 ? C.inf : C.hw, 0.08 + conf * 0.5);
      ctx.fillRect(gx * cw, gy * ch, cw + 1, ch + 1);
    }
    data.forEach(([x, y, lab]) => A.dot(ctx, (x + 1) / 2 * w, (1 - y) / 2 * h, 4.2, lab ? C.inf : C.hw, C.surface, 1.5));
  }
  function drawNet() {
    const { ctx, w, h } = netSt; if (!w || !net) return;
    const C = A.C; ctx.clearRect(0, 0, w, h);
    const cols = net.sizes.length, pos = net.sizes.map((n, l) => Array.from({ length: n }, (_, i) => [24 + l * (w - 48) / (cols - 1), h / 2 + (i - (n - 1) / 2) * Math.min(24, (h - 24) / Math.max(1, n - 1))]));
    net.L.forEach((Ly, l) => {
      const nin = net.sizes[l];
      for (let j = 0; j < net.sizes[l + 1]; j++) for (let i = 0; i < nin; i++) {
        const wv = Ly.W[j * nin + i];
        ctx.strokeStyle = A.alpha(wv >= 0 ? C.inf : C.dec, 0.25 + Math.min(0.6, Math.abs(wv) * 0.25));
        ctx.lineWidth = 0.5 + Math.min(4, Math.abs(wv) * 1.4);
        ctx.beginPath(); ctx.moveTo(pos[l][i][0], pos[l][i][1]); ctx.lineTo(pos[l + 1][j][0], pos[l + 1][j][1]); ctx.stroke();
      }
    });
    pos.forEach((col, l) => col.forEach(([x, y]) => A.dot(ctx, x, y, 6, l === 0 || l === cols - 1 ? C.ink : C.surface, C.ink, 1.5)));
    A.text(ctx, 'x, y', 24, h - 2, { align: 'center', size: 10.5, color: C.muted });
    A.text(ctx, 'p', w - 24, h - 2, { align: 'center', size: 10.5, color: C.muted });
  }
  function drawCurve() {
    const { ctx, w, h } = curveSt; if (!w) return;
    ctx.clearRect(0, 0, w, h);
    const maxE = Math.max(50, epoch), maxL = Math.max(0.8, ...hist.map(p => p[1]).slice(0, 20));
    const P = A.plot(ctx, { w, h, xmin: 0, xmax: maxE, ymin: 0, ymax: maxL, yticks: [0, maxL / 2, maxL], yfmt: v => A.fix(v, 2), xticks: [0, Math.round(maxE / 2), maxE], xfmt: v => A.int(v), pad: { l: 40, b: 22, t: 6 } });
    A.path(ctx, hist.map(([e, l]) => [P.X(e), P.Y(Math.min(maxL, l))]), A.C.base, 2);
  }
  const stats = () => {
    A.$('#pg-epoch').textContent = A.int(epoch);
    A.$('#pg-loss').textContent = Number.isFinite(last.loss) ? A.fix(last.loss, 3) : '—';
    A.$('#pg-acc').textContent = Number.isFinite(last.acc) ? A.fmt(last.acc * 100, 0) + '%' : '—';
    A.$('#pg-params').textContent = A.int(net.L.reduce((s, Ly) => s + Ly.W.length + Ly.b.length, 0));
  };
  const redraw = () => { drawField(); drawNet(); drawCurve(); stats(); };
  const reset = (newData) => {
    if (newData) data = makeData(cfg.data, seed);
    net = makeNet(); epoch = 0; hist = [];
    last = { loss: NaN, acc: NaN };
    redraw();
  };
  const runBtn = A.$('#pg-run');
  const setBtn = on => { runBtn.textContent = on ? '⏸ Пауза' : '▶ Учить'; };
  const step = n => {
    for (let i = 0; i < n; i++) { last = trainEpoch(); if (epoch % 2 === 0 || n === 1) hist.push([epoch, last.loss]); }
    if (hist.length > 1500) hist = hist.filter((_, i) => i % 2 === 0);
    redraw();
  };
  const loop = A.loop(fieldCv, () => {
    step(cfg.data === 'spiral' ? 6 : 4);
    if (epoch >= 4000 || last.loss < 0.008) { setBtn(false); return false; }
  }, { autostart: !A.reduced });
  setBtn(loop.running);
  runBtn.addEventListener('click', () => {
    if (!loop.running && (epoch >= 4000 || last.loss < 0.008)) reset(false);
    setBtn(loop.toggle());
  });
  A.$('#pg-step').addEventListener('click', () => { loop.stop(); setBtn(false); step(1); });
  A.$('#pg-reset').addEventListener('click', () => { seed++; reset(false); if (!loop.running) { loop.start(); setBtn(true); } });
  const restart = nd => { reset(nd); if (!loop.running) { loop.start(); setBtn(true); } };
  A.$('#pg-data').addEventListener('change', e => { cfg.data = e.target.value; restart(true); });
  A.$('#pg-act').addEventListener('change', e => { cfg.act = e.target.value; restart(false); });
  const lrGet = A.range('pg-lr', v => A.fmt(Math.pow(10, v), Math.pow(10, v) < 0.01 ? 4 : 3), v => { cfg.lr = Math.pow(10, v); });
  A.$('#pg-opt').addEventListener('change', e => { cfg.opt = e.target.value; lrGet.set(cfg.opt === 'adam' ? -1.52 : -0.3); cfg.lr = Math.pow(10, lrGet()); restart(false); });
  A.range('pg-layers', v => String(v), v => { cfg.layers = v; restart(false); });
  A.range('pg-width', v => String(v), v => { cfg.width = v; restart(false); });
  reset(true);
});

/* ================= Градиентный спуск ================= */
Atlas.mod('descent', () => {
  const A = Atlas;
  const cv = A.$('#gd-canvas'); if (!cv) return;
  const XR = [-2.2, 2.2], YR = [-0.9, 2.62];
  const f = (x, y) => (1 - x) * (1 - x) + 5 * (y - x * x) * (y - x * x);
  const grad = (x, y) => [-2 * (1 - x) - 20 * x * (y - x * x), 10 * (y - x * x)];
  const lr = A.range('gd-lr', v => A.fix(v, 4), () => {});
  const lra = A.range('gd-lra', v => A.fix(v, 3), () => {});
  const noiseEl = A.$('#gd-noise');
  const OPT = [{ n: 'SGD', c: 'inf' }, { n: 'Momentum', c: 'train' }, { n: 'Adam', c: 'hw' }];
  let start = [-1.6, 2.4], S = [], bg = null, rnd = A.rng(5);
  const init = () => {
    rnd = A.rng(5);
    S = OPT.map(o => ({ o, x: start[0], y: start[1], v: [0, 0], m: [0, 0], s: [0, 0], t: 0, path: [[start[0], start[1]]], steps: 0, state: 'идёт' }));
  };
  const stepAll = () => {
    const noise = noiseEl.checked;
    S.forEach(st => {
      if (st.state !== 'идёт') return;
      let [gx, gy] = grad(st.x, st.y);
      if (noise) { const sc = 1 + Math.hypot(gx, gy) * 0.5; gx += A.randn(rnd) * sc; gy += A.randn(rnd) * sc; }
      if (st.o.n === 'SGD') { st.x -= lr() * gx; st.y -= lr() * gy; }
      else if (st.o.n === 'Momentum') { st.v[0] = 0.9 * st.v[0] + gx; st.v[1] = 0.9 * st.v[1] + gy; st.x -= lr() * st.v[0]; st.y -= lr() * st.v[1]; }
      else {
        st.t++; const b1 = 0.9, b2 = 0.999;
        st.m[0] = b1 * st.m[0] + (1 - b1) * gx; st.m[1] = b1 * st.m[1] + (1 - b1) * gy;
        st.s[0] = b2 * st.s[0] + (1 - b2) * gx * gx; st.s[1] = b2 * st.s[1] + (1 - b2) * gy * gy;
        const c1 = 1 - Math.pow(b1, st.t), c2 = 1 - Math.pow(b2, st.t);
        st.x -= lra() * (st.m[0] / c1) / (Math.sqrt(st.s[0] / c2) + 1e-8);
        st.y -= lra() * (st.m[1] / c1) / (Math.sqrt(st.s[1] / c2) + 1e-8);
      }
      st.steps++;
      if (!Number.isFinite(st.x) || Math.abs(st.x) > 50 || Math.abs(st.y) > 50) { st.state = 'разошёлся'; return; }
      if (st.steps % 2 === 0) st.path.push([st.x, st.y]);
      if (!noise && f(st.x, st.y) < 1e-4) { st.state = 'в минимуме'; st.path.push([st.x, st.y]); }
      else if (st.steps >= 3000) st.state = 'лимит шагов';
    });
  };
  const toPx = (x, y, w, h) => [(x - XR[0]) / (XR[1] - XR[0]) * w, (YR[1] - y) / (YR[1] - YR[0]) * h];
  const makeBg = (w, h) => {
    const C = A.C, dpr = Math.min(2, window.devicePixelRatio || 1);
    const oc = document.createElement('canvas'); oc.width = Math.round(w * dpr); oc.height = Math.round(h * dpr);
    const o = oc.getContext('2d'); const img = o.createImageData(oc.width, oc.height);
    const s = A.rgb(C.surface), m = A.rgb(C.mem), r = A.rgb(C.ruleStrong), vmax = Math.log(1 + f(-2.2, -0.9));
    for (let py = 0; py < oc.height; py++) for (let px = 0; px < oc.width; px++) {
      const x = XR[0] + px / oc.width * (XR[1] - XR[0]), y = YR[1] - py / oc.height * (YR[1] - YR[0]);
      const v = Math.log(1 + f(x, y)) / vmax, t = 0.06 + 0.62 * Math.pow(1 - Math.min(1, v), 2.2);
      const band = (v * 14) % 1, line = band < 0.05;
      const k = (py * oc.width + px) * 4;
      for (let c = 0; c < 3; c++) img.data[k + c] = line ? Math.round(s[c] + (r[c] - s[c]) * 0.7) : Math.round(s[c] + (m[c] - s[c]) * t);
      img.data[k + 3] = 255;
    }
    o.putImageData(img, 0, 0);
    return oc;
  };
  const leg = A.$('#gd-legend');
  const legend = () => {
    A.clear(leg);
    S.forEach(s => leg.append(A.el('div', { class: 'card', style: `padding:10px 12px;border-color:var(--${s.o.c})` },
      A.el('h4', { style: `color:var(--${s.o.c});margin:0 0 2px` }, s.o.n),
      A.el('div', { class: 'mono small' }, `шагов: ${A.int(s.steps)} · loss: ${Number.isFinite(s.x) ? A.fix(f(s.x, s.y), 4) : '—'}`),
      A.el('div', { class: 'small muted', text: s.state }))));
    leg.append(A.el('p', { class: 'note', text: 'Функция Розенброка: f(x, y) = (1 − x)² + 5·(y − x²)². Минимум f = 0 в точке (1; 1).' }));
  };
  const st = A.canvas(cv, () => { bg = null; draw(); });
  function draw() {
    const { ctx, w, h } = st; if (!w) return;
    const C = A.C;
    if (!bg || bg.w !== w) { bg = { w, img: makeBg(w, h) }; }
    ctx.drawImage(bg.img, 0, 0, w, h);
    const [mx, my] = toPx(1, 1, w, h);
    ctx.strokeStyle = C.ink; ctx.lineWidth = 2.5;
    ctx.beginPath(); ctx.moveTo(mx - 7, my - 7); ctx.lineTo(mx + 7, my + 7); ctx.moveTo(mx + 7, my - 7); ctx.lineTo(mx - 7, my + 7); ctx.stroke();
    S.forEach(s => {
      const col = C[s.o.c];
      A.path(ctx, s.path.map(p => toPx(p[0], p[1], w, h)), col, 2.2);
      const [x, y] = toPx(s.x, s.y, w, h);
      A.dot(ctx, A.clamp(x, 0, w), A.clamp(y, 0, h), 6, col, C.surface, 2);
    });
    const [sx, sy] = toPx(start[0], start[1], w, h);
    A.dot(ctx, sx, sy, 5, C.surface, C.ink, 2);
    A.text(ctx, 'старт', sx + 9, sy - 8, { size: 12, weight: 600, color: C.ink, halo: C.surface });
    legend();
  }
  const runBtn = A.$('#gd-run');
  const loop = A.loop(cv, () => {
    for (let i = 0; i < 6; i++) stepAll();
    draw();
    if (S.every(s => s.state !== 'идёт')) { runBtn.textContent = '▶ Запустить'; return false; }
  }, { autostart: !A.reduced });
  runBtn.textContent = loop.running ? '⏸ Пауза' : '▶ Запустить';
  runBtn.addEventListener('click', () => {
    if (!loop.running && S.every(s => s.state !== 'идёт')) init();
    runBtn.textContent = loop.toggle() ? '⏸ Пауза' : '▶ Запустить';
  });
  A.$('#gd-reset').addEventListener('click', () => { init(); draw(); });
  cv.addEventListener('click', e => {
    const r = cv.getBoundingClientRect();
    start = [XR[0] + (e.clientX - r.left) / r.width * (XR[1] - XR[0]), YR[1] - (e.clientY - r.top) / r.height * (YR[1] - YR[0])];
    init(); draw();
    if (!loop.running) { loop.start(); runBtn.textContent = '⏸ Пауза'; }
  });
  init(); draw();
});
