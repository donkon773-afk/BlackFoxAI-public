"use strict";
// Студия разработки: чаты с любыми моделями по отдельности или вместе. Все тексты — через esc()/md(), идентификаторы — через data-*.
// Схема: модели — нейроны, связь A → B значит «B получает ответ A». Состояние работы приходит с хаба (seats, flows) и применяется
// классами к уже нарисованному SVG: полная перерисовка оборвала бы анимации импульсов.
const StudioUI = {
  FIT_MIN: 460,       // px от верха Студии до низа панели: меньше — полосы разделов уезжают вверх, Студия занимает всю панель
  el: null, data: null, chat: null, projectOpen: {}, rev: 0, items: new Map(), order: [], timer: 0, running: false, sending: false, files: [], paneTab: "artifacts", paneOpen: false,
  selected: "", seats: {}, flows: {}, brainOpen: true, brainFitted: false, palette: [], paletteAt: 0, screenAt: 0, pollFailed: false, renderError: "",
  // Запуск: одно обещание на всех, причина сбоя показывается в ленте вместе с кнопкой повтора.
  booting: null, bootError: "",
  // Поколения: ответ, опоздавший к смене чата, вкладки панели или к более новому запросу, отбрасывается.
  pollGen: 0, paneGen: 0,
  // Сохранение схемы: один запрос в полёте, из очереди уходит последнее значение чата. graphEpoch меняется при правке и после сохранения:
  // ответ, начатый раньше, схему не трогает. graphBase — последняя подтверждённая сервером схема текущего чата.
  graphQueue: new Map(), graphBusy: false, graphEpoch: 0, graphBase: "",
  artView: null, artSign: "", filesDir: "", fileShown: "", pcNode: "",

  async act(action, body) { return api("/api/studio", { action, ...(body || {}) }); },
  try(fn) { return Promise.resolve().then(fn).catch(e => UI.toast(esc(e.message || "Ошибка запроса"), "err")); },
  seat(id) { return this.chat?.participants.find(s => s.id === id); },

  mount(el) {
    this.el = el;
    el.innerHTML = `<div class="st-wrap"><div class="st-root" id="stRoot">
      <aside class="st-side"><div class="st-split" data-split="side" role="separator" aria-orientation="vertical" tabindex="0" aria-label="Ширина списка чатов" title="Тяните, чтобы изменить размер. Двойной щелчок вернёт исходный"></div><div class="st-side-top"><button class="st-icon st-side-close" data-st="side-close" title="Закрыть список" aria-label="Закрыть список чатов">✕</button><button class="btn sm" data-st="chat-new">+ Чат</button><button class="btn sm" data-st="project-new">+ Проект</button></div>
        <div class="st-list" id="stList"></div><div class="st-side-foot"><button class="btn sm ghost" data-st="settings">⚙ Настройки</button></div></aside>
      <main class="st-main"><div class="st-head"><button class="st-icon" data-st="side" aria-label="Чаты">☰</button><h2 id="stTitle">Студия</h2><span class="st-status" id="stStatus" aria-live="polite"></span>
          <select id="stShow" aria-label="Показать ветку" hidden></select><select id="stMode" aria-label="Режим"></select><button class="st-icon" data-st="brain" title="Нейросхема" aria-label="Нейросхема">🧠</button><button class="st-icon" data-st="pane" title="Панель" aria-label="Панель">▤</button></div>
        <section class="st-brain" id="stBrain" hidden><div class="st-brain-bar"><div class="seg mini" id="stPresets"><button data-preset="parallel" title="Каждая модель отвечает сама">Параллельно</button><button data-preset="chain" title="Каждая получает ответ предыдущей">Цепочка</button><button data-preset="council" title="Все отвечают, последняя подводит итог">Консилиум</button><button data-preset="rounds" title="Модели обсуждают в несколько кругов и видят ответы друг друга">Круги</button><button data-preset="branches" title="Каждая модель в своей ветке: они не видят ответов друг друга">Ветки</button></div>
            <button class="btn sm" data-st="mode-edit" title="Ветки, круги, условия остановки и вход каждой модели">⚙ Свой режим</button><button class="btn sm ghost" data-st="templates" title="Готовые схемы для разных задач">Шаблоны</button><span class="grow small muted" id="stHint">Тяните нейрон, чтобы переставить. Точка справа проводит связь, связь назад передаёт ответ на следующий круг. Клик по связи убирает её. Крестик на нейроне или Delete убирает модель. С клавиатуры: Tab и Enter на нейроне.</span><select id="stAdd" aria-label="Добавить модель"></select><button class="btn sm ghost" data-st="team-save" title="Новые чаты начнутся с этой схемы">Запомнить схему</button></div>
          <div class="st-map" id="stMap"></div><div class="st-inspect" id="stInspect" hidden></div><div class="st-split" data-split="map" role="separator" aria-orientation="horizontal" tabindex="0" aria-label="Высота нейросхемы" title="Тяните, чтобы изменить размер. Двойной щелчок вернёт исходный"></div></section>
        <div class="st-log" id="stLog" aria-live="polite"></div>
        <div class="st-composer" id="stComposer"><div class="st-palette" id="stPalette" hidden></div><div class="st-agent" id="stAgent" hidden></div><div class="st-chips" id="stChips"></div>
          <div class="pw-panel" id="stParallel" hidden></div>
          <textarea class="st-input" id="stInput" rows="2" placeholder="Сообщение. / — команды и скиллы. Файлы можно перетащить или вставить." aria-label="Сообщение"></textarea>
          <div class="st-tools"><input type="file" id="stFile" multiple hidden><button class="st-icon" data-st="attach" title="Приложить файлы" aria-label="Приложить файлы">📎</button>
            <button class="st-icon" data-st="slash" title="Команды и скиллы" aria-label="Команды и скиллы">/</button><button class="st-icon" data-st="agents" title="Агенты: кодер, ревьюер, Defender и другие — работают с любой моделью" aria-label="Агенты">🤖</button><button class="st-icon" data-st="computer" id="stComputer" title="Управление компьютером" aria-label="Управление компьютером">🖥</button>
            <button class="st-icon" data-st="dictate" id="stDictate" title="Надиктовать текст" aria-label="Надиктовать">🎤</button><button class="st-icon" data-st="voice-msg" id="stVoiceMsg" title="Голосовое сообщение: отправится само" aria-label="Голосовое сообщение">🎙</button>
            <button class="st-icon" data-st="talk" id="stTalk" title="Голосовой разговор" aria-label="Голосовой разговор">🗣</button><span class="grow"></span>
            <button class="btn sm" data-st="stop" id="stStop" hidden>Остановить</button><button class="btn sm" data-st="send" id="stSend">Отправить</button></div></div></main>
      <aside class="st-pane" id="stPane" hidden><div class="st-split" data-split="pane" role="separator" aria-orientation="vertical" tabindex="0" aria-label="Ширина правой панели" title="Тяните, чтобы изменить размер. Двойной щелчок вернёт исходный"></div><div class="st-pane-tabs" id="stPaneTabs">${[["artifacts", "Артефакты"], ["files", "Файлы"], ["changes", "Изменения"], ["computer", "Компьютер"]].map(([k, v]) => `<button data-pane="${k}">${v}</button>`).join("")}<button data-st="pane">✕</button></div><div class="st-pane-body" id="stPaneBody"></div></aside>
      <div class="st-scrim"></div>
    </div></div><dialog class="st-dialog" id="stDialog" aria-labelledby="stDlgTitle"></dialog>`;
    el.addEventListener("click", e => this.onClick(e));
    this.parallel = new ParallelWork($("stParallel"), this.act.bind(this), (msg, kind) => UI.toast(esc(msg), kind));
    $("stMode").onchange = () => {
      if (!this.chat) { $("stMode").value = "chat"; return UI.toast("Сначала создайте чат", "err"); }
      const chat = this.chat, mode = $("stMode").value;
      this.renderParallel();
      this.try(async () => {
        try { await this.patch({ mode }); }
        finally {
          if (chat === this.chat) { $("stMode").value = chat.mode || "chat"; this.renderParallel(); }
        }
      });
    };
    $("stAdd").onchange = () => { const v = $("stAdd").value; $("stAdd").value = ""; if (v) this.addSeat(Number(v)); };
    $("stShow").onchange = e => this.showBranch(e.target.value);
    $("stPresets").onclick = e => { const b = e.target.closest("[data-preset]"); if (b) this.preset(b.dataset.preset); };
    const input = $("stInput");
    input.addEventListener("input", () => { this.grow(); this.updatePalette(); });
    input.addEventListener("keydown", e => this.onKey(e));
    input.addEventListener("paste", e => { const f = [...(e.clipboardData?.files || [])]; if (f.length) { e.preventDefault(); this.try(() => this.upload(f)); } });
    const box = $("stComposer");
    box.addEventListener("dragover", e => { e.preventDefault(); box.classList.add("drop"); });
    box.addEventListener("dragleave", () => box.classList.remove("drop"));
    box.addEventListener("drop", e => { e.preventDefault(); box.classList.remove("drop"); const f = [...e.dataTransfer.files]; this.try(() => this.upload(f)); });
    $("stFile").onchange = e => { const f = [...e.target.files]; e.target.value = ""; this.try(() => this.upload(f)); };
    StudioGraph.bind(this);
    StudioVoice.init(this);
    StudioLayout.bind($("stRoot"));
    const panel = el.closest(".tp-sub");
    if (panel && typeof ResizeObserver === "function") new ResizeObserver(() => this.fit()).observe(panel);    // показ раздела, поворот экрана, клавиатура
  },
  show() { this.fit(); if (!this.data) this.try(() => this.boot()); else if (this.chat) { StudioGraph.draw(); this.poll(); } },
  // Уход из вкладки или раздела: микрофон и озвучка выключаются, опрос останавливается.
  leave() { clearTimeout(this.timer); this.pollGen++; StudioVoice.stop(); $("stRoot").closest(".tp")?.classList.remove("st-compact"); },
  // Высота считается от настоящего верха Студии: над ней шапка хаба и полосы разделов, их высота зависит от экрана, а снизу панель кончается над навигацией телефона.
  fit() {
    const root = $("stRoot"), panel = root.closest(".tp-sub"), tp = root.closest(".tp");
    if (!panel || !tp || !root.clientWidth) return;
    tp.classList.remove("st-compact");
    const free = Math.floor(panel.getBoundingClientRect().bottom - root.getBoundingClientRect().top - panel.scrollTop);
    if (free >= this.FIT_MIN) return root.style.setProperty("--st-h", free + "px");
    tp.classList.add("st-compact");
    const style = getComputedStyle(tp), top = parseFloat(style.paddingTop);
    root.style.setProperty("--st-h", tp.clientHeight - top - parseFloat(style.paddingBottom) + "px");
    tp.scrollTop += root.getBoundingClientRect().top - tp.getBoundingClientRect().top - top;
  },
  // Раздел зовёт show() при каждом показе, поэтому запуск один на всех. Без данных действий нет: они писали бы на сервер и падали на null.
  boot() { return this.booting ||= this.load().finally(() => { this.booting = null; }); },
  async load() {
    this.fitBrain();
    this.bootError = "";
    if (!this.data) this.renderChat();
    try {
      this.data = await this.act("bootstrap");
      this.renderList(); this.fillControls();
    } catch (e) {
      console.error("Студия: запуск не удался", e);
      this.data = null; this.chat = null; this.bootError = e.message || "Ошибка запроса";
      return this.renderChat();
    }
    const first = this.data.chats[0];
    if (first) await this.open(first.id); else this.renderChat();
  },
  ready() {
    if (!this.data) UI.toast(this.booting ? "Студия загружается, подождите" : "Студия не загрузилась: нажмите «Повторить»", "err");
    return !!this.data;
  },
  // На телефоне и в альбомной ориентации схема закрыта по умолчанию: лента и поле ввода важнее. Порог ширины тот же, что у узкой раскладки в CSS. Дальше выбор за кнопкой 🧠.
  fitBrain() {
    if (this.brainFitted || !$("stRoot").clientWidth) return;
    this.brainFitted = true;
    if (this.narrow() || $("stRoot").clientHeight < 400) this.brainOpen = false;
  },
  narrow() { return $("stRoot").clientWidth < 640; },
  closeSide() { $("stRoot").classList.remove("side-open"); },
  fillControls() {
    const d = this.data;
    $("stMode").innerHTML = d.modes.map(m => `<option value="${esc(m.id)}" title="${esc(m.hint)}">${esc(m.name)}</option>`).join("");
    $("stMode").value = this.chat?.mode || "chat";
    const sides = { local: "Узлы", own: "Свои модели", go: "OpenCode Go", paid: "OpenCode, оплата по токенам", cloud: "Облако", cli: "CLI" };
    $("stAdd").innerHTML = '<option value="">+ Модель</option>' + Object.entries(sides).map(([k, label]) => {
      const rows = d.models.map((m, i) => [m, i]).filter(([m]) => m.side === k);
      return rows.length ? `<optgroup label="${label}">${rows.map(([m, i]) => `<option value="${i}" ${m.ready ? "" : "disabled"}>${esc(m.name + (!m.ready && m.why ? " — " + m.why : ""))}</option>`).join("")}</optgroup>` : "";
    }).join("");
    $("stComputer").hidden = !d.computer_nodes.length;
  },

  // ---- список ----
  renderList() {
    const d = this.data, row = c => `<div class="st-chat-row"><button class="st-chat ${this.chat?.id === c.id ? "active" : ""}" data-chat="${esc(c.id)}"><span>${esc(c.title)}</span>${d.running[c.id] ? "<i></i>" : ""}</button><button class="st-chat-del" data-chat-del="${esc(c.id)}" title="Удалить чат" aria-label="Удалить чат ${esc(c.title)}">×</button></div>`;
    const free = d.chats.filter(c => !c.project_id);
    $("stList").innerHTML = d.projects.map(p => `<div class="st-group"><div class="st-group-h"><span>${esc(p.name)}</span><span class="grow"></span><button data-st="chat-in" data-project="${esc(p.id)}" title="Новый чат в проекте" aria-label="Новый чат в проекте">+</button><button data-st="project-edit" data-project="${esc(p.id)}" title="Настроить проект" aria-label="Настроить проект">⚙</button></div>${d.chats.filter(c => c.project_id === p.id).map(row).join("")}</div>`).join("") +
      `<div class="st-group"><div class="st-group-h">Чаты</div>${free.map(row).join("") || '<div class="st-note">Пока пусто</div>'}</div>`;
  },
  async deleteChat(id) {
    const chat = this.data.chats.find(c => c.id === id);
    if (!chat || !confirm(`Удалить чат «${chat.title}» вместе с вложениями и артефактами?`)) return;
    const r = await this.act("chat_delete", { id }).catch(e => { if (e.status === 404) return {}; throw e; });      // уже удалён на другом устройстве
    await this.dropChat(id);
    if (r.session_id) UI.toast("Чат удалён. Ветка с изменениями осталась во вкладке «Код»");
  },
  async dropChat(id) {
    this.data.chats = this.data.chats.filter(c => c.id !== id);
    if (this.chat?.id === id) await this.open(this.data.chats[0]?.id || ""); else this.renderList();
  },
  async newChat(projectId) {
    this.closeSide();
    const r = await this.act("chat_create", { project_id: projectId || "" });
    this.data.chats.unshift(r.chat);
    await this.open(r.chat.id); $("stInput").focus();
    // Компьютер, которым человек в прошлый раз разрешил управлять моделям, переходит в новый чат с видимым уведомлением:
    // иначе флажок нужно ставить в каждом чате заново, про него забывают, и модель молча остаётся без экрана.
    const last = this.savedComputer();
    if (last && this.chat && this.chat.id === r.chat.id) this.try(() => this.giveComputer(last));
  },
  savedComputer() {
    let key = "";
    try { key = localStorage.getItem("bf.studio.computer") || ""; } catch (e) {}
    return this.data.computer_nodes.some(n => n.key === key) ? key : "";
  },
  async open(id) {
    if (this.chat && this.chat.id !== id) StudioVoice.stop();
    this.chat = this.data.chats.find(c => c.id === id) || null;
    this.pollGen++; this.paneGen++;
    this.rev = 0; this.items.clear(); this.order = []; this.seats = {}; this.flows = {}; this.rounds = {}; this.branchView = ""; this.selected = ""; this.running = false;
    this.graphBase = ""; this.artView = null; this.filesDir = ""; this.fileShown = ""; this.pcNode = ""; this.screenAt = 0;
    StudioGraph.drag = null; $("stMap").classList.remove("linking", "st-moving", "st-placed");
    $("stStatus").textContent = ""; $("stStop").hidden = true; $("stSend").hidden = false;
    $("stPaneBody").replaceChildren();
    this.renderList(); this.renderChat();
    if (this.paneOpen) this.renderPane();
    await this.poll();
  },
  renderChat() {
    const c = this.chat;
    this.graphChanged?.();
    $("stTitle").textContent = c ? c.title : "Студия";
    $("stMode").value = c?.mode || "chat";
    this.renderParallel();
    $("stComputer").classList.toggle("on", !!c?.computer_node);
    $("stBrain").hidden = !this.brainOpen || !c;
    $("stInspect").hidden = true;
    this.renderAgent();
    if (!c) $("stMap").replaceChildren();     // схема удалённого чата не должна остаться на экране
    StudioGraph.draw();
    this.renderLog();
  },
  renderParallel() {
    const active = $("stMode").value === "parallelFiles";
    this.parallel?.render(active, this.chat, this.chat?.participants || [], this.data?.role, this.running, this.seats);
    $("stInput").placeholder = active ? "Общие указания для всех моделей (по желанию)" : "Сообщение. / — команды и скиллы. Файлы можно перетащить или вставить.";
    $("stSend").textContent = active ? "Запустить модели" : "Отправить";
  },
  async patch(fields) {
    const chat = this.chat, epoch = this.graphEpoch;
    const r = await this.act("chat_update", { id: chat.id, ...fields });
    this.applyChat(chat, r.chat, epoch);
    return r.chat;
  },
  // Режим работы целиком: всё, что уходит на сервер одной правкой.
  graphOf(c) { return { participants: c.participants, links: c.links, loops: c.loops || [], branches: c.branches || [], run: c.run || "together" }; },
  graphDirty(chat) { return this.graphBusy || this.graphQueue.has(chat.id) || !!StudioGraph.drag; },
  // Поля чата с сервера. Схема принимается, только если нет своих правок и ответ начат после последней из них, иначе он откатил бы её.
  applyChat(chat, fresh, epoch) {
    const { participants, links, loops, branches, run, ...rest } = fresh, graph = this.graphOf({ participants, links, loops, branches, run });
    Object.assign(chat, rest);
    if (chat !== this.chat || epoch !== this.graphEpoch || this.graphDirty(chat)) return;
    this.graphBase = JSON.stringify(graph);
    if (JSON.stringify(this.graphOf(chat)) === this.graphBase) return;
    Object.assign(chat, graph);
    StudioGraph.draw();
    this.graphChanged?.();
  },

  // ---- лента ----
  async poll() {
    if (!this.chat) return;
    const id = this.chat.id, gen = ++this.pollGen, epoch = this.graphEpoch;
    clearTimeout(this.timer);
    let r = null;
    try { r = await this.act("poll", { chat_id: id, after: this.rev }); }
    catch (e) {
      if (gen !== this.pollGen) return;
      if (e.status === 404) { UI.toast("Чат удалён на другом устройстве"); return this.dropChat(id); }
      this.pollFailed = true;           // ход идёт на сервере и без нас: running меняет только ответ сервера
      $("stStatus").textContent = "Нет ответа хаба: " + (e.message || "ошибка запроса");
    }
    if (gen !== this.pollGen) return;
    if (r) {
      this.pollFailed = false;
      try { this.applyPoll(r, epoch); this.renderError = ""; }
      catch (e) {
        console.error("Студия: ошибка отрисовки", e);
        const text = "Студия не смогла показать обновление: " + (e.message || e);
        if (text !== this.renderError) { this.renderError = text; UI.toast(esc(text), "err"); }
      }
    }
    if (UI.tab === "terminal" && Term.sub === "dev" && HubWorkspace.page === "studio" && this.chat?.id === id) this.timer = setTimeout(() => this.poll(), this.pollFailed ? 2000 : this.running ? 500 : 4000);
  },
  // Сбой отрисовки элемента не задерживает состояние хода: иначе интерфейс вечно показывал бы работу, а отправка была бы закрыта.
  applyPoll(r, epoch) {
    let failed = null;
    for (const it of r.items) { this.putItem(it); failed = this.safeItem(it) || failed; }
    this.rev = r.rev;
    const was = this.running;
    this.running = r.running;
    $("stStatus").textContent = r.running ? r.status : "";
    $("stStop").hidden = !r.running; $("stSend").hidden = r.running;
    // Без хода сервер отдаёт итог последнего хода: связи и нейроны показывают его до следующей отправки.
    this.seats = r.seats || {}; this.flows = r.flows || {}; this.rounds = r.rounds || {};
    this.applyChat(this.chat, r.chat, epoch);
    this.renderParallel();
    $("stTitle").textContent = this.chat.title;
    this.renderAgent();
    this.syncRunning(r.running_chats || []);
    StudioGraph.state(r.running);
    if (was && !r.running) { StudioVoice.finished(this); this.refreshPane(); }
    if (r.screen_at && this.paneTab === "computer" && this.paneOpen && r.screen_at !== this.screenAt) { this.screenAt = r.screen_at; this.try(() => this.updateScreen()); }
    if (failed) throw failed;           // poll покажет тост один раз
  },
  // Опрашивается только открытый чат, поэтому точки в списке обновляются по общему перечню работающих чатов.
  syncRunning(rows) {
    const next = Object.fromEntries(rows.map(c => [c.id, c.status])), key = o => Object.keys(o).sort().join();
    const changed = key(next) !== key(this.data.running);
    this.data.running = next;
    if (changed) this.renderList();
  },
  // Порядок ленты — порядок создания: при after>0 сервер отдаёт элементы по времени правки.
  putItem(it) {
    if (!this.items.has(it.id)) {
      let at = this.order.length;
      while (at && this.items.get(this.order[at - 1]).seq > it.seq) at--;
      this.order.splice(at, 0, it.id);
    }
    this.items.set(it.id, it);
  },
  renderLog() {
    const log = $("stLog");
    log.innerHTML = "";
    if (!this.data) { log.innerHTML = this.bootError ? `<div class="st-empty"><h3>Студия не загрузилась</h3><p>${esc(this.bootError)}</p><button class="btn sm" data-st="retry">Повторить</button></div>` : '<div class="st-empty">Загрузка…</div>'; return; }
    if (!this.chat) { log.innerHTML = '<div class="st-empty"><h3>Студия разработки</h3><p>Создайте чат и добавьте в схему одну модель или несколько: локальные, свои, облачные, CLI.</p></div>'; return; }
    for (const id of this.order) this.safeItem(this.items.get(id));
    if (!this.order.length) log.innerHTML = '<div class="st-empty" id="stEmpty">Напишите задачу. Схема сверху показывает, какие модели будут работать и в каком порядке.</div>';
  },
  renderItem(it) {
    const log = $("stLog");
    $("stEmpty")?.remove();
    const pinned = log.scrollHeight - log.scrollTop - log.clientHeight < 80;
    const html = this.itemHtml(it);
    if (!html) { log.querySelector(`[data-item="${CSS.escape(it.id)}"]`)?.remove(); return; }
    const node = this.itemNode(it);
    const open = node.querySelector("details")?.open;
    node.innerHTML = html;
    if (open) { const d = node.querySelector("details"); if (d) d.open = true; }
    if (!pinned) return;
    // Карточка выше ленты читается с начала: лента не уходит к её хвосту, оставляя первую строку команды за экраном.
    if (it.kind === "approval" && it.status === "pending" && node.offsetHeight > log.clientHeight) log.scrollTop += node.getBoundingClientRect().top - log.getBoundingClientRect().top;
    else log.scrollTop = log.scrollHeight;
  },
  // Ленту можно читать по одной ветке: так удобнее сравнивать модели.
  showBranch(id) {
    this.branchView = id;
    $("stLog").querySelectorAll("[data-item]").forEach(n => { n.hidden = !!id && !!n.dataset.branch && n.dataset.branch !== id; });
  },
  fillShow() {
    const box = $("stShow"), c = this.chat, plans = (c?.branches || []).filter(b => (c.participants || []).some(s => s.branch === b.id));
    box.hidden = plans.length < 2;
    if (!plans.some(b => b.id === this.branchView) && this.branchView) this.showBranch("");
    const html = '<option value="">Все ветки</option>' + plans.map(b => `<option value="${esc(b.id)}">${esc(b.name)}</option>`).join("");
    if (box.dataset.html !== html) { box.innerHTML = html; box.dataset.html = html; }
    box.value = this.branchView;
  },
  // Узел элемента: существующий или новый на своём месте по seq.
  itemNode(it) {
    const log = $("stLog");
    let node = log.querySelector(`[data-item="${CSS.escape(it.id)}"]`);
    if (node) return node;
    node = document.createElement("div"); node.dataset.item = it.id; node.dataset.seq = it.seq; node.dataset.branch = it.branch || "";
    node.hidden = !!this.branchView && !!it.branch && it.branch !== this.branchView;
    let next = null;
    for (let c = log.lastElementChild; c && Number(c.dataset.seq) > it.seq; c = c.previousElementSibling) next = c;
    log.insertBefore(node, next);
    return node;
  },
  // Один элемент, который не удалось показать, не останавливает ленту: на его месте остаётся пометка и сырой текст. Возвращает ошибку.
  safeItem(it) {
    try { this.renderItem(it); return null; }
    catch (e) {
      console.error("Студия: элемент ленты не показан", it.id, e);
      $("stEmpty")?.remove();
      const mark = document.createElement("div"), node = this.itemNode(it);
      mark.className = "st-err"; mark.textContent = "Этот элемент не удалось показать";
      node.replaceChildren(mark);
      if (it.text) { const raw = document.createElement("pre"); raw.className = "st-raw"; raw.textContent = it.text; node.append(raw); }
      return e;
    }
  },
  itemHtml(it) {
    const place = [it.branch_name, it.rounds ? `круг ${it.round}/${it.rounds}` : ""].filter(Boolean).join(" · ");
    const by = it.author_name ? `<div class="st-author">${esc(it.author_name)}${place ? `<span class="st-place">${esc(place)}</span>` : ""}${it.kind === "text" && it.text ? `<button data-st="speak" data-id="${esc(it.id)}" title="Прочитать вслух" aria-label="Прочитать вслух">🔊</button><button data-st="to-artifact" data-id="${esc(it.id)}" title="Сохранить как артефакт" aria-label="Сохранить как артефакт">◇</button>` : ""}</div>` : "";
    switch (it.kind) {
      case "user": return `<div class="st-msg user">${it.voice ? "🎙 " : ""}${esc(it.text)}${(it.files || []).map(f => `<div class="small">📎 ${esc(f.name)}</div>`).join("")}</div>`;
      case "text": return it.status === "hidden" || !it.text ? "" : `<div class="st-msg text">${by}<div class="md">${this.answerHtml(it.text, it.status === "running", it.arts)}</div></div>`;
      case "thinking": return `<details class="st-think"><summary>${esc(it.author_name || "")} · рассуждения</summary><div>${esc(it.text)}</div></details>`;
      case "tool": { const cls = { ok: "ok", error: "err", running: "run" }[it.status] || ""; const mark = { ok: "✓", error: "✕", running: "…", interrupted: "⏸" }[it.status] || "";
        return `<details class="st-card"><summary><i class="${cls}">${mark}</i><b>${esc(it.name)}</b><span>${esc(it.summary || "")}</span></summary>${it.input ? `<pre>${esc(it.input)}</pre>` : ""}${it.result ? `<pre>${esc(it.result)}</pre>` : ""}</details>`; }
      case "approval": return it.status === "pending" ? `<div class="st-approval"><div class="st-approval-head"><b>Подтвердите: ${esc(it.tool)}</b><div class="st-about">${esc(it.summary)}</div>${it.lines > 1 ? `<div class="st-lines">Строк в команде: ${Number(it.lines)}</div>` : ""}<div class="row"><button class="btn sm" data-approve="1" data-rid="${esc(it.request_id)}">Разрешить</button>${it.remember === false ? "" : `<button class="btn sm ghost" data-approve="1" data-always="1" data-rid="${esc(it.request_id)}">Всегда в этом чате</button>`}<button class="btn sm ghost" data-approve="0" data-rid="${esc(it.request_id)}">Запретить</button></div></div><pre${it.whole ? ' class="st-whole"' : ""}>${esc(it.input)}</pre></div>` : `<div class="st-note">${esc(it.tool)}: ${esc({ allowed: "разрешено", denied: "запрещено", expired: "без ответа", interrupted: "прервано" }[it.status] || it.status)}</div>`;
      case "notice": return `<div class="st-note">${esc(it.text)}</div>`;
      case "error": return `<div class="st-err">${esc(it.text)}</div>`;
      case "usage": return `<div class="st-usage">${esc(it.author_name || it.model || "")} · ввод ${Number(it.tokens_in) || 0} · вывод ${Number(it.tokens_out) || 0}${it.effort ? " · усилие " + esc(it.effort) : ""}${it.cost ? " · $" + Number(it.cost).toFixed(4) : ""}</div>`;
    }
    return "";
  },
  // Незакрытый блок режется только пока ответ идёт: в готовом тексте это обрыв или упоминание тега, он показывается как есть.
  // Кнопка артефакта — только по списку хаба (it.arts): такой же текст, написанный моделью, остаётся текстом. Метка уходит из текста до md(),
  // иначе разметка в названии разорвала бы её, а заменяется лишь в текстовых узлах: в адресе ссылки она закрыла бы атрибут и сняла target.
  answerHtml(text, streaming, arts) {
    const full = streaming ? String(text).replace(/<bf-artifact[\s\S]*$/, "\n\n*Создаётся артефакт…*") : String(text);
    if (!arts?.length) return md(full);
    const head = mdHead(full), note = head.length < full.length ? mdNote(full, head.length) : "";
    let src = head.replace(/[\ue000\ue001]/g, "");
    arts.forEach((a, i) => { src = src.split(a.mark).join(`\ue000${i}\ue001`); });
    const box = document.createElement("template"), found = [];
    box.innerHTML = md(src, true);
    for (const walk = document.createTreeWalker(box.content, NodeFilter.SHOW_TEXT); walk.nextNode();) if (walk.currentNode.data.includes("\ue000")) found.push(walk.currentNode);
    for (const node of found) node.replaceWith(...node.data.split(/\ue000(\d+)\ue001/).map((part, i) => i % 2 ? this.artButton(arts[Number(part)], node) : part));
    return box.innerHTML.replace(/\ue000\d*\ue001/g, "") + note;
  },
  // Кнопка внутри ссылки сработала бы вместе с переходом: там остаётся название.
  artButton(a, place) {
    const label = `◇ ${a.title} · версия ${a.version}`;
    if (place.parentElement?.closest("a")) return label;
    const b = document.createElement("button");
    b.className = "st-art"; b.dataset.artifact = a.id; b.dataset.version = a.version; b.textContent = label;
    return b;
  },
  onClick(e) {
    const q = s => e.target.closest(s);
    if ($("stRoot").classList.contains("side-open") && !q('.st-side, [data-st="side"]')) this.closeSide();      // тап мимо списка
    // Инспектор на узком экране закрывает собой почти всё. По схеме выбор снимает StudioGraph: пустое место схемы и другой нейрон.
    if (this.selected && this.narrow() && !q(".st-inspect, #stMap, dialog")) { if ($("stInspect").contains(document.activeElement)) document.activeElement.blur(); this.selected = ""; StudioGraph.draw(); }
    if (q('[data-st="retry"]')) return this.try(() => this.boot());
    if (!this.data) { if (q("button")) this.ready(); return; }
    const del = q("[data-chat-del]"); if (del) return this.try(() => this.deleteChat(del.dataset.chatDel));
    const chat = q("[data-chat]"); if (chat) { this.closeSide(); return chat.dataset.chat === this.chat?.id ? undefined : this.try(() => this.open(chat.dataset.chat)); }
    const art = q("[data-artifact]"); if (art) return this.try(() => this.openArtifact(art.dataset.artifact, Number(art.dataset.version) || 0));
    const app = q("[data-approve]"); if (app) return this.try(() => this.act("approve", { chat_id: this.chat.id, request_id: app.dataset.rid, allow: app.dataset.approve === "1", always: !!app.dataset.always }).then(() => this.poll()));
    const pane = q("[data-pane]"); if (pane) { if (pane.dataset.pane !== this.paneTab) $("stPaneBody").replaceChildren(); this.paneTab = pane.dataset.pane; this.artView = null; return this.renderPane(); }
    const b = q("[data-st]"); if (!b) return;
    const need = !["templates", "chat-new", "project-new", "settings", "side", "side-close", "chat-in", "project-edit", "pane"].includes(b.dataset.st);
    if (need && !this.chat) return UI.toast("Сначала создайте чат", "err");
    this.try(() => this.command(b));
  },
  async command(b) {
    switch (b.dataset.st) {
      case "chat-new": return this.newChat();
      case "templates": return StudioTemplates.open();
      case "chat-in": return this.newChat(b.dataset.project);
      case "project-new": return StudioDialogs.project();
      case "project-edit": return StudioDialogs.project(b.dataset.project);
      case "settings": return StudioDialogs.open("models");
      case "side": return $("stRoot").classList.toggle("side-open");
      case "side-close": return this.closeSide();
      case "brain": this.brainOpen = !this.brainOpen; $("stBrain").hidden = !this.brainOpen || !this.chat; return StudioGraph.draw();
      case "pane": return this.togglePane();
      case "attach": return $("stFile").click();
      case "slash": $("stInput").value = "/"; $("stInput").focus(); return this.updatePalette();
      case "agents": $("stInput").focus(); return this.updatePalette(true);
      case "agent-off": return this.chat && this.try(async () => { await this.patch({ agent_skill: "" }); this.renderAgent(); UI.toast("Агент откреплён"); });
      case "send": return this.send();
      case "stop": return this.act("stop", { chat_id: this.chat.id });
      case "computer": return this.toggleComputer();
      case "dictate": return StudioVoice.dictate();
      case "voice-msg": return StudioVoice.message();
      case "talk": return StudioVoice.talk();
      case "speak": return StudioVoice.speak(this.items.get(b.dataset.id)?.text || "", () => StudioVoice.turn());
      case "to-artifact": { const it = this.items.get(b.dataset.id); const r = await this.act("artifact_save", { chat_id: this.chat.id, title: (it.text.split("\n")[0] || "Ответ").slice(0, 60), type: "markdown", content: it.text }); return this.openArtifact(r.artifact.id, 0); }
      case "mode-edit": return StudioMode.open();
      case "team-save": await this.act("team_save", this.graphOf(this.chat)); return UI.toast("Схема будет использоваться в новых чатах");
    }
  },
  async toggleComputer() {
    // Включается узел, выбранный в панели: раньше брался первый из списка, и выбор в панели на модель не влиял.
    const nodes = this.data.computer_nodes, chat = this.chat, node = nodes.find(n => n.key === this.pcNode) || nodes[0];
    await this.giveComputer(chat.computer_node ? "" : node.key);
    if (chat === this.chat && this.chat.computer_node) this.showPane("computer");
  },
  // Какому узлу модели чата управляют экраном: "" — никакому. Один путь для кнопки, флажка панели и смены узла в списке.
  async giveComputer(key) {
    const chat = this.chat, node = this.data.computer_nodes.find(n => n.key === key);
    await this.patch({ computer_node: node ? node.key : "" });
    try { localStorage.setItem("bf.studio.computer", node ? node.key : ""); } catch (e) {}      // выбор запоминается в этом браузере для новых чатов
    if (chat !== this.chat) return;
    $("stComputer").classList.toggle("on", !!this.chat.computer_node);
    const box = $("stPcGive");
    if (box) box.checked = !!node && $("stPcNode").value === node.key;
    UI.toast(node ? "Модели управляют экраном узла: " + esc(node.name) : "Управление компьютером выключено");
  },

  // ---- отправка ----
  grow() { const i = $("stInput"); i.style.height = "auto"; i.style.height = Math.min(200, i.scrollHeight) + "px"; },
  // Пока отправка не закончилась, поле может вернуться с текстом: новая диктовка записала бы результат поверх него.
  setSending(on) { this.sending = on; for (const id of ["stDictate", "stVoiceMsg"]) $(id).disabled = on || !StudioVoice.SR; },
  async send(voice) {
    const input = $("stInput"), text = input.value.trim();
    const active = $("stMode").value === "parallelFiles";
    if (this.running || this.sending || (!active && !text && !this.files.length) || !this.ready()) return;
    const jobs = active ? this.parallel.payload() : {};
    const m = !active && text.match(/^\/([\w.:\-]+)/);
    const local = m && this.data.registry.commands.find(c => c.name === m[1] && c.kind === "builtin");
    // Локальная команда хода не начинает, поэтому слушатель разговора остаётся, а за сказанной голосом поднимается снова.
    if (local) { input.value = ""; this.hidePalette(); const out = await this.builtin(local.name); if (voice) StudioVoice.turn(); return out; }
    StudioVoice.cut();                  // идущая диктовка вернула бы отправленный текст в поле
    this.setSending(true);              // до создания чата: второй Enter не создаст ещё один чат и не заберёт тот же текст
    let chat, r;
    try {
      if (!this.chat) await this.newChat();
      chat = this.chat;
      const files = this.files;
      input.value = ""; this.grow(); this.hidePalette();
      this.files = []; this.renderChips();
      this.flows = {}; this.seats = {}; StudioGraph.state(false); StudioGraph.fireCore();
      try {
        r = await this.act("send", { chat_id: chat.id, text, files: files.map(f => f.id), voice: !!voice, ...jobs });
        if (chat === this.chat && active) this.parallel.clearJobs(Object.keys(jobs.file_jobs));
      }
      catch (e) {
        input.value = input.value ? text + "\n" + input.value : text; this.grow();
        this.files = [...files, ...this.files]; this.renderChips();
        this.poll();                    // вернуть итог прошлого хода на схему
        throw e;
      }
    } catch (e) {
      if (StudioVoice.talking && !voice) StudioVoice.stop();        // слушатель снят выше, а новый ход не начнётся
      throw e;
    } finally { this.setSending(false); }
    // Ход принят: даже если он кончится раньше первого опроса, poll увидит переход и завершит озвучку и панель.
    if (chat === this.chat) { this.running = true; this.poll(); }
    return r;
  },
  builtin(name) {
    if (!this.chat && ["stop", "model", "together", "mode", "files", "diff", "artifacts", "computer"].includes(name)) return UI.toast("Сначала создайте чат", "err");
    const map = { new: () => this.newChat(this.chat?.project_id), clear: () => this.newChat(this.chat?.project_id), model: () => { this.brainOpen = true; this.renderChat(); $("stAdd").focus(); }, together: () => { this.brainOpen = true; this.renderChat(); },
      effort: () => StudioDialogs.open("effort"), mode: () => $("stMode").focus(), files: () => this.showPane("files"), diff: () => this.showPane("changes"), artifacts: () => this.showPane("artifacts"), computer: () => this.showPane("computer"),
      voice: () => StudioVoice.talk(), skills: () => StudioDialogs.open("skills"), plugins: () => StudioDialogs.open("plugins"), connectors: () => StudioDialogs.open("connectors"), settings: () => StudioDialogs.open("models"),
      stop: () => this.act("stop", { chat_id: this.chat.id }), help: () => StudioDialogs.open("commands") };
    return map[name]?.();
  },
  async upload(list) {
    if (!this.ready()) return;
    for (const file of list) {
      try {
        const data = await new Promise((ok, bad) => { const r = new FileReader(); r.onload = () => ok(r.result); r.onerror = () => bad(new Error("файл не прочитан")); r.readAsDataURL(file); });
        const r = await api("/api/files/upload", { name: file.name, data });
        this.files.push(r.file || r); this.renderChips();
      } catch (e) { UI.toast(esc(file.name + ": " + (e.message || "не загружен")), "err"); }   // остальные файлы списка продолжают загружаться
    }
  },
  renderChips() {
    $("stChips").innerHTML = this.files.map((f, i) => `<span class="st-chip">📎 ${esc(f.name)}<button data-remove="${i}" aria-label="Убрать файл">×</button></span>`).join("");
    $("stChips").onclick = e => { const b = e.target.closest("[data-remove]"); if (b) { this.files.splice(Number(b.dataset.remove), 1); this.renderChips(); } };
  },

  // ---- команды и скиллы ----
  // agents — только агенты (кнопка 🤖): скиллы с `pin-to-chat`, которые закрепляются за чатом
  updatePalette(agents) {
    if (!this.data) return this.hidePalette();
    const value = $("stInput").value, m = agents ? [value, ""] : value.match(/^\/([\w.:\-]*)$/);
    if (!m) return this.hidePalette();
    const q = m[1].toLowerCase(), r = this.data.registry;
    const skills = this.chatSkills().map(s => ({ ...s, tag: s.pin ? "агент" : "скилл" }));
    const rows = (agents ? skills.filter(s => s.pin) : [...r.commands.filter(c => c.enabled && c.user_invocable !== false).map(c => ({ ...c, tag: c.kind === "builtin" ? "команда" : "шаблон" })), ...skills])
      .filter(x => x.name.toLowerCase().includes(q) || (x.title || "").toLowerCase().includes(q) || (x.description || "").toLowerCase().includes(q)).slice(0, 40);
    if (agents && !rows.length) UI.toast("Агентов нет или они выключены в настройках скиллов", "err");
    this.palette = rows; this.paletteAt = 0;
    const box = $("stPalette");
    box.hidden = !rows.length;
    box.innerHTML = rows.map((x, i) => `<button class="${i ? "" : "sel"}" data-pick="${i}"><b>${x.pin ? esc((x.icon || "🤖") + " " + (x.title || x.name)) + " · " : ""}/${esc(x.name)}</b>${x.argument_hint ? `<i>${esc(x.argument_hint)}</i>` : ""}<span>${esc(x.description || "")}</span><em>${x.tag}</em></button>`).join("");
    box.onclick = e => { const b = e.target.closest("[data-pick]"); if (b) this.pick(Number(b.dataset.pick)); };
  },
  // Скиллы, которые человек может вызвать в этом чате: без скрытых заголовком и выключенных в настройках проекта чата.
  chatSkills() {
    const off = new Set(this.data.projects.find(p => p.id === this.chat?.project_id)?.disabled_skills || []);
    return this.data.registry.skills.filter(s => s.enabled && s.user_invocable !== false && !off.has(s.name));
  },
  hidePalette() { $("stPalette").hidden = true; this.palette = []; },
  // Агент чата (поле agent_skill): закрепляется первым `/имя`, ✕ на значке открепляет.
  renderAgent() {
    const el = $("stAgent"), name = this.chat?.agent_skill || "";
    if (!name) { el.hidden = true; el.textContent = ""; delete el.dataset.key; return; }
    const s = (this.data?.registry?.skills || []).find(x => x.name === name), label = (s?.icon || "🤖") + " " + (s?.title || name);
    el.hidden = false;
    if (el.dataset.key === label) return;
    el.dataset.key = label;
    el.innerHTML = `<span>${esc(label)}</span><small>агент чата</small><button class="st-icon" data-st="agent-off" title="Открепить агента: дальше чат без его инструкции" aria-label="Открепить агента">✕</button>`;
  },
  pick(i) { const x = this.palette[i]; if (!x) return; if (x.kind === "builtin") { $("stInput").value = ""; this.hidePalette(); return this.try(() => this.builtin(x.name)); } $("stInput").value = "/" + x.name + " "; this.hidePalette(); $("stInput").focus(); },
  onKey(e) {
    if (this.palette.length) {
      if (e.key === "ArrowDown" || e.key === "ArrowUp") {
        e.preventDefault(); this.paletteAt = (this.paletteAt + (e.key === "ArrowDown" ? 1 : this.palette.length - 1)) % this.palette.length;
        [...$("stPalette").children].forEach((b, i) => { b.classList.toggle("sel", i === this.paletteAt); if (i === this.paletteAt) b.scrollIntoView({ block: "nearest" }); }); return;
      }
      if (e.key === "Enter" || e.key === "Tab") { e.preventDefault(); return this.pick(this.paletteAt); }
      if (e.key === "Escape") return this.hidePalette();
    }
    if (e.key === "Enter" && !e.shiftKey) { e.preventDefault(); this.try(() => this.send()); }
  },

  // ---- схема: данные ----
  addSeat(index) {
    const m = this.data.models[index], c = this.chat;
    if (!c) return UI.toast("Сначала создайте чат", "err");
    if (c.participants.length >= 8) return UI.toast("В схеме до 8 моделей", "err");
    const n = c.participants.length;
    const seat = { id: Math.random().toString(36).slice(2, 10).replace(/[^a-z0-9]/g, "x"), engine: m.engine, model: m.model, name: m.name, effort: "", role: "", x: Math.min(.9, .28 + n * .14), y: n % 2 ? .3 : .68 };
    if (!this.narrow()) this.selected = seat.id;      // на узком экране инспектор закрыл бы схему и поле ввода
    this.saveGraph([...c.participants, seat], c.links);
  },
  // flow: что ещё меняется вместе со схемой (обратные связи, ветки, порядок веток).
  saveGraph(participants, links, flow) {
    const chat = this.chat, ids = new Set(participants.map(s => s.id));
    Object.assign(chat, flow || {});
    chat.participants = participants; chat.links = links;
    chat.loops = (chat.loops || []).filter(l => ids.has(l[0]) && ids.has(l[1]));
    this.graphEpoch++;
    StudioGraph.draw();
    this.graphQueue.set(chat.id, { chat, flow: this.graphOf(chat) });
    this.try(() => this.flushGraph());
  },
  async flushGraph() {
    if (this.graphBusy) return;
    this.graphBusy = true;
    try {
      while (this.graphQueue.size) {
        const [id, job] = this.graphQueue.entries().next().value;
        this.graphQueue.delete(id);
        let fresh = null;
        try { fresh = (await this.act("chat_update", { id, ...job.flow })).chat; }
        catch (e) { UI.toast(esc(e.message || "Схема не сохранена"), "err"); }
        this.graphEpoch++;
        if (this.graphQueue.has(id)) continue;      // пока шёл запрос, схема изменилась: уйдёт последнее значение
        this.graphBusy = false;
        if (fresh) this.applyChat(job.chat, fresh, this.graphEpoch); else this.rollbackGraph(job.chat);
        this.graphBusy = true;
      }
    } finally { this.graphBusy = false; }
  },
  // Отказ сервера: на экране и в данных снова подтверждённая схема. Если её ещё нет, ближайший опрос принесёт схему сервера.
  rollbackGraph(chat) {
    if (chat !== this.chat || !this.graphBase) return;
    Object.assign(chat, JSON.parse(this.graphBase));
    StudioGraph.draw();
    this.graphChanged?.();
  },
  preset(kind) {
    const rows = this.chat?.participants || [];
    if (rows.length < 2) return UI.toast("Добавьте в схему вторую модель", "err");
    const n = rows.length, seats = rows.map(({ branch, when, sees, ...s }) => ({ ...s })), blank = { loops: [], branches: [], run: "together" };
    let links = [];
    const lane = (name, rounds) => ({ id: "b" + Math.random().toString(36).slice(2, 10).replace(/[^a-z0-9]/g, "x"), name, rounds, carry: "all", stop: "", note: "" });
    if (kind === "rounds") {
      const main = lane("Основная", 3), judge = n > 2 ? seats[n - 1] : null, voices = judge ? seats.slice(0, -1) : seats;
      voices.forEach((s, i) => { s.x = judge ? .3 : .2 + .6 * (i / (voices.length - 1)); s.y = judge ? (voices.length < 2 ? .5 : .15 + .7 * (i / (voices.length - 1))) : .5; });
      if (judge) { judge.x = .78; judge.y = .5; judge.when = "last"; links = voices.map(s => [s.id, judge.id]); }
      seats.forEach(s => { s.branch = main.id; });
      return this.saveGraph(seats, links, { ...blank, branches: [main] });
    }
    if (kind === "branches") {
      const branches = seats.map(s => lane(s.name.slice(0, 60), 1));
      seats.forEach((s, i) => { s.branch = branches[i].id; s.x = .5; s.y = (i + .5) / n; });
      return this.saveGraph(seats, [], { ...blank, branches });
    }
    if (kind === "parallel") seats.forEach((s, i) => { s.x = .2 + .6 * (i / (n - 1)); s.y = .5; });
    if (kind === "chain") { seats.forEach((s, i) => { s.x = .22 + .68 * (i / (n - 1)); s.y = i % 2 ? .35 : .65; }); links = seats.slice(1).map((s, i) => [seats[i].id, s.id]); }
    if (kind === "council") { const last = seats[n - 1]; seats.slice(0, -1).forEach((s, i) => { s.x = .3; s.y = n === 2 ? .5 : .15 + .7 * (i / (n - 2)); }); last.x = .78; last.y = .5; links = seats.slice(0, -1).map(s => [s.id, last.id]); }
    this.saveGraph(seats, links, blank);
  },

  // ---- панель ----
  // render=false: вызывающий заполнит панель сам, иначе поздний ответ списка затрёт его содержимое
  togglePane(force, render = true) { this.paneOpen = force ?? !this.paneOpen; $("stRoot").classList.toggle("pane-open", this.paneOpen); $("stPane").hidden = !this.paneOpen; if (this.paneOpen && render) this.renderPane(); StudioGraph.draw(); },
  showPane(tab) { this.paneTab = tab; this.artView = null; this.togglePane(true); },
  markPaneTab() { $("stPaneTabs").querySelectorAll("[data-pane]").forEach(b => b.classList.toggle("active", b.dataset.pane === this.paneTab)); },
  // quiet: обновление после хода. Открытый артефакт остаётся, если у него нет новой версии.
  renderPane(quiet) {
    this.markPaneTab();
    const body = $("stPaneBody");
    if (!this.chat) { this.paneGen++; body.textContent = "Выберите чат."; return; }
    this.try(() => ({
      artifacts: () => this.artView ? this.openArtifact(this.artView.id, this.artView.version, quiet) : this.renderArtifacts(),
      files: () => this.renderFiles(this.filesDir),
      changes: () => this.renderChanges(),
      computer: () => { if (!$("stPcNode")) return this.renderComputer(); },   // живая панель не пересобирается: экран обновляется заменой картинки, см. updateScreen
    })[this.paneTab]());
  },
  refreshPane() { if (this.paneOpen) this.renderPane(true); },
  async renderArtifacts() {
    const t = ++this.paneGen, r = await this.act("artifact_list", { chat_id: this.chat.id }), body = $("stPaneBody");
    if (t !== this.paneGen) return;
    body.onclick = null;
    body.innerHTML = r.artifacts.map(a => `<div class="st-row"><button class="st-art grow" data-artifact="${esc(a.id)}">◇ ${esc(a.title)} · версия ${Number(a.version)}</button></div>`).join("") || '<div class="st-note">Артефактов пока нет. Попросите модель сделать страницу, схему или документ.</div>';
  },
  // md() зовёт copyCode хаба, а в кадре её нет. Своего origin у кадра нет, поэтому копирование через выделение, а не navigator.clipboard.
  frameCopy: 'function copyCode(id,btn){var t=document.createElement("textarea"),ok=false;t.value=document.getElementById(id).textContent;document.body.appendChild(t);t.select();try{ok=document.execCommand("copy")}catch(e){}t.remove();btn.textContent=ok?"\u2705":"\u2715";setTimeout(function(){btn.textContent="\ud83d\udccb"},1500)}',
  frameDoc(a) {
    const guard = '<meta http-equiv="Content-Security-Policy" content="default-src \'none\'; style-src \'unsafe-inline\'; script-src \'unsafe-inline\'; img-src data: blob:; font-src data:">';
    if (a.kind === "html") return guard + a.content;
    if (a.kind === "svg") return guard + '<body style="margin:0;display:grid;place-items:center;min-height:100vh">' + a.content;
    if (a.kind === "markdown") {
      // В кадре нет кнопок пометки md(), зато весь текст есть рядом: «Код» и «Скачать».
      const head = mdHead(a.content), note = head.length < a.content.length ? `<p style="color:#666">${mdShown(head.length, a.content)}. Весь текст: кнопки «Код» и «Скачать».</p>` : "";
      return guard + '<body style="font:15px/1.6 system-ui;margin:20px;color:#111"><style>pre{white-space:pre-wrap;background:#f3f3f3;padding:8px 10px;border-radius:6px}pre .lang{font-size:11px;color:#666}pre .copy{float:right;cursor:pointer}</style><script>' + this.frameCopy + "</script>" + md(head, true) + note;
    }
    return guard + '<body style="font:15px/1.6 system-ui;margin:20px;color:#111"><style>pre{white-space:pre-wrap}</style><pre>' + esc(a.content) + "</pre>";
  },
  async openArtifact(id, version, quiet) {
    const t = ++this.paneGen, before = { tab: this.paneTab, view: this.artView, open: this.paneOpen };
    this.paneTab = "artifacts"; this.artView = { id, version: version || 0 };
    if (!this.paneOpen) this.togglePane(true, false);
    this.markPaneTab();
    let a;
    try { a = (await this.act("artifact_get", { id, version: version || undefined })).artifact; }
    catch (e) {
      if (t !== this.paneGen) return;
      this.artView = null;
      if (quiet) return this.renderArtifacts();     // артефакт удалён за время хода
      // Старая кнопка в ленте: панель, вкладка и содержимое остаются как до нажатия. Запрос прежней вкладки, если шёл, выполняется заново.
      this.paneTab = before.tab; this.artView = before.view; this.artSign = "";
      if (before.open) this.renderPane(true); else this.togglePane(false);
      throw e;
    }
    if (t !== this.paneGen) return;
    const sign = [id, a.shown, a.versions.length].join(":");
    if (quiet && sign === this.artSign && $("stArtFrame")) return;
    this.artSign = sign;
    const body = $("stPaneBody");
    body.onclick = null;
    body.innerHTML = `<div class="st-row"><b class="grow">${esc(a.title)}</b><select id="stArtVer" aria-label="Версия">${a.versions.map(v => `<option value="${v.version}" ${v.version === a.shown ? "selected" : ""}>Версия ${v.version}</option>`).join("")}</select>
      <button class="btn sm ghost" id="stArtCode">Код</button><button class="btn sm ghost" id="stArtSave">Скачать</button><button class="btn sm ghost" id="stArtDel">Удалить</button><button class="btn sm ghost" id="stArtBack">← Список</button></div>
      <iframe class="st-frame" id="stArtFrame" sandbox="allow-scripts" title="${esc(a.title)}"></iframe><pre id="stArtText" hidden></pre>`;
    // Ссылки markdown-артефакта открываются новой вкладкой. Этот текст прошёл md() и своих скриптов не имеет; html и svg окон не открывают.
    if (a.kind === "markdown") $("stArtFrame").sandbox.add("allow-popups", "allow-popups-to-escape-sandbox");
    $("stArtFrame").srcdoc = this.frameDoc(a);
    $("stArtText").textContent = a.content;
    $("stArtVer").onchange = e => this.try(() => this.openArtifact(id, Number(e.target.value)));
    $("stArtCode").onclick = () => { $("stArtFrame").hidden = !$("stArtFrame").hidden; $("stArtText").hidden = !$("stArtText").hidden; };
    $("stArtBack").onclick = () => { this.artView = null; this.renderPane(); };
    $("stArtDel").onclick = () => confirm("Удалить артефакт?") && this.try(() => this.act("artifact_delete", { id }).then(() => { if (this.artView?.id === id) { this.artView = null; this.renderPane(); } }));
    $("stArtSave").onclick = () => { const ext = { html: "html", svg: "svg", markdown: "md" }[a.kind] || "txt", link = document.createElement("a"); link.href = URL.createObjectURL(new Blob([a.content])); link.download = a.title.replace(/[^\wЀ-ӿ.-]+/g, "_") + "." + ext; link.click(); setTimeout(() => URL.revokeObjectURL(link.href), 5000); };
  },
  async renderFiles(path) {
    const t = ++this.paneGen, cid = this.chat.id;
    const r = await this.act("files_tree", { chat_id: cid, path }).catch(e => { if (t === this.paneGen) this.filesDir = ""; throw e; });
    if (t !== this.paneGen) return;
    this.filesDir = path;
    const body = $("stPaneBody");
    body.innerHTML = `<div class="small muted">${esc(r.root)}</div>` + (path ? `<button class="st-file" data-up="${esc(path.split("/").slice(0, -1).join("/"))}">↰ ..</button>` : "") +
      r.entries.map(f => `<button class="st-file" data-${f.type === "dir" ? "dir" : "file"}="${esc([path, f.name].filter(Boolean).join("/"))}">${f.type === "dir" ? "▸" : "·"} ${esc(f.name)}</button>`).join("") + '<pre id="stFileText"></pre>';
    let asked = 0;
    const read = file => this.try(async () => {
      const mine = ++asked;
      this.fileShown = "";
      const out = await this.act("files_read", { chat_id: cid, path: file });
      if (mine !== asked || t !== this.paneGen) return;
      this.fileShown = file; $("stFileText").textContent = out.text;
    });
    body.onclick = e => {
      const b = e.target.closest("[data-dir],[data-up],[data-file]"); if (!b) return;
      if (b.dataset.file) return read(b.dataset.file);
      this.fileShown = "";
      this.try(() => this.renderFiles(b.dataset.dir ?? b.dataset.up));
    };
    if (this.fileShown) read(this.fileShown);
  },
  async renderChanges() {
    const t = ++this.paneGen, cid = this.chat.id, r = await this.act("changes", { chat_id: cid }), body = $("stPaneBody");
    if (t !== this.paneGen) return;
    body.onclick = null;
    if (!r.available) { body.innerHTML = '<div class="st-note">Изменения видны в проектах с репозиторием: у чата своя ветка.</div>'; return; }
    // Обновление после хода не должно стирать набранное сообщение и сбрасывать прокрутку.
    const old = $("stCommitMsg"), draft = old?.value || "", focused = !!old && document.activeElement === old, caret = old?.selectionStart, top = body.scrollTop;
    body.innerHTML = `<div class="st-row"><span class="grow small muted">${esc(r.branch)}</span><input id="stCommitMsg" placeholder="Сообщение коммита" aria-label="Сообщение коммита"><button class="btn sm" id="stCommit">Коммит</button><button class="btn sm ghost" id="stMerge">Влить</button></div><pre></pre>`;
    body.querySelector("pre").textContent = r.diff || "Изменений нет.";
    const input = $("stCommitMsg");
    input.value = draft; body.scrollTop = top;
    if (focused) { input.focus(); input.setSelectionRange(caret, caret); }
    const code = action => this.try(async () => {
      await api("/api/code", { action, id: r.session_id, message: input.value });
      UI.toast("Готово");
      if (this.chat?.id !== cid || this.paneTab !== "changes" || !$("stCommitMsg")) return;     // тихое обновление могло заменить поле, поэтому оно ищется заново
      $("stCommitMsg").value = "";
      await this.renderChanges();
    });
    $("stCommit").onclick = () => code("commit");
    $("stMerge").onclick = () => confirm("Влить ветку чата в основную?") && code("merge");
  },
  async renderComputer() {
    const t = ++this.paneGen, nodes = this.data.computer_nodes, body = $("stPaneBody"), cid = this.chat.id;
    body.onclick = null;
    if (!nodes.length) { body.innerHTML = '<div class="st-note">Нет узлов с Dev Mode. Включите его в «Промпт-роли → узел».</div>'; return; }
    const last = await this.act("computer_last", { chat_id: cid });
    if (t !== this.paneGen) return;
    this.screenAt = last.at;
    body.innerHTML = `<label class="st-row"><input type="checkbox" id="stPcGive"> Разрешить моделям чата управлять этим компьютером</label>
      <div class="st-note">Без этого флажка модель экран не видит и ничего на нём не делает. Поле и кнопки ниже — ручное управление: они действуют сразу, без модели.</div>
      <div class="st-row"><select id="stPcNode" aria-label="Узел">${nodes.map(n => `<option value="${esc(n.key)}">${esc(n.name)}</option>`).join("")}</select><button class="btn sm" id="stShot">Снимок</button></div>
      <img class="st-screen" id="stScreen" alt="Экран узла" hidden><div class="st-row"><input class="grow" id="stPcText" placeholder="Текст для ввода" maxlength="100" aria-label="Текст для ввода"><button class="btn sm" id="stPcType">Ввести</button></div>
      <div class="st-row">${["ENTER", "TAB", "ESC", "CTRL+C", "CTRL+V", "ALT+F4"].map(k => `<button class="btn sm ghost" data-key="${k}">${k}</button>`).join("")}<button class="btn sm ghost" data-scroll="-5">▲</button><button class="btn sm ghost" data-scroll="5">▼</button></div>`;
    const pick = $("stPcNode"), img = $("stScreen");
    pick.value = [this.pcNode, last.node, this.chat.computer_node].find(k => nodes.some(n => n.key === k)) || nodes[0].key;
    const shot = async () => {
      const key = pick.value, r = await this.act("computer_shot", { chat_id: cid, node_key: key });
      if (pick.isConnected && key === pick.value) { this.screenAt = r.at; this.showScreen({ ...r, node: key }); }     // панель та же: тихое обновление её не пересобирает
    };
    const send = (op, args) => this.try(async () => { await this.act("computer", { chat_id: cid, node_key: pick.value, op, args }); await shot(); });
    // Картинка всегда принадлежит выбранному узлу: координаты клика и клавиши не уйдут на чужой экран.
    const give = $("stPcGive");
    give.checked = this.chat.computer_node === pick.value;
    give.onchange = () => this.try(() => this.giveComputer(give.checked ? pick.value : ""));
    // Смена узла в списке переносит и управление моделей, если оно включено: иначе модель осталась бы на прежнем экране.
    pick.onchange = () => { this.pcNode = pick.value; img.hidden = true;
      if (this.chat.computer_node && this.chat.computer_node !== pick.value) this.try(() => this.giveComputer(pick.value)); else give.checked = this.chat.computer_node === pick.value; };
    this.showScreen(last);
    $("stShot").onclick = () => this.try(shot);
    $("stPcType").onclick = () => send("type", { text: $("stPcText").value });
    img.onclick = e => { const r = img.getBoundingClientRect(); send("click", { x: Math.round((e.clientX - r.left) / r.width * Number(img.dataset.w)), y: Math.round((e.clientY - r.top) / r.height * Number(img.dataset.h)) }); };
    body.onclick = e => { const k = e.target.closest("[data-key]"), s = e.target.closest("[data-scroll]"); if (k) send("key", { key: k.dataset.key }); if (s) send("scroll", { clicks: Number(s.dataset.scroll) }); };
  },
  showScreen(r) {
    const img = $("stScreen");
    if (!img || !r.image || r.node !== $("stPcNode").value) return;
    img.src = r.image; img.hidden = false; img.dataset.w = r.width; img.dataset.h = r.height;
  },
  // Новый снимок, сделанный моделью: меняется только картинка. Узел, выбранный вручную, не сбрасывается; пока выбора нет, панель идёт за моделью.
  async updateScreen() {
    const t = this.paneGen, pick = $("stPcNode");
    if (!pick) return;
    const last = await this.act("computer_last", { chat_id: this.chat.id });
    if (t !== this.paneGen) return;
    if (!this.pcNode && last.image && this.data.computer_nodes.some(n => n.key === last.node)) pick.value = last.node;
    this.showScreen(last);
  },
};

