/* Станция 06b: Box и изображения. Рамка на условной картинке, перевод долей в пиксели, запас при низкой уверенности.
   Готовые рамки — только ответы из документации (examples.json: primitives_box#mug, cookbooks_feeder_watch#*).
   Ползунки — значения читателя, не ответы модели. Расчёты — TSMath (ts-math.js, покрыты тестами). */
(function (root) {
  'use strict';
  if (typeof document === 'undefined' || !root.TSMath) return;
  const M = root.TSMath;
  const $ = id => document.getElementById(id);
  const host = $('ts-box-lab');
  if (!host) return;
  const SVG = 'http://www.w3.org/2000/svg';
  const s = (tag, attrs, text) => { const e = document.createElementNS(SVG, tag); Object.entries(attrs || {}).forEach(([k, v]) => e.setAttribute(k, String(v))); if (text) e.textContent = text; return e; };
  const f2 = x => Number(x).toFixed(2).replace('.', ',');
  // Четырёхзначные числа без пробела (1568), с пяти знаков — с неразрывным пробелом (78 400), как в тексте атласа.
  const int = x => { const n = Math.round(x); return Math.abs(n) >= 10000 ? n.toLocaleString('ru-RU') : String(n); };
  const W = 480, H = 270; // условная картинка 16:9; доли не зависят от размера

  // Ответы из документации. scene — что рисовать на условной картинке (фигуры поставлены по рамкам ответа).
  const examples = ((root.TypeSafeExamples || {}).examples || []).filter(e => /^(primitives_box|cookbooks_feeder_watch)#/.test(e.id));
  const presetOf = id => examples.find(e => e.id === id);
  const PRESETS = [
    { id: 'primitives_box#mug', label: 'Кружка на кухне (страница Box)', scene: 'mug' },
    { id: 'cookbooks_feeder_watch#position', label: 'Кормушка: «самая левая» и «самая правая» птица', scene: 'birds' },
    { id: 'cookbooks_feeder_watch#species', label: 'Кормушка: птицы названы по виду', scene: 'birds' }
  ].filter(p => presetOf(p.id));

  const sel = $('ts-box-preset'), out = $('ts-box-out'), json = $('ts-box-json'), fig = $('ts-box-figure');
  const edges = ['top', 'bottom', 'left', 'right'].map(k => ({ k, input: $('ts-box-' + k), output: $('ts-box-' + k + '-out') }));
  const conf = $('ts-box-conf'), confOut = $('ts-box-conf-out'), thr = $('ts-box-thr'), thrOut = $('ts-box-thr-out'), pad = $('ts-box-pad'), padOut = $('ts-box-pad-out');
  const wIn = $('ts-box-w'), hIn = $('ts-box-h');
  let current = null; // { answers: {key: {box, confidence}}, source, scene, edited }
  let active = null;  // ключ рамки, которую двигают ползунки

  PRESETS.forEach(p => { const o = document.createElement('option'); o.value = p.id; o.textContent = p.label; sel.append(o); });
  const own = document.createElement('option'); own.value = 'own'; own.textContent = 'Свои значения (не ответ модели)'; sel.append(own);
  const activeSel = $('ts-box-active');

  function load(id) {
    const preset = PRESETS.find(p => p.id === id);
    if (preset) {
      const ex = presetOf(id);
      const answers = {};
      Object.entries(ex.response.answers).forEach(([k, a]) => { answers[k] = { box: Object.assign({}, a.box), confidence: a.confidence }; });
      current = { answers, source: ex, scene: preset.scene, edited: false, instructions: Object.fromEntries(Object.entries(ex.request.questions).map(([k, q]) => [k, q.instructions])) };
    } else {
      current = { answers: { target: { box: { top: 0.3, bottom: 0.7, left: 0.3, right: 0.6 }, confidence: 0.5 } }, source: null, scene: 'none', edited: true, instructions: { target: 'ваш объект' } };
    }
    activeSel.replaceChildren(...Object.keys(current.answers).map(k => { const o = document.createElement('option'); o.value = k; o.textContent = k; return o; }));
    active = Object.keys(current.answers)[0];
    syncInputs();
    render();
  }

  function syncInputs() {
    const a = current.answers[active];
    edges.forEach(e => { e.input.value = String(a.box[e.k]); });
    conf.value = String(a.confidence == null ? 0 : a.confidence);
  }

  function readInputs() {
    const a = current.answers[active];
    const next = {}; edges.forEach(e => { next[e.k] = Number(e.input.value); });
    // Ползунки не дают перевернуть рамку: верх выше низа, левый край левее правого.
    if (next.top >= next.bottom) next.bottom = Math.min(1, next.top + 0.01);
    if (next.left >= next.right) next.right = Math.min(1, next.left + 0.01);
    a.box = next; a.confidence = Number(conf.value);
    current.edited = true;
    render();
  }

  function scene(svg) {
    const g = s('g', { class: 'ts-box-scene', 'aria-hidden': 'true' });
    if (current.scene === 'mug') {
      g.append(s('rect', { x: 0, y: H * 0.8, width: W, height: H * 0.2, class: 'ts-box-counter' }));
      const x0 = 0.47 * W, x1 = 0.76 * W, y0 = 0.3 * H, y1 = 0.8 * H; // кружка внутри рамки ответа
      g.append(s('rect', { x: x0, y: y0, width: x1 - x0, height: y1 - y0, rx: 10, class: 'ts-box-obj' }));
      g.append(s('path', { d: `M${x1} ${y0 + 22} q 34 6 30 40 q -4 30 -30 34`, class: 'ts-box-handle' }));
    } else if (current.scene === 'birds') {
      g.append(s('rect', { x: W * 0.05, y: H * 0.93, width: W * 0.9, height: H * 0.04, class: 'ts-box-counter' }));
      g.append(s('ellipse', { cx: 0.275 * W, cy: 0.76 * H, rx: 0.12 * W, ry: 0.14 * H, class: 'ts-box-obj' }));
      g.append(s('ellipse', { cx: 0.66 * W, cy: 0.64 * H, rx: 0.05 * W, ry: 0.22 * H, class: 'ts-box-obj ts-box-obj-2' }));
    }
    svg.append(g);
  }

  function render() {
    const a = current.answers[active];
    edges.forEach(e => { e.output.textContent = f2(e.input.value); });
    confOut.textContent = f2(conf.value); thrOut.textContent = f2(thr.value); padOut.textContent = f2(pad.value);
    const w = Number(wIn.value), h = Number(hIn.value);
    const svg = s('svg', { viewBox: `0 0 ${W} ${H}`, role: 'img', 'aria-labelledby': 'ts-box-svg-t ts-box-svg-d', class: 'ts-box-svg' });
    svg.append(s('title', { id: 'ts-box-svg-t' }, 'Рамки Box на условной картинке'));
    const desc = Object.entries(current.answers).map(([k, x]) => `${k}: слева ${f2(x.box.left)}, справа ${f2(x.box.right)}, сверху ${f2(x.box.top)}, снизу ${f2(x.box.bottom)}`).join('; ');
    svg.append(s('desc', { id: 'ts-box-svg-d' }, desc));
    svg.append(s('rect', { x: 0.5, y: 0.5, width: W - 1, height: H - 1, class: 'ts-box-frame' }));
    scene(svg);
    // Сетка долей: 0, 0,25, 0,5, 0,75, 1 по обеим осям.
    const grid = s('g', { class: 'ts-box-grid', 'aria-hidden': 'true' });
    [0.25, 0.5, 0.75].forEach(t => { grid.append(s('line', { x1: t * W, y1: 0, x2: t * W, y2: H })); grid.append(s('line', { x1: 0, y1: t * H, x2: W, y2: t * H })); });
    svg.append(grid);
    const low = Number.isFinite(a.confidence) && a.confidence < Number(thr.value);
    Object.entries(current.answers).forEach(([k, x], i) => {
      const b = x.box;
      const cls = k === active ? 'ts-box-rect' : 'ts-box-rect ts-box-rect-other';
      svg.append(s('rect', { x: b.left * W, y: b.top * H, width: (b.right - b.left) * W, height: (b.bottom - b.top) * H, class: cls }));
      // Подпись первой рамки — над ней, второй — у нижнего края внутри: у совпавших рамок подписи не наложатся.
      const y = i === 0 ? Math.max(12, b.top * H - 5) : b.bottom * H - 6;
      svg.append(s('text', { x: b.left * W + 4, y, class: 'ts-box-label' }, `${k} · ${x.confidence == null ? 'null' : f2(x.confidence)}`));
    });
    if (low) {
      const p = M.boxPad(a.box, Number(pad.value));
      svg.append(s('rect', { x: p.left * W, y: p.top * H, width: (p.right - p.left) * W, height: (p.bottom - p.top) * H, class: 'ts-box-pad' }));
    }
    fig.replaceChildren(svg);

    const lines = [];
    const sizeOk = Number.isInteger(w) && Number.isInteger(h) && w > 0 && h > 0;
    if (sizeOk) {
      const px = M.boxPixels(a.box, w, h);
      lines.push(`Рамка «${active}» в пикселях изображения ${int(w)} × ${int(h)}: от (${int(px.left)}, ${int(px.top)}) до (${int(px.right)}, ${int(px.bottom)}) — это ${int(px.right - px.left)} × ${int(px.bottom - px.top)} пикселей, ${(M.boxArea(a.box) * 100).toFixed(1).replace('.', ',')} % площади.`);
      const fits = M.imageFits(w, h);
      if (!fits.fits) {
        const fit = M.fitImage(w, h);
        if (Math.max(w, h) <= M.IMAGE_LIMITS.maxSide) lines.push('Такое изображение API отклонит: каждая сторона должна быть не меньше 280 пикселей. Увеличьте его или добавьте поля.');
        else if (M.imageFits(fit.width, fit.height).fits) lines.push(`Такое изображение API отклонит: каждая сторона должна быть от 280 до 1568 пикселей. Уменьшите его, сохранив пропорции, до ${int(fit.width)} × ${int(fit.height)}. Доли рамки от этого не изменятся.`);
        else lines.push(`Такое изображение API отклонит. Даже после уменьшения до ${int(fit.width)} × ${int(fit.height)} короткая сторона будет меньше 280 пикселей: снимок слишком вытянут. Обрежьте его или добавьте поля.`);
      }
    } else lines.push('Введите ширину и высоту изображения целыми числами, чтобы перевести доли в пиксели.');
    if (a.confidence == null) lines.push('Confidence не пришёл (null): API это допускает. Решите заранее, как с таким ответом обращаться.');
    else if (low) {
      const p = M.boxPad(a.box, Number(pad.value));
      lines.push(`Confidence ${f2(a.confidence)} ниже вашего порога ${f2(thr.value)}. Пунктир — рамка, расширенная на ${f2(pad.value)} с каждой стороны: top ${f2(p.top)}, bottom ${f2(p.bottom)}, left ${f2(p.left)}, right ${f2(p.right)}. Ещё один вариант — спросить заново по увеличенной вырезке.`);
    } else lines.push(`Confidence ${f2(a.confidence)} не ниже вашего порога ${f2(thr.value)}: рамку можно брать как есть.`);
    const keys = Object.keys(current.answers);
    if (keys.length === 2) {
      const iou = M.boxIoU(current.answers[keys[0]].box, current.answers[keys[1]].box);
      lines.push(`Две рамки перекрываются на ${f2(iou)} по мере IoU (общая площадь, делённая на площадь объединения). ${iou > 0.5 ? 'Почти одна и та же область: вероятно, обе рамки легли на один предмет.' : 'Рамки почти не пересекаются: это разные предметы.'}`);
    }
    if (current.source && !current.edited) lines.push(`Это ответ ${current.source.response.model} из документации: ${current.source.note || 'рамка и confidence — как на странице'}.`);
    else lines.push('Значения изменены вами: это уже не ответ модели, а учебный пример.');
    out.replaceChildren(...lines.map(t => { const p = document.createElement('p'); p.textContent = t; return p; }));

    const answers = Object.fromEntries(Object.entries(current.answers).map(([k, x]) => [k, { type: 'box', box: x.box, confidence: x.confidence }]));
    json.textContent = JSON.stringify({ model: current.source && !current.edited ? current.source.response.model : '…', answers }, null, 2);
    const src = $('ts-box-src');
    src.replaceChildren();
    if (current.source) {
      const link = document.createElement('a'); link.href = current.source.url; link.target = '_blank'; link.rel = 'noopener noreferrer';
      link.textContent = current.source.url.replace('https://', '');
      src.append('Источник ответа: ', link, `, снимок ${current.source.snapshot.split('-').reverse().join('.')}. Вопросы: ${Object.entries(current.instructions).map(([k, t]) => `${k} — «${t}»`).join('; ')}.`);
    }
  }

  sel.addEventListener('change', () => load(sel.value));
  activeSel.addEventListener('change', () => { active = activeSel.value; syncInputs(); render(); });
  edges.forEach(e => e.input.addEventListener('input', readInputs));
  conf.addEventListener('input', readInputs);
  [thr, pad, wIn, hIn].forEach(x => x.addEventListener('input', render));
  load(PRESETS.length ? PRESETS[0].id : 'own');
})(typeof window !== 'undefined' ? window : globalThis);
