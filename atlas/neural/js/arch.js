/* Карта архитектур: карточки со схемами, подробности, фильтр по типу данных, таблица сравнения,
   график «вычисления слоя в зависимости от длины последовательности». Данные — arch-data.js. */
(function () {
  'use strict';
  const A = window.Atlas;

  /* ---------- маленькие схемы: viewBox 0 0 160 80 ---------- */
  const st = (o) => Object.entries(o).map(([k, v]) => k + ':' + v).join(';');
  const C = 'var(--arch)', M = 'var(--muted)', HL = 'var(--hw)', SF = 'var(--surface)';
  const node = (x, y, r, fill, stroke) => A.s('circle', { cx: x, cy: y, r, style: st({ fill: fill || SF, stroke: stroke || C, 'stroke-width': 2 }) });
  const line = (x1, y1, x2, y2, s) => A.s('line', { x1, y1, x2, y2, style: s || st({ stroke: M, 'stroke-width': 1, 'stroke-opacity': 0.55 }) });
  const box = (x, y, w, h, fill, stroke, rx) => A.s('rect', { x, y, width: w, height: h, rx: rx == null ? 3 : rx, style: st({ fill: fill || SF, stroke: stroke || C, 'stroke-width': 1.6 }) });
  const txt = (x, y, t, size, fill, anchor) => A.s('text', { x, y, 'text-anchor': anchor || 'middle', style: st({ 'font-size': (size || 9) + 'px', fill: fill || 'var(--ink-2)' }), text: t });
  const arrow = (x1, y1, x2, y2, color, w) => A.s('path', { d: `M${x1},${y1} L${x2},${y2}`, style: st({ stroke: color || M, 'stroke-width': w || 1.4, fill: 'none' }), 'marker-end': 'url(#ar-arrow)' });

  const DRAW = {
    mlp(g) {
      const L = [[30, 3], [80, 4], [130, 2]], P = L.map(([x, n]) => Array.from({ length: n }, (_, i) => [x, 40 + (i - (n - 1) / 2) * 17]));
      for (let l = 0; l < 2; l++) P[l].forEach(a => P[l + 1].forEach(b => g.append(line(a[0], a[1], b[0], b[1]))));
      P.flat().forEach(([x, y]) => g.append(node(x, y, 5.5)));
    },
    cnn(g) {
      const c = 9;
      for (let r = 0; r < 6; r++) for (let q = 0; q < 6; q++) g.append(box(8 + q * c, 13 + r * c, c - 1, c - 1, (r + q) % 3 === 0 ? 'var(--sunken)' : SF, 'var(--rule-strong)', 1));
      g.append(A.s('rect', { x: 7 + c, y: 12 + c, width: 3 * c + 1, height: 3 * c + 1, rx: 2, style: st({ fill: 'none', stroke: HL, 'stroke-width': 2 }) }));
      for (let r = 0; r < 4; r++) for (let q = 0; q < 4; q++) g.append(box(112 + q * c, 22 + r * c, c - 1, c - 1, r === 0 && q === 0 ? 'color-mix(in srgb, var(--hw) 35%, var(--surface))' : SF, 'var(--rule-strong)', 1));
      g.append(A.s('path', { d: `M${8 + 4 * c},${12 + c} L112,22 M${8 + 4 * c},${13 + 4 * c} L112,${22 + c - 1}`, style: st({ stroke: HL, 'stroke-width': 1, 'stroke-dasharray': '3 3', fill: 'none' }) }));
      g.append(txt(36, 77, 'картинка', 8, M), txt(130, 70, 'карта', 8, M));
    },
    rnn(g) {
      const xs = [18, 56, 94, 132];
      xs.forEach((x, i) => {
        g.append(box(x, 28, 22, 18, i === 3 ? 'color-mix(in srgb, var(--arch) 25%, var(--surface))' : SF));
        g.append(txt(x + 11, 41, 'h', 10, 'var(--ink)'));
        g.append(arrow(x + 11, 70, x + 11, 49), txt(x + 11, 79, 'x' + (i + 1), 8, M));
        if (i < 3) g.append(arrow(x + 22, 37, x + 35, 37, C, 1.8));
      });
      g.append(txt(80, 16, 'память передаётся дальше', 8, M));
    },
    gnn(g) {
      const P = [[80, 40], [40, 17], [118, 14], [132, 56], [38, 63], [86, 72], [10, 36], [152, 32]];
      const E = [[0, 1], [0, 2], [0, 3], [0, 4], [0, 5], [1, 6], [2, 7], [3, 7], [4, 6], [1, 2]];
      E.forEach(([a, b]) => g.append(line(P[a][0], P[a][1], P[b][0], P[b][1], st({ stroke: a === 0 ? HL : M, 'stroke-width': a === 0 ? 1.8 : 1, 'stroke-opacity': a === 0 ? 0.9 : 0.5 }))));
      P.forEach(([x, y], i) => g.append(node(x, y, i === 0 ? 8 : 5.5, i === 0 ? 'color-mix(in srgb, var(--arch) 30%, var(--surface))' : SF)));
    },
    vae(g) {
      g.append(A.s('path', { d: 'M12,10 L66,30 L66,50 L12,70 Z', style: st({ fill: 'color-mix(in srgb, var(--arch) 14%, var(--surface))', stroke: C, 'stroke-width': 1.6 }) }));
      g.append(A.s('path', { d: 'M94,30 L148,10 L148,70 L94,50 Z', style: st({ fill: 'color-mix(in srgb, var(--arch) 14%, var(--surface))', stroke: C, 'stroke-width': 1.6 }) }));
      g.append(box(71, 30, 18, 20, 'color-mix(in srgb, var(--hw) 30%, var(--surface))', HL), txt(80, 44, 'z', 10, 'var(--ink)'));
      g.append(txt(34, 44, 'сжать', 8.5), txt(126, 44, 'развернуть', 8.5));
    },
    gan(g) {
      g.append(txt(14, 44, 'шум', 8, M, 'middle'), arrow(26, 40, 38, 40));
      g.append(box(40, 29, 26, 22, 'color-mix(in srgb, var(--arch) 22%, var(--surface))'), txt(53, 44, 'G', 11, 'var(--ink)'));
      g.append(arrow(66, 40, 92, 40, C, 1.8), txt(79, 34, 'подделка', 7.5, M));
      g.append(box(94, 29, 26, 22, 'color-mix(in srgb, var(--hw) 25%, var(--surface))', HL), txt(107, 44, 'D', 11, 'var(--ink)'));
      g.append(arrow(107, 8, 107, 27), txt(107, 6, 'настоящие', 7.5, M));
      g.append(arrow(120, 40, 134, 40), txt(146, 44, '?', 13, 'var(--ink)'));
      g.append(A.s('path', { d: 'M107,52 Q107,72 80,72 Q53,72 53,54', style: st({ fill: 'none', stroke: HL, 'stroke-width': 1.2, 'stroke-dasharray': '3 3' }), 'marker-end': 'url(#ar-arrow)' }));
    },
    diff(g) {
      const r = A.rng(7);
      [0, 1, 2, 3].forEach(k => {
        const x0 = 6 + k * 39, y0 = 18, s = 30;
        g.append(box(x0, y0, s, s, SF, 'var(--rule-strong)', 3));
        const noise = 1 - k / 3;
        for (let i = 0; i < 70; i++) {
          const px = x0 + 2 + r() * (s - 4), py = y0 + 2 + r() * (s - 4);
          const inC = Math.hypot(px - x0 - s / 2, py - y0 - s / 2) < 9;
          if (r() < noise * 0.55 || (inC && r() > noise * 0.7)) g.append(A.s('rect', { x: px, y: py, width: 2, height: 2, style: st({ fill: inC && k > 0 ? C : M, opacity: 0.85 }) }));
        }
        if (k < 3) g.append(arrow(x0 + s + 1, y0 + s / 2, x0 + 38, y0 + s / 2));
      });
      g.append(txt(21, 62, 'шум', 8, M), txt(138, 62, 'картинка', 8, M), txt(80, 74, 'шаг за шагом убираем шум', 8, M));
    },
    tf(g) {
      const xs = [18, 49, 80, 111, 142], y = 62, q = 3;
      xs.forEach((x, i) => { if (i !== q) { const w = [2.6, 1.2, 1.9, 0, 1][i]; g.append(A.s('path', { d: `M${xs[q]},${y - 7} Q${(x + xs[q]) / 2},${y - 18 - Math.abs(x - xs[q]) * 0.38} ${x},${y - 7}`, style: st({ fill: 'none', stroke: C, 'stroke-width': w, 'stroke-opacity': 0.85 }) })); } });
      xs.forEach((x, i) => g.append(node(x, y, 6.5, i === q ? 'color-mix(in srgb, var(--hw) 35%, var(--surface))' : SF, i === q ? HL : C)));
      g.append(txt(80, 78, 'каждый смотрит на всех сразу', 8, M));
    },
    moe(g) {
      g.append(node(14, 40, 6.5, 'color-mix(in srgb, var(--hw) 35%, var(--surface))', HL));
      g.append(A.s('path', { d: 'M40,30 L50,40 L40,50 L30,40 Z', style: st({ fill: SF, stroke: C, 'stroke-width': 1.6 }) }), arrow(21, 40, 28, 40));
      const ys = [6, 24, 42, 60], on = [1, 2];
      ys.forEach((y, i) => {
        const a = on.includes(i);
        g.append(A.s('path', { d: `M50,40 L84,${y + 7}`, style: st({ stroke: a ? C : M, 'stroke-width': a ? 2 : 1, 'stroke-dasharray': a ? '' : '3 3', fill: 'none', 'stroke-opacity': a ? 1 : 0.6 }) }));
        g.append(box(86, y, 40, 14, a ? 'color-mix(in srgb, var(--arch) 30%, var(--surface))' : SF, a ? C : 'var(--rule-strong)'), txt(106, y + 10, 'эксперт ' + (i + 1), 7.5, a ? 'var(--ink)' : M));
        if (a) g.append(A.s('path', { d: `M126,${y + 7} L146,40`, style: st({ stroke: C, 'stroke-width': 1.6, fill: 'none' }) }));
      });
      g.append(node(150, 40, 4, C, C));
    },
    ssm(g) {
      const xs = [14, 46, 78, 110, 142];
      xs.forEach((x, i) => {
        g.append(box(x - 8, 56, 16, 14, SF, 'var(--rule-strong)'), txt(x, 66, 'x' + (i + 1), 7.5, M));
        g.append(arrow(x, 55, x, 34));
        g.append(box(x - 11, 14, 22, 18, i === 4 ? 'color-mix(in srgb, var(--arch) 28%, var(--surface))' : 'color-mix(in srgb, var(--arch) 12%, var(--surface))'));
        if (i < 4) g.append(arrow(x + 11, 23, x + 21, 23, C, 1.8));
      });
      g.append(txt(80, 9, 'состояние одного размера', 8, M));
    }
  };
  A.archSchema = (id, cls) => {
    if (!document.getElementById('ar-arrow')) {
      const defs = A.s('svg', { width: 0, height: 0, 'aria-hidden': 'true', style: 'position:absolute;width:0;height:0;overflow:hidden' },
        A.s('defs', null, A.s('marker', { id: 'ar-arrow', viewBox: '0 0 10 10', refX: '8', refY: '5', markerWidth: '5', markerHeight: '5', orient: 'auto' },
          A.s('path', { d: 'M0,0 L10,5 L0,10 z', style: 'fill:var(--muted)' }))));
      document.body.append(defs);
    }
    const svg = A.s('svg', { viewBox: '0 0 160 80', class: cls || '', 'aria-hidden': 'true' });
    const g = A.s('g'); svg.append(g);
    if (DRAW[id]) DRAW[id](g);
    return svg;
  };
})();

