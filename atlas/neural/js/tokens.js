/* Путь токена: BPE-токенизатор, эмбеддинги, RoPE. */

/* ================= BPE ================= */
Atlas.mod('bpe', () => {
  const A = Atlas;
  const inp = A.$('#tk-input'); if (!inp) return;
  const CORPUS = `Нейросеть получает текст и предсказывает следующий токен. Токен это часть слова. Модель видит токены, а не буквы.
Нейросеть вычисляет вероятности для каждого токена словаря и выбирает следующий токен. Потом следующий токен добавляется в текст, и нейросеть снова предсказывает следующий токен.
Мозг человека тоже вычисляет и предсказывает. Модель учится на данных: на текстах, книгах, статьях и коде. Обучение модели идёт на триллионах токенов.
Каждый токен превращается в вектор. Векторы токенов проходят через слои модели. В каждом слое внимание смешивает векторы, а сеть обрабатывает каждый вектор.
Слои модели повторяются: слой за слоем модель уточняет векторы токенов. Внимание помогает токену найти нужные токены в тексте.
Токенизатор режет текст на токены. Частые слова становятся одним токеном, редкие слова режутся на части. Словарь токенизатора выучен заранее на большом корпусе текстов.
Нейросети работают на видеокартах, потому что видеокарты быстро умножают матрицы. Видеокарта хранит веса модели в видеопамяти.
Модель предсказывает, модель вычисляет, модель учится. Нейросеть предсказывает следующий токен, нейросеть вычисляет следующий вектор.
Следующий шаг, следующий слой, следующий токен. Предсказание следующего токена это главная задача языковой модели.`;
  const MAXM = 300;
  const pre = s => (s.match(/\s*[^\s.,!?;:«»"()—-]+|\s*[.,!?;:«»"()—-]/g) || []).map(w => w.replace(/^\s+/, '▁'));
  // обучение
  const counts = new Map();
  pre(CORPUS).forEach(w => counts.set(w, (counts.get(w) || 0) + 1));
  const alphabet = [...new Set([...CORPUS.replace(/\s+/g, '▁')])].sort();
  let words = [...counts.entries()].map(([w, c]) => ({ sym: [...w], c }));
  const merges = [];
  for (let m = 0; m < MAXM; m++) {
    const pc = new Map();
    words.forEach(({ sym, c }) => { for (let i = 0; i < sym.length - 1; i++) { const k = sym[i] + '\u0000' + sym[i + 1]; pc.set(k, (pc.get(k) || 0) + c); } });
    let best = null, bc = 1;
    pc.forEach((c, k) => { if (c > bc || (c === bc && best !== null && k < best)) { best = k; bc = c; } });
    if (!best || bc < 2) break;
    const [a, b] = best.split('\u0000');
    merges.push({ a, b, c: bc });
    words.forEach(w => {
      const s = w.sym, out = [];
      for (let i = 0; i < s.length; i++) { if (i < s.length - 1 && s[i] === a && s[i + 1] === b) { out.push(a + b); i++; } else out.push(s[i]); }
      w.sym = out;
    });
  }
  const slider = A.$('#tk-merges');
  slider.max = merges.length;
  if (+slider.value > merges.length) slider.value = merges.length;
  const baseId = new Map(alphabet.map((ch, i) => [ch, i]));
  const encodeWord = (w, K) => {
    let sym = [...w];
    const rank = new Map();
    for (let i = 0; i < K; i++) rank.set(merges[i].a + '\u0000' + merges[i].b, i);
    for (;;) {
      let bi = -1, br = Infinity;
      for (let i = 0; i < sym.length - 1; i++) { const r = rank.get(sym[i] + '\u0000' + sym[i + 1]); if (r !== undefined && r < br) { br = r; bi = i; } }
      if (bi < 0) break;
      sym.splice(bi, 2, sym[bi] + sym[bi + 1]);
    }
    return sym;
  };
  const idOf = (tok, K) => {
    if (baseId.has(tok)) return { id: baseId.get(tok) };
    for (let i = 0; i < K; i++) if (merges[i].a + merges[i].b === tok) return { id: alphabet.length + i };
    return { bytes: [...new TextEncoder().encode(tok.replace('▁', ' '))] };
  };
  const TINTS = ['inf', 'hw', 'train', 'mem', 'ext', 'ring'];
  const render = () => {
    const K = +slider.value;
    A.$('#tk-merges-o').textContent = K;
    const text = inp.value.slice(0, 600);
    const out = A.clear(A.$('#tk-out'));
    let n = 0;
    pre(text).forEach(w => encodeWord(w, K).forEach(t => {
      const r = idOf(t, K), c = TINTS[n % TINTS.length];
      const chip = A.el('span', { class: 'tok' },
        A.el('span', { style: r.bytes ? 'border:1.5px dashed var(--bad);' : `background:color-mix(in srgb, var(--${c}) 18%, transparent)`, text: t }),
        A.el('span', { text: r.bytes ? 'байты ' + r.bytes.join(',') : r.id }));
      if (r.bytes) chip.title = 'Символа нет в словаре мини-токенизатора: он кодируется байтами UTF-8, как в byte-level BPE';
      out.append(chip); n++;
    }));
    const chars = [...text].length;
    A.$('#tk-chars').textContent = A.int(chars);
    A.$('#tk-count').textContent = A.int(n);
    A.$('#tk-ratio').textContent = n ? A.fix(chars / n, 2) : '—';
    A.$('#tk-vocab').textContent = A.int(alphabet.length + K);
    const ml = A.clear(A.$('#tk-mergelist'));
    merges.slice(0, Math.min(K, 60)).forEach((m, i) => ml.append(A.el('div', { text: `${i + 1}. ${m.a} + ${m.b} → ${m.a}${m.b}  (${m.c})` })));
    if (!K) ml.append(A.el('div', { text: 'Слияний нет: каждый символ — отдельный токен.' }));
  };
  slider.addEventListener('input', render);
  inp.addEventListener('input', render);
  render();
});

