/* Глоссарий: термин, английское название, линия, объяснение, раздел. */
Atlas.mod('glossary', () => {
  const A = Atlas;
  const list = A.$('#gl-list'); if (!list) return;
  const CATS = { base: 'Основы', inf: 'Инференс', ring: 'Transformer-блок', train: 'Обучение', mem: 'Память', hw: 'Железо', srv: 'Развёртывание', ext: 'Расширения' };
  /* Термины берутся из общего словаря сносок (terms-data.js): [линия, термин, англ., шаблон, объяснение, раздел]. */
  const G = (window.TERMS || []).map(([c, t, en, , d, s]) => [t, en, c, d, s]);
  let cat = null;
  const qEl = A.$('#gl-q'), cats = A.$('#gl-cats');
  const btns = [['all', 'Все'], ...Object.entries(CATS)].map(([k, n]) => {
    const b = A.el('button', { class: k === 'all' ? 'chip plain' : 'chip', type: 'button', 'aria-pressed': String(k === 'all'), style: `--c:var(--${k === 'all' ? 'base' : k})`, text: n, onclick: () => { cat = k === 'all' ? null : k; A.pressGroup(btns, b); render(); } });
    cats.append(b); return b;
  });
  const secName = id => { const a = A.$(`.rail a[href="#${id}"]`); return a ? a.querySelector('.n').textContent + ' · ' + a.querySelector('.t').textContent : ''; };
  const render = () => {
    const q = qEl.value.trim().toLowerCase();
    const items = G.filter(([t, en, c, d]) => (!cat || c === cat) && (!q || (t + ' ' + en + ' ' + d).toLowerCase().includes(q)))
      .sort((a, b) => a[0].localeCompare(b[0], 'ru'));
    A.clear(list);
    items.forEach(([t, en, c, d, s]) => list.append(A.el('div', { class: 'gl-item', style: `--c:var(--${c})` },
      A.el('h4', null, t, A.el('span', { class: 'gl-en', text: en })),
      A.el('p', { text: d }),
      s ? A.el('a', { href: '#' + s, text: '→ ' + secName(s) }) : '')));
    A.$('#gl-count').textContent = `${items.length} из ${G.length}`;
  };
  qEl.addEventListener('input', render);
  render();
});
