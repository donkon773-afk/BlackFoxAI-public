"use strict";
// ---------------------------------------------------------------------------
// Живые окна программ ПК хаба (web/live.js):
// 1) Вкладка хаба «🖥 Программы и приложения» (#liveRoot в web/index.html)
// 2) Вкладка «Программа» в правой панели «Чата ИИ» (#clPaneBody в web/app/)
// Работает поверх POST /api/toolbox (только super_admin):
// live_list, live_open, live_frame, live_input, live_resize, live_close.
// Все динамические строки проходят строго через lvEsc() или textContent.
// ---------------------------------------------------------------------------

const lvEsc = (s) => {
  if (typeof esc === "function") return esc(s);
  return String(s ?? "")
    .replace(/&/g, "&amp;")
    .replace(/</g, "&lt;")
    .replace(/>/g, "&gt;")
    .replace(/"/g, "&quot;")
    .replace(/'/g, "&#39;");
};

const Live = {
  FAST_POLL_MS: 45, // до ~20 кадров в секунду при активности и изменениях
  SLOW_POLL_MS: 1000, // до 1 раза в секунду без изменений
  DEFAULT_WIDTH: 1280,
  DEFAULT_HEIGHT: 800,
  frameAction: "live_frame",

  // Один просмотрщик кадров для живых окон и машин: без параллельных запросов,
  // 125–1000 мс, остановка в фоне, общий показ PNG.
  createFrameViewer(root, call, render) {
    return Object.assign(Object.create(this), {root, call, render, frameAction: "vm_screen",
      openWindows: [], activeId: "", frameTimer: 0, pollInterval: this.FAST_POLL_MS,
      unchangedCount: 0, paused: true, pollingInFlight: false, webTimer: 0, budget: null});
  },

  // Известные флаги моста программ ArtCraft (справка и запасное определение bridge, если поле не передано)
  BRIDGE_INFO: {
    cadcraft: { bridge: true, flag: "--connect" },
    deckcraft: { bridge: true, flag: "--connect" },
    designcraft: { bridge: true, flag: "--connect" },
    solidcraft: { bridge: true, flag: "--connect" },
    soundcraft: { bridge: true, flag: "--connect" },
    vectorcraft: { bridge: true, flag: "--connect" },
    wordcraft: { bridge: true, flag: "--connect" },
    gridcraft: { bridge: true, flag: "--connect" },
    photocraft: { bridge: true, flag: "--bridge", tokenFile: true },
    effectcraft: { bridge: true, flag: "--bridge" },
    filmcraft: { bridge: true, flag: "--bridge" },
    texturecraft: { bridge: true, flag: "--bridge" },
    anicraft: { bridge: true, flag: "--bridge" },
    figcraft: { bridge: true, flag: "--attach" },
    pdfcraft: { bridge: true, flag: "--connect", tokenFile: true },
    mailcraft: { bridge: false, flag: "" },
    "craft-anything": { bridge: false, flag: "" },
  },

  RESERVED_TOOLS: new Set(["apps_list", "list_tools", "hubtools", "connector"]),

  root: null,
  opts: {},
  loading: false,
  loadError: "",
  actionError: "",
  openingApp: "",
  webapps: [],
  activeWeb: "",
  webBusy: "",
  webTimer: 0,
  budget: null,

  budgetHtml() {
    const b = this.budget;
    if (!b) return "";
    const gb = n => typeof n === "number" ? (n / 1073741824).toFixed(1) + " ГБ" : "нет данных";
    const low = typeof b.virtual_free === "number" && b.virtual_free < (b.virtual_min_gb || 6) * 1073741824;
    return `<div class="lv-alert ${b.arma_running || low ? "warn" : ""}" role="status">
      Режим: <b>${lvEsc(b.mode_title || "")}</b> · Свободная ОЗУ: ${gb(b.ram_free)} · Виртуальная память: ${gb(b.virtual_free)}
      · Видеопамять: ${(b.gpus || []).map(g => lvEsc(g.name) + ": " + gb(g.free)).join(", ") || "нет данных"}
      ${b.warning ? "<p>" + lvEsc(b.warning) + "</p>" : ""}${low ? "<p>Мало виртуальной памяти. Новые тяжёлые запуски отложены.</p>" : ""}
      ${(b.warnings || []).map(w => "<p>" + lvEsc(w) + "</p>").join("")}
      ${this.isSuperAdmin() ? `<div>Режим владельца:
        <button class="lv-btn sm" data-act="budget-mode" data-mode="work">Работа</button>
        <button class="lv-btn sm" data-act="budget-mode" data-mode="game">Игра</button>
        <button class="lv-btn sm" data-act="budget-mode" data-mode="night">Ночь</button>
        <label>Запас памяти, ГБ <input data-budget-limit type="number" min="1" max="256" value="${lvEsc(b.virtual_min_gb || 6)}" style="width:5em"></label>
        <label>Останов после простоя, с <input data-budget-idle type="number" min="30" max="86400" value="${lvEsc(b.idle_s || 900)}" style="width:6em"></label>
        <button class="lv-btn sm" data-act="budget-mode" data-mode="${lvEsc(b.mode)}">Сохранить</button></div>` : ""}
    </div>`;
  },

  webappsHtml() {
    if (!this.isSuperAdmin()) return "";
    const states = {missing:"Не создана", creating:"Создаётся…", stopped:"Остановлено", starting:"Запускается…", ready:"Готово", installing:"Устанавливается…", error:"Ошибка"};
    const active = this.webapps.find(a => a.id === this.activeWeb);
    return `<section class="lv-panel"><h3>Веб-приложения</h3>
      ${this.webapps.filter(a => a.id !== "workshop").map(a => `<article class="lv-app-card">
        <b>${lvEsc(a.title)}</b> · ${lvEsc(a.license)} <p>${lvEsc(a.about)}</p>
        <p role="status">${lvEsc(states[a.state] || "Остановлено")}${a.error ? ": " + lvEsc(a.error) : ""}</p>
        <p>ОЗУ: ${typeof a.ram_bytes === "number" ? (a.ram_bytes / 1048576).toFixed(0) + " МБ" : "расчётный запас " + lvEsc(a.ram_mb) + " МБ"}</p>
        <button class="lv-btn sm" data-act="webapp-open" data-app="${lvEsc(a.id)}" ${this.webBusy || !a.installed || a.state === "installing" ? "disabled" : ""}>Открыть</button>
        <button class="lv-btn sm" data-act="webapp-stop" data-app="${lvEsc(a.id)}">Остановить</button>
        ${!a.installed ? `<button class="lv-btn sm" data-act="webapp-install" data-app="${lvEsc(a.id)}" ${a.state === "installing" ? "disabled" : ""}>Установить в отдельное окружение</button>` : ""}
        ${a.output ? "<details><summary>Журнал приложения</summary><pre style=\"white-space:pre-wrap\">" + lvEsc(a.output) + "</pre></details>" : ""}
      </article>`).join("")}
      ${active ? `<div role="tablist"><button class="lv-btn" role="tab" aria-selected="true">${lvEsc(active.title)}</button>
        <button class="lv-btn sm" data-act="webapp-tab-close">Закрыть вкладку</button></div>
        ${active.state === "ready" ? `<iframe title="${lvEsc(active.title)}" src="/x/${encodeURIComponent(active.id)}/${active.id === "workshop" ? "?path=x%2Fworkshop%2F&autoconnect=true" : ""}" sandbox="allow-scripts allow-same-origin allow-forms allow-downloads" referrerpolicy="no-referrer" style="width:100%;height:70vh;border:0"></iframe>` :
        `<p role="status">${lvEsc(states[active.state] || "Остановлено")}. ${lvEsc(active.error || "Дождитесь готовности приложения.")}</p>`}` : ""}
    </section>`;
  },

  workshopHtml() {
    if (!this.isSuperAdmin()) return "";
    const a = this.webapps.find(a => a.id === "workshop");
    if (!a) return "";
    const states = {missing:"Не создана", creating:"Создаётся…", installing:"Устанавливаются программы внутри машины…", starting:"Запускается…", ready:"Готова", stopped:"Состояние сохранено или машина выключена", error:"Ошибка"};
    const busy = !!this.webBusy || a.state === "creating";
    return `<section class="lv-panel" aria-label="Мастерская"><h3>Мастерская</h3>
      <p>Окна Linux-программ в этой вкладке. Та же рабочая среда доступна нейросети через <b>@apps → workshop</b>; каждое действие требует вашего подтверждения.</p>
      <p role="status">${lvEsc(states[a.state] || a.state)} · ${lvEsc(a.vm_state_title || "")}${a.error ? ": " + lvEsc(a.error) : ""}</p>
      <p>Память: ${lvEsc(a.ram_mb || 6144)} МБ · динамический диск до ${lvEsc(a.disk_gb || 40)} ГБ. После 30 минут без открытой вкладки и действий состояние сохраняется.</p>
      ${!a.installed ? `<p>При создании Debian скачает программы из своих репозиториев: Xpra, Openbox, GIMP, Inkscape, QGIS, Wireshark и средства управления окнами. Если Xpra нет в Debian, установщик подключит официальный репозиторий Xpra через проверяемый каталог ключей Debian. Нужен интернет внутри машины. Ориентир: 8–16 ГБ на диске; точный объём зависит от пакетов. Песочница Dev AI создаётся отдельно.</p>
        <label>Память, МБ <input data-workshop-ram type="number" min="6144" max="8192" value="6144"></label>
        <label>Диск, ГБ <input data-workshop-disk type="number" min="20" max="200" value="40"></label>
        <button class="lv-btn" data-act="workshop-create" ${busy ? "disabled" : ""}>Создать мастерскую</button>` :
        `<button class="lv-btn" data-act="webapp-open" data-app="workshop" ${busy ? "disabled" : ""}>Открыть</button>
        <button class="lv-btn sm" data-act="webapp-stop" data-app="workshop">Сохранить состояние</button>
        <div>${(a.programs || []).map(p => `<p>${lvEsc(p.title)} <button class="lv-btn sm" data-act="workshop-launch" data-program="${lvEsc(p.id)}" ${busy || a.state !== "ready" ? "disabled" : ""}>Открыть окно</button></p>`).join("")}</div>`}
      <small>Xpra: GPL-2.0-or-later · HTML5-клиент: MPL-2.0 · виртуализация: VirtualBox 7.2, GPL-3.0</small>
    </section>`;
  },

  async workshopAction(action, program) {
    let payload = {};
    if (action === "workshop_create") {
      const ram = this.root.querySelector("[data-workshop-ram]");
      const disk = this.root.querySelector("[data-workshop-disk]");
      payload = {ram_mb:Number(ram.value), disk_gb:Number(disk.value)};
      if (!Number.isInteger(payload.ram_mb) || payload.ram_mb < 6144 || payload.ram_mb > 8192 ||
          !Number.isInteger(payload.disk_gb) || payload.disk_gb < 20 || payload.disk_gb > 200) {
        this.actionError = "Память — 6144–8192 МБ, диск — 20–200 ГБ";
        this.render(); return;
      }
      if (!window.confirm(`Создать мастерскую: ${payload.ram_mb} МБ памяти, динамический диск до ${payload.disk_gb} ГБ? Внутри машины будут скачаны Debian-пакеты программ.`)) return;
      payload.confirm = {ram_mb:payload.ram_mb, disk_gb:payload.disk_gb};
    } else payload.program = program;
    this.webBusy = "workshop";
    this.actionError = "";
    this.render();
    try {
      const res = await this.call(action, payload, "Повторите пароль владельца для мастерской");
      if (!res || res.ok === false || res.error) throw new Error(res && (res.message || res.error) || "Мастерская не ответила");
      const a = this.webapps.find(a => a.id === "workshop");
      if (a && res.app) Object.assign(a, res.app);
      if (action === "workshop_launch") this.activeWeb = "workshop";
    } catch (err) { this.actionError = err.message || String(err); }
    finally { this.webBusy = ""; this.render(); this.scheduleWebPoll(); }
  },

  async webAction(action, id) {
    this.webBusy = id;
    this.actionError = "";
    this.render();
    try {
      const res = await this.call(action, {id}, "Подтвердите действие с веб-приложением паролем");
      if (!res || res.ok === false || res.error) throw new Error(res && (res.message || res.error) || "Приложение не ответило");
      const row = this.webapps.find(a => a.id === id);
      if (row && res.app) Object.assign(row, res.app);
      if (action === "webapp_start") this.activeWeb = id;
      if (action === "webapp_stop" && this.activeWeb === id) this.activeWeb = "";
    } catch (err) {
      this.actionError = err.message || String(err);
    } finally {
      this.webBusy = "";
      this.render();
      this.scheduleWebPoll();
    }
  },

  async setBudgetMode(mode) {
    const limit = this.root && this.root.querySelector("[data-budget-limit]");
    const idle = this.root && this.root.querySelector("[data-budget-idle]");
    try {
      const payload = {mode};
      if (limit) payload.virtual_min_gb = Number(limit.value);
      if (idle) payload.idle_s = Number(idle.value);
      const res = await this.call("mode_set", payload);
      if (!res || res.ok === false || res.error) throw new Error(res && (res.message || res.error) || "Режим не сохранён");
      this.budget = res.budget;
      this.actionError = res.machines_saved && res.machines_saved.errors && res.machines_saved.errors.length
        ? "Режим сохранён, но не все машины удалось сохранить. Проверьте их во вкладке «Машины»." : "";
    } catch (err) { this.actionError = err.message || String(err); }
    this.render();
  },

  scheduleWebPoll() {
    if (this.webTimer && typeof clearTimeout === "function") clearTimeout(this.webTimer);
    if (this.paused || typeof setTimeout !== "function" || !this.budget) return;
    this.webTimer = setTimeout(async () => {
      this.webTimer = 0;
      if (this.paused) return;
      try {
        const res = await this.call(this.isSuperAdmin() ? "webapps" : "budget");
        if (res && res.budget) this.budget = res.budget;
        const before = this.webapps.find(a => a.id === this.activeWeb);
        const prevState = before && before.state;
        if (res && Array.isArray(res.webapps)) this.webapps = res.webapps;
        const active = this.webapps.find(a => a.id === this.activeWeb);
        // Пока открыто окно программы, страницу целиком не перерисовываем: это рвало перетаскивание и сбрасывало прокрутку.
        if ((!active || active.state !== "ready" || prevState !== "ready") && !this.getActiveWindow()) this.render();
        else {
          const box = this.root && this.root.querySelector("[data-budget-banner]");
          if (box) box.innerHTML = this.budgetHtml();
        }
      } catch (err) {
        this.actionError = err.message || String(err);
        this.render();
      }
      this.scheduleWebPoll();
    }, this.webapps.some(a => a.state === "starting" || a.state === "installing") ? 700 : 5000);
  },

  apps: [],
  openWindows: [],
  activeId: "",
  targetAppId: "",
  search: "",
  offscreen: false,
  onHost: false,

  frameTimer: 0,
  pollInterval: 125,
  unchangedCount: 0,
  paused: false,
  pollingInFlight: false,
  visibilityBound: false,

  lastAiChatUrl: "",
  lastAiChatPrompt: "",
  lastAiChatApp: "",

  // ---- роль и окружение ----
  role() {
    if (this.opts && this.opts.role) return this.opts.role;
    if (typeof CL !== "undefined" && CL.data && CL.data.role) return CL.data.role;
    if (typeof State !== "undefined" && State.you && State.you.role) return State.you.role;
    if (typeof Auth !== "undefined" && Auth.role) return Auth.role;
    if (typeof State !== "undefined" && State.isSuperAdmin) return "super_admin";
    if (typeof State !== "undefined" && State.isAdmin) return "admin";
    return "super_admin";
  },

  isSuperAdmin() {
    const r = this.role();
    if (r === "super_admin" || r === "dev_admin") return true;
    return typeof State !== "undefined" && !!State.isSuperAdmin;
  },

  isInChat() {
    if (this.opts && this.opts.inChat !== undefined) return !!this.opts.inChat;
    return typeof CL !== "undefined" && !!CL.act && this.root && this.root.id === "clPaneBody";
  },

  toast(msg, kind = "") {
    if (typeof CL !== "undefined" && typeof CL.toast === "function") return CL.toast(String(msg || ""), kind);
    if (typeof UI !== "undefined" && typeof UI.toast === "function") return UI.toast(lvEsc(String(msg || "")), kind);
  },

  hasBridge(appOrId) {
    if (appOrId && typeof appOrId === "object") {
      if (appOrId.bridge !== undefined) return Boolean(appOrId.bridge);
      const id = String(appOrId.id || "").toLowerCase();
      if (Object.prototype.hasOwnProperty.call(this.BRIDGE_INFO, id)) return this.BRIDGE_INFO[id].bridge;
      return false;
    }
    const id = String(appOrId || "").toLowerCase();
    const found = this.apps.find((a) => String(a.id || "").toLowerCase() === id);
    if (found && found.bridge !== undefined) return Boolean(found.bridge);
    if (Object.prototype.hasOwnProperty.call(this.BRIDGE_INFO, id)) return this.BRIDGE_INFO[id].bridge;
    return false;
  },

  cleanB64(raw) {
    return String(raw || "").replace(/[^A-Za-z0-9+/=]/g, "");
  },

  // ---- вызов POST /api/toolbox с поддержкой stepup_required ----
  async call(action, body = {}, stepupReason = "") {
    const payload = { action, ...(body || {}) };
    const promptMsg = stepupReason || "Подтвердите действие паролем супер-админа";
    const doStepup = async (msg) => {
      if (typeof Auth !== "undefined" && typeof Auth.stepup === "function") {
        await Auth.stepup(msg || promptMsg);
        return true;
      }
      if (typeof Stepup !== "undefined" && typeof Stepup.confirm === "function") {
        await Stepup.confirm(msg || promptMsg);
        return true;
      }
      return false;
    };
    try {
      const res = await api("/api/toolbox", payload);
      if (res && res.error === "stepup_required") {
        if (await doStepup(res.message || promptMsg)) {
          return await api("/api/toolbox", payload, { noStepup: true });
        }
      }
      return res;
    } catch (err) {
      if (err && (err.error === "stepup_required" || err.message === "stepup_required")) {
        if (await doStepup(err.reason || err.message || promptMsg)) {
          return await api("/api/toolbox", payload, { noStepup: true });
        }
      }
      throw err;
    }
  },

  // ---- точки входа для хаба и правой панели «Чата ИИ» ----
  open(container, opts) {
    const box = container || (typeof $ === "function" ? $("liveRoot") : null);
    if (!box) return;
    this.paused = false;
    return this.mount(box, { inChat: false, ...(opts || {}) });
  },

  openChatPane(container, opts = {}) {
    const box = container || (typeof $ === "function" ? $("clPaneBody") : null);
    if (!box) return;
    this.paused = false;
    if (opts && opts.targetApp) {
      this.targetAppId = String(opts.targetApp);
    }
    return this.mount(box, { inChat: true, ...(opts || {}) });
  },

  leave() {
    this.pause();
    // Закрытый раздел не должен держать Xpra WebSocket и мешать сохранению ВМ.
    if (this.activeWeb === "workshop") {
      this.activeWeb = "";
      this.render();
    }
  },

  pause() {
    this.paused = true;
    if (this.webTimer && typeof clearTimeout === "function") clearTimeout(this.webTimer);
    this.webTimer = 0;
    this.stopFramePoll();
  },

  resume() {
    this.paused = false;
    this.scheduleWebPoll();
    this.unchangedCount = 0;
    this.pollInterval = this.FAST_POLL_MS;
    if (this.getActiveWindow() && !this.isDocumentHidden()) {
      this.scheduleFramePoll(0);
    }
  },

  isDocumentHidden() {
    if (typeof document !== "undefined" && typeof document.hidden === "boolean") {
      return document.hidden;
    }
    return false;
  },

  onVisibilityChange(forceHidden) {
    const hidden = forceHidden !== undefined ? Boolean(forceHidden) : this.isDocumentHidden();
    if (hidden) {
      this.pause();
    } else {
      this.resume();
    }
  },

  bindVisibility() {
    if (this.visibilityBound) return;
    if (typeof document !== "undefined" && typeof document.addEventListener === "function") {
      this.visibilityBound = true;
      document.addEventListener("visibilitychange", () => this.onVisibilityChange());
    }
  },

  // ---- монтирование и загрузка состояния ----
  async mount(container, opts = {}) {
    if (!container) return this;
    const sameRoot = this.root === container;
    this.root = container;
    this.opts = { ...(opts || {}) };
    if (opts.targetApp) {
      this.targetAppId = String(opts.targetApp);
    }
    this.paused = false;
    this.bindVisibility();
    if (!sameRoot || !container.dataset || container.dataset.lvBound !== "1") {
      this.bindContainer(container);
      if (container.dataset) container.dataset.lvBound = "1";
    }
    this.render();
    await this.loadList();
    return this;
  },

  mergeOpenWindows(serverOpen) {
    const prevById = new Map(this.openWindows.map((w) => [String(w.id), w]));
    const next = [];
    for (const raw of Array.isArray(serverOpen) ? serverOpen : []) {
      if (!raw || !raw.id) continue;
      const id = String(raw.id);
      const prev = prevById.get(id) || {};
      next.push({
        id,
        app: String(raw.app || prev.app || ""),
        title: String(raw.title || prev.title || raw.app || id),
        w: Number(raw.w) || Number(prev.w) || this.DEFAULT_WIDTH,
        h: Number(raw.h) || Number(prev.h) || this.DEFAULT_HEIGHT,
        offscreen: raw.offscreen !== undefined ? Boolean(raw.offscreen) : Boolean(prev.offscreen),
        input_mode: raw.input_mode || prev.input_mode || "",
        hidden: raw.hidden !== undefined ? Boolean(raw.hidden) : prev.hidden,
        seq: prev.seq || 0,
        png_b64: prev.png_b64 || "",
      });
    }
    this.openWindows = next;

    // Если задана целевая программа (например, из вызова @apps в чате) и её окно открыто — активируем его
    if (this.targetAppId) {
      const match = this.openWindows.find((w) => w.app === this.targetAppId);
      if (match) {
        this.activeId = match.id;
      }
    }

    if (!this.activeId || !this.openWindows.some((w) => w.id === this.activeId)) {
      this.activeId = this.openWindows[0] ? this.openWindows[0].id : "";
    }
  },

  async loadList() {
    if (!this.isSuperAdmin()) {
      if (this.role() === "admin") {
        try {
          const res = await this.call("budget");
          this.budget = res.budget;
          this.scheduleWebPoll();
        } catch (err) { this.loadError = err.message || String(err); }
      }
      this.render();
      return;
    }
    this.loading = true;
    this.loadError = "";
    this.render();
    try {
      const res = await this.call("live_list", {platform: true});
      if (res && res.ok === false) {
        throw new Error(res.message || res.error || "Не удалось загрузить список программ");
      }
      const rawApps = Array.isArray(res && res.apps) ? res.apps : [];
      this.apps = rawApps.map((a) => ({
        id: String(a.id || ""),
        title: String(a.title || a.id || ""),
        about: String(a.about || ""),
        installed: Boolean(a.installed),
        bridge: this.hasBridge(a),
      }));
      this.mergeOpenWindows(res && (res.open || res.windows));   // сервер отдаёт «windows»: раньше открытые окна пропадали после перезагрузки страницы
      if (res && res.budget) this.budget = res.budget;
      if (res && Array.isArray(res.webapps)) this.webapps = res.webapps;
      this.scheduleWebPoll();
    } catch (err) {
      this.loadError = err && err.message ? err.message : String(err);
    } finally {
      this.loading = false;
      this.render();
      if (this.getActiveWindow() && !this.paused && !this.isDocumentHidden()) {
        this.unchangedCount = 0;
        this.pollInterval = this.FAST_POLL_MS;
        await this.pollFrame();
      } else {
        this.stopFramePoll();
      }
    }
  },

  getActiveWindow() {
    if (!this.activeId) return null;
    return this.openWindows.find((w) => w.id === this.activeId) || null;
  },

  getAppInfo(appId) {
    const clean = String(appId || "").toLowerCase();
    return this.apps.find((a) => String(a.id || "").toLowerCase() === clean) || null;
  },

  // ---- опрос live_frame: 8 раз/с -> до 1 раза/с без изменений, пауза во фоне ----
  calcPollInterval(unchangedCount = 0) {
    const n = Math.max(0, Number(unchangedCount) || 0);
    if (n <= 0) return this.FAST_POLL_MS; // 125 мс (8 раз в секунду)
    const backedOff = this.FAST_POLL_MS * Math.pow(2, n);
    return Math.min(this.SLOW_POLL_MS, Math.round(backedOff));
  },

  stopFramePoll() {
    if (this.frameTimer) {
      clearTimeout(this.frameTimer);
      this.frameTimer = 0;
    }
  },

  scheduleFramePoll(delayMs) {
    this.stopFramePoll();
    if (this.paused || this.isDocumentHidden()) return;
    if (!this.getActiveWindow()) return;
    if (typeof setTimeout !== "function") return;
    const ms = delayMs !== undefined ? Math.max(0, Number(delayMs) || 0) : this.pollInterval;
    this.frameTimer = setTimeout(() => {
      this.frameTimer = 0;
      this.pollFrame();
    }, ms);
  },

  async pollFrame() {
    this.stopFramePoll();
    if (this.paused || this.isDocumentHidden()) return null;
    const win = this.getActiveWindow();
    if (!win) return null;
    if (this.pollingInFlight) return null;

    this.pollingInFlight = true;
    const reqId = win.id;
    const since = win.seq || 0;
    try {
      const res = await this.call(this.frameAction, { id: reqId, since });
      const cur = this.openWindows.find((w) => w.id === reqId);
      if (!cur) return res;
      if (res && res.ok !== false) {
        if (res.w) cur.w = Number(res.w) || cur.w;
        if (res.h) cur.h = Number(res.h) || cur.h;
        if (res.seq !== undefined && res.seq !== null) cur.seq = res.seq;
        if (res.input_mode) cur.input_mode = res.input_mode;
        if (res.changed) {
          this.unchangedCount = 0;
          this.pollInterval = this.FAST_POLL_MS;
          if (res.png_b64) {
            cur.png_b64 = this.cleanB64(res.png_b64);
          }
          if (this.activeId === cur.id) {
            this.updateFrameInDom(cur);
          }
        } else {
          this.unchangedCount += 1;
          this.pollInterval = this.calcPollInterval(this.unchangedCount);
        }
      } else if (res) {
        // Причину показываем человеку, а не вечное «Ожидание снимка».
        this.unchangedCount += 1;
        this.pollInterval = this.calcPollInterval(this.unchangedCount);
        const hint = this.root && typeof this.root.querySelector === "function" ? this.root.querySelector(".lv-placeholder") : null;
        if (hint) hint.textContent = String(res.message || res.error || "Окно программы не отвечает");
      }
      return res;
    } catch (_) {
      this.unchangedCount += 1;
      this.pollInterval = this.calcPollInterval(this.unchangedCount);
      return null;
    } finally {
      this.pollingInFlight = false;
      if (!this.paused && !this.isDocumentHidden() && this.getActiveWindow() && this.activeId === reqId) {
        this.scheduleFramePoll(this.pollInterval);
      }
    }
  },

  updateFrameInDom(win) {
    if (!this.root || !win) return;
    const img =
      typeof this.root.querySelector === "function"
        ? this.root.querySelector(`[data-live-img="${win.id}"]`) || this.root.querySelector(".lv-screen-img")
        : null;
    if (img && win.png_b64) {
      img.src = `data:image/png;base64,${win.png_b64}`;
      img.setAttribute("data-w", String(win.w || this.DEFAULT_WIDTH));
      img.setAttribute("data-h", String(win.h || this.DEFAULT_HEIGHT));
      return;
    }
    this.render();
  },

  // ---- открытие, закрытие, изменение размера и скрытие окна на ПК хаба ----
  async openWindow(appId, opts = {}) {
    if (!this.isSuperAdmin() || !appId || this.openingApp) return null;
    const cleanId = String(appId).trim();
    const app = this.getAppInfo(cleanId);
    const title = app ? app.title : cleanId;
    const width = Number(opts.width) || this.DEFAULT_WIDTH;
    const height = Number(opts.height) || this.DEFAULT_HEIGHT;
    // По умолчанию окно открывается на скрытом рабочем столе ПК хаба: человек за тем ПК его не видит,
    // оно не забирает у него фокус, мышь и клавиатуру. «Показать на ПК хаба» — прежний режим с видимым окном.
    const onHost = opts.onHost !== undefined ? Boolean(opts.onHost) : Boolean(this.onHost);
    const offscreen = false;

    this.actionError = "";
    this.openingApp = cleanId;
    this.render();
    try {
      const reason = `Открытие окна программы «${title}» на ПК хаба`;
      const res = await this.call("live_open", { app: cleanId, width, height, offscreen, hidden: !onHost }, reason);
      if (!res || res.ok === false) {
        throw new Error((res && (res.message || res.error)) || "Не удалось открыть окно программы");
      }
      const winId = String(res.id || `${cleanId}_1`);
      const w = Number(res.w) || width;
      const h = Number(res.h) || height;
      const existing = this.openWindows.find((x) => x.id === winId);
      if (existing) {
        existing.w = w;
        existing.h = h;
        existing.offscreen = offscreen;
        existing.hidden = !onHost;
        existing.input_mode = res.input_mode || existing.input_mode;
        existing.title = res.title ? String(res.title) : existing.title;
      } else {
        this.openWindows.push({
          id: winId,
          app: cleanId,
          title: String(res.title || title),
          w,
          h,
          offscreen,
          hidden: !onHost,
          input_mode: res.input_mode || "",
          seq: 0,
          png_b64: "",
        });
      }
      this.activeId = winId;
      if (this.targetAppId === cleanId) {
        this.targetAppId = "";
      }
      this.unchangedCount = 0;
      this.pollInterval = this.FAST_POLL_MS;
      this.render();
      if (!this.paused && !this.isDocumentHidden()) {
        await this.pollFrame();
      }
      return res;
    } catch (err) {
      this.actionError = err && err.message ? err.message : String(err);
      this.toast(this.actionError, "err");
      this.render();
      return null;
    } finally {
      this.openingApp = "";
      this.render();
    }
  },

  async closeWindow(winId) {
    const id = String(winId || this.activeId || "").trim();
    if (!id) return null;
    this.actionError = "";
    try {
      const res = await this.call("live_close", { id });
      this.openWindows = this.openWindows.filter((w) => w.id !== id);
      if (this.activeId === id) {
        this.activeId = this.openWindows[0] ? this.openWindows[0].id : "";
      }
      if (!this.activeId) {
        this.stopFramePoll();
      }
      this.render();
      if (this.activeId && !this.paused && !this.isDocumentHidden()) {
        this.unchangedCount = 0;
        this.pollInterval = this.FAST_POLL_MS;
        await this.pollFrame();
      }
      return res;
    } catch (err) {
      this.actionError = err && err.message ? err.message : String(err);
      this.toast(this.actionError, "err");
      this.render();
      return null;
    }
  },

  async resizeWindow(winId, width, height) {
    const win = winId ? this.openWindows.find((w) => w.id === winId) : this.getActiveWindow();
    if (!win) return null;
    const viewport =
      this.root && typeof this.root.querySelector === "function" ? this.root.querySelector(".lv-viewport") : null;
    const rect = viewport && typeof viewport.getBoundingClientRect === "function" ? viewport.getBoundingClientRect() : null;
    const w = Math.max(320, Math.round(Number(width) || (rect && rect.width) || this.DEFAULT_WIDTH));
    const h = Math.max(240, Math.round(Number(height) || (rect && rect.height) || Math.round(w * 0.625) || this.DEFAULT_HEIGHT));
    this.actionError = "";
    try {
      const res = await this.call("live_resize", { id: win.id, width: w, height: h });
      if (res && res.ok === false) {
        throw new Error(res.message || res.error || "Не удалось изменить размер окна");
      }
      win.w = Number(res && res.w) || w;
      win.h = Number(res && res.h) || h;
      this.unchangedCount = 0;
      this.pollInterval = this.FAST_POLL_MS;
      this.render();
      if (!this.paused && !this.isDocumentHidden()) {
        await this.pollFrame();
      }
      return res;
    } catch (err) {
      this.actionError = err && err.message ? err.message : String(err);
      this.toast(this.actionError, "err");
      this.render();
      return null;
    }
  },

  // Переключить «видно на ПК хаба / скрыто». Программа закрывается и открывается заново в другом режиме.
  async toggleOffscreen(winId) {
    const win = winId ? this.openWindows.find((w) => w.id === winId) : this.getActiveWindow();
    if (!win) {
      this.onHost = !this.onHost;
      this.render();
      return null;
    }
    const toHost = win.hidden !== false;
    const ask = toHost
      ? "Показать окно на экране ПК хаба? Программа будет закрыта и открыта заново; несохранённое в ней пропадёт. Ввод из хаба начнёт занимать мышь и клавиатуру того ПК."
      : "Скрыть окно с экрана ПК хаба? Программа будет закрыта и открыта заново; несохранённое в ней пропадёт.";
    if (typeof window !== "undefined" && window.confirm && !window.confirm(ask)) return null;
    this.onHost = toHost;
    try {
      await this.call("live_close", { id: win.id, force: true });
    } catch (err) {
      this.actionError = err && err.message ? err.message : String(err);
    }
    this.openWindows = this.openWindows.filter((w) => w.id !== win.id);
    return await this.openWindow(win.app, { width: win.w || this.DEFAULT_WIDTH, height: win.h || this.DEFAULT_HEIGHT, onHost: toHost });
  },

  selectWindow(winId) {
    const found = this.openWindows.find((w) => w.id === winId);
    if (!found) return;
    this.activeId = found.id;
    this.targetAppId = "";
    this.unchangedCount = 0;
    this.pollInterval = this.FAST_POLL_MS;
    this.render();
    if (!this.paused && !this.isDocumentHidden()) {
      this.pollFrame();
    }
  },

  // ---- пересчёт координат мыши с учётом масштаба и отправка live_input ----
  mapCoords(a, b, c, d, e, f) {
    let relX = 0;
    let relY = 0;
    let dispW = 1;
    let dispH = 1;
    let winW = this.DEFAULT_WIDTH;
    let winH = this.DEFAULT_HEIGHT;

    if (typeof a === "number" && typeof b === "number" && typeof c === "number" && typeof d === "number") {
      // Сигнатура: mapCoords(relX, relY, dispW, dispH, winW, winH)
      relX = a;
      relY = b;
      dispW = c || 1;
      dispH = d || 1;
      winW = Number(e) || dispW;
      winH = Number(f) || dispH;
    } else if (typeof a === "number" && typeof b === "number" && c && typeof c === "object") {
      // Сигнатура: mapCoords(clientX, clientY, rect, winW, winH)
      const left = Number(c.left ?? c.x ?? 0) || 0;
      const top = Number(c.top ?? c.y ?? 0) || 0;
      relX = a - left;
      relY = b - top;
      dispW = Number(c.width || c.clientWidth) || 1;
      dispH = Number(c.height || c.clientHeight) || 1;
      winW = Number(d ?? c.winW ?? c.naturalWidth) || dispW;
      winH = Number(e ?? c.winH ?? c.naturalHeight) || dispH;
    } else if (a && typeof a === "object") {
      // Сигнатура: mapCoords(event, elemOrRect, win)
      const ev = a;
      const target = b || ev.currentTarget || ev.target || {};
      const rect =
        typeof target.getBoundingClientRect === "function"
          ? target.getBoundingClientRect()
          : target || { left: 0, top: 0, width: 1, height: 1 };
      const left = Number(rect.left ?? rect.x ?? 0) || 0;
      const top = Number(rect.top ?? rect.y ?? 0) || 0;
      if (ev.clientX !== undefined && ev.clientY !== undefined) {
        relX = Number(ev.clientX) - left;
        relY = Number(ev.clientY) - top;
      } else {
        relX = Number(ev.offsetX ?? ev.x ?? 0);
        relY = Number(ev.offsetY ?? ev.y ?? 0);
      }
      dispW = Number(rect.width || target.clientWidth) || 1;
      dispH = Number(rect.height || target.clientHeight) || 1;
      const win = c || this.getActiveWindow() || {};
      winW = Number(win.w || win.width || target.naturalWidth) || dispW;
      winH = Number(win.h || win.height || target.naturalHeight) || dispH;
    }

    const safeDispW = Math.max(1, dispW);
    const safeDispH = Math.max(1, dispH);
    const safeWinW = Math.max(1, winW);
    const safeWinH = Math.max(1, winH);

    const rawX = Math.round((relX * safeWinW) / safeDispW);
    const rawY = Math.round((relY * safeWinH) / safeDispH);
    const x = Math.max(0, Math.min(safeWinW, rawX));
    const y = Math.max(0, Math.min(safeWinH, rawY));
    return { x, y };
  },

  scaleCoords(x, y, rectOrW, hOrWinW, winWOrH, maybeWinH) {
    return this.mapCoords(x, y, rectOrW, hOrWinW, winWOrH, maybeWinH);
  },

  buttonName(btn) {
    if (btn === "right" || btn === 2) return "right";
    if (btn === "middle" || btn === 1) return "middle";
    return "left";
  },

  buildMouseEvent(type, domEvent, elem, win) {
    const targetWin = win || this.getActiveWindow() || { w: this.DEFAULT_WIDTH, h: this.DEFAULT_HEIGHT };
    const { x, y } = this.mapCoords(domEvent, elem, targetWin);
    const button = this.buttonName(domEvent && domEvent.button);
    const out = { type, x, y, button };
    if (type === "wheel") {
      out.dy = Math.round(Number(domEvent && (domEvent.deltaY ?? domEvent.dy)) || 0);
    }
    return out;
  },

  buildKeyEvent(domEvent) {
    if (!domEvent) return null;
    const key = String(domEvent.key || "");
    if (!key || ["Shift", "Control", "Alt", "Meta"].includes(key)) return null;
    const ctrl = Boolean(domEvent.ctrlKey || domEvent.metaKey);
    const shift = Boolean(domEvent.shiftKey);
    const alt = Boolean(domEvent.altKey);
    if (key.length === 1 && !ctrl && !alt) {
      return { type: "text", text: key };
    }
    return { type: "key", key, ctrl, shift, alt };
  },

  // Нейтральные события экрана → события окна на хабе. Щелчок — это нажатие и отпускание (раньше уходило дважды).
  windowEvents(events) {
    const out = [];
    for (const e of events) {
      if (e.t === "down" || e.t === "up" || e.t === "move") {
        out.push({ type: e.t, x: e.x, y: e.y, button: e.button });
      } else if (e.t === "wheel") {
        out.push({ type: "wheel", x: e.x, y: e.y, button: "left", delta: e.dir > 0 ? -120 : 120 });
      } else if (e.t === "key" && e.down) {
        const ev = this.buildKeyEvent({ key: e.key, ctrlKey: e.ctrl, shiftKey: e.shift, altKey: e.alt });
        if (ev) out.push(ev);
      } else if (e.t === "text") {
        out.push({ type: "text", text: e.text });
      }
    }
    return out;
  },

  async sendInput(events, winId = "") {
    const id = String(winId || this.activeId || "").trim();
    if (!id) return null;
    const list = (Array.isArray(events) ? events : [events]).filter(Boolean);
    if (!list.length) return null;
    const res = await this.call("live_input", { id, events: list });
    this.unchangedCount = 0;
    this.pollInterval = this.FAST_POLL_MS;
    if (!this.paused && !this.isDocumentHidden()) {
      this.scheduleFramePoll(30);
    }
    return res;
  },

  // ---- переход «Работать с нейросетью» в «Чат ИИ» (/app/) ----
  buildAiChatPrompt(appId, title = "") {
    const cleanId = String(appId || "").trim();
    const info = this.getAppInfo(cleanId);
    const appTitle = String(title || (info && info.title) || cleanId);
    const bridge = info ? Boolean(info.bridge) : this.hasBridge(cleanId);
    const modeNote = bridge
      ? "нейросеть работает прямо в открытом окне"
      : "нейросеть работает с отдельной копией без окна";
    return `@apps Открыта программа «${appTitle}» (${cleanId}, ${modeNote}). Помоги выполнить в ней задачу: `;
  },

  workWithAi(appOrWinId) {
    const win =
      this.openWindows.find((w) => w.id === appOrWinId || w.app === appOrWinId) || this.getActiveWindow();
    const appId = win ? win.app : String(appOrWinId || this.targetAppId || "").trim();
    if (!appId) return null;
    const info = this.getAppInfo(appId);
    const title = (win && win.title) || (info && info.title) || appId;
    const prompt = this.buildAiChatPrompt(appId, title);
    const url = `/app/?new=1&addon=apps&app=${encodeURIComponent(appId)}&title=${encodeURIComponent(title)}`;

    this.lastAiChatApp = appId;
    this.lastAiChatPrompt = prompt;
    this.lastAiChatUrl = url;

    try {
      if (typeof localStorage !== "undefined") {
        localStorage.setItem("bf.live.pending", JSON.stringify({ app: appId, title, prompt, ts: Date.now() }));
      }
    } catch (_) {}

    if (this.opts && typeof this.opts.onOpenAiChat === "function") {
      this.opts.onOpenAiChat({ app: appId, title, prompt, url });
    }

    // Если мы уже внутри клиента «Чата ИИ» (/app/)
    if (typeof CL !== "undefined" && typeof CL.startLiveAppChat === "function") {
      CL.startLiveAppChat({ app: appId, title, prompt });
      return { app: appId, title, prompt, url };
    }

    // Если мы в основном интерфейсе хаба и есть вкладка «Чат ИИ» с iframe
    if (typeof UI !== "undefined" && typeof UI.showTab === "function" && typeof $ === "function" && $("aiChatFrame")) {
      UI.showTab("aichat");
      const frame = $("aiChatFrame");
      const msg = { type: "bf-live-ai", app: appId, title, prompt };
      if (!frame.getAttribute("src")) {
        frame.src = `/app/?embed=1&new=1&addon=apps&app=${encodeURIComponent(appId)}&title=${encodeURIComponent(title)}`;
      } else if (frame.contentWindow) {
        try {
          frame.contentWindow.postMessage(msg, typeof location !== "undefined" ? location.origin : "*");
        } catch (_) {}
      }
      return { app: appId, title, prompt, url };
    }

    if (typeof window !== "undefined" && window.location && typeof window.location.assign === "function") {
      window.location.assign(url);
    } else if (typeof location !== "undefined" && "href" in location) {
      location.href = url;
    }
    return { app: appId, title, prompt, url };
  },

  // ---- распознавание вызова инструмента коннектора apps в ленте «Чата ИИ» ----
  extractAppsTool(item) {
    if (!item || item.kind !== "tool") return "";
    let server = String(item.server || "").trim();
    let tool = String(item.tool || "").trim();
    const name = String(item.name || "").trim();

    if (server === "apps" && !tool && name && name !== "connector") {
      tool = name;
    }

    if ((!server || !tool) && (name === "connector" || server === "apps")) {
      const sum = String(item.summary || "").trim();
      const sumMatch = /^apps[.:/]([\w-]+)$/i.exec(sum);
      if (sumMatch) {
        server = "apps";
        tool = sumMatch[1];
      }
    }

    if ((!server || !tool) && item.args && typeof item.args === "object") {
      if (item.args.server === "apps" && item.args.tool) {
        server = "apps";
        tool = String(item.args.tool).trim();
      }
    }

    if ((!server || !tool) && item.input) {
      if (typeof item.input === "object") {
        if (item.input.server === "apps" && (item.input.tool || item.input.name)) {
          server = "apps";
          tool = String(item.input.tool || item.input.name).trim();
        }
      } else if (typeof item.input === "string") {
        const srvMatch = /(?:^|\n)server:\s*([\w-]+)\s*(?:\n|$)/i.exec(item.input);
        const tlMatch = /(?:^|\n)tool:\s*([\w-]+)\s*(?:\n|$)/i.exec(item.input);
        if (srvMatch && srvMatch[1].toLowerCase() === "apps" && tlMatch) {
          server = "apps";
          tool = tlMatch[1];
        } else if (item.input.trim().startsWith("{")) {
          try {
            const parsed = JSON.parse(item.input);
            const pSrv = parsed.server || (parsed.args && parsed.args.server);
            const pTool = parsed.tool || (parsed.args && parsed.args.tool);
            if (pSrv === "apps" && pTool) {
              server = "apps";
              tool = String(pTool).trim();
            }
          } catch (_) {}
        }
      }
    }

    if (!server && /^mcp__apps__([\w-]+)$/i.test(name)) {
      server = "apps";
      tool = /^mcp__apps__([\w-]+)$/i.exec(name)[1];
    } else if (!server && /^apps\.([\w-]+)$/i.test(name)) {
      server = "apps";
      tool = /^apps\.([\w-]+)$/i.exec(name)[1];
    }

    if (server.toLowerCase() !== "apps" || !tool) return "";
    const cleanTool = tool.toLowerCase();
    if (this.RESERVED_TOOLS.has(cleanTool)) return "";
    return tool;
  },

  handleToolItem(item) {
    const appId = this.extractAppsTool(item);
    if (!appId) return "";
    this.onAppsToolCall(appId);
    return appId;
  },

  onAppsToolCall(appId) {
    const clean = String(appId || "").trim();
    if (!clean) return false;
    this.targetAppId = clean;
    const openWin = this.openWindows.find((w) => w.app === clean);
    if (openWin) {
      this.activeId = openWin.id;
    }
    this.unchangedCount = 0;
    this.pollInterval = this.FAST_POLL_MS;

    if (typeof Panes !== "undefined") {
      Panes.liveApp = clean;
    }
    if (typeof CL !== "undefined" && typeof CL.togglePane === "function") {
      CL.togglePane(true, "live");
    } else if (this.root) {
      this.render();
      if (openWin && !this.paused && !this.isDocumentHidden()) {
        this.pollFrame();
      }
    }
    return true;
  },

  // ---- фильтрация и отрисовка ----
  filteredApps() {
    const q = String(this.search || "").trim().toLowerCase();
    if (!q) return this.apps;
    return this.apps.filter(
      (a) =>
        String(a.title || "").toLowerCase().includes(q) ||
        String(a.about || "").toLowerCase().includes(q) ||
        String(a.id || "").toLowerCase().includes(q)
    );
  },

  // Мастерская и веб-приложения — ниже списка программ: окно программы должно быть видно сразу.
  renderPlatformHtml() { return this.workshopHtml() + this.webappsHtml(); },

  renderBannerHtml() {
    return `<div data-budget-banner>${this.budgetHtml()}</div><section class="lv-banner" aria-label="О живых окнах программ">
      <div class="lv-banner-head">
        <div class="lv-banner-title">🖥 Программы и приложения — живые окна программ на ПК хаба</div>
      </div>
      <div class="lv-banner-points">
        <div class="lv-point"><b>Что это:</b> программы ArtCraft и приложения рабочего стола, которыми можно пользоваться прямо из браузера.</div>
        <div class="lv-point"><b>Где работает:</b> программа запущена на ПК хаба на скрытом рабочем столе: человеку за тем ПК её окно не видно и не мешает, а вы управляете ею здесь мышью и клавиатурой.</div>
        <div class="lv-point"><b>Как дать нейросеть:</b> нажмите «Работать с нейросетью» или напишите в «Чате ИИ» <b>@apps</b> — вы будете вживую видеть, что делает модель.</div>
      </div>
    </section>`;
  },

  renderBridgeBadgeHtml(app) {
    const bridge = this.hasBridge(app);
    if (bridge) {
      return `<span class="lv-badge bridge-yes" title="MCP-сервер подключается к открытому окну: все действия модели сразу видны на экране">🟢 нейросеть работает прямо в окне</span>`;
    }
    return `<span class="lv-badge bridge-no" title="У этой программы нет прямого моста к окну: ИИ работает с отдельной копией без окна">⚪ нейросеть работает с отдельной копией</span>`;
  },

  renderAppListHtml() {
    const list = this.filteredApps();
    const openAppIds = new Set(this.openWindows.map((w) => w.app));
    const cardsHtml = list.length
      ? list
          .map((a) => {
            const isOpen = openAppIds.has(a.id);
            const installed = Boolean(a.installed);
            const activeWin = this.getActiveWindow();
            const isSelected = (activeWin && activeWin.app === a.id) || this.targetAppId === a.id;
            const instBadge = installed
              ? `<span class="lv-badge ok">✓ Установлена</span>`
              : `<span class="lv-badge miss">✗ Не установлена</span>`;
            const bridgeNote = !this.hasBridge(a)
              ? `<div class="lv-app-id">Моста к окну нет: ИИ работает с отдельной копией без окна</div>`
              : "";
            const openBtn = installed
              ? `<button type="button" class="lv-btn sm primary" data-act="live-open" data-app="${lvEsc(a.id)}"${
                  this.openingApp === a.id ? " disabled" : ""
                }>${this.openingApp === a.id ? "⏳ Открытие…" : isOpen ? "🖥 Показать / открыть" : "🚀 Открыть окно"}</button>`
              : `<button type="button" class="lv-btn sm" disabled>Не установлена</button>`;
            const aiBtn = installed
              ? `<button type="button" class="lv-btn sm" data-act="live-ai" data-app="${lvEsc(a.id)}">🤖 Работать с нейросетью</button>`
              : "";
            return `<div class="lv-app-card${isSelected ? " on" : ""}" data-app-card="${lvEsc(a.id)}">
              <div class="lv-app-head">
                <span class="lv-app-title">${lvEsc(a.title)}</span>
                <span class="lv-app-id">${lvEsc(a.id)}</span>
              </div>
              <div class="lv-badges">
                ${instBadge}
                ${this.renderBridgeBadgeHtml(a)}
              </div>
              ${a.about ? `<p class="lv-app-about">${lvEsc(a.about)}</p>` : ""}
              ${bridgeNote}
              <div class="lv-app-foot">
                ${openBtn}
                ${aiBtn}
              </div>
            </div>`;
          })
          .join("")
      : `<div class="lv-empty">${
          this.apps.length ? "По вашему запросу программ не найдено." : "Список программ пуст."
        }</div>`;

    return `<div class="lv-side">
      <div class="lv-panel">
        <label class="lv-host-toggle" title="Обычно окно скрыто от человека за ПК хаба. Включите, если программа в скрытом режиме не открывается или не слушается"><input type="checkbox" data-live-onhost="1"${this.onHost ? " checked" : ""}> Открывать окна видимыми на ПК хаба</label>
        <div class="lv-search-row">
          <input type="search" class="lv-search" data-live-search="1" placeholder="Поиск программы…" value="${lvEsc(
            this.search
          )}" aria-label="Поиск программы">
          ${
            this.search
              ? `<button type="button" class="lv-btn sm" data-act="clear-search" title="Очистить поиск">✕</button>`
              : ""
          }
          <button type="button" class="lv-btn sm" data-act="live-refresh" title="Обновить список">↻</button>
        </div>
        <div class="lv-app-list">${cardsHtml}</div>
      </div>
    </div>`;
  },

  renderOpenTabsHtml() {
    if (!this.openWindows.length) return "";
    return `<div class="lv-open-bar">
      <div class="lv-open-tabs" role="tablist" aria-label="Открытые программы">
        ${this.openWindows
          .map((w) => {
            const on = w.id === this.activeId;
            return `<div class="lv-open-tab${on ? " on" : ""}" role="tab" aria-selected="${on}" data-act="live-tab" data-win="${lvEsc(
              w.id
            )}">
              <span>🖥 ${lvEsc(w.title || w.app)}</span>
              <span class="lv-open-size">${Number(w.w) || this.DEFAULT_WIDTH}×${Number(w.h) || this.DEFAULT_HEIGHT}</span>
              <button type="button" class="lv-open-close" data-act="live-close" data-win="${lvEsc(
                w.id
              )}" title="Закрыть окно" aria-label="Закрыть окно">✕</button>
            </div>`;
          })
          .join("")}
      </div>
    </div>`;
  },

  renderChatPickerHtml() {
    const options = this.openWindows
      .map(
        (w) =>
          `<option value="${lvEsc(w.id)}"${w.id === this.activeId ? " selected" : ""}>${lvEsc(
            w.title || w.app
          )} (${Number(w.w) || this.DEFAULT_WIDTH}×${Number(w.h) || this.DEFAULT_HEIGHT})</option>`
      )
      .join("");
    const installedApps = this.apps.filter((a) => a.installed);
    const openSelect = this.openWindows.length
      ? `<select class="lv-select" data-live-pick="1" aria-label="Выбор открытой программы">${options}</select>`
      : `<span class="lv-toolbar-meta">Открытых окон пока нет</span>`;
    const launchSelect = installedApps.length
      ? `<select class="lv-select" data-live-launch="1" aria-label="Открыть программу">
          <option value="">＋ Открыть программу…</option>
          ${installedApps
            .map((a) => `<option value="${lvEsc(a.id)}">${lvEsc(a.title)} (${lvEsc(a.id)})</option>`)
            .join("")}
        </select>`
      : "";
    return `<div class="lv-select-row">
      ${openSelect}
      ${launchSelect}
      <button type="button" class="lv-btn sm" data-act="live-refresh" title="Обновить">↻</button>
    </div>`;
  },

  renderTargetPromptHtml() {
    if (!this.targetAppId) return "";
    const alreadyOpen = this.openWindows.some((w) => w.app === this.targetAppId);
    if (alreadyOpen) return "";
    const app = this.getAppInfo(this.targetAppId);
    const title = app ? app.title : this.targetAppId;
    const bridge = app ? Boolean(app.bridge) : this.hasBridge(this.targetAppId);
    const bridgeNote = bridge
      ? "Эта программа поддерживает прямое подключение к окну (нейросеть работает прямо в окне)."
      : "У этой программы нет прямого моста к окну — нейросеть работает с отдельной копией без окна.";
    return `<div class="lv-prompt-card" data-live-prompt="${lvEsc(this.targetAppId)}">
      <div class="lv-prompt-title">🤖 Нейросеть обращается к программе «${lvEsc(title)}» (${lvEsc(
      this.targetAppId
    )})</div>
      <p class="lv-prompt-text">${lvEsc(
        bridgeNote
      )} Вы можете открыть живое окно программы на ПК хаба и наблюдать за работой модели без мыши.</p>
      <div class="lv-toolbar-actions">
        <button type="button" class="lv-btn primary" data-act="live-open" data-app="${lvEsc(this.targetAppId)}"${
      this.openingApp === this.targetAppId ? " disabled" : ""
    }>
          🖥 Открыть окно, чтобы видеть, что делает нейросеть
        </button>
      </div>
    </div>`;
  },

  renderActiveWindowHtml() {
    const win = this.getActiveWindow();
    if (!win) {
      const promptHtml = this.renderTargetPromptHtml();
      return `${promptHtml}<div class="lv-panel">
        <div class="lv-empty">
          Нет открытых окон программ. Выберите установленную программу ${
            this.isInChat() ? "выше" : "в списке слева"
          } и нажмите «Открыть окно», чтобы увидеть её живое окно прямо в браузере.
        </div>
      </div>`;
    }

    const app = this.getAppInfo(win.app) || { id: win.app, title: win.title || win.app, bridge: this.hasBridge(win.app) };
    const w = Number(win.w) || this.DEFAULT_WIDTH;
    const h = Number(win.h) || this.DEFAULT_HEIGHT;
    const offscreenOn = win.hidden === false;
    const imgHtml = win.png_b64
      ? `<img class="lv-screen-img" data-live-img="${lvEsc(win.id)}" data-w="${w}" data-h="${h}" src="data:image/png;base64,${
          win.png_b64
        }" alt="Окно программы ${lvEsc(win.title || win.app)}" draggable="false">`
      : `<div class="lv-placeholder">Ожидание снимка окна «${lvEsc(win.title || win.app)}» (${w}×${h})…</div>`;

    return `${this.renderTargetPromptHtml()}<div class="lv-panel" data-live-window="${lvEsc(win.id)}">
      <div class="lv-toolbar">
        <div class="lv-toolbar-info">
          <span class="lv-toolbar-title">🖥 ${lvEsc(win.title || win.app)}</span>
          <span class="lv-toolbar-meta">${w}×${h}</span>
          ${this.renderBridgeBadgeHtml(app)}
        </div>
        <div class="lv-toolbar-actions">
          <button type="button" class="lv-btn sm" data-act="live-full" data-win="${lvEsc(win.id)}" title="Окно программы на весь экран (Esc — выйти)">⛶ На весь экран</button>
          <button type="button" class="lv-btn sm" data-act="live-fit" data-win="${lvEsc(win.id)}">📐 Подогнать размер</button>
          <button type="button" class="lv-btn sm${offscreenOn ? " on" : ""}" data-act="live-offscreen" data-win="${lvEsc(win.id)}" aria-pressed="${offscreenOn}" title="Сейчас: ${offscreenOn ? "окно видно на экране ПК хаба и занимает его мышь и клавиатуру" : "окно скрыто — человеку за ПК хаба оно не мешает"}">👁 Показать на ПК хаба${offscreenOn ? " ✓" : ""}</button>
          <button type="button" class="lv-btn sm primary" data-act="live-ai" data-win="${lvEsc(
            win.id
          )}" data-app="${lvEsc(win.app)}">🤖 Работать с нейросетью</button>
          <button type="button" class="lv-btn sm danger" data-act="live-close" data-win="${lvEsc(win.id)}">✕ Закрыть</button>
        </div>
      </div>
      <div class="lv-viewport" tabindex="0" data-live-viewport="${lvEsc(win.id)}" aria-label="Живое окно ${lvEsc(
      win.title || win.app
    )}">
        ${imgHtml}
      </div>
      <div class="lv-kbd-bar">
        <input type="text" class="lv-kbd-input" data-live-text="1" placeholder="Ввести текст в окно программы…" aria-label="Текст для отправки в окно">
        <button type="button" class="lv-btn sm" data-act="live-send-text">Отправить текст</button>
        <div class="lv-kbd-keys">
          <button type="button" class="lv-btn sm" data-act="live-key" data-key="Enter">Enter</button>
          <button type="button" class="lv-btn sm" data-act="live-key" data-key="Tab">Tab</button>
          <button type="button" class="lv-btn sm" data-act="live-key" data-key="Escape">Esc</button>
          <button type="button" class="lv-btn sm" data-act="live-key" data-key="Backspace">⌫</button>
        </div>
      </div>
    </div>`;
  },

  render() {
    const box = this.root;
    if (!box) return;
    const inChat = this.isInChat();
    const wrapCls = `lv-wrap${inChat ? " lv-in-chat" : ""}`;

    if (!this.isSuperAdmin()) {
      box.innerHTML = `<div class="${wrapCls}">
        ${this.renderBannerHtml()}
        <div class="lv-panel">
          <div class="lv-alert warn">Управление живыми окнами программ на ПК хаба доступно только супер-администратору.</div>
        </div>
      </div>`;
      return;
    }

    const errHtml =
      (this.loadError ? `<div class="lv-alert err">${lvEsc(this.loadError)}</div>` : "") +
      (this.actionError ? `<div class="lv-alert err">${lvEsc(this.actionError)}</div>` : "");

    if (inChat) {
      box.innerHTML = `<div class="${wrapCls}">
        ${this.renderBannerHtml()}
        ${errHtml}
        <div class="lv-main">
          ${this.renderChatPickerHtml()}
          ${this.renderOpenTabsHtml()}
          ${this.renderActiveWindowHtml()}
        </div>
      </div>`;
      return;
    }

    box.innerHTML = `<div class="${wrapCls}">
      ${this.renderBannerHtml()}
      ${errHtml}
      <div class="lv-layout">
        ${this.renderAppListHtml()}
        <div class="lv-main">
          ${this.renderOpenTabsHtml()}
          ${this.renderActiveWindowHtml()}
        </div>
      </div>
      ${this.renderPlatformHtml()}
    </div>`;
  },

  // ---- обработчики событий контейнера ----
  bindContainer(container) {
    container.onclick = (e) => {
      const btn = e.target && e.target.closest ? e.target.closest("[data-act]") : null;
      if (!btn) return;
      const act = btn.dataset.act;
      if (act === "workshop-create") {
        this.workshopAction("workshop_create");
      } else if (act === "workshop-launch") {
        this.workshopAction("workshop_launch", btn.dataset.program);
      } else if (act === "webapp-open") {
        this.webAction("webapp_start", btn.dataset.app);
      } else if (act === "webapp-stop") {
        this.webAction("webapp_stop", btn.dataset.app);
      } else if (act === "webapp-install") {
        this.webAction("webapp_install", btn.dataset.app);
      } else if (act === "webapp-tab-close") {
        this.activeWeb = "";
        this.render();
      } else if (act === "budget-mode") {
        this.setBudgetMode(btn.dataset.mode);
      } else if (act === "live-refresh") {
        this.loadList();
      } else if (act === "clear-search") {
        this.search = "";
        this.render();
      } else if (act === "live-open") {
        const appId = btn.dataset.app || "";
        const existing = this.openWindows.find((w) => w.app === appId);
        if (existing) {
          this.selectWindow(existing.id);
        } else {
          this.openWindow(appId);
        }
      } else if (act === "live-tab") {
        this.selectWindow(btn.dataset.win || "");
      } else if (act === "live-close") {
        if (e.stopPropagation) e.stopPropagation();
        this.closeWindow(btn.dataset.win || this.activeId);
      } else if (act === "live-full") {
        const vp = typeof container.querySelector === "function" ? container.querySelector(".lv-viewport") : null;
        if (vp && vp.requestFullscreen) vp.requestFullscreen().catch(() => {});
      } else if (act === "live-fit") {
        this.resizeWindow(btn.dataset.win || this.activeId);
      } else if (act === "live-offscreen") {
        this.toggleOffscreen(btn.dataset.win || this.activeId);
      } else if (act === "live-ai") {
        this.workWithAi(btn.dataset.win || btn.dataset.app || this.activeId);
      } else if (act === "live-send-text") {
        const inp = typeof container.querySelector === "function" ? container.querySelector("[data-live-text]") : null;
        if (inp && inp.value) {
          this.sendInput([{ type: "text", text: String(inp.value) }]);
          inp.value = "";
        }
      } else if (act === "live-key") {
        const key = btn.dataset.key || "";
        if (key) {
          this.sendInput([
            {
              type: "key",
              key,
              ctrl: btn.dataset.ctrl === "1",
              shift: btn.dataset.shift === "1",
              alt: btn.dataset.alt === "1",
            },
          ]);
        }
      }
    };

    container.oninput = (e) => {
      const t = e.target;
      if (!t || !t.dataset) return;
      if (t.dataset.liveSearch) {
        this.search = t.value || "";
        this.render();
        const searchEl =
          typeof container.querySelector === "function" ? container.querySelector("[data-live-search]") : null;
        if (searchEl && typeof searchEl.focus === "function") {
          searchEl.focus();
          if (typeof searchEl.setSelectionRange === "function") {
            const len = searchEl.value.length;
            try {
              searchEl.setSelectionRange(len, len);
            } catch (_) {}
          }
        }
      }
    };

    container.onchange = (e) => {
      const t = e.target;
      if (!t || !t.dataset) return;
      if (t.dataset.liveOnhost) {
        this.onHost = Boolean(t.checked);
      } else if (t.dataset.livePick) {
        this.selectWindow(t.value);
      } else if (t.dataset.liveLaunch && t.value) {
        const appId = t.value;
        t.value = "";
        this.openWindow(appId);
      }
    };

    if (typeof container.addEventListener === "function" && typeof ScreenInput !== "undefined") {
      // Мышь, касания и клавиатура прямо на изображении окна (web/screen.js).
      const win = () => this.getActiveWindow();
      if (this.screen) this.screen.unbind();
      this.screen = ScreenInput.create({
        surface: e => (e.target && e.target.closest ? e.target.closest(".lv-screen-img") : null),
        keyboard: e => !!(e.target && e.target.closest && !(e.target.dataset && e.target.dataset.liveText)
          && e.target.closest("[data-live-viewport]")),
        size: () => ({ w: (win() && win().w) || this.DEFAULT_WIDTH, h: (win() && win().h) || this.DEFAULT_HEIGHT }),
        batchDrag: () => !!(win() && win().input_mode === "direct"),
        // Прямой ввод двигает настоящий курсор ПК хаба — там не шлём движение без нажатой кнопки.
        hover: () => !!(win() && (win().input_mode === "background" || win().input_mode === "hidden")),
        emit: events => this.sendInput(this.windowEvents(events)),
      }).bind(container);
      container.addEventListener("keydown", (e) => {
        const t = e.target;
        if (!(t && t.dataset && t.dataset.liveText) || e.key !== "Enter") return;
        e.preventDefault();
        if (t.value) {
          this.sendInput([{ type: "text", text: String(t.value) }]);
          t.value = "";
        }
      });
    }
  },
};