Atlas.mod('archmap', () => {
  const A = Atlas, D = window.ARCH_DATA;
  const grid = A.$('#arch-grid'); if (!grid || !D) return;
  let sel = 'tf', dataSel = null;
  const secName = id => { const a = A.$(`.rail a[href="#${id}"]`); return a ? a.querySelector('.n').textContent + ' · ' + a.querySelector('.t').textContent : id; };
  const cards = D.ARCHS.map(a => {
    const b = A.el('button', { class: 'arch-card', type: 'button', 'aria-pressed': 'false', 'aria-label': a.t + ', ' + a.y },
      A.archSchema(a.id), A.el('span', { class: 'an', text: a.t }), A.el('span', { class: 'ay', text: a.y }));
    b.addEventListener('click', () => { sel = a.id; render(); });
    grid.append(b); return b;
  });
  const fBox = A.$('#arch-data');
  const fBtns = Object.entries(D.DATA).map(([k, t]) => {
    const b = A.el('button', { class: 'chip plain', type: 'button', 'aria-pressed': 'false', text: t });
    b.addEventListener('click', () => { dataSel = dataSel === k ? null : k; render(); });
    fBox.append(b); return [k, b];
  });
  // таблица сравнения
  const tb = A.$('#arch-cmp tbody');
  const rows = D.ARCHS.map(a => {
    const tr = A.el('tr', { style: 'cursor:pointer' },
      A.el('td', { text: a.t }), A.el('td', { class: 'num', text: a.y }),
      A.el('td', { text: a.data.map(k => D.DATA[k]).join(', ') }),
      A.el('td', { text: a.plus[0] }), A.el('td', { text: a.minus[0] }),
      A.el('td', { text: a.steps }), A.el('td', { text: a.mem }));
    tr.addEventListener('click', () => { sel = a.id; render(); A.$('#arch-detail').scrollIntoView({ behavior: A.reduced ? 'auto' : 'smooth', block: 'nearest' }); });
    tb.append(tr); return tr;
  });
  const detail = A.$('#arch-detail');
  const render = () => {
    const a = D.ARCHS.find(x => x.id === sel);
    cards.forEach((b, i) => {
      const x = D.ARCHS[i];
      b.setAttribute('aria-pressed', String(x.id === sel));
      b.classList.toggle('dim', !!dataSel && !x.data.includes(dataSel));
    });
    rows.forEach((tr, i) => {
      const x = D.ARCHS[i];
      tr.classList.toggle('hl', x.id === sel);
      tr.classList.toggle('dim', !!dataSel && !x.data.includes(dataSel));
    });
    fBtns.forEach(([k, b]) => b.setAttribute('aria-pressed', String(k === dataSel)));
    A.$('#arch-data-note').textContent = dataSel
      ? `Для данных «${D.DATA[dataSel]}» подходят: ${D.ARCHS.filter(x => x.data.includes(dataSel)).map(x => x.t).join(', ')}. MLP при этом есть внутри почти любой сети.`
      : 'Выберите тип данных, чтобы подсветить подходящие архитектуры.';
    A.clear(detail);
    const left = A.el('div', null, A.archSchema(a.id, 'big'), A.el('p', { class: 'small', style: 'margin:8px 0 0' }, A.el('b', { text: 'Аналогия. ' }), a.like));
    const right = A.el('div', null,
      A.el('h4', { text: a.t }),
      A.el('p', { class: 'hd-date', text: 'Первые работы: ' + a.y }),
      A.el('div', { class: 'arch-tags' }, a.data.map(k => A.el('span', { class: 'arch-tag', text: D.DATA[k] }))),
      A.el('p', { text: a.idea }),
      A.el('div', { class: 'twocol' },
        A.el('div', null, A.el('p', { class: 'qz-meta', text: 'Сильные стороны' }), A.el('ul', { class: 'plus' }, a.plus.map(t => A.el('li', { text: t })))),
        A.el('div', null, A.el('p', { class: 'qz-meta', text: 'Слабые стороны' }), A.el('ul', { class: 'minus' }, a.minus.map(t => A.el('li', { text: t }))))),
      A.el('p', { class: 'small' }, A.el('b', { text: 'Где применяют: ' }), a.where),
      A.el('p', { class: 'small' }, A.el('b', { text: 'Подробно в атласе: ' }), A.el('a', { href: '#' + a.sec, text: 'раздел ' + secName(a.sec) + ' →' })),
      A.el('p', { class: 'qz-meta', text: 'Первоисточники' }),
      A.el('ul', { class: 'small', style: 'padding-left:1.2em;margin:0' }, a.src.map(s => A.el('li', null, s.a + '. ', A.el('i', { text: s.w }), '. ' + s.v + '. ', A.el('a', { href: s.u, target: '_blank', rel: 'noopener', text: '↗' })))));
    detail.append(left, right);
  };
  render();
});

