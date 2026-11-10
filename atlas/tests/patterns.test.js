/* Тесты логики станций 09–12 (TS-7): node tests/patterns.test.js
   Ожидания — из кода на страницах patterns/* docs.typesafe.ai (снимок 30.09.2026). */
'use strict';
const assert = require('assert');
const P = require('../typesafe/js/ts-patterns.js');
let n = 0;
const t = (name, fn) => { fn(); n++; };
const near = (a, b, e = 1e-9) => assert.ok(Math.abs(a - b) <= e, `${a} ≉ ${b}`);

t('fan-out: один вызов шлёт state один раз, серия — по разу на вопрос', () => {
  const c = P.fanoutCost({ stateTokens: 1000, questionTokens: [50, 50, 50, 50] });
  assert.strictEqual(c.oneTokens, 1200);
  assert.strictEqual(c.seriesTokens, 4200);
  near(c.ratio, 3.5);
  near(c.oneUsd, 1200 * 0.042 / 1e6);
});
t('fan-out: время серии — сумма, параллельной — одна задержка', () => {
  assert.strictEqual(P.fanoutTime({ latencyMs: 100, calls: 13 }), 1300);
  assert.strictEqual(P.fanoutTime({ latencyMs: 100, calls: 13, sequential: false }), 100);
});
t('fan-out: цифры рецепта parallel_questions согласуются с заявленным отношением', () => {
  near(0.006090 / 0.000497, 12.25, 0.01); // «12,2× дешевле»
  near(2.71 / 0.27, 10.04, 0.01);         // «10,0× быстрее»
});

t('тикет: баг с высокой тяжестью и шагами — эскалация', () => {
  const r = P.routeTriage({ category: 'bug_report', bug_severity: 1.7, has_reproducible_steps: 0.7, refund_requested: 0.9, frustration: 0.5 });
  assert.deepStrictEqual(r.actions, ['escalate_to_engineering']);
});
t('тикет: пороги строгие (1.5 и 0.6 — не эскалация)', () => {
  const r = P.routeTriage({ category: 'bug_report', bug_severity: 1.5, has_reproducible_steps: 0.9, frustration: 0 });
  assert.deepStrictEqual(r.actions, ['add_to_bug_backlog']);
  assert.deepStrictEqual(P.routeTriage({ category: 'bug_report', bug_severity: 2, has_reproducible_steps: 0.6, frustration: 0 }).actions, ['add_to_bug_backlog']);
});
t('тикет: биллинг с возвратом и раздражение независимо от категории', () => {
  const r = P.routeTriage({ category: 'billing', refund_requested: 0.71, frustration: 1.6 });
  assert.deepStrictEqual(r.actions, ['route_to_billing_with_flag', 'flag_for_priority_response']);
  assert.deepStrictEqual(P.routeTriage({ category: 'billing', refund_requested: 0.7, frustration: 0 }).actions, ['route_to_billing']);
});
t('тикет: пожелание и account', () => {
  assert.deepStrictEqual(P.routeTriage({ category: 'feature_request', frustration: 0 }).actions, ['log_feature_request']);
  assert.deepStrictEqual(P.routeTriage({ category: 'account', frustration: 0 }).actions, []);
});
t('тикет: спекулятивные ответы не читаются вне своей ветки', () => {
  assert.ok(!P.routeTriage({ category: 'feature_request', frustration: 0 }).used.includes('bug_severity'));
});

t('банкинг: ниже 0,6 — человек при любом намерении', () => {
  assert.strictEqual(P.routeBanking('check_balance', 0.59), 'route_to_support_agent');
  assert.strictEqual(P.routeBanking('approve_transfer', 0.2), 'route_to_support_agent');
});
t('банкинг: баланс при 0,6 и выше', () => {
  assert.strictEqual(P.routeBanking('check_balance', 0.6), 'show_balance');
});
t('банкинг: перевод — подтверждение до 0,85 включительно, авто — строго выше', () => {
  assert.strictEqual(P.routeBanking('approve_transfer', 0.7), 'ask_user_to_confirm');
  assert.strictEqual(P.routeBanking('approve_transfer', 0.85), 'ask_user_to_confirm');
  assert.strictEqual(P.routeBanking('approve_transfer', 0.86), 'approve_transfer');
});
t('банкинг: other — человек', () => {
  assert.strictEqual(P.routeBanking('other', 0.99), 'route_to_support_agent');
});

