
(function () {
  'use strict';
  const SKILL_TOOLS = ['use_skill', 'skill_file'];
  const READ_TOOLS = ['list_dir', 'read_file', 'search', 'find_files', 'git_diff', ...SKILL_TOOLS];
  const WRITE_TOOLS = ['edit_file', 'write_file', 'delete_file', 'skill_copy'];
  const isSuper = role => role === 'super_admin' || role === 'dev_admin';

  
  const tools = (mode, o) => {
    if (!o.hasTools) return [];
    const names = mode === 'chat' ? (isSuper(o.role) && o.skills ? [...SKILL_TOOLS] : []) : [...READ_TOOLS];
    if (['default', 'acceptEdits', 'bypass'].includes(mode)) names.push(...WRITE_TOOLS, 'run_command');
    if (o.computer) names.push('computer');
    if (o.connectors && mode !== 'chat' && mode !== 'plan') names.push('connector');
    return names;
  };
  
  const policy = (mode, name, o) => {
    if (!tools(mode, o).includes(name)) return 'deny';
    if (READ_TOOLS.includes(name)) return 'allow';
    if (name === 'computer') {
      if (o.action === 'screenshot') return 'allow';
      if (mode === 'plan' || o.parallel) return 'deny';
      return o.guiAuto ? 'allow' : 'ask';
    }
    if (name === 'connector') return 'ask';
    if (WRITE_TOOLS.includes(name)) return mode === 'acceptEdits' ? 'allow' : 'ask';
    if (name === 'run_command') return o.branch && o.safe ? 'allow' : 'ask';
    return 'deny';
  };
  
  const autoApproved = (mode, o) => o.role === 'dev_admin' && mode === 'bypass' && !!o.local;
  
  const modesFor = role => ['chat'].concat(isSuper(role) ? ['plan', 'default', 'acceptEdits'] : [], role === 'dev_admin' ? ['bypass'] : []);
  
  const levels = (ids, links) => {
    const done = new Set(), order = [];
    let rest = [...ids];
    while (rest.length) {
      const ready = rest.filter(id => links.every(([src, dst]) => dst !== id || done.has(src)));
      if (!ready.length) throw new Error('В схеме чата есть цикл');
      order.push(ready);
      ready.forEach(id => done.add(id));
      rest = rest.filter(id => !ready.includes(id));
    }
    return order;
  };
  
  const seatMode = (mode, parallel) => (parallel ? (mode === 'chat' ? 'chat' : 'plan') : mode);
  window.STUDIO_LOGIC = { tools, policy, autoApproved, modesFor, levels, seatMode };

  if (!window.Atlas) return;
  Atlas.mod('studio', () => {
    const A = Atlas, D = window.BFX;
    if (!D || !D.STUDIO) return;
    const NAME = Object.fromEntries(D.STUDIO.modes);

    
    const box = A.$('#sd-levels'), note = A.$('#sd-note'), kBtns = A.$$('#sd-kind .chip'), mSel = A.$('#sd-mode'), fail = A.$('#sd-fail');
    const SCHEMES = {
      parallel: { ids: ['A', 'B', 'C'], links: [], x: 'Связей нет: модели отвечают независимо друг от друга.' },
      chain: { ids: ['A', 'B', 'C'], links: [['A', 'B'], ['B', 'C']], x: 'Линия: каждая следующая модель получает ответ предыдущей.' },
      council: { ids: ['A', 'B', 'C'], links: [['A', 'C'], ['B', 'C']], x: 'Сходящиеся связи: последняя модель получает все ответы и подводит итог.' }
    };
    let kind = 'council';
    const renderLevels = () => {
      if (!box) return;
      const s = SCHEMES[kind], mode = mSel.value, down = fail.checked ? 'A' : '';
      A.clear(box);
      levels(s.ids, s.links).forEach((layer, i, all) => {
        const parallel = layer.length > 1, real = seatMode(mode, parallel);
        box.append(A.el('div', { class: 'sd-level' },
          A.el('h5', { text: 'Уровень ' + (i + 1) }),
          A.el('p', { text: (parallel ? 'работают одновременно · ' : '') + 'режим «' + NAME[real] + '»' }),
          layer.map(id => {
            const from = s.links.filter(([, dst]) => dst === id).map(([src]) => src);
            const cut = from.filter(src => src === down);
            const text = id === down ? 'сбой: ответа нет' : !from.length ? 'получает вопрос человека' : 'получает ' + (from.length > 1 ? 'ответы ' : 'ответ ') + from.join(' и ') + (cut.length ? ' (связь с ' + cut.join(', ') + ' оборвана)' : '');
            return A.el('span', { class: 'sd-seat' + (id === down ? ' fail' : '') }, 'Модель ' + id, A.el('small', { text }));
          })));
        if (i < all.length - 1) box.append(A.el('span', { class: 'sd-arrow', 'aria-hidden': 'true', text: '→' }));
      });
      const narrowed = mode !== 'chat' && mode !== 'plan' && levels(s.ids, s.links).some(l => l.length > 1);
      note.textContent = s.x + (narrowed ? ` Режим чата — «${NAME[mode]}», но на уровне с несколькими моделями хаб снижает его до чтения, иначе они правили бы одни и те же файлы одновременно.` : '') +
        (down ? ' Сбой одной модели не останавливает остальные: зависящая от неё работает с тем, что есть.' : '');
    };
    if (box) {
      mSel.append(...D.STUDIO.modes.filter(m => m[0] !== 'bypass').map(([v, t]) => A.el('option', { value: v, text: t })));
      mSel.value = 'acceptEdits';
      kBtns.forEach(b => b.addEventListener('click', () => { kind = b.dataset.k; A.pressGroup(kBtns, b); renderLevels(); }));
      mSel.addEventListener('change', renderLevels);
      fail.addEventListener('change', renderLevels);
      renderLevels();
    }

    
    const tbl = A.$('#sd-tbl'), sum = A.$('#sd-sum'), rBtns = A.$$('#sd-role .chip'), wBtns = A.$$('#sd-where .chip');
    const ROWS = [
      ['Скиллы: use_skill, skill_file', 'use_skill', {}],
      ['Чтение: read_file, search', 'read_file', {}],
      ['Запись: write_file, edit_file', 'write_file', {}],
      ['Копия скилла: skill_copy', 'skill_copy', {}],
      ['Просмотр git в ветке', 'run_command', { branch: true, safe: true }],
      ['Любая другая команда', 'run_command', { branch: true, safe: false }],
      ['Коннектор', 'connector', {}]
    ];
    let role = 'super_admin', local = true;
    const renderModes = () => {
      if (!tbl) return;
      const open = modesFor(role);
      A.clear(tbl);
      tbl.append(A.el('thead', null, A.el('tr', null, A.el('th', { text: 'Вызов' }), D.STUDIO.modes.map(([id, t]) => A.el('th', { class: 'sd-c', text: t })))));
      const tb = A.el('tbody');
      ROWS.forEach(([label, name, extra]) => {
        const tr = A.el('tr', null, A.el('td', { text: label }));
        D.STUDIO.modes.forEach(([id]) => {
          const o = Object.assign({ role, hasTools: true, skills: true, connectors: true, local }, extra);
          const d = !open.includes(id) ? 'off' : policy(id, name, o);
          const out = d === 'off' ? ['недоступен', 'no'] : d === 'deny' ? ['нет', 'no'] : d === 'allow' || autoApproved(id, o) ? ['сразу', 'yes'] : ['карточка', 'ask'];
          tr.append(A.el('td', { class: 'sd-c ' + out[1], text: out[0] }));
        });
        tb.append(tr);
      });
      tbl.append(tb);
      sum.textContent = role === 'admin' ? 'Обычный администратор работает только в «Разговоре» и инструментов не получает: реестр скиллов принадлежит супер-админу, а остальные инструменты дают доступ к файлам и запуску команд.'
        : role === 'dev_admin' ? (local ? 'DevAdmin в режиме «Без подтверждений» и модель внутри своей сети: карточек нет.' : 'Модель вне своей сети: даже в режиме «Без подтверждений» DevAdmin увидит карточку.')
          : 'Режим проверяется по роли при каждом запуске хода. Режим «Без подтверждений» супер-админу недоступен.';
    };
    if (tbl) {
      rBtns.forEach(b => b.addEventListener('click', () => { role = b.dataset.r; A.pressGroup(rBtns, b); renderModes(); }));
      wBtns.forEach(b => b.addEventListener('click', () => { local = b.dataset.w === 'local'; A.pressGroup(wBtns, b); renderModes(); }));
      renderModes();
    }

    
    const acts = A.$('#sd-acts');
    if (acts) {
      const LEVEL = [['admin', 'admin', 'Администратор и выше'], ['super', 'super', 'Только супер-админ'], ['stepup', 'stepup', "[Данные Удалены]SCP"]];
      LEVEL.forEach(([k, , t]) => acts.append(A.el('h4', { text: t }), A.el('div', { class: 'sd-acts' }, D.STUDIO.actions[k].map(n => A.el('code', { text: n })))));
      acts.append(A.el('h4', { text: "[Данные Удалены]SCP" }),
        A.el('ul', null, D.STUDIO.raised.map(([n, why]) => A.el('li', null, A.el('code', { text: n }), ' — ' + why + '.'))));
    }

    
    const lim = A.$('#gd-limits');
    if (lim && D.CHAT_LIMITS) {
      lim.append(A.el('thead', null, A.el('tr', null, A.el('th', { text: 'Поле' }), A.el('th', { class: 'num', text: 'По умолчанию' }), A.el('th', { text: 'Что ограничивает' }))),
        A.el('tbody', null, D.CHAT_LIMITS.map(([k, v, t]) => A.el('tr', null, A.el('td', null, A.el('code', { text: k })), A.el('td', { class: 'num', text: A.fmt(v, 0) }), A.el('td', { text: t })))));
    }
  });
})();