const LiveUI = Live;
const LiveApps = Live;
if (typeof globalThis !== "undefined") {
  globalThis.Live = Live;
  globalThis.LiveUI = Live;
  globalThis.LiveApps = Live;
}

// ---- Подключение вкладки хаба «🖥 Программы и приложения» без правки web/app.js ----
(() => {
  if (typeof Shell !== "undefined" && Shell.TITLES) {
    Shell.TITLES.live = ["Программы и приложения", "живые окна программ на ПК хаба · работа с нейросетью"];
  }
  if (typeof UI !== "undefined" && typeof UI.showTab === "function") {
    const origShowTab = UI.showTab.bind(UI);
    UI.showTab = function (name, silent) {
      if (this.tab === "live" && name !== "live") Live.leave();
      const res = origShowTab(name, silent);
      if (typeof Shell !== "undefined" && Shell.TITLES && !Shell.TITLES.live) {
        Shell.TITLES.live = ["Программы и приложения", "живые окна программ на ПК хаба · работа с нейросетью"];
      }
      if (name === "live") {
        if (typeof $ === "function") {
          const pt = $("pageTitle"),
            ps = $("pageSub");
          if (pt && pt.textContent === "live") {
            pt.textContent = "Программы и приложения";
            if (ps) ps.textContent = "живые окна программ на ПК хаба · работа с нейросетью";
          }
        }
        Live.open();
      }
      return res;
    };
  }
})();

