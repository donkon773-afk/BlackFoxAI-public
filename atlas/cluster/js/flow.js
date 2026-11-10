
Atlas.mod('flow', () => {
  const A = Atlas, D = window.BFX;
  const host = A.$('#flow-svg'), stepsBox = A.$('#flow-steps'), textBox = A.$('#flow-text');
  if (!host || !D) return;
  const W = 1180, H = 440;
  const BOX = { user: { x: 20, y: 30, w: 200, h: 84 }, hub: { x: 380, y: 30, w: 300, h: 84 },
    cloud: { x: 980, y: 30, w: 185, h: 84 }, ts: { x: 980, y: 150, w: 185, h: 84 } };
  const NX = { pc: 20, laptop: 255, mac: 490, x1650: 725 };
  D.NODES.forEach(n => { BOX[n.id] = { x: NX[n.id], y: 290, w: 215, h: 124 }; });
  const IDS = D.NODES.map(n => n.id);

  const svg = A.s('svg', { viewBox: `0 0 ${W} ${H}`, class: 'flow', role: 'img', 'aria-label': 'Схема прохождения запроса через хаб и узлы' });
  host.append(svg);
  const gE = A.s('g'), gB = A.s('g'), gP = A.s('g');
  svg.append(gE, gB, gP);

  
  const edges = {};
  const addEdge = (a, b, d) => {
    const p = A.s('path', { d, class: 'fl-edge' });
    gE.append(p);
    edges[a + '>' + b] = { p, len: 0 };
  };
  addEdge('user', 'hub', 'M220,72 H380');
  addEdge('hub', 'cloud', 'M680,62 H980');
  addEdge('hub', 'ts', 'M680,98 C820,98 840,192 980,192');
  IDS.forEach((id, i) => {
    const hx = 420 + i * 74, B = BOX[id], nx = B.x + B.w / 2;
    addEdge('hub', id, `M${hx},114 C${hx},200 ${nx},200 ${nx},290`);
  });
  
  gE.append(A.s('path', { d: 'M380,96 C250,120 110,200 110,290', class: 'fl-same' }));
  gE.append(A.s('text', { x: 196, y: 186, class: 'fl-note', text: 'одна машина' }));

  
  const boxEls = {};
  const mkBox = (id, title, sub) => {
    const B = BOX[id];
    const g = A.s('g', { class: 'fl-box' });
    const r = A.s('rect', { x: B.x, y: B.y, width: B.w, height: B.h, rx: 12 });
    const t = A.s('text', { x: B.x + 14, y: B.y + 26, class: 'fl-t', text: title });
    const s = A.s('text', { x: B.x + 14, y: B.y + 46, class: 'fl-s', text: sub });
    const st = A.s('text', { x: B.x + 14, y: B.y + (id === 'user' || id === 'hub' ? 70 : 72), class: 'fl-st', text: '' });
    const st2 = A.s('text', { x: B.x + 14, y: B.y + 90, class: 'fl-st', text: '' });
    const track = A.s('rect', { x: B.x + 14, y: B.y + B.h - 18, width: B.w - 28, height: 6, rx: 3, class: 'fl-track' });
    const bar = A.s('rect', { x: B.x + 14, y: B.y + B.h - 18, width: 0, height: 6, rx: 3, class: 'fl-bar' });
    const badge = A.s('text', { x: B.x + B.w - 12, y: B.y + 26, 'text-anchor': 'end', class: 'fl-badge', text: '' });
    g.append(r, t, s, st, st2, track, bar, badge);
    if (id === 'user' || id === 'hub') { track.style.display = 'none'; bar.style.display = 'none'; st2.style.display = 'none'; }
    if (id === 'cloud' || id === 'ts') { g.classList.add('ext'); st.setAttribute('y', B.y + 66); st2.style.display = 'none'; }
    gB.append(g);
    boxEls[id] = { g, r, st, st2, bar, B, badge };
  };
  mkBox('user', 'Пользователь', 'браузер или телефон');
  mkBox('hub', 'Хаб · порт 8765', 'маршрутизатор · очередь · ветки');
  mkBox('cloud', 'Облачный агент', 'Sky · API, CLI или ящик');
  mkBox('ts', 'TypeSafe · Jev', 'триаж: нужно ли облако');
  D.NODES.forEach(n => mkBox(n.id, n.name, n.model + (n.experimental ? ' · эксперименты' : '')));

  
  const packets = [];
  for (let i = 0; i < 5; i++) {
    const lab = A.s('text', { x: 0, y: -13, 'text-anchor': 'middle', class: 'fl-pl' });
    const c = A.s('circle', { r: 7, class: 'fl-pk' });
    const g = A.s('g', { style: 'display:none' }, c, lab);
    gP.append(g);
    packets.push({ g, c, lab });
  }
  Object.values(edges).forEach(e => { e.len = e.p.getTotalLength(); });

  
  const modeSel = A.$('#flow-node'), expChk = A.$('#flow-exp'), triSel = A.$('#flow-tri'), triRow = A.$('#flow-tri-row');
  D.NODES.forEach(n => modeSel.append(A.el('option', { value: n.id, text: n.name + (n.enabled ? '' : ' (выключен)') })));
  modeSel.value = 'pc';
  const active = () => D.NODES.filter(n => n.enabled || (n.experimental && expChk.checked)).map(n => n.id);
  const nm = id => D.node(id).short;
  const mv = (from, to, label, c) => ({ from, to, label, c });
  const Q = mv('user', 'hub', 'вопрос', 'srv');
  const Qt = 'Вопрос уходит в хаб: из браузера или с телефона — по HTTPS на порт 8765.';
  const ANS = (label) => ({ t: 'Хаб отдаёт результат в ветку: пользователь видит его сразу, а сообщение сохраняется в истории.', moves: [mv('hub', 'user', label, 'srv')] });

  const SCEN = {
    single: () => {
      const n = modeSel.value;
      return [
        { t: Qt, moves: [Q] },
        { t: `Маршрутизатор строит план «Один узел»: один этап, узел «${nm(n)}». Хаб собирает запрос: системная часть, до ${D.LLM.history} последних ходов ветки и новый вопрос.`, hub: 'план: 1 этап' },
        { t: 'Запрос уходит на LLM-сервер узла в формате OpenAI (/v1/chat/completions). При контуре — через порт узла 8768 и прокси агента к 127.0.0.1.', moves: [mv('hub', n, 'промпт', 'inf')] },
        { t: `Узел читает промпт целиком (prefill), потом пишет ответ по токену (decode), не больше ${D.LLM.max_tokens} токенов.`, work: [[n, 'prefill → decode', 'inf']] },
        { t: 'Токены идут стримом. Хаб не перерисовывает ответ на каждый токен, а обновляет сообщение каждые 0,15–0,3 с.', moves: [mv(n, 'hub', 'токены', 'ext')] },
        ANS('ответ')
      ];
    },
    all: () => {
      const ns = active();
      return [
        { t: Qt, moves: [Q] },
        { t: `План «Все узлы»: один этап, в нём все включённые узлы (${ns.map(nm).join(', ')}). Внутри этапа они работают параллельно.`, hub: `план: ${ns.length} узла в этапе` },
        { t: 'Каждый узел получает один и тот же запрос.', moves: ns.map(n => mv('hub', n, 'промпт', 'inf')) },
        { t: 'Узлы генерируют независимо, каждый со своей скоростью.', work: ns.map(n => [n, 'ответ', 'inf']) },
        { t: 'Ответы приходят стримом по мере готовности. Полный результат будет, когда закончит самый медленный узел.', moves: ns.map(n => mv(n, 'hub', 'токены', 'ext')) },
        ANS('ответы рядом')
      ];
    },
    pipeline: () => {
      const ph = [{ t: Qt, moves: [Q] },
        { t: `План «Конвейер» из конфигурации: ${D.PIPELINE.length} этапа (${D.PIPELINE.map(nm).join(' → ')}). Этапы идут по очереди.`, hub: `план: ${D.PIPELINE.length} этапа` }];
      D.PIPELINE.forEach((n, i) => {
        ph.push({ t: i === 0 ? 'Этап 1: вопрос уходит на узел первого этапа со своей инструкцией этапа.'
          : `Этап ${i + 1}: вопрос и ответы этапов 1–${i} уходят на узел этапа ${i + 1}: контекст «все прошлые ответы».`, moves: [mv('hub', n, i ? `вопрос + ${i} отв.` : 'этап 1', 'inf')] });
        ph.push({ t: `Этап ${i + 1} генерирует. Остальные узлы ждут: общее время конвейера — сумма этапов.`, work: [[n, `этап ${i + 1}`, 'inf']] });
        ph.push({ t: `Результат этапа ${i + 1} возвращается в хаб и становится контекстом для следующего.`, moves: [mv(n, 'hub', `итог ${i + 1}`, 'ext')] });
      });
      ph.push(ANS('итог + этапы'));
      return ph;
    },
    hybrid: () => {
      const s1 = ['pc', 'mac'], s2 = ['laptop'];
      return [
        { t: Qt, moves: [Q] },
        { t: 'План «Гибрид» хранится в ветке. Здесь пример плана из двух этапов: сначала ПК и MacBook параллельно, затем ноутбук сводит их ответы.', hub: 'план ветки: 2 этапа' },
        { t: 'Этап 1: узлы этапа получают вопрос одновременно.', moves: s1.map(n => mv('hub', n, 'этап 1', 'inf')) },
        { t: 'Узлы этапа 1 работают параллельно, этап заканчивается с последним из них.', work: s1.map(n => [n, 'этап 1', 'inf']) },
        { t: 'Ответы этапа 1 возвращаются в хаб.', moves: s1.map(n => mv(n, 'hub', 'итог 1', 'ext')) },
        { t: 'Этап 2 получает вопрос и оба ответа этапа 1.', moves: s2.map(n => mv('hub', n, 'вопрос + 2 отв.', 'inf')) },
        { t: 'Этап 2 генерирует.', work: s2.map(n => [n, 'этап 2', 'inf']) },
        { t: 'Итог второго этапа возвращается в хаб.', moves: s2.map(n => mv(n, 'hub', 'итог 2', 'ext')) },
        ANS('итог + этапы')
      ];
    },
    council: () => council(false),
    lab: () => council(true),
    pipeline_aml: () => {
      const st = D.PIPELINE;
      const ph = [{ t: Qt, moves: [Q] },
        { t: `Конвейер с обменом AML: план ветки из ${st.length} этапов (${st.map(nm).join(' → ')}). В каждом этапе ровно один узел.`, hub: 'план: обмен AML' }];
      st.forEach((n, i) => {
        const last = i === st.length - 1;
        ph.push({ t: i === 0 ? 'Этап 1 получает вопрос и указание ответить не человеку, а одним JSON {"f":"…","n":"…"} до 1000 символов: факты и следующий шаг.'
          : last ? 'Последний этап получает только записку предыдущего этапа и отвечает человеку обычным текстом.'
            : `Этап ${i + 1} получает только записку этапа ${i}: поля f и n. Полный кадр с маршрутом и временем остаётся в хабе.`,
          moves: [mv('hub', n, i === 0 ? 'вопрос' : 'записка f, n', i === 0 ? 'inf' : 'mem')] });
        ph.push({ t: last ? 'Последний этап пишет ответ.' : `Этап ${i + 1} пишет короткую записку — не больше 384 токенов.`, work: [[n, last ? 'ответ' : 'JSON {f, n}', last ? 'inf' : 'mem']] });
        ph.push(last ? { t: 'Ответ возвращается в хаб.', moves: [mv(n, 'hub', 'ответ', 'ext')] }
          : { t: 'Хаб берёт только начальный правильный объект {"f","n"} и отбрасывает текст после него. Из записки он собирает кадр AML/2 HANDOFF и проверяет его обратным разбором. Неверный формат или превышение лимита останавливает конвейер.',
            moves: [mv(n, 'hub', 'HANDOFF', 'mem')], hub: 'кадр HANDOFF проверен' });
      });
      ph.push(ANS('ответ + метрики этапов'));
      return ph;
    },
    sky_fast: () => {
      const n = modeSel.value, tri = triSel.value;
      const ph = [{ t: Qt, moves: [Q] },
        { t: "[Данные Удалены]SCP", hub: 'Sky · выбираю исполнителя' }];
      if (tri !== 'off') {
        ph.push({ t: 'Триаж включён. Хаб отправляет в TypeSafe тот же очищенный текст и три вопроса: нужны ли свежие факты, нужно ли долгое рассуждение и какой это вид работы.', moves: [mv('hub', 'ts', '3 вопроса', 'train')] });
        ph.push({ t: 'Jev отвечает вероятностями.', work: [['ts', 'вероятности', 'train']] });
        ph.push({ t: tri === 'local' ? 'Оба ответа — «нет» (не больше 0,3). Таблица в коде решает выполнить задачу на своём узле.' : 'Хотя бы один ответ — «да» (не меньше 0,7) или «не решено». Таблица в коде оставляет облако и выбирает вид работы.',
          moves: [mv('ts', 'hub', tri === 'local' ? 'локально' : 'облако', 'train')], hub: tri === 'local' ? 'маршрут: свой узел' : 'маршрут: облако' });
      }
      if (tri === 'local') {
        ph.push({ t: `Задача уходит на узел «${nm(n)}» как обычный запрос.`, moves: [mv('hub', n, 'задача', 'inf')] });
        ph.push({ t: 'Узел пишет ответ.', work: [[n, 'ответ', 'inf']] });
        ph.push({ t: 'Ответ возвращается в хаб.', moves: [mv(n, 'hub', 'ответ', 'ext')] });
      } else {
        ph.push({ t: 'Задача уходит первому готовому облачному агенту по приоритету. Если включено подтверждение, она сначала ждёт решения администратора.', moves: [mv('hub', 'cloud', 'задача', 'train')] });
        ph.push({ t: 'Облачный агент решает задачу целиком.', work: [['cloud', 'решение', 'train']] });
        ph.push({ t: 'Готовый ответ возвращается без пересказа другой моделью. Если агент не ответил, хаб пробует следующего, а без облака выполняет задачу на своём узле.', moves: [mv('cloud', 'hub', 'ответ', 'train')] });
      }
      ph.push(ANS('ответ Sky'));
      return ph;
    },
    sky_model: () => {
      const n = modeSel.value, others = active().filter(k => k !== n).slice(0, 1);
      return [
        { t: Qt, moves: [Q] },
        { t: `Режим Sky с планом: узел-диспетчер «${nm(n)}» получает задачу и список исполнителей — свои узлы на связи и облачных агентов.`, moves: [mv('hub', n, 'составь план', 'inf')] },
        { t: 'Диспетчер пишет план в JSON: не больше 1024 токенов, без размышлений, ожидание сети — до 20 секунд.', work: [[n, 'план JSON', 'srv']] },
        { t: 'План возвращается в хаб. Если его не удалось разобрать, задача целиком уходит одному исполнителю.', moves: [mv(n, 'hub', 'план', 'ext')], hub: 'Sky · подзадачи' },
        { t: 'Подзадачи расходятся одновременно: облачные — агентам, локальные — узлам.', moves: [mv('hub', 'cloud', 'подзадача', 'train'), ...others.map(k => mv('hub', k, 'подзадача', 'inf'))] },
        { t: 'Исполнители работают параллельно.', work: [['cloud', 'подзадача', 'train'], ...others.map(k => [k, 'подзадача', 'inf'])] },
        { t: 'Результаты подзадач возвращаются в хаб.', moves: [mv('cloud', 'hub', 'результат', 'train'), ...others.map(k => mv(k, 'hub', 'результат', 'ext'))] },
        { t: 'Итог собирает диспетчер. Можно настроить и сборку облачным агентом, но тогда это тоже отправка, которая ждёт подтверждения.', moves: [mv('hub', n, 'результаты', 'inf')] },
        { t: 'Диспетчер пишет общий ответ.', work: [[n, 'итог', 'srv']] },
        { t: 'Итог возвращается в хаб.', moves: [mv(n, 'hub', 'итог', 'ext')] },
        ANS('итог Sky')
      ];
    },
    cognet: () => [
      { t: 'Администратор на вкладке «Сеть» запускает шаблон kv_fit с числами модели. Это не чат: у сети свой запрос, своя очередь и своё хранилище.', moves: [mv('user', 'hub', 'kv_fit', 'train')] },
      { t: 'Диспетчер сети выдаёт задачу S1 (формулу KV-кэша) ноутбуку. В прогоне 4 ноутбук был недоступен: проверка соединения заняла 3 с, и узел пометили нездоровым.', moves: [mv('hub', 'laptop', 'S1', 'train')] },
      { t: 'Аренда переходит к MacBook. Модель составляет формулу размера KV-кэша — только множители, без вычислений.', moves: [mv('hub', 'mac', 'S1', 'train')] },
      { t: 'MacBook составляет формулу (в прогоне 4 — около 75 с).', work: [['mac', 'S1 · формула', 'train']] },
      { t: 'Формула возвращается в хаб, и её принимает программа: проверяет, что взяты KV-головы, множитель 2 и размер элемента.', moves: [mv('mac', 'hub', 'формула', 'train')], hub: 'S1 принята программой' },
      { t: 'Задачи C1 и S2 решает калькулятор внутри хаба: размер KV-кэша, общий объём и запас.', hub: 'C1, S2 — калькулятор' },
      { t: 'Задача I1: MacBook пишет вывод для человека и берёт числа только из C1 и S2.', moves: [mv('hub', 'mac', 'I1', 'train')] },
      { t: 'MacBook пишет вывод.', work: [['mac', 'I1 · вывод', 'train']] },
      { t: 'Вывод возвращается в хаб.', moves: [mv('mac', 'hub', 'вывод', 'train')] },
      { t: 'Проверку вывода получает модель с другим отпечатком — на ПК с RTX 3060.', moves: [mv('hub', 'pc', 'проверить I1', 'train')] },
      { t: 'ПК проверяет вывод (в прогоне 4 — около 40 с).', work: [['pc', 'проверка', 'train']] },
      { t: 'Проверяющий вернул pass, и I1 принята. Запрос завершён со статусом completed: 6 вызовов, 149 с.', moves: [mv('pc', 'hub', 'pass', 'train')], hub: 'completed' },
      { t: 'Результат и журнал событий видны на вкладке «Сеть».', moves: [mv('hub', 'user', 'итог + журнал', 'srv')] }
    ]
  };

  const council = aml => {
    const ns = active(), mod = modeSel.value;
    const ph = [
      { t: Qt, moves: [Q] },
      { t: `${aml ? 'test-lab' : 'Консилиум'}: участники — ${ns.map(nm).join(', ')}; модератор — «${nm(mod)}». Черновики получают метки D1…D${ns.length}.`, hub: aml ? 'test-lab: черновики' : 'консилиум: черновики' },
      { t: 'Все участники получают вопрос одновременно.', moves: ns.map(n => mv('hub', n, 'вопрос', 'inf')) },
      { t: 'Каждый пишет свой черновик ответа параллельно с остальными.', work: ns.map((n, i) => [n, 'черновик D' + (i + 1), 'inf']) },
      { t: 'Черновики возвращаются в хаб.', moves: ns.map((n, i) => mv(n, 'hub', 'D' + (i + 1), 'ext')) },
      { t: aml ? 'Раунд замечаний: каждый участник видит все черновики и должен ответить только строками AML по чужим черновикам.' : 'Раунд замечаний: каждый участник получает все черновики (свой помечен) и пишет критику.',
        moves: ns.map(n => mv('hub', n, 'все черновики', 'inf')) },
      aml
        ? { t: `Модель пишет только полезную нагрузку: *ACC:#D2 или *REJ:#D3|rs:FACT и строки SUM и NXT. Не больше ${D.LAB.frame_max_tokens} токенов, размышления выключены.`, work: ns.map(n => [n, '*ACC / *REJ, SUM', 'mem']) }
        : { t: `Замечания прозой: с чем не согласен, что упущено, что взять в итог. Не больше ${D.COUNCIL.critique_max_tokens} токенов.`, work: ns.map(n => [n, 'замечания прозой', 'inf']) },
      { t: aml ? 'Строки AML возвращаются в хаб.' : 'Замечания возвращаются в хаб.', moves: ns.map(n => mv(n, 'hub', aml ? 'строки AML' : 'замечания', aml ? 'mem' : 'ext')) }
    ];
    if (aml) ph.push({ t: `Хаб разбирает строки и сам ставит конверт кадра: сессия, отправитель → получатель, номер, время, TTL ${D.LAB.ttl_ms / 1000} с. Кадр, который кодек не собрал, невалиден: ${D.LAB.retries} повтор, потом замечания прозой.`, hub: 'сборка кадров RES + HANDOFF' });
    ph.push({ t: aml ? 'Модератор получает черновики и сами кадры AML/2 с короткой легендой формата.' : 'Модератор получает черновики и замечания.',
      moves: [mv('hub', mod, aml ? 'черновики + кадры' : 'черновики + замечания', aml ? 'mem' : 'inf')] });
    ph.push({ t: 'Модератор пишет один окончательный ответ: объединяет сильные стороны черновиков и исправляет ошибки из замечаний.', work: [[mod, 'итог', 'srv']] });
    ph.push({ t: 'Итог возвращается в хаб.', moves: [mv(mod, 'hub', 'итог', 'ext')] });
    ph.push(ANS(aml ? 'итог · test-lab' : 'итог консилиума'));
    return ph;
  };

  
  let mode = 'single', phases = [], idx = 0, t = 0, speed = 1;
  const DUR = ph => ph.work ? 2.0 : ph.hub ? 1.7 : 1.5;
  const build = () => {
    phases = SCEN[mode]();
    idx = 0; t = 0;
    A.clear(stepsBox);
    phases.forEach((ph, i) => {
      const li = A.el('li', null, A.el('button', { type: 'button', class: 'fl-step', text: ph.t, onclick: () => { idx = i; t = 0; draw(); } }));
      stepsBox.append(li);
    });
    const mod = mode === 'council' || mode === 'lab', one = mode === 'single', sky = mode === 'sky_fast' || mode === 'sky_model';
    A.$('#flow-node-l').textContent = one ? 'Узел для режима «Один узел»' : mod ? 'Модератор' : sky ? (mode === 'sky_model' ? 'Узел-диспетчер' : 'Свой узел, если облако не нужно') : 'Узел (для «Один узел», модератора и Sky)';
    modeSel.disabled = !(one || mod || sky);
    if (triRow) triRow.hidden = mode !== 'sky_fast';
    draw();
  };
  const draw = () => {
    const ph = phases[idx];
    const k = A.clamp(t / DUR(ph), 0, 1);
    
    Object.entries(boxEls).forEach(([id, b]) => {
      const n = D.node(id);
      const off = n && !(n.enabled || (n.experimental && expChk.checked));
      b.g.classList.toggle('off', !!off);
      b.g.classList.remove('on');
      b.g.style.removeProperty('--c');
      b.st.textContent = off ? 'выключен' : '';
      b.st2.textContent = '';
      b.bar.setAttribute('width', 0);
      b.badge.textContent = (id === modeSel.value && (mode === 'council' || mode === 'lab')) ? 'модератор' : (id === modeSel.value && mode === 'sky_model') ? 'диспетчер' : '';
      if (id === 'cloud' || id === 'ts') b.g.classList.toggle('idle', !(mode === 'sky_fast' || mode === 'sky_model') || (id === 'ts' && (mode !== 'sky_fast' || triSel.value === 'off')));
    });
    (ph.work || []).forEach(([id, label, c]) => {
      const b = boxEls[id];
      b.g.classList.add('on'); b.g.style.setProperty('--c', `var(--${c})`);
      b.st.textContent = label;
      b.st2.textContent = 'генерация…';
      b.bar.setAttribute('width', ((b.B.w - 28) * k).toFixed(1));
    });
    if (ph.hub) {
      const b = boxEls.hub;
      b.g.classList.add('on'); b.g.style.setProperty('--c', 'var(--srv)');
      b.st.textContent = ph.hub;
    }
    
    packets.forEach(p => { p.g.style.display = 'none'; });
    (ph.moves || []).forEach((m, i) => {
      const p = packets[i]; if (!p) return;
      const fwd = edges[m.from + '>' + m.to], back = edges[m.to + '>' + m.from];
      const e = fwd || back; if (!e) return;
      const f = A.ease(k);
      const pt = e.p.getPointAtLength((fwd ? f : 1 - f) * e.len);
      p.g.style.display = '';
      p.g.setAttribute('transform', `translate(${pt.x.toFixed(1)},${pt.y.toFixed(1)})`);
      p.c.style.fill = `var(--${m.c})`;
      p.lab.textContent = m.label;
      p.lab.style.fill = `var(--${m.c})`;
    });
    A.$$('.fl-step', stepsBox).forEach((b, i) => b.setAttribute('aria-current', String(i === idx)));
    textBox.textContent = `Шаг ${idx + 1} из ${phases.length}. ${ph.t}`;
  };
  const loop = A.loop(host, dt => {
    t += dt * speed;
    if (t >= DUR(phases[idx]) + (idx === phases.length - 1 ? 1.2 : 0.25)) { idx = (idx + 1) % phases.length; t = 0; }
    draw();
  }, { autostart: !A.reduced });
  const playBtn = A.$('#flow-play');
  const setPlay = on => { playBtn.textContent = on ? '❚❚ Пауза' : '▶ Смотреть'; playBtn.setAttribute('aria-pressed', String(on)); };
  setPlay(loop.running);
  playBtn.addEventListener('click', () => setPlay(loop.toggle()));
  A.$('#flow-next').addEventListener('click', () => { loop.stop(); setPlay(false); idx = (idx + 1) % phases.length; t = DUR(phases[idx]) * 0.999; draw(); });
  A.$('#flow-restart').addEventListener('click', () => { idx = 0; t = 0; draw(); });
  A.$('#flow-speed').addEventListener('change', e => { speed = parseFloat(e.target.value); });
  const modeBtns = A.$$('#flow-modes .chip');
  modeBtns.forEach(b => b.addEventListener('click', () => { A.pressGroup(modeBtns, b); mode = b.dataset.m; build(); }));
  modeSel.addEventListener('change', build);
  expChk.addEventListener('change', build);
  if (triSel) triSel.addEventListener('change', build);
  A.onTheme(draw);
  build();
});
