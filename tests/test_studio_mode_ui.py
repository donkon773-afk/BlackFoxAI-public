"""Редактор режима работы: настоящие web/term_studio.js и web/term_mode.js в node vm."""
from test_studio_ui import node

SETUP = r"""
vm.runInContext(fs.readFileSync('web/term_mode.js', 'utf8') + ';this.StudioMode = StudioMode', ctx);
const mode = ctx.StudioMode, same = (a, b, why) => assert.equal(JSON.stringify(a), JSON.stringify(b), why);
const seat = id => ({ id, engine: 'own:a', model: '', name: id.toUpperCase(), role: '', effort: '', x: .5, y: .5 });
const three = () => { ui.chat = { id: 'c', participants: ['a', 'b', 'c'].map(seat), links: [], loops: [], branches: [], run: 'together' }; };
const split = () => { three(); ui.chat.branches = [{ id: 'p', name: 'П', rounds: 1, carry: 'all', stop: '', note: '' }, { id: 'q', name: 'К', rounds: 1, carry: 'all', stop: '', note: '' }];
  ui.chat.participants[0].branch = ui.chat.participants[1].branch = 'p'; ui.chat.participants[2].branch = 'q'; };
ctx.calls = calls; mode.active = 'c';
"""


def run(body):
    node(SETUP + body)


def test_preset_rounds_makes_discussion_with_final_judge():
    run(r"""
three(); ui.preset('rounds');
same(ui.chat.links, [['a', 'c'], ['b', 'c']]);
assert.equal(ui.chat.branches.length, 1); assert.equal(ui.chat.branches[0].rounds, 3); assert.equal(ui.chat.participants[2].when, 'last');
assert.ok(ui.chat.participants.every(s => s.branch === ui.chat.branches[0].id));
""")


def test_preset_branches_gives_each_model_its_own():
    run(r"""
three(); ui.chat.links = [['a', 'b']]; ui.preset('branches');
same(ui.chat.links, []); assert.equal(ui.chat.branches.length, 3);
assert.equal(new Set(ui.chat.participants.map(s => s.branch)).size, 3);
""")


def test_plain_presets_clear_flow_settings():
    run(r"""
split(); ui.chat.participants[0].when = 'last'; ui.chat.loops = [['a', 'b']]; ui.preset('chain');
same(ui.chat.branches, []); same(ui.chat.loops, []); assert.ok(ui.chat.participants.every(s => !s.branch && !s.when));
""")


def test_link_between_branches_is_refused_with_message():
    run(r"""
split(); toasts.length = 0; graph.connect('a', 'c');
same(ui.chat.links, []); assert.ok(toasts[0].includes('не соприкасаются'));
""")


def test_backward_link_becomes_next_round_loop():
    run(r"""
three(); graph.connect('a', 'b'); graph.connect('b', 'a');
same(ui.chat.links, [['a', 'b']]); same(ui.chat.loops, [['b', 'a']]);
assert.equal(ui.chat.branches.length, 1); assert.equal(ui.chat.branches[0].rounds, 2); assert.equal(ui.chat.branches[0].carry, 'links');
graph.connect('b', 'a'); assert.equal(ui.chat.loops.length, 1, 'повторная связь не дублируется');
""")


def test_cut_removes_link_or_loop():
    run(r"""
three(); graph.connect('a', 'b'); graph.connect('b', 'a'); graph.unlink('b', 'a'); same(ui.chat.loops, []); same(ui.chat.links, [['a', 'b']]);
graph.unlink('a', 'b'); same(ui.chat.links, []);
""")


def test_moving_seat_drops_links_across_branches():
    run(r"""
split(); ui.chat.links = [['a', 'b']]; ui.chat.loops = [['b', 'a']]; graph.moveSeat('b', 'q');
same(ui.chat.links, []); same(ui.chat.loops, []); assert.equal(ui.chat.participants[1].branch, 'q');
""")


def test_removed_seat_takes_its_loops():
    run(r"""
split(); ui.chat.loops = [['b', 'a']]; ui.saveGraph(ui.chat.participants.slice(1), []); same(ui.chat.loops, []);
""")


