/* Работа с моделями: подбор под железо, жизненный цикл облачного запроса, стоимость, бюджет контекста. */

/* ================= Подбор модели под железо ================= */
Atlas.mod('localfit', () => {
  const A = Atlas;
  const tbl = A.$('#lf-table'); if (!tbl) return;
  const K = 1024;
  const MODELS = [
    { n: 'Llama 3.2 1B', p: 1.24e9, kv: 32 * K },
    { n: 'Llama 3.2 3B', p: 3.21e9, kv: 112 * K },
    { n: 'Llama 3.1 8B', p: 8.03e9, kv: 128 * K },
    { n: 'Qwen2.5 14B', p: 14.7e9, kv: 192 * K },
    { n: 'Qwen2.5 32B', p: 32.5e9, kv: 256 * K },
    { n: 'Llama 3.1 70B', p: 70.6e9, kv: 320 * K },
    { n: 'Mixtral 8×7B · MoE', p: 46.7e9, act: 12.9e9, kv: 128 * K },
    { n: 'gpt-oss-20b · MoE', p: 20.9e9, act: 3.6e9, kv: 48 * K, native: 12.8e9 },
    { n: 'gpt-oss-120b · MoE', p: 116.8e9, act: 5.1e9, kv: 72 * K, native: 60.8e9 }
  ];
  const Q = [['FP16', 16], ['Q8_0', 8.5], ['Q5_K_M', 5.7], ['Q4_K_M', 4.85], ['Q3_K_M', 3.9]];
  const devSel = A.$('#lf-dev');
  A.DEVICES.filter(d => !d.multi).forEach(d => devSel.append(A.el('option', { value: d.id, text: d.n })));
  const ram = A.range('lf-ram', v => v + ' ГБ', () => draw());
  const T = A.range('lf-T', v => A.int(Math.pow(2, v)), () => draw());
  devSel.addEventListener('change', () => { const d = A.DEVICES.find(x => x.id === devSel.value); if (d.host) ram.set(Math.min(192, d.host)); draw(); });
  const cell = (m, bytesW, d, ctx) => {
    const GiB = A.GiB, kv = m.kv * ctx, oh = 0.8 * GiB, total = bytesW + kv + oh, cap = A.devUsable(d) * GiB;
    const active = bytesW * (m.act ? m.act / m.p : 1);
    let cls, tps, note = '';
    if (total <= cap) { cls = 'good'; tps = 0.7 * d.bw * 1e9 / (active + kv / 2); }
    else if (d.kind === 'gpu') {
      const frac = A.clamp((cap - kv - oh) / bytesW, 0, 1), off = (1 - frac) * bytesW;
      if (off > ram() * GiB * 0.8) cls = 'bad';
      else { cls = 'warn'; tps = 1 / ((frac * active + kv / 2) / (0.7 * d.bw * 1e9) + (1 - frac) * active / (0.7 * d.hbw * 1e9)); note = A.fmt(frac * 100, 0) + '% в VRAM'; }
    } else cls = 'bad';
    const colr = { good: 'var(--good)', warn: 'var(--warn)', bad: 'var(--bad)' }[cls];
    return A.el('td', { class: 'num', style: `background:color-mix(in srgb, ${colr} 13%, transparent);border-left:3px solid ${colr}` },
      A.el('div', { style: 'font-weight:600', text: A.gb(total, 1) }),
      A.el('div', { class: 'small', style: 'color:var(--ink-2)', text: cls === 'bad' ? 'не хватит' : '≈ ' + A.fmt(tps, tps < 10 ? 1 : 0) + ' ток/с' }),
      note ? A.el('div', { class: 'note', text: note }) : '');
  };
  const draw = () => {
    const d = A.DEVICES.find(x => x.id === devSel.value) || A.DEVICES[0], ctx = Math.pow(2, T());
    A.clear(tbl);
    tbl.append(A.el('thead', null, A.el('tr', null, A.el('th', { text: 'Модель' }), A.el('th', { class: 'num', text: 'Параметры' }),
      Q.map(([q, b]) => A.el('th', { class: 'num', text: `${q} · ${A.fmt(b, 2)} бит` })))));
    const tb = A.el('tbody');
    MODELS.forEach(m => {
      const tr = A.el('tr', null, A.el('td', null, A.el('b', { text: m.n }), m.act ? A.el('div', { class: 'note', text: 'активных ' + A.big(m.act) }) : ''),
        A.el('td', { class: 'num', text: A.big(m.p) }));
      if (m.native) {
        Q.forEach(([q], i) => tr.append(i === 3 ? cell(m, m.native, d, ctx) : A.el('td', { class: 'num muted', text: i === 0 ? 'поставляется' : i === 1 ? 'в MXFP4' : i === 2 ? '(≈4,25 бита) →' : '—' })));
      } else Q.forEach(([, b]) => tr.append(cell(m, m.p * b / 8, d, ctx)));
      tb.append(tr);
    });
    tbl.append(tb);
  };
  devSel.value = 'rtx3060';
  draw();
});

