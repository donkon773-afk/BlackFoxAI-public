
(function () {
  'use strict';
  
  const QUESTIONS = {
    needs_fresh_facts: { type: 'noul', instructions: 'Does answering `task` require up-to-date information, such as current prices, recent releases, or news?',
      criteria: { true: 'The answer depends on facts that change over time: today\'s versions, prices, schedules, events, or recent news',
        false: 'The answer can be given from stable knowledge, from text inside `task`, or by reasoning alone' } },
    needs_deep_reasoning: { type: 'noul', instructions: 'Does `task` require a long chain of careful reasoning, such as a proof, a multi-step calculation, or a design with many interacting parts?',
      criteria: { true: 'A correct answer needs many dependent steps where one early mistake breaks the result',
        false: 'A short answer, a rewrite, a translation, a summary, a greeting, or a simple explanation is enough' } },
    work_kind: { type: 'choice', instructions: 'What kind of work does `task` ask for?',
      criteria: { solve: 'Produce an answer, text, code, or plan for the task', research: 'Find and gather detailed facts from sources',
        recall: 'Tell what the assistant remembers from earlier sessions with this user', review: 'Check a finished piece of work that the task includes and point out mistakes' } }
  };
  const KIND_NAME = { solve: 'Решить', research: 'Углублённый поиск', recall: 'Память агента', review: 'Проверка' };
  const YES = 0.7, NO = 0.3;
  
  const decide = r => {
    const fresh = r.fresh, deep = r.deep;
    let to, why, row;
    if (r.kind === 'recall') { to = 'sky'; why = 'нужна память облачного агента'; row = 0; }
    else if (fresh <= NO && deep <= NO) { to = 'local'; why = 'облако не нужно'; row = 1; }
    else if (fresh >= YES || deep >= YES) {
      to = 'sky'; row = fresh >= YES ? 2 : 3;
      why = 'нужны ' + [['свежие факты', fresh >= YES], ['долгое рассуждение', deep >= YES]].filter(x => x[1]).map(x => x[0]).join(' и ');
    } else { to = 'sky'; why = 'не решено — как без триажа'; row = 4; }
    const kind = to === 'sky' ? r.kind : 'solve';
    const note = `TypeSafe: ${to === 'local' ? 'локально' : 'облако · ' + KIND_NAME[kind].toLowerCase()} (${why}; факты ${fresh.toFixed(2)}, рассуждение ${deep.toFixed(2)})`;
    return Object.assign({}, r, { to, kind, why, note, row });
  };
  
  const fastRoute = o => {
    let to = o.agents ? 'sky' : 'local', kind = 'solve', row = -1;
    const notes = ['быстрый режим: задача целиком одному исполнителю'];
    let called = false;
    if (o.agents && o.on) {
      if (o.confirm) notes.push('TypeSafe не спрашивали: отправки в облако подтверждает администратор');
      else if (o.err) { called = true; notes.push('TypeSafe: ошибка (HTTP 5xx) — маршрут без триажа'); }
      else { called = true; const d = decide(o); to = d.to; kind = d.kind; row = d.row; notes.push(d.note); }
    }
    return { to, kind, row, called, approval: o.confirm && to === 'sky', note: notes.join(' · ') };
  };
  window.SKYTRIAGE = { decide, fastRoute, QUESTIONS, YES, NO };

  if (!window.Atlas) return;
  Atlas.mod('sky', () => {
    const A = Atlas, D = window.BFX;
    const out = A.$('#sk-out');
    if (!out || !D || !D.SKY) return;
    
    const kinds = A.$('#sk-kinds');
    D.SKY.kinds.forEach(([id, n, d]) => kinds.append(A.el('div', { class: 'card', style: 'border-top:4px solid var(--train)' },
      A.el('span', { class: 'tag', text: id }), A.el('h4', { text: n }), A.el('p', { text: d[0].toUpperCase() + d.slice(1) + '.' }))));
    const tb = A.$('#sk-transports');
    D.SKY.transports.forEach(([n, d]) => tb.append(A.el('tr', null, A.el('td', null, A.el('b', { text: n })), A.el('td', { text: d }))));

    
    const kindSel = A.$('#sk-kind');
    Object.entries(KIND_NAME).forEach(([k, n]) => kindSel.append(A.el('option', { value: k, text: `${k} — ${n.toLowerCase()}` })));
    kindSel.value = 'solve';
    const f = A.range('sk-fresh', v => A.fix(v, 2), () => run());
    const dp = A.range('sk-deep', v => A.fix(v, 2), () => run());
    const ck = id => A.$('#' + id);
    const ROWS = [
      ['вид работы — recall', 'любое', 'облако: память есть только у облачного агента'],
      ['≤ 0,3', '≤ 0,3', 'локально: облако не нужно'],
      ['≥ 0,7', 'любое', 'облако'],
      ['любое', '≥ 0,7', 'облако'],
      ['между', 'не ≥ 0,7', 'облако: «не решено», как без триажа']
    ];
    const table = A.$('#sk-table');
    table.append(A.el('thead', null, A.el('tr', null, A.el('th', { text: 'свежие факты' }), A.el('th', { text: 'рассуждение' }), A.el('th', { text: 'маршрут' }))));
    const tbody = A.el('tbody');
    const rowEls = ROWS.map(r => { const tr = A.el('tr', null, r.map(c => A.el('td', { text: c }))); tbody.append(tr); return tr; });
    table.append(tbody);
    A.$('#sk-pay').textContent = JSON.stringify({ model: D.SKY.triage.model, state: { task: "[Данные Удалены]SCP" }, questions: QUESTIONS }, null, 1);

    const run = () => {
      const o = { fresh: f(), deep: dp(), kind: kindSel.value, on: ck('sk-on').checked, agents: ck('sk-agents').checked,
        confirm: ck('sk-confirm').checked, err: ck('sk-err').checked };
      const r = fastRoute(o);
      rowEls.forEach((tr, i) => tr.classList.toggle('hit', i === r.row));
      A.clear(out);
      const big = r.to === 'local' ? ['good', 'Выполнить на своём узле'] : ['train', 'Отправить облачному агенту · ' + KIND_NAME[r.kind].toLowerCase()];
      out.append(A.el('p', { class: 'sk-route', style: `--c:var(--${big[0]})` }, A.el('i'), big[1]),
        A.el('p', { class: 'small' }, A.el('b', { text: 'Заметка плана: ' }), A.el('code', { text: r.note })),
        A.el('p', { class: 'small muted', text: [
          r.called ? 'TypeSafe получил один запрос со всеми тремя вопросами.' : 'В TypeSafe ничего не отправлялось.',
          !o.agents ? 'Готовых облачных агентов нет, поэтому задача остаётся на своём узле и триаж не нужен.' : '',
          r.approval ? 'Перед отправкой задача ждёт подтверждения администратора.' : '',
          o.err && r.called ? 'Ошибка не превращается в ответ «не нужно»: задача идёт по прежнему правилу, то есть в облако.' : ''
        ].filter(Boolean).join(' ') }));
    };
    ['sk-on', 'sk-agents', 'sk-confirm', 'sk-err'].forEach(id => ck(id).addEventListener('change', run));
    kindSel.addEventListener('change', run);
    run();

    
    const P = D.SKY.perf, box = A.$('#sk-perf');
    const rows = [
      ['Путь с планом: план диспетчера', [P.plan_ms], 'srv'],
      ['Путь с планом: подзадачи (шли одновременно)', P.subs_ms, 'inf'],
      ['Путь с планом: сборка итога', [P.synth_ms], 'srv'],
      ['Быстрый путь: вызов Claude', [P.fast_call_ms], 'train'],
      ['Быстрый путь: вместе с хабом и опросом', [P.fast_total_ms], 'train']
    ];
    const maxMs = Math.max(...rows.flatMap(r => r[1]));
    rows.forEach(([label, vals, c]) => {
      const lane = A.el('div', { class: 'sk-lane' });
      vals.forEach(ms => lane.append(A.el('span', { class: 'sk-bar', style: `width:${(ms / maxMs * 100).toFixed(1)}%;--c:var(--${c})`, title: A.fmt(ms / 1000, 1) + ' с' },
        A.el('b', { text: A.fmt(ms / 1000, 1) + ' с' }))));
      box.append(A.el('div', { class: 'sk-row' }, A.el('span', { class: 'sk-l', text: label }), lane));
    });
  });
})();