def test_whole_flow_goes_to_server():
    run(r"""
split(); ui.chat.loops = [['a', 'b']]; ui.chat.run = 'queue'; calls.length = 0;
ui.saveGraph(ui.chat.participants, []); await new Promise(r => setTimeout(r));
const sent = calls.find(c => c.action === 'chat_update');
assert.equal(sent.run, 'queue'); assert.equal(sent.branches.length, 2); same(sent.loops, [['a', 'b']]);
""")


def test_server_chat_replaces_local_flow_when_clean():
    run(r"""
split(); const chat = ui.chat, fresh = { title: 'т', participants: [seat('a')], links: [], loops: [], branches: [], run: 'queue' };
ui.applyChat(chat, fresh, ui.graphEpoch);
assert.equal(chat.run, 'queue'); same(chat.branches, []); assert.equal(chat.participants.length, 1);
""")


def test_old_chat_without_fields_is_normalized():
    run(r"""
same(ui.graphOf({ participants: [], links: [] }), { participants: [], links: [], loops: [], branches: [], run: 'together' });
""")


def test_branch_filter_hides_only_other_branches():
    run(r"""
split(); const nodes = ['p', 'q', ''].map(branch => ({ dataset: { branch }, hidden: false }));
const realLog = ctx.$('stLog'), old = realLog.querySelectorAll; realLog.querySelectorAll = () => nodes;
ui.showBranch('p'); same(nodes.map(n => n.hidden), [false, true, false], 'реплика пользователя видна всегда');
ui.showBranch(''); same(nodes.map(n => n.hidden), [false, false, false]); realLog.querySelectorAll = old;
""")


def test_viewing_editor_does_not_change_chat():
    run(r"""
three(); const before = JSON.stringify(ui.chat); mode.html(); assert.equal(JSON.stringify(ui.chat), before);
""")


def test_rounds_field_respects_budget_and_range():
    run(r"""
split();
const input = value => ({ dataset: { bf: 'rounds' }, value, closest: () => ({ dataset: { branch: 'p' } }) });
let el = input('99'); mode.change(el); assert.equal(ui.chat.branches[0].rounds, 10); assert.equal(el.value, 10);
ui.chat.participants = ['a', 'b', 'c', 'd', 'e'].map(seat).map(s => ({ ...s, branch: 'p' }));
ui.chat.branches[0].rounds = 8; toasts.length = 0; el = input('9'); mode.change(el);
assert.equal(ui.chat.branches[0].rounds, 8); assert.equal(el.value, 8); assert.ok(toasts[0].includes('запусков'));
""")


def test_first_edit_creates_branch_for_all_seats():
    run(r"""
three(); const box = { dataset: { branch: '' } }, el = { dataset: { bf: 'stop' }, value: 'ГОТОВО', closest: () => box };
mode.change(el);
assert.equal(ui.chat.branches.length, 1); assert.equal(ui.chat.branches[0].stop, 'ГОТОВО'); assert.ok(ui.chat.participants.every(s => s.branch === ui.chat.branches[0].id));
""")


def test_arrange_keeps_seats_on_map_and_lanes_apart():
    run(r"""
split(); ui.chat.links = [['a', 'b']]; mode.arrange();
const [a, b, c] = ui.chat.participants;
assert.ok(ui.chat.participants.every(s => s.x >= 0 && s.x <= 1 && s.y >= 0 && s.y <= 1)); assert.ok(a.x < b.x); assert.ok(c.y > Math.max(a.y, b.y));
""")


def test_plan_text_explains_order():
    run(r"""
split(); ui.chat.links = [['a', 'b']]; ui.chat.participants[1].when = 'last'; ui.chat.branches[0].rounds = 3; ui.chat.branches[0].stop = 'да'; ui.chat.loops = [['b', 'a']];
const text = mode.plan(ui.chat.branches[0]);
for (const part of ['A → B (итог)', 'кругов: 3', 'B ↺ A', 'да']) assert.ok(text.includes(part), text);
""")