// Подключение машин через разрешённый общий модуль без дублирования index.html.
if (typeof document !== "undefined" && document.head && document.createElement) {
  const vmStyle = document.createElement("link");
  vmStyle.rel = "stylesheet"; vmStyle.href = "/vm.css?v=2";
  document.head.appendChild(vmStyle);
  const vmScript = document.createElement("script");
  vmScript.src = "/vm.js?v=3";
  document.head.appendChild(vmScript);
  for (const href of ["/maps/vendor/maplibre-gl.css", "/maps.css?v=3"]) {
    const style = document.createElement("link");style.rel = "stylesheet";style.href = href;
    document.head.appendChild(style);
  }
  const mapsScript = document.createElement("script");mapsScript.src = "/maps.js?v=5";
  document.head.appendChild(mapsScript);
  const radioStyle = document.createElement("link");radioStyle.rel = "stylesheet";radioStyle.href = "/radio.css?v=1";
  document.head.appendChild(radioStyle);
  const radioScript = document.createElement("script");radioScript.src = "/radio.js?v=1";
  document.head.appendChild(radioScript);
  const codeStyle = document.createElement("link");codeStyle.rel = "stylesheet";codeStyle.href = "/code.css?v=1";
  document.head.appendChild(codeStyle);
  const codeScript = document.createElement("script");codeScript.src = "/code.js?v=1";
  document.head.appendChild(codeScript);
  const netStyle = document.createElement("link");netStyle.rel = "stylesheet";netStyle.href = "/net.css?v=1";
  document.head.appendChild(netStyle);
  const netScript = document.createElement("script");netScript.src = "/net.js?v=2";
  document.head.appendChild(netScript);
  const graphicsStyle = document.createElement("link");graphicsStyle.rel = "stylesheet";graphicsStyle.href = "/graphics.css?v=1";
  document.head.appendChild(graphicsStyle);
  const graphicsScript = document.createElement("script");graphicsScript.src = "/graphics.js?v=1";
  document.head.appendChild(graphicsScript);
}
