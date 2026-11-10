/* Карта метро: отрисовка, масштаб, перетаскивание, выбор станции, пересадки, поезда. */
Atlas.mod('metro', () => {
  const A = Atlas, M = window.METRO;
  const view = A.$('#metro-view'), panel = A.$('#metro-panel'), box = A.$('#metro');
  if (!view || !M) return;
  const byId = new Map(M.STATIONS.map(s => [s.id, s]));
  const colorVar = line => 'var(--' + M.LINES[line].color + ')';
  const WRAP = { ext: 18, inf: 16, ring: 20, train: 16, mem: 26, hw: 22, srv: 19 };

  const wrap = (str, max) => {
    const words = str.split(' '), lines = [];
    let cur = '';
    words.forEach(w => {
      if (!cur) cur = w;
      else if ((cur + ' ' + w).length <= max) cur += ' ' + w;
      else { lines.push(cur); cur = w; }
    });
    if (cur) lines.push(cur);
    return lines;
  };

  /* ---------- сборка SVG ---------- */
  const svg = A.s('svg', { viewBox: `0 0 ${M.W} ${M.H}`, role: 'group', 'aria-label': 'Карта метро работы нейросети: 7 линий и их станции' });
  const defs = A.s('defs');
  defs.append(A.s('marker', { id: 'm-arrow', viewBox: '0 0 10 10', refX: '5', refY: '5', markerWidth: '5', markerHeight: '5', orient: 'auto-start-reverse' },
    A.s('path', { d: 'M0,0 L10,5 L0,10 z', style: 'fill: var(--dec)' })));
  svg.append(defs);
  const gBg = A.s('g'), gX = A.s('g'), gL = A.s('g'), gA = A.s('g'), gS = A.s('g'), gT = A.s('g');
  svg.append(gBg, gX, gL, gA, gS, gT);
  view.append(svg); // в DOM до расчёта длин путей для поездов

  // Подложки-бейджи линий (кроме кольца)
  const BADGES = {
    ext: [16, 56, 208, 218], inf: [16, 400, 208, 60], train: [16, 596, 208, 128],
    mem: [16, 830, 208, 60], hw: [16, 990, 208, 60], srv: [16, 1150, 208, 60]
  };
  const lineGroups = {};
  Object.keys(M.LINES).forEach(k => { lineGroups[k] = A.s('g', { 'data-line': k }); gL.append(lineGroups[k]); });

  Object.entries(BADGES).forEach(([k, [x, y, w, h]]) => {
    const L = M.LINES[k];
    const g = A.s('g', { 'data-line': k });
    g.append(A.s('rect', { x, y, width: w, height: h, rx: 14, style: `fill:${colorVar(k)}` }));
    const cy = y + h / 2;
    g.append(A.s('text', { x: x + 16, y: cy - 3, style: 'fill:#fff;font-size:17px;font-weight:700', text: L.name }));
    g.append(A.s('text', { x: x + 16, y: cy + 16, style: 'fill:#fff;font-size:12.5px;opacity:.92', text: L.sub }));
    if (k === 'ext') g.append(A.s('text', { x: x + 16, y: cy + 50, style: 'fill:#fff;font-size:11.5px;opacity:.85', text: 'вливаются в инференс' }),
      A.s('text', { x: x + 16, y: cy + 65, style: 'fill:#fff;font-size:11.5px;opacity:.85', text: 'у входа и у Embedding' }));
    if (k === 'train') g.append(A.s('text', { x: x + 16, y: cy + 40, style: 'fill:#fff;font-size:11.5px;opacity:.85', text: 'вперёд → loss → назад' }));
    lineGroups[k].append(g);
  });

  // Линии
  Object.entries(M.PATHS).forEach(([k, ds]) => {
    ds.forEach(d => {
      lineGroups[k].append(A.s('path', { d, class: 'm-line', style: `stroke:${colorVar(k)};stroke-width:${k === 'ring' ? 11 : 10}` }));
    });
  });
  // Концевые «тупики»
  [['inf', 2100, 430], ['mem', 2060, 860], ['hw', 2080, 1020], ['srv', 1720, 1180], ['srv', 1160, 1290]].forEach(([k, x, y]) => {
    lineGroups[k].append(A.s('line', { x1: x, y1: y - 14, x2: x, y2: y + 14, style: `stroke:${colorVar(k)};stroke-width:8;stroke-linecap:round` }));
  });

  // Аннотации: prefill, decode-петля, подписи кольца
  gA.append(A.s('path', { d: 'M300,346 V334 H1380 V346', style: 'fill:none;stroke:var(--inf);stroke-width:2.5' }));
  gA.append(A.s('text', { x: 1120, y: 324, 'text-anchor': 'middle', class: 'm-note', style: 'fill:var(--inf);font-weight:600',
    text: 'Prefill: весь запрос проходит параллельно, заполняется KV-cache' }));
  gA.append(A.s('path', { d: M.TRAINS.dec.d, style: 'fill:none;stroke:var(--dec);stroke-width:3;stroke-dasharray:9 7', 'marker-end': 'url(#m-arrow)' }));
  gA.append(A.s('text', { x: 1265, y: 377, 'text-anchor': 'middle', class: 'm-note', style: 'fill:var(--dec);font-weight:600',
    text: 'Decode: новый токен снова идёт Embedding → Слои → Logits, K и V берутся из кэша' }));
  gA.append(A.s('text', { x: 1600, y: 208, 'text-anchor': 'middle', style: 'fill:var(--ring);font-size:17px;font-weight:700', text: 'Кольцевая линия · один Transformer-блок' }));
  const ringLap = A.s('text', { x: 1600, y: 232, 'text-anchor': 'middle', style: 'fill:var(--muted);font-size:13px', text: 'круг = один слой; поезд проходит его N раз: 32 у 8B, 80 у 70B, 126 у 405B' });
  gA.append(ringLap);
  gA.append(A.s('text', { x: 1600, y: 294, 'text-anchor': 'middle', class: 'm-note', style: 'fill:var(--ring)', text: '↻ выход блока x′ = вход следующего' }));
  gA.append(A.s('path', { d: 'M780,622 V698', style: 'fill:none;stroke:var(--train);stroke-width:2.5;stroke-dasharray:5 5' }));
  gA.append(A.s('text', { x: 792, y: 665, class: 'm-note', style: 'fill:var(--train);font-size:12px', text: '↺ следующий батч' }));
  gA.append(A.s('text', { x: 470, y: 1236, class: 'm-note', style: 'fill:var(--srv);font-size:12px', text: 'локально' }));
  gA.append(A.s('text', { x: 520, y: 1166, class: 'm-note', style: 'fill:var(--srv);font-size:12px', text: 'облако →' }));

  // Пересадки
  const xferEls = M.XFER.map(([a, b]) => {
    const s1 = byId.get(a), s2 = byId.get(b);
    if (!s1 || !s2) return null;
    const my = (s1.y + s2.y) / 2;
    const d = `M${s1.x},${s1.y} C${s1.x},${my} ${s2.x},${my} ${s2.x},${s2.y}`;
    const p = A.s('path', { d, class: 'm-xfer', style: 'display:none' });
    p.dataset.a = a; p.dataset.b = b;
    gX.append(p);
    return p;
  }).filter(Boolean);
  const related = id => M.XFER.filter(([a, b]) => a === id || b === id).map(([a, b]) => a === id ? b : a);

  // Станции и подписи
  const stnEls = new Map();
  M.STATIONS.forEach(st => {
    const col = colorVar(st.line);
    const title = st.t.split('\n');
    const sub = wrap(st.s, WRAP[st.line] || 18);
    const g = A.s('g', { class: 'm-stn', tabindex: '0', role: 'button', 'aria-label': st.t.replace('\n', ' ') + ': ' + st.s, 'data-id': st.id, 'data-line': st.line });
    g.append(A.s('circle', { class: 'halo', cx: st.x, cy: st.y, r: 22, style: `fill:${col}`, 'fill-opacity': '0.22' }));
    g.append(A.s('circle', { class: 'ring', cx: st.x, cy: st.y, r: st.big ? 12 : 9, style: `stroke:${col}` }));
    if (st.big) g.append(A.s('circle', { cx: st.x, cy: st.y, r: 4.5, style: 'fill:var(--ink)' }));
    // подпись
    const lines = [];
    if (st.lab === 'b') {
      let y = st.y + 30;
      title.forEach(t => { lines.push({ t, y, cls: 'm-t' }); y += 16; });
      y += 1;
      sub.forEach(t => { lines.push({ t, y, cls: 'm-s' }); y += 14; });
    } else {
      let y = st.y - 22;
      for (let i = sub.length - 1; i >= 0; i--) { lines.unshift({ t: sub[i], y, cls: 'm-s' }); y -= 14; }
      y -= 2;
      for (let i = title.length - 1; i >= 0; i--) { lines.unshift({ t: title[i], y, cls: 'm-t' }); y -= 16; }
    }
    lines.forEach(l => g.append(A.s('text', { x: st.x, y: l.y, 'text-anchor': 'middle', class: l.cls, text: l.t })));
    g.append(A.s('title', { text: st.t.replace('\n', ' ') + ' — ' + st.s }));
    g.addEventListener('click', () => { if (!dragMoved) select(st.id, false); });
    g.addEventListener('keydown', e => { if (e.key === 'Enter' || e.key === ' ') { e.preventDefault(); select(st.id, false); } });
    g.addEventListener('pointerenter', () => showXfers(st.id));
    g.addEventListener('pointerleave', () => showXfers(null));
    g.addEventListener('focus', () => showXfers(st.id));
    g.addEventListener('blur', () => showXfers(null));
    gS.append(g);
    stnEls.set(st.id, g);
  });

  /* ---------- поезда ---------- */
  const trains = Object.entries(M.TRAINS).map(([k, cfg]) => {
    const path = A.s('path', { d: cfg.d, style: 'fill:none;stroke:none' });
    gT.append(path);
    const color = k === 'dec' ? 'var(--dec)' : colorVar(k);
    const car = A.s('rect', { x: -15, y: -7, width: 30, height: 14, rx: 7, style: `fill:${color};stroke:var(--surface);stroke-width:3` });
    const g = A.s('g', { 'data-line': k === 'dec' ? 'inf' : k, style: 'pointer-events:none' }, car);
    let label = null;
    if (k === 'inf') {
      label = A.s('text', { x: 0, y: -16, 'text-anchor': 'middle', style: 'font-family:var(--font-mono);font-size:12px;font-weight:600;fill:var(--inf);paint-order:stroke;stroke:var(--surface);stroke-width:4px' });
      g.append(label);
    }
    gT.append(g);
    return { k, path, len: path.getTotalLength(), dur: cfg.dur, g, label, t: k === 'dec' ? 2 : 0 };
  });
  const infStations = M.STATIONS.filter(s => s.line === 'inf');
  let lastLap = -1;
  const placeTrains = dt => {
    trains.forEach(tr => {
      tr.t += dt;
      const f = (tr.t / tr.dur) % 1;
      const p = tr.path.getPointAtLength(f * tr.len);
      const p2 = tr.path.getPointAtLength(Math.min(tr.len, f * tr.len + 1));
      const ang = Math.atan2(p2.y - p.y, p2.x - p.x) * 180 / Math.PI;
      tr.g.setAttribute('transform', `translate(${p.x.toFixed(1)},${p.y.toFixed(1)})`);
      tr.g.firstChild.setAttribute('transform', `rotate(${ang.toFixed(1)})`);
      if (tr.label) {
        let cur = infStations[0];
        infStations.forEach(s => { if (s.x - 20 <= p.x) cur = s; });
        tr.label.textContent = cur.form || '';
      }
      if (tr.k === 'ring') {
        const lap = Math.floor(tr.t / tr.dur) % 32;
        if (lap !== lastLap) { lastLap = lap; ringLap.textContent = `поезд проходит круг N раз · сейчас слой ${lap + 1} из 32 (Llama-3-8B); 80 у 70B, 126 у 405B`; }
      }
    });
  };
  placeTrains(0.6);
  const loop = A.loop(view, dt => { placeTrains(dt); }, { decorative: true });

  /* ---------- масштаб и перетаскивание ---------- */
  let z = 1;
  const zoomOut = A.$('#m-zoom');
  const fitZ = () => view.clientWidth / M.W;
  const applyZoom = (nz, cx, cy) => {
    const old = z;
    nz = A.clamp(nz, Math.min(0.3, fitZ()), 2.5);
    const vx = cx != null ? cx : view.clientWidth / 2, vy = cy != null ? cy : view.clientHeight / 2;
    const mx = (view.scrollLeft + vx) / old, my = (view.scrollTop + vy) / old;
    z = nz;
    svg.setAttribute('width', Math.round(M.W * z));
    svg.setAttribute('height', Math.round(M.H * z));
    view.scrollLeft = mx * z - vx;
    view.scrollTop = my * z - vy;
    if (zoomOut) zoomOut.textContent = Math.round(z * 100) + '%';
  };
  const initialZoom = () => { const f = fitZ(); z = 1; applyZoom(f >= 0.82 ? f : Math.max(0.74, f)); view.scrollLeft = 0; view.scrollTop = 0; };
  initialZoom();
  A.$('#m-in').addEventListener('click', () => applyZoom(z * 1.25));
  A.$('#m-out').addEventListener('click', () => applyZoom(z / 1.25));
  A.$('#m-fit').addEventListener('click', () => { applyZoom(fitZ()); view.scrollLeft = 0; view.scrollTop = 0; });
  view.addEventListener('wheel', e => {
    if (!e.ctrlKey) return;
    e.preventDefault();
    const r = view.getBoundingClientRect();
    applyZoom(z * (e.deltaY < 0 ? 1.12 : 1 / 1.12), e.clientX - r.left, e.clientY - r.top);
  }, { passive: false });

  let drag = null, dragMoved = false;
  view.addEventListener('pointerdown', e => {
    if (e.pointerType !== 'mouse' || e.button !== 0) return;
    drag = { x: e.clientX, y: e.clientY, sl: view.scrollLeft, st: view.scrollTop, id: e.pointerId };
    dragMoved = false;
  });
  window.addEventListener('pointermove', e => {
    if (!drag) return;
    const dx = e.clientX - drag.x, dy = e.clientY - drag.y;
    if (!dragMoved && Math.hypot(dx, dy) > 5) { dragMoved = true; view.classList.add('drag'); }
    if (dragMoved) { view.scrollLeft = drag.sl - dx; view.scrollTop = drag.st - dy; }
  });
  window.addEventListener('pointerup', () => {
    if (!drag) return;
    drag = null;
    view.classList.remove('drag');
    setTimeout(() => { dragMoved = false; }, 0);
  });

  const fullBtn = A.$('#m-full');
  fullBtn.addEventListener('click', () => {
    try {
      if (document.fullscreenElement) document.exitFullscreen();
      else if (box.requestFullscreen) box.requestFullscreen().catch(() => { fullBtn.textContent = 'Недоступно'; });
    } catch (e) { fullBtn.textContent = 'Недоступно'; }
  });
  document.addEventListener('fullscreenchange', () => {
    fullBtn.textContent = document.fullscreenElement ? 'Выйти' : 'На весь экран';
    setTimeout(() => applyZoom(Math.max(fitZ(), 0.5)), 60);
  });

  /* ---------- линии: фильтр ---------- */
  const lineState = {};
  const chipsBox = A.$('#metro-lines');
  Object.entries(M.LINES).forEach(([k, L]) => {
    lineState[k] = true;
    const b = A.el('button', { class: 'chip toggle', type: 'button', 'aria-pressed': 'true', style: `--c:${colorVar(k)}`, text: L.name.split(':')[0] });
    b.addEventListener('click', () => {
      lineState[k] = !lineState[k];
      b.setAttribute('aria-pressed', String(lineState[k]));
      applyDim();
    });
    chipsBox.append(b);
  });
  const applyDim = () => {
    A.$$('[data-line]', svg).forEach(el => el.classList.toggle('m-dim', !lineState[el.getAttribute('data-line')]));
  };

  /* ---------- пересадки ---------- */
  let allX = false, selected = null;
  const showXfers = hoverId => {
    const focus = new Set([hoverId, selected].filter(Boolean));
    xferEls.forEach(p => {
      const on = allX || focus.has(p.dataset.a) || focus.has(p.dataset.b);
      p.style.display = on ? '' : 'none';
      p.style.opacity = (focus.has(p.dataset.a) || focus.has(p.dataset.b)) ? '0.85' : '0.3';
    });
  };
  const xBtn = A.$('#m-xfer');
  xBtn.addEventListener('click', () => { allX = !allX; xBtn.setAttribute('aria-pressed', String(allX)); showXfers(null); });
  const tBtn = A.$('#m-trains');
  if (A.reduced) tBtn.setAttribute('aria-pressed', 'false');
  tBtn.addEventListener('click', () => { const on = loop.toggle(); tBtn.setAttribute('aria-pressed', String(on)); });

  /* ---------- выбор станции ---------- */
  const secName = id => { const a = A.$(`.rail a[href="#${id}"]`); return a ? a.querySelector('.n').textContent + ' · ' + a.querySelector('.t').textContent : id; };
  const select = (id, center) => {
    const st = byId.get(id);
    if (!st) return;
    if (selected && stnEls.get(selected)) stnEls.get(selected).classList.remove('sel');
    selected = id;
    stnEls.get(id).classList.add('sel');
    showXfers(null);
    const L = M.LINES[st.line];
    const rel = related(id);
    A.clear(panel);
    const left = A.el('div', null,
      A.el('span', { class: 'mp-line', style: `--c:${colorVar(st.line)}` }, A.el('i'), L.name),
      A.el('p', { class: 'mp-title', text: st.t.replace('\n', ' ') }),
      A.el('p', { class: 'mp-sub', text: st.s }),
      A.el('p', { class: 'mp-desc', text: st.d }),
      st.f ? A.el('div', { class: 'f', text: st.f }) : null);
    const right = A.el('div', { class: 'mp-side' });
    if (rel.length) {
      right.append(A.el('h5', { text: 'Пересадки' }));
      const chips = A.el('div', { class: 'chips' });
      rel.forEach(r => {
        const rs = byId.get(r);
        chips.append(A.el('button', { class: 'chip', type: 'button', style: `--c:${colorVar(rs.line)}`, text: rs.t.replace('\n', ' '), onclick: () => select(r, true) }));
      });
      right.append(chips);
    }
    right.append(A.el('h5', { text: 'Подробно в атласе' }));
    right.append(A.el('p', null, A.el('a', { href: '#' + (st.sec || 'overview'), text: 'Раздел ' + secName(st.sec || 'overview') + ' →' })));
    right.append(A.el('p', { class: 'note', text: 'Ctrl + колесо — масштаб, перетаскивание — перемещение. Наведите на станцию, чтобы увидеть её пересадки пунктиром.' }));
    panel.append(left, right);
    if (center) {
      const vx = st.x * z - view.clientWidth / 2, vy = st.y * z - view.clientHeight / 2;
      view.scrollTo({ left: vx, top: vy, behavior: A.reduced ? 'auto' : 'smooth' });
    }
  };
  select('in_layers', false);
  window.addEventListener('resize', () => { if (z < fitZ()) applyZoom(fitZ()); });
});
