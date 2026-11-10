/* Дообучение и выравнивание: выбор способа, маска потерь SFT, память LoRA/QLoRA, этапы RLHF,
   потеря DPO, преимущества GRPO, мягкие цели дистилляции. Формулы — по первоисточникам, указанным в разделе. */

/* ================= Что выбрать ================= */
Atlas.mod('ftchoose', () => {
  const A = Atlas;
  const box = A.$('#ftc-opts'); if (!box) return;
  const S = (t, sec) => ({ t, sec });
  const OPTS = [
    { k: 'format', t: 'Модель отвечает не в том формате или не по инструкции',
      route: [S('Промпт с примерами', 'prompting'), S('Схема ответа и проверка', 'prompting'), S('SFT, если не помогло', 'finetune')],
      skip: ['Дообучение с первого шага'],
      why: 'Формат проще всего задать в самом запросе: показать два-три примера и потребовать JSON по схеме. Программа может проверять ответ и просить исправить его. Дообучать стоит, только если этого мало.' },
    { k: 'facts', t: 'Ей не хватает свежих или внутренних знаний компании',
      route: [S('RAG: поиск по документам', 'ext'), S('Ссылки на источники в ответе', 'ext')],
      skip: ['Дообучение на документах'],
      why: 'Знания, которые часто меняются, удобнее держать в базе документов и подкладывать в запрос. Обновить базу можно за минуты, а ответ легко проверить по ссылке. Дообучение плохо подходит для фактов, которые меняются каждый день.' },
    { k: 'style', t: 'Нужен особый стиль, терминология или новый навык',
      route: [S('Собрать примеры ответов', 'finetune'), S('SFT через LoRA или QLoRA', 'finetune'), S('Сравнить с исходной моделью', 'pipeline')],
      skip: [],
      why: 'Стиль и навыки хорошо передаются примерами. LoRA обучает маленькую добавку и экономит память, а QLoRA вдобавок хранит саму модель в 4 битах. Обязательно проверьте, не разучилась ли модель общим вещам.' },
    { k: 'prefs', t: 'Ответы верные, но люди предпочитают другие',
      route: [S('Собрать пары «лучше — хуже»', 'finetune'), S('DPO (или RLHF)', 'finetune')],
      skip: [],
      why: 'Когда правильного ответа нет, а есть «этот лучше того», учат на сравнениях. DPO делает это напрямую, без отдельной модели оценок. Классический RLHF сначала обучает модель оценок, а потом подкрепляет по ней.' },
    { k: 'reason', t: 'Задачи с проверяемым ответом: математика, код',
      route: [S('SFT на решениях', 'finetune'), S('Обучение с подкреплением по проверке ответа', 'finetune')],
      skip: [],
      why: 'Если ответ можно проверить программой (тестами или сверкой числа), награду не нужно спрашивать у людей. Так обучали DeepSeek-R1. Главный риск — слабая проверка, которую модель научится обходить.' },
    { k: 'domain', t: 'Много текстов своей области, модель путается в терминах',
      route: [S('Продолженное предобучение', 'training'), S('SFT на диалогах', 'finetune')],
      skip: [],
      why: 'Можно продолжить предобучение модели на текстах своей области, чтобы она привыкла к языку предметной области. Это дороже LoRA и может ухудшить общие навыки, поэтому проверяйте и область, и общие тесты.' },
    { k: 'small', t: 'Модель слишком большая и медленная',
      route: [S('Квантизация', 'quant'), S('Дистилляция в меньшую модель', 'finetune')],
      skip: [],
      why: 'Сначала попробуйте хранить веса в 8 или 4 битах: это почти бесплатно. Если нужна модель в разы меньше, обучите маленькую модель-ученика на ответах большой. Ученик наследует и ошибки учителя, поэтому проверяйте его отдельно.' }
  ];
  let cur = 'style';
  const btns = OPTS.map(o => {
    const b = A.el('button', { class: 'ft-opt', type: 'button', 'aria-pressed': 'false', text: o.t });
    b.addEventListener('click', () => { cur = o.k; render(); });
    box.append(b); return b;
  });
  const secName = id => { const a = A.$(`.rail a[href="#${id}"]`); return a ? a.querySelector('.n').textContent : ''; };
  const render = () => {
    const o = OPTS.find(x => x.k === cur);
    btns.forEach((b, i) => b.setAttribute('aria-pressed', String(OPTS[i].k === cur)));
    const r = A.clear(A.$('#ftc-route'));
    o.route.forEach((s, i) => {
      if (i) r.append(A.el('span', { class: 'ft-arrow', text: '→' }));
      r.append(A.el('a', { class: 'ft-step', href: '#' + s.sec, text: s.t + ' · ' + secName(s.sec) }));
    });
    o.skip.forEach(t => r.append(A.el('span', { class: 'ft-step skip', text: t })));
    A.$('#ftc-why').textContent = o.why;
  };
  render();
});

