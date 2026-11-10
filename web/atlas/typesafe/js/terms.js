/* Сноски к терминам.
   Словарь — window.TERMS: [линия, термин, английское название, шаблон поиска, объяснение].
   В каждом разделе первое упоминание термина получает номер-сноску; по нажатию появляется
   объяснение, а в конце раздела — список «Слова из этого раздела».
   Динамический текст (панель карты метро) получает те же подсказки, но без номеров. */
(function () {
  'use strict';
  const TERMS = window.TERMS || [];
  if (!TERMS.length) return;
  const CFG = Object.assign({
    sections: 'main section.sec, main section.ts-station',
    dynamic: ['#metro-panel'],
    dynamicText: '.mp-desc, .mp-sub'
  }, window.TERMS_CFG || {});

  /* Где термины не трогаем: код, формулы, элементы управления, заголовки, живые виджеты. */
  const SKIP = 'script,style,code,pre,kbd,samp,svg,canvas,button,input,textarea,select,option,output,label,a,h1,h2,h3,h4,h5,h6,summary,' +
    '.term,.fn,.f,.fv,.m,.mono,.sym dt,.eyebrow,.ts-kicker,.num,.tag,.pill,.chip,[aria-live],[role="status"],.metro,.ts-metro,.gl-list,.src,.tsp-src,.refs,.rail,.ts-rail';
  /* Внутри интерактивных блоков подписываем только пояснения к ним. */
  const WIDGET = '.viz,.ts-lab,.ts-playground,.ts-practice,.ts-example-library,.ts-response-panel,.tbl-wrap,.ts-table,.tsp-table,.fit-detail';
  const WIDGET_TEXT = '.viz-sub,.note,.ts-caption';

  const L = '[\\p{L}\\p{N}_]';
  const entries = TERMS.map(([cat, name, en, pat, def], i) => ({
    i, cat, name, en, def,
    re: new RegExp('(?<!' + L + ')(?:' + pat + ')(?!' + L + ')', 'iu'),
    len: pat.length
  })).sort((a, b) => b.len - a.len);

  /* Проверяем предков только внутри размечаемого корня: снаружи может быть живая панель. */
  const skipNode = (n, root) => {
    let allow = false;
    for (let p = n.parentElement; p; p = p.parentElement) {
      if (p.matches(SKIP)) return true;
      if (p.matches(WIDGET_TEXT)) allow = true;
      if (p.matches(WIDGET) && !allow) return true;
      if (p === root) break;
    }
    return false;
  };
  const textNodes = root => {
    const out = [];
    const w = document.createTreeWalker(root, NodeFilter.SHOW_TEXT, {
      acceptNode: n => (n.nodeValue.trim() && !skipNode(n, root)) ? NodeFilter.FILTER_ACCEPT : NodeFilter.FILTER_REJECT
    });
    while (w.nextNode()) out.push(w.currentNode);
    return out;
  };

  /* Оборачивает первое совпадение термина в разделе. Возвращает кнопку или null. */
  const wrapFirst = (root, e) => {
    for (const node of textNodes(root)) {
      const m = e.re.exec(node.nodeValue);
      if (!m) continue;
      const mid = node.splitText(m.index);
      mid.splitText(m[0].length);
      const b = document.createElement('button');
      b.type = 'button';
      b.className = 'term';
      b.dataset.t = e.i;
      b.style.setProperty('--tc', 'var(--' + e.cat + ', currentColor)');
      b.textContent = mid.nodeValue;
      mid.replaceWith(b);
      return b;
    }
    return null;
  };

  let uid = 0;
  const annotate = (root, numbered) => {
    const found = [];
    entries.forEach(e => { const b = wrapFirst(root, e); if (b) found.push(b); });
    if (!numbered || !found.length) return;
    const ordered = Array.from(root.querySelectorAll('.term'));
    const sid = 'fn' + (++uid);
    const list = document.createElement('ol');
    ordered.forEach((b, k) => {
      const e = TERMS[b.dataset.t];
      const id = sid + '-' + (k + 1);
      const sup = document.createElement('sup');
      sup.textContent = k + 1;
      b.append(sup);
      b.setAttribute('aria-describedby', id);
      const li = document.createElement('li');
      li.id = id;
      li.style.setProperty('--tc', 'var(--' + e[0] + ', currentColor)');
      const t = document.createElement('b');
      t.textContent = e[1];
      li.append(t);
      if (e[2] && e[2].toLowerCase() !== e[1].toLowerCase()) {
        const en = document.createElement('span');
        en.className = 'fn-en';
        en.textContent = ' (' + e[2] + ')';
        li.append(en);
      }
      li.append(' — ' + afterDash(e[4]));
      list.append(li);
    });
    const box = document.createElement('aside');
    box.className = 'fn';
    box.setAttribute('aria-label', 'Сноски: слова из этого раздела');
    const det = document.createElement('details');
    const sum = document.createElement('summary');
    sum.textContent = 'Слова из этого раздела — ' + ordered.length + ' ' + plural(ordered.length, 'сноска', 'сноски', 'сносок');
    det.append(sum, list);
    box.append(det);
    const src = Array.from(root.children).filter(c => c.matches('.src, .tsp-src'));
    if (src.length) root.insertBefore(box, src[0]); else root.append(box);
  };
  /* После тире объяснение продолжает фразу, поэтому начинается со строчной буквы (названия латиницей не трогаем). */
  const afterDash = s => /^[А-ЯЁ][а-яё]/.test(s) ? s[0].toLowerCase() + s.slice(1) : s;
  const plural = (n, one, few, many) => {
    const a = n % 10, b = n % 100;
    if (a === 1 && b !== 11) return one;
    if (a >= 2 && a <= 4 && (b < 12 || b > 14)) return few;
    return many;
  };

  /* ---------- всплывающее объяснение ---------- */
  const pop = document.createElement('div');
  pop.className = 'term-pop';
  pop.setAttribute('role', 'tooltip');
  pop.id = 'term-pop';
  pop.hidden = true;
  document.body.append(pop);
  let cur = null;
  const show = b => {
    const e = TERMS[b.dataset.t];
    if (!e) return;
    cur = b;
    pop.textContent = '';
    const h = document.createElement('p');
    h.className = 'term-pop-h';
    h.style.setProperty('--tc', 'var(--' + e[0] + ', currentColor)');
    h.textContent = e[1];
    if (e[2] && e[2].toLowerCase() !== e[1].toLowerCase()) {
      const en = document.createElement('span');
      en.textContent = ' · ' + e[2];
      h.append(en);
    }
    const p = document.createElement('p');
    p.textContent = e[4];
    pop.append(h, p);
    pop.hidden = false;
    b.setAttribute('aria-expanded', 'true');
    const r = b.getBoundingClientRect();
    const w = Math.min(340, innerWidth - 24);
    pop.style.width = w + 'px';
    const pr = pop.getBoundingClientRect();
    let x = Math.min(Math.max(12, r.left + r.width / 2 - w / 2), innerWidth - w - 12);
    let y = r.bottom + 8;
    if (y + pr.height > innerHeight - 8) y = Math.max(8, r.top - pr.height - 8);
    pop.style.left = x + 'px';
    pop.style.top = Math.max(8, y) + 'px';
  };
  const hide = () => {
    if (cur) cur.setAttribute('aria-expanded', 'false');
    cur = null;
    pop.hidden = true;
  };
  document.addEventListener('click', ev => {
    const b = ev.target.closest && ev.target.closest('.term');
    if (b) { ev.preventDefault(); if (cur === b) hide(); else show(b); return; }
    if (!pop.contains(ev.target)) hide();
  });
  document.addEventListener('pointerover', ev => {
    if (ev.pointerType !== 'mouse') return;
    const b = ev.target.closest && ev.target.closest('.term');
    if (b && b !== cur) show(b);
  });
  document.addEventListener('pointerout', ev => {
    if (ev.pointerType !== 'mouse' || !cur) return;
    const b = ev.target.closest && ev.target.closest('.term');
    if (b && b === cur && !b.contains(ev.relatedTarget)) hide();
  });
  document.addEventListener('keydown', ev => { if (ev.key === 'Escape') hide(); });
  addEventListener('scroll', hide, { passive: true, capture: true });
  addEventListener('resize', hide);

  /* ---------- запуск ---------- */
  const run = () => {
    document.querySelectorAll(CFG.sections).forEach(s => annotate(s, true));
    CFG.dynamic.forEach(sel => {
      const host = document.querySelector(sel);
      if (!host) return;
      const mark = () => {
        mo.disconnect();
        host.querySelectorAll(CFG.dynamicText).forEach(el => { if (!el.dataset.terms) { el.dataset.terms = '1'; annotate(el, false); } });
        mo.observe(host, { childList: true, subtree: true });
      };
      const mo = new MutationObserver(mark);
      mark();
    });
  };
  if (document.readyState === 'loading') document.addEventListener('DOMContentLoaded', run); else run();
  window.Terms = { annotate };
})();