// ---- нейросхема ----------------------------------------------------------------------------------------------------
// Размеры панелей: перетаскивание разделителя, стрелки на нём, двойной щелчок возвращает исходный. Запоминаются в браузере, на сервер не уходят.
const StudioLayout = {
  KEY: "bf-studio-layout", MAIN: 320, STEP: 16, size: {},
  ROWS: { side: { min: 160, max: 480, grow: "ArrowRight", less: "ArrowLeft", css: "--st-side-w" }, pane: { min: 280, max: 1400, grow: "ArrowLeft", less: "ArrowRight", css: "--st-pane-w" },
    map: { min: 100, max: 900, grow: "ArrowDown", less: "ArrowUp", css: "--st-map-h" } },
  bind(root) {
    this.root = root;
    try { const saved = JSON.parse(localStorage.getItem(this.KEY) || "{}"); for (const name in this.ROWS) if (Number.isFinite(saved[name])) this.size[name] = saved[name]; } catch (e) {}
    root.addEventListener("pointerdown", e => this.down(e));
    root.addEventListener("keydown", e => this.key(e));
    root.addEventListener("dblclick", e => { const h = e.target.closest("[data-split]"); if (h) { delete this.size[h.dataset.split]; this.apply(); this.save(); } });
    if (typeof ResizeObserver === "function") new ResizeObserver(() => this.apply()).observe(root);   // окно сузилось: панели уступают основной колонке
    this.apply();
  },
  part(selector) { return this.root.querySelector(selector); },
  // Граница зависит от соседей: основная колонка не уже MAIN, лента между схемой и полем ввода не исчезает.
  limit(name) {
    const row = this.ROWS[name], open = this.root.classList.contains("pane-open");
    if (name === "map") {
      const rest = ["st-head", "st-brain-bar", "st-composer"].reduce((sum, c) => sum + (this.part("." + c)?.offsetHeight || 0), 0);
      return Math.max(row.min, Math.min(row.max, this.part(".st-main").clientHeight - rest - 120));
    }
    const other = name === "side" ? (open ? this.part(".st-pane").offsetWidth : 0) : this.part(".st-side").offsetWidth;
    return Math.max(row.min, Math.min(row.max, this.root.clientWidth - other - this.MAIN));
  },
  fit(name, value) { return Math.max(this.ROWS[name].min, Math.min(this.limit(name), Math.round(value))); },
  current(name) { return name === "map" ? this.part(".st-map").offsetHeight : this.part(".st-" + name).offsetWidth; },
  apply() {
    for (const name in this.ROWS) {
      const css = this.ROWS[name].css;
      if (this.size[name] === undefined) this.root.style.removeProperty(css);
      else this.root.style.setProperty(css, this.fit(name, this.size[name]) + "px");
      this.part(`[data-split="${name}"]`)?.setAttribute("aria-valuenow", this.current(name));
    }
  },
  save() { try { localStorage.setItem(this.KEY, JSON.stringify(this.size)); } catch (e) {} },
  set(name, value) { this.size[name] = this.fit(name, value); this.apply(); },
  down(e) {
    const handle = e.target.closest("[data-split]");
    if (!handle || (e.button !== undefined && e.button !== 0)) return;
    e.preventDefault(); handle.focus({ preventScroll: true });
    const name = handle.dataset.split, box = this.root.getBoundingClientRect(), top = this.part(".st-map").getBoundingClientRect().top;
    const at = ev => name === "side" ? ev.clientX - box.left : name === "pane" ? box.right - ev.clientX : ev.clientY - top;
    const move = ev => this.set(name, at(ev));
    const up = () => {
      handle.removeEventListener("pointermove", move); handle.removeEventListener("pointerup", up); handle.removeEventListener("pointercancel", up);
      this.root.classList.remove("st-resizing"); this.save();
    };
    try { handle.setPointerCapture(e.pointerId); } catch (err) {}
    this.root.classList.add("st-resizing");
    handle.addEventListener("pointermove", move); handle.addEventListener("pointerup", up); handle.addEventListener("pointercancel", up);
  },
  key(e) {
    const name = e.target.dataset?.split, row = this.ROWS[name];
    if (!row || (e.key !== row.grow && e.key !== row.less)) return;
    e.preventDefault();
    this.set(name, this.current(name) + (e.key === row.grow ? this.STEP : -this.STEP));
    this.save();
  },
};

