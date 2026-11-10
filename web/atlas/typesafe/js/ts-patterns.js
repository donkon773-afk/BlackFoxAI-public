/* Атлас TypeSafe — станции 09–12 (паттерны): логика маршрутизации и интерактив.
   Логика — чистые функции без DOM (экспорт для Node-тестов, tests/patterns.test.js).
   Правила и пороги повторяют код со страниц patterns/* на docs.typesafe.ai (снимок 31.10.2026; числа и пороги на страницах паттернов с 30.09 не менялись);
   значения ответов в интерактивах задаёт читатель — это не ответы модели. */
(function (root) {
  'use strict';

  /* ---------- логика ---------- */
  const P = {};

  /* Пороги из документации (patterns/confidence-routing, patterns/intent-routing, patterns/fan-out). */
  P.BANK = { floor: 0.6, high: 0.85 };
  P.INTENT = { conf: 0.5, complexity: 1 };
  P.TRIAGE = { sev: 1.5, repro: 0.6, refund: 0.7, frustration: 1.5 };
  P.PRICE_PER_MTOK = 0.042; // $ за 1 млн входных токенов (docs.typesafe.ai/models: $42 за 1 млрд)

  /* Станция 09. Стоимость: один вызов шлёт state один раз, серия — по разу на каждый вопрос.
     Выходные токены бесплатны, считаем только входные. */
  P.fanoutCost = ({ stateTokens, questionTokens, pricePerMTok = P.PRICE_PER_MTOK }) => {
    const qs = questionTokens || [];
    const sumQ = qs.reduce((a, b) => a + b, 0);
    const one = stateTokens + sumQ;
    const series = qs.reduce((a, q) => a + stateTokens + q, 0);
    const usd = t => t * pricePerMTok / 1e6;
    return { oneTokens: one, seriesTokens: series, oneUsd: usd(one), seriesUsd: usd(series), ratio: one > 0 ? series / one : NaN };
  };
  /* Время: fan-out — один вызов (вопросы внутри идут параллельно по документации);
     серия по очереди — сумма задержек; серия параллельно — задержка самого медленного (равна latency). */
  P.fanoutTime = ({ latencyMs, calls, sequential = true }) => (sequential ? latencyMs * calls : latencyMs);

  /* Станция 09. Разбор тикета — код из patterns/fan-out. Возвращает действия и какие вопросы понадобились. */
  P.routeTriage = (a, t = P.TRIAGE) => {
    const actions = [], used = ['category', 'frustration'];
    if (a.category === 'bug_report') {
      used.push('bug_severity', 'has_reproducible_steps');
      actions.push(a.bug_severity > t.sev && a.has_reproducible_steps > t.repro ? 'escalate_to_engineering' : 'add_to_bug_backlog');
    } else if (a.category === 'billing') {
      used.push('refund_requested');
      actions.push(a.refund_requested > t.refund ? 'route_to_billing_with_flag' : 'route_to_billing');
    } else if (a.category === 'feature_request') {
      actions.push('log_feature_request');
    } // account: в коде документации ветки нет — только проверка раздражения ниже
    if (a.frustration > t.frustration) actions.push('flag_for_priority_response');
    return { actions, used };
  };

  /* Станция 10. Голосовой банкинг — код из patterns/confidence-routing. */
  P.routeBanking = (choice, confidence, th = P.BANK) => {
    if (confidence < th.floor) return 'route_to_support_agent';
    if (choice === 'check_balance') return 'show_balance';
    if (choice === 'approve_transfer') return confidence > th.high ? 'approve_transfer' : 'ask_user_to_confirm';
    return 'route_to_support_agent';
  };

  /* Станция 11. Составная оценка: уровни 0…levels−1 → 0–1 (документация делит на 4 при 5 уровнях),
     затем веса из кода. Веса должны давать 1, иначе итог нельзя читать как долю максимума. */
  P.normalize = (score, levels) => score / (levels - 1);
  P.weightsSum = w => Object.values(w).reduce((a, b) => a + b, 0);
  P.compositeScore = (scores, weights, levels = 5) =>
    Object.keys(weights).reduce((s, k) => s + weights[k] * P.normalize(scores[k], levels), 0);
  P.ROLES = {
    ic: { label: 'Старший инженер', w: { python_depth: 0.40, team_leadership: 0.10, system_design: 0.40, generalist: 0.10 } },
    em: { label: 'Руководитель команды', w: { python_depth: 0.15, team_leadership: 0.40, system_design: 0.20, generalist: 0.25 } }
  };
  P.rank = (candidates, weights, levels = 5) =>
    candidates.map(c => ({ name: c.name, total: P.compositeScore(c.scores, weights, levels) })).sort((x, y) => y.total - x.total);

  /* Станция 12. Маршрутизация по намерению — код из patterns/intent-routing. */
  P.routeIntent = (intent, complexity, th = P.INTENT) => {
    if (intent.confidence < th.conf) return 'human_agent';
    switch (intent.choice) {
      case 'order_status': return 'order_lookup_code';
      case 'product_question': return 'product_specialist_llm';
      case 'return_exchange': return 'returns_specialist_llm';
      case 'complaint':
        return complexity.score > th.complexity || complexity.confidence < th.conf ? 'human_agent' : 'complaint_resolution_llm';
      default: return 'human_agent'; // в документации веток «иначе» нет; безопасный выход — человек
    }
  };

  /* Станция 19. Триаж быстрого режима Sky в хабе BlackFox — повтор таблицы decide() из sky_triage.py (сверено 31.10.2026).
     Вопросы: needs_fresh_facts и needs_deep_reasoning (Noul), work_kind (Choice: solve / research / recall / review).
     Решает код, а не модель; модель закреплена jev-1.14.0. */
  P.SKY = { yes: 0.7, no: 0.3, model: 'jev-1.14.0', kinds: ['solve', 'research', 'recall', 'review'] };
  P.routeSkyTriage = ({ fresh, deep, kind }, th = P.SKY) => {
    if (![fresh, deep].every(x => Number.isFinite(x) && x >= 0 && x <= 1) || th.kinds.indexOf(kind) < 0) throw new RangeError('fresh and deep in [0, 1], kind from work_kind');
    let to, why;
    if (kind === 'recall') { to = 'sky'; why = 'recall'; }
    else if (fresh <= th.no && deep <= th.no) { to = 'local'; why = 'both_no'; }
    else if (fresh >= th.yes || deep >= th.yes) { to = 'sky'; why = fresh >= th.yes && deep >= th.yes ? 'fresh_and_deep' : fresh >= th.yes ? 'fresh' : 'deep'; }
    else { to = 'sky'; why = 'undecided'; }
    return { to, why, kind: to === 'sky' ? kind : 'solve' };
  };

  if (typeof module !== 'undefined' && module.exports) module.exports = P;
  root.TSPatterns = P;

  /* ---------- интерактив (только в браузере) ---------- */
  if (typeof document === 'undefined' || !root.Atlas) return;
  const A = root.Atlas;

  const HANDLERS = {
    escalate_to_engineering: 'эскалация инженерам', add_to_bug_backlog: 'в бэклог багов',
    route_to_billing_with_flag: 'в биллинг с пометкой «вероятен возврат»', route_to_billing: 'в биллинг',
    log_feature_request: 'записать пожелание', flag_for_priority_response: 'отметить для приоритетного ответа',
    route_to_support_agent: 'человек из поддержки', show_balance: 'показать баланс',
    approve_transfer: 'одобрить перевод сразу', ask_user_to_confirm: 'спросить подтверждение у пользователя',
    human_agent: 'человек-оператор', order_lookup_code: 'поиск заказа — обычный код, без LLM',
    product_specialist_llm: 'LLM-специалист по товарам', returns_specialist_llm: 'LLM-специалист по возвратам',
    complaint_resolution_llm: 'LLM для разбора жалоб'
  };
  const hname = k => HANDLERS[k] || k;

  const ctrl = (id, label, min, max, step, val) => A.el('div', { class: 'ctrl' },
    A.el('label', { for: id }, label, A.el('output', { id: id + '-o', for: id })),
    A.el('input', { type: 'range', id, min, max, step, value: val }));
  const sel = (id, label, opts, val) => A.el('div', { class: 'ctrl' },
    A.el('label', { for: id }, label),
    A.el('select', { id }, ...opts.map(([v, t]) => A.el('option', { value: v, selected: v === val }, t))));
  const num = (id, label, val, min, step) => A.el('div', { class: 'ctrl' },
    A.el('label', { for: id }, label),
    A.el('input', { type: 'number', id, min, step, value: val }));
  const result = (id) => A.el('div', { class: 'tsp-result', id, role: 'status', 'aria-live': 'polite' });
  const put = (host, html) => { host.innerHTML = html; };

  A.mod('ts-fanout', () => {
    const host = A.$('#tsp-fanout'); if (!host) return;
    host.append(
      A.el('div', { class: 'ctrls' },
        num('tsp-f-state', 'Токенов в state', 3000, 0, 100),
        ctrl('tsp-f-n', 'Вопросов', 1, 20, 1, 5),
        num('tsp-f-q', 'Токенов в одном вопросе', 60, 1, 10),
        num('tsp-f-lat', 'Задержка одного вызова, мс (заявление TypeSafe: ≈ 100)', 100, 1, 10),
        num('tsp-f-price', 'Цена, $ за 1 млн входных токенов (docs: 0,042)', P.PRICE_PER_MTOK, 0, 0.001),
        A.el('label', { class: 'check' }, A.el('input', { type: 'checkbox', id: 'tsp-f-par' }), 'Серия вызовов идёт параллельно')),
      result('tsp-f-out'));
    const g = id => document.getElementById(id);
    const upd = () => {
      const n = +g('tsp-f-n').value, st = +g('tsp-f-state').value, q = +g('tsp-f-q').value;
      const c = P.fanoutCost({ stateTokens: st, questionTokens: Array(n).fill(q), pricePerMTok: +g('tsp-f-price').value });
      const lat = +g('tsp-f-lat').value, par = g('tsp-f-par').checked;
      const tSeries = P.fanoutTime({ latencyMs: lat, calls: n, sequential: !par });
      g('tsp-f-n-o').textContent = n;
      put(g('tsp-f-out'), `<table class="tsp-table"><thead><tr><th></th><th>Вызовов</th><th>Входных токенов</th><th>Цена</th><th>Время</th></tr></thead><tbody>
        <tr><td>Один вызов, все вопросы</td><td>1</td><td>${A.int(c.oneTokens)}</td><td>$${A.fmt(c.oneUsd, 6)}</td><td>≈ ${A.int(lat)} мс</td></tr>
        <tr><td>${n} вызовов, по вопросу</td><td>${n}</td><td>${A.int(c.seriesTokens)}</td><td>$${A.fmt(c.seriesUsd, 6)}</td><td>≈ ${A.int(tSeries)} мс${par ? ' (параллельно)' : ' (по очереди)'}</td></tr></tbody></table>
        <p>Токенов в серии в <b>${A.fmt(c.ratio, 2)}</b> раза больше: state отправляется ${n} раз. Это наш расчёт, а не ответ API; реальный счёт — по полю <code>usage.input_tokens</code>.</p>`);
    };
    A.$$('input', host).forEach(i => i.addEventListener('input', upd));
    A.$$('input', host).forEach(i => i.addEventListener('change', upd));
    upd();
  });

  A.mod('ts-triage', () => {
    const host = A.$('#tsp-triage'); if (!host) return;
    host.append(
      A.el('div', { class: 'ctrls' },
        sel('tsp-t-cat', 'category (Choice)', [['bug_report', 'bug_report'], ['billing', 'billing'], ['feature_request', 'feature_request'], ['account', 'account']], 'bug_report'),
        ctrl('tsp-t-sev', 'bug_severity (Score 0–2)', 0, 2, 0.05, 1.7),
        ctrl('tsp-t-rep', 'has_reproducible_steps (Noul)', 0, 1, 0.01, 0.7),
        ctrl('tsp-t-ref', 'refund_requested (Noul)', 0, 1, 0.01, 0.2),
        ctrl('tsp-t-fru', 'frustration (Score 0–2)', 0, 2, 0.05, 1.2)),
      result('tsp-t-out'));
    const g = id => document.getElementById(id);
    const upd = () => {
      const a = { category: g('tsp-t-cat').value, bug_severity: +g('tsp-t-sev').value, has_reproducible_steps: +g('tsp-t-rep').value, refund_requested: +g('tsp-t-ref').value, frustration: +g('tsp-t-fru').value };
      g('tsp-t-sev-o').textContent = A.fix(a.bug_severity); g('tsp-t-rep-o').textContent = A.fix(a.has_reproducible_steps);
      g('tsp-t-ref-o').textContent = A.fix(a.refund_requested); g('tsp-t-fru-o').textContent = A.fix(a.frustration);
      const r = P.routeTriage(a);
      const all = ['category', 'bug_severity', 'has_reproducible_steps', 'refund_requested', 'frustration'];
      put(g('tsp-t-out'), `<p><b>Действия кода:</b> ${r.actions.map(hname).join('; ') || 'нет'}.</p>
        <p>Использованы ответы: ${r.used.map(k => '<code>' + k + '</code>').join(', ')}. Проигнорированы (вопрос был лишним для этой ветки — «спекулятивный»): ${all.filter(k => r.used.indexOf(k) < 0).map(k => '<code>' + k + '</code>').join(', ') || 'нет'}.</p>`);
    };
    A.$$('input, select', host).forEach(i => { i.addEventListener('input', upd); i.addEventListener('change', upd); });
    upd();
  });

  A.mod('ts-bank', () => {
    const host = A.$('#tsp-bank'); if (!host) return;
    host.append(
      A.el('div', { class: 'ctrls' },
        sel('tsp-b-int', 'Ответ Choice: intent', [['check_balance', 'check_balance'], ['approve_transfer', 'approve_transfer'], ['other', 'other']], 'approve_transfer'),
        ctrl('tsp-b-conf', 'confidence ответа (задаёте вы)', 0, 1, 0.01, 0.72),
        ctrl('tsp-b-floor', 'нижний порог (docs: 0,6)', 0, 1, 0.01, P.BANK.floor),
        ctrl('tsp-b-high', 'порог автоматического действия для перевода (docs: 0,85)', 0, 1, 0.01, P.BANK.high)),
      A.el('div', { class: 'tsp-zones', id: 'tsp-b-zones', 'aria-hidden': 'true' }),
      result('tsp-b-out'));
    const g = id => document.getElementById(id);
    const upd = () => {
      const conf = +g('tsp-b-conf').value, floor = +g('tsp-b-floor').value, high = Math.max(floor, +g('tsp-b-high').value);
      ['conf', 'floor', 'high'].forEach(k => { g('tsp-b-' + k + '-o').textContent = A.fix(+g('tsp-b-' + k).value); });
      const th = { floor, high }, choice = g('tsp-b-int').value;
      put(g('tsp-b-zones'), `<i class="z-h" style="width:${floor * 100}%">человек</i><i class="z-c" style="width:${(high - floor) * 100}%">подтверждение</i><i class="z-a" style="width:${(1 - high) * 100}%">авто</i><b style="left:${conf * 100}%"></b>`);
      const act = P.routeBanking(choice, conf, th);
      put(g('tsp-b-out'), `<p><b>Результат:</b> ${hname(act)}.</p>
        <p class="tsp-small">Шкала показывает зоны для <code>approve_transfer</code>; для <code>check_balance</code> достаточно нижнего порога — цена ошибки мала. Пороги в документации выбраны автором примера; для своей системы их подбирают по цене ошибки (станция 08).</p>`);
    };
    A.$$('input, select', host).forEach(i => { i.addEventListener('input', upd); i.addEventListener('change', upd); });
    upd();
  });

  A.mod('ts-composite', () => {
    const host = A.$('#tsp-composite'); if (!host) return;
    const keys = Object.keys(P.ROLES.ic.w);
    const preset = [
      { name: 'Кандидат А', scores: [4, 1, 3, 2] }, { name: 'Кандидат Б', scores: [2, 4, 2, 3] }, { name: 'Кандидат В', scores: [3, 2, 4, 1] }
    ];
    const rows = preset.map((c, i) => A.el('tr', null, A.el('th', { scope: 'row' }, c.name),
      ...keys.map((k, j) => A.el('td', null, A.el('input', { type: 'number', min: 0, max: 4, step: 0.1, value: c.scores[j], id: `tsp-c-${i}-${j}`, 'aria-label': `${c.name}: ${k}` })))));
    host.append(
      A.el('p', { class: 'tsp-small' }, 'Оценки Score (0–4) ниже условные: их вводите вы, это не ответы модели. В реальном конвейере их возвращает API по одному вопросу на измерение.'),
      A.el('table', { class: 'tsp-table' }, A.el('thead', null, A.el('tr', null, A.el('th', null, ''), ...keys.map(k => A.el('th', null, A.el('code', null, k))))), A.el('tbody', null, ...rows)),
      A.el('div', { class: 'ctrls' }, ...['ic', 'em'].flatMap(r => keys.map(k => ctrl(`tsp-w-${r}-${k}`, `${P.ROLES[r].label}: вес ${k}`, 0, 1, 0.05, P.ROLES[r].w[k])))),
      result('tsp-c-out'));
    const g = id => document.getElementById(id);
    const upd = () => {
      const cands = preset.map((c, i) => ({ name: c.name, scores: Object.fromEntries(keys.map((k, j) => [k, A.clamp(+g(`tsp-c-${i}-${j}`).value || 0, 0, 4)])) }));
      let html = '';
      ['ic', 'em'].forEach(r => {
        const w = Object.fromEntries(keys.map(k => { const v = +g(`tsp-w-${r}-${k}`).value; g(`tsp-w-${r}-${k}-o`).textContent = A.fix(v); return [k, v]; }));
        const sum = P.weightsSum(w), rk = P.rank(cands, w);
        html += `<p><b>${P.ROLES[r].label}</b> — сумма весов ${A.fix(sum)}${Math.abs(sum - 1) > 0.001 ? ' <span class="tsp-warn">≠ 1: итог нельзя читать как долю максимума</span>' : ''}. Порядок: ${rk.map(x => `${x.name} (${A.fix(x.total)})`).join(' › ')}</p>`;
      });
      put(g('tsp-c-out'), html);
    };
    A.$$('input', host).forEach(i => { i.addEventListener('input', upd); i.addEventListener('change', upd); });
    upd();
  });

  A.mod('ts-skytriage', () => {
    const host = A.$('#tsp-skytriage'); if (!host) return;
    host.append(
      A.el('div', { class: 'ctrls' },
        ctrl('tsp-s-fresh', 'needs_fresh_facts — нужны свежие факты (Noul)', 0, 1, 0.01, 0.2),
        ctrl('tsp-s-deep', 'needs_deep_reasoning — нужно долгое рассуждение (Noul)', 0, 1, 0.01, 0.1),
        sel('tsp-s-kind', 'work_kind — вид работы (Choice)', [['solve', 'solve — решить'], ['research', 'research — собрать факты'], ['recall', 'recall — вспомнить прошлое'], ['review', 'review — проверить работу']], 'solve')),
      result('tsp-s-out'));
    const g = id => document.getElementById(id);
    const WHY = {
      recall: 'память о прошлых сеансах есть только у облачного агента', both_no: 'оба ответа Noul не выше 0,3 — облако не нужно',
      fresh: 'нужны свежие факты', deep: 'нужно долгое рассуждение', fresh_and_deep: 'нужны и свежие факты, и долгое рассуждение',
      undecided: 'ответы между порогами — модель не решила, поэтому маршрут тот же, что и без триажа'
    };
    const upd = () => {
      const fresh = +g('tsp-s-fresh').value, deep = +g('tsp-s-deep').value;
      g('tsp-s-fresh-o').textContent = A.fix(fresh); g('tsp-s-deep-o').textContent = A.fix(deep);
      const r = P.routeSkyTriage({ fresh, deep, kind: g('tsp-s-kind').value });
      put(g('tsp-s-out'), `<p><b>Маршрут:</b> ${r.to === 'local' ? 'выполнить на своём узле, без облака' : 'отправить облачному агенту, вид работы — ' + r.kind}.</p><p class="tsp-small">Почему: ${WHY[r.why]}. Значения задаёте вы — это не ответы Jev. Пороги 0,7 и 0,3 стоят в коде хаба.</p>`);
    };
    A.$$('input, select', host).forEach(i => { i.addEventListener('input', upd); i.addEventListener('change', upd); });
    upd();
  });

  A.mod('ts-intent', () => {
    const host = A.$('#tsp-intent'); if (!host) return;
    host.append(
      A.el('div', { class: 'ctrls' },
        sel('tsp-i-int', 'intent (Choice)', [['order_status', 'order_status'], ['product_question', 'product_question'], ['return_exchange', 'return_exchange'], ['complaint', 'complaint']], 'complaint'),
        ctrl('tsp-i-ic', 'confidence у intent', 0, 1, 0.01, 0.8),
        ctrl('tsp-i-cs', 'complexity.score (Score 0–2)', 0, 2, 0.05, 0.6),
        ctrl('tsp-i-cc', 'confidence у complexity', 0, 1, 0.01, 0.7)),
      result('tsp-i-out'));
    const g = id => document.getElementById(id);
    const upd = () => {
      const v = id => +g(id).value;
      ['ic', 'cs', 'cc'].forEach(k => { g('tsp-i-' + k + '-o').textContent = A.fix(v('tsp-i-' + k)); });
      const h = P.routeIntent({ choice: g('tsp-i-int').value, confidence: v('tsp-i-ic') }, { score: v('tsp-i-cs'), confidence: v('tsp-i-cc') });
      const cost = /llm/.test(h) ? 'вызов дорогой модели — только для запросов, которым он нужен' : h === 'human_agent' ? 'самый дорогой ресурс — человек' : 'без модели вообще';
      put(g('tsp-i-out'), `<p><b>Обработчик:</b> ${hname(h)}.</p><p class="tsp-small">Что это значит: ${cost}. Сложность проверяется только для <code>complaint</code> — как в примере документации.</p>`);
    };
    A.$$('input, select', host).forEach(i => { i.addEventListener('input', upd); i.addEventListener('change', upd); });
    upd();
  });
})(typeof window !== 'undefined' ? window : globalThis);
