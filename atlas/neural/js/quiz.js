/* Проверка понимания: короткий блок «Проверьте себя» в конце каждого раздела и общий тест с выбором частей.
   Ответы живут только на открытой странице и никуда не сохраняются. */
Atlas.mod('quiz', () => {
  const A = Atlas, Q = window.QUIZ || [];
  if (!Q.length) return;
  Q.forEach((q, i) => { q.id = i; });
  const ans = {};
  const views = [];
  const secName = id => { const a = A.$(`.rail a[href="#${id}"]`); return a ? a.querySelector('.n').textContent + ' · ' + a.querySelector('.t').textContent : id; };

  const item = (q, withMeta) => {
    const box = A.el('div', { class: 'qz-item' });
    const draw = () => {
      A.clear(box);
      if (withMeta) box.append(A.el('p', { class: 'qz-meta' }, A.el('a', { href: '#' + q.s, text: 'Раздел ' + secName(q.s) })));
      box.append(A.el('p', { class: 'qz-q', text: q.q }));
      const opts = A.el('div', { class: 'qz-opts', role: 'group', 'aria-label': 'Варианты ответа' });
      const done = q.id in ans;
      q.o.forEach((t, k) => {
        const cls = 'qz-opt' + (done && k === q.a ? ' right' : '') + (done && k === ans[q.id] && k !== q.a ? ' wrong' : '');
        const b = A.el('button', { class: cls, type: 'button', text: (done && k === q.a ? '✓ ' : done && k === ans[q.id] ? '✗ ' : '') + t, disabled: done });
        b.addEventListener('click', () => { ans[q.id] = k; refresh(); });
        opts.append(b);
      });
      box.append(opts);
      if (done) box.append(A.el('p', { class: 'qz-why', 'aria-live': 'polite' }, A.el('b', { text: ans[q.id] === q.a ? 'Верно. ' : 'Не совсем. ' }), q.why));
    };
    views.push(draw);
    draw();
    return box;
  };
  const refresh = () => { views.forEach(f => f()); score(); };

  /* блоки в конце разделов */
  const bySec = {};
  Q.forEach(q => { (bySec[q.s] = bySec[q.s] || []).push(q); });
  Object.entries(bySec).forEach(([s, qs]) => {
    const sec = document.getElementById(s);
    if (!sec) return;
    const box = A.el('div', { class: 'viz qz-inline', style: '--c:var(--base)' },
      A.el('p', { class: 'viz-title', text: 'Проверьте себя' }),
      qs.map(q => item(q, false)));
    const src = Array.from(sec.children).find(c => c.matches('.src'));
    sec.insertBefore(box, src || null);
  });

  /* общий тест */
  const list = A.$('#qz-list'); if (!list) return;
  const groups = A.$$('.rail-group').map(g => ({ t: g.querySelector('.grp').textContent, ids: A.$$('a', g).map(a => a.getAttribute('href').slice(1)) }))
    .filter(g => Q.some(q => g.ids.includes(q.s)));
  let gSel = null;
  const chips = A.$('#qz-groups');
  const btns = [A.el('button', { class: 'chip plain', type: 'button', 'aria-pressed': 'true', text: 'Все разделы' })]
    .concat(groups.map(g => A.el('button', { class: 'chip plain', type: 'button', 'aria-pressed': 'false', text: g.t })));
  btns.forEach((b, i) => { b.addEventListener('click', () => { gSel = i ? groups[i - 1] : null; A.pressGroup(btns, b); renderList(); }); chips.append(b); });
  const pool = () => Q.filter(q => !gSel || gSel.ids.includes(q.s));
  const renderList = () => { A.clear(list); pool().forEach(q => list.append(item(q, true))); score(); };
  const score = () => {
    const p = pool(), done = p.filter(q => q.id in ans), right = done.filter(q => ans[q.id] === q.a);
    const el = A.$('#qz-score');
    if (el) el.textContent = `Отвечено ${done.length} из ${p.length} · верно ${right.length}`;
  };
  A.$('#qz-reset').addEventListener('click', () => { pool().forEach(q => { delete ans[q.id]; }); refresh(); });
  renderList();
});
