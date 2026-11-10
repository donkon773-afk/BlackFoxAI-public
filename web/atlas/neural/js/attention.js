/* Attention: головы внимания, расчёт по шагам, GQA; Transformer-блок. */

/* ================= Головы внимания ================= */
Atlas.mod('attn-heads', () => {
  const A = Atlas;
  const arcs = A.$('#at-arcs'); if (!arcs) return;
  const T = ['Кошка', 'не', 'перешла', 'дорогу', ',', 'потому', 'что', 'она', 'устала'];
  const n = T.length;
  const HEADS = [
    { n: 'Предыдущий токен', d: 'Голова смотрит почти только на соседа слева. Такие головы есть почти во всех моделях: они помогают собирать слова из кусочков и замечать шаблоны «A B … A → B» (вместе с induction heads).',
      f: (i, j) => j === i - 1 ? 4 : (j === i ? 1 : 0) },
    { n: 'Кого обозначает «она»', d: 'Голова кореференции: местоимение «она» и глагол «устала» ищут, к какому существительному они относятся, и забирают информацию у «Кошка».',
      f: (i, j) => i === 7 ? (j === 0 ? 5 : 0) : i === 8 ? (j === 0 ? 3.5 : j === 7 ? 2.5 : 0) : (j === i ? 2 : j === 0 ? 1 : 0) },
    { n: 'Синтаксис', d: 'Глаголы находят подлежащее, дополнение — свой глагол, союз «что» — начало оборота «потому». Так модель восстанавливает структуру предложения.',
      f: (i, j) => {
        if (i === 2 || i === 8) return j === 0 ? 4 : j === i ? 1 : 0;
        if (i === 3) return j === 2 ? 3.5 : 0;
        if (i === 1) return j === 0 ? 2 : 1;
        if (i === 6) return j === 5 ? 3.5 : 0;
        if (i === 5) return j === 4 ? 2 : j === 2 ? 1.5 : 0;
        return j === i ? 1.5 : 0;
      } },
    { n: 'Фон (attention sink)', d: 'Когда смотреть не на что, голова складывает большую часть веса на первый токен. Такой «сток внимания» реально наблюдается в LLM (Xiao и др., 2023).',
      f: (i, j) => j === 0 ? 3 : 0.5 }
  ];
  let head = 1, q = 7, mask = true;
  const weights = (h, i) => {
    const lg = []; for (let j = 0; j < n; j++) lg.push(mask && j > i ? -Infinity : HEADS[h].f(i, j));
    const mx = Math.max(...lg.filter(Number.isFinite)); const e = lg.map(v => Number.isFinite(v) ? Math.exp(v - mx) : 0); const s = e.reduce((a, b) => a + b, 0);
    return e.map(v => v / s);
  };
  const W = (h, i) => h === 4 ? weights(0, i).map((_, j) => [0, 1, 2, 3].reduce((s, k) => s + weights(k, i)[j], 0) / 4) : weights(h, i);
  const chips = A.$('#at-heads');
  const hb = HEADS.concat([{ n: 'Все головы (среднее)', d: 'Среднее четырёх голов. В реальной модели выходы голов не усредняются, а склеиваются и проецируются матрицей W_O: каждая голова вносит свою часть информации.' }]).map((h, i) => {
    const b = A.el('button', { class: 'chip', type: 'button', 'aria-pressed': String(i === head), style: '--c:var(--inf)', text: h.n, onclick: () => { head = i; A.pressGroup(hb, b); draw(); } });
    chips.append(b); return b;
  });
  const X = i => 60 + i * (780 / (n - 1));
  const draw = () => {
    const w = W(head, q);
    A.clear(arcs);
    for (let j = 0; j < n; j++) {
      if (j === q || w[j] < 0.005) continue;
      const x1 = X(q), x2 = X(j), hgt = 30 + Math.abs(x1 - x2) * 0.33;
      arcs.append(A.s('path', { d: `M${x1},170 C${x1},${170 - hgt} ${x2},${170 - hgt} ${x2},170`, style: `fill:none;stroke:var(--inf);stroke-width:${(1 + w[j] * 14).toFixed(1)};stroke-opacity:${(0.25 + w[j] * 0.75).toFixed(2)};stroke-linecap:round` }));
    }
    T.forEach((t, j) => {
      const on = j === q, g = A.s('g', { style: 'cursor:pointer', tabindex: '0', role: 'button', 'aria-label': 'Сделать запросом: ' + t });
      g.append(A.s('rect', { x: X(j) - 40, y: 176, width: 80, height: 34, rx: 8, style: on ? 'fill:var(--inf)' : 'fill:var(--surface-2);stroke:var(--rule-strong)' }));
      g.append(A.s('text', { x: X(j), y: 198, 'text-anchor': 'middle', style: `font-size:14px;font-weight:${on ? 700 : 500};fill:${on ? '#fff' : 'var(--ink)'}`, text: t }));
      g.append(A.s('text', { x: X(j), y: 232, 'text-anchor': 'middle', style: 'font-size:12px;font-family:var(--font-mono);fill:var(--muted)', text: (j > q && mask) ? 'скрыт' : A.fmt(w[j] * 100, 0) + '%' }));
      const pick = () => { q = j; draw(); };
      g.addEventListener('click', pick);
      g.addEventListener('keydown', e => { if (e.key === 'Enter' || e.key === ' ') { e.preventDefault(); pick(); } });
      arcs.append(g);
    });
    arcs.append(A.s('text', { x: 10, y: 20, style: 'font-size:12.5px;fill:var(--muted)', text: `Запрос: «${T[q]}». Сумма весов = 100% (подписи округлены до целых).` }));
    A.$('#at-desc').textContent = (head < 4 ? HEADS[head] : { d: 'Среднее четырёх голов. В реальной модели выходы голов не усредняются, а склеиваются и проецируются матрицей W_O.' }).d;
    drawMatrix();
  };
  const mx = A.$('#at-matrix');
  const drawMatrix = () => {
    A.clear(mx);
    const c = 38, ox = 80, oy = 60;
    const defs = A.s('defs', null, A.s('pattern', { id: 'at-hatch', width: 6, height: 6, patternUnits: 'userSpaceOnUse', patternTransform: 'rotate(45)' }, A.s('rect', { width: 6, height: 6, style: 'fill:var(--sunken)' }), A.s('line', { x1: 0, y1: 0, x2: 0, y2: 6, style: 'stroke:var(--rule-strong);stroke-width:2' })));
    mx.append(defs);
    T.forEach((t, j) => mx.append(A.s('text', { x: ox + j * c + c / 2, y: oy - 8, transform: `rotate(-45 ${ox + j * c + c / 2} ${oy - 8})`, style: 'font-size:11px;fill:var(--muted)', text: t })));
    for (let i = 0; i < n; i++) {
      const w = W(head, i);
      mx.append(A.s('text', { x: ox - 6, y: oy + i * c + c / 2 + 4, 'text-anchor': 'end', style: `font-size:11.5px;fill:var(--${i === q ? 'ink' : 'muted'});font-weight:${i === q ? 700 : 400}`, text: T[i] }));
      for (let j = 0; j < n; j++) {
        const masked = mask && j > i;
        const r = A.s('rect', { x: ox + j * c, y: oy + i * c, width: c - 3, height: c - 3, rx: 4,
          style: masked ? 'fill:url(#at-hatch)' : `fill:var(--inf);fill-opacity:${(0.06 + w[j] * 0.94).toFixed(2)};${i === q ? 'stroke:var(--ink);stroke-width:1.5' : ''}` });
        r.addEventListener('click', () => { q = i; draw(); });
        A.tipOn(r, () => masked ? `«${T[i]}» не видит будущий токен «${T[j]}»` : `«${T[i]}» → «${T[j]}»: ${A.fmt(w[j] * 100, 1)}%`);
        mx.append(r);
      }
    }
  };
  A.$('#at-mask').addEventListener('change', e => { mask = e.target.checked; draw(); });
  draw();
});

