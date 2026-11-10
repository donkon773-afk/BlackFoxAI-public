/* BlackFox AI Workstation — мобильный слой.

   Никакой отдельной мобильной версии: это тот же интерфейс и те же объекты
   (UI / Chat / Threads / Telemetry / …), перестроенные под телефон. Контролы
   композера физически переезжают в шторку, а не дублируются, поэтому любая
   функция десктопа доступна и с телефона — и остаётся одна точка правды.   */
"use strict";

const Mobile = {
  mq: null,
  wakeLock: null,
  busyWas: false,
  recog: null,
  installEvent: null,

  on() { return !!(this.mq && this.mq.matches); },

  // -------------------------------------------------------------------------
  init() {
    // тот же порог, что в mobile.css: узкий экран ИЛИ телефон в альбомной ориентации
    this.mq = window.matchMedia("(max-width: 760px), (max-width: 950px) and (max-height: 500px) and (orientation: landscape), (min-width: 761px) and (max-width: 1100px) and (any-pointer: coarse)");
    this.tabletTouch = window.matchMedia("(min-width: 761px) and (max-width: 1440px) and (any-pointer: coarse)");
    this.buildChrome();
    this.hookApp();
    this.gestures();
    this.keyboard();
    this.mq.addEventListener("change", () => this.apply());
    document.addEventListener("visibilitychange", () => { if (!document.hidden) this.wakeIfBusy(); });
    window.addEventListener("beforeinstallprompt", (e) => { e.preventDefault(); this.installEvent = e; });
    this.apply();
  },

  NAV: [
    { tab: "chat", icon: "💬", label: "Чат" },
    { tab: "telemetry", icon: "📊", label: "Узлы" },
    { tab: "prompts", icon: "🧠", label: "Роли" },
    { tab: "models", icon: "🧮", label: "Модели" },
  ],
  TAB_TITLE: { tasks: "Задачи", config: "Настройки хаба", chat: "Чат", telemetry: "Телеметрия", prompts: "Промпт-роли", models: "Модели",
               users: "Пользователи", atlases: "Атласы", help: "Справка", settings: "Настройки", admin: "Админ", lab: "test-lab", neurolab: "Лаборатория", terminal: "Терминал",
               sky: "Sky", cog: "Сеть", agents: "Агенты", logs: "Логи" },
  MODE: { single: "🎯 Один узел", all: "⚡ Все узлы", pipeline: "🔄 Конвейер", hybrid: "🧩 Гибрид", council: "🤝 Консилиум", aml: "🧪 AML-консилиум", aml_ab: "⚖ A/B: проза ↔ AML" },

  // ---- разметка, которой нет в десктопной версии ---------------------------
  buildChrome() {
    const app = $("app");

    const scrim = document.createElement("div");
    scrim.className = "drawer-scrim";
    scrim.addEventListener("click", () => this.closeDrawer());
    app.appendChild(scrim);
    this.settingsPickers = [...document.querySelectorAll(".settings-nav")].map(nav => this.picker(nav, "Раздел настроек", node => node.click()));
    this.helpPicker = this.picker($("helpNav"), "Оглавление справки", node => node.click());

    const title = document.createElement("div");
    title.className = "m-title"; title.id = "mTitle";
    const bar = document.querySelector(".topbar");
    bar.insertBefore(title, bar.querySelector(".topbar-right"));

    const nav = document.createElement("nav");
    nav.className = "mobile-nav"; nav.id = "mobileNav";
    nav.innerHTML = this.NAV.map(n =>
      `<button data-tab="${n.tab}" onclick="Mobile.go('${n.tab}')"><i>${n.icon}</i>${n.label}<span class="nav-dot"></span></button>`).join("") +
      `<button data-more onclick="Mobile.more()"><i>☰</i>Ещё</button>`;
    document.body.appendChild(nav);

    const sheet = document.createElement("div");
    sheet.className = "sheet-wrap"; sheet.id = "sheetWrap"; sheet.inert = true;
    sheet.innerHTML = `<div class="sheet" id="sheet" role="dialog" aria-labelledby="mobileSheetTitle">
      <div class="sheet-grip"></div><div class="sheet-head"><h4 id="mobileSheetTitle"></h4>
        <button type="button" class="btn sm ghost" data-sheet-close>Готово</button></div><div id="sheetBody"></div></div>`;
    sheet.querySelector("[data-sheet-close]").addEventListener("click", () => this.closeSheet());
    sheet.addEventListener("keydown", e => { if (e.key === "Escape") { e.preventDefault(); this.closeSheet(); } });
    sheet.addEventListener("click", (e) => { if (e.target === sheet) this.closeSheet(); });
    document.body.appendChild(sheet);

    // строка чипов композера + кнопка голосового ввода
    const composer = document.querySelector(".composer");
    const chips = document.createElement("div");
    chips.className = "m-chips"; chips.id = "mChips";
    composer.insertBefore(chips, composer.querySelector(".send-row"));
    if (this.speechSupported()) {
      const mic = document.createElement("button");
      mic.className = "btn btn-mic"; mic.id = "btnMic"; mic.title = "Голосовой ввод";
      mic.textContent = "🎤";
      mic.onclick = () => this.dictate();
      composer.querySelector(".send-row").insertBefore(mic, $("btnSend"));
    }

    // кнопка «назад» для двухколоночных вкладок живёт вне перерисовываемых блоков
    const pw = document.querySelector(".prompts-wrap");
    if (pw) {
      const b = document.createElement("button");
      b.className = "btn m-back"; b.innerHTML = "◀ К списку узлов";
      b.onclick = () => this.page("prompts", "list");
      pw.insertBefore(b, pw.firstChild);
    }
  },

  // ---- перехват базовых функций приложения --------------------------------
  hookApp() {
    const wrap = (obj, name, after) => {
      if (!obj || typeof obj[name] !== "function") return;
      const orig = obj[name];
      obj[name] = function (...a) { const r = orig.apply(this, a); try { after.apply(Mobile, [r, ...a]); } catch (e) { console.warn("Mobile hook " + name, e); } return r; };
    };

    wrap(Boot, "start", () => setTimeout(() => this.apply(), 0));
    wrap(UI, "showTab", (r, name) => { this.syncNav(name); this.closeDrawer(); this.closeSheet(); this.resetPage(name); });
    wrap(UI, "applyAdmin", () => { this.syncNav(UI.tab); this.syncPickers(); });
    wrap(Settings, "show", () => this.syncPickers());
    wrap(Help, "render", () => this.syncPickers());
    wrap(Chat, "refreshModeUi", () => this.syncChips());
    wrap(Chat, "applyThreadToComposer", () => this.syncChips());
    wrap(Chat, "renderMessages", (r, t, active) => this.onRender(active));
    wrap(Chat, "submit", () => { this.askNotify(); this.buzz(12); this.closeSheet(); });
    wrap(Threads, "select", () => this.closeDrawer());
    wrap(Threads, "create", () => this.closeDrawer());
    // Редактор ролей: на телефоне это две страницы, а не две колонки.
    if (typeof Prompts !== "undefined") wrap(Prompts, "select", () => this.page("prompts", "detail"));
  },

  // ---- включение/выключение мобильного режима ------------------------------
  apply() {
    const on = this.on();
    document.body.classList.toggle("is-mobile", on);
    const ti = $("taskInput");
    if (ti) {
      // подсказку задаёт Chat.applyThreadKind (в комнате она другая) — на десктопе не трогаем
      if (on) { if (!this._hint) this._hint = ti.placeholder; ti.placeholder = "Опишите задачу…"; }
      else if (this._hint) { ti.placeholder = this._hint; this._hint = ""; }
    }
    if (on) {
      $("app").classList.add("sidebar-collapsed");
      this.syncNav(UI.tab); this.syncChips(); this.resetPage(UI.tab); this.syncPickers();
    } else {
      this.closeSheet();
      $("app").classList.remove("sidebar-collapsed");
      document.querySelectorAll(".view").forEach(v => v.removeAttribute("data-page"));
    }
  },

  /** Контролы композера существуют в одном экземпляре и переезжают в шторку. */
  composerParts() {
    return [document.querySelector(".ctl-row"), $("panel-plan"), $("panel-council"), $("panel-lab")].filter(Boolean);
  },
  toSheet() {
    const host = $("sheetComposer"); if (!host) return;
    this.composerParts().forEach(p => host.appendChild(p));
  },
  toComposer() {
    const composer = document.querySelector(".composer");
    const anchor = $("mChips") || composer.querySelector(".send-row");
    this.composerParts().forEach(p => { if (p.parentElement !== composer) composer.insertBefore(p, anchor); });
  },

  // ---- нижняя навигация ----------------------------------------------------
  go(tab) { UI.showTab(tab); this.buzz(8); },
  syncNav(tab) {
    const nav = $("mobileNav"); if (!nav) return;
    const primary = this.NAV.map(n => n.tab);
    nav.querySelectorAll("button").forEach(b => {
      const t = b.dataset.tab;
      const active = t ? t === tab : !primary.includes(tab);
      b.classList.toggle("active", active);
      if (active) b.setAttribute("aria-current", "page"); else b.removeAttribute("aria-current");
    });
    const mt = $("mTitle");
    if (mt) {
      mt.textContent = this.TAB_TITLE[tab] || "";
      mt.title = mt.textContent;
    }
  },

  picker(nav, label, activate) {
    const holder = document.createElement("label");
    holder.className = "mobile-section-picker";
    holder.textContent = label;
    const select = document.createElement("select");
    holder.append(select);
    nav.before(holder);
    const picker = {nav, select, rows: []};
    select.addEventListener("change", () => {
      const row = picker.rows[Number(select.value) - 1];
      if (row) activate(row);
      if (nav.id === "helpNav") select.value = "";
    });
    return picker;
  },

  syncPickers() {
    if (!this.on()) return;
    for (const picker of [...this.settingsPickers, this.helpPicker]) {
      const {nav, select} = picker;
      const rows = [...nav.querySelectorAll("button, a")].filter(node => node.style.display !== "none");
      const titles = rows.map(node => node.textContent.trim());
      const sig = JSON.stringify(titles);
      picker.rows = rows;
      if (picker.sig !== sig) {
        picker.sig = sig;
        select.replaceChildren(new Option("Выбрать раздел", ""), ...titles.map((title, i) => new Option(title, i + 1)));
      }
      if (nav.id !== "helpNav") {
        const current = rows.findIndex(node => node.classList.contains("active"));
        select.value = current >= 0 ? String(current + 1) : "";
      }
    }
  },

  more() {
    const primary = new Set(this.NAV.map(n => n.tab));
    const sections = [...document.querySelectorAll(".rail .rail-sec")].map(heading => {
      const buttons = [];
      for (let item = heading.nextElementSibling; item && !item.matches(".rail-sec"); item = item.nextElementSibling) {
        if (!item.matches("button.tab[data-tab]") || item.style.display === "none" || primary.has(item.dataset.tab)) continue;
        const tab = item.dataset.tab;
        if (tab === "neurolab" && !NeuroLab.available()) continue;
        buttons.push(`<button type="button" class="${UI.tab === tab ? "active" : ""}" data-mobile-tab="${esc(tab)}">
          ${item.querySelector("svg").outerHTML}<span>${esc(item.querySelector(".tl").textContent)}</span></button>`);
      }
      return buttons.length ? `<h5>${esc(heading.textContent)}</h5><div class="sheet-list">${buttons.join("")}</div>` : "";
    }).join("");
    const extra = [
      { act: "theme", icon: document.documentElement.dataset.theme === "dark" ? "☀️" : "🌙", label: "Сменить тему" },
      { act: "zoom-", icon: "➖", label: "Уменьшить интерфейс", sub: `сейчас ${Math.round(UI.zoomLevel() * 100)}%` },
      { act: "zoom+", icon: "➕", label: "Увеличить интерфейс", sub: "100% — пункт ниже" },
      { act: "zoom0", icon: "↺", label: "Масштаб 100%" },
      { act: "tunnel", icon: "🌐", label: "Скопировать адрес хаба", sub: `${State.tunnel}:${State.port}` },
    ];
    if (this.installEvent) extra.unshift({ act: "install", icon: "📲", label: "Установить приложение", sub: "ярлык на домашний экран" });
    if (State.you && State.you.auth_enabled) extra.push({ act: "logout", icon: "⎋", label: "Выйти" });

    this.sheet("Разделы хаба", `${sections}<h5>Устройство</h5><div class="sheet-list">
      ${extra.map(i => `<button onclick="Mobile.act('${i.act}')"><i>${i.icon}</i><span>${i.label}${i.sub ? `<span class="sub">${esc(i.sub)}</span>` : ""}</span></button>`).join("")}
    </div>`);
    $("sheetBody").querySelectorAll("[data-mobile-tab]").forEach(button =>
      button.addEventListener("click", () => this.go(button.dataset.mobileTab)));
  },

  act(what) {
    this.closeSheet();
    if (what === "theme") UI.toggleTheme();
    else if (what === "zoom-") UI.zoomStep(-1);
    else if (what === "zoom+") UI.zoomStep(1);
    else if (what === "zoom0") UI.setZoom(1);
    else if (what === "tunnel") UI.copyTunnel();
    else if (what === "logout") Auth.logout();
    else if (what === "install" && this.installEvent) { this.installEvent.prompt(); this.installEvent = null; }
  },

  // ---- чипы композера ------------------------------------------------------
  syncChips() {
    const box = $("mChips"); if (!box || !this.on()) return;
    const nodeSel = $("targetNode"), skillSel = $("skillSelect");
    const nodeTxt = nodeSel && nodeSel.selectedIndex >= 0 ? nodeSel.options[nodeSel.selectedIndex].text : "";
    const skillTxt = skillSel && skillSel.selectedIndex >= 0 ? skillSel.options[skillSel.selectedIndex].text : "";
    const single = Chat.mode === "single" || Chat.mode === "pipeline";
    const chips = [`<button class="m-chip on" onclick="Mobile.sheetComposer()">${esc(this.MODE[Chat.mode] || Chat.mode)}</button>`];
    if (single && nodeTxt) chips.push(`<button class="m-chip" onclick="Mobile.sheetComposer()">🖥 ${esc(nodeTxt)}</button>`);
    if (Chat.mode === "hybrid") chips.push(`<button class="m-chip" onclick="Mobile.sheetComposer('plan')">🧩 План</button>`);
    if (Chat.mode === "council") chips.push(`<button class="m-chip" onclick="Mobile.sheetComposer('council')">🤝 Участники</button>`);
    if (Lab.isLabMode(Chat.mode)) chips.push(`<button class="m-chip" onclick="Mobile.sheetComposer('lab')">🧪 Настройки AML</button>`);
    if (skillTxt) chips.push(`<button class="m-chip" onclick="Mobile.sheetComposer()">${esc(skillTxt)}</button>`);
    if ($("noRoles") && $("noRoles").checked) chips.push(`<button class="m-chip on" onclick="Mobile.sheetComposer()">🚫 без ролей</button>`);
    if ($("noHistory") && $("noHistory").checked) chips.push(`<button class="m-chip on" onclick="Mobile.sheetComposer()">🙈 не читать чат</button>`);
    if ($("toolsOn") && $("toolsOn").checked && State.isAdmin) chips.push(`<button class="m-chip on" onclick="Mobile.sheetComposer()">🖥 Агент ПК</button>`);
    chips.push(`<button class="m-chip" onclick="Mobile.sheetComposer()">🎛 Параметры</button>`);
    const html = chips.join("");
    if (box.innerHTML !== html) box.innerHTML = html;
  },

  /** Шторка с настоящими контролами композера (они сюда переезжают целиком). */
  sheetComposer(panel) {
    this.sheet("Как выполнять запрос", `<div id="sheetComposer"></div>`);
    this.toSheet();
    if (panel && Chat.panel !== panel) Chat.togglePanel(panel, true);
    const host = $("sheetComposer");
    host.addEventListener("change", () => this.syncChips());
    host.addEventListener("click", () => setTimeout(() => this.syncChips(), 0));
  },

  // ---- шторка --------------------------------------------------------------
  sheet(title, html) {
    this.toComposer();                       // не дать уничтожить контролы при перерисовке
    const wrap = $("sheetWrap");
    if (!wrap.classList.contains("open")) this.sheetTrigger = document.activeElement;
    $("mobileSheetTitle").textContent = title;
    $("sheetBody").innerHTML = html;
    wrap.inert = false;
    wrap.classList.add("open");
    $("sheet").scrollTop = 0;
    wrap.querySelector("[data-sheet-close]").focus({preventScroll: true});
  },
  closeSheet() {
    const w = $("sheetWrap"); if (!w || !w.classList.contains("open")) return;
    this.toComposer();
    w.classList.remove("open");
    this.sheetTrigger?.focus({preventScroll: true});
    w.inert = true;
    $("sheetBody").innerHTML = "";
    this.sheetTrigger = null;
    this.syncChips();
  },
  closeDrawer() { if (this.on()) $("app").classList.add("sidebar-collapsed"); },
  openDrawer() { $("app").classList.remove("sidebar-collapsed"); },

  // ---- страницы «список → карточка» ---------------------------------------
  page(tab, which) {
    if (!this.on()) return;
    const v = $("view-" + tab); if (v) v.dataset.page = which;
  },
  resetPage(tab) {
    document.querySelectorAll(".view").forEach(v => v.removeAttribute("data-page"));
    if (this.on() && tab === "prompts") $("view-prompts").dataset.page = "list";
  },

  // ---- жесты ---------------------------------------------------------------
  gestures() {
    let x0 = 0, y0 = 0, y1 = 0, edge = false, pulling = null;

    document.addEventListener("touchstart", (e) => {
      if (!this.on() || e.touches.length !== 1) return;
      const t = e.touches[0];
      x0 = t.clientX; y0 = t.clientY; y1 = y0;
      edge = x0 < 22 && $("app").classList.contains("sidebar-collapsed") && UI.tab === "chat";
      const sc = e.target.closest(".scroll, .messages");
      pulling = (sc && sc.scrollTop <= 0) ? sc : null;
    }, { passive: true });

    document.addEventListener("touchmove", (e) => {
      if (!this.on() || e.touches.length !== 1) return;
      const t = e.touches[0], dx = t.clientX - x0, dy = t.clientY - y0;
      if (edge && dx > 55 && Math.abs(dy) < 45) { this.openDrawer(); edge = false; return; }
      if (pulling && dy > 0 && Math.abs(dx) < 40) {
        y1 = t.clientY;
        const hint = this.pullHint(pulling);
        hint.classList.toggle("on", dy > 30);
        hint.textContent = dy > 78 ? "Отпустите — обновлю" : "Потяните вниз, чтобы обновить";
      }
    }, { passive: true });

    document.addEventListener("touchend", () => {
      if (!this.on()) return;
      if (pulling) {
        this.pullHint(pulling).classList.remove("on");
        if (y1 - y0 > 78) this.refresh();
      }
      pulling = null; edge = false;
    }, { passive: true });
  },

  pullHint(sc) {
    let h = sc.querySelector(":scope > .pull-hint");
    if (!h) { h = document.createElement("div"); h.className = "pull-hint"; sc.insertBefore(h, sc.firstChild); }
    return h;
  },

  refresh() {
    this.buzz(10);
    const hooks = { telemetry: () => Telemetry.refresh(true), users: () => Users.refresh(),
                    models: () => Models.open(), admin: () => Admin.open(), chat: () => Chat.loadThread() };
    try { Poll.tick(); } catch (e) {}
    try { if (hooks[UI.tab]) hooks[UI.tab](); } catch (e) {}
    UI.toast("Обновлено", "ok", 1200);
  },

  // ---- клавиатура телефона -------------------------------------------------
  keyboard() {
    const vv = window.visualViewport; if (!vv) return;
    const onResize = () => {
      const inset = Math.max(0, window.innerHeight - vv.height - vv.offsetTop);
      const editing = document.activeElement?.matches("textarea, input:not([type=checkbox]):not([type=radio]), [contenteditable=true]");
      const open = (this.on() || this.tabletTouch.matches) && editing && Math.abs(vv.scale - 1) < 0.05 && inset > 120;
      document.body.classList.toggle("kbd-open", !!open);
      document.body.style.setProperty("--mobile-visible-height", open ? Math.round(vv.height) + "px" : "");
      document.body.style.setProperty("--mobile-keyboard-inset", open ? Math.round(inset) + "px" : "");
    };
    this.mq.addEventListener("change", onResize);
    this.tabletTouch.addEventListener("change", onResize);
    document.addEventListener("focusin", onResize);
    document.addEventListener("focusout", () => setTimeout(onResize, 0));
    vv.addEventListener("resize", onResize);
    vv.addEventListener("scroll", onResize);
  },

  // ---- работа кластера в фоне ---------------------------------------------
  onRender(active) {
    const busy = !!(active && active.length);
    const nav = $("mobileNav");
    if (nav) { const b = nav.querySelector('[data-tab="chat"]'); if (b) b.classList.toggle("busy", busy); }
    if (!this.on()) { this.busyWas = busy; return; }
    if (busy && !this.busyWas) this.wake(true);
    if (!busy && this.busyWas) { this.wake(false); this.notifyDone(); }
    this.busyWas = busy;
  },

  /** Экран не должен гаснуть, пока узлы считают: иначе вкладка засыпает. */
  async wake(want) {
    try {
      if (want && !this.wakeLock && navigator.wakeLock && !document.hidden) {
        this.wakeLock = await navigator.wakeLock.request("screen");
        this.wakeLock.addEventListener("release", () => { this.wakeLock = null; });
      } else if (!want && this.wakeLock) { await this.wakeLock.release(); this.wakeLock = null; }
    } catch (e) { /* политика браузера или экономия батареи — не критично */ }
  },
  wakeIfBusy() { if (this.busyWas) this.wake(true); },

  askNotify() {
    if (!this.on() || !("Notification" in window) || Notification.permission !== "default") return;
    try { Notification.requestPermission(); } catch (e) {}
  },
  notifyDone() {
    this.buzz([20, 60, 20]);
    if (!document.hidden || !("Notification" in window) || Notification.permission !== "granted") return;
    const t = State.thread;
    const last = t && t.messages ? t.messages[t.messages.length - 1] : null;
    try {
      new Notification("BlackFox: ответ готов", {
        body: (last && (last.content || "").slice(0, 140)) || (t ? t.title : ""),
        icon: "/icons/icon-192.png", tag: "bf-done",
      });
    } catch (e) {}
  },
  buzz(p) { try { if (this.on() && navigator.vibrate) navigator.vibrate(p); } catch (e) {} },

  // ---- голосовой ввод ------------------------------------------------------
  speechSupported() { return !!(window.SpeechRecognition || window.webkitSpeechRecognition); },
  dictate() {
    const SR = window.SpeechRecognition || window.webkitSpeechRecognition;
    const btn = $("btnMic"), input = $("taskInput");
    if (this.recog) { this.recog.stop(); return; }
    const r = new SR();
    r.lang = navigator.language && navigator.language.startsWith("en") ? "en-US" : "ru-RU";
    r.interimResults = true; r.continuous = true;
    const base = input.value ? input.value + " " : "";
    r.onstart = () => { this.recog = r; btn.classList.add("rec"); this.buzz(15); };
    r.onresult = (e) => {
      let text = "";
      for (let i = 0; i < e.results.length; i++) text += e.results[i][0].transcript;
      input.value = base + text;
      input.dispatchEvent(new Event("input"));
    };
    r.onerror = (e) => { UI.toast("Микрофон: " + (e.error === "not-allowed" ? "нет доступа" : esc(e.error)), "err"); };
    r.onend = () => { this.recog = null; btn.classList.remove("rec"); input.focus(); };
    try { r.start(); } catch (e) { UI.toast("Не удалось включить микрофон", "err"); }
  },
};

window.addEventListener("DOMContentLoaded", () => { try { Mobile.init(); } catch (e) { console.error("Mobile", e); } });
