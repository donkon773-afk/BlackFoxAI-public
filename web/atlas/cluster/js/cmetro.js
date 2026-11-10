
Atlas.mod('cmetro', () => {
  const A = Atlas, M = window.CMETRO, D = window.BFX;
  const view = A.$('#metro-view'), panel = A.$('#metro-panel'), box = A.$('#metro');
  if (!view || !M) return;
  const byId = new Map(M.STATIONS.map(s => [s.id, s]));
  const colorVar = line => 'var(--' + M.LINES[line].color + ')';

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

  const nLines = Object.keys(M.LINES).length, nSt = M.STATIONS.length;
  const plural = (n, a, b, c) => { const x = n % 10, y = n % 100; return x === 1 && y !== 11 ? a : x >= 2 && x <= 4 && (y < 12 || y > 14) ? b : c; };
  const countText = `${nLines} ${plural(nLines, 'линия', 'линии', 'линий')} · ${nSt} ${plural(nSt, 'станция', 'станции', 'станций')}`;
  const cnt = A.$('#m-count'); if (cnt) cnt.textContent = countText;
  const svg = A.s('svg', { viewBox: `0 0 ${M.W} ${M.H}`, role: 'group', 'aria-label': `Карта метро кластера BlackFox: ${countText}, станции — компоненты и порты` });
  const defs = A.s('defs');
  defs.append(A.s('marker', { id: 'cm-arrow', viewBox: '0 0 10 10', refX: '5', refY: '5', markerWidth: '5', markerHeight: '5', orient: 'auto-start-reverse' },
    A.s('path', { d: 'M0,0 L10,5 L0,10 z', style: 'fill: var(--ink)' })));
  svg.append(defs);
  const gX = A.s('g'), gL = A.s('g'), gA = A.s('g'), gS = A.s('g'), gT = A.s('g');
  svg.append(gX, gL, gA, gS, gT);
  view.append(svg);

  const lineGroups = {};
  Object.keys(M.LINES).forEach(k => { lineGroups[k] = A.s('g', { 'data-line': k }); gL.append(lineGroups[k]); });

  
  Object.entries(M.LINES).forEach(([k, L]) => {
    const [x, y, w, h] = k === 'dec' ? [M.X_SEC - 104, 14, 208, 60] : [16, M.Y[k] - 30, 208, 60];
    const g = A.s('g', { 'data-line': k });
    g.append(A.s('rect', { x, y, width: w, height: h, rx: 14, style: `fill:${colorVar(k)}` }));
    g.append(A.s('text', { x: x + 16, y: y + h / 2 - 3, style: 'fill:#fff;font-size:17px;font-weight:700', text: L.name }));
    g.append(A.s('text', { x: x + 16, y: y + h / 2 + 16, style: 'fill:#fff;font-size:12.5px;opacity:.92', text: L.sub }));
    lineGroups[k].append(g);
  });

  
  Object.entries(M.PATHS).forEach(([k, ds]) => ds.forEach(d =>
    lineGroups[k].append(A.s('path', { d, class: 'm-line', style: `stroke:${colorVar(k)};stroke-width:10` }))));
  
  const RE = M.RING_END || 1700;
  lineGroups.ring.append(A.s('line', { x1: RE, y1: M.Y.ring - 14, x2: RE, y2: M.Y.ring + 14, style: 'stroke:var(--ring);stroke-width:8;stroke-linecap:round' }));

  
  gA.append(A.s('path', { d: M.REQ.d, style: 'fill:none;stroke:var(--ink);stroke-width:2.5;stroke-dasharray:8 7;opacity:.55', 'marker-end': 'url(#cm-arrow)' }));
  const RL = (M.REQ && M.REQ.label) || { x: 846, y: 634 };
  gA.append(A.s('text', { x: RL.x, y: RL.y, 'text-anchor': 'end', class: 'm-note', style: 'fill:var(--ink-2);font-weight:600', text: 'путь запроса: хаб → узел → LLM-сервер' }));
  gA.append(A.s('text', { x: RL.x, y: RL.y + 18, 'text-anchor': 'end', class: 'm-note', style: 'fill:var(--muted);font-size:12px', text: 'и обратно стримом токенов' }));
  (M.NOTES || []).forEach(n => gA.append(A.s('text', { x: n.x, y: n.y, class: 'm-note', style: `fill:var(--${n.muted ? 'muted' : n.line});font-size:12px`, text: n.text })));

  
  const xferEls = M.XFER.map(([a, b]) => {
    const s1 = byId.get(a), s2 = byId.get(b);
    if (!s1 || !s2) return null;
    const my = (s1.y + s2.y) / 2;
    const d = s1.y === s2.y
      ? `M${s1.x},${s1.y} Q${(s1.x + s2.x) / 2},${s1.y - 70} ${s2.x},${s2.y}`
      : `M${s1.x},${s1.y} C${s1.x},${my} ${s2.x},${my} ${s2.x},${s2.y}`;
    const p = A.s('path', { d, class: 'm-xfer', style: 'display:none' });
    p.dataset.a = a; p.dataset.b = b;
    gX.append(p);
    return p;
  }).filter(Boolean);
  const related = id => M.XFER.filter(([a, b]) => a === id || b === id).map(([a, b]) => a === id ? b : a);

  
  const stnEls = new Map();
  let dragMoved = false;
  M.STATIONS.forEach(st => {
    const col = colorVar(st.line);
    const title = st.t.split('\n');
    const g = A.s('g', { class: 'm-stn' + (st.dim ? ' m-off' : '') + (st.since && st.since > (M.SNAP || '') ? ' m-new' : ''), tabindex: '0', role: 'button',
      'aria-label': st.t.replace('\n', ' ') + ': ' + st.s, 'data-id': st.id, 'data-line': st.line });
    g.append(A.s('circle', { class: 'halo', cx: st.x, cy: st.y, r: 22, style: `fill:${col}`, 'fill-opacity': '0.22' }));
    g.append(A.s('circle', { class: 'ring', cx: st.x, cy: st.y, r: st.big ? 12 : 9, style: `stroke:${col}` + (st.dim ? ';stroke-dasharray:4 3' : '') }));
    if (st.big) g.append(A.s('circle', { cx: st.x, cy: st.y, r: 4.5, style: 'fill:var(--ink)' }));
    if (st.lab === 'r') {
      const sub = wrap(st.s, 24);
      const n = title.length * 16 + sub.length * 14;
      let y = st.y - n / 2 + 12;
      title.forEach(t => { g.append(A.s('text', { x: st.x + 24, y, class: 'm-t', text: t })); y += 16; });
      sub.forEach(t => { g.append(A.s('text', { x: st.x + 24, y, class: 'm-s', text: t })); y += 14; });
    } else {
      const sub = wrap(st.s, 19);
      let y = st.y + 30;
      title.forEach(t => { g.append(A.s('text', { x: st.x, y, 'text-anchor': 'middle', class: 'm-t', text: t })); y += 16; });
      y += 1;
      sub.forEach(t => { g.append(A.s('text', { x: st.x, y, 'text-anchor': 'middle', class: 'm-s', text: t })); y += 14; });
    }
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

  
  const trains = Object.entries(M.TRAINS).map(([k, cfg]) => {
    const path = A.s('path', { d: cfg.d, style: 'fill:none;stroke:none' });
    gT.append(path);
    const car = A.s('rect', { x: -15, y: -7, width: 30, height: 14, rx: 7, style: `fill:${colorVar(k)};stroke:var(--surface);stroke-width:3` });
    const g = A.s('g', { 'data-line': k, style: 'pointer-events:none' }, car);
    gT.append(g);
    return { k, path, len: path.getTotalLength(), dur: cfg.dur, g, t: (k.length * 1.7) % cfg.dur };
  });
  const reqPath = A.s('path', { d: M.REQ.d, style: 'fill:none;stroke:none' });
  gT.append(reqPath);
  const reqLen = reqPath.getTotalLength();
  const reqLabel = A.s('text', { x: 14, y: 4, style: 'font-family:var(--font-mono);font-size:12px;font-weight:600;fill:var(--ink);paint-order:stroke;stroke:var(--surface);stroke-width:4px' });
  const reqG = A.s('g', { style: 'pointer-events:none' },
    A.s('circle', { r: 8, style: 'fill:var(--ink);stroke:var(--surface);stroke-width:3' }), reqLabel);
  gT.append(reqG);
  let reqT = 0;
  const place = dt => {
    trains.forEach(tr => {
      tr.t += dt;
      const f = (tr.t / tr.dur) % 1;
      const p = tr.path.getPointAtLength(f * tr.len);
      const p2 = tr.path.getPointAtLength(Math.min(tr.len, f * tr.len + 1));
      const ang = Math.atan2(p2.y - p.y, p2.x - p.x) * 180 / Math.PI;
      tr.g.setAttribute('transform', `translate(${p.x.toFixed(1)},${p.y.toFixed(1)})`);
      tr.g.firstChild.setAttribute('transform', `rotate(${ang.toFixed(1)})`);
    });
    reqT += dt;
    const ph = (reqT / M.REQ.dur) % 2;
    const down = ph < 1;
    const f = A.ease(down ? ph : 2 - ph);
    const p = reqPath.getPointAtLength(f * reqLen);
    reqG.setAttribute('transform', `translate(${p.x.toFixed(1)},${p.y.toFixed(1)})`);
    reqLabel.textContent = down ? (f < 0.55 ? 'промпт → узел' : 'промпт → LLM') : (f > 0.55 ? 'токены → узел' : 'токены → хаб');
  };
  place(0.8);
  const loop = A.loop(view, dt => { place(dt); }, { decorative: true });

  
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
  const initialZoom = () => { const f = fitZ(); z = 1; applyZoom(f >= 0.82 ? f : Math.max(0.72, f)); view.scrollLeft = 0; view.scrollTop = 0; };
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

  let drag = null;
  view.addEventListener('pointerdown', e => {
    if (e.pointerType !== 'mouse' || e.button !== 0) return;
    drag = { x: e.clientX, y: e.clientY, sl: view.scrollLeft, st: view.scrollTop };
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

  
  const lineState = {};
  const chipsBox = A.$('#metro-lines');
  Object.entries(M.LINES).forEach(([k, L]) => {
    lineState[k] = true;
    const b = A.el('button', { class: 'chip toggle', type: 'button', 'aria-pressed': 'true', style: `--c:${colorVar(k)}`, text: L.name });
    b.addEventListener('click', () => {
      lineState[k] = !lineState[k];
      b.setAttribute('aria-pressed', String(lineState[k]));
      A.$$('[data-line]', svg).forEach(el => el.classList.toggle('m-dim', !lineState[el.getAttribute('data-line')]));
    });
    chipsBox.append(b);
  });

  
  let allX = false, selected = null;
  const showXfers = hoverId => {
    const focus = new Set([hoverId, selected].filter(Boolean));
    xferEls.forEach(p => {
      const near = focus.has(p.dataset.a) || focus.has(p.dataset.b);
      p.style.display = (allX || near) ? '' : 'none';
      p.style.opacity = near ? '0.85' : '0.3';
    });
  };
  const xBtn = A.$('#m-xfer');
  xBtn.addEventListener('click', () => { allX = !allX; xBtn.setAttribute('aria-pressed', String(allX)); showXfers(null); });
  const nBtn = A.$('#m-new');
  if (nBtn) nBtn.addEventListener('click', () => { const on = nBtn.getAttribute('aria-pressed') !== 'true'; nBtn.setAttribute('aria-pressed', String(on)); svg.classList.toggle('only-new', on); });
  const tBtn = A.$('#m-trains');
  if (A.reduced) tBtn.setAttribute('aria-pressed', 'false');
  tBtn.addEventListener('click', () => { const on = loop.toggle(); tBtn.setAttribute('aria-pressed', String(on)); });

  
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
      A.el('p', { class: 'mp-sub', text: st.s + (st.since && st.since > (M.SNAP || '') ? ' · новое с ' + st.since.slice(8, 10) + '.' + st.since.slice(5, 7) : '') }),
      A.el('p', { class: 'mp-desc', text: st.d }),
      st.f ? A.el('div', { class: 'f wrap', text: st.f }) : null);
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
    right.append(A.el('h5', { text: 'Подробно на этой странице' }));
    right.append(A.el('p', null, A.el('a', { href: '#' + (st.sec || 'arch'), text: 'Раздел ' + secName(st.sec || 'arch') + ' →' })));
    if (st.atlas && st.atlas.length) {
      right.append(A.el('h5', { text: 'Основы в «Атласе нейросети»' }));
      const p = A.el('p', { class: 'atlas-links' });
      st.atlas.forEach(a => p.append(D.atlasLink(a)));
      right.append(p);
    }
    panel.append(left, right);
    if (center) {
      const vx = st.x * z - view.clientWidth / 2, vy = st.y * z - view.clientHeight / 2;
      view.scrollTo({ left: vx, top: vy, behavior: A.reduced ? 'auto' : 'smooth' });
    }
  };
  select('hub_router', false);
  window.addEventListener('resize', () => { if (z < fitZ()) applyZoom(fitZ()); });
});
