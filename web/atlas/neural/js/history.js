/* История ИИ: лента событий по семействам и эпохам. Данные — history-data.js. */
Atlas.mod('history', () => {
  const A = Atlas, H = window.HISTORY_DATA;
  const view = A.$('#hist-view'); if (!view || !H) return;
  const { ERAS, FAMS, EVENTS } = H;
  const famKeys = Object.keys(FAMS);
  const LW = 168, TOP = 44, LANE = 30, AX = 34;
  const W = LW + ERAS.reduce((s, e) => s + e.w, 0) + 16;
  const Hh = TOP + famKeys.length * LANE + AX;
  const col = f => 'var(--' + FAMS[f].c + ')';

  /* ---------- шкала времени: у каждой эпохи своя ширина ---------- */
  const eraX = []; let acc = LW;
  ERAS.forEach(e => { eraX.push(acc); acc += e.w; });
  const X = y => {
    let i = ERAS.findIndex(e => y >= e.y0 && y < e.y1);
    if (i < 0) i = y < ERAS[0].y0 ? 0 : ERAS.length - 1;
    const e = ERAS[i];
    return eraX[i] + A.clamp((y - e.y0) / (e.y1 - e.y0), 0, 1) * e.w;
  };
  const eraOf = y => ERAS.find(e => y >= e.y0 && y < e.y1) || ERAS[ERAS.length - 1];

  /* события одного года и семейства разводим по ширине года */
  const groups = new Map();
  EVENTS.forEach(ev => { if (Number.isInteger(ev.y)) { const k = ev.f + ev.y; groups.set(k, (groups.get(k) || []).concat(ev)); } });
  EVENTS.forEach(ev => {
    if (Number.isInteger(ev.y)) { const g = groups.get(ev.f + ev.y); ev.yy = ev.y + (g.indexOf(ev) + 1) / (g.length + 1); }
    else ev.yy = ev.y;
    ev.px = X(ev.yy); ev.era = eraOf(ev.yy).id;   // px — координата точки (ev.x — текст события)
    ev.ly = TOP + famKeys.indexOf(ev.f) * LANE + LANE / 2; ev.dy = 0;
  });
  famKeys.forEach(f => {
    const row = EVENTS.filter(e => e.f === f).sort((a, b) => a.px - b.px);
    for (let i = 1; i < row.length; i++) if (row[i].px - row[i - 1].px < 15) row[i].dy = row[i - 1].dy === 0 ? 8 : (row[i - 1].dy > 0 ? -8 : 8);
  });
  const order = EVENTS.slice().sort((a, b) => a.yy - b.yy);

  /* ---------- состояние ---------- */
  const famOn = {}; famKeys.forEach(f => { famOn[f] = true; });
  let sel = 'transformer';
  const visible = () => order.filter(e => famOn[e.f]);

  /* ---------- SVG ---------- */
  const svg = A.s('svg', { viewBox: `0 0 ${W} ${Hh}`, role: 'group', 'aria-label': 'Лента истории ИИ: события по семействам и эпохам' });
  view.append(svg);
  const gEra = A.s('g'), gLane = A.s('g'), gAx = A.s('g'), gEv = A.s('g'), gLab = A.s('g');
  svg.append(gEra, gLane, gAx, gEv, gLab);
  const yBot = TOP + famKeys.length * LANE;

  const eraEls = ERAS.map((e, i) => {
    const g = A.s('g', { class: 'h-era', 'data-era': e.id });
    const r = A.s('rect', { x: eraX[i], y: 0, width: e.w, height: yBot, style: `fill:${i % 2 ? 'var(--surface)' : 'var(--surface-2)'}` });
    g.append(r,
      A.s('text', { x: eraX[i] + 8, y: 17, style: 'font-size:12.5px;font-weight:700;fill:var(--ink)', text: e.t }),
      A.s('text', { x: eraX[i] + 8, y: 32, style: 'font-size:11px;fill:var(--muted);font-family:var(--font-mono)', text: e.s }));
    g.addEventListener('click', () => pickEra(e.id));
    gEra.append(g);
    return { g, r, e };
  });
  const laneEls = {};
  famKeys.forEach((f, i) => {
    const y = TOP + i * LANE + LANE / 2;
    const g = A.s('g');
    g.append(A.s('line', { x1: LW - 6, x2: W - 8, y1: y, y2: y, style: `stroke:${col(f)};stroke-opacity:.28;stroke-width:2` }),
      A.s('circle', { cx: 14, cy: y, r: 5, style: `fill:${col(f)}` }),
      A.s('text', { x: 26, y: y + 4, class: 'h-lane-t', style: 'fill:var(--ink-2)', text: FAMS[f].t }));
    gLane.append(g); laneEls[f] = g;
  });
  // ось
  gAx.append(A.s('line', { x1: LW, x2: W - 8, y1: yBot + 0.5, y2: yBot + 0.5, style: 'stroke:var(--rule-strong)' }));
  const ticks = [1940, 1950, 1960, 1970, 1980, 1990, 2000, 2006, 2008, 2010, 2012, 2014, 2016, 2017, 2018, 2019, 2020, 2021, 2022, 2023, 2024, 2025];
  ticks.forEach(t => {
    const x = X(t);
    gAx.append(A.s('line', { x1: x, x2: x, y1: yBot, y2: yBot + 5, style: 'stroke:var(--rule-strong)' }),
      A.s('text', { x: x + (t >= 2017 ? X(t + 1) - x : 0) / 2, y: yBot + 18, 'text-anchor': 'middle', style: 'font-size:10.5px;fill:var(--muted);font-family:var(--font-mono)', text: String(t) }));
  });

  const evEls = new Map();
  EVENTS.forEach(ev => {
    const g = A.s('g', { class: 'h-ev', role: 'button', tabindex: '-1', 'aria-label': `${ev.d}: ${ev.t}`, 'data-id': ev.id });
    g.append(A.s('circle', { class: 'halo', cx: ev.px, cy: ev.ly + ev.dy, r: 13, style: `fill:${col(ev.f)};fill-opacity:0` }),
      A.s('circle', { class: 'dotc', cx: ev.px, cy: ev.ly + ev.dy, r: 6.5, style: `fill:${col(ev.f)}` }));
    g.addEventListener('click', () => select(ev.id, true));
    gEv.append(g); evEls.set(ev.id, g);
  });
  A.tipOn(svg, e => {
    const g = e.target.closest && e.target.closest('.h-ev');
    if (!g) return null;
    const ev = EVENTS.find(x => x.id === g.dataset.id);
    return `<b>${A.esc(ev.d)}</b> · ${A.esc(ev.t)}`;
  });

  /* ---------- фильтры ---------- */
  const famBox = A.$('#hist-fams');
  const famBtns = famKeys.map(f => {
    const b = A.el('button', { class: 'chip toggle', type: 'button', 'aria-pressed': 'true', style: `--c:${col(f)}`, text: FAMS[f].t });
    b.addEventListener('click', () => {
      famOn[f] = !famOn[f];
      if (!famKeys.some(k => famOn[k])) famOn[f] = true;
      b.setAttribute('aria-pressed', String(famOn[f]));
      applyFilter();
    });
    famBox.append(b); return b;
  });
  const allBtn = A.$('#hist-all');
  if (allBtn) allBtn.addEventListener('click', () => { famKeys.forEach((f, i) => { famOn[f] = true; famBtns[i].setAttribute('aria-pressed', 'true'); }); applyFilter(); });
  const eraBox = A.$('#hist-eras');
  const eraBtns = ERAS.map(e => {
    const b = A.el('button', { class: 'chip plain', type: 'button', 'aria-pressed': 'false', text: `${e.s} · ${e.t}` });
    b.addEventListener('click', () => pickEra(e.id));
    eraBox.append(b); return b;
  });
  const applyFilter = () => {
    EVENTS.forEach(ev => evEls.get(ev.id).classList.toggle('off', !famOn[ev.f]));
    famKeys.forEach(f => { laneEls[f].style.opacity = famOn[f] ? '' : '.25'; });
    const vis = visible();
    A.$('#hist-count').textContent = `Показано ${vis.length} из ${EVENTS.length} событий`;
    if (!vis.some(e => e.id === sel) && vis.length) select(vis[0].id, false); else render();
  };

  /* ---------- выбор ---------- */
  const secName = id => { const a = A.$(`.rail a[href="#${id}"]`); return a ? a.querySelector('.n').textContent + ' · ' + a.querySelector('.t').textContent : null; };
  const label = A.s('text', { 'text-anchor': 'middle', style: 'font-size:12.5px;font-weight:700;fill:var(--ink);paint-order:stroke;stroke:var(--surface);stroke-width:4px;stroke-linejoin:round;pointer-events:none' });
  gLab.append(label);
  const pickEra = id => {
    const ev = visible().find(e => e.era === id);
    if (ev) select(ev.id, true);
  };
  const select = (id, scroll) => {
    sel = id;
    render();
    if (scroll) {
      const ev = EVENTS.find(e => e.id === id);
      const k = svg.getBoundingClientRect().width / W;
      const target = ev.px * k - view.clientWidth / 2;
      if (view.scrollWidth > view.clientWidth + 4) view.scrollTo({ left: target, behavior: A.reduced ? 'auto' : 'smooth' });
    }
  };
  const detail = A.$('#hist-detail'), list = A.$('#hist-list');
  const render = () => {
    const ev = EVENTS.find(e => e.id === sel);
    EVENTS.forEach(x => {
      const g = evEls.get(x.id), on = x.id === sel;
      g.classList.toggle('sel', on);
      g.setAttribute('tabindex', on ? '0' : '-1');
      g.querySelector('.dotc').setAttribute('r', on ? 9.5 : 6.5);
      g.querySelector('.halo').style.fillOpacity = on ? '.22' : '0';
    });
    label.setAttribute('x', A.clamp(ev.px, LW + 50, W - 70));
    label.setAttribute('y', ev.ly + ev.dy - 15);
    label.textContent = ev.t.length > 34 ? ev.t.slice(0, 33) + '…' : ev.t;
    eraEls.forEach(({ r, e }, i) => { r.style.fill = e.id === ev.era ? 'color-mix(in srgb, var(--arch) 9%, var(--surface))' : (i % 2 ? 'var(--surface)' : 'var(--surface-2)'); });
    eraBtns.forEach((b, i) => b.setAttribute('aria-pressed', String(ERAS[i].id === ev.era)));
    // карточка события
    A.clear(detail);
    const era = ERAS.find(e => e.id === ev.era);
    const left = A.el('div', null,
      A.el('p', { class: 'hd-date' }, ev.d + ' · ', A.el('span', { style: `color:${col(ev.f)};font-weight:600`, text: FAMS[ev.f].t }), ' · эпоха «' + era.t + '»'),
      A.el('p', { class: 'hd-title', text: ev.t }),
      A.el('div', { class: 'hd-text' }, ev.x.split('\n').map(p => A.el('p', { text: p }))));
    const right = A.el('div', { class: 'pane' }, A.el('h4', { text: ev.src.length > 1 ? 'Первоисточники' : 'Первоисточник' }));
    ev.src.forEach(s => right.append(A.el('p', { class: 'hd-src' }, s.a + '. ', A.el('span', { class: 'w', text: s.w }), '. ' + s.v + '. ',
      A.el('a', { href: s.u, target: '_blank', rel: 'noopener', text: 'Открыть ↗' }))));
    const sn = ev.sec && secName(ev.sec);
    if (sn) right.append(A.el('p', { class: 'small', style: 'margin:8px 0 0' }, 'В атласе: ', A.el('a', { href: '#' + ev.sec, text: 'раздел ' + sn + ' →' })));
    const vis = visible(), i = vis.findIndex(e => e.id === sel);
    const nav = A.el('div', { class: 'hd-nav' },
      A.el('button', { class: 'btn sm', type: 'button', text: '← Раньше', disabled: i <= 0, onclick: () => go(-1) }),
      A.el('button', { class: 'btn sm', type: 'button', text: 'Позже →', disabled: i >= vis.length - 1, onclick: () => go(1) }),
      A.el('span', { class: 'small muted', text: `${i + 1} из ${vis.length}` }));
    left.append(nav);
    detail.append(left, right);
    // список событий эпохи
    A.clear(list);
    list.append(A.el('span', { class: 'hist-bar-lbl small muted', text: 'События эпохи: ' }));
    vis.filter(e => e.era === ev.era).forEach(e => list.append(A.el('button', {
      class: 'chip', type: 'button', style: `--c:${col(e.f)}`, 'aria-pressed': String(e.id === sel), text: `${e.d} · ${e.t}`, onclick: () => select(e.id, true)
    })));
  };
  const go = d => {
    const vis = visible(), i = vis.findIndex(e => e.id === sel);
    const n = vis[A.clamp(i + d, 0, vis.length - 1)];
    if (n) { select(n.id, true); const g = evEls.get(n.id); if (document.activeElement && document.activeElement.closest && document.activeElement.closest('#hist-view')) g.focus({ preventScroll: true }); }
  };
  view.addEventListener('keydown', e => {
    if (e.key === 'ArrowRight' || e.key === 'ArrowDown') { e.preventDefault(); go(1); }
    else if (e.key === 'ArrowLeft' || e.key === 'ArrowUp') { e.preventDefault(); go(-1); }
    else if (e.key === 'Home') { e.preventDefault(); go(-1e6); }
    else if (e.key === 'End') { e.preventDefault(); go(1e6); }
    else if (e.key === 'Enter' || e.key === ' ') { const g = e.target.closest && e.target.closest('.h-ev'); if (g) { e.preventDefault(); select(g.dataset.id, false); } }
  });
  applyFilter();
});