def test_user_text_in_editor_is_escaped():
    run(r"""
three(); ui.chat.branches = [{ id: 'p', name: '<img src=x>', rounds: 1, carry: 'all', stop: '"><s>', note: '</textarea><script>' }];
ui.chat.participants.forEach(s => { s.branch = 'p'; s.name = '<i>x'; });
ui.data.settings = { flows: [{ id: 'f', name: '<u>режим', participants: [], branches: [] }] };
const html = mode.html(); for (const bad of ['<img', '"><s>', '</textarea><script', '<i>x', '<u>режим']) assert.ok(!html.includes(bad), bad);
""")


def test_new_fields_do_not_shadow_studio_methods():
    run(r"""
for (const name of ['show', 'open', 'poll', 'send']) assert.equal(typeof ui[name], 'function', name);
ui.showBranch('p'); assert.equal(typeof ui.show, 'function', 'фильтр ветки не затирает метод, который вызывает hub_workspace.js');
""")


def test_second_loop_raises_rounds_of_its_own_branch():
    run(r"""
split(); ui.chat.loops = [['b', 'a']]; ui.chat.participants.push({ ...seat('d'), branch: 'q' }); ui.chat.links = [['c', 'd']];
graph.connect('d', 'c');
assert.equal(ui.chat.branches[1].rounds, 2); assert.equal(ui.chat.loops.length, 2);
""")


def test_first_edit_replaces_placeholder_card():
    run(r"""
three(); let reopened = 0; mode.open = () => { reopened++; }; mode.active = 'c';
mode.change({ dataset: { bf: 'stop' }, value: 'x', closest: () => ({ dataset: { branch: '' } }) });
assert.equal(reopened, 1, 'карточка получает настоящий id ветки');
assert.ok(!mode.plan(ui.chat.branches[0]).includes('Пусто'));
""")


def test_stale_card_does_not_edit_another_branch():
    run(r"""
split(); let reopened = 0; mode.open = () => { reopened++; }; mode.active = 'c';
mode.change({ dataset: { bf: 'stop' }, value: 'X', closest: () => ({ dataset: { branch: 'нет' } }) });
same(ui.chat.branches.map(b => b.stop), ['', '']); assert.equal(reopened, 1);
""")


def test_delete_branch_and_move_respect_budget():
    run(r"""
ui.chat = { id: 'c', participants: ['a', 'b', 'c', 'd'].map(seat).map(s => ({ ...s, branch: 'p' })).concat(['e', 'f', 'g', 'h'].map(seat).map(s => ({ ...s, branch: 'q' }))), links: [], loops: [],
  branches: [{ id: 'p', name: 'П', rounds: 6, carry: 'all', stop: '', note: '' }, { id: 'q', name: 'К', rounds: 1, carry: 'all', stop: '', note: '' }], run: 'together' };
mode.active = 'c'; toasts.length = 0;
await mode.action({ dataset: { do: 'del-branch', id: 'q' } });
assert.equal(ui.chat.branches.length, 2); assert.ok(toasts[0].includes('запусков'));
ui.chat.branches[0].rounds = 8; ui.chat.participants[4].branch = 'q'; toasts.length = 0; graph.moveSeat('e', 'p');
assert.equal(ui.chat.participants[4].branch, 'q'); assert.ok(toasts[0].includes('запусков'));
""")


def test_window_closes_when_chat_changes_and_redraws_on_rollback():
    run(r"""
split(); let closed = 0, reopened = 0; const dlg = ctx.$('stDialog'); dlg.open = true; dlg.close = () => { closed++; }; ctx.$('mdRuns');
mode.open = () => { reopened++; }; mode.active = 'c'; ui.graphBase = JSON.stringify(ui.graphOf(ui.chat));
ui.rollbackGraph(ui.chat); assert.equal(reopened, 1);
mode.active = 'другой'; mode.sync(); assert.equal(closed, 1);
mode.change({ dataset: { bf: 'stop' }, value: 'X' }); same(ui.chat.branches.map(b => b.stop), ['', '']);
""")


def test_filter_is_filled_with_closed_schema():
    run(r"""
split(); graph.draw = realDraw; const map = ctx.$('stMap'); map.clientWidth = 0; graph.draw();
assert.equal(ctx.$('stShow').hidden, false);
""")