/* ---------- сколько стоит слой на последовательности длины n ---------- */
Atlas.mod('archcost', () => {
  const A = Atlas;
  const cv = A.$('#ac-chart'); if (!cv) return;
  const N_STATE = 16, K = 3;
  const lgN = A.range('ac-n', v => A.int(Math.pow(10, v)), () => { st.redraw(); upd(); });
  const lgD = A.range('ac-d', v => A.int(Math.pow(2, v)), () => { st.redraw(); upd(); });
  const SER = [
    { k: 'attn', t: 'Внимание (Transformer): n²·d', c: 'inf', f: (n, d) => n * n * d },
    { k: 'rnn', t: 'Рекуррентный слой: n·d²', c: 'train', f: (n, d) => n * d * d },
    { k: 'conv', t: 'Свёртка (k = 3): k·n·d²', c: 'hw', f: (n, d) => K * n * d * d },
    { k: 'ssm', t: 'SSM (N = 16): n·d·N', c: 'mem', f: (n, d) => n * d * N_STATE }
  ];
  const leg = A.$('#ac-legend');
  SER.forEach(s => leg.append(A.el('span', { style: `--c:var(--${s.c})` }, A.el('i'), s.t)));
  const upd = () => {
    const n = Math.round(Math.pow(10, lgN())), d = Math.round(Math.pow(2, lgD()));
    const a = n * n * d, r = n * d * d;
    A.$('#ac-ratio').textContent = a < r ? `внимание дешевле в ${A.fmt(r / a, 1)} раза` : `внимание дороже в ${A.fmt(a / r, 1)} раза`;
    A.$('#ac-seq').textContent = `1 против ${A.int(n)}`;
    A.$('#ac-note').textContent = n < d
      ? `Пока текст короче размерности (n = ${A.int(n)} < d = ${A.int(d)}), внимание даже дешевле рекуррентного слоя, а считается за один параллельный шаг.`
      : `Текст длиннее размерности (n = ${A.int(n)} > d = ${A.int(d)}): внимание обходится дороже рекуррентного слоя и растёт как квадрат длины. Зато рекуррентной сети нужно ${A.int(n)} шагов подряд, а вниманию — один.`;
  };
  const st = A.canvas(cv, () => {
    const { ctx, w, h } = st; if (!w) return;
    ctx.clearRect(0, 0, w, h);
    const d = Math.pow(2, lgD());
    const xs = [10, 100, 1e3, 1e4, 1e5, 1e6];
    const ymin = 1e5, ymax = 1e22;
    const P = A.plot(ctx, { w, h, xmin: 10, xmax: 1e6, ymin, ymax, xlog: true, ylog: true, xticks: xs, xfmt: v => v >= 1e3 ? '10' + A.sup(Math.round(Math.log10(v))) : String(v), yticks: [1e6, 1e10, 1e14, 1e18, 1e22], yfmt: v => '10' + A.sup(Math.round(Math.log10(v))), pad: { l: 44, b: 24, r: 10 } });
    SER.forEach(s => {
      const pts = [];
      for (let i = 0; i <= 120; i++) { const n = Math.pow(10, 1 + i * 5 / 120); pts.push([P.X(n), P.Y(A.clamp(s.f(n, d), ymin, ymax))]); }
      A.path(ctx, pts, A.css('--' + s.c), 2.2);
    });
    const n = Math.pow(10, lgN());
    A.path(ctx, [[P.X(n), P.y0], [P.X(n), P.y0 + P.h]], A.C.muted, 1, [3, 3]);
    SER.forEach(s => A.dot(ctx, P.X(n), P.Y(A.clamp(s.f(n, d), ymin, ymax)), 4.5, A.css('--' + s.c), A.C.surface, 1.5));
    if (d > 10 && d < 1e6) { A.path(ctx, [[P.X(d), P.y0 + P.h - 6], [P.X(d), P.y0 + P.h]], A.C.ink, 2); A.text(ctx, 'n = d', P.X(d) + 4, P.y0 + P.h - 8, { size: 11, color: A.C.muted }); }
    A.text(ctx, 'операций на слой', P.x0 + 6, P.y0 + 12, { size: 11, color: A.C.muted });
    A.text(ctx, 'длина n', P.x0 + P.w, P.y0 + P.h - 6, { size: 11, color: A.C.muted, align: 'right' });
  });
  upd();
});
