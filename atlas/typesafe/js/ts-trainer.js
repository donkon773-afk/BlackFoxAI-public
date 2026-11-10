/* UI станции 14. Проверка, предпросмотр и генерация примеров без сетевого вызова. */
(function () {
  'use strict';
  const api = window.TypeSafeValidate;
  const $ = (id) => document.getElementById(id);
  const stateEl = $('ts-state');
  if (!api || !stateEl) return;
  const questionEl = $('ts-questions');
  const messages = $('ts-validation');
  const preview = $('ts-question-preview');
  const code = $('ts-code-preview');
  const assetsEl = $('ts-assets');
  const longEl = $('ts-long-context');
  let lastSnippets = null;
  let lastNeedsImages = false;

  function getState() {
    if ($('ts-state-mode').value === 'text') return stateEl.value;
    return JSON.parse(stateEl.value);
  }
  // Изображения (assets) и long context — необязательные части запроса; пустое поле = их нет.
  const getAssets = () => (assetsEl ? assetsEl.value : '');
  const options = () => ({ assets: getAssets(), model: $('ts-model').value.trim() || 'jev-latest', longContext: !!(longEl && longEl.checked) });

  function renderValidation(result) {
    messages.replaceChildren();
    const heading = document.createElement('p');
    heading.className = result.valid ? 'ts-result' : 'ts-error';
    heading.textContent = result.valid ? 'Структура прошла локальную проверку.' : `Найдены ошибки (${result.errors.length}).`;
    messages.append(heading);
    [...result.errors.map(text => ({ kind: 'error', text })), ...result.warnings.map(text => ({ kind: 'warning', text }))].forEach(item => {
      const line = document.createElement('p');
      line.className = item.kind === 'error' ? 'ts-error' : 'ts-caption ts-warning';
      line.textContent = item.text;
      messages.append(line);
    });
    api.lint(questionEl.value).forEach(item => {
      const line = document.createElement('p');
      line.className = 'ts-caption ts-warning';
      line.textContent = `${item.severity === 'hint' ? 'Совет. ' : ''}${item.key ? `«${item.key}»: ` : ''}${item.message}`;
      messages.append(line);
    });
    const estimate = document.createElement('p');
    estimate.className = 'ts-caption';
    estimate.textContent = `Ориентир: state ${result.estimate.state.toLocaleString('ru-RU')} · questions ${result.estimate.questions.toLocaleString('ru-RU')} · вместе ≈ ${result.estimate.combined.toLocaleString('ru-RU')} токенов.`;
    messages.append(estimate);
  }

  function renderPreview(questions) {
    preview.replaceChildren();
    Object.entries(questions).forEach(([key, question]) => {
      const row = document.createElement('div');
      row.className = 'ts-preview-row';
      const title = document.createElement('strong');
      title.textContent = `${key} · ${String(question.type || 'тип не задан')}`;
      const instruction = document.createElement('span');
      const text = question.instructions == null ? '' : typeof question.instructions === 'string' ? question.instructions : JSON.stringify(question.instructions);
      instruction.textContent = text || 'Инструкция не задана';
      if (question.type === 'box') instruction.textContent += ' → ответ: рамка top/bottom/left/right (доли изображения) и confidence';
      row.append(title, instruction);
      preview.append(row);
    });
    if (!Object.keys(questions).length) preview.textContent = 'Добавьте вопрос для предпросмотра.';
  }

  function refresh() {
    try {
      const state = getState();
      const questions = JSON.parse(questionEl.value);
      const opts = options();
      const result = api.validate(state, questionEl.value, $('ts-state-mode').value, opts);
      renderValidation(result);
      renderPreview(questions);
      lastNeedsImages = result.needsImages;
      lastSnippets = result.valid ? api.snippets(state, questions, opts.model, opts) : null;
      updateCode();
      return result.valid;
    } catch (error) {
      messages.textContent = `Не удалось разобрать редактор: ${error.message}`;
      preview.replaceChildren();
      code.textContent = '';
      lastSnippets = null;
      return false;
    }
  }

  function updateCode() {
    if (lastSnippets) code.textContent = lastSnippets[$('ts-code-language').value] || '';
  }

  $('ts-validate').addEventListener('click', refresh);
  ['input', 'change'].forEach(eventName => {
    stateEl.addEventListener(eventName, refresh);
    questionEl.addEventListener(eventName, refresh);
    $('ts-state-mode').addEventListener(eventName, () => { stateEl.setAttribute('aria-label', `State ${$('ts-state-mode').value}`); refresh(); });
    $('ts-model').addEventListener(eventName, refresh);
    if (assetsEl) assetsEl.addEventListener(eventName, refresh);
    if (longEl) longEl.addEventListener(eventName, refresh);
  });
  $('ts-code-language').addEventListener('change', updateCode);
  $('ts-format-questions').addEventListener('click', () => {
    try { questionEl.value = JSON.stringify(JSON.parse(questionEl.value), null, 2); refresh(); }
    catch (error) { messages.textContent = `Questions: некорректный JSON (${error.message})`; }
  });
  document.querySelectorAll('[data-add-question]').forEach(button => button.addEventListener('click', () => {
    try {
      const questions = JSON.parse(questionEl.value);
      const type = button.dataset.addQuestion;
      const base = { type, instructions: 'Replace with one clear, atomic question.' };
      if (type === 'noul') base.criteria = { true: 'Define when the statement is true.', false: 'Define when the statement is false.' };
      if (type === 'choice') base.criteria = { option_a: 'First option', option_b: 'Second option' };
      if (type === 'score') base.criteria = ['Low', 'Medium', 'High'];
      // Box: только type и instructions — что найти и на каком изображении; criteria у Box нет.
      if (type === 'box') base.instructions = 'Replace with the one thing to find in `photo`';
      let key = type === 'choice' ? 'choice_question' : `${type}_question`;
      let suffix = 2;
      while (Object.hasOwn(questions, key)) key = `${type}_question_${suffix++}`;
      questions[key] = base;
      questionEl.value = JSON.stringify(questions, null, 2);
      refresh();
    } catch (error) { messages.textContent = `Сначала исправьте Questions JSON: ${error.message}`; }
  }));
  $('ts-copy-code').addEventListener('click', async () => {
    if (!lastSnippets) return;
    try {
      await navigator.clipboard.writeText(code.textContent);
      $('ts-copy-code').textContent = 'Скопировано';
      setTimeout(() => { $('ts-copy-code').textContent = 'Копировать код'; }, 1400);
    } catch (_) { messages.textContent = 'Браузер не разрешил копирование. Выделите код и скопируйте его вручную.'; }
  });

  const examples = window.TypeSafeExamples;
  const exampleSelect = $('ts-example-select');
  const responseBox = $('ts-response');
  const sourceBox = $('ts-example-source');
  const liveStatus = $('ts-live-status');
  const proxyBase = 'http://127.0.0.1:8791';
  const localFileMode = location.protocol === 'file:';
  if (!localFileMode) {
    $('ts-live-controls').hidden = true;
    $('ts-published-offline').hidden = false;
  }
  const money = new Intl.NumberFormat('ru-RU', { style: 'currency', currency: 'USD', maximumSignificantDigits: 4 });
  const SVG = 'http://www.w3.org/2000/svg';
  const svgEl = (tag, attrs) => { const e = document.createElementNS(SVG, tag); Object.entries(attrs).forEach(([k, v]) => e.setAttribute(k, String(v))); return e; };
  const EDGE_NAMES = ['top', 'bottom', 'left', 'right'];

  // Ответ Box: четыре края долями изображения. Рисуем рамку в условном кадре 4:3 — размеров изображения ответ не сообщает.
  function boxView(box, key) {
    const out = [];
    const valid = box && typeof box === 'object' && EDGE_NAMES.every(k => Number.isFinite(box[k]) && box[k] >= 0 && box[k] <= 1) && box.left < box.right && box.top < box.bottom;
    const p = document.createElement('p');
    p.textContent = valid ? `Рамка: top ${box.top} · bottom ${box.bottom} · left ${box.left} · right ${box.right} (доли высоты и ширины от левого верхнего угла)` : `Рамка не по схеме: ${JSON.stringify(box)}`;
    out.push(p);
    if (!valid) return out;
    const W = 240, H = 180;
    const svg = svgEl('svg', { viewBox: `0 0 ${W} ${H}`, class: 'ts-box-mini', role: 'img', 'aria-label': `Рамка «${key}»: слева ${box.left}, справа ${box.right}, сверху ${box.top}, снизу ${box.bottom}` });
    svg.append(svgEl('rect', { x: 0.5, y: 0.5, width: W - 1, height: H - 1, class: 'ts-box-frame' }));
    svg.append(svgEl('rect', { x: box.left * W, y: box.top * H, width: (box.right - box.left) * W, height: (box.bottom - box.top) * H, class: 'ts-box-rect' }));
    out.push(svg);
    const cap = document.createElement('p'); cap.className = 'ts-caption';
    cap.textContent = 'Кадр условный (4:3): чтобы получить пиксели, умножьте left/right на ширину, top/bottom на высоту своего изображения (станция 06b).';
    out.push(cap);
    return out;
  }

  function renderAnswer(response, source) {
    responseBox.replaceChildren();
    if (!response || typeof response !== 'object' || Array.isArray(response)) {
      responseBox.textContent = 'Ответ не является объектом JSON.';
      return;
    }
    const model = document.createElement('p');
    model.textContent = `Модель: ${String(response.model || 'не указана')}`;
    responseBox.append(model);
    if (response.answers && typeof response.answers === 'object' && !Array.isArray(response.answers)) {
      Object.entries(response.answers).forEach(([key, answer]) => {
        const card = document.createElement('article');
        card.className = 'ts-answer-card';
        const title = document.createElement('h4');
        if (!answer || typeof answer !== 'object' || Array.isArray(answer)) {
          title.textContent = `${key} · некорректный формат ответа`;
          card.append(title);
          responseBox.append(card);
          return;
        }
        title.textContent = `${key} · ${String(answer.type || 'тип не указан')}`;
        card.append(title);
        if (Object.hasOwn(answer, 'noul')) {
          const p = document.createElement('p'); p.textContent = `Noul: ${String(answer.noul)}`; card.append(p);
        }
        if (Object.hasOwn(answer, 'choice')) {
          const p = document.createElement('p'); p.textContent = `Выбор: ${String(answer.choice)}`; card.append(p);
        }
        if (Object.hasOwn(answer, 'score')) {
          const p = document.createElement('p'); p.textContent = `Score: ${String(answer.score)}`; card.append(p);
        }
        if (answer.legend && typeof answer.legend === 'object') {
          const p = document.createElement('p'); p.textContent = `Legend: ${JSON.stringify(answer.legend)}`; card.append(p);
        }
        if (Object.hasOwn(answer, 'box')) card.append(...boxView(answer.box, key));
        if (Number.isFinite(answer.confidence)) {
          const p = document.createElement('p'); p.textContent = `Confidence: ${answer.confidence}`; card.append(p);
        } else if (answer.type === 'box' && answer.confidence === null) {
          const p = document.createElement('p'); p.textContent = 'Confidence: null — модель не сообщила уверенность (API это допускает для Box).'; card.append(p);
        }
        if (answer.probabilities && typeof answer.probabilities === 'object') {
          const list = document.createElement('div'); list.className = 'ts-probabilities';
          Object.entries(answer.probabilities).forEach(([label, value]) => {
            const row = document.createElement('div'); row.className = 'ts-probability';
            const name = document.createElement('span'); name.textContent = label;
            const meter = document.createElement('meter'); meter.min = 0; meter.max = 1; meter.value = Number.isFinite(value) ? Math.max(0, Math.min(1, value)) : 0; meter.setAttribute('aria-label', `${label}: ${String(value)}`);
            const amount = document.createElement('span'); amount.textContent = String(value);
            row.append(name, meter, amount); list.append(row);
          });
          card.append(list);
        }
        responseBox.append(card);
      });
    }
    if (response.usage && typeof response.usage === 'object') {
      const usage = document.createElement('p');
      const input = Number(response.usage.input_tokens);
      const output = Number(response.usage.output_tokens);
      usage.textContent = `Usage: вход ${Number.isFinite(input) ? input : '—'} токенов · выход ${Number.isFinite(output) ? output : '—'} токенов`;
      if (Number.isFinite(input)) usage.textContent += ` · оценка по опубликованной ставке $42/млрд входных токенов: ${money.format(input * 42 / 1_000_000_000)}`;
      responseBox.append(usage);
      if (Number.isFinite(input)) {
        const rate = document.createElement('p'); rate.className = 'ts-caption';
        const link = document.createElement('a'); link.href = 'https://docs.typesafe.ai/models'; link.target = '_blank'; link.rel = 'noopener noreferrer'; link.textContent = 'Источник ставки TypeSafe · снимок 31.10.2026';
        rate.append(link); responseBox.append(rate);
      }
    }
    if (source) {
      const link = document.createElement('a'); link.href = source.url; link.target = '_blank'; link.rel = 'noopener noreferrer'; link.textContent = `${source.url} · снимок ${source.snapshot.split('-').reverse().join('.')}`;
      const p = document.createElement('p'); p.className = 'ts-caption'; p.append('Источник: ', link); responseBox.append(p);
      const notes = [];
      if (source.kind === 'prose') notes.push(`Рецепт печатает ответ строкой, а не JSON: поля собраны по его выводу${source.run ? ` (запуск ${source.run.model}, ${source.run.date})` : ''}.`);
      if (source.note) notes.push(source.note);
      if (source.current && !source.current.found) notes.push(`В снимке ${source.current.snapshot} этих чисел на странице уже нет — страницу переписали; запись сохранена по снимку ${source.snapshot}.`);
      if (source.images) notes.push(`Изображение в документации к примеру не приложено: ${source.images.map(i => i.what).join('; ')}.`);
      notes.forEach(text => { const n = document.createElement('p'); n.className = 'ts-caption'; n.textContent = text; responseBox.append(n); });
    }
  }

  if (examples && exampleSelect) {
    examples.examples.forEach((example, index) => {
      const option = document.createElement('option'); option.value = String(index);
      option.textContent = `${example.id} · ${example.request ? 'запрос и ответ' : 'только ответ'} · ${example.snapshot.split('-').reverse().join('.')}`;
      exampleSelect.append(option);
    });
    exampleSelect.addEventListener('change', () => {
      const example = examples.examples[Number(exampleSelect.value)];
      if (!example) return;
      if (example.request) {
        const request = example.request;
        stateEl.value = typeof request.state === 'string' ? request.state : JSON.stringify(request.state, null, 2);
        $('ts-state-mode').value = typeof request.state === 'string' ? 'text' : 'json';
        questionEl.value = JSON.stringify(request.questions || {}, null, 2);
        $('ts-model').value = request.model || 'jev-latest';
        if (assetsEl) assetsEl.value = request.assets ? JSON.stringify(request.assets, null, 2) : '';
        refresh();
        sourceBox.textContent = 'Загружен запрос из документации; поля состояния и вопросов можно менять.';
      } else {
        sourceBox.textContent = 'Документация не содержит исходный запрос для этой записи; показан только опубликованный ответ.';
      }
      renderAnswer(example.response, example);
    });
  }

  async function checkProxy() {
    if (!$('ts-proxy-token').value) { liveStatus.textContent = 'Введите код локального доступа из консоли запущенного прокси.'; return false; }
    liveStatus.textContent = 'Проверяю прокси и доступность API…';
    try {
      const token = $('ts-proxy-token').value;
      const response = await fetch(`${proxyBase}/v1/models`, { method: 'GET', headers: { 'X-TypeSafe-Proxy-Token': token }, cache: 'no-store' });
      const payload = await response.json();
      if (!response.ok) throw new Error(payload.error || `HTTP ${response.status}`);
      liveStatus.textContent = 'Прокси отвечает; ключ принят API. Модели доступны.';
      return true;
    } catch (_) {
      liveStatus.textContent = 'Прокси недоступен или TYPESAFE_API_KEY не принят. Запустите: python typesafe/proxy.py';
      return false;
    }
  }
  $('ts-live-check').addEventListener('click', checkProxy);
  $('ts-live-send').addEventListener('click', async () => {
    if (!refresh()) { liveStatus.textContent = 'Исправьте ошибки запроса перед отправкой.'; return; }
    if (!$('ts-proxy-token').value) { liveStatus.textContent = 'Введите код локального доступа из консоли запущенного прокси.'; return; }
    // Прокси пересылает только JSON и не передаёт заголовки «Danger Zone»: изображения, Box и long context живьём не отправляем.
    if (lastNeedsImages || (longEl && longEl.checked)) { liveStatus.textContent = 'Живой режим тренажёра отправляет только текстовые запросы: прокси не пересылает изображения и заголовки TypeSafe-Danger-Zone-*. Запрос с Box, assets или long context выполните кодом выше.'; return; }
    let body;
    try { body = { state: getState(), questions: JSON.parse(questionEl.value), model: $('ts-model').value.trim() || 'jev-latest' }; }
    catch (error) { liveStatus.textContent = `Не удалось собрать запрос: ${error.message}`; return; }
    liveStatus.textContent = 'Отправляю запрос через локальный прокси…';
    try {
      const response = await fetch(`${proxyBase}/v1/systemone`, { method: 'POST', headers: { 'Content-Type': 'application/json', 'X-TypeSafe-Proxy-Token': $('ts-proxy-token').value }, body: JSON.stringify(body), cache: 'no-store' });
      const payload = await response.json();
      if (!response.ok) throw new Error(payload.error || `HTTP ${response.status}`);
      renderAnswer(payload);
      liveStatus.textContent = 'Получен живой ответ API.';
    } catch (error) { liveStatus.textContent = `Живой запрос не выполнен: ${error.message}. Офлайн-примеры доступны выше.`; }
  });
  refresh();
})();