/* ================= SFT: на каких токенах считается потеря ================= */
Atlas.mod('sftmask', () => {
  const A = Atlas;
  const line = A.$('#sft-line'); if (!line) return;
  const only = A.$('#sft-only'), eos = A.$('#sft-eos');
  // шаблон чата Llama 3: специальные токены размечают роли
  const MSG = [
    ['sp', '<|begin_of_text|>'],
    ['sp', '<|start_header_id|>'], ['sys', 'system'], ['sp', '<|end_header_id|>'], ['sys', 'Ты'], ['sys', '▁помощник'], ['sys', '▁библиотеки.'], ['sp', '<|eot_id|>'],
    ['sp', '<|start_header_id|>'], ['usr', 'user'], ['sp', '<|end_header_id|>'], ['usr', 'Когда'], ['usr', '▁вы'], ['usr', '▁открыты?'], ['sp', '<|eot_id|>'],
    ['sp', '<|start_header_id|>'], ['ast', 'assistant'], ['sp', '<|end_header_id|>'], ['ast', 'С'], ['ast', '▁9'], ['ast', '▁до'], ['ast', '▁20,'], ['ast', '▁кроме'], ['ast', '▁понедельника.'], ['end', '<|eot_id|>']
  ];
  const render = () => {
    A.clear(line);
    const ans = MSG.findIndex(m => m[0] === 'ast' && m[1] === 'С');
    let n = 0, tot = 0;
    MSG.forEach(([k, t], i) => {
      if (k === 'end' && !eos.checked) return;
      // цель на позиции i — предсказать токен i (по всем предыдущим); первый токен не предсказывается
      const target = i > 0;
      const inLoss = target && (!only.checked || i >= ans);
      if (target) tot++;
      if (inLoss) n++;
      line.append(A.el('span', { class: (k === 'sp' || k === 'end' ? 'sp ' : '') + (inLoss ? 'loss' : ''), title: inLoss ? 'В потере: модель штрафуют, если она не угадала этот токен' : 'Вне потери', text: t.replace('▁', ' ') }));
    });
    A.$('#sft-count').textContent = `${n} из ${tot}`;
    A.$('#sft-note').textContent = !eos.checked
      ? 'Токен конца ответа выпал из примера. Модель не увидит, где ответ заканчивается, и после обучения может продолжать писать дальше: сочинять за пользователя следующий вопрос.'
      : only.checked
        ? 'Потеря считается только на ответе ассистента и токене конца. Модель учится отвечать, а не повторять вопросы пользователей и системную инструкцию.'
        : 'Потеря считается на всём тексте: модель учится заодно и «писать за пользователя». Иногда так делают, но для ассистента обычно оставляют в потере только ответы.';
  };
  only.addEventListener('change', render); eos.addEventListener('change', render);
  render();
});