/* ================= Attention по шагам ================= */
Atlas.mod('attn-steps', () => {
  const A = Atlas;
  const out = A.$('#as-out'); if (!out) return;
  const TK = ['кот', 'ест', 'рыбу'];
  const RGB = ['#E5484D', '#30A46C', '#3E63DD'];
  let Q = [[1.0, 0.2], [0.4, 1.1], [0.9, 0.8]], K = [[1.2, 0.1], [0.2, 1.0], [0.7, 0.9]];
  let stepN = 5, scale = true;
  const STEPS = ['1 · S = Q·Kᵀ', '2 · ÷ √dₖ', '3 · + маска', '4 · softmax', '5 · A·V'];
  const stepsBox = A.$('#as-steps');
  const sb = STEPS.map((s, i) => { const b = A.el('button', { class: 'chip plain', type: 'button', 'aria-pressed': String(i + 1 === stepN), text: s, onclick: () => { stepN = i + 1; A.pressGroup(sb, b); render(); } }); stepsBox.append(b); return b; });
  const mat = (title, M, fmtc, colorFn, rowL, colL) => {
    const t = A.el('table', { class: 'mx' });
    t.append(A.el('tr', null, A.el('th'), colL.map(c => A.el('th', { text: c }))));
    M.forEach((row, i) => t.append(A.el('tr', null, A.el('th', { text: rowL[i] }), row.map((v, j) => {
      const td = A.el('td', { text: fmtc(v, i, j) });
      const st = colorFn ? colorFn(v, i, j) : null;
      if (st === 'masked') td.className = 'masked'; else if (st) td.style.background = st;
      return td;
    }))));
    return A.el('div', null, A.el('p', { class: 'small', style: 'margin:0 0 4px;font-weight:600', text: title }), t);
  };
  const render = () => {
    const d = 2, s = scale ? Math.sqrt(d) : 1;
    const S = Q.map(q => K.map(k => q[0] * k[0] + q[1] * k[1]));
    const Ss = S.map(r => r.map(v => v / s));
    const Sm = Ss.map((r, i) => r.map((v, j) => j > i ? -Infinity : v));
    const P = Sm.map(r => { const m = Math.max(...r.filter(Number.isFinite)); const e = r.map(v => Number.isFinite(v) ? Math.exp(v - m) : 0); const z = e.reduce((a, b) => a + b, 0); return e.map(v => v / z); });
    const inf = A.C.inf;
    A.clear(out);
    const row = A.el('div', { class: 'row', style: 'align-items:flex-start;gap:18px' });
    row.append(mat('Q (запросы)', Q, v => A.fix(v, 2), null, TK, ['q₁', 'q₂']));
    row.append(mat('K (ключи)', K, v => A.fix(v, 2), null, TK, ['k₁', 'k₂']));
    row.append(mat('V (значения = цвета)', [[1, 0, 0], [0, 1, 0], [0, 0, 1]], v => String(v), (v, i) => v ? A.alpha(RGB[i], 0.35) : null, TK, ['R', 'G', 'B']));
    out.append(row);
    const row2 = A.el('div', { class: 'row', style: 'align-items:flex-start;gap:18px;margin-top:14px' });
    const heatS = M => (v) => Number.isFinite(v) ? A.alpha(inf, A.clamp((v + 0.5) / 2.5, 0.05, 0.9)) : 'masked';
    if (stepN >= 1) row2.append(mat('S = Q·Kᵀ', S, v => A.fix(v, 2), heatS(S), TK, TK));
    if (stepN >= 2) row2.append(mat(scale ? 'S ÷ √2' : 'без деления', Ss, v => A.fix(v, 2), heatS(Ss), TK, TK));
    if (stepN >= 3) row2.append(mat('+ маска M', Sm, v => Number.isFinite(v) ? A.fix(v, 2) : '−∞', heatS(Sm), TK, TK));
    if (stepN >= 4) row2.append(mat('A = softmax по строкам', P, (v, i, j) => j > i ? '0' : A.fmt(v * 100, 0) + '%', (v, i, j) => j > i ? 'masked' : A.alpha(inf, 0.08 + v * 0.8), TK, TK));
    out.append(row2);
    if (stepN >= 5) {
      const res = A.el('div', { class: 'row', style: 'gap:18px;margin-top:14px' });
      P.forEach((p, i) => {
        const c = [0, 1, 2].map(ch => Math.round(p.reduce((s, w, j) => s + w * A.rgb(RGB[j])[ch], 0)));
        res.append(A.el('div', { style: 'display:grid;gap:4px;justify-items:center' },
          A.el('div', { style: `width:64px;height:40px;border-radius:8px;background:rgb(${c.join(',')})` }),
          A.el('span', { class: 'small mono', text: `${TK[i]}′` }),
          A.el('span', { class: 'note', text: p.map((w, j) => j <= i ? `${A.fmt(w * 100, 0)}% ${TK[j]}` : '').filter(Boolean).join(' + ') })));
      });
      out.append(A.el('p', { class: 'small', style: 'margin:14px 0 4px;font-weight:600', text: 'Выход A·V: каждый токен получает смесь «цветов» тех, на кого смотрел' }), res);
    }
    const NOTES = [
      'S = Q·Kᵀ: скалярное произведение запроса каждого токена с ключом каждого токена. Чем больше число, тем лучше ключ отвечает на запрос.',
      'Деление на √dₖ удерживает оценки в разумном диапазоне. При dₖ = 128 без деления оценки были бы в ~11 раз больше, softmax выбирал бы почти один токен, а градиенты исчезали бы.',
      'Маска добавляет −∞ к оценкам будущих токенов: после softmax их вес станет ровно 0. «кот» видит только себя, «рыбу» видит всех.',
      'Softmax по каждой строке превращает оценки в доли с суммой 100%. Первый токен всегда смотрит только на себя.',
      'Каждый токен получает взвешенную сумму векторов V. В реальной модели V — векторы из 128 чисел, а не цвета, но принцип тот же.'
    ];
    A.$('#as-note').textContent = NOTES[stepN - 1];
  };
  A.$('#as-scale').addEventListener('change', e => { scale = e.target.checked; render(); });
  let seed = 1;
  A.$('#as-rand').addEventListener('click', () => {
    const r = A.rng(++seed * 101);
    const g = () => Math.round((r() * 3 - 1) * 10) / 10;
    Q = [[g(), g()], [g(), g()], [g(), g()]]; K = [[g(), g()], [g(), g()], [g(), g()]]; render();
  });
  A.onTheme(render);
  render();
});

