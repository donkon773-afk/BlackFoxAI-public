/* Генерация: выбор токена (температура, top-k, top-p) и рост KV-cache. */

/* ================= Сэмплирование ================= */
Atlas.mod('sampling', () => {
  const A = Atlas;
  const barsBox = A.$('#sm-bars'); if (!barsBox) return;
  const PROMPTS = [
    { p: 'Сегодня на улице очень', c: [['холодно', 3.1], ['тепло', 2.8], ['жарко', 2.6], ['солнечно', 2.0], ['ветрено', 1.7], ['сыро', 1.2], ['скользко', 0.9], ['красиво', 0.6], ['шумно', 0.1], ['вкусно', -1.0], ['фиолетово', -2.5], ['квадратно', -3.0]] },
    { p: 'Столица Франции —', c: [['Париж', 7.4], ['город', 3.0], ['Лион', 2.1], ['это', 1.9], ['красивый', 1.2], ['Марсель', 1.0], ['не', 0.6], ['Ницца', 0.2], ['Берлин', -0.4], ['Рим', -0.6], ['банан', -3.5], ['синий', -4.0]] },
    { p: 'Жили-были', c: [['дед', 2.4], ['старик', 2.3], ['король', 2.1], ['три', 2.0], ['кот', 1.8], ['мы', 1.6], ['брат', 1.5], ['однажды', 1.3], ['лиса', 1.2], ['робот', 0.8], ['нейросеть', 0.5], ['в', 0.4]] }
  ];
  let pi = 0, counts = null, last = null;
  const sel = A.$('#sm-prompt');
  PROMPTS.forEach((p, i) => sel.append(A.el('option', { value: i, text: '«' + p.p + ' …»' })));
  const Tg = A.range('sm-t', v => v === 0 ? '0 (greedy)' : A.fix(v, 2), () => render());
  const Kg = A.range('sm-k', v => v >= 12 ? 'выкл.' : String(v), () => render());
  const Pg = A.range('sm-p', v => A.fix(v, 2), () => render());
  const softmax = (z, T) => { const m = Math.max(...z); const e = z.map(v => Math.exp((v - m) / T)); const s = e.reduce((a, b) => a + b, 0); return e.map(v => v / s); };
  const dist = () => {
    const c = PROMPTS[pi].c, z = c.map(x => x[1]), T = Tg();
    const base = softmax(z, 1);
    let p;
    const reason = c.map(() => '');
    if (T === 0) { p = z.map((v, i) => i === z.indexOf(Math.max(...z)) ? 1 : 0); p.forEach((v, i) => { if (!v) reason[i] = 'greedy'; }); return { base, p, reason }; }
    // порядок как в Hugging Face: температура → top-k → top-p (по перенормированным после top-k вероятностям)
    p = softmax(z, T);
    const order = p.map((v, i) => i).sort((a, b) => p[b] - p[a]);
    const k = Kg();
    if (k < 12) order.slice(k).forEach(i => { reason[i] = 'вне top-k'; });
    const kept = order.filter(i => !reason[i]), sk = kept.reduce((s, i) => s + p[i], 0);
    const topP = Pg();
    let acc = 0;
    kept.forEach(i => { if (acc >= topP - 1e-9) reason[i] = 'вне top-p'; acc += p[i] / sk; });
    const keep = p.map((v, i) => reason[i] ? 0 : v), s = keep.reduce((a, b) => a + b, 0);
    return { base, p: keep.map(v => v / s), reason };
  };
  const render = () => {
    const c = PROMPTS[pi].c, { base, p, reason } = dist();
    A.clear(barsBox);
    const maxB = Math.max(...p, ...base);
    c.forEach(([t, z], i) => {
      const row = A.el('div', { style: `display:grid;grid-template-columns:96px 46px 1fr 58px;gap:8px;align-items:center;font-size:13.5px;margin-bottom:5px;${reason[i] ? 'opacity:.45' : ''}` },
        A.el('span', { style: `font-weight:${last === i ? 700 : 500};${reason[i] ? 'text-decoration:line-through' : ''}`, text: t }),
        A.el('span', { class: 'mono small muted', text: A.fix(z, 1) }),
        A.el('div', { style: 'position:relative;height:16px' },
          A.el('div', { style: `position:absolute;inset:0 auto 0 0;width:${base[i] / maxB * 100}%;background:var(--inf);opacity:.18;border-radius:4px` }),
          A.el('div', { style: `position:absolute;left:0;top:3px;bottom:3px;width:${p[i] / maxB * 100}%;background:${last === i ? 'var(--dec)' : 'var(--inf)'};border-radius:3px` })),
        A.el('span', { class: 'mono small', style: 'text-align:right', text: reason[i] ? reason[i] : A.fmt(p[i] * 100, 1) + '%' }));
      if (counts && counts[i]) row.lastChild.textContent += ' · ' + counts[i];
      barsBox.append(row);
    });
    barsBox.append(A.el('p', { class: 'note', text: 'Столбцы: логит · вероятность. Показаны 12 кандидатов из ~128 тысяч токенов словаря; для наглядности вероятности посчитаны только среди них (у остальных токенов логиты гораздо ниже).' }));
    const H = -p.reduce((s, v) => s + (v > 0 ? v * Math.log2(v) : 0), 0);
    A.$('#sm-ent').textContent = A.fix(H, 2) + ' бит';
    A.$('#sm-left').textContent = String(p.filter(v => v > 0).length);
    A.$('#sm-text').innerHTML = `<p style="font-size:18px">${A.esc(PROMPTS[pi].p)} <b style="color:var(--dec)">${last != null ? A.esc(c[last][0]) : '…'}</b></p>`;
  };
  const draw1 = () => {
    const { p } = dist(); let r = Math.random(), i = 0;
    for (; i < p.length - 1; i++) { if (r < p[i]) break; r -= p[i]; }
    return i;
  };
  A.$('#sm-draw').addEventListener('click', () => { counts = null; last = draw1(); A.$('#sm-hist').textContent = ''; render(); });
  A.$('#sm-100').addEventListener('click', () => {
    counts = PROMPTS[pi].c.map(() => 0);
    for (let n = 0; n < 100; n++) counts[draw1()]++;
    last = counts.indexOf(Math.max(...counts));
    const used = counts.filter(Boolean).length;
    A.$('#sm-hist').textContent = `100 выборок: встретилось ${used} разных токенов. Числа после «·» — сколько раз выпал токен. При низкой температуре почти всегда выпадает один и тот же.`;
    render();
  });
  sel.addEventListener('change', () => { pi = +sel.value; last = null; counts = null; A.$('#sm-hist').textContent = ''; render(); });
  render();
});