/* ================= Память: полное дообучение, LoRA, QLoRA ================= */
Atlas.mod('ftmem', () => {
  const A = Atlas;
  const svg = A.$('#qm-svg'); if (!svg || !A.tf) return;
  const P = A.tf.PRESETS;
  const mSel = A.$('#qm-model'), rSel = A.$('#qm-r'), dSel = A.$('#qm-dev');
  ['l1b', 'l3b', 'l8', 'q14', 'l70'].forEach(k => mSel.append(A.el('option', { value: k, text: P[k].n })));
  mSel.value = 'l8';
  const NF4 = 4.127; // бит на параметр: 4 бита NF4 + 0,127 бита на константы при двойном квантовании (Dettmers и др., 2023)
  const loraParams = (c, r) => {
    const p = A.tf.params(c);
    const mlp = c.mlp === 'gelu' ? (c.D + c.ff) * 2 : 2 * (c.D + c.ff) + (c.ff + c.D);
    return c.L * r * ((c.D + p.q) + 2 * (c.D + p.kvd) + (p.q + c.D) + (p.E + p.S) * mlp);
  };
  const render = () => {
    const c = P[mSel.value], r = +rSel.value, cap = +dSel.value * A.GiB;
    const N = A.tf.params(c).total, lp = loraParams(c, r);
    const rows = [
      { t: 'Полное дообучение (AdamW)', seg: [['Веса BF16', N * 2, 'mem'], ['Градиенты', N * 2, 'train'], ['Состояние Adam и копия FP32', N * 12, 'hw']] },
      { t: 'LoRA, база в BF16', seg: [['Замороженная база', N * 2, 'mem'], ['Адаптеры с градиентами и Adam', lp * 16, 'hw']] },
      { t: 'QLoRA, база в 4 битах (NF4)', seg: [['Замороженная база', N * NF4 / 8, 'mem'], ['Адаптеры с градиентами и Adam', lp * 16, 'hw']] }
    ];
    const max = Math.max(cap * 1.08, ...rows.map(x => x.seg.reduce((s, q) => s + q[1], 0)));
    A.clear(svg);
    const X0 = 220, W = 660, rowH = 46;
    const sx = v => X0 + Math.sqrt(v / max) * W; // корень: чтобы разница в 30 раз помещалась на экране
    rows.forEach((row, i) => {
      const y = 14 + i * rowH; let acc = 0;
      svg.append(A.s('text', { x: 6, y: y + 19, style: 'font-size:13px;font-weight:600;fill:var(--ink)', text: row.t }));
      row.seg.forEach(([t, v, col]) => {
        const xa = sx(acc), xb = sx(acc + v);
        svg.append(A.s('rect', { x: xa, y, width: Math.max(1.5, xb - xa), height: 26, rx: 3, style: `fill:var(--${col});fill-opacity:.85` }, A.s('title', { text: t + ': ' + A.gb(v) })));
        acc += v;
      });
      const fit = acc <= cap;
      svg.append(A.s('text', { x: Math.min(sx(acc) + 6, 890), y: y + 18, 'text-anchor': sx(acc) > 800 ? 'end' : 'start', style: `font-size:12.5px;font-family:var(--font-mono);fill:var(--${fit ? 'good' : 'bad'});font-weight:600;paint-order:stroke;stroke:var(--surface);stroke-width:3px`, text: A.gb(acc) + (fit ? ' ✓' : ' ✗') }));
    });
    const xc = sx(cap);
    svg.append(A.s('line', { x1: xc, x2: xc, y1: 6, y2: 14 + rows.length * rowH - 12, style: 'stroke:var(--ink);stroke-width:2;stroke-dasharray:5 4' }),
      A.s('text', { x: xc, y: 14 + rows.length * rowH + 2, 'text-anchor': 'middle', style: 'font-size:12px;fill:var(--ink-2)', text: 'память видеокарты: ' + dSel.selectedOptions[0].text }));
    A.clear(A.$('#qm-stats')).append(
      A.el('div', { class: 'stat' }, A.el('span', { text: 'Параметров в модели' }), A.el('b', { text: A.big(N) })),
      A.el('div', { class: 'stat' }, A.el('span', { text: `Обучаемых в LoRA (r = ${r})` }), A.el('b', { text: A.big(lp) })),
      A.el('div', { class: 'stat' }, A.el('span', { text: 'Доля от модели' }), A.el('b', { text: A.fmt(lp / N * 100, 2) + '%' })));
  };
  [mSel, rSel, dSel].forEach(e => e.addEventListener('change', render));
  render();
});