/* ================= GQA ================= */
Atlas.mod('gqa', () => {
  const A = Atlas;
  const svg = A.$('#gqa-svg'); if (!svg) return;
  const HS = [8, 16, 32, 64];
  let h = 32, kv = 8;
  const kvOpts = () => [1, 2, 4, 8, 16, 32, 64].filter(v => v <= h);
  const kvEl = A.$('#gqa-kv');
  const draw = () => {
    const opts = kvOpts();
    kvEl.max = opts.length - 1;
    if (!opts.includes(kv)) kv = opts[Math.min(opts.length - 1, 3)];
    kvEl.value = opts.indexOf(kv);
    A.$('#gqa-h-o').textContent = h; A.$('#gqa-kv-o').textContent = kv;
    A.clear(svg);
    const W = 860, qw = W / h, kw = W / kv, grp = h / kv;
    for (let i = 0; i < h; i++) {
      const g = Math.floor(i / grp), x = 20 + i * qw + qw / 2, kx = 20 + g * kw + kw / 2;
      svg.append(A.s('line', { x1: x, y1: 52, x2: kx, y2: 138, style: 'stroke:var(--rule-strong);stroke-width:1' }));
    }
    for (let i = 0; i < h; i++) svg.append(A.s('rect', { x: 20 + i * qw + 1, y: 26, width: Math.max(2, qw - 2), height: 26, rx: 3, style: `fill:var(--inf);fill-opacity:${0.35 + 0.65 * ((Math.floor(i / grp) % 2) ? 0.55 : 1)}` }));
    for (let g = 0; g < kv; g++) svg.append(A.s('rect', { x: 20 + g * kw + 2, y: 138, width: Math.max(3, kw - 4), height: 30, rx: 4, style: 'fill:var(--mem)' }));
    svg.append(A.s('text', { x: 20, y: 18, style: 'font-size:12px;fill:var(--muted)', text: `${h} голов запросов Q` }));
    svg.append(A.s('text', { x: 20, y: 190, style: 'font-size:12px;fill:var(--muted)', text: `${kv} голов K/V — только они хранятся в KV-cache` }));
    const golov = k => (k % 10 >= 2 && k % 10 <= 4 && (k % 100 < 12 || k % 100 > 14)) ? 'головы' : 'голов';
    const kind = kv === h ? 'MHA (multi-head): у каждой головы свои K и V' : kv === 1 ? 'MQA (multi-query): одна пара K/V на все головы' : `GQA: группы по ${grp} ${golov(grp)} запросов делят одну пару K/V`;
    const per = 2 * 32 * kv * 128 * 2;
    A.$('#gqa-note').innerHTML = `<b>${kind}.</b> KV-cache для слоёв как у Llama-3-8B (32 слоя, d<sub>head</sub> = 128, FP16): <b>${A.fmt(per / 1024, 0)} КБ на токен</b>, в ${A.fmt(h / kv, 0)} раз меньше, чем при MHA. На 8192 токена — ${A.gb(per * 8192)}.`;
  };
  A.range('gqa-h', v => String(HS[v]), v => { h = HS[v]; draw(); });
  kvEl.addEventListener('input', () => { kv = kvOpts()[+kvEl.value]; draw(); });
  draw();
});