const StudioGraph = {
  ui: null, drag: null, size: { w: 600, h: 240 },
  WHEN: { every: "На каждом круге", first: "Только на первом круге", later: "Со второго круга", last: "Только в конце, итог" },
  SEES: { all: "Вопрос, история, ответы", turn: "Вопрос и ответы", answers: "Только ответы участников" },
  HUES: [200, 285, 35, 150, 330, 95, 55, 10],
  bind(ui) {
    this.ui = ui;
    const map = $("stMap");
    map.addEventListener("pointerdown", e => this.down(e));
    map.addEventListener("pointermove", e => this.move(e));
    map.addEventListener("pointerup", e => this.up(e));
    map.addEventListener("pointercancel", () => this.cancel());
    map.addEventListener("keydown", e => {
      const node = e.target.closest?.("[data-seat]");
      if (!node || !["Enter", " ", "Delete", "Backspace"].includes(e.key)) return;
      e.preventDefault();
      if (e.key === "Delete" || e.key === "Backspace") return this.removeSeat(node.dataset.seat);
      ui.selected = ui.selected === node.dataset.seat ? "" : node.dataset.seat;
      this.draw();
    });
    if (typeof ResizeObserver === "function") new ResizeObserver(() => this.draw()).observe(map);
  },
  removeSeat(id) {
    const ui = this.ui;
    if (ui.selected === id) ui.selected = "";
    ui.saveGraph(ui.chat.participants.filter(s => s.id !== id), ui.chat.links.filter(l => !l.includes(id)));
    $("stAdd").focus();
  },
  pos(seat) { return { x: 40 + seat.x * (this.size.w - 80), y: 26 + seat.y * (this.size.h - 70) }; },
  core() { return { x: 34, y: this.size.h / 2 - 12 }; },
  model(seat) { return this.ui.data?.models.find(m => m.engine === seat.engine && m.model === seat.model); },
  modelKey(m) { return JSON.stringify([m.engine, m.model ?? ""]); },
  path(a, b, k = 0) { return Syn.curve({ x: a.x, y: a.y }, { x: b.x, y: b.y }, k, 1); },
  draw() {
    const ui = this.ui, map = $("stMap"), chat = ui.chat;
    ui.fillShow();                      // фильтр ленты нужен и при закрытой схеме, на телефоне она закрыта по умолчанию
    if (!chat || !map.clientWidth) return;
    this.size = { w: map.clientWidth, h: map.clientHeight };
    map.classList.toggle("st-settled", !ui.running);      // перерисовка в покое не проигрывает заново одноразовые анимации итога
    const focused = map.contains(document.activeElement) ? document.activeElement.closest("[data-seat]")?.dataset.seat : "";
    const seats = chat.participants || [], links = chat.links || [], loops = chat.loops || [], byId = new Map(seats.map(s => [s.id, s]));
    const targets = new Set(links.map(l => l[1])), core = this.core();
    const edges = [...seats.filter(s => !targets.has(s.id)).map((s, i) => ({ key: "core>" + s.id, d: this.path(core, this.pos(s), i), color: "var(--accent)", fixed: true })),
      ...links.filter(l => byId.has(l[0]) && byId.has(l[1])).map((l, i) => ({ key: l[0] + ">" + l[1], d: this.path(this.pos(byId.get(l[0])), this.pos(byId.get(l[1])), i + 1), color: Syn.color(this.model(byId.get(l[0]))?.color), link: l })),
      ...loops.filter(l => byId.has(l[0]) && byId.has(l[1])).map((l, i) => ({ key: l[0] + ">" + l[1], d: this.path(this.pos(byId.get(l[0])), this.pos(byId.get(l[1])), links.length + i + 3), color: Syn.color(this.model(byId.get(l[0]))?.color), link: l, loop: true }))];
    const edgeHtml = edges.map(e => { const mid = this.middle(e.d); return `<g class="syn-lk st-lk ${e.loop ? "st-loop" : ""}" data-link="${esc(e.key)}" style="--nc:${e.color}"><path class="syn-glow" d="${e.d}"/><path class="syn-ax" d="${e.d}" marker-end="url(#st-arrow)"/>${e.fixed ? "" : `<path class="st-hit" d="${e.d}" data-cut="${esc(e.key)}"/>`}
      <circle class="st-spark" cx="${mid.x}" cy="${mid.y}" r="3"/><circle class="st-spark s2" cx="${mid.x + 5}" cy="${mid.y - 3}" r="2"/></g>`; }).join("");
    const nodeHtml = seats.map(s => { const p = this.pos(s), m = this.model(s), color = Syn.color(m?.color), why = m && !m.ready ? m.why : "";
      return `<g class="syn-n ${s.id === ui.selected ? "is-sel" : ""} ${m && !m.ready ? "st-notready" : ""}" data-seat="${esc(s.id)}" transform="translate(${p.x} ${p.y})" style="--nc:${color}" tabindex="0" role="button" aria-pressed="${s.id === ui.selected}" aria-label="${esc(s.name + (why ? ": " + why : ""))}">${why ? `<title>${esc(s.name + ": " + why)}</title>` : ""}
        <circle class="st-ripple" r="19"/><circle class="st-ripple r2" r="19"/><circle class="st-ripple r3" r="19"/>
        <g class="syn-b"><circle class="syn-halo" r="20"/><circle class="syn-ring" r="25"/><path class="syn-den" d="${Syn.dendrites(17, s.id)}"/><circle class="syn-soma" r="17"/><circle class="syn-nucl" r="5"/></g>
        <circle class="st-port" cx="27" cy="0" r="6" data-port="${esc(s.id)}"/><g class="st-del" data-del="${esc(s.id)}" transform="translate(20 -20)"><title>Убрать из схемы</title><circle r="8"/><path d="M-3 -3L3 3M3 -3L-3 3"/></g><text class="syn-name" y="36">${esc(Syn.short(s.name, 22))}</text><text class="syn-lat" y="50">${esc((s.effort ? s.effort + " · " : "") + Syn.short(s.role, 18))}</text></g>`; }).join("");
    map.innerHTML = `<svg viewBox="0 0 ${this.size.w} ${this.size.h}" role="group" aria-label="Схема моделей чата"><defs><marker id="st-arrow" viewBox="0 0 7 8" refX="24" refY="4" markerWidth="6" markerHeight="7" orient="auto"><path d="M0 0L7 4L0 8Z" fill="context-stroke"/></marker></defs>
      ${this.zones(seats)}${edgeHtml}<path class="st-draft" id="stDraft" hidden/><g class="syn-core syn-hub" id="stCore" transform="translate(${core.x} ${core.y})"><g class="syn-b"><circle class="syn-halo" r="20"/><circle class="syn-soma" r="16"/><circle class="syn-nucl" r="5"/></g><text class="syn-name" y="32">Вы</text></g>${nodeHtml}</svg>`;
    if (focused) map.querySelector(`[data-seat="${CSS.escape(focused)}"]`)?.focus({ preventScroll: true });
    this.state(ui.running);
    this.inspector();
  },
  // Рамка ветки на схеме: видно, какие модели не соприкасаются и сколько кругов у каждой группы.
  zones(seats) {
    const plans = (this.ui.chat.branches || []).filter(b => seats.some(s => s.branch === b.id));
    if (plans.length < 2 && !plans.some(b => b.rounds > 1)) return "";
    return plans.map((b, i) => {
      const at = seats.filter(s => s.branch === b.id).map(s => this.pos(s)), hue = this.HUES[i % this.HUES.length];
      const x = Math.max(2, Math.min(...at.map(p => p.x)) - 40), y = Math.max(2, Math.min(...at.map(p => p.y)) - 36);
      const w = Math.min(this.size.w - 2, Math.max(...at.map(p => p.x)) + 44) - x, h = Math.min(this.size.h - 2, Math.max(...at.map(p => p.y)) + 58) - y;
      const label = b.name + (b.rounds > 1 ? ` · кругов: ${b.rounds}` : "");
      return `<g class="st-zone" data-zone="${esc(b.id)}" data-label="${esc(label)}" data-name="${esc(b.name)}" style="--zc:hsl(${hue} 70% 60%)"><rect x="${x}" y="${y}" width="${w}" height="${h}" rx="10"/><text x="${x + 8}" y="${y + 13}">${esc(label)}</text></g>`;
    }).join("");
  },
  middle(d) { const m = d.match(/M([\d.-]+) ([\d.-]+) Q([\d.-]+) ([\d.-]+) ([\d.-]+) ([\d.-]+)/); if (!m) return { x: 0, y: 0 }; const [, x0, y0, cx, cy, x1, y1] = m.map(Number); return { x: .25 * x0 + .5 * cx + .25 * x1, y: .25 * y0 + .5 * cy + .25 * y1 }; },
  // Живое состояние: только классы и точки импульса, разметка не перестраивается.
  state(running) {
    const ui = this.ui, map = $("stMap");
    map.classList.toggle("st-live", !!running);
    if (running) map.classList.remove("st-settled");
    map.querySelectorAll("[data-zone]").forEach(z => {
      const r = running && ui.rounds[z.dataset.zone], text = r ? `${z.dataset.name} · круг ${r[0]}/${r[1]}` : z.dataset.label, label = z.querySelector("text");
      if (label.textContent !== text) label.textContent = text;
    });
    map.querySelectorAll("[data-seat]").forEach(n => {
      const s = running || ["done", "error", "offline"].includes(ui.seats[n.dataset.seat]) ? ui.seats[n.dataset.seat] : "";   // итог хода остаётся до следующего
      for (const c of ["think", "wait", "tool", "done", "error", "offline"]) n.classList.toggle("w-" + c, s === c);
    });
    map.querySelectorAll("[data-link]").forEach(g => {
      const key = g.dataset.link, core = key.startsWith("core>"), seat = key.split(">")[1];
      let flow = ui.flows[key] || "";
      if (core && running && ["wait", "think", "tool"].includes(ui.seats[seat])) flow = "signal";
      if (!running && flow === "signal") flow = "done";     // без хода импульсов нет
      for (const c of ["signal", "done", "broken"]) g.classList.toggle("f-" + c, flow === c);
      this.dots(g, flow === "signal");
    });
  },
  // Импульсы бегут вдоль той же кривой, что и связь: три точки со сдвигом дают ощущение потока.
  dots(g, on) {
    const have = g.querySelector(".st-dot");
    if (!on) { g.querySelectorAll(".st-dot").forEach(x => x.remove()); return; }
    if (have) return;
    const d = g.querySelector(".syn-ax").getAttribute("d"), ns = "http://www.w3.org/2000/svg";
    for (const begin of ["0s", "0.35s", "0.7s"]) {
      const dot = document.createElementNS(ns, "circle"), motion = document.createElementNS(ns, "animateMotion");
      dot.setAttribute("class", "st-dot"); dot.setAttribute("r", "3");
      motion.setAttribute("dur", "1.05s"); motion.setAttribute("repeatCount", "indefinite"); motion.setAttribute("path", d); motion.setAttribute("begin", begin);
      dot.append(motion); g.append(dot);
    }
  },
  fireCore() { const c = $("stCore"); if (c) { c.classList.remove("fl-ok"); void c.getBoundingClientRect(); c.classList.add("fl-ok"); } },
  point(e) { const r = $("stMap").getBoundingClientRect(); return { x: e.clientX - r.left, y: e.clientY - r.top }; },
  down(e) {
    if (!this.ui.chat) return;
    const typing = document.activeElement;
    if ($("stInspect").contains(typing)) typing.blur();     // незавершённая правка поля сохранится до смены выбора и перерисовки
    const cut = e.target.closest("[data-cut]");
    if (cut) return this.unlink(...cut.dataset.cut.split(">"));
    const del = e.target.closest("[data-del]");
    if (del) { e.preventDefault(); return this.removeSeat(del.dataset.del); }
    const port = e.target.closest("[data-port]");
    if (port) { e.preventDefault(); this.drag = { kind: "link", from: port.dataset.port }; $("stMap").classList.add("linking"); $("stMap").setPointerCapture(e.pointerId); return; }
    const node = e.target.closest("[data-seat]");
    if (node) { this.drag = { kind: "move", id: node.dataset.seat, moved: false, node }; $("stMap").setPointerCapture(e.pointerId); }
    else if (this.ui.selected) { this.ui.selected = ""; this.draw(); }
  },
  move(e) {
    const d = this.drag; if (!d) return;
    const p = this.point(e);
    if (d.kind === "link") {
      const seat = this.ui.seat(d.from); if (!seat) return;
      const a = this.pos(seat), draft = $("stDraft");
      draft.removeAttribute("hidden"); draft.setAttribute("d", `M${a.x + 27} ${a.y} L${p.x} ${p.y}`); return;
    }
    const seat = this.ui.seat(d.id); if (!seat) return;
    seat.x = Math.max(0, Math.min(1, (p.x - 40) / (this.size.w - 80))); seat.y = Math.max(0, Math.min(1, (p.y - 26) / (this.size.h - 70)));
    if (!d.node.isConnected) d.node = $("stMap").querySelector(`[data-seat="${CSS.escape(d.id)}"]`);
    d.moved = true; d.node.classList.add("dragging"); $("stMap").classList.add("st-moving");     // связи ведут к прежнему месту: они вернутся, когда нейрон поставят
    const q = this.pos(seat); d.node.setAttribute("transform", `translate(${q.x} ${q.y})`);
  },
  up(e) {
    const d = this.drag; this.drag = null; if (!d) return;
    const ui = this.ui, chat = ui.chat;
    $("stMap").classList.remove("linking", "st-moving");
    if (!chat) return;
    if (d.kind === "link") {
      const hit = document.elementFromPoint(e.clientX, e.clientY)?.closest("[data-seat]"), to = hit?.dataset.seat;
      return this.connect(d.from, to);
    }
    if (d.moved) { this.placed(); return ui.saveGraph(chat.participants, chat.links); }
    ui.selected = ui.selected === d.id ? "" : d.id;
    this.draw();
  },
  cancel() {
    const d = this.drag; this.drag = null; if (!d) return;
    $("stMap").classList.remove("linking", "st-moving");
    if (!this.ui.chat) return;
    if (d.moved) { this.placed(); this.ui.saveGraph(this.ui.chat.participants, this.ui.chat.links); } else this.draw();
  },
  // Нейрон поставили: связи проявляются на новом месте.
  placed() {
    const map = $("stMap");
    map.classList.remove("st-moving"); map.classList.add("st-placed");
    clearTimeout(this.placeTimer);
    this.placeTimer = setTimeout(() => map.classList.remove("st-placed"), 300);
  },
  // Связь: вперёд в этот же круг, назад на следующий. Между ветками связей нет.
  connect(from, to) {
    const ui = this.ui, chat = ui.chat, a = ui.seat(from), b = ui.seat(to), same = l => l[0] === from && l[1] === to;
    if (!a || !b || from === to || chat.links.some(same) || (chat.loops || []).some(same)) return this.draw();
    if ((a.branch || "") !== (b.branch || "")) { this.draw(); return UI.toast("Ветки не соприкасаются: связь между ними невозможна", "err"); }
    if (!this.cycle(chat.links, from, to)) return ui.saveGraph(chat.participants, [...chat.links, [from, to]]);
    StudioMode.ensure();
    const plan = chat.branches.find(x => x.id === a.branch) || chat.branches[0];
    if (plan.rounds < 2) { plan.rounds = 2; plan.carry = "links"; UI.toast("Обратная связь: ответ уйдёт на следующий круг. Кругов в ветке: 2"); }
    ui.saveGraph(chat.participants, chat.links, { loops: [...(chat.loops || []), [from, to]] });
  },
  unlink(a, b) {
    const ui = this.ui, chat = ui.chat, other = l => !(l[0] === a && l[1] === b);
    ui.saveGraph(chat.participants, chat.links.filter(other), { loops: (chat.loops || []).filter(other) });
  },
  // Нейрон уходит в другую ветку без своих связей: ветки не соприкасаются.
  moveSeat(id, branch) {
    const ui = this.ui, chat = ui.chat, seat = ui.seat(id);
    if (!seat) return;
    const homes = chat.participants.map(s => s === seat ? { ...s, branch } : s);
    if (StudioMode.runs(chat.branches, homes) > StudioMode.MAX_RUNS) { this.inspector(true); return UI.toast(`В этой ветке будет больше ${StudioMode.MAX_RUNS} запусков моделей: уменьшите число кругов`, "err"); }
    seat.branch = branch;
    const home = sid => ui.seat(sid)?.branch, same = l => home(l[0]) === home(l[1]);
    ui.saveGraph(chat.participants, chat.links.filter(same), { loops: (chat.loops || []).filter(same) });
  },
  cycle(links, from, to) { const seen = new Set(), walk = x => x === from || (!seen.has(x) && (seen.add(x), links.some(l => l[0] === x && walk(l[1])))); return walk(to); },
  // force: заново собрать поля. Обычная перерисовка не трогает инспектор, пока в нём фокус: иначе теряются набираемый текст и переход по Tab.
  inspector(force) {
    const ui = this.ui, box = $("stInspect"), seat = ui.seat(ui.selected);
    box.hidden = !seat;
    if (!seat || (!force && box.dataset.seat === seat.id && box.contains(document.activeElement))) return;
    box.dataset.seat = seat.id;
    const m = this.model(seat), efforts = m?.efforts || [], links = ui.chat.links, loops = ui.chat.loops || [], others = ui.chat.participants.filter(s => s.id !== seat.id);
    const name = id => esc(ui.seat(id)?.name || id), mine = links.filter(l => l.includes(seat.id)), back = loops.filter(l => l.includes(seat.id));
    const taken = o => [...links, ...loops].some(l => l[0] === seat.id && l[1] === o.id);
    const free = others.filter(o => (o.branch || "") === (seat.branch || "") && !taken(o));
    const pick = (f, rows, value) => `<select data-f="${f}">${Object.entries(rows).map(([k, v]) => `<option value="${esc(k)}" ${k === value ? "selected" : ""}>${esc(v)}</option>`).join("")}</select>`;
    const homes = Object.fromEntries((ui.chat.branches || []).map(b => [b.id, b.name]));
    box.innerHTML = `<div class="st-inspect-head"><b>${esc(seat.name)}</b><button class="st-icon" data-f="close" title="Закрыть" aria-label="Закрыть настройки модели">✕</button></div>
      <label>Модель<select data-f="model">${m ? "" : `<option selected disabled>${esc(seat.name)} (нет в списке)</option>`}${ui.data.models.map(x => `<option value="${esc(this.modelKey(x))}" ${x === m ? "selected" : ""}>${esc(x.name)}</option>`).join("")}</select></label>
      <label>Усилие<select data-f="effort"><option value="">Как в настройках</option>${efforts.map(x => `<option ${x === seat.effort ? "selected" : ""}>${esc(x)}</option>`).join("")}</select></label>
      ${m && !m.ready && m.why ? `<div class="small muted">${esc(m.why)}</div>` : ""}
      ${m?.text_only ? '<div class="small muted">Отвечает текстом, без инструментов хаба. Подходит для анализа и критики.</div>' : ""}
      <label>Роль в команде<textarea data-f="role" rows="3" maxlength="2000" placeholder="Например: критик, ищет ошибки">${esc(seat.role)}</textarea></label>
      ${Object.keys(homes).length > 1 ? `<label>Ветка${pick("branch", homes, seat.branch)}</label>` : ""}
      <label>Когда работает${pick("when", this.WHEN, seat.when || "every")}</label>
      <label>Что получает${pick("sees", this.SEES, seat.sees || "all")}</label>
      <div class="st-links">Связи${mine.map(l => `<div class="st-link"><span>${name(l[0])} → ${name(l[1])}</span><button class="btn sm ghost" data-unlink="${esc(l[0] + ">" + l[1])}" aria-label="Убрать связь ${name(l[0])} → ${name(l[1])}">✕</button></div>`).join("")}${back.map(l => `<div class="st-link"><span>${name(l[0])} ↺ ${name(l[1])}, следующий круг</span><button class="btn sm ghost" data-unlink="${esc(l[0] + ">" + l[1])}" aria-label="Убрать обратную связь ${name(l[0])} → ${name(l[1])}">✕</button></div>`).join("")}${mine.length || back.length ? "" : '<div class="small muted">Пока нет</div>'}
        ${free.length ? `<select data-f="link" aria-label="Передавать ответ модели"><option value="">Передавать ответ модели…</option>${free.map(o => `<option value="${esc(o.id)}">${esc(o.name)}${this.cycle(links, seat.id, o.id) ? ", на следующий круг" : ""}</option>`).join("")}</select>` : ""}</div>
      <button class="btn sm ghost" data-f="remove">Убрать из схемы</button>`;
    // Опрос заменяет объекты схемы, поэтому нейрон ищется по id при каждом действии. Поля перестраиваются только там, где меняются варианты выбора.
    box.onchange = e => {
      const f = e.target.dataset.f, seat = ui.seat(box.dataset.seat); if (!f || !seat) return;
      if (f === "link") {
        const to = e.target.value; if (!to) return;
        this.connect(seat.id, to);
        return this.refocus('[data-f="link"]');
      }
      if (f === "branch") { this.moveSeat(seat.id, e.target.value); return this.refocus('[data-f="branch"]'); }
      if (f === "when" || f === "sees") {
        if (e.target.value === "every" || e.target.value === "all") delete seat[f]; else seat[f] = e.target.value;
        return ui.saveGraph(ui.chat.participants, ui.chat.links);
      }
      if (f === "model") {
        const x = ui.data.models.find(o => this.modelKey(o) === e.target.value);
        if (!x) { this.inspector(true); return UI.toast("Этой модели больше нет", "err"); }
        Object.assign(seat, { engine: x.engine, model: x.model, name: x.name, effort: "" });
      }
      else seat[f] = e.target.value;
      ui.saveGraph(ui.chat.participants, ui.chat.links);
      if (f === "model") this.refocus('[data-f="model"]');
    };
    box.onclick = e => {
      const id = box.dataset.seat, cut = e.target.closest("[data-unlink]");
      if (e.target.closest('[data-f="close"]')) { ui.selected = ""; this.draw(); return $("stMap").querySelector(`[data-seat="${CSS.escape(id)}"]`)?.focus({ preventScroll: true }); }
      if (cut) {
        this.unlink(...cut.dataset.unlink.split(">"));
        return this.refocus('[data-f="link"], [data-f="role"]');
      }
      if (e.target.dataset.f === "remove") this.removeSeat(id);
    };
  },
  refocus(selector) { this.inspector(true); $("stInspect").querySelector(selector)?.focus(); },
};