/* ================= RLHF по шагам (InstructGPT) ================= */
Atlas.mod('rlhf', () => {
  const A = Atlas;
  const svg = A.$('#rl-svg'); if (!svg) return;
  const STEPS = [
    { t: '1. Образцы и SFT', c: 'train', d: 'Люди пишут образцовые ответы на запросы. На них модель дообучают обычным способом (SFT): угадывать следующий токен образцового ответа.' },
    { t: '2. Сравнения и модель оценок', c: 'srv', d: 'Модель отвечает на запрос несколько раз, люди ранжируют ответы от лучшего к худшему. На этих сравнениях обучают отдельную модель оценок (reward model): она выдаёт число — насколько ответ понравился бы людям. В InstructGPT модель оценок была на 6 млрд параметров.' },
    { t: '3. Подкрепление (PPO)', c: 'dec', d: 'Модель генерирует ответы, модель оценок их оценивает, а алгоритм PPO сдвигает веса в сторону высоко оценённых ответов. Штраф за отход от SFT-модели (KL) не даёт «обмануть» оценщика странными текстами. В InstructGPT к этому добавляли градиенты обычного предобучения, чтобы модель не разучилась старому.' }
  ];
  let cur = 0;
  const draw = () => {
    A.clear(svg);
    const xs = [20, 320, 620], w = 260;
    STEPS.forEach((s, i) => {
      const on = i === cur;
      const g = A.s('g', { tabindex: '0', role: 'button', 'aria-label': s.t, 'aria-pressed': String(on), style: 'cursor:pointer' });
      g.append(A.s('rect', { x: xs[i], y: 20, width: w, height: 86, rx: 12, style: `fill:${on ? `color-mix(in srgb, var(--${s.c}) 18%, var(--surface))` : 'var(--surface)'};stroke:var(--${s.c});stroke-width:${on ? 3 : 1.5}` }));
      g.append(A.s('text', { x: xs[i] + w / 2, y: 52, 'text-anchor': 'middle', style: 'font-size:15px;font-weight:700;fill:var(--ink)', text: s.t }));
      g.append(A.s('text', { x: xs[i] + w / 2, y: 78, 'text-anchor': 'middle', style: 'font-size:12.5px;fill:var(--muted)', text: ['учим на образцах', 'учим «судью»', 'учим по оценкам судьи'][i] }));
      const pick = () => { cur = i; draw(); };
      g.addEventListener('click', pick);
      g.addEventListener('keydown', e => { if (e.key === 'Enter' || e.key === ' ') { e.preventDefault(); pick(); } });
      svg.append(g);
      if (i < 2) svg.append(A.s('path', { d: `M${xs[i] + w + 4},63 H${xs[i + 1] - 6}`, style: 'stroke:var(--muted);stroke-width:2', 'marker-end': 'url(#ar-arrow)' }));
    });
    svg.append(A.s('path', { d: 'M750,108 C750,150 450,150 450,110', style: 'fill:none;stroke:var(--dec);stroke-width:1.6;stroke-dasharray:5 4', 'marker-end': 'url(#ar-arrow)' }),
      A.s('text', { x: 600, y: 150, 'text-anchor': 'middle', style: 'font-size:12px;fill:var(--muted)', text: 'ответы → оценка → поправка весов' }));
    A.$('#rl-info').innerHTML = `<p><b>${STEPS[cur].t}</b></p><p>${STEPS[cur].d}</p>`;
  };
  draw();
});

/* ================= DPO: потеря на паре ответов ================= */
Atlas.mod('dpo', () => {
  const A = Atlas;
  const cv = A.$('#dpo-chart'); if (!cv) return;
  const sig = z => 1 / (1 + Math.exp(-z));
  const beta = A.range('dpo-b', v => A.fix(v, 2), () => { st.redraw(); upd(); });
  const marg = A.range('dpo-m', v => (v > 0 ? '+' : '') + A.fix(v, 1), () => { st.redraw(); upd(); });
  const upd = () => {
    const z = beta() * marg(), L = -Math.log(sig(z));
    A.clear(A.$('#dpo-stats')).append(
      A.el('div', { class: 'stat' }, A.el('span', { text: 'Потеря DPO' }), A.el('b', { text: A.fix(L, 3) })),
      A.el('div', { class: 'stat' }, A.el('span', { text: 'σ(β·m): «согласие» с людьми' }), A.el('b', { text: A.fix(sig(z), 3) })),
      A.el('div', { class: 'stat' }, A.el('span', { text: 'Сила поправки β·(1 − σ)' }), A.el('b', { text: A.fix(beta() * (1 - sig(z)), 3) })));
    A.$('#dpo-note').textContent = marg() < 0
      ? 'Модель пока считает худший ответ относительно более вероятным, чем считала исходная. Потеря большая, и обучение сильно потянет её в сторону лучшего ответа.'
      : marg() < 2
        ? 'Лучший ответ стал чуть вероятнее худшего, чем у исходной модели. Потеря уменьшается, поправка ещё заметная.'
        : 'Модель уже уверенно предпочитает лучший ответ. Потеря близка к нулю, и эта пара почти перестаёт влиять на обучение.';
  };
  const st = A.canvas(cv, () => {
    const { ctx, w, h } = st; if (!w) return;
    ctx.clearRect(0, 0, w, h);
    const P = A.plot(ctx, { w, h, xmin: -10, xmax: 10, ymin: 0, ymax: 6, xticks: [-10, -5, 0, 5, 10], yticks: [0, 2, 4, 6], yfmt: String, pad: { l: 28, b: 22 } });
    const pts = []; for (let i = 0; i <= 200; i++) { const m = -10 + i / 10; pts.push([P.X(m), P.Y(Math.min(6, -Math.log(sig(beta() * m))))]); }
    A.path(ctx, pts, A.C.train, 2.4);
    const m = marg(), L = -Math.log(sig(beta() * m));
    A.dot(ctx, P.X(m), P.Y(Math.min(6, L)), 6, A.C.train, A.C.surface, 2);
    A.text(ctx, 'потеря', P.x0 + 4, P.y0 + 11, { size: 11, color: A.C.muted });
    A.text(ctx, 'перевес лучшего ответа m', P.x0 + P.w, P.y0 + P.h - 6, { size: 11, color: A.C.muted, align: 'right' });
  });
  upd();
});

