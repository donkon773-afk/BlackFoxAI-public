
Atlas.mod('history', () => {
  const A = Atlas, D = window.BFX, M = window.CMETRO;
  const host = A.$('#hi-svg'), info = A.$('#hi-info'), list = A.$('#hi-list'), chips = A.$('#hi-lines');
  if (!host || !D || !D.HISTORY) return;
  const EV = D.HISTORY.slice().sort((a, b) => a.d.localeCompare(b.d));
  const day = s => Math.round((Date.UTC(+s.slice(0, 4), +s.slice(5, 7) - 1, +s.slice(8, 10)) - Date.UTC(2026, 8, 19)) / 864e5);
  const ru = s => s.slice(8, 10) + '.' + s.slice(5, 7);
  const lineName = l => l === 'base' ? 'Общее' : (M && M.LINES[l] ? M.LINES[l].name : l);
  const W = 1000, H = 295, X0 = 40, AX = 182, DAYS = day('2026-11-06');
  const X = s => X0 + day(s) * (W - X0 - 20) / DAYS;

  const svg = A.s('svg', { viewBox: `0 0 ${W} ${H}`, class: 'hi', role: 'group', 'aria-label': 'Лента изменений хаба с 20.09 по 06.11.2026' });
  host.append(svg);
  
  svg.append(A.s('line', { x1: X0 - 10, y1: AX, x2: W - 10, y2: AX, class: 'hi-axis' }));
  ['2026-09-20', '2026-09-27', '2026-10-04', '2026-10-11', '2026-10-18', '2026-10-25', '2026-11-01'].forEach(d => {
    svg.append(A.s('line', { x1: X(d), y1: AX - 4, x2: X(d), y2: AX + 4, class: 'hi-axis' }));
    svg.append(A.s('text', { x: X(d), y: AX + 18, 'text-anchor': 'middle', class: 'hi-tick', text: ru(d) }));
  });
  const xs = X('2026-09-26');
  svg.append(A.s('rect', { x: xs, y: 30, width: W - 10 - xs, height: AX - 30, class: 'hi-after' }));
  svg.append(A.s('line', { x1: xs, y1: 30, x2: xs, y2: H - 6, class: 'hi-snap' }));
  svg.append(A.s('text', { x: xs - 6, y: 22, 'text-anchor': 'end', class: 'hi-snap-t', text: 'до снимка' }));
  svg.append(A.s('text', { x: xs + 6, y: 22, class: 'hi-snap-t', text: 'снимок 26.09 → новое' }));
  
  const maxC = Math.max(...Object.values(D.COMMITS_PER_DAY));
  Object.entries(D.COMMITS_PER_DAY).forEach(([d, n]) => {
    const h = 6 + 52 * n / maxC;
    const r = A.s('rect', { x: X(d) - 6, y: AX + 26, width: 12, height: h, rx: 2, class: 'hi-bar' });
    r.append(A.s('title', { text: `${ru(d)}: коммитов — ${n}` }));
    svg.append(r);
    if (n >= 25) svg.append(A.s('text', { x: X(d), y: AX + 38 + h, 'text-anchor': 'middle', class: 'hi-n', text: String(n) }));
  });
  svg.append(A.s('text', { x: W - 12, y: H - 8, 'text-anchor': 'end', class: 'hi-tick', text: 'столбики — коммитов в день' }));
  
  const stack = {};
  const dots = EV.map((e, i) => {
    const k = stack[e.d] = (stack[e.d] || 0) + 1;
    const x = X(e.d), y = AX - 14 - (k - 1) * 21;
    const g = A.s('g', { class: 'hi-ev' + (e.pre ? ' pre' : '') + (e.wip ? ' wip' : '') + (e.snap ? ' snap' : ''), tabindex: '-1', 'data-i': i, style: `--c:var(--${e.line})` });
    g.append(A.s('circle', { cx: x, cy: y, r: e.snap ? 5 : 8 }));
    g.append(A.s('title', { text: ru(e.d) + ' · ' + e.t }));
    g.addEventListener('click', () => select(i));
    svg.append(g);
    return g;
  });

  
  let only = 'all';
  const lines = ['all', ...Array.from(new Set(EV.map(e => e.line)))];
  const cBtns = lines.map(l => {
    const b = A.el('button', { type: 'button', class: 'chip' + (l === 'all' ? ' plain' : ''), 'aria-pressed': String(l === 'all'),
      style: `--c:var(--${l === 'all' ? 'base' : l})`, text: l === 'all' ? 'Все' : lineName(l) });
    b.addEventListener('click', () => { only = l; A.pressGroup(cBtns, b); paint(); });
    chips.append(b);
    return b;
  });
  const visible = i => only === 'all' || EV[i].line === only;
  const paint = () => dots.forEach((g, i) => g.classList.toggle('dim', !visible(i)));

  
  EV.forEach((e, i) => list.append(A.el('li', null, A.el('button', { type: 'button', class: 'fl-step', onclick: () => select(i) },
    A.el('b', { text: ru(e.d) + ' · ' }), e.t))));

  
  let cur = -1;
  const select = i => {
    cur = i;
    const e = EV[i];
    dots.forEach((g, j) => g.classList.toggle('sel', j === i));
    A.$$('.fl-step', list).forEach((b, j) => b.setAttribute('aria-current', String(j === i)));
    A.clear(info);
    const nav = A.el('div', { class: 'row' },
      A.el('button', { type: 'button', class: 'btn sm', text: '← раньше', onclick: () => step(-1) }),
      A.el('button', { type: 'button', class: 'btn sm', text: 'позже →', onclick: () => step(1) }));
    info.append(
      A.el('p', { class: 'hi-date', style: `--c:var(--${e.line})` }, A.el('i'), `${e.d.slice(8, 10)}.${e.d.slice(5, 7)}.${e.d.slice(0, 4)} · ${lineName(e.line)}`,
        e.pre ? A.el('span', { class: 'pill', text: 'до снимка' }) : e.snap ? null : A.el('span', { class: 'pill good', text: 'после снимка' })),
      A.el('p', { class: 'hi-t', text: e.t }),
      A.el('p', { text: e.x }),
      e.c.length ? A.el('p', { class: 'small' }, 'Коммиты: ', e.c.map((c, k) => [k ? ', ' : '', A.el('code', { text: c })])) : A.el('p', { class: 'small muted', text: e.wip ? 'Ещё не в репозитории.' : 'Без коммита.' }),
      A.el('p', { class: 'small' }, A.el('a', { href: '#' + e.sec, text: 'Подробнее — раздел ' + secName(e.sec) + ' →' })),
      nav);
  };
  const secName = id => { const a = A.$(`.rail a[href="#${id}"]`); return a ? a.querySelector('.n').textContent + ' «' + a.querySelector('.t').textContent + '»' : id; };
  const step = d => {
    let i = cur;
    for (let n = 0; n < EV.length; n++) { i = (i + d + EV.length) % EV.length; if (visible(i)) break; }
    select(i);
  };
  host.addEventListener('keydown', e => {
    if (e.key === 'ArrowRight') { e.preventDefault(); step(1); }
    if (e.key === 'ArrowLeft') { e.preventDefault(); step(-1); }
  });
  select(EV.findIndex(e => e.snap) + 1);
});
