'use strict';

const assert = require('node:assert/strict');
const basics = require('../typesafe/js/ts-basics.js');

// Station 01: every task has a verdict; wrong and right answers are distinguished.
for (const task of basics.TASKS) {
  const ok = basics.judgeTask(task.id, task.best);
  assert.equal(ok.correct, true);
  assert.ok(ok.why.length > 10);
  const wrongAnswer = ['system-one', 'llm', 'code'].find(x => x !== task.best);
  assert.equal(basics.judgeTask(task.id, wrongAnswer).correct, false);
}
assert.deepEqual(basics.TASKS.filter(t => t.best === 'system-one').map(t => t.primitive), ['Choice', 'Noul', 'Score']);
assert.throws(() => basics.judgeTask('nope', 'llm'), RangeError);

// Station 03: state formats.
const fields = { message: ' Hi\n\nMy card was charged twice. ', policy: 'Refund duplicates.', orderId: 'A-104' };
assert.equal(basics.buildState('string', fields), 'Hi\n\nMy card was charged twice.');
assert.deepEqual(basics.buildState('object', fields), { message: 'Hi\n\nMy card was charged twice.', order_id: 'A-104', policy: 'Refund duplicates.' });
assert.deepEqual(basics.buildState('object', { message: 'x' }), { message: 'x' });
assert.deepEqual(basics.buildState('array', fields), ['Hi', 'My card was charged twice.', 'Order A-104', 'Refund duplicates.']);
assert.throws(() => basics.buildState('xml', fields), RangeError);

// Budgets: 64k per request, 32k for state + longest question.
const ok = basics.budget(1000, [50, 200]);
assert.equal(ok.request, 1250);
assert.equal(ok.stateAndLongest, 1200);
assert.equal(ok.overRequest, false);
assert.equal(ok.overStateAndLongest, false);
assert.equal(basics.budget(31900, [100]).overStateAndLongest, false);
assert.equal(basics.budget(31901, [100]).overStateAndLongest, true);
assert.equal(basics.budget(1000, [], 63000).overRequest, false);
assert.equal(basics.budget(1000, [1], 63000).overRequest, true);
assert.equal(basics.budget(40000, [10, 10, 10]).overStateAndLongest, true);
assert.equal(basics.budget(0, []).stateAndLongest, 0);
assert.throws(() => basics.budget(-1, []), RangeError);
assert.throws(() => basics.budget(1, [NaN]), RangeError);

// Hints: questions inside state, non-English text, empty state.
assert.equal(basics.stateHints('My card was charged twice.').length, 0);
assert.match(basics.stateHints('Does the customer want a refund?')[0], /вопроса/);
assert.match(basics.stateHints({ message: 'Fine.', note: 'Classify this ticket' })[0], /вопроса/);
assert.match(basics.stateHints('Нужно ли вернуть деньги клиенту')[0], /вопроса/);
assert.equal(basics.stateHints('Is').length, 1);
assert.equal(basics.stateHints('Issue resolved.').length, 0);
assert.ok(basics.stateHints('Меня дважды списали.').some(h => /английский/.test(h)));
assert.ok(basics.stateHints('').some(h => /пуст/.test(h)));
assert.ok(basics.stateHints([]).some(h => /пуст/.test(h)));

console.log('typesafe-basics: checks passed');