/* ================= GRPO: преимущества внутри группы ответов ================= */
Atlas.mod('grpo', () => {
  const A = Atlas;
  const box = A.$('#grpo-box'); if (!box) return;
  const ANS = ['42', '41', '42', '48', '42', '7', '42', '40'];
  const ok = ANS.map(a => a === '42');
  const render = () => {
    const r = ok.map(Number), n = r.length, mean = r.reduce((s, x) => s + x, 0) / n;
    const sd = Math.sqrt(r.reduce((s, x) => s + (x - mean) ** 2, 0) / n);
    A.clear(box);
    ANS.forEach((a, i) => {
      const adv = sd > 0 ? (r[i] - mean) / sd : 0;
      const b = A.el('button', { type: 'button', 'aria-pressed': String(ok[i]) },
        A.el('span', { class: 'small muted', text: 'Ответ ' + (i + 1) + ': «' + a + '»' }),
        A.el('span', { text: ok[i] ? 'награда 1 (верно)' : 'награда 0' }),
        A.el('span', { class: 'adv', style: `color:var(--${adv > 0 ? 'good' : adv < 0 ? 'bad' : 'muted'})`, text: 'преимущество ' + (adv > 0 ? '+' : '') + A.fix(adv, 2) }));
      b.addEventListener('click', () => { ok[i] = !ok[i]; render(); });
      box.append(b);
    });
    A.$('#grpo-note').textContent = sd === 0
      ? 'Все ответы получили одинаковую награду: преимущества равны нулю, и эта группа ничему модель не учит. Полезный сигнал есть, только когда ответы различаются.'
      : `Средняя награда в группе ${A.fix(mean, 2)}. Верные ответы получают положительное преимущество и становятся вероятнее, неверные — отрицательное. Чем реже верный ответ в группе, тем сильнее он поощряется.`;
  };
  render();
});

/* ================= Дистилляция: температура мягких целей ================= */
Atlas.mod('distill', () => {
  const A = Atlas;
  const svg = A.$('#ds-svg'); if (!svg) return;
  const CL = [['кошка', 6], ['рысь', 4], ['собака', 2.5], ['лиса', 2], ['грузовик', -2]];
  const T = A.range('ds-t', v => A.fix(v, 1), () => draw());
  const draw = () => {
    const t = T(), ex = CL.map(([, z]) => Math.exp(z / t)), s = ex.reduce((a, b) => a + b, 0), p = ex.map(e => e / s);
    A.clear(svg);
    CL.forEach(([name], i) => {
      const y = 10 + i * 34;
      svg.append(A.s('text', { x: 100, y: y + 17, 'text-anchor': 'end', style: 'font-size:13px;fill:var(--ink)', text: name }));
      svg.append(A.s('rect', { x: 110, y: y + 3, width: 460, height: 20, rx: 4, style: 'fill:var(--sunken)' }));
      svg.append(A.s('rect', { x: 110, y: y + 3, width: Math.max(1, p[i] * 460), height: 20, rx: 4, style: 'fill:var(--srv)' }));
      svg.append(A.s('rect', { x: 110, y: y + 25, width: i === 0 ? 460 : 0.0001, height: 3, style: 'fill:var(--ink)' }));
      svg.append(A.s('text', { x: 580, y: y + 17, style: 'font-size:12.5px;font-family:var(--font-mono);fill:var(--ink-2)', text: A.fix(p[i] * 100, 2) + '%' }));
    });
    const H = -p.reduce((a, q) => a + (q > 0 ? q * Math.log2(q) : 0), 0);
    A.clear(A.$('#ds-stats')).append(
      A.el('div', { class: 'stat' }, A.el('span', { text: 'Рысь / грузовик' }), A.el('b', { text: 'в ' + A.big(Math.round(p[1] / p[4])) + ' раз' })),
      A.el('div', { class: 'stat' }, A.el('span', { text: 'Энтропия мягких целей' }), A.el('b', { text: A.fix(H, 2) + ' бит' })));
    A.$('#ds-note').textContent = t < 1.5
      ? 'При T = 1 почти вся вероятность у правильного класса: ученик узнаёт немногим больше, чем из жёсткой метки «кошка».'
      : 'Чем выше температура, тем заметнее «тёмные знания» учителя: рысь похожа на кошку гораздо больше, чем грузовик. Эту информацию ученик получает из мягких целей, а из одной правильной метки её не извлечь.';
  };
  draw();
});
