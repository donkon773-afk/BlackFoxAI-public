/* Расширения: мини-RAG, вызов инструмента, мультимодальность, цикл агента. */

/* ================= Мини-RAG ================= */
Atlas.mod('rag', () => {
  const A = Atlas;
  const q = A.$('#rag-q'); if (!q) return;
  const DOCS = [
    ['Видеокарта RTX 3060', 'RTX 3060 оснащена 12 ГБ видеопамяти GDDR6 с пропускной способностью 360 ГБ/с. Этого хватает для моделей 7–8B в 4-битной квантизации.'],
    ['Размер модели 8B', 'Модель на 8 млрд параметров в формате Q4_K_M занимает около 5 ГБ видеопамяти, а в BF16 — около 16 ГБ.'],
    ['KV-cache', 'KV-cache хранит ключи и значения прошлых токенов. У Llama 3 8B он занимает 128 КБ памяти на каждый токен контекста.'],
    ['Температура', 'Температура сэмплирования делит логиты перед softmax: низкая температура делает ответ предсказуемым, высокая — разнообразным.'],
    ['Токенизация', 'Токенизатор BPE объединяет частые пары символов в токены. Русский текст обычно требует больше токенов, чем английский.'],
    ['Apple M5 Pro', 'Apple M5 Pro использует единую память до 64 ГБ с пропускной способностью 307 ГБ/с, доступную процессору и графике.'],
    ['Модуль Пельтье', 'Модуль Пельтье создаёт разницу температур при прохождении тока и используется в компактных холодильниках.'],
    ['Рецепт борща', 'Для борща нужны свёкла, капуста, картофель, морковь, лук и немного уксуса.']
  ];
  const SAMPLES = ['Сколько видеопамяти у RTX 3060 и хватит ли её для модели 8B?', 'Сколько памяти занимает KV-cache на токен?', 'Как температура влияет на ответ модели?', 'Что нужно для борща?'];
  const norm = s => s.toLowerCase().replace(/ё/g, 'е');
  // стоп-слова приводятся к той же форме, что и текст (ё → е), иначе «её» не отфильтруется
  const STOP = new Set(norm('и в во на для с со у а что как это её его ли же до о об от по при из к но не или ни мне ты вы мы он она они сколько хватит нужно нужны').split(' '));
  const stem = w => w.length > 5 ? w.slice(0, 5) : w;
  const terms = s => (norm(s).match(/[a-zа-я0-9]+/g) || []).filter(w => !STOP.has(w) && w.length > 1).map(stem);
  const docT = DOCS.map(d => terms(d[0] + ' ' + d[1]));
  const df = new Map(); docT.forEach(ts => new Set(ts).forEach(t => df.set(t, (df.get(t) || 0) + 1)));
  const idf = t => Math.log((DOCS.length + 1) / ((df.get(t) || 0) + 1)) + 1;
  const vec = ts => { const m = new Map(); ts.forEach(t => m.set(t, (m.get(t) || 0) + 1)); m.forEach((v, k) => m.set(k, v * idf(k))); return m; };
  const docV = docT.map(vec);
  const cos = (a, b) => { let d = 0, na = 0, nb = 0; a.forEach((v, k) => { na += v * v; if (b.has(k)) d += v * b.get(k); }); b.forEach(v => { nb += v * v; }); return na && nb ? d / Math.sqrt(na * nb) : 0; };
  const STAGES = ['Вопрос', 'Вектор вопроса', 'Поиск ближайших', 'Топ-2 фрагмента', 'Промпт', 'LLM → ответ'];
  const RELEVANT = { 0: [0, 1], 1: [2], 2: [3], 3: [7] }; // какие документы по смыслу отвечают на примеры вопросов
  const flow = A.$('#rag-flow');
  let lit = 5, timer = 0;
  const drawFlow = () => {
    A.clear(flow);
    const gap = 860 / (STAGES.length - 1);
    flow.append(A.s('line', { x1: 20, y1: 30, x2: 880, y2: 30, style: 'stroke:var(--ext);stroke-width:6;stroke-opacity:.3' }));
    STAGES.forEach((s, i) => {
      const x = 20 + i * gap, on = i <= lit;
      flow.append(A.s('circle', { cx: x, cy: 30, r: on ? 11 : 8, style: `fill:${on ? 'var(--ext)' : 'var(--surface)'};stroke:var(--ext);stroke-width:3` }));
      flow.append(A.s('text', { x, y: 66, 'text-anchor': i === 0 ? 'start' : i === STAGES.length - 1 ? 'end' : 'middle', style: `font-size:12.5px;font-weight:${i === lit ? 700 : 500};fill:var(--ink)`, text: s }));
    });
  };
  const search = animate => {
    const qv = vec(terms(q.value)), res = DOCS.map((d, i) => ({ i, s: cos(qv, docV[i]) })).sort((a, b) => b.s - a.s);
    const box = A.clear(A.$('#rag-results'));
    box.append(A.el('p', { class: 'small', style: 'margin:0 0 6px;font-weight:600', text: 'Сходство вопроса с документами (косинус TF-IDF-векторов)' }));
    res.forEach((r, k) => box.append(A.el('div', { style: `display:grid;grid-template-columns:1fr 60px;gap:4px 10px;margin-bottom:8px;${k < 2 && r.s > 0 ? '' : 'opacity:.55'}` },
      A.el('div', null, A.el('b', { style: 'font-size:14px', text: (k < 2 && r.s > 0 ? '✓ ' : '') + DOCS[r.i][0] }), A.el('div', { class: 'small', style: 'color:var(--ink-2)', text: DOCS[r.i][1] })),
      A.el('div', { class: 'mono small', style: 'text-align:right', text: A.fix(r.s, 3) }),
      A.el('div', { class: 'bar-track', style: 'grid-column:1/-1;height:6px' }, A.el('div', { class: 'bar-fill', style: `width:${r.s * 100}%;--c:var(--ext)` })))));
    const top = res.filter(r => r.s > 0).slice(0, 2);
    const si = SAMPLES.indexOf(q.value), rel = RELEVANT[si];
    const falsePos = rel ? top.filter(r => !rel.includes(r.i)) : [];
    box.append(A.el('p', { class: 'note', style: 'margin-top:6px', text: !top.length
      ? 'Ни одно слово вопроса не встретилось в документах: лексический поиск ничего не нашёл. Нейросетевые эмбеддинги сравнивают смысл и нашли бы близкие по теме тексты даже без общих слов.'
      : falsePos.length
        ? `Ложное совпадение: «${DOCS[falsePos[0].i][0]}» попал в топ только из-за общих слов, по смыслу он не про это. Так ошибается лексический поиск; нейросетевые эмбеддинги различают такие случаи лучше, а в реальных системах ещё добавляют переранжирование (reranker).`
        : 'Поиск идёт по совпадению основ слов (первые 5 букв), с весом редких слов выше частых (IDF). Реальные RAG-системы используют нейросетевые эмбеддинги и часто совмещают их с таким лексическим поиском (гибридный поиск).' }));
    A.$('#rag-prompt').textContent =
`[system] Отвечай только по документам ниже. Если ответа в них нет — скажи «в документах нет ответа». Указывай номер документа.

${top.length ? top.map((r, k) => `<документ ${k + 1}: «${DOCS[r.i][0]}»>\n${DOCS[r.i][1]}\n</документ>`).join('\n\n') : '(подходящих документов не найдено)'}

[user] ${q.value}`;
    if (animate && !A.reduced) {
      clearInterval(timer); lit = 0; drawFlow();
      timer = setInterval(() => { lit++; drawFlow(); if (lit >= STAGES.length - 1) clearInterval(timer); }, 380);
    } else { lit = STAGES.length - 1; drawFlow(); }
  };
  const chips = A.$('#rag-samples');
  SAMPLES.forEach(s => chips.append(A.el('button', { class: 'chip', type: 'button', style: '--c:var(--ext)', text: s, onclick: () => { q.value = s; search(true); } })));
  A.$('#rag-go').addEventListener('click', () => search(true));
  q.addEventListener('keydown', e => { if (e.key === 'Enter') search(true); });
  search(false);
});