// ---- голос ------------------------------------------------------------------------------------------------------------
const StudioVoice = {
  ui: null, rec: null, talking: false, next: null, sayGen: 0,
  get SR() { return window.SpeechRecognition || window.webkitSpeechRecognition; },
  supported() { if (this.SR) return true; UI.toast("Браузер не поддерживает распознавание речи", "err"); return false; },
  init(ui) {
    this.ui = ui;
    for (const id of ["stDictate", "stVoiceMsg", "stTalk"]) { $(id).disabled = !this.SR; if (!this.SR) $(id).title = "Браузер не поддерживает распознавание речи"; }
  },
  get voice() { return this.ui.data?.settings.voice || { rate: 1, lang: "ru-RU" }; },
  setTalk(on) { this.talking = on; $("stTalk")?.classList.toggle("on", on); },
  // Сброс без продолжения: после него распознаватель не пишет в поле и не отправляет.
  cut() {
    const r = this.rec; this.rec = null; this.next = null;
    for (const id of ["stDictate", "stVoiceMsg", "stTalk"]) $(id)?.classList.remove("rec");
    r?.abort();
  },
  // Уход из Студии или выключение разговора: микрофон и озвучка гаснут сразу.
  stop() {
    this.setTalk(false); this.cut(); this.sayGen++;
    if (window.speechSynthesis) speechSynthesis.cancel();
  },
  listen(kind, done) {
    if (!this.SR) return;
    if (this.rec) { this.rec.stop(); return; }
    const input = $("stInput"), button = { dictate: "stDictate", message: "stVoiceMsg", talk: "stTalk" }[kind];
    const r = new this.SR();
    let base = input.value ? input.value + " " : "", finalText = "", fatal = false, wrote = input.value, from = 0;
    this.rec = r;                       // сразу: повторное нажатие до onstart не создаст второй распознаватель
    r.lang = this.voice.lang || "ru-RU"; r.interimResults = true; r.continuous = kind === "dictate";
    r.onstart = () => { if (this.rec === r) $(button).classList.add("rec"); };
    r.onresult = e => {
      if (this.rec !== r) return;
      // Поле изменили мимо диктовки: правка рукой, очистка, текст вернулся после отказа. Оно становится новым началом, фразы до этого момента уже в нём.
      if (input.value !== wrote) { base = input.value && !/\s$/.test(input.value) ? input.value + " " : input.value; from = e.resultIndex ?? 0; }
      finalText = [...e.results].slice(from).map(x => x[0].transcript).join("");
      input.value = base + finalText; wrote = input.value; this.ui.grow();
    };
    // Тишина и отмена не ошибки. Всё остальное не пройдёт само: разговор выключается, иначе цикл перезапускал бы распознаватель без конца.
    r.onerror = e => {
      if (e.error === "no-speech" || e.error === "aborted") return;
      fatal = true; this.setTalk(false);
      UI.toast("Микрофон: " + esc(e.error === "not-allowed" ? "нет доступа" : e.error), "err");
    };
    r.onend = () => {
      if (this.rec !== r) return;
      this.rec = null; $(button).classList.remove("rec");
      const next = this.next; this.next = null;
      if (!fatal) done?.(finalText.trim());
      next?.();
    };
    try { r.start(); } catch (e) { this.rec = null; this.setTalk(false); UI.toast("Не удалось включить микрофон", "err"); }
  },
  dictate() { if (this.supported() && !this.ui.sending) this.listen("dictate"); },
  message() { if (this.supported() && !this.ui.sending) this.listen("message", text => { if (text) this.sendVoice(); }); },
  // Хаб отказал: текст вернулся в поле, разговор выключается, а не остаётся с горящей кнопкой и без слушателя.
  sendVoice() { this.ui.try(() => this.ui.send(true).catch(e => { if (this.talking) this.stop(); throw e; })); },
  talk() {
    if (this.talking) return this.stop();
    if (!this.supported()) return;
    this.setTalk(true);
    if (this.rec) { this.next = () => this.turn(); this.rec.stop(); } else this.turn();   // идёт диктовка: начать после её onend
  },
  turn() {
    if (!this.talking || this.rec || this.ui.running || this.ui.sending) return;
    this.listen("talk", text => { if (this.talking) { if (text) this.sendVoice(); else this.turn(); } });
  },
  // Озвучивается только готовый ответ завершившегося хода. Обрыв, Стоп и ход без ответа не подменяются прошлым ответом.
  finished(ui) {
    if (!this.talking && !this.voice.auto_read) return;
    const rows = ui.order.map(id => ui.items.get(id)).reverse(), turn = rows.find(x => x.kind === "user")?.turn;
    const last = rows.find(x => x.kind === "text" && x.turn === turn && x.text && x.status === "done");
    if (last) this.speak(last.text, () => this.turn()); else this.turn();
  },
  speak(text, after) {
    if (!window.speechSynthesis) return after?.();
    if (this.talking && this.rec) this.cut();   // модель не должна слушать собственный голос
    const say = ++this.sayGen, finish = () => { if (say === this.sayGen) { this.sayGen++; after?.(); } };
    speechSynthesis.cancel();
    const clean = String(text).replace(/```[\s\S]*?```/g, " Блок кода. ").replace(/\u27e6[^\u27e6\u27e7]*\u27e7/g, " Артефакт. ").replace(/[*_`#>|]/g, "").slice(0, 4000);
    const u = new SpeechSynthesisUtterance(clean), v = this.voice;
    u.lang = v.lang || "ru-RU"; u.rate = v.rate || 1;
    const voice = speechSynthesis.getVoices().find(x => x.name === v.name);
    if (voice) u.voice = voice;
    u.onend = finish; u.onerror = finish;       // отмена или сбой синтеза не обрывает цикл разговора
    speechSynthesis.speak(u);
  },
};

// ---- окна проекта и настроек ------------------------------------------------------------------------------------------
const StudioDialogs = {
  tab: "models", viewGen: 0,
  get ui() { return StudioUI; },
  shell(title, tabs, body) {
    const dlg = $("stDialog");
    dlg.innerHTML = `<div class="st-dlg-head"><h3 id="stDlgTitle">${esc(title)}</h3><button class="st-icon" data-close aria-label="Закрыть">✕</button></div>${tabs}<div class="st-dlg-body" id="stDlgBody">${body}</div>`;
    dlg.querySelector("[data-close]").onclick = () => dlg.close();
    if (!dlg.open) dlg.showModal();
    return $("stDlgBody");
  },
  project(id) {
    const ui = this.ui, p = id ? ui.data.projects.find(x => x.id === id) : null, off = new Set(p?.disabled_skills || []), skills = ui.data.registry.skills || [];
    const body = this.shell(p ? "Проект" : "Новый проект", "", `<div class="st-form"><label class="wide">Название<input id="pjName" maxlength="120" value="${esc(p?.name || "")}"></label>
      <label class="wide">Инструкции для всех моделей проекта<textarea id="pjText" rows="6" maxlength="20000">${esc(p?.instructions || "")}</textarea></label>
      ${p?.path ? `<div class="wide small muted">Папка: ${esc(p.path)}</div>` : `<label class="wide">Папка проекта<select id="pjKind"><option value="">Без папки: черновик у каждого чата</option><option value="new">Создать новый репозиторий</option><option value="path">Открыть существующий репозиторий</option></select></label><label class="wide" id="pjPathRow" hidden>Путь<input id="pjPath" placeholder="C:\\Проекты\\сайт или папка для нового"></label>`}
      ${skills.length ? `<fieldset class="wide st-skill-off"><legend>Скиллы в чатах этого проекта</legend>${skills.map(s => `<label><input type="checkbox" data-skill-on="${esc(s.name)}" ${off.has(s.name) ? "" : "checked"}> ${esc(s.name)}</label>`).join("")}</fieldset>` : ""}</div>
      <div class="st-row"><button class="btn sm" id="pjSave">Сохранить</button>${p ? '<button class="btn sm ghost" id="pjDel">Удалить проект</button>' : ""}</div>`);
    if (!p?.path) $("pjKind").onchange = e => { $("pjPathRow").hidden = !e.target.value; };
    $("pjSave").onclick = () => ui.try(async () => {
      // Папку можно задать и готовому проекту без неё: хаб спросит пароль, а правила и ветки чатов сбросит сам.
      const b = { name: $("pjName").value, instructions: $("pjText").value }, kind = p?.path ? "" : $("pjKind").value, path = kind ? $("pjPath").value.trim() : "";
      if (kind === "new") Object.assign(b, { new_repo: true, parent: path });
      if (kind === "path") { if (!path) throw new Error("Укажите путь к репозиторию"); b.path = path; }
      // Имена, которых сейчас нет в списке (плагин выключен), остаются выключенными.
      const boxes = [...$("stDialog").querySelectorAll("[data-skill-on]")], shown = new Set(boxes.map(x => x.dataset.skillOn));
      if (boxes.length) b.disabled_skills = [...[...off].filter(x => !shown.has(x)), ...boxes.filter(x => !x.checked).map(x => x.dataset.skillOn)];
      const r = await ui.act(p ? "project_update" : "project_create", p ? { id: p.id, ...b } : b);
      ui.data.projects = p ? ui.data.projects.map(x => x.id === p.id ? r.project : x) : [r.project, ...ui.data.projects];
      ui.renderList(); $("stDialog").close();
    });
    if (p) $("pjDel").onclick = () => confirm("Удалить проект? Чаты останутся.") && ui.try(async () => { await ui.act("project_delete", { id: p.id }); ui.data = await ui.act("bootstrap"); ui.renderList(); $("stDialog").close(); });
    void body;
  },
  open(tab) {
    this.tab = tab; this.viewGen++;
    const tabs = [["models", "Свои модели"], ["effort", "Усилие"], ["skills", "Скиллы"], ["plugins", "Плагины"], ["commands", "Команды"], ["connectors", "Коннекторы"], ["voice", "Голос"]];
    const bar = `<div class="st-dlg-tabs">${tabs.map(([k, v]) => `<button data-tab="${k}" class="${k === tab ? "active" : ""}">${v}</button>`).join("")}</div>`;
    const body = this.shell("Настройки Студии", bar, "");
    $("stDialog").querySelector(".st-dlg-tabs").onclick = e => { const b = e.target.closest("[data-tab]"); if (b) this.open(b.dataset.tab); };
    this.ui.try(() => this["tab_" + tab](body));
  },
  apply(r) { const d = this.ui.data; for (const k of ["registry", "models", "own_models", "settings"]) if (r[k]) d[k] = r[k]; this.ui.fillControls(); if (r.models && !$("stInspect").hidden) StudioGraph.inspector(true); },
  tab_models(body) {
    const ui = this.ui, go = ui.data.own_models.filter(m => m.go), rows = ui.data.own_models.filter(m => !m.go);
    const count = plan => go.filter(m => m.plan === plan).length, PLANS = { go: "Подписка Go", paid: "Оплата по токенам" };
    body.innerHTML = `<h4>OpenCode</h4><p class="muted">Облачные модели, только для Студии. Запросы уходят в OpenCode, секреты хаб вычищает. Цена указана за 1 млн токенов, вход / выход. Подписка Go расходует месячный лимит, а оплата по токенам списывает деньги с баланса Console при каждом запросе. Opus и Fable есть только в оплате по токенам.</p>
      <div class="st-form"><label class="wide">Ключ из OpenCode Console<input id="goKey" type="password" autocomplete="off" placeholder="${go.some(m => m.has_key) ? "Сохранён. Новый вводите, только чтобы заменить" : ""}"></label></div>
      <div class="st-row"><button class="btn sm ghost" data-go-plan="go">Подписка Go: ${count("go")}</button><button class="btn sm ghost" data-go-plan="paid">Оплата по токенам: ${count("paid")}</button><span class="small" id="goState"></span></div>
      <div id="goBox" hidden><div class="st-row"><b class="grow" id="goTitle"></b><input id="goFind" placeholder="Найти модель" aria-label="Найти модель"><button class="btn sm ghost" id="goAll">Выбрать все</button></div>
        <fieldset class="st-skill-off st-go-list" id="goList"></fieldset><div class="st-row"><button class="btn sm" id="goSave">Сохранить</button></div></div>
      <h4>Свои серверы</h4><p class="muted">Любой сервер с API <code>/v1/chat/completions</code>: llama.cpp, LM Studio, Ollama, vLLM. Файлы GGUF можно запустить в «Модели → Загрузчик BlackFox»: они появятся как узлы.</p>
      ${rows.map(m => `<div class="st-item"><div><b>${esc(m.name)}</b><p>${esc(m.url)} ${esc(m.model)}</p></div><button class="btn sm ghost" data-del="${esc(m.id)}">Удалить</button></div>`).join("")}
      <div class="st-form"><label>Название<input id="omName" maxlength="80"></label><label>Адрес<input id="omUrl" placeholder="http://127.0.0.1:8080/v1"></label><label>Модель на сервере<input id="omModel" list="omList"><datalist id="omList"></datalist></label><label>Ключ, если нужен<input id="omKey" type="password" autocomplete="off"></label><label><span><input type="checkbox" id="omVision"> Модель видит изображения</span></label></div>
      <div class="st-row"><button class="btn sm ghost" id="omProbe">Проверить связь</button><button class="btn sm" id="omSave">Добавить модель</button><span class="small" id="omState"></span></div>`;
    let plan = "go";
    body.querySelectorAll("[data-go-plan]").forEach(b => { b.onclick = () => ui.try(async () => {
      plan = b.dataset.goPlan;
      const r = await ui.act("go_catalog", { plan }), on = new Set(r.connected);
      $("goTitle").textContent = `${PLANS[plan]}: моделей ${r.catalog.length}`;
      $("goList").innerHTML = r.catalog.map(m => `<label data-name="${esc((m.name + " " + m.id).toLowerCase())}"><input type="checkbox" data-go="${esc(m.id)}" ${on.has(m.id) ? "checked" : ""}> ${esc(m.name)} <span class="muted">$${esc(m.price_in)} / $${esc(m.price_out)}</span></label>`).join("");
      $("goFind").value = ""; $("goBox").hidden = false;
    }); });
    $("goFind").oninput = e => { const q = e.target.value.trim().toLowerCase(); $("goList").querySelectorAll("label").forEach(x => { x.hidden = !!q && !x.dataset.name.includes(q); }); };
    // «Выбрать все» действует на видимые строки: можно отметить всю группу, например найти claude.
    $("goAll").onclick = () => { const rows = [...$("goList").querySelectorAll("label:not([hidden]) [data-go]")], all = rows.every(x => x.checked); rows.forEach(x => { x.checked = !all; }); };
    $("goSave").onclick = () => ui.try(async () => {
      this.apply(await ui.act("go_connect", { plan, key: $("goKey").value, models: [...$("goList").querySelectorAll("[data-go]:checked")].map(x => x.dataset.go) }));
      this.open("models");
    });
    $("omProbe").onclick = () => ui.try(async () => { const r = await ui.act("own_probe", { url: $("omUrl").value, key: $("omKey").value }); $("omState").textContent = r.ok ? `Связь есть, ${r.latency_ms} мс, моделей: ${r.models.length}` : r.error; $("omList").innerHTML = (r.models || []).map(x => `<option value="${esc(x)}">`).join(""); });
    $("omSave").onclick = () => ui.try(async () => { this.apply(await ui.act("own_save", { name: $("omName").value, url: $("omUrl").value, model: $("omModel").value, key: $("omKey").value, vision: $("omVision").checked })); this.open("models"); });
    body.onclick = e => { const b = e.target.closest("[data-del]"); if (b) ui.try(async () => { this.apply(await ui.act("own_delete", { id: b.dataset.del })); this.open("models"); }); };
  },
  tab_effort(body) {
    const ui = this.ui, s = ui.data.settings, levels = ["low", "medium", "high", "xhigh", "max", "ultra"];
    const pick = (attr, value, list) => `<select ${attr}><option value="">—</option>${(list || levels).map(l => `<option ${l === value ? "selected" : ""}>${l}</option>`).join("")}</select>`;
    const engines = [...new Map(ui.data.models.map(m => [m.engine, m])).values()];
    body.innerHTML = `<p class="muted">Порядок: нейрон схемы → модель → поставщик → общий уровень. Слишком высокий уровень опускается до доступного модели.</p>
      <div class="st-item"><div><b>Все модели</b></div>${pick("data-all", s.effort_default)}</div>${engines.map(m => `<div class="st-item"><div><b>${esc(m.name.split(" · ")[0])}</b><p>весь поставщик</p></div>${pick(`data-engine="${esc(m.engine)}"`, s.effort_engine[m.engine], m.efforts.length ? m.efforts : null)}</div>`).join("")}
      ${ui.data.models.filter(m => m.model).map(m => `<div class="st-item"><div><b>${esc(m.name)}</b></div>${pick(`data-model="${esc(m.engine + "/" + m.model)}"`, s.effort_model[m.engine + "/" + m.model], m.efforts)}</div>`).join("")}
      <div class="st-row"><button class="btn sm" id="efSave">Сохранить</button></div>`;
    $("efSave").onclick = () => ui.try(async () => {
      const engine = {}, model = {};
      body.querySelectorAll("[data-engine]").forEach(x => { if (x.value) engine[x.dataset.engine] = x.value; });
      body.querySelectorAll("[data-model]").forEach(x => { if (x.value) model[x.dataset.model] = x.value; });
      this.apply(await ui.act("settings_save", { effort_default: body.querySelector("[data-all]").value, effort_engine: engine, effort_model: model }));
      UI.toast("Усилие сохранено");
    });
  },
  // Источники импорта — папки машины хаба: перечень видит только супер-админ.
  async sources() { return State.isSuperAdmin ? (await this.ui.act("registry_sources")).sources : null; },
  async tab_skills(body) {
    const ui = this.ui, rows = ui.data.registry.skills, sources = await this.sources();
    body.innerHTML = `<p class="muted">Скиллы хранятся в хабе и работают с любой моделью: вызов <code>/имя</code> или сама модель через инструмент.</p>
      ${rows.map(s => `<div class="st-item"><div><b>${esc(s.name)}</b><p>${esc(s.description)}</p><p>${esc(s.source)} · файлов: ${Number(s.files)}</p></div><button class="btn sm ghost" data-skill="${esc(s.name)}">Открыть</button>${s.kind === "plugin" || s.kind === "builtin" ? "" : `<button class="btn sm ghost" data-skill-del="${esc(s.name)}">Удалить</button>`}<label><input type="checkbox" data-toggle="skill:${esc(s.name)}" ${s.enabled ? "checked" : ""}> вкл</label></div>`).join("") || '<div class="st-note">Скиллов пока нет.</div>'}
      ${sources ? `<h4>Импорт готовых</h4><p class="muted">Переносятся все обычные файлы скилла, как данные: при импорте ничего не запускается. Ссылки и файлы с секретными именами не переносятся. Установки по адресу из сети нет. Повторный импорт обновляет копию.</p>${sources.map(s => `<div class="st-item"><div><b>${esc(s.name)}</b><p>${esc(s.path)} · скиллов: ${Number(s.skills)}</p></div><button class="btn sm ghost" data-import="${esc(s.id)}">Перенести</button></div>`).join("") || '<div class="st-note">Источников на этой машине нет.</div>'}
      <div class="st-form"><label class="wide">Папка на машине хаба<input id="skPath" placeholder="C:\\Скиллы\\мой-скилл"></label></div>
      <div class="st-row"><button class="btn sm ghost" id="skFolder">Перенести папку</button><input type="file" id="skZip" accept=".zip,.skill" hidden><button class="btn sm ghost" id="skZipPick">Перенести архив zip</button></div>` : ""}
      <h4>Свой скилл</h4><div class="st-form"><label>Имя<input id="skName" maxlength="60"></label><label>Описание<input id="skAbout" maxlength="400"></label><label class="wide">Инструкция<textarea id="skBody" rows="5"></textarea></label></div><button class="btn sm" id="skSave">Сохранить скилл</button>`;
    $("skSave").onclick = () => ui.try(async () => { this.apply(await ui.act("skill_save", { name: $("skName").value, description: $("skAbout").value, body: $("skBody").value })); this.open("skills"); });
    if (sources) {
      $("skFolder").onclick = () => ui.try(() => this.imported({ id: "folder", path: $("skPath").value.trim() }, "skills"));
      $("skZipPick").onclick = () => $("skZip").click();
      $("skZip").onchange = e => { const file = e.target.files[0]; e.target.value = ""; if (file) ui.try(() => this.importZip(file)); };
    }
    this.registryClicks(body, "skills");
  },
  // Архив уходит обычным вложением, а хаб проверяет его содержимое до распаковки.
  async importZip(file) {
    const data = await new Promise((ok, bad) => { const r = new FileReader(); r.onload = () => ok(r.result); r.onerror = () => bad(new Error("файл не прочитан")); r.readAsDataURL(file); });
    const up = await api("/api/files/upload", { name: file.name, data });
    await this.imported({ id: "archive", file_id: (up.file || up).id }, "skills");
  },
  async imported(body, tab) {
    const r = await this.ui.act("registry_import", body), skip = r.skipped || [];
    this.apply(r);
    UI.toast(esc(["Перенесено файлов: " + Number(r.copied), r.left_out ? "пропущено ссылок и секретных файлов: " + Number(r.left_out) : "", r.dropped?.length ? "не перенесены: " + r.dropped.join(", ") : "", ...skip.map(s => s.name + ": " + s.why)].filter(Boolean).join(". ")));
    this.open(tab);
  },
  // Тело своего скилла правится здесь. Перенесённый и плагинный только просматриваются: их обновляет повторный импорт.
  async skillView(name) {
    const ui = this.ui, gen = ++this.viewGen, s = (await ui.act("skill_read", { name })).skill, body = $("stDlgBody");
    if (gen !== this.viewGen) return;
    const info = [["argument-hint", s.argument_hint], ["allowed-tools", s.info.allowed_tools], ["model", s.info.model], ["effort", s.info.effort]].filter(x => x[1]);
    const marks = [s.model_invocable ? "" : "модель не вызывает сама", s.user_invocable ? "" : "скрыт в палитре"].filter(Boolean);
    body.onchange = null;
    body.innerHTML = `<div class="st-row"><button class="btn sm ghost" id="skBack">← Скиллы</button><b class="grow">${esc(s.name)}</b><span class="small muted">${esc(s.source)} · файлов: ${s.files.length}</span></div>
      ${info.length ? `<dl class="st-skill-info">${info.map(([k, v]) => `<dt>${esc(k)}</dt><dd>${esc(v)}</dd>`).join("")}</dl><p class="muted">Это сведения из заголовка. Что модели можно, решает режим чата.</p>` : ""}${marks.length ? `<p class="muted">${esc(marks.join(", "))}</p>` : ""}
      ${s.editable ? `<div class="st-form"><label class="wide">Описание<input id="skEditAbout" maxlength="400" value="${esc(s.description)}"></label><label class="wide">Инструкция<textarea id="skEditBody" rows="12">${esc(s.body)}</textarea></label></div><button class="btn sm" id="skEditSave">Сохранить</button>` : `<pre class="st-skill-text">${esc(s.body)}</pre>`}
      <h4>Файлы</h4>${s.files.map(f => `<button class="st-file" data-skill-file="${esc(f.path)}">· ${esc(f.path)} <span class="small muted">${Number(f.size)} байт</span></button>`).join("")}<pre class="st-skill-text" id="skFileText" hidden></pre>`;
    $("skBack").onclick = () => this.open("skills");
    if (s.editable) $("skEditSave").onclick = () => ui.try(async () => { this.apply(await ui.act("skill_save", { name: s.name, description: $("skEditAbout").value, body: $("skEditBody").value })); UI.toast("Скилл сохранён"); await this.skillView(s.name); });
    let asked = 0;
    body.onclick = e => {
      const b = e.target.closest("[data-skill-file]"); if (!b) return;
      const mine = ++asked;
      ui.try(async () => {
        const out = await ui.act("skill_read", { name: s.name, path: b.dataset.skillFile }).catch(err => { if (mine === asked) $("skFileText").hidden = true; throw err; });
        if (mine !== asked || gen !== this.viewGen) return;
        $("skFileText").textContent = out.file.text; $("skFileText").hidden = false;
      });
    };
  },
  registryClicks(body, tab) {
    const ui = this.ui;
    body.onchange = e => { const t = e.target.dataset.toggle; if (t) ui.try(async () => this.apply(await ui.act("registry_toggle", { key: t, enable: e.target.checked }))); };
    body.onclick = e => {
      const q = s => e.target.closest(s), imp = q("[data-import]"), view = q("[data-skill]"), del = q("[data-skill-del]"), cut = q("[data-plugin-del]");
      if (imp) ui.try(() => this.imported({ id: imp.dataset.import }, tab));
      if (view) ui.try(() => this.skillView(view.dataset.skill));
      const drop = (kind, name, text) => confirm(text) && ui.try(async () => { this.apply(await ui.act("registry_delete", { kind, name })); this.open(tab); });
      if (del) drop("skill", del.dataset.skillDel, `Удалить скилл «${del.dataset.skillDel}» вместе с его файлами?`);
      if (cut) drop("plugin", cut.dataset.pluginDel, `Удалить плагин «${cut.dataset.pluginDel}»?`);
    };
  },
  async tab_plugins(body) {
    const ui = this.ui, rows = ui.data.registry.plugins, sources = (await this.sources())?.filter(s => s.id.startsWith("plugin:"));
    body.innerHTML = `<p class="muted">Плагин — набор скиллов и команд. Файлы скиллов переносятся как данные. Хуки, агенты и MCP-серверы плагинов не переносятся. Установки по адресу из сети нет.</p>
      ${rows.map(p => `<div class="st-item"><div><b>${esc(p.name)}</b><p>${esc(p.description)} · скиллов ${Number(p.skills)}, команд ${Number(p.commands)}</p></div><button class="btn sm ghost" data-plugin-del="${esc(p.id)}">Удалить</button><label><input type="checkbox" data-toggle="plugin:${esc(p.id)}" ${p.enabled ? "checked" : ""}> вкл</label></div>`).join("") || '<div class="st-note">Плагинов пока нет.</div>'}
      ${sources ? `<h4>Доступно для переноса</h4>${sources.map(s => `<div class="st-item"><div><b>${esc(s.name)}</b><p>скиллов ${Number(s.skills)}, команд ${Number(s.commands)}${s.dropped?.length ? " · не переносятся: " + esc(s.dropped.join(", ")) : ""}</p></div><button class="btn sm ghost" data-import="${esc(s.id)}">Перенести</button></div>`).join("") || '<div class="st-note">Источников нет.</div>'}` : ""}`;
    this.registryClicks(body, "plugins");
  },
  tab_commands(body) {
    const ui = this.ui, rows = ui.data.registry.commands;
    body.innerHTML = rows.map(c => `<div class="st-item"><div><b>/${esc(c.name)}</b><p>${esc(c.description)}</p></div><span class="small muted">${esc(c.source)}</span></div>`).join("") +
      `<h4>Своя команда</h4><div class="st-form"><label>Имя<input id="cmName" maxlength="60"></label><label>Описание<input id="cmAbout" maxlength="400"></label><label class="wide">Шаблон, <code>$ARGUMENTS</code> — текст после имени, <code>$0</code>, <code>$1</code> — его слова<textarea id="cmBody" rows="4"></textarea></label></div><button class="btn sm" id="cmSave">Сохранить команду</button>`;
    $("cmSave").onclick = () => ui.try(async () => { this.apply(await ui.act("command_save", { name: $("cmName").value, description: $("cmAbout").value, body: $("cmBody").value })); this.open("commands"); });
  },
  tab_connectors(body) {
    const ui = this.ui, rows = ui.data.settings.connectors || [];
    body.innerHTML = `<p class="muted">Коннектор — сервер MCP. Модель чата видит имена коннекторов в режимах с инструментами, а перечень инструментов запрашивает вызовом. Каждый вызов подтверждается.</p>
      ${rows.map((c, i) => `<div class="st-item"><div><b>${esc(c.name)}</b><p>${esc(c.url || c.command)}</p></div><button class="btn sm ghost" data-test="${i}">Проверить</button><button class="btn sm ghost" data-del="${i}">Удалить</button></div>`).join("")}
      <div class="st-form"><label>Имя<input id="cnName" maxlength="40"></label><label>Тип<select id="cnType"><option value="http">http</option><option value="stdio">stdio</option></select></label><label class="wide">Адрес или команда<input id="cnTarget"></label><label class="wide">Аргументы через пробел (для stdio)<input id="cnArgs"></label></div>
      <div class="st-row"><button class="btn sm" id="cnSave">Добавить</button><span class="small" id="cnState"></span></div>`;
    const save = list => ui.try(async () => { this.apply(await ui.act("connectors_save", { connectors: list })); this.open("connectors"); });
    $("cnSave").onclick = () => { const t = $("cnType").value, v = $("cnTarget").value.trim(); save([...rows, t === "http" ? { name: $("cnName").value, type: t, url: v } : { name: $("cnName").value, type: t, command: v, args: $("cnArgs").value.split(/\s+/).filter(Boolean) }]); };
    body.onclick = e => {
      const del = e.target.closest("[data-del]"), test = e.target.closest("[data-test]");
      if (del) save(rows.filter((_, i) => i !== Number(del.dataset.del)));
      if (test) ui.try(async () => { const r = await ui.act("connector_probe", { connector: rows[Number(test.dataset.test)] }); $("cnState").textContent = r.ok ? "Связь есть, инструментов: " + r.tools.length : r.error; });
    };
  },
  tab_voice(body) {
    const ui = this.ui, v = ui.data.settings.voice, voices = window.speechSynthesis ? speechSynthesis.getVoices() : [];
    body.innerHTML = `<p class="muted">Распознавание и озвучка работают в браузере. В Chrome распознавание отправляет звук в Google.</p><div class="st-form"><label>Голос<select id="vcName"><option value="">Системный</option>${voices.map(x => `<option ${x.name === v.name ? "selected" : ""}>${esc(x.name)}</option>`).join("")}</select></label>
      <label>Скорость<input id="vcRate" type="number" min="0.5" max="2" step="0.1" value="${Number(v.rate)}"></label><label>Язык<input id="vcLang" maxlength="12" value="${esc(v.lang)}"></label><label><span><input type="checkbox" id="vcAuto" ${v.auto_read ? "checked" : ""}> Читать ответы вслух</span></label></div><button class="btn sm" id="vcSave">Сохранить</button>`;
    $("vcSave").onclick = () => ui.try(async () => { this.apply(await ui.act("settings_save", { voice: { name: $("vcName").value, rate: Number($("vcRate").value), lang: $("vcLang").value, auto_read: $("vcAuto").checked } })); UI.toast("Сохранено"); });
  },
};
