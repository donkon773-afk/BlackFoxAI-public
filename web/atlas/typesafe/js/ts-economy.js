/* Атлас TypeSafe — станции 16–18: экономика и лимиты, API и SDK, карта cookbook-рецептов.
   Расчёты — в ts-math.js (TSMath, покрыты tests/economy.test.js); здесь данные карты рецептов и интерактив.
   Цена и пределы контекста — со страницы docs.typesafe.ai/models (снимок 31.10.2026). Лимиты скорости TypeSafe больше
   не публикует (они у каждой организации свои, см. консоль); по умолчанию стоят последние опубликованные (30.09.2026)
   и подписаны как пример. Цены других моделей вводит читатель. */
(function (root) {
  'use strict';

  /* ---------- данные станции 18 ----------
     25 рецептов из индекса docs.typesafe.ai (снимок 31.10.2026; 30.09 их было 18, добавились 7, три — с изображениями и Box).
     Примитивы — по коду рецепта, пояснение — своими словами по аннотации страницы. station — где в атласе разобран приём
     (число или '06b' для станции Box). section — раздел страницы cookbooks. */
  const E = {};
  E.COOKBOOK_BASE = 'https://docs.typesafe.ai/cookbooks/';
  E.PRIMITIVES = ['Noul', 'Choice', 'Score', 'Box'];
  E.SECTIONS = ['LLM и агенты', 'Классификация', 'Извлечение', 'Поиск и сопоставление', 'Приёмы', 'Изображения'];
  E.COOKBOOKS = [
    { slug: 'consistency_choice_cookbook', section: 'Приёмы', title: 'Самосогласованность: Choice', primitives: ['Choice'], pattern: 'Порог по confidence', station: 10, note: 'К решениям модерации добавляют исход «не уверен» и сравнивают, насколько метки сходятся и какую долю решений удаётся принять автоматически.' },
    { slug: 'consistency_noul_cookbook', section: 'Приёмы', title: 'Самосогласованность: Noul', primitives: ['Noul'], pattern: 'Порог по confidence', station: 10, note: 'Случаи с неуверенной вероятностью уходят на ручную проверку, а сами значения Noul остаются на виду.' },
    { slug: 'parallel_questions', section: 'Приёмы', title: 'Параллельные вопросы', primitives: ['Noul', 'Choice', 'Score'], pattern: 'Fan-out', station: 9, note: '13 вопросов к одной статье одним вызовом; авторы приводят сравнение цены и времени с серией вызовов.' },
    { slug: 'rerank_typesafe', section: 'Поиск и сопоставление', title: 'Переранжирование', primitives: ['Noul'], pattern: 'Один вопрос на пару «запрос — кандидат»', station: 9, note: 'Короткий список от быстрого поиска заново оценивается: по вопросу на каждого кандидата, вызовы независимы.' },
    { slug: 'semantic_find', section: 'Поиск и сопоставление', title: 'Построчный поиск', primitives: ['Choice', 'Noul'], pattern: 'Оценка списка одним вопросом', station: 5, note: 'Choice по идентификаторам строк документа выбирает подходящую; Noul проверяет, есть ли в документе ответ вообще.' },
    { slug: 'autoformat', section: 'Извлечение', title: 'Восстановление структуры', primitives: ['Choice', 'Noul'], pattern: 'Конвейер из двух запросов', station: 12, note: 'Один запрос склеивает разорванные строки, другой относит каждый блок к классу: заголовок, список, код, врезка.' },
    { slug: 'function_calling', section: 'LLM и агенты', title: 'Вызов функций', primitives: ['Choice', 'Noul'], pattern: 'Маршрутизация по намерению', station: 12, note: 'Имя функции и аргументы из закрытых наборов выбираются вопросами с учётом confidence; флаги — да/нет.' },
    { slug: 'skill_suggestion', section: 'LLM и агенты', title: 'Подбор навыка', primitives: ['Choice', 'Noul'], pattern: 'Ранжирование и перепроверка', station: 12, note: 'Из каталога навыков выбирается не более одного: первый запрос ранжирует, второй перепроверяет лучших.' },
    { slug: 'entity_alignment', section: 'Поиск и сопоставление', title: 'Сопоставление сущностей', primitives: ['Score', 'Noul'], pattern: 'Составная оценка', station: 11, note: 'Один Score решает, одна ли это сущность, а вспомогательные Noul показывают, в каких полях пары расходятся.' },
    { slug: 'classifying_rag_passages', section: 'LLM и агенты', title: 'Классификация фрагментов RAG', primitives: ['Noul'], pattern: 'Правила в коде', station: 10, note: 'Каждый найденный фрагмент оценивается вопросами Noul; какие фрагменты дойдут до отвечающей модели, решает код по порогам.' },
    { slug: 'citation_check', section: 'LLM и агенты', title: 'Проверка цитат', primitives: ['Choice'], pattern: 'Один вопрос на проверку', station: 5, note: 'Один Choice решает, подтверждает ли контекст цитаты сделанное утверждение.' },
    { slug: 'llm_guardrails', section: 'LLM и агенты', title: 'Защитные фильтры для LLM', primitives: ['Noul', 'Score'], pattern: 'Fan-out и маршрутизация по порогам', station: 10, note: 'Один запрос проверяет каждое входящее и исходящее сообщение. По вероятностям опасностей и их тяжести код решает: пропустить, проверить, заблокировать или перенаправить.' },
    { slug: 'sde_cascade', section: 'Извлечение', title: 'Каскад извлечения данных', primitives: ['Noul'], pattern: 'Каскад: дешёвая модель, проверка, дорогая', station: 12, note: 'Дешёвая модель извлекает данные, вопросы Noul проверяют каждое поле, и только сомнительное уходит на сильную модель.' },
    { slug: 'date_extraction_cookbook', section: 'Извлечение', title: 'Извлечение дат', primitives: ['Choice'], pattern: 'Части в модели, сборка в коде', station: 5, note: 'Модель называет части даты, а календарную арифметику и проверку делает код; неуверенные случаи идут на проверку человеку.' },
    { slug: 'pre_parsed_value_extraction_cookbook', section: 'Извлечение', title: 'Извлечение готовых значений', primitives: ['Choice', 'Noul'], pattern: 'Кандидаты из кода, выбор в модели', station: 5, note: 'Регулярные выражения находят кандидатов (почта, телефон, сумма), TypeSafe выбирает нужный, код копирует значение дословно.' },
    { slug: 'hierarchical_classification', section: 'Классификация', title: 'Иерархическая классификация', primitives: ['Choice'], pattern: 'Проход по дереву классов', station: 7, note: 'Параллельный лучевой поиск по вероятностям Choice в глубоких иерархиях: патенты, товары, биомедицина, код.' },
    { slug: 'autoresearch_feature_discovery', section: 'Приёмы', title: 'Поиск признаков', primitives: ['Noul', 'Score'], pattern: 'Ответы как числовые признаки', station: 6, note: 'Цикл придумывает вопросы, превращает свободный текст в числа и по ошибкам предсказательной модели (CatBoost) улучшает набор вопросов.' },
    { slug: 'classification_using_confidence', section: 'Классификация', title: 'Классификация по confidence', primitives: ['Choice'], pattern: 'Порог по confidence', station: 10, note: 'Отчёты классифицируют по 75 отраслевым группам, а confidence решает: назвать группу или более широкий раздел над ней.' },
    { slug: 'basic_memory', section: 'LLM и агенты', title: 'Простая память', primitives: ['Noul', 'Choice'], pattern: 'Обёртка вокруг вызова', station: 12, note: 'Noul-«привратник» решает, стоит ли запомнить обращение; сохранённые записи код подкладывает в state следующих вызовов.' },
    { slug: 'twitch_chat_filter', section: 'Классификация', title: 'Фильтр чата Twitch', primitives: ['Choice', 'Noul'], pattern: 'Fan-out и правила в коде', station: 9, note: 'Три вопроса к каждому сообщению (вид, токсичность, спойлер); что скрыть, размыть или выделить, решают правила в коде.' },
    { slug: 'cart_from_primitives', section: 'Извлечение', title: 'Корзина заказа', primitives: ['Choice'], pattern: 'Цикл сужающихся вариантов', station: 7, note: 'Choice по меню находит позиции заказа по одной, затем один запрос на позицию заполняет её поля.' },
    { slug: 'intelliprompter', section: 'Поиск и сопоставление', title: 'Интеллектуальный суфлёр', primitives: ['Score'], pattern: 'Порог по Score', station: 6, note: 'Расшифровка речи оценивается по каждому ещё не раскрытому пункту плана; пункт отмечается, когда Score проходит порог.' },
    { slug: 'reading_scanned_documents', section: 'Изображения', title: 'Скан прививочного сертификата', primitives: ['Noul', 'Box', 'Choice'], pattern: 'Noul + Box, затем текстовая проверка', station: '06b', note: 'Noul — есть ли прививка, Box — где её строка, Choice — год дозы или «нечитаемо»; срок действия проверяется отдельным текстовым запросом.' },
    { slug: 'ocr_confidence_bounding_boxes', section: 'Изображения', title: 'Проверка OCR по рамкам', primitives: ['Box', 'Noul'], pattern: 'Box и проверка по вырезке', station: '06b', note: 'Box находит каждое распознанное значение на фото счёта, Noul сверяет его со страницей и с вырезкой по рамке; при низкой оценке значение идёт на проверку человеку.' },
    { slug: 'feeder_watch', section: 'Изображения', title: 'Журнал камеры у кормушки', primitives: ['Noul', 'Choice', 'Box'], pattern: 'Fan-out по кадрам', station: '06b', note: 'Пять вопросов к каждому кадру, один из них Box; рамки «самой левой/правой» птицы совпали, по названию вида — разошлись.' }
  ];
  E.stationAnchor = c => '#s' + (typeof c.station === 'number' ? String(c.station).padStart(2, '0') : c.station);
  E.cookbookUrl = c => E.COOKBOOK_BASE + c.slug;
  // Фильтр карты: набор примитивов — рецепт подходит, если использует все выбранные; пустой набор — все рецепты.
  E.filterCookbooks = (primitives, list = E.COOKBOOKS) => list.filter(c => (primitives || []).every(p => c.primitives.indexOf(p) >= 0));

  /* Ошибки API (docs.typesafe.ai/api/errors и /images, снимок 31.10.2026): что значит и что делать. */
  E.ERRORS = [
    { code: 400, name: 'Bad Request', meaning: 'тело нарушает правила: не UTF-8 или с BOM, вложенность глубже 64, нечисловое число (NaN, 1e400), битое сжатие; запрос длиннее контекста (max_tokens_exceeded); изображение без заголовка images или отклонённый файл', action: 'исправить запрос; для max_tokens_exceeded — сократить state или изображения', retry: false },
    { code: 401, name: 'Unauthorized', meaning: 'нет ключа или ключ неверный', action: 'проверить заголовок Authorization; повтор не поможет', retry: false },
    { code: 422, name: 'Unprocessable Entity', meaning: 'запрос не прошёл проверку: нет обязательного поля или вопрос собран неверно', action: 'прочитать в теле ответа, какое поле не подошло, исправить запрос (станция 14 ловит это до отправки)', retry: false },
    { code: 429, name: 'Too Many Requests', meaning: 'превышен лимит организации: токенов или запросов в секунду', action: 'подождать и повторить с экспоненциальной паузой; учесть заголовок retry-after, если он есть', retry: true },
    { code: 413, name: 'Payload Too Large', meaning: 'тело больше 32 МиБ или изображение вне пределов размера', action: 'уменьшить или разделить запрос; сжатие предел не поднимает', retry: false },
    { code: 415, name: 'Unsupported Media Type', meaning: 'неподдерживаемое сжатие (Content-Encoding) или несколько слоёв сжатия', action: 'gzip или zstd, один слой', retry: false },
    { code: 529, name: 'Overloaded', meaning: 'сервис временно перегружен', action: 'повторить после короткой паузы, тоже с нарастающей задержкой', retry: true }
  ].sort((a, b) => a.code - b.code);
  E.isRetryable = code => E.ERRORS.some(e => e.code === code && e.retry);

  if (typeof module !== 'undefined' && module.exports) module.exports = E;
  root.TSEconomy = E;

  /* ---------- интерактив (только в браузере) ---------- */
  if (typeof document === 'undefined' || !root.Atlas || !root.TSMath) return;
  const A = root.Atlas, M = root.TSMath;
  const el = A.el;
  const num = (id, label, val, min, step) => el('div', { class: 'ctrl' }, el('label', { for: id }, label), el('input', { type: 'number', id, min, step, value: val }));
  const result = id => el('div', { class: 'tsp-result', id, role: 'status', 'aria-live': 'polite' });
  const g = id => document.getElementById(id);
  const val = id => { const v = g(id).value; return v === '' ? NaN : +v; };
  const bind = (host, fn) => { A.$$('input, select', host).forEach(i => { i.addEventListener('input', fn); i.addEventListener('change', fn); }); fn(); };
  const usd = x => '$' + (x >= 0.01 ? A.fmt(x, 4) : A.fmt(x, 6));
  const safe = fn => { try { return fn(); } catch (e) { return null; } };

  A.mod('ts-economy', () => {
    const host = A.$('#tsp-economy'); if (!host) return;
    host.append(
      el('div', { class: 'ctrls' },
        num('tse-state', 'Токенов в state', 3000, 0, 100),
        num('tse-q', 'Вопросов в запросе', 5, 1, 1),
        num('tse-qt', 'Токенов в одном вопросе', 60, 0, 10),
        num('tse-n', 'Запросов всего', 100000, 1, 1000),
        num('tse-price', 'Цена, $ за 1 млн входных токенов (docs: 0,042)', M.DOCS.pricePerMTok, 0, 0.001)),
      el('label', { class: 'check' }, el('input', { type: 'checkbox', id: 'tse-long' }), 'Длинный контекст (заголовок TypeSafe-Danger-Zone-Long-Context): предел 262 000 токенов'),
      result('tse-out'),
      el('h4', null, 'Сравнение с другой моделью'),
      el('p', { class: 'tsp-small' }, 'Цены другой модели вводите вы — атлас их не подставляет и не хранит. Оставьте поля пустыми, чтобы сравнение не считалось.'),
      el('div', { class: 'ctrls' },
        num('tse-oin', 'Входных токенов на запрос у другой модели', 3300, 0, 100),
        num('tse-oout', 'Выходных токенов на запрос у другой модели', 200, 0, 10),
        num('tse-opin', 'Её цена, $ за 1 млн входных', '', 0, 0.01),
        num('tse-opout', 'Её цена, $ за 1 млн выходных', '', 0, 0.01)),
      result('tse-cmp'),
      el('h4', null, 'Запас до 429'),
      el('p', { class: 'tsp-small' }, 'Лимиты скорости у каждой организации свои: их показывает консоль TypeSafe (console.typesafe.ai/rate-limits), документация чисел больше не публикует. По умолчанию стоят последние опубликованные значения (страница models, 30.09.2026: 100 000 токенов и 40 запросов в секунду) — это пример, впишите свои. Действуют оба лимита сразу, упрётесь в тот, что жёстче.'),
      el('div', { class: 'ctrls' },
        num('tse-conc', 'Запросов одновременно у вашего клиента', 1, 1, 1),
        num('tse-lat', 'Задержка одного вызова, мс (заявление TypeSafe: ≈ 100)', M.DOCS.latencyMs, 1, 10),
        num('tse-lt', 'Лимит, токенов в секунду (пример 30.09)', M.EXAMPLE_LIMITS.tokensPerSec, 1, 1000),
        num('tse-lr', 'Лимит, запросов в секунду (пример 30.09)', M.EXAMPLE_LIMITS.requestsPerSec, 1, 1)),
      result('tse-lim'));

    bind(host, () => {
      const st = val('tse-state'), qn = val('tse-q'), qt = val('tse-qt'), n = val('tse-n'), price = val('tse-price');
      const out = g('tse-out'), cmp = g('tse-cmp'), lim = g('tse-lim');
      const tokens = safe(() => M.requestTokens(st, Array(Math.max(0, Math.round(qn))).fill(qt)));
      if (tokens === null || !(qn >= 1) || !(n >= 1) || !(price >= 0)) { out.textContent = 'Проверьте входные числа: они должны быть неотрицательными, вопросов и запросов — не меньше одного.'; cmp.textContent = ''; lim.textContent = ''; return; }
      const long = !!(g('tse-long') && g('tse-long').checked);
      const fit = M.contextFit(st, Array(Math.round(qn)).fill(qt), long ? M.LONG_CONTEXT : M.DOCS);
      const one = M.inputCostUsd(tokens, price);
      out.innerHTML = `<p>Один запрос ≈ <b>${A.int(tokens)}</b> входных токенов → <b>${usd(one)}</b>; выходные токены бесплатны (заявление TypeSafe). ${A.int(n)} запросов ≈ <b>${usd(one * n)}</b>.</p>
        <p>${fit.fitsTotal && fit.fitsStateAndLongest ? (long ? 'Запрос укладывается в длинный контекст: до 262 000 токенов и на весь запрос, и на state с самым длинным вопросом. Цена та же, но, по словам TypeSafe, такой запрос медленнее и менее точен.' : 'Запрос укладывается в лимиты контекста: 64 000 токенов на запрос и 32 000 на state с самым длинным вопросом.') : `<span class="tsp-warn">Запрос выходит за лимит контекста (${long ? '262 000' : '64 000 на запрос или 32 000 на state + самый длинный вопрос'}) — его придётся сократить${long ? '' : ' или включить длинный контекст'}.</span>`}</p>
        <p class="tsp-small">Это наша оценка; точное число — в поле <code>usage.input_tokens</code> ответа.</p>`;

      const oin = val('tse-oin'), oout = val('tse-oout'), pin = val('tse-opin'), pout = val('tse-opout');
      if ([pin, pout].some(x => !Number.isFinite(x))) cmp.innerHTML = '<p class="tsp-small">Введите обе цены другой модели, чтобы увидеть сравнение.</p>';
      else {
        const c = safe(() => M.compareCostUsd({ tsInputTokens: tokens, tsPricePerMTok: price, otherInputTokens: oin, otherOutputTokens: oout, otherInPricePerMTok: pin, otherOutPricePerMTok: pout }));
        cmp.innerHTML = c ? `<p>TypeSafe: <b>${usd(c.tsUsd)}</b> за запрос. Другая модель по вашим ценам: <b>${usd(c.otherUsd)}</b>${c.ratio ? ` — в <b>${A.fmt(c.ratio >= 1 ? c.ratio : 1 / c.ratio, 1)}</b> раза ${c.ratio >= 1 ? 'дороже' : 'дешевле'}` : ''}.</p>
          <p class="tsp-small">Сравнивается только цена токенов, без качества и без разницы в токенах между моделями. Наше вычисление по введённым вами числам.</p>` : 'Проверьте числа сравнения.';
      }

      const conc = val('tse-conc'), lat = val('tse-lat'), lt = val('tse-lt'), lr = val('tse-lr');
      const h = safe(() => M.rateHeadroom({ tokensPerRequest: tokens, requestsPerSecond: M.throughputRps(conc, lat), tokensPerSec: lt, requestsPerSec: lr }));
      if (!h) { lim.textContent = 'Проверьте числа: они должны быть положительными.'; return; }
      lim.innerHTML = `<p>Ваш клиент отправляет ≈ <b>${A.fmt(M.throughputRps(conc, lat), 1)}</b> запр./с: это ${A.int(h.usedTokensPerSec)} ток./с (${A.fmt(h.tokenShare * 100, 0)} % лимита по токенам) и ${A.fmt(h.usedRequestsPerSec, 1)} запр./с (${A.fmt(h.requestShare * 100, 0)} % лимита по запросам).</p>
        <p>Жёстче лимит по ${h.binding === 'tokens' ? '<b>токенам</b>' : '<b>запросам</b>'}: потолок ≈ ${A.fmt(h.maxRps, 1)} запр./с. ${h.over ? '<span class="tsp-warn">Вы выше потолка — ждите ответы 429 (станция 17: повторы с паузой).</span>' : `Запас ≈ ×${A.fmt(h.headroom, 1)}.`}</p>
        <p class="tsp-small">Окно измерения лимитов в документации не описано, поэтому всплески могут дать 429 и ниже потолка. Нижняя оценка времени на ${A.int(n)} запросов при потолке: ≈ ${A.fmt(M.batchSeconds(n, h.maxRps) / 60, 1)} мин.</p>`;
    });
  });

  A.mod('ts-backoff', () => {
    const host = A.$('#tsp-backoff'); if (!host) return;
    host.append(
      el('div', { class: 'ctrls' },
        num('tsb-base', 'Первая пауза, мс', 500, 1, 50),
        num('tsb-factor', 'Множитель', 2, 1, 0.5),
        num('tsb-cap', 'Потолок паузы, мс', 30000, 1, 1000),
        num('tsb-n', 'Повторов', 5, 0, 1),
        num('tsb-ra', 'retry-after первого ответа, мс (пусто — заголовка нет)', '', 0, 100)),
      result('tsb-out'));
    bind(host, () => {
      const ra = val('tsb-ra');
      const d = safe(() => M.backoffDelaysMs({ baseMs: val('tsb-base'), factor: val('tsb-factor'), capMs: val('tsb-cap'), retries: val('tsb-n'), retryAfterMs: Number.isFinite(ra) ? [ra] : [] }));
      g('tsb-out').innerHTML = d ? `<p>Паузы перед повторами: ${d.map(x => `<b>${A.int(x)}</b> мс`).join(' → ') || 'повторов нет'}. Всего ожидания ≈ ${A.fmt(d.reduce((a, b) => a + b, 0) / 1000, 1)} с.</p>
        <p class="tsp-small">Расписание учебное: TypeSafe пишет только «экспоненциальная пауза» и учёт retry-after, а свои константы не публикует. SDK делают это сами.</p>` : 'Проверьте числа: пауза и потолок положительные, множитель не меньше 1.';
    });
  });

  A.mod('ts-api-code', () => {
    const host = A.$('#tsp-api-code'); if (!host || !root.TypeSafeValidate) return;
    const V = root.TypeSafeValidate;
    const questions = { is_urgent: { type: 'noul', instructions: 'Does this convey urgency?' } };
    const snip = V.snippets('Help! My payouts have been failing for 3 days.', questions, 'jev-latest');
    const sdk = {
      python: 'from typesafe_sdk import Noul, TypeSafeClient\n\nclient = TypeSafeClient()  # ключ из TYPESAFE_API_KEY\nresponse = client.system_one(\n    state="Help! My payouts have been failing for 3 days.",\n    questions={"is_urgent": Noul(instructions="Does this convey urgency?")},\n)\nprint(response.answers["is_urgent"].noul)',
      javascript: 'import { noul, TypeSafeClient } from "@typesafe-ai/sdk"; // Node.js 22+\n\nconst client = new TypeSafeClient(); // ключ из TYPESAFE_API_KEY\nconst response = await client.systemOne({\n  state: "Help! My payouts have been failing for 3 days.",\n  questions: { is_urgent: noul("Does this convey urgency?") },\n});\nconsole.log(response.answers.is_urgent.noul);',
      pyBox: 'from pathlib import Path\n\nfrom typesafe_sdk import Box, Image, Noul, TypeSafeClient  # typesafe-sdk 0.7.5+\n\nwith TypeSafeClient() as client:\n    result = client.system_one(\n        state={"photo": Image(Path("kitchen.jpg"))},\n        questions={\n            "mug_visible": Noul(instructions="Is there a coffee mug in `photo`?"),\n            "mug": Box(instructions="the coffee mug in `photo`"),\n        },\n        model="jev-1.14.0",\n        extra_headers={"TypeSafe-Danger-Zone-Images": "true"},\n    )\n    if result.nouls["mug_visible"].noul >= 0.7:  # рамка есть всегда — сначала проверяем, есть ли кружка\n        print(result.boxes["mug"].box, result.boxes["mug"].confidence)'
    };
    const tabs = [['curl', 'cURL (HTTP)', snip.curl], ['python', 'Python (HTTP)', snip.python], ['javascript', 'JavaScript (HTTP)', snip.javascript], ['py-sdk', 'Python SDK', sdk.python], ['js-sdk', 'JS SDK', sdk.javascript], ['py-box', 'Python SDK: Box и изображение', sdk.pyBox]];
    const pre = el('pre', { class: 'tsp-code', id: 'tsa-code' }, el('code', null, tabs[0][2]));
    const sel = el('select', { id: 'tsa-lang', 'aria-label': 'Язык примера' }, ...tabs.map(t => el('option', { value: t[0] }, t[1])));
    host.append(el('div', { class: 'ctrl' }, el('label', { for: 'tsa-lang' }, 'Вариант'), sel), pre);
    sel.addEventListener('change', () => { const t = tabs.find(x => x[0] === sel.value); pre.textContent = ''; pre.append(el('code', null, t[2])); });
  });

  A.mod('ts-cookbook', () => {
    const host = A.$('#tsp-cookbook'); if (!host) return;
    const chips = E.PRIMITIVES.map(p => el('label', { class: 'check' }, el('input', { type: 'checkbox', id: 'tsc-' + p, value: p }), p));
    host.append(el('div', { class: 'ctrls' }, ...chips), el('div', { id: 'tsc-list' }));
    bind(host, () => {
      const chosen = E.PRIMITIVES.filter(p => g('tsc-' + p).checked);
      const list = E.filterCookbooks(chosen);
      g('tsc-list').innerHTML = `<p class="tsp-small">Рецептов: ${list.length} из ${E.COOKBOOKS.length}${chosen.length ? ' — используют все выбранные примитивы' : ''}.</p>
        <table class="tsp-table"><thead><tr><th>Рецепт</th><th>Примитивы</th><th>Паттерн</th><th>Что делает</th></tr></thead><tbody>${list.map(c =>
          `<tr><td><a href="${E.cookbookUrl(c)}">${c.title}</a><br><span class="tsp-small">${c.section}</span></td><td>${c.primitives.join(', ')}</td><td>${c.pattern} · <a href="${E.stationAnchor(c)}">станция ${E.stationAnchor(c).slice(2)}</a></td><td>${c.note}</td></tr>`).join('')}</tbody></table>`;
    });
  });
})(typeof window !== 'undefined' ? window : globalThis);
