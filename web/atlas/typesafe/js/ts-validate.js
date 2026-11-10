/* Чистые функции проверки и линтинга запросов TypeSafe. Без DOM, сети и секретов.
   Схема — https://api.typesafe.ai/openapi.json и страницы docs.typesafe.ai (снимок 31.10.2026):
   четыре типа вопросов (noul, choice, score, box), изображения в assets, заголовки «Danger Zone». */
(function (root) {
  'use strict';

  const LIMITS = Object.freeze({
    request: 64000, stateAndQuestion: 32000, longContext: 262000, // models: per-request / per-question; long context — 262k оба
    choiceOptions: 255, scoreLevels: 10,                           // openapi: maxProperties у Choice, maxItems у Score
    referenceBytes: 1024, referencesBytes: 65536                   // images: длина одной ссылки и всех вместе, в байтах UTF-8
  });
  const TYPES = new Set(['noul', 'choice', 'score', 'box']);
  const IMAGE_HEADER = 'TypeSafe-Danger-Zone-Images';
  const LONG_CONTEXT_HEADER = 'TypeSafe-Danger-Zone-Long-Context';
  const FORMATS = new Set(['png', 'jpg', 'jpeg']);
  // EntryType из документации (primitives/advanced): строка, объект, массив или null.
  const isEntry = v => v === null || typeof v === 'string' || (typeof v === 'object');
  const isPlainObject = v => !!v && typeof v === 'object' && !Array.isArray(v);
  const utf8Bytes = s => (typeof TextEncoder !== 'undefined' ? new TextEncoder().encode(s).length : unescape(encodeURIComponent(s)).length);

  function parseJson(value, label, errors) {
    if (typeof value !== 'string') return value;
    try { return JSON.parse(value); }
    catch (error) { errors.push(`${label}: некорректный JSON (${error.message})`); return undefined; }
  }

  // Это оценка для ранней подсказки, не токенизатор и не счётчик API.
  function estimateTokens(value) {
    const text = typeof value === 'string' ? value : JSON.stringify(value == null ? '' : value);
    if (!text) return 0;
    const words = text.match(/[\p{L}\p{N}_]+|[^\s\p{L}\p{N}_]/gu) || [];
    return Math.ceil(words.reduce((sum, part) => sum + Math.max(1, Math.ceil(Array.from(part).length / 4)), 0));
  }

  function duplicateQuestionKeys(raw) {
    if (typeof raw !== 'string') return [];
    const found = new Set();
    const duplicates = new Set();
    let depth = 0;
    for (let i = 0; i < raw.length; i += 1) {
      const char = raw[i];
      if (char === '"') {
        const start = i;
        i += 1;
        while (i < raw.length) {
          if (raw[i] === '\\') { i += 2; continue; }
          if (raw[i] === '"') break;
          i += 1;
        }
        if (depth === 1) {
          let next = i + 1;
          while (/\s/.test(raw[next] || '')) next += 1;
          if (raw[next] === ':') {
            const key = JSON.parse(raw.slice(start, i + 1));
            if (found.has(key)) duplicates.add(key);
            found.add(key);
          }
        }
      } else if (char === '{' || char === '[') depth += 1;
      else if (char === '}' || char === ']') depth -= 1;
    }
    return [...duplicates];
  }

  // Все строковые значения (не ключи объектов): именно в них API ищет ссылки на изображения (docs/images, «References»).
  function stringValues(value, out = []) {
    if (typeof value === 'string') out.push(value);
    else if (Array.isArray(value)) value.forEach(v => stringValues(v, out));
    else if (value && typeof value === 'object') Object.values(value).forEach(v => stringValues(v, out));
    return out;
  }

  // assets: '' или отсутствие — изображений нет. Возвращает объект или undefined (ошибка уже записана).
  function parseAssets(input, errors) {
    if (input === undefined || input === null) return {};
    if (typeof input === 'string' && !input.trim()) return {};
    const assets = parseJson(input, 'Assets', errors);
    if (assets === undefined) return undefined;
    if (!isPlainObject(assets)) { errors.push('Assets должен быть JSON-объектом «ссылка → изображение».'); return undefined; }
    return assets;
  }

  function checkAssets(assets, haystack, errors, warnings) {
    const keys = Object.keys(assets);
    let total = 0;
    for (const ref of keys) {
      const label = `Изображение «${ref.length > 40 ? ref.slice(0, 40) + '…' : ref}»`;
      const asset = assets[ref];
      if (!ref.trim()) { errors.push('Ссылка на изображение (ключ assets) не может быть пустой или из одних пробелов.'); continue; }
      const bytes = utf8Bytes(ref);
      total += bytes;
      if (bytes > LIMITS.referenceBytes) errors.push(`${label}: ссылка длиннее ${LIMITS.referenceBytes} байт UTF-8.`);
      if (ref.length < 8) warnings.push(`${label}: короткая ссылка может случайно совпасть с частью текста (как «cat» в «category»); TypeSafe советует новый UUID для каждого изображения.`);
      if (!isPlainObject(asset)) { errors.push(`${label}: ожидается объект с part или data_base64.`); continue; }
      if (asset.type !== undefined && asset.type !== 'image') errors.push(`${label}: type, если задан, должен быть "image".`);
      const hasPart = typeof asset.part === 'string' && asset.part.length > 0;
      const hasData = typeof asset.data_base64 === 'string';
      if (asset.part !== undefined && !hasPart) errors.push(`${label}: part должен быть непустой строкой — имя файловой части multipart-запроса.`);
      if (!hasPart && !hasData) errors.push(`${label}: нужен part (файл в multipart) или data_base64 (файл в base64).`);
      if (hasPart && hasData) warnings.push(`${label}: заданы и part, и data_base64 — API возьмёт part.`);
      if (hasPart && asset.part === 'request') errors.push(`${label}: имя части «request» зарезервировано под JSON запроса.`);
      if (hasData && !hasPart) {
        if (!FORMATS.has(asset.format)) errors.push(`${label}: с data_base64 нужен format "png", "jpg" или "jpeg" (строчными).`);
        const data = asset.data_base64;
        if (/^data:/i.test(data)) errors.push(`${label}: data_base64 без префикса «data:…».`);
        else if (!data || /\s/.test(data) || data.length % 4 !== 0 || !/^[A-Za-z0-9+/]+={0,2}$/.test(data)) errors.push(`${label}: data_base64 — стандартный base64 с «=» в конце, без пробелов и переносов.`);
      } else if (asset.format !== undefined && !FORMATS.has(asset.format)) errors.push(`${label}: format может быть только "png", "jpg" или "jpeg".`);
      if (!haystack.some(text => text.includes(ref))) errors.push(`${label}: ссылка не встречается ни в state, ни в instructions, ни в criteria — API ответит 400. Ключи объектов (имена вариантов, id вопросов) не считаются.`);
    }
    if (total > LIMITS.referencesBytes) errors.push(`Все ссылки на изображения вместе длиннее ${LIMITS.referencesBytes} байт.`);
    const parts = keys.map(k => assets[k] && assets[k].part).filter(p => typeof p === 'string' && p);
    if (new Set(parts).size !== parts.length) errors.push('Два изображения ссылаются на одну и ту же файловую часть (part) — API ответит 400.');
  }

  function checkQuestion(key, question, prefix, errors, warnings) {
    if (!TYPES.has(question.type)) { errors.push(`${prefix}: type должен быть noul, choice, score или box.`); return; }
    if (question.instructions === undefined || question.instructions === null) {
      warnings.push(`${prefix}: instructions не задан. Схема API это допускает, но тогда модель судит только по criteria и state — лучше написать вопрос явно.`);
    } else if (!isEntry(question.instructions)) errors.push(`${prefix}: instructions — строка, объект или массив.`);
    else if (typeof question.instructions === 'string' && !question.instructions.trim()) warnings.push(`${prefix}: instructions пустой — модели не о чем судить.`);
    if (question.type === 'choice') {
      const c = question.criteria;
      if (!isPlainObject(c) || !Object.keys(c).length) errors.push(`${prefix}: criteria для Choice должен быть непустым объектом «вариант → описание».`);
      else {
        if (Object.keys(c).length > LIMITS.choiceOptions) errors.push(`${prefix}: у Choice не больше ${LIMITS.choiceOptions} вариантов.`);
        if (Object.values(c).some(v => !isEntry(v))) errors.push(`${prefix}: описание варианта Choice — строка, объект, массив или null.`);
        else if (Object.values(c).some(v => typeof v === 'string' && !v.trim())) warnings.push(`${prefix}: пустое описание варианта; если описание не нужно, поставьте null — тогда модель судит по имени варианта.`);
      }
    } else if (question.type === 'score') {
      const c = question.criteria;
      if (!Array.isArray(c) || !c.length) errors.push(`${prefix}: criteria для Score должен быть непустым массивом уровней.`);
      else {
        if (c.length > LIMITS.scoreLevels) errors.push(`${prefix}: у Score не больше ${LIMITS.scoreLevels} уровней.`);
        if (c.length === 1) warnings.push(`${prefix}: один уровень — шкалы нет; документация советует хотя бы два.`);
        if (c.some(x => x === null || !isEntry(x))) errors.push(`${prefix}: уровень Score — строка, объект или массив.`);
        else if (c.some(x => typeof x === 'string' && !x.trim())) errors.push(`${prefix}: уровни criteria Score должны быть непустыми — уровень узнаётся только по описанию.`);
      }
    } else if (question.type === 'noul' && question.criteria !== undefined && question.criteria !== null) {
      if (!isPlainObject(question.criteria)) errors.push(`${prefix}: criteria для Noul, если задан, должен быть объектом.`);
      else if (Object.keys(question.criteria).some(k => !['true', 'false'].includes(k))) warnings.push(`${prefix}: для Noul обычно используют ключи criteria true и false.`);
      else if (Object.values(question.criteria).some(v => !isEntry(v))) errors.push(`${prefix}: true и false у Noul — строка, объект, массив или null.`);
    } else if (question.type === 'box' && question.criteria !== undefined) {
      errors.push(`${prefix}: Box не принимает criteria — только type и instructions (что найти и на каком изображении).`);
    }
  }

  /* options: { assets, model, longContext } — assets строкой JSON или объектом; пустое значение = изображений нет. */
  function validate(stateInput, questionsInput, stateMode, options = {}) {
    const errors = [];
    const warnings = [];
    // Text mode is explicit because values such as "42" are valid plain text too.
    let state = stateInput;
    if (stateMode !== 'text' && typeof stateInput === 'string') {
      try { state = JSON.parse(stateInput); } catch (_) { state = stateInput; }
    }
    const questions = parseJson(questionsInput, 'Questions', errors);
    duplicateQuestionKeys(questionsInput).forEach(key => errors.push(`Ключ вопроса «${key}» повторяется.`));

    if (state !== undefined && !(typeof state === 'string' || Array.isArray(state) && state.every(x => typeof x === 'string') || state && typeof state === 'object')) {
      errors.push('State должен быть строкой, JSON-объектом или массивом строк.');
    }
    if (Array.isArray(state) && !state.every(x => typeof x === 'string')) errors.push('Массив State может содержать только строки.');
    const boxes = [];
    if (!questions || typeof questions !== 'object' || Array.isArray(questions)) {
      if (questions !== undefined) errors.push('Questions должен быть JSON-объектом с вопросами по ключам.');
    } else {
      const entries = Object.entries(questions);
      if (!entries.length) errors.push('Добавьте хотя бы один вопрос.');
      for (const [key, question] of entries) {
        const prefix = `Вопрос «${key}»`;
        if (!key.trim()) errors.push('Ключ вопроса не может быть пустым.');
        if (!question || typeof question !== 'object' || Array.isArray(question)) { errors.push(`${prefix}: ожидается объект.`); continue; }
        checkQuestion(key, question, prefix, errors, warnings);
        if (question.type === 'box') boxes.push(key);
      }
    }

    const assets = parseAssets(options.assets, errors);
    const assetKeys = assets ? Object.keys(assets) : [];
    if (assets && assetKeys.length) {
      const haystack = stringValues(state).concat(questions && typeof questions === 'object' ? Object.values(questions).flatMap(q => q && typeof q === 'object' ? stringValues([q.instructions, q.criteria]) : []) : []);
      checkAssets(assets, haystack, errors, warnings);
    }
    const model = String(options.model || 'jev-latest').trim();
    if (boxes.length) {
      if (!assetKeys.length) errors.push(`Box ищет предмет на изображении, а изображений в запросе нет: добавьте его в assets и сошлитесь на него из state или instructions (${boxes.join(', ')}).`);
      if (/^jev-1\.13(\.|$)/.test(model)) errors.push(`Box работает только на Jev 1.14: модель «${model}» его не поддерживает (docs/images).`);
    }
    const needsImages = boxes.length > 0 || assetKeys.length > 0;
    if (needsImages) warnings.push(`Изображения и Box — экспериментальная («dreamer-ready») часть API: нужен заголовок ${IMAGE_HEADER}: true (код ниже его добавляет), формат запроса может меняться.`);

    const questionText = questions === undefined ? '' : JSON.stringify(questions);
    const stateTokens = estimateTokens(state === undefined ? '' : state);
    const questionTokens = estimateTokens(questionText);
    const maxQuestionTokens = questions && typeof questions === 'object' ? Math.max(0, ...Object.values(questions).map(estimateTokens)) : 0;
    const combined = stateTokens + questionTokens;
    const requestLimit = options.longContext ? LIMITS.longContext : LIMITS.request;
    const questionLimit = options.longContext ? LIMITS.longContext : LIMITS.stateAndQuestion;
    const longHint = options.longContext ? '' : ' Можно включить длинный контекст (до 262 000), но он медленнее и менее точен.';
    if (combined > requestLimit) warnings.push(`Оценка state + questions ≈ ${combined.toLocaleString('ru-RU')} токенов: выше ориентира ${requestLimit.toLocaleString('ru-RU')}.${longHint}`);
    if (stateTokens + maxQuestionTokens > questionLimit) warnings.push(`Оценка state + самый длинный вопрос ≈ ${(stateTokens + maxQuestionTokens).toLocaleString('ru-RU')} токенов: выше ориентира ${questionLimit.toLocaleString('ru-RU')}.${longHint}`);
    warnings.push(needsImages
      ? 'Оценка токенов приблизительная и без изображений: каждое изображение тоже считается входными токенами, а способа заранее оценить их число TypeSafe пока не публикует. Точный счёт — usage в ответе API.'
      : 'Оценка токенов приблизительная; точный счётчик доступен только в ответе API (usage).');
    return { valid: errors.length === 0, errors, warnings, needsImages, boxes, assetKeys, estimate: { state: stateTokens, questions: questionTokens, combined, stateAndLongestQuestion: stateTokens + maxQuestionTokens } };
  }

  const WORD = '(?<![\\p{L}\\p{N}_])';
  const END = '(?![\\p{L}\\p{N}_])';
  const NULL_OPTION = new RegExp(`^(?:none|none_of_the_above|nothing|no_match|neither|not_listed|ничего|ни_одного|нет_подходящего)$`, 'iu');
  const POSITIONAL_OPTION = /^(?:[a-e]|option_?\d+|choice_?\d+|left|right|first|second|third|\d+)$/i;

  function lint(questionsInput) {
    const errors = [];
    const questions = parseJson(questionsInput, 'Questions', errors);
    const findings = errors.map(message => ({ severity: 'error', key: '', message }));
    if (!questions || typeof questions !== 'object' || Array.isArray(questions)) return findings;
    const list = Object.entries(questions).filter(([, q]) => q && typeof q === 'object' && !Array.isArray(q));
    const hasNoul = list.some(([, q]) => q.type === 'noul');
    for (const [key, question] of list) {
      if (typeof question.instructions === 'string') {
        const text = question.instructions;
        const checks = [
          [new RegExp(`${WORD}(?:how many|how much|count|calculate|sum|сколько|посчитай|сумма|вычисли)${END}`, 'iu'), 'Возможен счёт или арифметика: проверьте результат независимым вычислением.'],
          [new RegExp(`${WORD}(?:before|after|earlier|later|oldest|newest|дата|раньше|позже|до|после)${END}`, 'iu'), 'Сравнение дат и времени может быть ненадёжным: задайте формат и границы явно.'],
          [new RegExp(`${WORD}(?:not)${END}[\\s\\S]*?${WORD}(?:not|unless|without)${END}|${WORD}не${END}[\\s\\S]*?${WORD}(?:не|без|если\\s+не)${END}`, 'iu'), 'Несколько отрицаний усложняют вопрос: переформулируйте утвердительно.'],
          [/;|\?[^\n]*\?/u, 'Возможно, вопрос содержит несколько суждений: разделите их на отдельные ключи.']
        ];
        if (question.type === 'box') {
          checks.push([new RegExp(`${WORD}(?:all|every|each|both|все|всех|каждый|каждую|каждое|оба|обе)${END}`, 'iu'), 'Один Box возвращает одну рамку: для нескольких предметов задайте по вопросу Box на каждый (docs/primitives/box).']);
          checks.push([new RegExp(`${WORD}(?:leftmost|rightmost|left|right|top|bottom|upper|lower|самый левый|самый правый|слева|справа|сверху|снизу)${END}`, 'iu'), 'Предмет назван по положению: в рецепте feeder_watch рамки «самой левой» и «самой правой» птицы легли на одну птицу. Назовите предмет по виду или признакам.']);
        }
        for (const [pattern, message] of checks) if (pattern.test(text)) findings.push({ severity: 'warning', key, message });
      }
      if (question.type === 'box' && !hasNoul) findings.push({ severity: 'hint', key, message: 'Box всегда возвращает рамку, даже если предмета на изображении нет. Добавьте в тот же запрос Noul «есть ли … на изображении?» и читайте рамку, только когда ответ высокий.' });
      if (question.type === 'choice' && isPlainObject(question.criteria)) {
        const names = Object.keys(question.criteria);
        if (names.some(n => NULL_OPTION.test(n) || /none of the above|ничего из перечисленного/i.test(String(question.criteria[n] || ''))))
          findings.push({ severity: 'hint', key, message: 'Вариант «ничего не подходит» работает не всегда (docs/primitives/choice). Надёжнее парный Noul в том же запросе: «есть ли вообще подходящее?»; навык TypeSafe (v0.6.2) пишет, что с Jev 1.14 так обычно лучше.' });
        if (names.length > 1 && names.filter(n => POSITIONAL_OPTION.test(n)).length >= 2)
          findings.push({ severity: 'warning', key, message: 'Имена вариантов позиционные (A, option_1, left…): модель видит имена вариантов, и такие имена ей ничего не говорят. Назовите варианты по смыслу.' });
      }
    }
    return findings;
  }

  function buildRequest(stateInput, questionsInput, model, assetsInput) {
    const state = stateInput;
    const questions = typeof questionsInput === 'string' ? JSON.parse(questionsInput) : questionsInput;
    const assets = typeof assetsInput === 'string' ? (assetsInput.trim() ? JSON.parse(assetsInput) : undefined) : assetsInput;
    const body = { model: model || 'jev-latest', state, questions };
    if (isPlainObject(assets) && Object.keys(assets).length) body.assets = assets;
    return body;
  }

  const needsImagesFor = body => !!body.assets || Object.values(body.questions || {}).some(q => q && q.type === 'box');

  /* options: { assets, longContext }. Изображения в part → multipart/form-data (так советует docs/images), иначе JSON. */
  function snippets(stateInput, questionsInput, model, options = {}) {
    const request = buildRequest(stateInput, questionsInput, model, options.assets);
    const body = JSON.stringify(request, null, 2);
    const images = needsImagesFor(request);
    const extra = [];
    if (images) extra.push([IMAGE_HEADER, 'true']);
    if (options.longContext) extra.push([LONG_CONTEXT_HEADER, 'true']);
    const parts = request.assets ? Object.values(request.assets).map(a => a && a.part).filter(p => typeof p === 'string' && p) : [];
    const file = part => `${part}.jpg`;
    const q = s => s.replace(/'/g, "'\\''");
    const curlHeaders = ['-H "Authorization: Bearer $TYPESAFE_API_KEY"', ...extra.map(([k, v]) => `-H "${k}: ${v}"`)];
    const pyHeaders = [`"Authorization": f"Bearer {os.environ['TYPESAFE_API_KEY']}"`, ...extra.map(([k, v]) => `"${k}": "${v}"`)];
    const jsHeaders = ['Authorization: `Bearer ${process.env.TYPESAFE_API_KEY}`', ...extra.map(([k, v]) => `"${k}": "${v}"`)];
    let curl, py, js;
    if (parts.length) {
      const note = `# Замените ${parts.map(file).join(', ')} своими файлами (PNG или JPEG, стороны 280–1568 px).`;
      curl = `${note}\ncurl https://api.typesafe.ai/v1/systemone \\\n  ${curlHeaders.join(' \\\n  ')} \\\n  -F 'request=${q(body)};type=application/json' \\\n  ${parts.map(p => `-F '${q(p)}=@${q(file(p))};type=image/jpeg'`).join(' \\\n  ')}`;
      py = `${note}\nimport json\nimport os\nimport requests\n\nbody = json.loads(${JSON.stringify(body)})\nresponse = requests.post(\n    "https://api.typesafe.ai/v1/systemone",\n    headers={${pyHeaders.join(', ')}},\n    files={\n        "request": (None, json.dumps(body), "application/json"),\n${parts.map(p => `        ${JSON.stringify(p)}: (${JSON.stringify(file(p))}, open(${JSON.stringify(file(p))}, "rb"), "image/jpeg"),`).join('\n')}\n    },\n)\nresponse.raise_for_status()\nprint(response.json())`;
      js = `// ${note.slice(2)}\nimport { openAsBlob } from "node:fs";\n\nconst form = new FormData();\nform.append("request", new Blob([JSON.stringify(${body})], { type: "application/json" }));\n${parts.map(p => `form.append(${JSON.stringify(p)}, await openAsBlob(${JSON.stringify(file(p))}, { type: "image/jpeg" }), ${JSON.stringify(file(p))});`).join('\n')}\nconst response = await fetch("https://api.typesafe.ai/v1/systemone", {\n  method: "POST",\n  headers: { ${jsHeaders.join(', ')} },\n  body: form\n});\nif (!response.ok) throw new Error(\`HTTP \${response.status}\`);\nconsole.log(await response.json());`;
    } else {
      py = `import json\nimport os\nimport requests\n\nresponse = requests.post(\n    "https://api.typesafe.ai/v1/systemone",\n    headers={${[...pyHeaders, '"Content-Type": "application/json"'].join(', ')}},\n    json=json.loads(${JSON.stringify(body)})\n)\nresponse.raise_for_status()\nprint(response.json())`;
      js = `const response = await fetch("https://api.typesafe.ai/v1/systemone", {\n  method: "POST",\n  headers: { ${[...jsHeaders, '"Content-Type": "application/json"'].join(', ')} },\n  body: JSON.stringify(${body})\n});\nif (!response.ok) throw new Error(\`HTTP \${response.status}\`);\nconsole.log(await response.json());`;
      curl = `curl https://api.typesafe.ai/v1/systemone \\\n  ${[...curlHeaders, '-H "Content-Type: application/json"'].join(' \\\n  ')} \\\n  -d '${q(body)}'`;
    }
    return { curl, python: py, javascript: js, multipart: parts.length > 0, headers: extra.map(([k]) => k) };
  }

  root.TypeSafeValidate = Object.freeze({ LIMITS, IMAGE_HEADER, LONG_CONTEXT_HEADER, estimateTokens, validate, lint, buildRequest, snippets, stringValues });
})(typeof globalThis !== 'undefined' ? globalThis : this);