/* ================= Эмбеддинги ================= */
Atlas.mod('embed', () => {
  const A = Atlas;
  const svg = A.$('#em-svg'); if (!svg) return;
  const CL = {
    ppl: { n: 'люди и титулы', c: 'mem' }, geo: { n: 'страны и столицы', c: 'ext' },
    ani: { n: 'животные', c: 'train' }, tech: { n: 'техника', c: 'hw' }, num: { n: 'числа', c: 'ring' }
  };
  const W = [
    ['мужчина', -0.80, 0.25, 'ppl'], ['женщина', -0.60, 0.57, 'ppl'], ['король', -0.50, 0.05, 'ppl'], ['королева', -0.30, 0.37, 'ppl'],
    ['мальчик', -0.95, 0.02, 'ppl'], ['девочка', -0.75, 0.34, 'ppl'],
    ['Франция', 0.40, 0.80, 'geo'], ['Париж', 0.30, 0.52, 'geo'], ['Германия', 0.62, 0.68, 'geo'], ['Берлин', 0.52, 0.40, 'geo'],
    ['Италия', 0.84, 0.54, 'geo'], ['Рим', 0.74, 0.26, 'geo'], ['Япония', 0.14, 0.93, 'geo'], ['Токио', 0.04, 0.65, 'geo'],
    ['кошка', -0.55, -0.45, 'ani'], ['котёнок', -0.70, -0.63, 'ani'], ['собака', -0.30, -0.60, 'ani'], ['щенок', -0.45, -0.78, 'ani'],
    ['лошадь', -0.05, -0.32, 'ani'], ['жеребёнок', -0.20, -0.50, 'ani'], ['тигр', -0.82, -0.22, 'ani'],
    ['видеокарта', 0.70, -0.45, 'tech'], ['GPU', 0.60, -0.32, 'tech'], ['процессор', 0.45, -0.55, 'tech'], ['память', 0.33, -0.40, 'tech'],
    ['нейросеть', 0.80, -0.18, 'tech'], ['токен', 0.92, -0.32, 'tech'],
    ['один', 0.06, -0.86, 'num'], ['два', 0.19, -0.90, 'num'], ['три', 0.31, -0.94, 'num'], ['десять', 0.47, -0.97, 'num']
  ].map(([t, x, y, c]) => ({ t, x, y, c }));
  const by = new Map(W.map(w => [w.t, w]));
  const AN = [['король', 'мужчина', 'женщина'], ['Париж', 'Франция', 'Германия'], ['котёнок', 'кошка', 'собака'], ['Рим', 'Италия', 'Япония']];
  const S = 620, pad = 30, sc = (S / 2 - pad) / 1.05;
  const px = w => [S / 2 + w.x * sc, 280 - w.y * sc * 0.92];
  let sel = [], analogy = null;
  const cos = (a, b) => (a.x * b.x + a.y * b.y) / (Math.hypot(a.x, a.y) * Math.hypot(b.x, b.y));
  const vec = w => {
    const r = A.rng(A.hash(w.c)), r2 = A.rng(A.hash(w.t)), v = [];
    for (let i = 0; i < 64; i++) v.push(A.randn(r) * 0.8 + A.randn(r2) * 0.35 + (i % 7 === 0 ? w.x : 0) + (i % 5 === 0 ? w.y : 0));
    return v;
  };
  const stripSt = A.canvas(A.$('#em-strip'), () => drawStrip());
  function drawStrip() {
    const { ctx, w, h } = stripSt; if (!w) return;
    const C = A.C; ctx.clearRect(0, 0, w, h);
    const items = sel.length ? sel : [by.get('король'), by.get('королева')];
    const rowH = (h - 6) / 2, lab = 86, cw = (w - lab) / 64;
    items.slice(0, 2).forEach((wd, r) => {
      const v = vec(wd);
      A.text(ctx, wd.t, 0, r * rowH + rowH / 2 + 4, { size: 12, weight: 600, color: C.ink });
      v.forEach((x, i) => { const t = Math.tanh(x); ctx.fillStyle = A.mix(C.surface, t > 0 ? C.hw : C.inf, Math.min(1, Math.abs(t) * 0.95 + 0.05)); ctx.fillRect(lab + i * cw, r * rowH + 3, cw - 1, rowH - 6); });
    });
  }
  const info = A.$('#em-info');
  const draw = () => {
    A.clear(svg);
    const [ox, oy] = px({ x: 0, y: 0 });
    svg.append(A.s('line', { x1: pad, y1: oy, x2: S - pad, y2: oy, style: 'stroke:var(--rule)' }), A.s('line', { x1: ox, y1: 10, x2: ox, y2: 550, style: 'stroke:var(--rule)' }));
    svg.append(A.s('text', { x: ox + 6, y: oy - 6, style: 'font-size:11px;fill:var(--muted)', text: '0' }));
    const arrow = (a, b, col, dash, w) => svg.append(A.s('line', { x1: a[0], y1: a[1], x2: b[0], y2: b[1], style: `stroke:${col};stroke-width:${w || 2.5};${dash ? 'stroke-dasharray:6 5;' : ''}`, 'marker-end': 'url(#em-arr)' }));
    const defs = A.s('defs', null, A.s('marker', { id: 'em-arr', viewBox: '0 0 10 10', refX: 9, refY: 5, markerWidth: 6, markerHeight: 6, orient: 'auto-start-reverse' }, A.s('path', { d: 'M0,0 L10,5 L0,10 z', style: 'fill:var(--ink)' })));
    svg.append(defs);
    if (sel.length && !analogy) sel.forEach(w => arrow([ox, oy], px(w), 'var(--ink)', false, 2));
    if (analogy) {
      const [a, b, c, res, near] = analogy;
      arrow(px(b), px(a), 'var(--dec)', false, 2.5);
      arrow(px(c), px(res), 'var(--dec)', true, 2.5);
      const [rx, ry] = px(res);
      svg.append(A.s('circle', { cx: rx, cy: ry, r: 14, style: 'fill:none;stroke:var(--dec);stroke-width:2.5' }));
      svg.append(A.s('text', { x: rx + 16, y: ry - 12, style: 'font-size:12px;fill:var(--dec);font-weight:600', text: 'результат ≈ ' + near.t }));
    }
    W.forEach(w => {
      const [x, y] = px(w), on = sel.includes(w) || (analogy && analogy.slice(0, 3).includes(w)) || (analogy && analogy[4] === w);
      const g = A.s('g', { style: 'cursor:pointer', tabindex: '0', role: 'button', 'aria-label': w.t });
      g.append(A.s('circle', { cx: x, cy: y, r: on ? 7 : 5, style: `fill:var(--${CL[w.c].c});stroke:var(--surface);stroke-width:2` }));
      g.append(A.s('text', { x: x + 9, y: y + 4, style: `font-size:${on ? 14 : 12.5}px;font-weight:${on ? 700 : 500};fill:var(--ink);paint-order:stroke;stroke:var(--surface);stroke-width:4px`, text: w.t }));
      const pick = () => { analogy = null; sel = sel.length >= 2 ? [w] : sel.concat(sel.includes(w) ? [] : [w]); draw(); };
      g.addEventListener('click', pick);
      g.addEventListener('keydown', e => { if (e.key === 'Enter' || e.key === ' ') { e.preventDefault(); pick(); } });
      svg.append(g);
    });
    let lx = pad;
    Object.values(CL).forEach(c => { svg.append(A.s('circle', { cx: lx + 5, cy: 552, r: 5, style: `fill:var(--${c.c})` }), A.s('text', { x: lx + 14, y: 556, style: 'font-size:11.5px;fill:var(--muted)', text: c.n })); lx += c.n.length * 6.6 + 30; });
    // пояснение
    if (analogy) {
      const [a, b, c, res, near] = analogy;
      info.innerHTML = `<p><b>${a.t} − ${b.t} + ${c.t}</b></p><p>Красная стрелка — разность «${b.t} → ${a.t}». Та же стрелка, приложенная к «${c.t}», приводит в точку рядом со словом <b>«${near.t}»</b> (косинус ${A.fix(cos(res, near), 3)}).</p><p class="note">Так в пространстве эмбеддингов выражаются отношения: пол, «столица страны», «детёныш». Мы расставили слова вручную, но в реальных моделях такие направления выучиваются сами (Mikolov и др., 2013).</p>`;
    } else if (sel.length === 2) {
      const [a, b] = sel, cs = cos(a, b), d = Math.hypot(a.x - b.x, a.y - b.y);
      info.innerHTML = `<p><b>${a.t}</b> и <b>${b.t}</b></p><div class="stats"><div class="stat"><span>Косинусное сходство</span><b>${A.fix(cs, 3)}</b></div><div class="stat"><span>Расстояние</span><b>${A.fix(d, 2)}</b></div></div><p style="margin-top:8px">${cs > 0.9 ? 'Векторы смотрят почти в одну сторону: слова близки по смыслу.' : cs > 0.4 ? 'Есть общая составляющая смысла.' : cs > -0.2 ? 'Почти не связаны: векторы примерно перпендикулярны.' : 'Векторы направлены в разные стороны.'}</p>`;
    } else if (sel.length === 1) {
      info.innerHTML = `<p>Выбрано <b>${sel[0].t}</b>. Нажмите второе слово, чтобы сравнить.</p>`;
    } else info.innerHTML = '<p>Нажмите на два слова, чтобы сравнить их векторы, или выберите аналогию сверху.</p>';
    drawStrip();
  };
  const anBox = A.$('#em-analogies');
  AN.forEach(([a, b, c]) => anBox.append(A.el('button', { class: 'btn sm', type: 'button', text: `${a} − ${b} + ${c}`, onclick: () => {
    const wa = by.get(a), wb = by.get(b), wc = by.get(c);
    const res = { x: wa.x - wb.x + wc.x, y: wa.y - wb.y + wc.y };
    let near = null, best = Infinity;
    W.forEach(w => { if ([wa, wb, wc].includes(w)) return; const d = Math.hypot(w.x - res.x, w.y - res.y); if (d < best) { best = d; near = w; } });
    sel = []; analogy = [wa, wb, wc, res, near]; draw();
  } })));
  sel = [by.get('король'), by.get('королева')];
  draw();
});