/* ================= Облачный запрос ================= */
Atlas.mod('cloud', () => {
  const A = Atlas;
  const svg = A.$('#cl-svg'); if (!svg) return;
  const g = {
    in: A.range('cl-in', v => A.int(v), () => upd()),
    out: A.range('cl-out', v => A.int(v), () => upd()),
    rtt: A.range('cl-rtt', v => v + ' мс', () => upd()),
    q: A.range('cl-q', v => v + ' мс', () => upd()),
    pf: A.range('cl-pf', v => A.int(v) + ' ток/с', () => upd()),
    tps: A.range('cl-tps', v => v + ' ток/с', () => upd())
  };
  const NODES = [
    [70, 'Приложение', 'собирает messages'], [230, 'Интернет', 'HTTPS / TLS'], [390, 'Шлюз API', 'ключ, лимиты'],
    [550, 'Очередь', 'выбор реплики'], [740, 'Реплика модели', '8 GPU, батч десятков запросов']
  ];
  let t = -1, T = null, dots = [];
  const times = () => {
    const rtt = g.rtt() / 1000, q = g.q() / 1000, pre = g.in() / g.pf(), dec = g.out() / g.tps();
    return { rtt, q, pre, dec, ttft: rtt + q + pre, total: rtt + q + pre + dec };
  };
  const base = () => {
    A.clear(svg);
    svg.append(A.s('path', { d: 'M70,110 H740', style: 'stroke:var(--srv);stroke-width:8;stroke-opacity:.35;fill:none' }));
    NODES.forEach(([x, n, s], i) => {
      if (i === 4) {
        svg.append(A.s('rect', { x: x - 80, y: 60, width: 160, height: 100, rx: 12, style: 'fill:var(--surface-2);stroke:var(--srv);stroke-width:3' }));
        for (let k = 0; k < 8; k++) svg.append(A.s('rect', { x: x - 68 + (k % 4) * 35, y: 72 + Math.floor(k / 4) * 30, width: 28, height: 22, rx: 4, style: 'fill:var(--hw);fill-opacity:.8' }));
        svg.append(A.s('text', { x, y: 150, 'text-anchor': 'middle', style: 'font-size:11px;fill:var(--muted)', text: 'tokenize → prefill → decode' }));
      } else svg.append(A.s('circle', { cx: x, cy: 110, r: 20, style: 'fill:var(--surface);stroke:var(--srv);stroke-width:4' }));
      svg.append(A.s('text', { x, y: 190, 'text-anchor': 'middle', style: 'font-size:13px;font-weight:700;fill:var(--ink)', text: n }));
      svg.append(A.s('text', { x, y: 207, 'text-anchor': 'middle', style: 'font-size:11.5px;fill:var(--muted)', text: s }));
    });
    svg.append(A.s('text', { x: 400, y: 40, 'text-anchor': 'middle', style: 'font-size:12px;fill:var(--muted)', text: '→ запрос: весь контекст в JSON        ← ответ: токены потоком (Server-Sent Events)' }));
  };
  const pkt = A.s('circle', { r: 9, style: 'fill:var(--srv);stroke:var(--surface);stroke-width:3' });
  const upd = () => {
    const tm = times();
    const stat = (k, v) => A.el('div', { class: 'stat' }, A.el('span', { text: k }), A.el('b', { text: v }));
    A.clear(A.$('#cl-stats')).append(stat('Время до первого токена', A.dur(tm.ttft)), stat('Печать ответа', A.dur(tm.dec)), stat('Весь ответ', A.dur(tm.total)),
      stat('Доля prefill', A.fmt(tm.pre / tm.total * 100, 0) + '%'));
    const tl = A.clear(A.$('#cl-time')), W = 860;
    const segs = [['сеть', tm.rtt / 2, 'base'], ['очередь', tm.q, 'warn'], ['prefill', tm.pre, 'inf'], ['сеть', tm.rtt / 2, 'base'], ['decode (печать)', tm.dec, 'dec']];
    let x = 20;
    segs.forEach(([n, v, c]) => {
      const w = v / tm.total * W;
      const r = A.s('rect', { x, y: 12, width: Math.max(1, w), height: 26, style: `fill:var(--${c});fill-opacity:.85` });
      A.tipOn(r, () => `${n}: ${A.dur(v)}`); tl.append(r);
      if (w > 70) tl.append(A.s('text', { x: x + w / 2, y: 30, 'text-anchor': 'middle', style: 'font-size:11.5px;fill:#fff;font-weight:600;pointer-events:none', text: `${n} ${A.dur(v)}` }));
      x += w;
    });
    const tx = 20 + (tm.ttft) / tm.total * W;
    tl.append(A.s('line', { x1: tx, y1: 6, x2: tx, y2: 44, style: 'stroke:var(--ink);stroke-width:2' }));
    tl.append(A.s('text', { x: Math.min(tx, 820), y: 60, 'text-anchor': 'middle', style: 'font-size:11.5px;fill:var(--ink)', text: 'первый токен' }));
  };
  const btn = A.$('#cl-send');
  const loop = A.loop(svg, dt => {
    if (t < 0) return false;
    t += dt;
    const tm = T, scale = Math.min(1, 5 / tm.total), rt = t / scale;
    const fwdEnd = tm.rtt / 2 + tm.q + tm.pre, backStart = fwdEnd, backEnd = tm.total;
    if (rt < fwdEnd) {
      const f = rt < tm.rtt / 2 ? rt / (tm.rtt / 2) * 0.5 : rt < tm.rtt / 2 + tm.q ? 0.5 + (rt - tm.rtt / 2) / tm.q * 0.3 : 0.8 + (rt - tm.rtt / 2 - tm.q) / tm.pre * 0.2;
      pkt.setAttribute('cx', 70 + (740 - 70) * Math.min(1, f)); pkt.setAttribute('cy', 110);
    } else {
      pkt.setAttribute('cx', 740);
      const n = Math.floor((rt - backStart) / (backEnd - backStart) * 14);
      while (dots.length < Math.min(14, n)) { const c = A.s('circle', { r: 5, cy: 110, cx: 700, style: 'fill:var(--dec)' }); c.dataset.b = rt; svg.append(c); dots.push(c); }
      dots.forEach(c => { const age = rt - +c.dataset.b, x = 700 - age / Math.max(0.3, tm.rtt) * 300 * scale * 3; c.setAttribute('cx', Math.max(70, x)); c.style.opacity = x < 90 ? '0.25' : '1'; });
    }
    if (rt > tm.total + tm.rtt) { btn.textContent = '▶ Отправить запрос'; t = -1; return false; }
  }, { autostart: false });
  btn.addEventListener('click', () => {
    base(); svg.append(pkt); dots = []; T = times(); t = 0; btn.textContent = '… идёт';
    loop.start();
  });
  base(); upd();
});

