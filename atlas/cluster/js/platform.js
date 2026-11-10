
Atlas.mod('platform', () => {
  const A = Atlas, D = window.BFX;
  const host = A.$('#pf-svg'), info = A.$('#pf-info');
  if (!host || !D || !D.COMPONENTS) return;
  const W = 900, H = 770, SNAP = '2026-09-26';
  const C = D.COMPONENTS;
  const isNew = c => !!c.since && c.since > SNAP;
  const isAdmin = c => /admin/.test(c.who || '');
  const ru = d => d ? d.slice(8, 10) + '.' + d.slice(5, 7) + '.' + d.slice(0, 4) : '';

  const svg = A.s('svg', { viewBox: `0 0 ${W} ${H}`, class: 'pf', role: 'group', 'aria-label': 'Карта платформы BlackFox: хаб, узлы, облако и ИИ-агенты' });
  host.append(svg);
  const gF = A.s('g'), gL = A.s('g'), gC = A.s('g'), gT = A.s('g');
  svg.append(gF, gL, gC, gT);

  
  const frame = (x, y, w, h, label, cls) => {
    gF.append(A.s('rect', { x, y, width: w, height: h, rx: 18, class: 'pf-frame ' + (cls || '') }));
    gF.append(A.s('text', { x: x + 16, y: y + 18, class: 'pf-fl', text: label }));
  };
  frame(430, 4, 460, 96, 'Интернет — вне тейлнета', 'out');
  frame(10, 110, 880, 654, 'Тейлнет — закрытая сеть Tailscale', 'net');
  frame(206, 140, 442, 556, 'Хаб · hub_server.py · порт 8765', 'hub');

  
  const links = D.LINKS.map(([a, b, label, d]) => {
    const p = A.s('path', { d, class: 'pf-link' });
    gL.append(p);
    let t = null;
    if (label) {
      const len = p.getTotalLength(), m = p.getPointAtLength(len / 2);
      t = A.s('text', { x: m.x, y: m.y - 6, 'text-anchor': 'middle', class: 'pf-ll', text: label });
      gL.append(t);
    }
    return { a, b, p, t };
  });
  const linkOf = (a, b) => links.find(l => l.a === a && l.b === b);

  
  const els = {};
  Object.entries(C).forEach(([id, c]) => {
    const [x, y, w, h] = c.g;
    const g = A.s('g', { class: 'pf-c' + (c.ring ? ' ring' : '') + (c.off || c.wip ? ' off' : ''), tabindex: '0', role: 'button', 'data-id': id,
      'aria-label': c.t + ': ' + c.s });
    if (c.ring) {
      g.append(A.s('rect', { x, y, width: w, height: h, rx: 16, class: 'pf-ring' }));
      g.append(A.s('rect', { x: x + w - 128, y: y + h - 16, width: 120, height: 24, rx: 12, class: 'pf-ring-tag' }));
      g.append(A.s('text', { x: x + w - 68, y: y + h + 1, 'text-anchor': 'middle', class: 'pf-ring-t', text: 'контур Shield' }));
    } else {
      g.append(A.s('rect', { x, y, width: w, height: h, rx: 10, class: 'pf-box' }));
      g.append(A.s('text', { x: x + 12, y: y + 21, class: 'pf-t', text: c.t }));
      const sub = c.s.length > 34 && h > 60 ? [c.s.slice(0, c.s.lastIndexOf(' ', 34)), c.s.slice(c.s.lastIndexOf(' ', 34) + 1)] : [c.s];
      sub.forEach((s, i) => g.append(A.s('text', { x: x + 12, y: y + 38 + i * 14, class: 'pf-s', text: s })));
      if (['pc', 'laptop', 'mac'].includes(id)) g.append(A.s('text', { x: x + 12, y: y + h - 12, class: 'pf-s pf-mono', text: 'агент · LLM-сервер' }));
      const badge = c.wip ? 'в работе' : c.off ? 'выкл.' : isNew(c) ? 'новое' : '';
      if (badge) {
        const bw = badge.length * 6.4 + 12;
        g.append(A.s('rect', { x: x + w - bw - 8, y: y - 8, width: bw, height: 16, rx: 8, class: 'pf-badge ' + (c.wip || c.off ? 'b-off' : 'b-new') }));
        g.append(A.s('text', { x: x + w - bw / 2 - 8, y: y + 4, 'text-anchor': 'middle', class: 'pf-bt', text: badge }));
      }
    }
    g.addEventListener('click', () => select(id));
    g.addEventListener('keydown', e => { if (e.key === 'Enter' || e.key === ' ') { e.preventDefault(); select(id); } });
    (c.ring ? gF : gC).append(g);
    els[id] = g;
  });

  
  const dot = A.s('circle', { r: 7, class: 'pf-dot', style: 'display:none' });
  gT.append(dot);

  
  let selected = null;
  const select = id => {
    const c = C[id];
    if (!c) return;
    if (selected && els[selected]) els[selected].classList.remove('sel');
    selected = id;
    els[id].classList.add('sel');
    const links2 = links.filter(l => l.a === id || l.b === id).map(l => l.a === id ? l.b : l.a);
    A.clear(info);
    info.append(
      A.el('p', { class: 'pf-it', text: c.t }),
      A.el('p', { class: 'pf-is', text: c.s }),
      A.el('p', { text: c.d }),
      A.el('div', { class: 'pf-tags' },
        A.el('span', { class: 'pill', text: 'кто: ' + (c.who || '—') }),
        c.since ? A.el('span', { class: 'pill ' + (isNew(c) ? 'good' : ''), text: 'с ' + ru(c.since) }) : null,
        c.off ? A.el('span', { class: 'pill warn', text: 'выключено по умолчанию' }) : null,
        c.wip ? A.el('span', { class: 'pill warn', text: 'в работе' }) : null),
      c.f ? A.el('p', { class: 'small muted' }, 'Где в коде: ', A.el('code', { text: c.f })) : null,
      links2.length ? A.el('p', { class: 'small' }, 'Связан с: ', links2.map(k => C[k].t).join(', ') + '.') : null,
      A.el('p', null, A.el('a', { href: '#' + (c.sec || 'arch'), text: 'Подробнее — в разделе ' + secName(c.sec) + ' →' })));
  };
  const secName = id => { const a = A.$(`.rail a[href="#${id}"]`); return a ? a.querySelector('.n').textContent + ' «' + a.querySelector('.t').textContent + '»' : id; };

  
  const fBtns = A.$$('#pf-filter .chip');
  const applyFilter = f => {
    Object.entries(C).forEach(([id, c]) => {
      const hit = f === 'all' || (f === 'new' && isNew(c)) || (f === 'off' && (c.off || c.wip)) || (f === 'admin' && isAdmin(c));
      els[id].classList.toggle('dim', !hit);
    });
  };
  fBtns.forEach(b => b.addEventListener('click', () => { A.pressGroup(fBtns, b); stopTour(); applyFilter(b.dataset.f); }));

  
  const toursBox = A.$('#pf-tours');
  let tour = null, seg = 0, t = 0;
  const tBtns = Object.entries(D.TOURS).map(([k, tr]) => {
    const b = A.el('button', { class: 'chip', type: 'button', 'aria-pressed': 'false', style: '--c:var(--ink)', text: tr.t });
    b.addEventListener('click', () => {
      if (tour === k) { stopTour(); return; }
      startTour(k, b);
    });
    toursBox.append(b);
    return b;
  });
  const startTour = (k, b) => {
    A.pressGroup(tBtns, b); A.pressGroup(fBtns, fBtns[0]);
    tour = k; seg = 0; t = 0;
    const path = D.TOURS[k].path, ids = new Set(path.flat());
    Object.entries(els).forEach(([id, g]) => g.classList.toggle('dim', !ids.has(id) && !C[id].ring));
    links.forEach(l => l.p.classList.toggle('hot', path.some(([a, b2]) => a === l.a && b2 === l.b)));
    A.clear(info);
    info.append(A.el('p', { class: 'pf-it', text: D.TOURS[k].t }), A.el('p', { text: D.TOURS[k].x }),
      A.el('ol', { class: 'pf-steps' }, path.map(([a, b2]) => A.el('li', { text: C[a].t + ' → ' + C[b2].t }))));
    dot.style.display = '';
    if (A.reduced) placeDot(path.length - 1, 1);
    else loop.start();
  };
  const stopTour = () => {
    tour = null; loop.stop(); dot.style.display = 'none';
    A.pressGroup(tBtns, null);
    links.forEach(l => l.p.classList.remove('hot'));
    Object.values(els).forEach(g => g.classList.remove('dim'));
  };
  const placeDot = (i, f) => {
    const [a, b] = D.TOURS[tour].path[i];
    const l = linkOf(a, b);
    if (!l) return;
    const pt = l.p.getPointAtLength(A.ease(f) * l.p.getTotalLength());
    dot.setAttribute('cx', pt.x.toFixed(1)); dot.setAttribute('cy', pt.y.toFixed(1));
  };
  const loop = A.loop(host, dt => {
    if (!tour) return false;
    t += dt / 1.1;
    if (t >= 1) { t = 0; seg = (seg + 1) % (D.TOURS[tour].path.length + 1); }
    if (seg === D.TOURS[tour].path.length) { placeDot(seg - 1, 1); return; }
    placeDot(seg, t);
  }, { autostart: false });

  select('router');
});
