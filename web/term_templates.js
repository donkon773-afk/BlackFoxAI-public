/* Студия: готовые схемы нейронов. На каждый тип схемы (параллельно, цепочка, консилиум) по три шаблона для разных задач, модели подбираются из подключённых облачных.
   Схема — обычные нейроны и связи: после применения её можно менять как любую другую. Несколько моделей на одном уровне только читают,
   поэтому пишущий нейрон (write: true) всегда стоит на уровне один. */
const StudioTemplates = {
  // Сильные стороны семейств моделей: стартовая оценка от 1 до 10, а не замер. Чего нет в таблице, получает 5 по всем строкам.
  CAPS: [
    { match: /deepseek/i, code: 9, reason: 9, review: 7, write: 6, research: 6, fast: 7 },
    { match: /gemini/i, code: 8, reason: 8, review: 7, write: 7, research: 9, fast: 8 },
    { match: /mistral/i, code: 7, reason: 7, review: 8, write: 8, research: 6, fast: 9 },
    { match: /codex|gpt/i, code: 9, reason: 8, review: 8, write: 6, research: 6, fast: 5 },
    { match: /claude|opus|sonnet|haiku/i, code: 9, reason: 9, review: 9, write: 9, research: 7, fast: 6 },
  ],
  // Что нужно роли: code — писать код, reason — рассуждать, review — искать ошибки, write — текст, research — обзор большого объёма, fast — короткая подготовка.
  NEEDS: { "Аналитик": "reason", "Скептик": "review", "Практик": "reason", "Итог": "write", "Обзор": "research", "Проверка": "review", "Объяснение": "write", "Автор": "write", "Редактор": "write", "Фактчекер": "review", "Чистовик": "write",
    "Безопасность": "review", "Надёжность": "review", "Скорость": "reason", "Сводка": "write", "Карта": "research", "Архитектор": "reason", "План": "reason", "Факты": "research", "Версия от кода": "code", "Версия от данных": "reason", "Вывод": "reason",
    "Диагност": "reason", "Исправление": "code", "Постановка": "fast", "Проект": "reason", "Критика": "review", "Разработка": "code", "Пробелы": "research", "Крайние случаи": "review", "Цена сбоя": "reason", "Автор тестов": "code",
    "Разведка": "research", "Рефакторинг": "code", "Ревью": "review", "Чтение кода": "research", "Структура": "write", "Примеры": "code", "Поиск мест": "research", "Правило": "reason", "Риски": "review", "Исполнитель": "code",
    "Простой путь": "fast", "Надёжный путь": "reason", "Необычный путь": "research", "Коротко": "fast", "Подробно": "write", "Для новичка": "write" },
  LAYOUTS: {
    parallel: n => ({ at: Array.from({ length: n }, (_, i) => [.14 + .72 * i / (n - 1), i % 2 ? .3 : .7]), links: [] }),
    chain: n => ({ at: Array.from({ length: n }, (_, i) => [.12 + .76 * i / (n - 1), i % 2 ? .3 : .7]), links: Array.from({ length: n - 1 }, (_, i) => [i, i + 1]) }),
    council: n => ({ at: [...Array.from({ length: n - 1 }, (_, i) => [.2, n === 2 ? .5 : .12 + .76 * i / (n - 2)]), [.8, .5]], links: Array.from({ length: n - 1 }, (_, i) => [i, n - 1]) }),
  },
  // Тип схемы — как нейроны связаны; по три шаблона на тип. Режим работы шаблон включает сам, пишущий нейрон всегда стоит на уровне один.
  KINDS: [
    { id: "parallel", name: "Параллельно", hint: "Модели отвечают независимо друг от друга, связей нет. Подходит, когда нужны разные взгляды", templates: [
      { id: "approaches", title: "Сравнение подходов", task: "Увидеть разные решения одной задачи", mode: "chat", seats: [
        { name: "Простой путь", effort: "medium", role: "Предложи самое простое решение, которое сработает. Назови, чем за него придётся заплатить." },
        { name: "Надёжный путь", effort: "high", role: "Предложи решение, которое выдержит рост и сбои, даже если оно дороже. Объясни, от чего оно защищает." },
        { name: "Необычный путь", effort: "high", role: "Предложи неочевидное решение, о котором обычно не думают. Объясни, почему оно может оказаться лучше." },
      ] },
      { id: "review3", title: "Три взгляда на код", task: "Проверить код с разных сторон", mode: "plan", seats: [
        { name: "Безопасность", effort: "high", role: "Изучи код и найди уязвимости: ввод извне, права, секреты, запуск команд. Для каждой укажи файл и строку." },
        { name: "Надёжность", effort: "medium", role: "Ищи ошибки логики, гонки, необработанные сбои и потерю данных. Указывай файл и строку." },
        { name: "Скорость", effort: "medium", role: "Ищи медленные места и лишнюю нагрузку. Оцени, что заметно на реальных данных, а что нет." },
      ] },
      { id: "drafts", title: "Варианты текста", task: "Получить текст в трёх тонах", mode: "chat", seats: [
        { name: "Коротко", effort: "low", role: "Напиши текст как можно короче, сохранив главную мысль. Без вступлений." },
        { name: "Подробно", effort: "medium", role: "Напиши полный текст с доводами и примерами, но без воды." },
        { name: "Для новичка", effort: "medium", role: "Напиши так, чтобы понял человек без подготовки: простые слова, один понятный пример." },
      ] },
    ] },
    { id: "chain", name: "Цепочка", hint: "Каждая модель получает ответ предыдущей. Подходит для работы по шагам", templates: [
      { id: "bugfix", title: "Исправление ошибки", task: "Починить с подтверждением правок", mode: "default", seats: [
        { name: "Диагност", effort: "high", role: "Найди причину ошибки: прочитай код, укажи место и объясни механизм. Ничего не меняй." },
        { name: "Исправление", effort: "high", write: true, role: "Внеси самую маленькую правку, устраняющую причину, и добавь тест на эту ошибку." },
        { name: "Проверка", effort: "medium", write: true, role: "Просмотри изменения и запусти тесты. Если что-то сломано, опиши что именно." },
      ] },
      { id: "refactor", title: "Рефакторинг", task: "Улучшить код без смены поведения", mode: "acceptEdits", seats: [
        { name: "Разведка", effort: "medium", role: "Найди дублирование, запутанные места и лишние зависимости. Предложи границы правки. Ничего не меняй." },
        { name: "Рефакторинг", effort: "high", write: true, role: "Перестрой код маленькими шагами. Поведение должно остаться прежним." },
        { name: "Ревью", effort: "high", role: "Просмотри изменения: не изменилось ли поведение, не потерялись ли проверки." },
      ] },
      { id: "research", title: "Разбор темы", task: "Разобраться в новом вопросе", mode: "chat", seats: [
        { name: "Обзор", effort: "medium", role: "Опиши тему простыми словами: что это, из чего состоит, какие есть подходы. Отметь, в чём ты не уверен." },
        { name: "Проверка", effort: "high", role: "Проверь обзор: найди ошибки, неточности и утверждения без оснований. Исправь их и дополни упущенное." },
        { name: "Объяснение", effort: "medium", role: "Напиши итог для новичка: коротко, с примером, без лишних терминов. В конце дай три вопроса для самопроверки." },
      ] },
    ] },
    { id: "council", name: "Консилиум", hint: "Все отвечают, последняя модель подводит итог. Подходит для решений, где важны разные мнения", templates: [
      { id: "advice", title: "Совет экспертов", task: "Взвесить решение с разных сторон", mode: "chat", seats: [
        { name: "Аналитик", effort: "medium", role: "Разложи вопрос на факты, допущения и варианты. Для каждого варианта назови, что он даёт и чего стоит." },
        { name: "Скептик", effort: "medium", role: "Ищи слабые места: что может пойти не так, какие допущения не подтверждены, о чём забыли." },
        { name: "Практик", effort: "medium", role: "Оцени, как это сделать на деле: первый шаг, сроки, нужные ресурсы, самый дешёвый способ проверить идею." },
        { name: "Итог", effort: "high", role: "Сведи мнения в одно решение. Назови, что выбрать и почему, где эксперты расходятся и что проверить первым." },
      ] },
      { id: "audit", title: "Аудит кода", task: "Найти риски и расставить приоритеты", mode: "plan", seats: [
        { name: "Безопасность", effort: "high", role: "Изучи код и найди уязвимости: ввод извне, права, секреты, запуск команд. Для каждой укажи файл и строку." },
        { name: "Надёжность", effort: "medium", role: "Ищи ошибки логики, гонки, необработанные сбои и потерю данных. Указывай файл и строку." },
        { name: "Скорость", effort: "medium", role: "Ищи медленные места и лишнюю нагрузку. Оцени, что заметно на реальных данных, а что нет." },
        { name: "Сводка", effort: "high", role: "Сведи находки в один список по важности, убери повторы. Для каждой дай риск и способ исправления." },
      ] },
      { id: "tests", title: "Покрытие тестами", task: "Закрыть пробелы в тестах", mode: "default", seats: [
        { name: "Пробелы", effort: "medium", role: "Определи, какой код не покрыт тестами и какие проверки только создают видимость." },
        { name: "Крайние случаи", effort: "medium", role: "Перечисли пустые, большие, неверные и одновременные входы, которые стоит проверить." },
        { name: "Цена сбоя", effort: "medium", role: "Отметь, поломка чего обойдётся дороже всего: с этого и нужно начинать." },
        { name: "Автор тестов", effort: "high", write: true, role: "Напиши тесты по приоритету, в стиле проекта, и запусти их. Каждый тест должен падать, если убрать проверяемое поведение." },
      ] },
    ] },
  ],

  graph(t, kind) { return this.LAYOUTS[kind](t.seats.length); },
  caps(m) { const text = m.engine + " " + m.name + " " + (m.label || ""); return this.CAPS.find(c => c.match.test(text)); },
  // Клиент Claude без входа нельзя считать готовым: хаб видит только, что программа установлена. authed придёт с сервера, до этого Claude в схемы не попадает.
  usable(m, mode) { return m.ready && (mode === "chat" || !m.text_only) && (m.engine !== "cli:claude" || m.authed === true); },
  pool(data, mode) {
    const usable = data.models.filter(m => this.usable(m, mode)), cloud = usable.filter(m => m.side === "cloud" || m.side === "cli");
    return { rows: cloud.length ? cloud : usable, cloud: cloud.length > 0 };
  },
  // Каждой роли — самая сильная в нужном модель. Повтор модели в схеме стоит 1,5 балла: близкие по силе модели чередуются, явное превосходство остаётся.
  pick(need, rows, used) {
    const score = m => (this.caps(m)?.[need] ?? 5) - 1.5 * (used.get(m.engine) || 0);
    return rows.reduce((best, m) => score(m) > score(best) ? m : best);
  },
  assemble(t, kind, rows) {
    const { at, links } = this.graph(t, kind), stamp = Math.random().toString(36).slice(2, 7).replace(/[^a-z0-9]/g, "x"), id = i => "t" + i + stamp, used = new Map();
    const seats = t.seats.map((s, i) => { const m = this.pick(this.NEEDS[s.name] || "reason", rows, used);
      used.set(m.engine, (used.get(m.engine) || 0) + 1);
      return { id: id(i), engine: m.engine, model: m.model, name: s.name, role: s.role, effort: (m.efforts || []).includes(s.effort) ? s.effort : "", x: at[i][0], y: at[i][1], model_name: m.name }; });
    return { participants: seats.map(({ model_name, ...s }) => s), links: links.map(([a, b]) => [id(a), id(b)]), names: seats.map(s => s.name + " — " + s.model_name) };
  },
  preview(t, kind) {
    const { at, links } = this.graph(t, kind), p = ([x, y]) => [Math.round(14 + x * 212), Math.round(10 + y * 60)];
    return `<svg class="st-tpl-map" viewBox="0 0 240 80" aria-hidden="true">${links.map(([a, b]) => { const [x1, y1] = p(at[a]), [x2, y2] = p(at[b]); return `<line x1="${x1}" y1="${y1}" x2="${x2}" y2="${y2}"/>`; }).join("")}
      ${at.map((c, i) => { const [x, y] = p(c); return `<circle class="${t.seats[i].write ? "w" : ""}" cx="${x}" cy="${y}" r="7"/>`; }).join("")}</svg>`;
  },
  kind(id) { return this.KINDS.find(k => k.id === id) || this.KINDS[0]; },
  open(id) {
    const ui = StudioUI, data = ui.data, kind = this.kind(id), allowed = new Set(data.modes.map(m => m.id)), title = m => data.modes.find(x => x.id === m)?.name || m;
    const tabs = `<div class="st-dlg-tabs">${this.KINDS.map(k => `<button data-tpl-tab="${k.id}" class="${k.id === kind.id ? "active" : ""}">${esc(k.name)}</button>`).join("")}</div>`;
    const pools = kind.templates.map(t => this.pool(data, t.mode)), none = pools.every(p => !p.rows.length), local = !none && pools.every(p => !p.cloud);
    const off = data.models.some(m => m.engine === "cli:claude" && m.authed !== true) ? '<div class="st-note">Claude в схемы пока не входит: на машине хаба истёк вход. Выполните <code>claude auth login</code>.</div>' : "";
    const note = off + (none ? '<div class="st-note">Нет готовых моделей. Подключите облачную в «Терминал → Подключения».</div>'
      : local ? '<div class="st-note">Облачных моделей нет: схема соберётся на доступных. Подключить их можно в «Терминал → Подключения».</div>' : "");
    const card = (t, i) => { const rows = pools[i].rows, ok = rows.length && allowed.has(t.mode);
      return `<div class="st-tpl"><b>${esc(t.title)}</b><span class="small muted">${esc(t.task)}</span>${this.preview(t, kind.id)}
        <ul class="st-tpl-seats">${(rows.length ? this.assemble(t, kind.id, rows).names : t.seats.map(s => s.name)).map(x => `<li>${esc(x)}</li>`).join("")}</ul>
        <span class="small muted">Режим: ${esc(title(t.mode))}${allowed.has(t.mode) ? "" : ", недоступен вашей роли"}</span><button class="btn sm" data-tpl="${i}" ${ok ? "" : "disabled"}>Применить</button></div>`; };
    const body = StudioDialogs.shell("Готовые схемы", tabs, `<p class="small muted">${esc(kind.hint)}. Схема заменит нейроны чата и включит свой режим, каждой роли подбирается модель, сильная в этом деле. После применения её можно менять.</p>${note}<div class="st-tpl-grid">${kind.templates.map(card).join("")}</div>`);
    $("stDialog").querySelectorAll("[data-tpl-tab]").forEach(b => { b.onclick = () => this.open(b.dataset.tplTab); });
    body.onclick = e => { const b = e.target.closest("[data-tpl]"); if (b) ui.try(() => this.apply(kind.id, Number(b.dataset.tpl))); };
  },
  async apply(id, index) {
    const ui = StudioUI, kind = this.kind(id), t = kind.templates[index], rows = this.pool(ui.data, t.mode).rows;
    if (ui.running) return UI.toast("Дождитесь конца работы или остановите её", "err");
    if (!ui.chat) await ui.newChat();
    const chat = ui.chat, used = chat.participants.length > 1 || chat.participants.some(s => s.role);
    if (used && !confirm(`Заменить схему чата на «${t.title}»?`)) return;
    $("stDialog").close();
    ui.selected = ""; ui.brainOpen = true;
    const built = this.assemble(t, kind.id, rows);
    ui.saveGraph(built.participants, built.links, { loops: [], branches: [], run: "together" });
    await ui.patch({ mode: t.mode });
    ui.renderChat();
    $("stInput").focus();
    UI.toast("Схема «" + esc(t.title) + "» применена");
  },
};
