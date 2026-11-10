
(function () {
  'use strict';
  const GIB = 2 ** 30;
  const KV_FIELDS = ['layers', 'kv_heads', 'head_dim', 'context', 'batch', 'bytes_per_elem'];
  const KV_EXPRESSION = [2, 'layers', 'kv_heads', 'head_dim', 'context', 'batch', 'bytes_per_elem'].map(String).sort();
  const posInt = v => Number.isInteger(v) && v > 0;
  
  const kvExpression = payload => {
    if (!payload || !Array.isArray(payload.factors)) return 'fail';
    const f = payload.factors.map(x => (typeof x === 'string' && /^\d+$/.test(x)) ? parseInt(x, 10) : x);
    if (!f.every(x => (typeof x === 'string' && x) || Number.isInteger(x))) return 'fail';
    const a = f.map(String).sort();
    return a.length === KV_EXPRESSION.length && a.every((x, i) => x === KV_EXPRESSION[i]) ? 'pass' : 'fail';
  };
  
  const calcProduct = (factors, params) => factors.reduce((p, f) => p * (typeof f === 'string' ? params[f] : f), 1);
  const calcBudget = (p, kv) => { const total = p.weights_bytes + kv + p.other_bytes; return { total_bytes: total, fits: total <= p.budget_bytes, headroom_bytes: p.budget_bytes - total }; };
  
  const kvCacheBytes = (payload, params) => {
    if (!KV_FIELDS.every(k => posInt(params[k]))) return 'unknown';
    if (!payload || !posInt(payload.kv_bytes)) return 'fail';
    return payload.kv_bytes === KV_FIELDS.reduce((p, k) => p * params[k], 2) ? 'pass' : 'fail';
  };
  const budgetFit = (payload, params, kv) => {
    const ok = calcBudget(params, kv);
    return payload && Object.keys(ok).every(k => payload[k] === ok[k]) ? 'pass' : 'fail';
  };
  const ANSWERS = {
    ok: { factors: [2, 'layers', 'kv_heads', 'head_dim', 'context', 'batch', 'bytes_per_elem'] },
    qheads: { factors: [2, 'layers', 'query_heads', 'head_dim', 'context', 'batch', 'bytes_per_elem'] },
    no2: { factors: ['layers', 'kv_heads', 'head_dim', 'context', 'batch', 'bytes_per_elem'] },
    number: { kv_bytes: 536870912 }
  };
  const MAX_RETRIES = 2;

  
  const simulate = (params, s1, checker, fixOnRetry) => {
    const st = { S1: 'ready', C1: 'blocked', S2: 'blocked', I1: 'blocked', V: 'blocked' };
    const steps = [];
    const push = (ev, msg, extra) => steps.push(Object.assign({ st: Object.assign({}, st), ev, msg }, extra || {}));
    push('submitted', 'Запрос принят: 4 задачи, S1 готова, остальные ждут своих зависимостей.');
    let accepted = null;
    for (let a = 1; a <= 1 + MAX_RETRIES; a++) {
      const ans = (a > 1 && fixOnRetry) ? ANSWERS.ok : ANSWERS[s1];
      st.S1 = 'leased';
      push('leased', `S1, попытка ${a}: аренда у модели на MacBook${a > 1 ? ' (повтор с выборкой, температура 0,6)' : ''}.`);
      const verdict = kvExpression(ans);
      if (verdict === 'pass') { st.S1 = 'accepted'; accepted = ans; push('accepted', `S1 принята программой: множители ${ans.factors.join(' × ')}.`); break; }
      const why = ans.factors ? (ans.factors.includes('query_heads') ? 'вместо KV-голов взяты query-головы' : 'не хватает множителя 2 — ключей и значений') : 'вместо формулы пришло число, а считать должна программа';
      st.S1 = a <= MAX_RETRIES ? 'rejected' : 'failed';
      push(st.S1, `S1 отклонена политикой kv_expression: ${why}.` + (a <= MAX_RETRIES ? ' Будет новая попытка.' : ' Повторы исчерпаны.'));
    }
    const kv = calcProduct(ANSWERS.ok.factors, params);
    if (!accepted) {
      st.C1 = st.S2 = st.I1 = st.V = 'unknown';
      push('unknown', 'C1, S2 и I1 не запускались: их зависимость не принята (dependency_not_accepted).');
      const wrong = ANSWERS[s1].factors ? calcProduct(ANSWERS[s1].factors, params) : null;
      return { steps, status: 'insufficient_evidence', kv, wrong };
    }
    st.C1 = 'leased'; push('leased', 'C1: калькулятор перемножает принятые множители по входу P1.');
    st.C1 = kvCacheBytes({ kv_bytes: kv }, params) === 'pass' ? 'accepted' : 'failed';
    push(st.C1, `C1 принята: KV-кэш = ${kv.toLocaleString('ru-RU')} байт.`);
    st.S2 = 'leased'; push('leased', 'S2: калькулятор складывает веса, KV-кэш и прочее и сравнивает с бюджетом.');
    const b = calcBudget(params, kv);
    st.S2 = budgetFit(b, params, kv) === 'pass' ? 'accepted' : 'failed';
    push(st.S2, `S2 принята: всего ${b.total_bytes.toLocaleString('ru-RU')} байт, ${b.fits ? 'укладывается' : 'не укладывается'}, запас ${b.headroom_bytes.toLocaleString('ru-RU')} байт.`);
    st.I1 = 'leased'; push('leased', 'I1: модель на MacBook пишет вывод для человека, числа берёт только из C1 и S2.');
    st.I1 = 'checking'; st.V = 'leased';
    if (checker === 'other') {
      push('checking', 'Проверка I1 у модели с другим отпечатком на ПК с RTX 3060.');
      st.V = 'accepted'; st.I1 = 'accepted';
      push('accepted', 'Проверяющий вернул pass — I1 принята.');
    } else if (checker === 'same') {
      st.V = 'unknown'; st.I1 = 'unknown';
      push('unknown', 'Независимого проверяющего нет: модель с тем же отпечатком не может проверять сама себя (no_independent_checker).');
    } else {
      push('checking', 'Проверка I1 на ПК с RTX 3060.');
      st.V = 'unknown'; st.I1 = 'unknown';
      push('unknown', 'Проверяющий не ответил на все попытки (как HTTP 400 в прогоне 2) — I1 получает unknown: check_unavailable.');
    }
    const status = st.I1 === 'accepted' ? 'completed' : 'partial';
    push('finished', status === 'completed' ? 'Запрос завершён: все задачи приняты.' : 'Запрос завершён частично: приняты S1, C1 и S2, вывод I1 не проверен.');
    return { steps, status, kv, b };
  };
  window.COGNET = { kvExpression, calcProduct, calcBudget, kvCacheBytes, budgetFit, simulate, ANSWERS };

  if (!window.Atlas) return;
  Atlas.mod('cognet', () => {
    const A = Atlas, D = window.BFX;
    const host = A.$('#cg-svg'), out = A.$('#cg-out'), log = A.$('#cg-log'), inBox = A.$('#cg-inputs');
    if (!host || !D || !D.COG) return;
    
    const FIELDS = [['layers', 'слоёв', 1, 160, 1], ['kv_heads', 'KV-голов', 1, 128, 1], ['query_heads', 'query-голов', 1, 256, 1], ['head_dim', 'размер головы', 16, 512, 16],
      ['context', 'контекст, токенов', 256, 262144, 256], ['batch', 'batch', 1, 16, 1], ['bytes_per_elem', 'байт на элемент', 1, 4, 1],
      ['weights_gib', 'веса, ГиБ', 0.5, 200, 0.5], ['other_gib', 'прочее, ГиБ', 0.5, 32, 0.5], ['budget_gib', 'бюджет памяти, ГиБ', 1, 256, 0.5]];
    const inputs = {};
    FIELDS.forEach(([k, label, min, max, step]) => {
      const id = 'cg-' + k;
      const inp = A.el('input', { type: 'number', id, min, max, step, value: D.COG.input[k] });
      inp.addEventListener('change', () => reset());
      inBox.append(A.el('div', { class: 'ctrl cg-in' }, A.el('label', { for: id, text: label }), inp));
      inputs[k] = inp;
    });
    const params = () => {
      const v = k => { const f = FIELDS.find(x => x[0] === k); const n = parseFloat(inputs[k].value); return A.clamp(Number.isFinite(n) ? n : D.COG.input[k], f[2], f[3]); };
      const p = {};
      ['layers', 'kv_heads', 'query_heads', 'head_dim', 'context', 'batch', 'bytes_per_elem'].forEach(k => { p[k] = Math.round(v(k)); });
      p.weights_bytes = Math.round(v('weights_gib') * GIB); p.other_bytes = Math.round(v('other_gib') * GIB); p.budget_bytes = Math.round(v('budget_gib') * GIB);
      return p;
    };

    
    const W = 980, H = 190;
    const NODES = [['P1', 'вход', 'числа модели', 20], ['S1', 'kv_expression', 'LLM · формула', 175], ['C1', 'calc_product', 'программа', 330],
      ['S2', 'calc_budget', 'программа', 485], ['I1', 'compose', 'LLM · вывод', 640], ['V', 'проверка I1', 'другая модель', 815]];
    const svg = A.s('svg', { viewBox: `0 0 ${W} ${H}`, class: 'cg', role: 'img', 'aria-label': 'Граф задач шаблона kv_fit' });
    const defs = A.s('defs');
    defs.append(A.s('marker', { id: 'cg-arrow', viewBox: '0 0 10 10', refX: '9', refY: '5', markerWidth: '7', markerHeight: '7', orient: 'auto' },
      A.s('path', { d: 'M0,0 L10,5 L0,10 z', style: 'fill: var(--rule-strong)' })));
    svg.append(defs);
    NODES.slice(0, -1).forEach(([, , , x], i) => {
      const x2 = NODES[i + 1][3];
      svg.append(A.s('path', { d: `M${x + 140},90 H${x2 - 4}`, class: 'cg-edge', 'marker-end': 'url(#cg-arrow)' }));
    });
    const boxes = {};
    NODES.forEach(([id, op, who, x]) => {
      const g = A.s('g', { class: 'cg-n' + (id === 'P1' ? ' st-accepted' : '') });
      g.append(A.s('rect', { x, y: 40, width: 140, height: 100, rx: 12 }));
      g.append(A.s('text', { x: x + 12, y: 64, class: 'cg-id', text: id }));
      g.append(A.s('text', { x: x + 12, y: 84, class: 'cg-op', text: op }));
      g.append(A.s('text', { x: x + 12, y: 102, class: 'cg-who', text: who }));
      const st = A.s('text', { x: x + 12, y: 126, class: 'cg-st', text: id === 'P1' ? 'дано' : '' });
      g.append(st);
      svg.append(g);
      boxes[id] = { g, st };
    });
    host.append(svg);
    const ST = { ready: 'готова', blocked: 'ждёт', leased: 'в работе', rejected: 'отклонена', failed: 'провалена', accepted: 'принята', unknown: 'unknown', checking: 'на проверке' };

    let sim = null, i = -1, timer = 0;
    const reset = () => { clearInterval(timer); timer = 0; sim = simulate(params(), A.$('#cg-s1').value, A.$('#cg-chk').value, A.$('#cg-retry').checked); i = -1; A.clear(log); paint(); };
    const paint = () => {
      const s = i >= 0 ? sim.steps[i] : null;
      ['S1', 'C1', 'S2', 'I1', 'V'].forEach(id => {
        const v = s ? s.st[id] : (id === 'S1' ? 'ready' : 'blocked');
        boxes[id].g.setAttribute('class', 'cg-n st-' + v);
        boxes[id].st.textContent = ST[v] || v;
      });
      A.clear(out);
      if (!s) { out.append(A.el('p', { class: 'muted', text: 'Нажмите «Запустить» или «Шаг →».' })); return; }
      out.append(A.el('p', null, A.el('b', { text: `Шаг ${i + 1} из ${sim.steps.length}. ` }), s.msg));
      if (i === sim.steps.length - 1) {
        const tone = sim.status === 'completed' ? 'good' : 'warn';
        const fin = A.el('div', { class: 'cg-fin' }, A.el('p', null, 'Итог запроса: ', A.el('span', { class: 'pill ' + tone, text: sim.status })));
        const gib = x => A.fix(x / GIB, 2) + ' ГиБ';
        if (sim.b) fin.append(A.el('p', { class: 'small' }, 'Пример вывода I1, собранный из принятых чисел: «Модель ', sim.b.fits ? 'укладывается' : 'не укладывается',
          ` в бюджет памяти: всего ${gib(sim.b.total_bytes)} при бюджете ${gib(params().budget_bytes)}, ${sim.b.fits ? 'запас' : 'не хватает'} ${gib(Math.abs(sim.b.headroom_bytes))}. Это расчёт по упрощённой модели памяти, реальный запуск на GPU не проверялся».`));
        else fin.append(A.el('p', { class: 'small' }, `Пользователь не получит неверного числа. Верный KV-кэш здесь — ${gib(sim.kv)}`,
          sim.wrong ? `, а по отклонённой формуле вышло бы ${gib(sim.wrong)}.` : '.'));
        out.append(fin);
      }
    };
    const step = () => {
      if (!sim) reset();
      if (i >= sim.steps.length - 1) { clearInterval(timer); timer = 0; return false; }
      i++;
      log.append(A.el('li', null, A.el('code', { text: sim.steps[i].ev }), ' ', sim.steps[i].msg));
      paint();
      return true;
    };
    A.$('#cg-step').addEventListener('click', () => { clearInterval(timer); timer = 0; step(); });
    A.$('#cg-run').addEventListener('click', () => {
      reset();
      if (A.reduced) { while (step()); return; }
      timer = setInterval(() => { if (!step()) { clearInterval(timer); timer = 0; } }, 750);
    });
    ['cg-s1', 'cg-chk', 'cg-retry'].forEach(id => A.$('#' + id).addEventListener('change', reset));

    
    const tb = A.$('#cg-runs');
    D.COG.runs.forEach(([n, what, res, txt]) => tb.append(A.el('tr', null, A.el('td', { class: 'num', text: n }), A.el('td', { text: what }),
      A.el('td', null, res === '—' ? '—' : A.el('span', { class: 'pill ' + (res === 'completed' ? 'good' : 'warn'), text: res })), A.el('td', { text: txt }))));
    reset();
  });
})();