/* ================= Вызов инструмента ================= */
Atlas.mod('fcall', () => {
  const A = Atlas;
  const chat = A.$('#fc-chat'); if (!chat) return;
  const STEPS = [
    { who: 'system + tools', c: 'base', t: `Ты помощник. Доступный инструмент:
{
  "name": "get_weather",
  "description": "Прогноз погоды для города",
  "parameters": {
    "type": "object",
    "properties": {
      "city": {"type": "string"},
      "date": {"type": "string"}
    },
    "required": ["city"]
  }
}`, e: 'Программа передаёт модели описание инструментов вместе с системным промптом. Для модели это просто токены в начале контекста, но при дообучении её научили понимать такой формат.' },
    { who: 'user', c: 'inf', t: 'Нужен ли завтра зонт в Киеве?', e: 'Пользователь задаёт вопрос, на который модель не может ответить из обучающих данных: прогноз на завтра ей неизвестен.' },
    { who: 'assistant → вызов', c: 'ext', t: `{"name": "get_weather",
 "arguments": {"city": "Киев", "date": "завтра"}}`, e: 'Вместо текста модель генерирует структурированный вызов — это тоже обычные токены, но в формате, который программа может разобрать. Генерация на этом останавливается.' },
    { who: 'tool', c: 'hw', t: `{"city": "Киев", "date": "завтра",
 "precip_probability": 0.8, "temp_c": 12}`, e: 'Программа-оркестратор выполняет функцию (здесь — запрос к сервису погоды; данные вымышлены) и добавляет результат в контекст отдельным сообщением с ролью tool.' },
    { who: 'assistant', c: 'inf', t: 'Да, лучше взять: завтра в Киеве вероятность дождя около 80%, около +12 °C.', e: 'Модель вызывается ещё раз, теперь с результатом инструмента в контексте, и формулирует ответ. Так модель «узнаёт» свежие данные, не меняя весов.' }
  ];
  let cur = 2;
  const render = () => {
    A.clear(chat);
    STEPS.forEach((s, i) => {
      if (i > cur) return;
      chat.append(A.el('div', { class: 'msg' + (i === cur ? ' now' : i < cur - 1 ? ' dimmed' : ''), style: `--c:var(--${s.c})` },
        A.el('div', { class: 'who', style: `color:var(--${s.c})`, text: s.who }), A.el('pre', { text: s.t })));
    });
    A.$('#fc-explain').innerHTML = `<p><b>Шаг ${cur + 1} из ${STEPS.length}</b></p><p>${STEPS[cur].e}</p>`;
    A.$('#fc-prev').disabled = cur === 0; A.$('#fc-next').disabled = cur === STEPS.length - 1;
  };
  A.$('#fc-prev').addEventListener('click', () => { cur = Math.max(0, cur - 1); render(); });
  A.$('#fc-next').addEventListener('click', () => { cur = Math.min(STEPS.length - 1, cur + 1); render(); });
  render();
});

