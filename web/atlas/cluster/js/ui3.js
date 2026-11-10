
Atlas.mod('ui3', () => {
  const A = Atlas, D = window.BFX;
  const rail = A.$('#ui-rail'), info = A.$('#ui-info'), mock = A.$('#ui-mock');
  if (!rail || !D || !D.UI_GROUPS) return;
  const roleBtns = A.$$('#ui-role .chip');
  const themesBox = A.$('#ui-themes'), palIn = A.$('#ui-pal-in'), palList = A.$('#ui-pal-list');
  let role = 'user', tab = 'chat', theme = 'dark';
  const ru = d => d ? d.slice(8, 10) + '.' + d.slice(5, 7) + '.' + d.slice(0, 4) : 'в работе';
  const RANK = { user: 1, admin: 2, super: 3, dev: 3 };
  const visible = vis => vis === 'all' || (vis === 'admin' && RANK[role] >= 2) || (vis === 'super' && RANK[role] >= 3);
  const WHO = { all: 'всем', admin: 'admin, super_admin и DevAdmin', super: 'super_admin и DevAdmin' };
  const MORE = {
    chat: 'Ветки чатов: личные и общие комнаты, режимы, композер. Над чатом — маленькая карта кластера.',
    tasks: 'Личные задачи, очередь и результаты запусков. Администратору здесь же открывается площадка NeuroLaB, когда включён синапс.',
    lab: 'Тот же чат, но в режимах консилиума узлы обмениваются замечаниями кадрами AML; есть сравнение A/B.',
    telemetry: 'Большая живая карта кластера и карточки узлов: память, подкачка, температуры, мощность.',
    models: 'Модели и собственный загрузчик BlackFox: профили GPU, CPU/ОЗУ и mmap с диска, расчёт, запуск, готовность и выгрузка.',
    prompts: 'Системные промпты и настройки узлов, разрешения «Агент ПК» и Dev Mode.',
    cog: 'Допуски моделей к операциям, что сеть видит сейчас, запуск шаблона и живой журнал запроса.',
    sky: 'Облачные агенты, их ключи и лимиты, ящики, журнал отправок, настройки триажа.',
    atlases: 'Атласы нейросети, хаба BlackFox и Jev прямо в хабе.',
    help: 'Встроенная справка: как устроен кластер, руководство Dev Mode.',
    terminal: 'Панель с нейронами и консолью, логи, подключения, статистика, настройки MCP-сервера. В «Разработке»: Студия, схема команды, код и сессии, память, задачи и контекст среды.',
    logs: 'Новые события журнала с пояснением простыми словами.',
    admin: 'Карта сети, подключение устройств, команды узлам на естественном языке через белый список.',
    users: 'Кто подключён, устройство, скорость канала, профиль.',
    settings: 'Интерфейс, узлы, LLM, безопасность. Менять общие настройки может администратор.'
  };
  const ALL = D.UI_GROUPS.flatMap(([g, tabs]) => tabs.map(t => ({ g, id: t[0], name: t[1], sub: t[2], vis: t[3], since: t[4] })));

  const render = () => {
    A.clear(rail);
    D.UI_GROUPS.forEach(([g, tabs]) => {
      const vis = tabs.filter(t => visible(t[3]));
      if (!vis.length) return;                 
      const box = A.el('div', { class: 'ui-grp' }, A.el('p', { class: 'ui-gt', text: g }));
      vis.forEach(t => box.append(A.el('button', { type: 'button', class: 'ui-tab', 'aria-pressed': String(t[0] === tab),
        text: t[1], onclick: () => { tab = t[0]; render(); } })));
      rail.append(box);
    });
    let t = ALL.find(x => x.id === tab);
    if (!t || !visible(t.vis)) { tab = 'chat'; t = ALL[0]; }
    A.$('#ui-title').textContent = t.name;
    A.$('#ui-sub').textContent = t.sub;
    const hidden = ALL.filter(x => !visible(x.vis)).map(x => x.name);
    A.clear(info);
    info.append(A.el('p', { text: MORE[t.id] || '' }),
      A.el('p', { class: 'small' }, A.el('b', { text: 'Видят: ' }), WHO[t.vis] + '. ', A.el('b', { text: 'Появилась: ' }), ru(t.since) + '.'),
      A.el('p', { class: 'small muted', text: hidden.length ? `Скрыто от этой роли: ${hidden.join(', ')}.` : 'Этой роли видны все вкладки.' }));
    renderPal();
  };
  roleBtns.forEach(b => b.addEventListener('click', () => { role = b.dataset.r; A.pressGroup(roleBtns, b); render(); }));

  
  const tBtns = D.THEMES.map(([id, name, bg, ac]) => {
    const b = A.el('button', { type: 'button', class: 'ui-sw', 'aria-pressed': String(id === theme), title: name, 'aria-label': 'Тема: ' + name,
      style: `--bg:${bg};--ac:${ac}` });
    b.addEventListener('click', () => { theme = id; A.pressGroup(tBtns, b); paintTheme(); });
    themesBox.append(b);
    return b;
  });
  const paintTheme = () => {
    const [, name, bg, ac] = D.THEMES.find(t => t[0] === theme);
    mock.style.setProperty('--ui-bg', bg); mock.style.setProperty('--ui-ac', ac);
    mock.classList.toggle('light', theme === 'light');
    mock.setAttribute('aria-label', 'Учебная копия хаба, тема «' + name + '»');
  };

  
  const EX_THREADS = ['Пример: план миграции', 'Пример: обзор логов', 'Пример: test-lab KV-кэш'];
  const items = () => [
    ...ALL.filter(x => visible(x.vis)).map(x => ['Разделы', x.name, x.sub, () => { tab = x.id; render(); }]),
    ...D.PALETTE_CMDS.map(c => ['Команды', c, '', null]),
    ...D.THEMES.map(([id, n]) => ['Команды', 'Тема: ' + n, id === theme ? 'включена сейчас' : '', () => { theme = id; A.pressGroup(tBtns, tBtns[D.THEMES.findIndex(t => t[0] === id)]); paintTheme(); renderPal(); }]),
    ...D.NODES.map(n => ['Узлы', n.name, n.model, null]),
    ...EX_THREADS.map(t => ['Ветки', t, '', null])
  ];
  const renderPal = () => {
    const q = (palIn.value || '').trim().toLowerCase().replace(/ё/g, 'е');
    A.clear(palList);
    let last = '', n = 0;
    items().forEach(([sec, t, s, run]) => {
      if (q && !(t + ' ' + s).toLowerCase().replace(/ё/g, 'е').includes(q)) return;
      if (n >= 9) return;
      if (sec !== last) { palList.append(A.el('li', { class: 'ui-ps', text: sec })); last = sec; }
      palList.append(A.el('li', null, run
        ? A.el('button', { type: 'button', class: 'ui-pi', onclick: run }, A.el('b', { text: t }), s ? ' · ' + s : '')
        : A.el('span', { class: 'ui-pi' }, A.el('b', { text: t }), s ? ' · ' + s : '')));
      n++;
    });
    if (!n) palList.append(A.el('li', { class: 'ui-ps', text: 'ничего не найдено' }));
  };
  palIn.addEventListener('input', renderPal);
  palIn.addEventListener('keydown', e => {
    if (e.key === 'Enter') { const b = A.$('button.ui-pi', palList); if (b) { e.preventDefault(); b.click(); } }
  });

  paintTheme();
  render();
});