/* ================= Стоимость ================= */
Atlas.mod('cost', () => {
  const A = Atlas;
  const out = A.$('#cost-out'); if (!out) return;
  const tok = A.range('cost-tok', v => A.big(Math.pow(10, v)), () => upd());
  const share = A.range('cost-share', v => v + '%', () => upd());
  const num = id => { const v = parseFloat(A.$('#' + id).value); return Number.isFinite(v) ? v : 0; };
  ['cost-pin', 'cost-pout', 'cost-w', 'cost-kwh', 'cost-tps', 'cost-hw'].forEach(id => A.$('#' + id).addEventListener('input', () => upd()));
  const upd = () => {
    const perDay = Math.pow(10, tok()), s = share() / 100, outT = perDay * s, inT = perDay - outT;
    const cloud = 30 * (inT * num('cost-pin') + outT * num('cost-pout')) / 1e6;
    const tps = Math.max(1, num('cost-tps')), hours = (outT / tps + inT / (tps * 20)) / 3600;
    const energy = 30 * hours * num('cost-w') / 1000 * num('cost-kwh'), amort = num('cost-hw') / 36, local = energy + amort;
    const stat = (k, v) => A.el('div', { class: 'stat' }, A.el('span', { text: k }), A.el('b', { text: v }));
    const usd = v => '$' + A.fmt(v, v < 10 ? 2 : 0);
    A.clear(out).append(stat('Облако в месяц', usd(cloud)), stat('Локально в месяц', usd(local)), stat('из них электричество', usd(energy)), stat('Работа GPU в день', A.fmt(hours, 1) + ' ч'));
    A.$('#cost-note').textContent = hours > 24
      ? 'Одна локальная видеокарта не успеет обработать такой объём за сутки: нужны несколько GPU или облако.'
      : `${cloud < local ? 'При таком объёме облако дешевле' : 'При таком объёме локальный запуск дешевле'}. Сравнение честно только при сопоставимом качестве моделей: локально обычно доступны модели меньшего размера, чем в облаке. Prefill локально принят в 20 раз быстрее генерации.`;
  };
  upd();
});