/* ================= RoPE ================= */
Atlas.mod('rope', () => {
  const A = Atlas;
  const dials = A.$('#rp-dials'); if (!dials) return;
  const TH = [0, 1, 2, 3].map(i => Math.pow(10000, -2 * i / 8));
  const dial = (svg, cx, cy, r, vecs, title, sub) => {
    svg.append(A.s('circle', { cx, cy, r, style: 'fill:var(--surface-2);stroke:var(--rule-strong);stroke-width:1.5' }));
    for (let k = 0; k < 12; k++) { const a = k / 12 * Math.PI * 2; svg.append(A.s('line', { x1: cx + Math.cos(a) * (r - 6), y1: cy + Math.sin(a) * (r - 6), x2: cx + Math.cos(a) * r, y2: cy + Math.sin(a) * r, style: 'stroke:var(--rule-strong)' })); }
    vecs.forEach(([ang, len, col]) => {
      const x = cx + Math.cos(-ang) * r * 0.82 * len, y = cy + Math.sin(-ang) * r * 0.82 * len;
      svg.append(A.s('line', { x1: cx, y1: cy, x2: x, y2: y, style: `stroke:${col};stroke-width:4;stroke-linecap:round` }));
      svg.append(A.s('circle', { cx: x, cy: y, r: 4.5, style: `fill:${col}` }));
    });
    svg.append(A.s('circle', { cx, cy, r: 3.5, style: 'fill:var(--ink)' }));
    svg.append(A.s('text', { x: cx, y: cy + r + 22, 'text-anchor': 'middle', style: 'font-size:13px;font-weight:700;fill:var(--ink)', text: title }));
    svg.append(A.s('text', { x: cx, y: cy + r + 38, 'text-anchor': 'middle', style: 'font-size:11.5px;fill:var(--muted);font-family:var(--font-mono)', text: sub }));
  };
  const deg = a => A.fmt(((a * 180 / Math.PI) % 360 + 360) % 360, 0) + '°';
  const NAMES = ['секундная', 'минутная', 'часовая', 'суточная'];
  A.$('#rp-m').step = 'any';
  const m = A.range('rp-m', v => A.fmt(v, 0), () => draw1());
  const draw1 = () => {
    A.clear(dials);
    TH.forEach((th, i) => dial(dials, 110 + i * 220, 90, 72, [[m() * th, 1, 'var(--inf)']], `пара ${i + 1}: θ = ${th >= 0.01 ? A.fmt(th, 3) : A.sci(th, 0)}`, `${NAMES[i]} · угол ${deg(m() * th)}`));
  };
  draw1();
  let playing = false;
  const btn = A.$('#rp-play');
  const loop = A.loop(dials, dt => { const nv = (m() + dt * 6) % 121; m.set(nv.toFixed(2)); draw1(); }, { autostart: false });
  btn.addEventListener('click', () => { playing = loop.toggle(); btn.textContent = playing ? '⏸ Стоп' : '▶ Крутить'; });

  // q·k и относительная позиция
  const d2 = A.$('#rp2-dials');
  const q = [1.0, 0.3, 0.8, -0.4, 0.6, 0.5, -0.3, 0.9], k = [0.9, 0.2, 0.5, -0.6, 0.7, 0.2, -0.5, 0.8];
  const pairs = v => [0, 1, 2, 3].map(i => [Math.atan2(v[2 * i + 1], v[2 * i]), Math.hypot(v[2 * i], v[2 * i + 1])]);
  const PQ = pairs(q), PK = pairs(k);
  const score = (mm, nn) => PQ.reduce((s, [aq, lq], i) => s + lq * PK[i][1] * Math.cos(aq + mm * TH[i] - PK[i][0] - nn * TH[i]), 0);
  let prevDelta = null, prevScore = null;
  const mq = A.range('rp2-m', v => String(v), () => draw2());
  const nk = A.range('rp2-n', v => String(v), () => draw2());
  const curveSt = A.canvas(A.$('#rp2-curve'), () => drawCurve());
  function drawCurve() {
    const { ctx, w, h } = curveSt; if (!w) return;
    ctx.clearRect(0, 0, w, h);
    const P = A.plot(ctx, { w, h, xmin: 0, xmax: 60, ymin: -2.5, ymax: 2.5, yticks: [-2, 0, 2], yfmt: v => String(v), xticks: [0, 20, 40, 60], xfmt: v => String(v), pad: { l: 28, b: 20, t: 4 } });
    const pts = []; for (let d = 0; d <= 60; d += 0.5) pts.push([P.X(d), P.Y(score(d, 0))]);
    A.path(ctx, pts, A.C.inf, 2);
    // на кривой — только допустимые при причинной маске случаи: ключ не позже запроса (m ≥ n)
    const dd = mq() - nk();
    if (dd >= 0 && dd <= 60) A.dot(ctx, P.X(dd), P.Y(score(mq(), nk())), 5, A.C.hw, A.C.surface, 2);
  }
  const draw2 = () => {
    A.clear(d2);
    PQ.forEach(([aq, lq], i) => {
      const [ak, lk] = PK[i];
      dial(d2, 110 + i * 220, 78, 62, [[aq + mq() * TH[i], lq / 1.3, 'var(--inf)'], [ak + nk() * TH[i], lk / 1.3, 'var(--hw)']], `пара ${i + 1}`, 'q·k = ' + A.fix(lq * lk * Math.cos(aq + mq() * TH[i] - ak - nk() * TH[i]), 2));
    });
    const d = mq() - nk(), s = score(mq(), nk());
    A.$('#rp2-d').textContent = String(d);
    A.$('#rp2-s').textContent = A.fix(s, 3);
    const msg = A.$('#rp2-msg');
    if (d < 0) msg.textContent = 'Ключ стоит позже запроса (n > m). Математически оценка всё равно зависит только от m − n, но в LLM с причинной маской такой пары не бывает: токен не видит будущее.';
    else if (prevDelta === d && prevScore !== null && Math.abs(prevScore - s) < 1e-9) msg.textContent = 'Обе позиции сдвинулись, расстояние то же — и оценка не изменилась. Это главное свойство RoPE.';
    else msg.textContent = 'Оценка зависит только от расстояния m − n. Сдвиньте обе позиции на одинаковое число и проверьте.';
    prevDelta = d; prevScore = s;
    drawCurve();
  };
  A.$('#rp2-shift').addEventListener('click', () => {
    let a = mq() + 10, b = nk() + 10;
    if (Math.max(a, b) > 100) { a -= 60; b -= 60; if (Math.min(a, b) < 0) { a += 50; b += 50; } }
    mq.set(a); nk.set(b); draw2();
  });
  draw2();
});
