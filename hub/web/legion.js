"use strict";

// All model names, responses and file names reach HTML only through esc().
const Legion = {
  root: null, generation: 0, sequence: 0, timer: null,
  roles: {extract: "Выделение фактов", reason: "Анализ", code: "Код", vision: "Изображение", review: "Проверка", synthesize: "Сборка ответа"},
  stageNames: {plan: "План", vision: "Изображение", work: "Работа", synthesis: "Сборка ответа", direct: "Прямой ответ",
    primary: "Основной этап", assistant: "Облачный помощник", triage: "Классификация TypeSafe", final: "Локальный итог", read: "Чтение части запроса"},
  states: {queued: "В очереди", running: "В работе", done: "Готово", error: "Ошибка", cancelled: "Отменён", interrupted: "Прерван", skipped: "Пропущен"},
  active(status) { return status === "queued" || status === "running"; },
  async open() {
    this.leave();
    const gen = this.generation;
    this.root = $("legionRoot");
    this.mode = "local"; this.catalog = []; this.stages = []; this.selected = new Set();
    this.runs = []; this.run = null; this.busy = false; this.image = ""; this.imageSeq = 0; this.imageBusy = false;
    this.root.innerHTML = '<p class="lg-wait" role="status">Подключаем каталог моделей…</p>';
    try {
      const boot = await api("/api/legion");
      if (gen !== this.generation) return;
      this.catalog = boot.catalog; this.runs = boot.runs;
      this.hybrid = Array.isArray(boot.modes) && boot.modes.includes("hybrid");
      this.typesafe = boot.services?.typesafe || {};
      this.compactAML = (boot.exchange_formats || []).includes("aml-compact");
      this.ledgerAvailable = (boot.ledger_contracts || []).includes("ledger.v1");
      this.limits = boot.limits; this.allowedRoles = boot.roles;
      this.layout();
      if (this.runs.length) this.select(this.runs[0].id);
    } catch (err) {
      if (gen !== this.generation) return;
      this.root.innerHTML = '<div class="lg-wait" role="alert"></div><button type="button" class="btn" data-action="reload">Повторить</button>';
      this.root.firstElementChild.textContent = err.message;
      this.root.onclick = () => this.open();
    }
  },
  leave() {
    this.generation++; this.sequence++; clearTimeout(this.timer);
    if (this.root) {
      this.root.onclick = this.root.onchange = this.root.oninput = null;
      this.root.replaceChildren(); this.root = null;
    }
    this.image = ""; this.run = null; this.runs = []; this.stages = []; this.catalog = []; this.selected = new Set();
  },
  layout() {
    this.root.innerHTML = `<div class="lg-work">
      <section class="lg-compose" aria-labelledby="lgTaskTitle">
        <div class="lg-mode-row"><h2 id="lgTaskTitle">Новая задача</h2>
          <fieldset class="lg-modes"><legend class="lg-sr">Где выполнять задачу</legend>
          <label><input type="radio" name="lgMode" value="local" checked>Локально</label>
          <label><input type="radio" name="lgMode" value="cloud">В облаке</label>
          ${this.hybrid ? '<label><input type="radio" name="lgMode" value="hybrid">Гибридный</label>' : ""}</fieldset></div>
        <label class="lg-sr" for="lgTask">Задача</label><textarea id="lgTask" rows="3" maxlength="20000" placeholder="Что должна сделать команда?"></textarea>
        <div id="lgCloud" class="lg-external" hidden>
          <div id="lgCloudPool"></div>
          <div id="lgHelperRow" hidden><label for="lgHelper">Внешний помощник</label>
            <input type="search" class="lg-search" id="lgHelperSearch" aria-label="Поиск внешнего помощника" placeholder="Поиск по имени, модели или провайдеру" hidden>
            <select id="lgHelper"></select><small id="lgHelperMatches" class="muted" role="status"></small>
            <p class="small muted">Основную задачу и изображение обрабатывают локальные модели. Они же готовят итоговый ответ.</p></div>
          <button type="button" class="btn sm lg-unlock" data-action="unlock" hidden>Подтвердить пароль для моделей CLI</button>
          <label id="lgTriageRow" class="lg-permission" hidden><input type="checkbox" id="lgTriage"><span>Подключить TypeSafe для выбора маршрута</span></label>
          <div id="lgBriefRow" hidden><label for="lgBrief">Публичное описание</label><textarea id="lgBrief" rows="2" aria-describedby="lgBriefCount" placeholder="Введите только то, что можно отправить внешнему участнику"></textarea>
            <small id="lgBriefCount" class="muted"></small></div>
          <label id="lgDraftRow" class="lg-permission" hidden><input type="checkbox" id="lgDraft"><span>Добавить к описанию до 800 байт UTF-8 из локального ответа. Выдержка может содержать сведения из задачи или изображения.</span></label>
          <label id="lgTriageConsentRow" class="lg-permission" hidden><input type="checkbox" id="lgTriageConsent"><span>Разрешаю TypeSafe${this.typesafe.model ? " (" + esc(this.typesafe.model) + ")" : ""} получить публичное описание.</span></label>
          <label class="lg-permission"><input type="checkbox" id="lgConsent"><span id="lgConsentText"></span></label>
          <p id="lgMinCalls" class="small muted" hidden></p></div>
        <div class="lg-toolbar"><label class="lg-attach btn sm">Изображение<input id="lgImage" type="file" accept="image/png,image/jpeg,image/webp"></label>
          <span id="lgImageInfo" class="small muted" role="status"></span><button type="button" class="btn sm" data-action="clear-image" hidden>Убрать изображение</button>
          <button type="button" class="btn primary" id="lgStart" data-action="start">Запустить</button></div>
        <p id="lgFeedback" class="lg-feedback" role="status"></p>
      </section>
      <section class="lg-network" aria-labelledby="lgNetworkTitle">
        <div class="lg-row"><h3 id="lgNetworkTitle">Маршрут задачи</h3><span class="lg-count" id="lgRouteCount"></span></div>
        <div id="lgGraph"></div>
        <div class="lg-toolbar"><button type="button" class="btn sm" data-action="add-stage">＋ Этап</button>
          <button type="button" class="btn sm ghost" data-action="reset-stages" hidden>Автоматический маршрут</button></div>
        <details class="lg-options"><summary>Модели и лимиты <span id="lgPoolCount"></span></summary>
          <div id="lgLocalPool"><div id="lgPicker"><p id="lgParticipants"></p>
            <input type="search" class="lg-search" id="lgSearch" aria-label="Поиск исполнителей" placeholder="Поиск по имени, модели или провайдеру" hidden>
            <div id="lgModels" class="lg-models"></div><small class="muted" role="status" id="lgSelection"></small></div></div>
          <div class="lg-fields"><label>Вызовов на задачу<input id="lgBudget" type="number" required min="1" max="${esc(this.limits.max_calls)}" value="${esc(Math.min(6,this.limits.max_calls))}"></label>
          <label>Проект<input id="lgProject" type="text" maxlength="128" placeholder="По желанию"></label>
          <label>Формат обмена между моделями<select id="lgExchange"><option value="json">JSON</option><option value="aml">AML NAM/2</option>${this.compactAML ? '<option value="aml-compact">AML для LLM · компактный</option>' : ""}<option value="text">Обычный текст</option></select></label>
          <label id="lgResultWrap" hidden>Поля точного JSON-ответа (необязательно)<input id="lgResultFields" maxlength="500" placeholder='{"ticket":"string","delta":"integer"}'></label></div></details>
        <details class="lg-options" ${this.ledgerAvailable ? "" : "hidden"}><summary>Точная сверка реестра</summary>
          <label for="lgLedger">Данные и правила в JSON</label>
          <textarea id="lgLedger" rows="5" maxlength="262144" placeholder='{"kind":"ledger.v1","numeric":"decimal","rows":[{"id":"007","delta":"0.25","status":"ok"}]}'></textarea>
          <p class="small muted">Идентификаторы и суммы укажите строками. Модель получит рассчитанные сумму и количество, сами строки останутся на хабе. Для сравнения попросите ответ JSON с полями net и used.</p>
        </details>
      </section>
      <section class="lg-results" aria-labelledby="lgResultTitle"><div class="lg-row"><h3 id="lgResultTitle">Результаты</h3>
        <label class="lg-history"><span class="lg-sr">Выбрать запуск</span><select id="lgHistory"></select></label></div>
        <div id="lgSnapshot"></div></section></div>`;
    this.root.onclick = e => this.click(e);
    this.root.onchange = e => this.change(e);
    this.root.oninput = e => {
      if (e.target.id === "lgSearch") { this.models(); return; }
      if (e.target.id === "lgHelperSearch") { this.helpers(); return; }
      if (e.target.id === "lgBrief") this.clearConsent(true);
      if (["lgTask", "lgLedger"].includes(e.target.id) && (this.mode === "cloud" || $("lgDraft").checked)) this.clearConsent(false);
      if (["lgTask","lgBudget","lgBrief"].includes(e.target.id)) this.controls();
    };
    this.graph(); this.models(); this.helpers(); this.history(); this.snapshot(); this.controls();
  },
  pool() { return this.catalog.filter(row => row.pool === (this.mode === "hybrid" ? "local" : this.mode)); },
  clearConsent(triage) {
    $("lgConsent").checked = false;
    if (triage) $("lgTriageConsent").checked = false;
  },
  members() { return this.pool().filter(row => row.ready && (!this.selected.size || this.selected.has(row.id))); },
  title(row) {
    return [...new Set([row.label, row.model, row.provider].filter(Boolean))].join(" · ") || row.id;
  },
  matching(rows, value) {
    const words = value.trim().toLowerCase().split(/\s+/);
    return rows.filter(row => {
      const text = (this.title(row) + " " + row.id).toLowerCase();
      return words.every(word => text.includes(word));
    });
  },
  helpers() {
    const pool = this.catalog.filter(row => row.pool === "cloud"), select = $("lgHelper");
    const chosen = select.value;
    const visible = this.matching(pool, $("lgHelperSearch").value);
    // Keep an explicit choice when a search hides it. Searching the catalog never changes the recipient.
    const rows = [...visible];
    const selected = pool.find(row => row.id === chosen);
    if (selected && !rows.includes(selected)) rows.unshift(selected);
    const groups = new Map();
    for (const row of rows) {
      const key = row.provider || "Подключённые модели";
      if (!groups.has(key)) groups.set(key, []);
      groups.get(key).push(`<option value="${esc(row.id)}" ${row.ready ? "" : "disabled"}>${esc(this.title(row))}${row.ready ? "" : " · " + esc(row.reason || "недоступна")}</option>`);
    }
    select.innerHTML = '<option value="">Выберите помощника</option>' +
      [...groups].map(([key, options]) => `<optgroup label="${esc(key)}">${options.join("")}</optgroup>`).join("") +
      (this.typesafe.ready ? '<option value="service:typesafe">Только классификатор TypeSafe</option>' : "");
    if (rows.some(r => r.id === chosen && r.ready) || (chosen === "service:typesafe" && this.typesafe.ready)) select.value = chosen;
    $("lgHelperSearch").hidden = pool.length < 8 && !$("lgHelperSearch").value;
    $("lgHelperMatches").textContent = $("lgHelperSearch").value ? `Найдено моделей: ${visible.length}` : "";
  },
  graph() {
    const choices = this.members();
    const roleOptions = role => this.allowedRoles.map(r =>
      `<option value="${esc(r)}" ${role === r ? "selected" : ""}>${esc(this.roles[r] || r)}</option>`).join("");
    const modelOptions = stage => choices.filter(m => this.suits(stage.role, m)).map(m =>
      `<option value="${esc(m.id)}" ${m.id === stage.model ? "selected" : ""}>${esc(this.title(m))}</option>`).join("");
    const nodes = this.stages.map((s,i) => `<li class="lg-stage" data-stage="${i}"><div class="lg-stage-head"><strong>Этап ${i+1}</strong>
      <button type="button" class="lg-icon" data-action="up" aria-label="Этап ${i+1} раньше" ${i === 0 ? "disabled" : ""}>↑</button>
      <button type="button" class="lg-icon" data-action="down" aria-label="Этап ${i+1} позже" ${i === this.stages.length-1 ? "disabled" : ""}>↓</button>
      <button type="button" class="lg-icon" data-action="remove" aria-label="Удалить этап ${i+1}">×</button></div>
      <label>Роль<select data-field="role">${roleOptions(s.role)}</select></label>
      <label>Исполнитель<select data-field="model"><option value="auto">Автовыбор</option>${modelOptions(s)}</select></label></li>`).join("");
    $("lgGraph").innerHTML = nodes ? `<ol class="lg-route">${nodes}</ol>` :
      '<div class="lg-auto" aria-label="Автоматический маршрут"><span>Задача</span><i aria-hidden="true"></i><b>Автоподбор этапов</b><i aria-hidden="true"></i><span>Ответ</span></div>';
    $("lgRouteCount").textContent = nodes ? `${this.stages.length} / ${this.limits.max_stages}` : "Автоматически";
    this.root.querySelector('[data-action="reset-stages"]').hidden = !nodes;
    this.root.querySelector('[data-action="add-stage"]').disabled = this.stages.length >= this.limits.max_stages;
  },
  suits(role, row) {
    // General text LLMs may do code or review even without a measured specialization.
    return role !== "vision" || (row.capabilities || []).includes("vision");
  },
  models() {
    const pool = this.pool(), capNames = {text:"текст",vision:"зрение",code:"код",reason:"анализ",fast:"быстрая"};
    const picker = $("lgPicker"), dest = this.mode === "cloud" ? $("lgCloudPool") : $("lgLocalPool");
    if (picker.parentElement !== dest) dest.append(picker);
    $("lgParticipants").textContent = this.mode === "cloud" ? "Облачные исполнители" : "Локальные исполнители";
    $("lgSearch").hidden = pool.length < 8 && !$("lgSearch").value;
    const visible = this.matching(pool, $("lgSearch").value);
    $("lgPoolCount").textContent = `· ${this.members().length}`;
    $("lgModels").innerHTML = visible.length ? visible.map(m =>
      `<label class="lg-model"><input type="checkbox" data-member="${esc(m.id)}" ${this.selected.has(m.id) ? "checked" : ""} ${m.ready ? "" : "disabled"}>
      <span><b>${esc(this.title(m))}</b><small>${esc((m.capabilities || []).map(k => capNames[k] || k).join(" · "))}${m.ready ? "" : " · " + esc(m.reason || "недоступна")}
      ${Number.isFinite(m.context_tokens) ? " · контекст " + esc(m.context_tokens.toLocaleString("ru")) : ""}</small></span></label>`).join("") :
      `<p class="small muted">${pool.length ? "Совпадений нет." : "В этом пуле пока нет моделей."}</p>`;
    this.selection();
  },
  selection() {
    const chosen = this.pool().filter(row => this.selected.has(row.id));
    $("lgSelection").textContent = chosen.length ? "Выбрано: " + chosen.map(row => this.title(row)).join(", ") :
      `Автовыбор из всех готовых моделей: ${this.members().length}`;
  },
  controls() {
    const members = this.members(), hybrid = this.mode === "hybrid", cloud = this.mode === "cloud";
    const helper = hybrid ? $("lgHelper").value : "", serviceOnly = helper === "service:typesafe";
    const triage = (hybrid || cloud) && this.typesafe.ready && (serviceOnly || $("lgTriage").checked);
    const briefRequired = hybrid || triage;
    const briefLength = [...$("lgBrief").value.trim()].length;
    const minCalls = Math.max(1,this.stages.length) + (triage || serviceOnly ? 1 : 0) + (hybrid && !serviceOnly ? 2 : 0);
    $("lgCloud").hidden = !hybrid && !cloud;
    $("lgHelperRow").hidden = !hybrid;
    this.root.querySelector('[data-action="unlock"]').hidden = !(cloud || hybrid) || !this.catalog.some(r => r.pool === "cloud" && r.requires_stepup);
    $("lgTriageRow").hidden = !(hybrid || cloud) || !this.typesafe.ready || serviceOnly;
    $("lgTriageConsentRow").hidden = !triage;
    $("lgBriefRow").hidden = !briefRequired;
    $("lgBriefCount").textContent = `${briefLength} / 2000 знаков`;
    $("lgDraftRow").hidden = !helper || serviceOnly;
    $("lgConsentText").textContent = cloud ? "Разрешаю передать задачу, изображение и материалы этапов выбранным облачным моделям." :
      serviceOnly ? "Подтверждаю отправку публичного описания только в TypeSafe. Генерация ответа останется локальной." :
      `Разрешаю отправить публичное описание${$("lgDraft").checked ? " и выдержку" : ""} помощнику${helper ? " «" + $("lgHelper").selectedOptions[0].textContent + "»" : ""}.`;
    $("lgMinCalls").hidden = !briefRequired;
    $("lgMinCalls").textContent = `Минимальный бюджет для этого маршрута — ${minCalls}. Сервис и облачная модель могут тарифицироваться отдельно.`;
    const hint = !members.length ? "Нет готовых моделей в выбранном пуле."
      : this.selected.size > this.limits.max_models ? `Выберите до ${this.limits.max_models} участников вручную или оставьте автовыбор.`
      : hybrid && !helper ? "Выберите внешнего помощника."
      : minCalls > $("lgBudget").valueAsNumber ? `Увеличьте бюджет вызовов до ${minCalls} или измените маршрут.`
      : briefRequired && (briefLength < 1 || briefLength > 2000) ? "Введите публичное описание от 1 до 2000 знаков."
      : this.stages.some(s => s.role === "vision") && !this.image && !this.imageBusy ? "Добавьте изображение для этапа «Изображение»."
      : this.image && !members.some(m => this.suits("vision",m)) ? "В выбранной команде нужна модель со зрением." : "";
    $("lgResultWrap").hidden = $("lgExchange").value !== "aml-compact";
    $("lgStart").disabled = this.busy || this.imageBusy || !!hint || !$("lgTask").value.trim() || !$("lgBudget").validity.valid ||
      ((cloud || hybrid) && !$("lgConsent").checked) || (triage && !$("lgTriageConsent").checked);
    if (hint || this.lastHint && $("lgFeedback").textContent === this.lastHint) this.note(hint);
    this.lastHint = hint;
  },
  note(msg) { if ($("lgFeedback")) $("lgFeedback").textContent = msg; },
  click(e) {
    const b = e.target.closest("button[data-action]"); if (!b || b.disabled) return;
    const action = b.dataset.action, i = Number(b.closest("[data-stage]")?.dataset.stage);
    if (action === "start") return this.start();
    if (action === "unlock") return this.unlock(b);
    if (action === "cancel") return this.cancel();
    if (action === "refresh") return this.select(this.run.id);
    if (action === "clear-image") { this.imageSeq++; this.imageBusy = false; this.showImage("", ""); return; }
    if (action === "add-stage") this.stages.push({role:this.allowedRoles.includes("reason") ? "reason" : this.allowedRoles[0], model:"auto"});
    else if (action === "reset-stages") this.stages = [];
    else if (action === "remove") this.stages.splice(i,1);
    else if (action === "up" || action === "down") {
      const j = i + (action === "up" ? -1 : 1);
      [this.stages[i],this.stages[j]] = [this.stages[j],this.stages[i]]; this.graph();
      this.root.querySelector(`[data-stage="${j}"] [data-field="role"]`).focus(); return;
    } else return;
    this.graph();
    this.controls();
    if (action === "add-stage") this.root.querySelector(".lg-stage:last-child select").focus();
    if (action === "remove" || action === "reset-stages") this.root.querySelector('[data-action="add-stage"]').focus();
  },
  change(e) {
    const t = e.target;
    if (t.name === "lgMode") {
      this.mode = t.value; this.selected.clear(); this.stages.forEach(s => { s.model = "auto"; });
      this.clearConsent(true); $("lgTriage").checked = false; $("lgDraft").checked = false; $("lgHelper").value = ""; $("lgBrief").value = "";
      $("lgSearch").value = ""; $("lgHelperSearch").value = ""; this.helpers();
      this.note(""); this.models(); this.graph();
    } else if (t.id === "lgHelper") {
      this.clearConsent(true); $("lgTriage").checked = false; $("lgDraft").checked = false;
    } else if (t.id === "lgDraft" || t.id === "lgTriage") {
      this.clearConsent(t.id === "lgTriage");
    } else if (t.hasAttribute("data-member")) {
      if (this.mode === "cloud") this.clearConsent(false);
      const id = t.dataset.member;
      if (t.checked) this.selected.add(id); else this.selected.delete(id);
      const allowed = new Set(this.members().map(r=>r.id));
      this.stages.forEach(s => { if (!allowed.has(s.model)) s.model = "auto"; }); this.graph();
      $("lgPoolCount").textContent = "· " + this.members().length; this.selection();
    } else if (t.dataset.field) {
      if (this.mode === "cloud" && t.dataset.field === "model") this.clearConsent(false);
      const stage = this.stages[Number(t.closest("[data-stage]").dataset.stage)];
      stage[t.dataset.field] = t.value;
      if (t.dataset.field === "role") { if (!this.members().some(m => m.id === stage.model && this.suits(stage.role,m))) stage.model = "auto"; this.graph(); }
    } else if (t.id === "lgHistory") { this.select(t.value); return; }
    else if (t.id === "lgImage") { this.attach(t.files[0]); return; }
    this.controls();
  },
  async unlock(btn) {
    const gen = this.generation;
    btn.disabled = true;
    try {
      await Stepup.confirm("Подтвердите пароль для доступа к моделям CLI в Легионе.");
      if (gen !== this.generation) return;
      const boot = await api("/api/legion");
      if (gen !== this.generation) return;
      this.catalog = boot.catalog; this.typesafe = boot.services?.typesafe || {};
      const ready = new Set(this.pool().filter(row => row.ready).map(row => row.id));
      this.selected = new Set([...this.selected].filter(id => ready.has(id)));
      this.stages.forEach(s => { if (!ready.has(s.model)) s.model = "auto"; });
      this.clearConsent(true); this.models(); this.helpers(); this.graph(); this.controls();
    } catch (err) { if (gen === this.generation) this.note(err.message); }
    finally { if (gen === this.generation) btn.disabled = false; }
  },
  showImage(url,name) {
    this.image = url; $("lgImageInfo").textContent = name;
    if (this.mode === "cloud" || $("lgDraft").checked) this.clearConsent(false);
    if (!url) $("lgImage").value = "";
    this.root.querySelector('[data-action="clear-image"]').hidden = !url;
    this.controls();
  },
  async attach(file) {
    if (!file) return;
    const gen = this.generation, seq = ++this.imageSeq;
    this.imageBusy = true; this.showImage("", "Подготовка изображения…");
    let bitmap;
    try {
      if (!["image/png","image/jpeg","image/webp"].includes(file.type) || file.size > 20*1024*1024)
        throw new Error("Выберите PNG, JPEG или WebP до 20 МиБ.");
      bitmap = await createImageBitmap(file);
      const canvas = document.createElement("canvas");
      let scale = Math.min(1, 1280 / Math.max(bitmap.width,bitmap.height));
      for (let attempt = 0; attempt < 7; attempt++, scale *= 0.7) {
        canvas.width = Math.max(1, Math.round(bitmap.width*scale)); canvas.height = Math.max(1, Math.round(bitmap.height*scale));
        const ctx = canvas.getContext("2d"); ctx.fillStyle = "#fff"; ctx.fillRect(0,0,canvas.width,canvas.height); ctx.drawImage(bitmap,0,0,canvas.width,canvas.height);
        const url = canvas.toDataURL("image/jpeg",0.84);
        if (url.length <= 4 * Math.floor(512*1024/3) + 23) {
          if (gen === this.generation && seq === this.imageSeq) this.showImage(url, file.name);
          return;
        }
      }
      throw new Error("Не удалось уменьшить изображение до 512 КиБ.");
    } catch (err) {
      if (gen === this.generation && seq === this.imageSeq) {
        this.showImage("","");
        this.note(err.name === "InvalidStateError" ? "Браузер не смог прочитать изображение. Выберите другой файл." : err.message);
      }
    } finally {
      bitmap?.close();
      if (gen === this.generation && seq === this.imageSeq) { this.imageBusy = false; this.controls(); }
    }
  },
  history() {
    const el = $("lgHistory");
    const options = this.runs.map(r => `<option value="${esc(r.id)}">${esc((r.task || r.id).slice(0,72))} · ${esc(this.states[r.status] || r.status)}</option>`).join("");
    if (el.dataset.version !== options) { el.innerHTML = options; el.dataset.version = options; }
    el.hidden = !this.runs.length;
    if (this.run) el.value = this.run.id;
  },
  async start() {
    if ($("lgStart").disabled) return;
    const gen = this.generation;
    const body = {action:"start",mode:this.mode,task:$("lgTask").value.trim(),max_calls:$("lgBudget").valueAsNumber,exchange_format:$("lgExchange").value,
      models:[...this.selected],stages:this.stages.map(s => ({...s}))};
    if (this.ledgerAvailable && $("lgLedger").value.trim()) {
      try {
        const parsed = JSON.parse($("lgLedger").value);
        if (!parsed || Array.isArray(parsed) || typeof parsed !== "object")
          throw new Error("object");
        body.ledger_contract = $("lgLedger").value;
      } catch {
        this.note("Проверьте JSON с данными и правилами реестра.");
        return;
      }
    }
    if (body.exchange_format === "aml-compact" && $("lgResultFields").value.trim()) {
      try {
        body.result_fields = JSON.parse($("lgResultFields").value);
        if (!body.result_fields || Array.isArray(body.result_fields) || typeof body.result_fields !== "object")
          throw new Error("object");
      } catch {
        this.note("Укажите поля и типы в JSON-объекте, например {\"ticket\":\"string\"}.");
        return;
      }
    }
    if ($("lgProject").value.trim()) body.project = $("lgProject").value.trim();
    if (this.image) body.image = this.image;
    if (this.mode !== "local") body.cloud_confirmed = $("lgConsent").checked;
    if (this.mode === "hybrid" || (this.mode === "cloud" && $("lgTriage").checked)) {
      body.public_brief = $("lgBrief").value.trim();
      body.use_typesafe = $("lgTriageConsent").checked && ($("lgTriage").checked || $("lgHelper").value === "service:typesafe");
    }
    if (this.mode === "hybrid") {
      body.cloud_helper = $("lgHelper").value;
      body.share_draft = body.cloud_helper !== "service:typesafe" && $("lgDraft").checked;
    }
    this.busy = true;
    this.clearConsent(true);
    this.controls(); this.note("Отправка задачи…");
    try {
      const {run} = await api("/api/legion",body);
      if (gen !== this.generation) return;
      this.runs = [run,...this.runs.filter(r=>r.id !== run.id)];
      this.note("Задача добавлена в очередь."); this.select(run.id);
    } catch (err) { if (gen === this.generation) this.note(err.message); }
    finally { if (gen === this.generation) { this.busy = false; this.controls(); } }
  },
  async select(id) {
    const seq = ++this.sequence, gen = this.generation;
    clearTimeout(this.timer);
    this.run = this.runs.find(r=>r.id === id) || {id}; this.detailKey = null; this.history(); this.snapshot();
    const poll = async () => {
      try {
        const {run} = await api("/api/legion?id=" + encodeURIComponent(id));
        if (gen !== this.generation || seq !== this.sequence) return;
        this.run = run; this.runs = this.runs.map(r=>r.id === id ? {...r,status:run.status} : r);
        this.history();
        const snapshot = JSON.stringify(run);
        if (snapshot !== this.detailKey) { this.detailKey = snapshot; this.snapshot(); }
        if (this.active(run.status)) this.timer = setTimeout(poll, 1200);
      } catch (err) {
        if (gen !== this.generation || seq !== this.sequence) return;
        this.note("Не удалось обновить запуск. " + err.message); this.snapshot();
      }
    };
    await poll();
  },
  async cancel() {
    if (!this.run || !this.active(this.run.status)) return;
    const id = this.run.id, gen = this.generation, seq = this.sequence;
    const btn = this.root.querySelector('[data-action="cancel"]'); if (btn) btn.disabled = true;
    try {
      await api("/api/legion",{action:"cancel",id});
      if (gen === this.generation && seq === this.sequence) this.select(id);
    } catch (err) { if (gen === this.generation && seq === this.sequence) { this.note(err.message); if (btn) btn.disabled = false; } }
  },
  verification(r) {
    const v = r.verification;
    if (!v) return "";
    const labels = {verified:"Результат модели подтверждён",mismatch:"Результат модели отличается от вычисления",
      invalid:"Ответ модели не удалось сравнить",unsupported:"Формат проверки не поддерживается",
      cancelled:"Проверка отменена",not_checked:"Проверка не выполнена",
      not_requested:"Программная проверка для этой задачи не выполнялась"};
    const value = v.value ? '<pre class="lg-output">' + esc(JSON.stringify(v.value, null, 2)) + '</pre>' : "";
    const original = typeof v.model_answer === "string" ? '<details><summary>Исходный ответ модели</summary><pre class="lg-output">' + esc(v.model_answer) + '</pre></details>' : "";
    const method = v.method === "arithmetic" ? '<p class="small muted">Точный расчёт калькулятором хаба.</p>' : "";
    const claims = Array.isArray(v.wrong_claims) && v.wrong_claims.length ? '<p>Неверные равенства в ответе:</p><ul>'
      + v.wrong_claims.map(c => '<li class="mono">' + esc(c.expression) + ' = ' + esc(c.stated) + ' → точно ' + esc(c.exact) + '</li>').join("") + '</ul>' : "";
    return '<details class="lg-detail" open><summary>Проверка результата</summary><p>'
      + esc(labels[v.status] || v.status) + '</p>' + method + value + claims + original + '</details>';
  },
  evidence(s) {
    const e = s.evidence;
    if (!e) return "";
    const unitName = e.unit === "tokens" ? "токенов" : e.unit === "utf8_bytes" ? "байт UTF-8" : "";
    const parts = [];
    if (Number.isFinite(e.units)) parts.push("Передано " + e.units.toLocaleString("ru") + " " + unitName);
    if (typeof e.cache_hit === "boolean") parts.push(e.cache_hit ? "пакет из кэша" : "новый пакет");
    if (Array.isArray(e.refs)) parts.push("отрывков " + e.refs.length);
    if (e.omitted?.length) parts.push("источников с пропусками " + e.omitted.length);
    if (e.source_coverage) {
      const c = e.source_coverage;
      parts.push("полностью " + (c.complete?.length || 0) + " · частично " + (c.partial?.length || 0)
        + " · не вошли " + (c.absent?.length || 0) + " · пустые " + (c.empty?.length || 0));
    }
    return parts.length ? '<p class="small muted">'+esc(parts.join(" · "))+'</p>' : "";
  },
  snapshot() {
    const el = $("lgSnapshot"), r = this.run;
    if (!r) { el.innerHTML = '<p class="muted lg-empty">Здесь появятся ответ команды и результаты этапов.</p>'; return; }
    const open = new Set([...el.querySelectorAll("details[open]")].map(d=>d.dataset.key));
    const detail = (key,title,html) => `<details class="lg-detail" data-key="${esc(key)}" ${open.has(String(key)) ? "open" : ""}><summary>${title}</summary>${html}</details>`;
    const val = (n,suffix="") => Number.isFinite(n) ? n.toLocaleString("ru")+suffix : "не измерено";
    const state = s => esc(this.states[s] || s || "Запрашиваем");
    const m = r.metrics || {};
    const progress = new Map();
    (r.events || []).forEach(event => { if (event.id) progress.set(event.id,event); });
    const steps = r.steps?.length ? r.steps : [...progress.values()];
    const stats = [["Вызовы", Number.isFinite(m.calls) ? `${m.calls} / ${m.max_calls ?? "?"}` : "не измерено"],
      ["Входные токены",val(m.prompt_tokens)],["Выходные токены",val(m.completion_tokens)],["Общее время",val(m.elapsed_ms," мс")]];
    const known = (total,subtotal) => Number.isFinite(total) || !Number.isFinite(subtotal) ? val(total)
      : "не измерено полностью · учтено " + val(subtotal);
    stats[1][1] = known(m.prompt_tokens,m.known_prompt_tokens);
    stats[2][1] = known(m.completion_tokens,m.known_completion_tokens);
    if (Number.isFinite(m.cached_prompt_tokens) || m.provider_cache_reports > 0)
      stats.push(["Вход из кэша провайдера",known(m.cached_prompt_tokens,m.known_cached_prompt_tokens)]);
    const resources = [["cpu_pct","CPU","%"],["gpu_pct","GPU","%"],["ram_used_mb","RAM"," МиБ"],["vram_used_mb","VRAM"," МиБ"]];
    const caps = (r.resources || []).map(row => {
      const h = row.resource || row, name = row.label || row.model || row.id || "Узел";
      const items = resources.map(([k,label,unit])=> label + " " + val(h[k],unit) +
        (Number.isFinite(h["peak_"+k]) ? " (макс. " + val(h["peak_"+k],unit) + ")" : ""));
      const net = h.network || {};
      for (const [key,label,unit] of [["latency_ms","Отклик агента"," мс"],["up_mbps","Отправка к узлу"," Мбит/с"],["down_mbps","Получение с узла"," Мбит/с"]])
        if (Number.isFinite(net[key])) items.push(label + " " + val(net[key],unit));
      return `<div class="lg-metric-row"><b>${esc(name)}</b><span>${esc(items.join(" · "))}</span></div>`;
    }).join("");
    el.innerHTML = `<div class="lg-run-head"><strong>${esc(r.task || r.id)}</strong><span class="lg-state">${state(r.status)}</span>
      <span class="small muted">${r.mode === "cloud" ? "Облако" : r.mode === "hybrid" ? "Гибридный" : "Локально"}${r.exchange_format ? " · " + esc(r.exchange_format === "text" ? "обычный текст" : r.exchange_format.toUpperCase()) : ""}</span>
      <button type="button" data-action="refresh" class="btn sm">Обновить</button>
      ${this.active(r.status) ? '<button type="button" data-action="cancel" class="btn sm danger">Отменить запуск</button>' : ""}</div>
      <div class="lg-stats">${stats.map(([k,v])=>`<div><small>${k}</small><b>${esc(v)}</b></div>`).join("")}</div>
      ${this.verification(r)}
      ${r.error ? '<p class="lg-error">'+esc(r.error)+'</p>' : ""}
      ${(r.warnings || []).map(w=>'<p class="lg-error">'+esc(w)+'</p>').join("")}
      ${r.answer ? '<h4>Ответ команды</h4><pre class="lg-output">'+esc(r.answer)+'</pre>' : ""}
      ${steps.map((s,i)=>detail("step-"+(s.id || i),`<b>${esc(this.stageNames[s.stage] || this.roles[s.role] || s.stage)}</b> · ${esc(s.label || s.model || "Автовыбор")} · ${state(s.status)}`,
        `<p>${esc(s.task || "")}</p><p class="small muted">Вход ${val(s.prompt_tokens)} · Выход ${val(s.completion_tokens)}${Number.isFinite(s.cached_prompt_tokens) ? " · Вход из кэша " + val(s.cached_prompt_tokens) : ""} · Время ${val(s.elapsed_ms," мс")} · Контекст ${val(s.context_chars," зн.")}${s.tools && s.tools.calc ? " · Калькулятор: " + val(s.tools.calc) : ""}${s.thinking ? " · модель рассуждала вместо ответа" : ""}${s.served_model ? " · Ответила: " + esc(s.served_model) : ""}</p>${this.evidence(s)}<pre class="lg-output">${esc(s.output || s.detail || "")}</pre>`)).join("")}
      ${detail("resources","Телеметрия участников",caps || "<p>Не измерено</p>")}
      ${Number.isFinite(m.packets) || Number.isFinite(m.cache_hits) ? detail("compression","Пакеты контекста",
        `<p>Пакеты ${val(m.packets)} · Из кэша ${val(m.cache_hits)} · Объём ${val(m.context_units, m.context_unit === "utf8_bytes" ? " байт UTF-8" : m.context_unit === "tokens" ? " токенов" : "")}</p>`) : ""}
      ${r.events?.length ? detail("events","Журнал этапов",r.events.map(v=>`<div class="lg-metric-row"><span>${esc(this.stageNames[v.stage] || this.roles[v.role] || v.stage)} · ${esc(v.label || v.model || "")}</span><b>${state(v.status)}</b></div>`).join("")) : ""}`;
  }
};
