/* Stations 01–03: task sorter, calibration simulator, state builder. All numbers here are synthetic or user-typed, never Jev answers. */
(function (root) {
  'use strict';
  const B = {};

  /* ---------- Station 01: which tool fits the task ---------- */
  B.TASKS = Object.freeze([
    { id: 'route', text: 'К какой команде направить обращение: биллинг, техподдержка или учётные записи?', best: 'system-one', primitive: 'Choice', why: 'Ответ — один вариант из заранее известного списка, и нужна вероятность выбора. Это Choice.' },
    { id: 'refund', text: 'Просит ли клиент вернуть деньги?', best: 'system-one', primitive: 'Noul', why: 'Вопрос «да или нет» с вероятностью — это Noul.' },
    { id: 'anger', text: 'Насколько клиент раздражён по шкале 0–2?', best: 'system-one', primitive: 'Score', why: 'Ответ — место на упорядоченной шкале уровней. Это Score.' },
    { id: 'reply', text: 'Написать клиенту вежливый ответ.', best: 'llm', why: 'System One не пишет ответы: она возвращает типизированное решение. Текст — работа LLM.' },
    { id: 'code', text: 'Написать функцию на Python по описанию.', best: 'llm', why: 'Писать код — работа LLM; System One не создаёт ни текст, ни код.' },
    { id: 'explain', text: 'Объяснить по шагам, почему обращение отнесено к биллингу.', best: 'llm', why: 'System One не объясняет, как пришла к решению; объяснение можно попросить у LLM.' },
    { id: 'sum', text: 'Сложить суммы сорока строк заказа.', best: 'code', why: 'Арифметика и счёт — слабое место Jev (станция 13), а обычная программа сложит числа точно.' }
  ]);
  B.judgeTask = (taskId, answer) => {
    const task = B.TASKS.find(t => t.id === taskId);
    if (!task) throw new RangeError('unknown task: ' + taskId);
    return { correct: task.best === answer, best: task.best, primitive: task.primitive || null, why: task.why };
  };

  /* ---------- Station 03: state builder and budgets ---------- */
  const LIMITS = Object.freeze({ request: 64000, stateAndQuestion: 32000 });
  B.LIMITS = LIMITS;

  // fields: { message, policy, orderId }. Empty optional fields are omitted.
  B.buildState = (format, fields) => {
    const message = String(fields && fields.message || '').trim();
    const policy = String(fields && fields.policy || '').trim();
    const orderId = String(fields && fields.orderId || '').trim();
    if (format === 'string') return message;
    if (format === 'object') {
      const state = { message };
      if (orderId) state.order_id = orderId;
      if (policy) state.policy = policy;
      return state;
    }
    if (format === 'array') {
      const items = message.split(/\r?\n/).map(s => s.trim()).filter(Boolean);
      if (orderId) items.push('Order ' + orderId);
      if (policy) items.push(policy);
      return items;
    }
    throw new RangeError('format must be string, object or array');
  };

  // questionTokens: array of per-question token estimates. Limits per docs.typesafe.ai/models.
  B.budget = (stateTokens, questionTokens, extraTokens = 0) => {
    const nums = [stateTokens, extraTokens, ...questionTokens];
    if (!Array.isArray(questionTokens) || nums.some(n => !Number.isFinite(n) || n < 0)) throw new RangeError('token counts must be non-negative numbers');
    const state = stateTokens + extraTokens;
    const request = state + questionTokens.reduce((a, b) => a + b, 0);
    const stateAndLongest = state + Math.max(0, ...questionTokens);
    return {
      request, stateAndLongest,
      requestShare: request / LIMITS.request,
      stateAndLongestShare: stateAndLongest / LIMITS.stateAndQuestion,
      overRequest: request > LIMITS.request,
      overStateAndLongest: stateAndLongest > LIMITS.stateAndQuestion
    };
  };

  // Heuristic hints only: they look for wording that belongs in a question, not in the state.
  const QUESTION_START = /^(is|are|does|do|did|should|can|could|will|classify|decide|determine|rate|is this|what|which|who|how|является ли|нужно ли|следует ли|определи|оцени|классифицируй|какой|какая|какое|кто|что|как)(?=[\s,:?]|$)/i;
  B.stateHints = state => {
    const text = typeof state === 'string' ? state : JSON.stringify(state == null ? '' : state);
    const parts = (typeof state === 'string' ? [state] : collectStrings(state)).flatMap(s => s.split(/\r?\n/)).map(s => s.trim()).filter(Boolean);
    const hints = [];
    if (parts.some(s => s.endsWith('?') || QUESTION_START.test(s))) hints.push('Похоже, в state попала формулировка вопроса или команды. Вопросы выносите в questions, а в state оставляйте материал для суждения.');
    if (/[Ѐ-ӿ぀-ヿ一-鿿가-힯]/.test(text)) hints.push('Основной язык обучения Jev — английский; другие языки принимаются, но с меньшей точностью (docs.typesafe.ai/models#language-support).');
    if (!parts.length) hints.push('State пуст: модели нечего оценивать.');
    return hints;
  };
  function collectStrings(value) {
    if (typeof value === 'string') return [value];
    if (Array.isArray(value)) return value.flatMap(collectStrings);
    if (value && typeof value === 'object') return Object.values(value).flatMap(collectStrings);
    return [];
  }

  if (typeof module !== 'undefined' && module.exports) module.exports = B;
  root.TSBasics = B;

  if (typeof document === 'undefined' || !root.Atlas || !root.TSMath) return;
  const A = root.Atlas, M = root.TSMath, $ = A.$;
  const fmt = n => A.fmt(n, 3);
  const pct = n => A.fmt(n * 100, 1) + ' %';
  const SVG = 'http://www.w3.org/2000/svg';
  const svgEl = (name, attrs, text) => {
    const el = document.createElementNS(SVG, name);
    Object.entries(attrs || {}).forEach(([k, v]) => el.setAttribute(k, v));
    if (text !== undefined) el.textContent = text;
    return el;
  };

  /* Station 01 */
  const taskHost = $('#ts-sort-task');
  if (taskHost) {
    const out = $('#ts-sort-result'), text = $('#ts-sort-text');
    let current = 0;
    const show = () => { text.textContent = B.TASKS[current].text; out.textContent = ''; A.$$('#ts-sort-buttons button').forEach(b => b.removeAttribute('aria-pressed')); };
    const names = { 'system-one': 'System One', llm: 'LLM', code: 'обычный код' };
    A.$$('#ts-sort-buttons button').forEach(btn => btn.addEventListener('click', () => {
      const r = B.judgeTask(B.TASKS[current].id, btn.dataset.answer);
      A.$$('#ts-sort-buttons button').forEach(b => b.removeAttribute('aria-pressed'));
      btn.setAttribute('aria-pressed', 'true');
      out.textContent = `${r.correct ? 'Верно' : 'Не совсем'}: лучше подходит ${names[r.best]}${r.primitive ? ' (' + r.primitive + ')' : ''}. ${r.why}`;
    }));
    $('#ts-sort-next').addEventListener('click', () => { current = (current + 1) % B.TASKS.length; show(); });
    show();
  }

  /* Station 02: reliability diagram on synthetic data */
  const over = $('#ts-cal-over');
  if (over) {
    const binsSel = $('#ts-cal-bins'), host = $('#ts-cal-chart'), result = $('#ts-cal-result');
    const COUNT = 2000;
    const draw = () => {
      const k = Number(over.value), binCount = Number(binsSel.value);
      $('#ts-cal-over-out').textContent = fmt(k);
      const { p, o } = M.simulateBinary(COUNT, k);
      const bins = M.reliabilityBins(p, o, binCount);
      const W = 360, H = 320, L = 42, T = 14, S = 280;
      const x = v => L + v * S, y = v => T + (1 - v) * S;
      const svg = svgEl('svg', { viewBox: `0 0 ${W} ${H}`, role: 'img', 'aria-label': 'Диаграмма надёжности: заявленная уверенность и фактическая доля верных ответов по корзинам' });
      svg.append(svgEl('rect', { x: L, y: T, width: S, height: S, fill: 'var(--surface)', stroke: 'var(--rule-strong)' }));
      [0, 0.25, 0.5, 0.75, 1].forEach(t => {
        svg.append(svgEl('text', { x: x(t), y: T + S + 16, 'text-anchor': 'middle', 'font-size': 10, fill: 'var(--muted)' }, fmt(t)));
        svg.append(svgEl('text', { x: L - 6, y: y(t) + 3, 'text-anchor': 'end', 'font-size': 10, fill: 'var(--muted)' }, fmt(t)));
      });
      svg.append(svgEl('text', { x: L + S / 2, y: H - 6, 'text-anchor': 'middle', 'font-size': 11, fill: 'var(--ink-2)' }, 'заявленная вероятность'));
      svg.append(svgEl('text', { x: 11, y: T + S / 2, 'text-anchor': 'middle', 'font-size': 11, fill: 'var(--ink-2)', transform: `rotate(-90 11 ${T + S / 2})` }, 'доля верных'));
      svg.append(svgEl('line', { x1: x(0), y1: y(0), x2: x(1), y2: y(1), stroke: 'var(--muted)', 'stroke-dasharray': '5 4' }));
      bins.filter(b => b.count).forEach(b => {
        const w = (b.to - b.from) * S * 0.8, cx = x((b.from + b.to) / 2);
        svg.append(svgEl('rect', { x: cx - w / 2, y: y(b.accuracy), width: w, height: Math.max(0, y(0) - y(b.accuracy)), fill: 'var(--inf)', opacity: 0.55 }));
        svg.append(svgEl('circle', { cx: x(b.meanConfidence), cy: y(b.accuracy), r: 3 + Math.min(6, Math.sqrt(b.count) / 6), fill: 'var(--inf)', stroke: 'var(--surface)' }));
      });
      host.replaceChildren(svg);
      const accuracy = o.reduce((a, b) => a + b, 0) / COUNT, meanConf = p.reduce((a, b) => a + b, 0) / COUNT;
      result.textContent = `Синтетические данные, ${A.int(COUNT)} предсказаний. Средняя заявленная вероятность: ${fmt(meanConf)}, доля верных: ${fmt(accuracy)}. Brier = ${fmt(M.brier(p, o))}, ECE = ${fmt(M.ece(p, o, binCount))}.`;
    };
    [over, binsSel].forEach(el => el.addEventListener('input', draw));
    draw();

    /* mode dropping */
    const gamma = $('#ts-mode-gamma'), modeHost = $('#ts-mode-chart'), modeOut = $('#ts-mode-result');
    const base = [0.34, 0.26, 0.2, 0.12, 0.08];
    const drawMode = () => {
      const g = Number(gamma.value); $('#ts-mode-gamma-out').textContent = fmt(g);
      const sharp = M.sharpen(base, g);
      modeHost.replaceChildren();
      [['Исходное', base], ['После сужения', sharp]].forEach(([name, dist]) => {
        const row = document.createElement('div'); row.className = 'ts-probabilities';
        const title = document.createElement('strong'); title.textContent = name; row.append(title);
        dist.forEach((v, i) => {
          const line = document.createElement('div'); line.className = 'ts-probability';
          const label = document.createElement('span'); label.textContent = `вариант ${i + 1}`;
          const meter = document.createElement('meter'); meter.min = 0; meter.max = 1; meter.value = v; meter.setAttribute('aria-label', `${name}, вариант ${i + 1}: ${pct(v)}`);
          const val = document.createElement('span'); val.textContent = pct(v);
          line.append(label, meter, val); row.append(line);
        });
        modeHost.append(row);
      });
      modeOut.textContent = `Энтропия: ${fmt(M.entropyBits(base))} → ${fmt(M.entropyBits(sharp))} бит. Главный вариант: ${pct(base[0])} → ${pct(sharp[0])}. Это учебная иллюстрация сужения распределения, а не измерение какой-либо модели.`;
    };
    gamma.addEventListener('input', drawMode);
    drawMode();
  }

  /* Station 03: state builder */
  const stateFormat = $('#ts-state-format');
  if (stateFormat) {
    const V = root.TypeSafeValidate;
    const ids = ['message', 'policy', 'order', 'question', 'extra'];
    const el = Object.fromEntries(ids.map(id => [id, $('#ts-state-' + id)]));
    const render = () => {
      const state = B.buildState(stateFormat.value, { message: el.message.value, policy: el.policy.value, orderId: el.order.value });
      const questions = { q: { type: 'noul', instructions: el.question.value.trim() } };
      $('#ts-state-extra-out').textContent = A.int(Number(el.extra.value));
      $('#ts-state-json').textContent = JSON.stringify({ state, questions }, null, 2);
      const est = t => V ? V.estimateTokens(t) : Math.ceil(String(typeof t === 'string' ? t : JSON.stringify(t)).length / 4);
      const b = B.budget(est(state), [est(questions.q.instructions)], Number(el.extra.value));
      $('#ts-state-request').value = Math.min(1, b.requestShare);
      $('#ts-state-request').setAttribute('aria-valuetext', `${A.int(b.request)} из ${A.int(LIMITS.request)} токенов`);
      $('#ts-state-longest').value = Math.min(1, b.stateAndLongestShare);
      $('#ts-state-longest').setAttribute('aria-valuetext', `${A.int(b.stateAndLongest)} из ${A.int(LIMITS.stateAndQuestion)} токенов`);
      const lines = [`Запрос: ≈${A.int(b.request)} из ${A.int(LIMITS.request)} токенов (${pct(b.requestShare)}). State + самый длинный вопрос: ≈${A.int(b.stateAndLongest)} из ${A.int(LIMITS.stateAndQuestion)} (${pct(b.stateAndLongestShare)}).`];
      if (b.overRequest || b.overStateAndLongest) lines.push('Предел превышен: запрос не поместится в контекст Jev. Сократите state или включите длинный контекст (станция 16).');
      const hints = B.stateHints(state);
      const box = $('#ts-state-hints'); box.replaceChildren();
      [...lines, ...hints].forEach(t => { const li = document.createElement('li'); li.textContent = t; box.append(li); });
    };
    [stateFormat, ...Object.values(el)].forEach(x => x.addEventListener('input', render));
    render();
  }
})(typeof globalThis !== 'undefined' ? globalThis : this);
