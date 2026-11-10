
Atlas.mod('gloss', () => {
  const A = Atlas, D = window.BFX;
  const list = A.$('#gl-list'), q = A.$('#gl-q'), cnt = A.$('#gl-count'), cats = A.$('#gl-cats');
  if (!list) return;
  
  const G = (window.TERMS || []).map(([c, t, en, , d]) => [c, t, en, d]);
  const CATS = { all: 'Все', srv: 'Хаб', ext: 'Инструменты', ring: 'Режимы', train: 'Sky и Сеть', hw: 'Узлы', inf: 'Модели', dec: 'Защита', mem: 'AML', base: 'Общее' };
  let cat = 'all';
  Object.entries(CATS).forEach(([k, n]) => {
    const b = A.el('button', { type: 'button', class: 'chip' + (k === 'all' ? ' plain' : ''), 'aria-pressed': String(k === 'all'), style: `--c:var(--${k === 'all' ? 'base' : k})`, text: n });
    b.addEventListener('click', () => { cat = k; A.pressGroup(A.$$('.chip', cats), b); render(); });
    cats.append(b);
  });
  const render = () => {
    const s = (q.value || '').trim().toLowerCase().replace(/ё/g, 'е');
    A.clear(list);
    let n = 0;
    G.forEach(([c, t, en, d]) => {
      if (cat !== 'all' && c !== cat) return;
      if (s && !(t + ' ' + en + ' ' + d).toLowerCase().replace(/ё/g, 'е').includes(s)) return;
      n++;
      list.append(A.el('div', { class: 'gl-item', style: `--c:var(--${c})` },
        A.el('h4', null, t, ' ', A.el('span', { class: 'gl-en', text: en })), A.el('p', { text: d })));
    });
    cnt.textContent = n + ' из ' + G.length;
  };
  q.addEventListener('input', render);
  render();
  const more = A.$('#gl-atlas');
  if (more && D) more.append(D.atlasLink('glossary', 'Ещё около 150 терминов — в глоссарии «Атласа нейросети» ↗'));
});