/* ================= Бюджет контекста ================= */
Atlas.mod('promptbudget', () => {
  const A = Atlas;
  const bar = A.$('#pb-bar'); if (!bar) return;
  const PARTS = [['sys', 'Системный промпт', 'base'], ['ex', 'Примеры', 'train'], ['doc', 'Документы', 'ext'], ['hist', 'История', 'mem'], ['q', 'Вопрос', 'inf'], ['out', 'Ответ', 'dec']];
  const g = {};
  PARTS.forEach(([k]) => { g[k] = A.range('pb-' + k, v => A.int(v), () => upd()); });
  const win = A.$('#pb-win');
  win.addEventListener('change', () => upd());
  const uSt = A.canvas(A.$('#pb-u'), () => drawU());
  function drawU() {
    const { ctx, w, h } = uSt; if (!w) return;
    ctx.clearRect(0, 0, w, h);
    const P = A.plot(ctx, { w, h, xmin: 0, xmax: 1, ymin: 0.4, ymax: 1, yticks: [0.5, 0.75, 1], yfmt: v => A.fmt(v * 100, 0) + '%', xticks: [0, 0.5, 1], xfmt: v => v === 0 ? 'начало' : v === 1 ? 'конец' : 'середина', pad: { l: 40, b: 22, t: 6 } });
    const acc = x => 0.56 + 0.3 * Math.pow(2 * x - 1, 2) + 0.06 * (x > 0.9 ? 1 : 0) * (x - 0.9) * 10;
    const pts = []; for (let i = 0; i <= 100; i++) pts.push([P.X(i / 100), P.Y(acc(i / 100))]);
    A.path(ctx, pts, A.C.srv, 2.5);
    // где лежат части промпта
    const vals = PARTS.slice(0, 5).map(([k]) => g[k]()), tot = vals.reduce((a, b) => a + b, 0) || 1;
    let x = 0;
    PARTS.slice(0, 5).forEach(([k, n, c], i) => { const mid = (x + vals[i] / 2) / tot; x += vals[i]; if (vals[i]) A.dot(ctx, P.X(mid), P.Y(acc(mid)), 5, A.C[c], A.C.surface, 2); });
  }
  const upd = () => {
    const W = +win.value, vals = PARTS.map(([k]) => g[k]()), used = vals.reduce((a, b) => a + b, 0);
    A.clear(bar);
    const scaleMax = Math.max(W, used), X = v => v / scaleMax * 880;
    let x = 10;
    PARTS.forEach(([k, n, c], i) => {
      const w = X(vals[i]); if (!vals[i]) return;
      const r = A.s('rect', { x, y: 16, width: Math.max(1, w), height: 30, style: `fill:var(--${c});fill-opacity:.85` });
      A.tipOn(r, () => `${n}: ${A.int(vals[i])} токенов`); bar.append(r);
      if (w > 64) bar.append(A.s('text', { x: x + w / 2, y: 36, 'text-anchor': 'middle', style: 'font-size:11px;fill:#fff;font-weight:600;pointer-events:none', text: n }));
      x += w;
    });
    const wx = 10 + X(W);
    bar.append(A.s('line', { x1: wx, y1: 8, x2: wx, y2: 56, style: 'stroke:var(--ink);stroke-width:2.5' }));
    bar.append(A.s('text', { x: Math.min(wx, 880), y: 72, 'text-anchor': wx > 800 ? 'end' : 'middle', style: 'font-size:12px;fill:var(--ink);font-weight:600', text: 'окно ' + A.int(W) }));
    const stat = (k, v) => A.el('div', { class: 'stat' }, A.el('span', { text: k }), A.el('b', { text: v }));
    const over = used > W;
    A.clear(A.$('#pb-stats')).append(
      stat('Занято', A.int(used) + ' ток.'), stat('Окна', A.fmt(used / W * 100, 1) + '%'),
      stat('KV-cache (8B, FP16)', A.gb(used * 131072)),
      A.el('div', { class: 'stat' }, A.el('span', { text: 'Статус' }), A.el('b', { html: over ? '<span class="pill bad">не помещается: обрежется</span>' : used / W > 0.8 ? '<span class="pill warn">почти полон</span>' : '<span class="pill good">помещается</span>' })));
    uSt.redraw();
  };
  upd();
});