/* ================= Transformer-блок ================= */
Atlas.mod('block', () => {
  const A = Atlas;
  const svg = A.$('#bl-svg'); if (!svg) return;
  const MODELS = {
    l8: { n: 'Llama 3.1 8B', L: 32, D: 4096, h: 32, kv: 8, ff: 14336, V: 128256, tied: false },
    l70: { n: 'Llama 3.1 70B', L: 80, D: 8192, h: 64, kv: 8, ff: 28672, V: 128256, tied: false },
    l405: { n: 'Llama 3.1 405B', L: 126, D: 16384, h: 128, kv: 8, ff: 53248, V: 128256, tied: false },
    m7: { n: 'Mistral 7B', L: 32, D: 4096, h: 32, kv: 8, ff: 14336, V: 32000, tied: false },
    mx: { n: 'Mixtral 8×7B', L: 32, D: 4096, h: 32, kv: 8, ff: 14336, V: 32000, tied: false, E: 8, k: 2 }
  };
  let m = MODELS.l8, moe = false, sel = 'attn';
  const dh = () => m.D / m.h;
  const N = {
    x: { t: 'Вход x (residual stream)', d: 'Тензор токенов формы B×T×D, пришедший из предыдущего слоя (или из эмбеддингов, если это первый слой). Это «магистраль»: блок только добавляет к ней поправки.', shape: () => 'B×T×' + m.D, p: () => 0 },
    n1: { t: 'RMSNorm перед attention', d: 'Нормализует каждый вектор токена: делит на его среднеквадратичное значение и умножает на обучаемый вектор γ. Pre-norm делает обучение глубоких сетей устойчивым.', f: 'x / √(mean(x²) + ε) ⊙ γ', shape: () => 'B×T×' + m.D, p: () => m.D },
    q: { t: 'Проекция Q', d: 'Матрица W_Q превращает вектор каждого токена в запросы для всех h голов. К Q затем применяется RoPE.', f: 'Q = x·W_Q', shape: () => `B×T×${m.h}×${dh()}`, p: () => m.D * m.h * dh() },
    k: { t: 'Проекция K', d: 'Ключи. В GQA голов K меньше, чем голов Q: у этой модели {kv} голов K на {h} голов Q. После RoPE ключи сохраняются в KV-cache.', f: 'K = x·W_K', shape: () => `B×T×${m.kv}×${dh()}`, p: () => m.D * m.kv * dh() },
    v: { t: 'Проекция V', d: 'Значения: что токен передаст тем, кто на него посмотрит. Тоже n_kv голов и тоже сохраняются в KV-cache.', f: 'V = x·W_V', shape: () => `B×T×${m.kv}×${dh()}`, p: () => m.D * m.kv * dh() },
    rope: { t: 'RoPE', d: 'Поворот пар координат Q и K на угол, пропорциональный позиции. Параметров нет: углы вычисляются по формуле.', f: 'угол = m·θᵢ, θᵢ = base^(−2i/d)', shape: () => 'как у Q и K', p: () => 0 },
    attn: { t: 'Attention', d: 'Для каждой головы: оценки QKᵀ/√d_head, причинная маска, softmax, взвешенная сумма V. Параметров нет, но это единственное место, где токены обмениваются информацией. Стоимость растёт как T².', f: 'softmax(QKᵀ/√dₖ + M)·V', shape: () => `B×${m.h}×T×T (веса)`, p: () => 0 },
    kvc: { t: 'KV-cache', d: 'При генерации K и V всех прошлых токенов хранятся здесь, чтобы на следующем шаге считать только новый токен.', f: '2·n_kv·d_head·bytes на токен на слой', shape: () => `B×T×${m.kv}×${dh()} ×2`, p: () => 0 },
    o: { t: 'Output proj W_O', d: 'Склеивает выходы всех голов и проецирует обратно в размер D.', f: 'Concat(heads)·W_O', shape: () => 'B×T×' + m.D, p: () => m.h * dh() * m.D },
    add1: { t: '⊕ Residual', d: 'Выход attention прибавляется к входу x. Если подслою нечего добавить, он выдаёт почти ноль.', f: 'x ← x + Attn(RMSNorm(x))', shape: () => 'B×T×' + m.D, p: () => 0 },
    n2: { t: 'RMSNorm перед MLP', d: 'Та же нормализация со своими весами γ.', f: 'x / √(mean(x²) + ε) ⊙ γ', shape: () => 'B×T×' + m.D, p: () => m.D },
    gate: { t: 'W_gate', d: 'Первая из двух параллельных проекций SwiGLU: расширяет вектор до d_ff и проходит через SiLU — это «вентиль», решающий, какие признаки пропустить.', f: 'SiLU(x·W_gate)', shape: () => 'B×T×' + m.ff, p: () => m.D * m.ff },
    up: { t: 'W_up', d: 'Вторая проекция: значения, которые вентиль пропустит или заглушит.', f: 'x·W_up', shape: () => 'B×T×' + m.ff, p: () => m.D * m.ff },
    mul: { t: '⊙ Поэлементное умножение', d: 'Вентиль умножается на значение по каждой из d_ff координат.', f: 'SiLU(x·W_gate) ⊙ x·W_up', shape: () => 'B×T×' + m.ff, p: () => 0 },
    down: { t: 'W_down', d: 'Сжимает вектор обратно из d_ff в D. Вместе gate, up и down — около 80% параметров слоя.', f: '(…)·W_down', shape: () => 'B×T×' + m.D, p: () => m.ff * m.D },
    router: { t: 'Роутер MoE', d: 'Маленькая матрица D×E даёт оценку каждому эксперту; для каждого токена выбираются top-k экспертов, их веса нормализуются softmax.', f: 'g = softmax(TopK(x·W_router))', shape: () => `B×T×${m.E || 8}`, p: () => m.D * (m.E || 8) },
    experts: { t: 'Эксперты', d: 'E независимых SwiGLU-MLP. Каждый токен проходит только через k из них; результат — их взвешенная сумма. Все эксперты должны лежать в памяти.', f: 'Σ gᵢ·Expertᵢ(x)', shape: () => 'B×T×' + m.D, p: () => (m.E || 8) * 3 * m.D * m.ff },
    add2: { t: '⊕ Residual', d: 'Выход MLP прибавляется к residual stream.', f: 'x ← x + MLP(RMSNorm(x))', shape: () => 'B×T×' + m.D, p: () => 0 },
    out: { t: 'Выход x′', d: 'Обновлённый тензор той же формы уходит в следующий блок. Всего блоков — L.', shape: () => 'B×T×' + m.D, p: () => 0 }
  };
  const layerParams = () => {
    const attn = N.q.p() + N.k.p() + N.v.p() + N.o.p();
    const mlp = moe ? N.router.p() + N.experts.p() : 3 * m.D * m.ff;
    return { attn, mlp, norm: 2 * m.D, total: attn + mlp + 2 * m.D };
  };
  const box = (id, x, y, w, h, label, cls) => {
    const g = A.s('g', { style: 'cursor:pointer', tabindex: '0', role: 'button', 'aria-label': N[id].t });
    const on = sel === id;
    g.append(A.s('rect', { x, y, width: w, height: h, rx: 9, style: `fill:${on ? 'var(--ring)' : 'var(--surface)'};stroke:var(--${cls || 'ring'});stroke-width:${on ? 0 : 2}` }));
    g.append(A.s('text', { x: x + w / 2, y: y + h / 2 + 5, 'text-anchor': 'middle', style: `font-size:13.5px;font-weight:600;fill:${on ? '#fff' : 'var(--ink)'}`, text: label }));
    const pick = () => { sel = id; draw(); };
    g.addEventListener('click', pick);
    g.addEventListener('keydown', e => { if (e.key === 'Enter' || e.key === ' ') { e.preventDefault(); pick(); } });
    svg.append(g);
  };
  const flow = (d, color) => svg.append(A.s('path', { d, class: 'bl-flow', style: `fill:none;stroke:var(--${color || 'ink'});stroke-width:2.5;stroke-dasharray:6 7` }));
  const draw = () => {
    A.clear(svg);
    // магистраль
    svg.append(A.s('line', { x1: 70, y1: 40, x2: 70, y2: 770, style: 'stroke:var(--ring);stroke-width:14;stroke-linecap:round;opacity:.9' }));
    svg.append(A.s('line', { x1: 70, y1: 40, x2: 70, y2: 770, class: 'bl-flow', style: 'stroke:var(--surface);stroke-width:3;stroke-dasharray:4 18' }));
    svg.append(A.s('text', { x: 44, y: 420, transform: 'rotate(-90 44 420)', 'text-anchor': 'middle', style: 'font-size:12.5px;fill:var(--ring);font-weight:600', text: 'residual stream  B×T×D' }));
    box('x', 20, 6, 100, 30, 'x', 'ring');
    // ветка attention
    flow('M70,80 H150 V96');
    box('n1', 150, 96, 150, 36, 'RMSNorm');
    flow('M225,132 V156 M225,156 H330 V168 M225,156 V168 M225,156 H120 V168');
    box('q', 150 - 55, 168, 90, 34, 'W_Q', 'inf');
    box('k', 190 + 0, 168, 90, 34, 'W_K', 'inf');
    box('v', 290, 168, 90, 34, 'W_V', 'inf');
    box('rope', 110, 222, 160, 30, 'RoPE (Q, K)', 'inf');
    flow('M140,202 V222 M235,202 V222 M335,202 V270');
    flow('M190,252 V270');
    box('attn', 110, 270, 290, 44, 'softmax(QKᵀ/√d + M)·V', 'inf');
    box('kvc', 430, 168, 150, 60, 'KV-cache', 'mem');
    flow('M280,185 C360,150 400,190 430,195', 'mem');
    flow('M380,185 H430', 'mem');
    flow('M505,228 V292 H400', 'mem');
    flow('M255,314 V334');
    box('o', 185, 334, 140, 34, 'W_O', 'inf');
    flow('M255,368 V392 H86');
    box('add1', 22, 380, 96, 30, '⊕', 'ring');
    // ветка MLP
    flow('M70,440 H150 V452');
    box('n2', 150, 452, 150, 36, 'RMSNorm');
    if (!moe) {
      flow('M225,488 V506 M225,506 H150 V520 M225,506 H300 V520');
      box('gate', 100, 520, 110, 34, 'W_gate', 'train');
      box('up', 250, 520, 110, 34, 'W_up', 'train');
      svg.append(A.s('text', { x: 155, y: 578, 'text-anchor': 'middle', style: 'font-size:12px;fill:var(--muted)', text: 'SiLU' }));
      flow('M155,554 V600 M305,554 V600');
      box('mul', 180, 600, 100, 34, '⊙', 'train');
      flow('M230,634 V654');
      box('down', 160, 654, 140, 34, 'W_down', 'train');
      flow('M230,688 V716 H86');
    } else {
      flow('M225,488 V506');
      box('router', 150, 506, 150, 32, 'Роутер', 'hw');
      const E = m.E || 8, chosen = [1, 5];
      for (let e = 0; e < E; e++) {
        const x = 96 + e * 56, on = chosen.includes(e);
        svg.append(A.s('path', { d: `M225,538 L${x + 22},584`, style: `stroke:var(--${on ? 'hw' : 'rule-strong'});stroke-width:${on ? 2.5 : 1};${on ? '' : 'stroke-dasharray:3 4'};fill:none` }));
        svg.append(A.s('rect', { x, y: 584, width: 44, height: 40, rx: 7, style: `fill:${on ? 'var(--hw)' : 'var(--surface)'};stroke:var(--hw);stroke-width:1.5;${on ? '' : 'opacity:.55'}` }));
        svg.append(A.s('text', { x: x + 22, y: 609, 'text-anchor': 'middle', style: `font-size:12px;font-weight:600;fill:${on ? '#fff' : 'var(--ink)'}`, text: 'E' + (e + 1) }));
      }
      box('experts', 150, 648, 160, 34, 'Σ gᵢ·Eᵢ(x), top-2', 'hw');
      flow('M230,682 V716 H86');
    }
    box('add2', 22, 704, 96, 30, '⊕', 'ring');
    box('out', 20, 764, 100, 30, "x′", 'ring');
    // подпись размеров
    svg.append(A.s('text', { x: 580, y: 450, 'text-anchor': 'end', style: 'font-size:12px;fill:var(--muted)', text: `D = ${m.D}, h = ${m.h}, n_kv = ${m.kv}, d_head = ${dh()}` }));
    svg.append(A.s('text', { x: 580, y: 468, 'text-anchor': 'end', style: 'font-size:12px;fill:var(--muted)', text: `d_ff = ${m.ff}${moe ? `, экспертов ${m.E || 8}, top-2` : ''}` }));
    info();
  };
  const infoBox = A.$('#bl-info');
  const info = () => {
    const nd = N[sel] || N.attn, lp = layerParams();
    const total = lp.total * m.L + m.V * m.D * (m.tied ? 1 : 2) + m.D;
    const active = moe ? total - m.L * ((m.E || 8) - 2) * 3 * m.D * m.ff : total;
    infoBox.innerHTML = '';
    infoBox.append(
      A.el('div', null, A.el('p', { class: 'eyebrow', text: 'Узел' }), A.el('h4', { style: 'font-size:20px;margin:4px 0 8px', text: nd.t }), A.el('p', { style: 'margin:0', text: nd.d.replace('{kv}', m.kv).replace('{h}', m.h) })),
      nd.f ? A.el('div', { class: 'f', text: nd.f }) : '',
      A.el('div', { class: 'stats' },
        A.el('div', { class: 'stat' }, A.el('span', { text: 'Форма тензора' }), A.el('b', { style: 'font-size:15px', text: nd.shape() })),
        A.el('div', { class: 'stat' }, A.el('span', { text: 'Параметров в узле (1 слой)' }), A.el('b', { style: 'font-size:15px', text: nd.p() ? A.big(nd.p()) : 'нет' }))),
      A.el('div', { class: 'card' },
        A.el('h4', { text: m.n + (moe ? ' · MoE' : '') }),
        A.el('p', { html: `Слой: attention <b>${A.big(lp.attn)}</b>, ${moe ? 'эксперты и роутер' : 'MLP'} <b>${A.big(lp.mlp)}</b>, нормы ${A.int(lp.norm)}.<br>× ${m.L} слоёв + эмбеддинги и LM Head (${A.big(m.V * m.D)} × 2) = <b>${A.big(total)} параметров</b>${moe ? `, активных на токен ≈ <b>${A.big(active)}</b>` : ''}.` })),
      A.el('p', { class: 'note', text: 'Параметры посчитаны по опубликованным конфигурациям моделей; малые отличия от официальных цифр — из-за округления и мелких слагаемых.' }));
  };
  const selEl = A.$('#bl-model'), moeEl = A.$('#bl-moe');
  selEl.addEventListener('change', () => { m = MODELS[selEl.value]; moe = !!m.E; moeEl.checked = moe; draw(); });
  moeEl.addEventListener('change', () => { moe = moeEl.checked; if (!moe && sel in { router: 1, experts: 1 }) sel = 'attn'; if (moe && sel in { gate: 1, up: 1, mul: 1, down: 1 }) sel = 'router'; draw(); });
  const style = document.createElement('style');
  style.textContent = '@keyframes blflow{to{stroke-dashoffset:-26}} .bl-flow{animation:blflow 1.2s linear infinite}';
  document.head.append(style);
  draw();
});