t('составная оценка: веса документации дают 1', () => {
  near(P.weightsSum(P.ROLES.ic.w), 1);
  near(P.weightsSum(P.ROLES.em.w), 1);
});
t('составная оценка: максимум = 1, ноль = 0', () => {
  const max = { python_depth: 4, team_leadership: 4, system_design: 4, generalist: 4 };
  const zero = { python_depth: 0, team_leadership: 0, system_design: 0, generalist: 0 };
  near(P.compositeScore(max, P.ROLES.ic.w), 1);
  near(P.compositeScore(zero, P.ROLES.em.w), 0);
});
t('составная оценка: ручной расчёт по формуле документации', () => {
  const s = { python_depth: 4, team_leadership: 1, system_design: 3, generalist: 2 };
  near(P.compositeScore(s, P.ROLES.ic.w), 0.40 * 1 + 0.10 * 0.25 + 0.40 * 0.75 + 0.10 * 0.5);
  near(P.compositeScore(s, P.ROLES.em.w), 0.15 * 1 + 0.40 * 0.25 + 0.20 * 0.75 + 0.25 * 0.5);
});
t('составная оценка: одни оценки — разный порядок по ролям', () => {
  const c = [
    { name: 'A', scores: { python_depth: 4, team_leadership: 1, system_design: 3, generalist: 2 } },
    { name: 'B', scores: { python_depth: 2, team_leadership: 4, system_design: 2, generalist: 3 } }
  ];
  assert.strictEqual(P.rank(c, P.ROLES.ic.w)[0].name, 'A');
  assert.strictEqual(P.rank(c, P.ROLES.em.w)[0].name, 'B');
});
t('составная оценка: число уровней учитывается', () => {
  near(P.normalize(2, 3), 1);
  near(P.normalize(2, 5), 0.5);
});

const I = (choice, confidence) => ({ choice, confidence });
const C = (score, confidence) => ({ score, confidence });
t('намерение: confidence ниже 0,5 — человек', () => {
  assert.strictEqual(P.routeIntent(I('order_status', 0.49), C(0, 1)), 'human_agent');
  assert.strictEqual(P.routeIntent(I('order_status', 0.5), C(0, 1)), 'order_lookup_code');
});
t('намерение: три обработчика без проверки сложности', () => {
  assert.strictEqual(P.routeIntent(I('product_question', 0.9), C(2, 0)), 'product_specialist_llm');
  assert.strictEqual(P.routeIntent(I('return_exchange', 0.9), C(2, 0)), 'returns_specialist_llm');
});
t('намерение: жалоба — сложность > 1 или низкая уверенность → человек', () => {
  assert.strictEqual(P.routeIntent(I('complaint', 0.9), C(1.01, 0.9)), 'human_agent');
  assert.strictEqual(P.routeIntent(I('complaint', 0.9), C(1, 0.9)), 'complaint_resolution_llm');
  assert.strictEqual(P.routeIntent(I('complaint', 0.9), C(0.2, 0.49)), 'human_agent');
});
t('намерение: неизвестный intent — безопасный выход к человеку', () => {
  assert.strictEqual(P.routeIntent(I('other', 0.99), C(0, 1)), 'human_agent');
});

/* Станция 19: триаж Sky — та же таблица, что decide() в sky_triage.py хаба (сверено 31.10.2026). */
const S = (fresh, deep, kind = 'solve') => P.routeSkyTriage({ fresh, deep, kind });
t('Sky: recall всегда в облако — память есть только у облачного агента', () => {
  assert.deepStrictEqual(S(0.01, 0.01, 'recall'), { to: 'sky', why: 'recall', kind: 'recall' });
});
t('Sky: оба Noul не выше 0,3 — локально, вид работы solve', () => {
  assert.deepStrictEqual(S(0.3, 0.3, 'review'), { to: 'local', why: 'both_no', kind: 'solve' });
  assert.strictEqual(S(0, 0.29).to, 'local');
});
t('Sky: хоть один не ниже 0,7 — облако с выбранным видом', () => {
  assert.deepStrictEqual(S(0.7, 0.1, 'research'), { to: 'sky', why: 'fresh', kind: 'research' });
  assert.strictEqual(S(0.1, 0.95).why, 'deep');
  assert.strictEqual(S(0.8, 0.9).why, 'fresh_and_deep');
});
t('Sky: между порогами — не решено, облако как без триажа', () => {
  assert.deepStrictEqual(S(0.31, 0.0, 'review'), { to: 'sky', why: 'undecided', kind: 'review' });
  assert.strictEqual(S(0.5, 0.69).why, 'undecided');
});
t('Sky: пороги и версия как в хабе; плохой ввод — ошибка', () => {
  assert.deepStrictEqual([P.SKY.yes, P.SKY.no, P.SKY.model], [0.7, 0.3, 'jev-1.14.0']);
  assert.throws(() => S(1.2, 0), RangeError);
  assert.throws(() => S(0, 0, 'chat'), RangeError);
});

console.log(`ok: ${n} тестов`);
