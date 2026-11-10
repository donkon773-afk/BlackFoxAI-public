/* Атлас нейросети — общие утилиты: цвета темы, форматирование, DOM/SVG, canvas, анимации, подсказки. */
(function () {
  'use strict';
  const A = window.Atlas = {};
  const root = document.documentElement;

  A.$ = (s, r) => (r || document).querySelector(s);
  A.$$ = (s, r) => Array.from((r || document).querySelectorAll(s));
  A.css = name => getComputedStyle(root).getPropertyValue(name).trim();

  const NAMES = ['bg', 'surface', 'surface-2', 'sunken', 'ink', 'ink-2', 'muted', 'faint', 'rule', 'rule-strong', 'code-bg',
    'base', 'inf', 'train', 'mem', 'hw', 'ext', 'dec', 'ring', 'srv', 'good', 'warn', 'bad'];
  A.readColors = () => {
    const o = {};
    NAMES.forEach(n => { o[n.replace(/-(\w)/g, (_, c) => c.toUpperCase())] = A.css('--' + n) || '#888888'; });
    return o;
  };
  A.C = A.readColors();
  A.FONT = '"Onest", "Segoe UI", system-ui, sans-serif';
  A.MONO = '"JetBrains Mono", "Cascadia Mono", Consolas, monospace';

  const themeFns = [];
  A.onTheme = fn => { themeFns.push(fn); };
  let themeRaf = 0;
  const fireTheme = () => {
    cancelAnimationFrame(themeRaf);
    themeRaf = requestAnimationFrame(() => {
      A.C = A.readColors();
      themeFns.forEach(fn => { try { fn(); } catch (e) { console.error(e); } });
    });
  };
  try { matchMedia('(prefers-color-scheme: dark)').addEventListener('change', fireTheme); } catch (e) { /* old browsers */ }
  new MutationObserver(fireTheme).observe(root, { attributes: true, attributeFilter: ['data-theme'] });
  if (document.fonts && document.fonts.ready) document.fonts.ready.then(fireTheme);
  A.reduced = matchMedia('(prefers-reduced-motion: reduce)').matches;

  /* ---------- цвета ---------- */
  A.rgb = c => {
    c = String(c).trim();
    if (c[0] !== '#') { const m = c.match(/[\d.]+/g); return m ? m.slice(0, 3).map(Number) : [128, 128, 128]; }
    if (c.length === 4) c = '#' + c.slice(1).split('').map(x => x + x).join('');
    const n = parseInt(c.slice(1, 7), 16);
    return [n >> 16 & 255, n >> 8 & 255, n & 255];
  };
  A.alpha = (c, a) => { const [r, g, b] = A.rgb(c); return `rgba(${r},${g},${b},${a})`; };
  A.mix = (c1, c2, t) => { const a = A.rgb(c1), b = A.rgb(c2); return `rgb(${a.map((v, i) => Math.round(v + (b[i] - v) * t)).join(',')})`; };

  /* ---------- числа ---------- */
  A.fmt = (n, d = 2) => Number.isFinite(n) ? n.toLocaleString('ru-RU', { maximumFractionDigits: d }) : '—';
  A.fix = (n, d = 2) => Number.isFinite(n) ? n.toLocaleString('ru-RU', { maximumFractionDigits: d, minimumFractionDigits: d }) : '—';
  A.int = n => Number.isFinite(n) ? Math.round(n).toLocaleString('ru-RU') : '—';
  A.GiB = 1073741824;
  A.gb = (bytes, d) => {
    const g = bytes / A.GiB;
    const dd = d != null ? d : (g < 10 ? 2 : g < 100 ? 1 : 0);
    return A.fix(g, dd) + ' ГБ';
  };
  A.big = n => {
    const a = Math.abs(n);
    if (a >= 1e12) return A.fmt(n / 1e12, 2) + ' трлн';
    if (a >= 1e9) return A.fmt(n / 1e9, 2) + ' млрд';
    if (a >= 1e6) return A.fmt(n / 1e6, 1) + ' млн';
    if (a >= 1e4) return A.fmt(n / 1e3, 1) + ' тыс.';
    return A.fmt(n, 0);
  };
  const SUP = { '0': '⁰', '1': '¹', '2': '²', '3': '³', '4': '⁴', '5': '⁵', '6': '⁶', '7': '⁷', '8': '⁸', '9': '⁹', '-': '⁻' };
  A.sup = e => String(e).split('').map(c => SUP[c] || c).join('');
  A.sci = (n, d = 2) => {
    if (!Number.isFinite(n) || n <= 0) return '—';
    const e = Math.floor(Math.log10(n));
    return A.fix(n / Math.pow(10, e), d) + '·10' + A.sup(e);
  };
  A.dur = s => {
    if (!Number.isFinite(s)) return '—';
    if (s < 1e-3) return A.fmt(s * 1e6, 0) + ' мкс';
    if (s < 1) return A.fmt(s * 1e3, s < 0.01 ? 1 : 0) + ' мс';
    if (s < 120) return A.fmt(s, 1) + ' с';
    if (s < 7200) return A.fmt(s / 60, 1) + ' мин';
    if (s < 172800) return A.fmt(s / 3600, 1) + ' ч';
    if (s < 6.3e7) return A.fmt(s / 86400, 0) + ' дн.';
    return A.fmt(s / 3.156e7, 1) + ' лет';
  };
  A.clamp = (x, a, b) => Math.min(b, Math.max(a, x));
  A.lerp = (a, b, t) => a + (b - a) * t;
  A.ease = t => t < 0.5 ? 2 * t * t : 1 - Math.pow(-2 * t + 2, 2) / 2;

  /* ---------- случайность (детерминированная) ---------- */
  A.rng = seed => {
    let s = seed >>> 0;
    return () => {
      s = (s + 0x6D2B79F5) | 0;
      let t = Math.imul(s ^ (s >>> 15), 1 | s);
      t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
      return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
    };
  };
  A.randn = r => {
    let u = 0, v = 0;
    while (u === 0) u = r();
    while (v === 0) v = r();
    return Math.sqrt(-2 * Math.log(u)) * Math.cos(2 * Math.PI * v);
  };
  A.hash = str => {
    let h = 2166136261;
    for (let i = 0; i < str.length; i++) { h ^= str.charCodeAt(i); h = Math.imul(h, 16777619); }
    return h >>> 0;
  };

  /* ---------- DOM / SVG ---------- */
  const setAttrs = (e, attrs, isSvg) => {
    for (const k in attrs) {
      const v = attrs[k];
      if (v == null || v === false) continue;
      if (k === 'class') isSvg ? e.setAttribute('class', v) : (e.className = v);
      else if (k === 'text') e.textContent = v;
      else if (k === 'html') e.innerHTML = v;
      else if (k === 'style' && typeof v === 'object') Object.assign(e.style, v);
      else if (k.slice(0, 2) === 'on' && typeof v === 'function') e.addEventListener(k.slice(2), v);
      else e.setAttribute(k, v === true ? '' : v);
    }
  };
  const append = (e, kids) => kids.flat(3).forEach(c => {
    if (c == null || c === false) return;
    e.append(c.nodeType ? c : document.createTextNode(String(c)));
  });
  A.el = (tag, attrs, ...kids) => { const e = document.createElement(tag); if (attrs) setAttrs(e, attrs, false); append(e, kids); return e; };
  A.s = (tag, attrs, ...kids) => { const e = document.createElementNS('http://www.w3.org/2000/svg', tag); if (attrs) setAttrs(e, attrs, true); append(e, kids); return e; };
  A.clear = e => { while (e.firstChild) e.removeChild(e.firstChild); return e; };
  A.esc = s => String(s).replace(/[&<>"]/g, c => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;' }[c]));

  /* Ползунок: форматирует <output id="{id}-o"> и вызывает onInput. Возвращает функцию-геттер. */
  A.range = (id, fmt, onInput) => {
    const inp = document.getElementById(id);
    if (!inp) return () => 0;
    const out = document.getElementById(id + '-o');
    const upd = () => { const v = parseFloat(inp.value); if (out && fmt) out.textContent = fmt(v); if (onInput) onInput(v); };
    inp.addEventListener('input', upd);
    if (out && fmt) out.textContent = fmt(parseFloat(inp.value));
    const get = () => parseFloat(inp.value);
    get.set = v => { inp.value = v; if (out && fmt) out.textContent = fmt(parseFloat(inp.value)); };
    get.el = inp;
    return get;
  };
  A.pressGroup = (buttons, btn) => buttons.forEach(b => b.setAttribute('aria-pressed', String(b === btn)));

  /* ---------- canvas ---------- */
  A.canvas = (cv, draw) => {
    const ctx = cv.getContext('2d');
    const st = { cv, ctx, w: 0, h: 0, draw };
    const fit = () => {
      const r = cv.getBoundingClientRect();
      if (!r.width || !r.height) return;
      const dpr = Math.min(2, window.devicePixelRatio || 1);
      st.w = r.width; st.h = r.height;
      const W = Math.max(1, Math.round(r.width * dpr)), H = Math.max(1, Math.round(r.height * dpr));
      if (cv.width !== W || cv.height !== H) { cv.width = W; cv.height = H; }
      ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
      if (st.draw) st.draw();
    };
    st.fit = fit;
    st.redraw = () => { if (!st.w) fit(); else if (st.draw) st.draw(); };
    if ('ResizeObserver' in window) new ResizeObserver(fit).observe(cv); else window.addEventListener('resize', fit);
    // первый рисунок — после завершения текущего скрипта, чтобы переменная с результатом уже существовала
    Promise.resolve().then(fit);
    A.onTheme(() => st.draw && st.w && st.draw());
    return st;
  };

  /* Оси графика. Возвращает функции X(v), Y(v) и рамку. */
  A.plot = (ctx, o) => {
    const C = A.C;
    const pad = Object.assign({ l: 46, r: 12, t: 10, b: 26 }, o.pad || {});
    const x0 = (o.x || 0) + pad.l, y0 = (o.y || 0) + pad.t;
    const w = Math.max(10, o.w - pad.l - pad.r), h = Math.max(10, o.h - pad.t - pad.b);
    const tx = v => o.xlog ? Math.log10(v) : v, ty = v => o.ylog ? Math.log10(v) : v;
    const X = v => x0 + (tx(v) - tx(o.xmin)) / (tx(o.xmax) - tx(o.xmin)) * w;
    const Y = v => y0 + h - (ty(v) - ty(o.ymin)) / (ty(o.ymax) - ty(o.ymin)) * h;
    ctx.save();
    ctx.font = '11px ' + A.FONT;
    ctx.lineWidth = 1;
    (o.yticks || []).forEach(v => {
      const yy = Math.round(Y(v)) + 0.5;
      ctx.strokeStyle = C.rule; ctx.beginPath(); ctx.moveTo(x0, yy); ctx.lineTo(x0 + w, yy); ctx.stroke();
      ctx.fillStyle = C.muted; ctx.textAlign = 'right'; ctx.textBaseline = 'middle';
      ctx.fillText((o.yfmt || String)(v), x0 - 6, yy);
    });
    (o.xticks || []).forEach(v => {
      const xx = Math.round(X(v)) + 0.5;
      if (o.xgrid) { ctx.strokeStyle = C.rule; ctx.beginPath(); ctx.moveTo(xx, y0); ctx.lineTo(xx, y0 + h); ctx.stroke(); }
      ctx.fillStyle = C.muted; ctx.textAlign = 'center'; ctx.textBaseline = 'top';
      ctx.fillText((o.xfmt || String)(v), xx, y0 + h + 6);
    });
    ctx.strokeStyle = C.ruleStrong; ctx.beginPath(); ctx.moveTo(x0, y0 + h + 0.5); ctx.lineTo(x0 + w, y0 + h + 0.5); ctx.stroke();
    ctx.restore();
    return { X, Y, x0, y0, w, h };
  };
  A.path = (ctx, pts, color, width, dash) => {
    if (!pts.length) return;
    ctx.save();
    ctx.strokeStyle = color; ctx.lineWidth = width || 2; ctx.lineJoin = 'round'; ctx.lineCap = 'round';
    if (dash) ctx.setLineDash(dash);
    ctx.beginPath();
    pts.forEach((p, i) => i ? ctx.lineTo(p[0], p[1]) : ctx.moveTo(p[0], p[1]));
    ctx.stroke();
    ctx.restore();
  };
  A.dot = (ctx, x, y, r, fill, stroke, sw) => {
    ctx.beginPath(); ctx.arc(x, y, r, 0, Math.PI * 2);
    if (fill) { ctx.fillStyle = fill; ctx.fill(); }
    if (stroke) { ctx.strokeStyle = stroke; ctx.lineWidth = sw || 2; ctx.stroke(); }
  };
  A.text = (ctx, str, x, y, o) => {
    o = o || {};
    ctx.save();
    ctx.font = (o.weight || 400) + ' ' + (o.size || 12) + 'px ' + (o.mono ? A.MONO : A.FONT);
    ctx.fillStyle = o.color || A.C.ink; ctx.textAlign = o.align || 'left'; ctx.textBaseline = o.base || 'alphabetic';
    if (o.halo) { ctx.lineWidth = 4; ctx.strokeStyle = o.halo; ctx.lineJoin = 'round'; ctx.strokeText(str, x, y); }
    ctx.fillText(str, x, y);
    ctx.restore();
  };

  /* ---------- видимость и анимация ---------- */
  A.visible = (el, cb) => {
    if (!('IntersectionObserver' in window)) { cb(true); return; }
    new IntersectionObserver(es => es.forEach(e => cb(e.isIntersecting)), { rootMargin: '120px' }).observe(el);
  };
  /* Цикл анимации, который работает только пока элемент виден. tick(dt) → false останавливает цикл. */
  A.loop = (el, tick, opts) => {
    opts = opts || {};
    let vis = false, raf = 0, last = 0;
    const ctl = { running: opts.autostart !== false && !(opts.decorative && A.reduced) };
    const frame = t => {
      raf = 0;
      if (!vis || !ctl.running) { last = 0; return; }
      const dt = last ? Math.min(0.05, (t - last) / 1000) : 1 / 60;
      last = t;
      let keep;
      try { keep = tick(dt, t); } catch (e) { console.error(e); keep = false; }
      if (keep === false) { ctl.running = false; if (ctl.onstop) ctl.onstop(); return; }
      raf = requestAnimationFrame(frame);
    };
    const kick = () => { if (!raf && vis && ctl.running) { last = 0; raf = requestAnimationFrame(frame); } };
    ctl.start = () => { ctl.running = true; kick(); };
    ctl.stop = () => { ctl.running = false; };
    ctl.toggle = () => { if (ctl.running) ctl.stop(); else ctl.start(); return ctl.running; };
    ctl.visible = () => vis;
    A.visible(el, v => { vis = v; if (v && opts.onshow) opts.onshow(); kick(); });
    return ctl;
  };

  /* ---------- подсказка ---------- */
  let tipEl = null;
  A.tip = (html, x, y) => {
    tipEl = tipEl || document.getElementById('tip');
    if (!tipEl) return;
    if (html == null) { tipEl.classList.remove('on'); return; }
    tipEl.innerHTML = html;
    tipEl.classList.add('on');
    const r = tipEl.getBoundingClientRect();
    let tx = x + 14, ty = y + 16;
    if (tx + r.width > innerWidth - 8) tx = x - r.width - 14;
    if (ty + r.height > innerHeight - 8) ty = y - r.height - 12;
    tipEl.style.transform = `translate(${Math.max(4, tx)}px, ${Math.max(4, ty)}px)`;
  };
  A.tipOn = (el, fn) => {
    el.addEventListener('pointermove', e => { const h = fn(e); if (h == null) A.tip(null); else A.tip(h, e.clientX, e.clientY); });
    el.addEventListener('pointerleave', () => A.tip(null));
  };

  /* Безопасный запуск модулей: ошибка в одном не ломает остальные. */
  A.mod = (name, fn) => { try { fn(); } catch (e) { console.error('[atlas:' + name + ']', e); } };

  /* ---------- навигация: подсветка текущей станции ---------- */
  A.mod('nav', () => {
    const links = A.$$('.rail a');
    const byId = new Map(links.map(a => [a.getAttribute('href').slice(1), a]));
    const rail = A.$('.rail');
    const setActive = id => {
      links.forEach(a => a.removeAttribute('aria-current'));
      const a = byId.get(id);
      if (!a) return;
      a.setAttribute('aria-current', 'true');
      if (rail && rail.scrollWidth > rail.clientWidth + 4) {
        const r = a.getBoundingClientRect(), rr = rail.getBoundingClientRect();
        if (r.left < rr.left + 20 || r.right > rr.right - 20) rail.scrollLeft += (r.left - rr.left) - rr.width / 2 + r.width / 2;
      } else if (rail && rail.scrollHeight > rail.clientHeight + 4) {
        const r = a.getBoundingClientRect(), rr = rail.getBoundingClientRect();
        if (r.top < rr.top + 20 || r.bottom > rr.bottom - 20) rail.scrollTop += (r.top - rr.top) - rr.height / 2;
      }
    };
    if (!('IntersectionObserver' in window)) return;
    const io = new IntersectionObserver(es => {
      es.forEach(e => { if (e.isIntersecting) setActive(e.target.id); });
    }, { rootMargin: '-30% 0px -65% 0px' });
    A.$$('main .sec').forEach(s => io.observe(s));
    setActive('map');
  });
})();