/* ================= Мультимодальность ================= */
Atlas.mod('multimodal', () => {
  const A = Atlas;
  const cv = A.$('#mm-canvas'); if (!cv) return;
  const IMG = 196, G = 7, PS = IMG / G;
  const pic = document.createElement('canvas'); pic.width = IMG; pic.height = IMG;
  (() => {
    const c = pic.getContext('2d');
    const sky = c.createLinearGradient(0, 0, 0, IMG); sky.addColorStop(0, '#7FB6F0'); sky.addColorStop(1, '#D8ECFF');
    c.fillStyle = sky; c.fillRect(0, 0, IMG, IMG);
    c.fillStyle = '#FFC93C'; c.beginPath(); c.arc(150, 45, 22, 0, 7); c.fill();
    c.fillStyle = '#5DAA5A'; c.beginPath(); c.moveTo(0, 150); c.quadraticCurveTo(60, 100, 120, 145); c.quadraticCurveTo(160, 120, 196, 140); c.lineTo(196, 196); c.lineTo(0, 196); c.fill();
    c.fillStyle = '#3E8A43'; c.fillRect(0, 170, 196, 26);
    c.fillStyle = '#E8DCC8'; c.fillRect(48, 118, 50, 42); c.fillStyle = '#B5523B'; c.beginPath(); c.moveTo(42, 120); c.lineTo(73, 92); c.lineTo(104, 120); c.fill();
    c.fillStyle = '#6B4A2F'; c.fillRect(66, 138, 12, 22); c.fillStyle = '#9BD0F5'; c.fillRect(52, 126, 11, 10);
  })();
  const TXT = ['Что', 'на', 'картинке', '?'];
  let p = 1;
  const st = A.canvas(cv, () => draw());
  function draw() {
    const { ctx, w, h } = st; if (!w) return;
    const C = A.C; ctx.clearRect(0, 0, w, h);
    const narrow = w < 560, ix = 10, iy = 24, ts = narrow ? 18 : 22;
    const rx = narrow ? 10 : IMG + 60, ry = narrow ? IMG + 60 : 60;
    const cols = Math.max(8, Math.floor((w - rx - 10) / (ts + 3)));
    ctx.drawImage(pic, ix, iy);
    A.text(ctx, `изображение → ${G}×${G} = ${G * G} патчей`, ix, 16, { size: 12, weight: 600, color: C.ink });
    ctx.strokeStyle = 'rgba(255,255,255,.85)'; ctx.lineWidth = 1;
    for (let k = 1; k < G; k++) { ctx.beginPath(); ctx.moveTo(ix + k * PS, iy); ctx.lineTo(ix + k * PS, iy + IMG); ctx.moveTo(ix, iy + k * PS); ctx.lineTo(ix + IMG, iy + k * PS); ctx.stroke(); }
    if (!narrow) A.text(ctx, 'энкодер (ViT) → проектор (MLP) → векторы размерности D', rx, 40, { size: 12, color: C.muted });
    for (let i = 0; i < G * G; i++) {
      const t0 = i / (G * G) * 0.7, f = A.ease(A.clamp((p - t0) / 0.3, 0, 1));
      if (f <= 0) continue;
      const sx = ix + (i % G) * PS, sy = iy + Math.floor(i / G) * PS;
      const tx = rx + (i % cols) * (ts + 3), ty = ry + Math.floor(i / cols) * (ts + 3);
      const x = A.lerp(sx, tx, f), y = A.lerp(sy, ty, f), s = A.lerp(PS, ts, f);
      ctx.drawImage(pic, (i % G) * PS, Math.floor(i / G) * PS, PS, PS, x, y, s, s);
      if (f >= 1) { ctx.strokeStyle = C.ext; ctx.lineWidth = 1.5; ctx.strokeRect(x, y, s, s); }
    }
    if (p >= 1) {
      const last = G * G, x0 = rx + (last % cols) * (ts + 3), y0 = ry + Math.floor(last / cols) * (ts + 3);
      let x = x0, y = y0;
      ctx.font = '600 12px ' + A.MONO;
      TXT.forEach(t => {
        const tw = ctx.measureText(t).width + 12;
        if (x + tw > w - 6) { x = rx; y += ts + 3; }
        ctx.fillStyle = A.alpha(C.inf, 0.18); ctx.fillRect(x, y, tw, ts); ctx.strokeStyle = C.inf; ctx.strokeRect(x, y, tw, ts);
        A.text(ctx, t, x + 6, y + ts * 0.7, { size: 12, mono: true, weight: 600, color: C.ink });
        x += tw + 3;
      });
      A.text(ctx, `${G * G} визуальных токенов + ${TXT.length} текстовых → одна последовательность для Transformer`, rx, Math.min(h - 8, y + ts + 22), { size: 12, color: C.ink, weight: 600 });
    }
  }
  const btn = A.$('#mm-play');
  const loop = A.loop(cv, dt => { p = Math.min(1, p + dt / 3.2); draw(); if (p >= 1) { btn.textContent = '▶ Показать'; return false; } }, { autostart: false });
  btn.addEventListener('click', () => { p = 0; btn.textContent = '… идёт'; loop.start(); });
  if (cv.getBoundingClientRect().width < 560) cv.style.height = '360px';
});