/* ================= KV-cache ================= */
Atlas.mod('kvcache', () => {
  const A = Atlas;
  const svg = A.$('#kv-grid'); if (!svg) return;
  const PROMPT = ['Мозг', '▁вычис', 'ляет', ',', '▁а', '▁нейро', 'сеть'];
  const GEN = ['▁пред', 'сказы', 'вает', '▁следу', 'ющий', '▁токен', '.'];
  const ALL = PROMPT.concat(GEN), N = ALL.length, LAY = 6, LTOT = 32;
  let pos = 0, phase = 'idle', flash = new Set(), cWith = 0, cWithout = 0, histW = [], histWo = [], sub = 0;
  const cacheEl = A.$('#kv-cache');
  const cellW = 820 / N, cellH = 28, ox = 70, oy = 36;
  const draw = () => {
    A.clear(svg);
    ALL.forEach((t, j) => svg.append(A.s('text', { x: ox + j * cellW + cellW / 2, y: 24, 'text-anchor': 'middle', style: `font-size:11.5px;font-family:var(--font-mono);fill:var(--${j < PROMPT.length ? 'ink' : 'dec'});opacity:${j < pos ? 1 : 0.35}`, text: t })));
    for (let l = 0; l < LAY; l++) {
      svg.append(A.s('text', { x: ox - 8, y: oy + l * cellH + 18, 'text-anchor': 'end', style: 'font-size:11px;fill:var(--muted)', text: 'слой ' + (l === LAY - 1 ? LTOT : l + 1) }));
      for (let j = 0; j < N; j++) {
        let filled = false;
        if (j < pos) {
          if (phase === 'prefill') filled = l < sub;
          // без кэша между шагами ничего не хранится: все столбцы пересчитываются заново
          else if (phase === 'decode' && (j === pos - 1 || !cacheEl.checked)) filled = l < sub;
          else filled = cacheEl.checked || phase === 'done';
        }
        const fl = flash.has(j + ':' + l);
        svg.append(A.s('rect', { x: ox + j * cellW + 2, y: oy + l * cellH + 2, width: cellW - 4, height: cellH - 4, rx: 4,
          style: fl ? 'fill:var(--dec)' : filled ? 'fill:var(--mem);fill-opacity:.75' : 'fill:var(--sunken)' }));
      }
    }
    svg.append(A.s('text', { x: ox - 8, y: oy + 4 * cellH + 2, 'text-anchor': 'end', style: 'font-size:14px;fill:var(--muted)', text: '⋮' }));
    const txt = A.$('#kv-text');
    txt.innerHTML = ALL.slice(0, pos).map((t, j) => `<span style="color:var(--${j < PROMPT.length ? 'ink' : 'dec'});${j < PROMPT.length ? '' : 'font-weight:700'}">${A.esc(t.replace('▁', ' '))}</span>`).join('') || '<span class="muted">Нажмите «Генерировать»</span>';
    A.$('#kv-phase').textContent = phase === 'prefill' ? 'Prefill' : phase === 'decode' ? 'Decode' : phase === 'done' ? 'Готово' : '—';
    A.$('#kv-c1').textContent = A.int(cWith);
    A.$('#kv-c2').textContent = A.int(cWithout);
    A.$('#kv-mem').textContent = A.fmt(pos * 128, 0) + ' КБ';
    chart.redraw();
  };
  const chart = A.canvas(A.$('#kv-chart'), () => {
    const { ctx, w, h } = chart; if (!w) return;
    ctx.clearRect(0, 0, w, h);
    const ymax = Math.max(10, N * (N + 1) / 2 * LTOT);
    const P = A.plot(ctx, { w, h, xmin: 0, xmax: GEN.length, ymin: 0, ymax, yticks: [0, ymax / 2, ymax], yfmt: v => A.big(v), xticks: [0, 2, 4, 6], xfmt: v => 'шаг ' + v, pad: { l: 52, b: 22, t: 16 } });
    A.path(ctx, histWo.map((v, i) => [P.X(i), P.Y(v)]), A.C.dec, 2.5);
    A.path(ctx, histW.map((v, i) => [P.X(i), P.Y(v)]), A.C.mem, 2.5);
    A.text(ctx, '— без кэша', P.x0 + 6, P.y0 + 2, { size: 11, color: A.C.dec, weight: 600 });
    A.text(ctx, '— с кэшем', P.x0 + 90, P.y0 + 2, { size: 11, color: A.C.mem, weight: 600 });
  });
  const reset = () => { pos = 0; phase = 'idle'; flash = new Set(); cWith = 0; cWithout = 0; histW = [0]; histWo = [0]; sub = 0; draw(); };
  // один «кадр» анимации
  const advance = () => {
    flash = new Set();
    if (phase === 'idle') { phase = 'prefill'; pos = PROMPT.length; sub = 0; }
    if (phase === 'prefill') {
      for (let j = 0; j < pos; j++) flash.add(j + ':' + sub);
      sub++;
      if (sub >= LAY) {
        cWith += pos * LTOT; cWithout += pos * LTOT; histW.push(cWith); histWo.push(cWithout);
        histW.shift(); histWo.shift(); histW = [cWith]; histWo = [cWithout];
        phase = 'decode'; sub = LAY;
      }
      return true;
    }
    if (phase === 'decode') {
      if (sub >= LAY) { if (pos >= N) { phase = 'done'; return false; } pos++; sub = 0; }
      const cols = cacheEl.checked ? [pos - 1] : Array.from({ length: pos }, (_, j) => j);
      cols.forEach(j => flash.add(j + ':' + sub));
      sub++;
      if (sub >= LAY) {
        cWith += LTOT; cWithout += pos * LTOT; histW.push(cWith); histWo.push(cWithout);
        if (pos >= N) phase = 'done'; // последний токен готов — сразу завершаем
      }
      return true;
    }
    return false;
  };
  let acc = 0;
  const playBtn = A.$('#kv-play');
  const loop = A.loop(svg, dt => {
    acc += dt;
    if (acc < 0.16) return;
    acc = 0;
    const more = advance(); draw();
    if (!more) { playBtn.textContent = '▶ Генерировать'; return false; }
  }, { autostart: false });
  playBtn.addEventListener('click', () => {
    if (phase === 'done') reset();
    playBtn.textContent = loop.toggle() ? '⏸ Пауза' : '▶ Генерировать';
  });
  A.$('#kv-step').addEventListener('click', () => {
    loop.stop(); playBtn.textContent = '▶ Генерировать';
    if (phase === 'done') reset();
    for (let i = 0; i < LAY; i++) { if (!advance()) break; if (phase === 'decode' && sub >= LAY) break; }
    draw();
  });
  A.$('#kv-reset').addEventListener('click', () => { loop.stop(); playBtn.textContent = '▶ Генерировать'; reset(); });
  cacheEl.addEventListener('change', draw);
  reset();
});