/* ================= Цикл агента ================= */
Atlas.mod('agent', () => {
  const A = Atlas;
  const svg = A.$('#ag-svg'); if (!svg) return;
  const NODES = ['Цель', 'План', 'Действие', 'Наблюдение', 'Проверка'];
  const LOG = [
    [0, 'Цель', 'Узнать, поместится ли Qwen2.5-14B в Q4 на RTX 3060, и дать команду запуска.'],
    [1, 'План', 'Найти размер файла Q4_K_M → сравнить с 12 ГБ → учесть KV-cache → составить команду.'],
    [2, 'Действие', 'search_models("Qwen2.5-14B GGUF Q4_K_M")'],
    [3, 'Наблюдение', 'Файл ≈ 9 ГБ (пример ответа инструмента).'],
    [4, 'Проверка', '9 ГБ + KV-cache на 8K токенов (≈1,5 ГБ) + служебное ≈ 11,3 ГБ < 12 ГБ. Помещается впритык, контекст больше 8K не поместится.'],
    [1, 'План', 'Составить команду с ограничением контекста и проверить её.'],
    [2, 'Действие', 'run("llama-server -m qwen2.5-14b-q4_k_m.gguf -ngl 99 -c 8192")'],
    [3, 'Наблюдение', 'Сервер запущен, занято 11,2 ГБ VRAM (пример).'],
    [4, 'Проверка', 'Цель достигнута, можно отвечать.'],
    [-1, 'Ответ', 'Да, помещается при контексте до ~8K токенов. Команда: llama-server -m qwen2.5-14b-q4_k_m.gguf -ngl 99 -c 8192']
  ];
  let k = 0;
  const cx = 250, cy = 170, R = 120;
  const pos = i => { const a = -Math.PI / 2 + i / NODES.length * Math.PI * 2; return [cx + Math.cos(a) * R, cy + Math.sin(a) * R]; };
  const draw = () => {
    A.clear(svg);
    svg.append(A.s('circle', { cx, cy, r: R, style: 'fill:none;stroke:var(--ext);stroke-width:6;stroke-opacity:.3' }));
    const curNode = LOG[k][0];
    NODES.forEach((n, i) => {
      const [x, y] = pos(i), on = i === curNode;
      svg.append(A.s('circle', { cx: x, cy: y, r: on ? 30 : 24, style: `fill:${on ? 'var(--ext)' : 'var(--surface)'};stroke:var(--ext);stroke-width:3` }));
      svg.append(A.s('text', { x, y: y + 4, 'text-anchor': 'middle', style: `font-size:${on ? 12 : 11}px;font-weight:600;fill:${on ? '#fff' : 'var(--ink)'}`, text: n }));
    });
    const done = curNode === -1;
    svg.append(A.s('rect', { x: cx - 50, y: cy - 20, width: 100, height: 40, rx: 10, style: `fill:${done ? 'var(--good)' : 'var(--surface-2)'};stroke:var(--rule-strong)` }));
    svg.append(A.s('text', { x: cx, y: cy + 5, 'text-anchor': 'middle', style: `font-size:13px;font-weight:700;fill:${done ? '#fff' : 'var(--ink)'}`, text: done ? 'Ответ' : 'LLM' }));
    svg.append(A.s('text', { x: cx, y: 345, 'text-anchor': 'middle', style: 'font-size:12px;fill:var(--muted)', text: 'каждый узел — отдельный вызов модели или инструмента' }));
    const log = A.clear(A.$('#ag-log'));
    LOG.slice(Math.max(0, k - 3), k + 1).forEach(([, w, t], i, arr) => log.append(A.el('div', { class: 'msg' + (i === arr.length - 1 ? ' now' : ''), style: '--c:var(--ext)' }, A.el('div', { class: 'who', text: w }), A.el('pre', { text: t }))));
  };
  let acc = 0;
  const loop = A.loop(svg, dt => { acc += dt; if (acc > 2) { acc = 0; k = (k + 1) % LOG.length; draw(); } }, { decorative: true });
  const btn = A.$('#ag-play');
  btn.textContent = loop.running ? '⏸ Пауза' : '▶ Пуск';
  btn.addEventListener('click', () => { btn.textContent = loop.toggle() ? '⏸ Пауза' : '▶ Пуск'; });
  draw();
});
