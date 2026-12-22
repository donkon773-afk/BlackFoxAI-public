"use strict";
// ---------------------------------------------------------------------------
// Клиент /app (16.11.2026): чат на весь экран поверх движка Студии (/api/app).
// Модели кластера и облака на равных: выбор и переключение в любой момент, несколько сразу — ответят все.
// Усилие, режим, встроенный браузер, коннекторы, скиллы, плагины, артефакты. Права решает хаб (24_studio.r_app):
// у роли user — только разговор, узлы и облако с дневным лимитом; у админов — Студия целиком.
// Все тексты хаба и моделей — через esc()/md() (app.js), идентификаторы — через data-*.
// ---------------------------------------------------------------------------
const CL = {
  data: null, chat: null, rev: 0, items: new Map(), timer: 0, running: false, sending: false,
  files: [], uploading: 0, pick: [], orch: null, orchName: "", tab: "artifacts", paneOpen: false, browserAt: 0, artView: null, filter: "",
  lastRender: new Map(), pendingRender: new Map(), renderTimer: 0, _chatsSig: null, seenAppsTools: new Set(),
  GROUPS: [["cloud", "☁ Облако"], ["local", "🖥 Кластер"], ["cli", "⌨ По подписке (CLI)"], ["own", "🔧 Свои модели"]],
  ORCH_NAME: { solo: "Оркестратор", coop: "Кооперация" },
  DUTY: { lead: "ведущая", worker: "исполнитель", heavy: "тяжёлая", auditor: "аудитор" },
  renderOrchChip() {
    const box = $("clChips");
    if (!this.orch) { box.innerHTML = ""; return; }
    const o = this.orch, roles = this.pick.map(p => `${esc(this.DUTY[p.duty] || "модель")}: ${esc(p.name)}`).join(" · ");
    const flags = [o.mode === "coop" ? "до " + Number(o.parts) + " частей" : "передача сильнее", o.audit ? "аудит" : "", o.audit && o.revise ? "исправление" : ""].filter(Boolean).join(", ");
    box.innerHTML = `<span class="cl-chip on" title="${roles}">◆ ${esc(this.orchName || this.ORCH_NAME[o.mode])} — ${esc(flags)}</span><span class="cl-chip cl-chip-roles" title="${roles}">${roles}</span><button type="button" class="cl-chip" id="clOrchOff" title="Выключить оркестратор">✕</button>`;
    $("clOrchOff").onclick = () => { this.orch = null; this.orchName = ""; this.pick = this.pick.slice(0, 1).map(p => ({ ...p, role: "", duty: "" })); this.applyPick(); };
  },
  EFFORT: { "": "усилие по умолчанию", low: "низкое", medium: "среднее", high: "высокое", xhigh: "очень высокое", max: "максимум" },

  act(action, body) { return api("/api/app", { action, ...(body || {}) }); },
  store(k, v) { try { v === undefined ? localStorage.removeItem(k) : localStorage.setItem(k, v); } catch (e) {} },
  load(k) { try { return localStorage.getItem(k); } catch (e) { return null; } },
  toast(msg, kind) { UI.toast(esc(msg), kind || ""); },
  async try(fn) { try { return await fn(); } catch (e) { this.toast(e.message || String(e), "err"); } },

  // ---- запуск ----
  // ?embed=1 — открыт во вкладке «Чат ИИ» хаба: без ссылки на хаб, ссылки уводят всю страницу, а не кадр
  embed: typeof location !== "undefined" && new URLSearchParams(location.search).get("embed") === "1",
  async start() {
    Client.init(); Auth.load();
    if (this.embed) document.body.classList.add("cl-embed");
    const theme = (() => { try { return JSON.parse(this.load("bf.ui") || "{}").theme; } catch (e) { return ""; } })();
    if (theme) document.documentElement.dataset.theme = theme;
    // Вход хаба (security.js) после пароля зовёт опрос и профиль основного интерфейса: здесь их роль — перезапуск клиента
    Poll.tick = () => this.boot();
    if (typeof Users === "undefined") window.Users = {};        // профиль хаба живёт в views.js, сюда он не загружается
    window.Users.renderMe = () => {};
    this.bind();
    Work.init();
    ChatPick.init();
    Voice.init();
    const st = await Auth.refreshStatus().catch(() => null);
    if (st && (st.needs_setup || (st.enabled && !st.authenticated))) { Auth.show(); return; }
    await this.boot();
    // шаблон из вкладки «Оркестратор» хаба (postMessage родителя) или из адреса /app/?template=<id>
    window.addEventListener("message", e => {
      if (e.origin === location.origin && e.data && e.data.type === "bf-orch-apply" && typeof e.data.id === "string") this.try(() => Orch.apply(e.data.id));
      if (e.origin === location.origin && e.data && e.data.type === "bf-live-ai" && typeof e.data.app === "string") this.startLiveAppChat(e.data);
    });
    const sp = new URLSearchParams(location.search), tid = sp.get("template"), liveApp = sp.get("app");
    if (tid) { history.replaceState(null, "", location.pathname + (this.embed ? "?embed=1" : "")); this.try(() => Orch.apply(tid)); }
    else if (liveApp || sp.get("addon") === "apps") {
      const liveTitle = sp.get("title") || "";
      history.replaceState(null, "", location.pathname + (this.embed ? "?embed=1" : ""));
      this.startLiveAppChat({ app: liveApp || "", title: liveTitle });
    } else {
      const pend = (() => { try { return JSON.parse(this.load("bf.live.pending") || "null"); } catch (_) { return null; } })();
      if (pend && pend.app && Date.now() - (Number(pend.ts) || 0) < 30000) {
        this.store("bf.live.pending");
        this.startLiveAppChat(pend);
      }
    }
  },
  async boot() {
    try { this.data = await this.act("bootstrap"); }
    catch (e) { $("clLog").innerHTML = `<div class="cl-empty"><h2>Нет связи с хабом</h2><p>${esc(e.message)}</p><p><a href="/">Открыть хаб</a></p></div>`; return; }
    this.renderMe();
    if (typeof Agents !== "undefined") Agents.init();
    const saved = this.load("bf.app.pick");
    try { this.pick = JSON.parse(saved || "[]").filter(p => this.model(p.engine, p.model)); } catch (e) { this.pick = []; }
    if (!this.pick.length) { const first = this.models().find(m => m.ready && m.side === "cloud") || this.models().find(m => m.ready); if (first) this.pick = [this.seatOf(first)]; }
    this.renderModes();
    this.renderChats();
    const last = this.load("bf.app.chat");
    if (last && this.data.chats.some(c => c.id === last)) await this.open(last); else this.blank();
    this.warm();
  },
  bind() {
    Room.bind();
    $("clForm").onsubmit = e => { e.preventDefault(); this.send(); };
    const ta = $("clText");
    ta.addEventListener("keydown", e => { if (Work.key(e)) return; if (e.key === "Enter" && !e.shiftKey && !e.isComposing) { e.preventDefault(); this.send(); } });
    ta.addEventListener("input", () => { HubQueue.edited(); ta.style.height = "auto"; ta.style.height = Math.min(ta.scrollHeight, innerHeight * .4) + "px"; });
    $("clStop").onclick = () => this.try(() => HubQueue.active() ? HubQueue.stop() : this.act("stop", { chat_id: this.chat.id }));
    $("clNew").onclick = () => { this.newProject = ""; this.blank(); $("clRoot").classList.remove("side-open"); };
    $("clFind").oninput = e => {
      const q = e.target.value.trim(); this.filter = q.toLowerCase(); clearTimeout(this.findTimer);
      if (q.length < 2) { this.found = null; return this.renderChats(); }
      this.renderChats();
      this.findTimer = setTimeout(() => this.act("search", { query: q }).then(r => { if ($("clFind").value.trim() === q) { this.found = r.results; this.renderChats(); } }).catch(() => {}), 300);
    };
    $("clBurger").onclick = () => $("clRoot").classList.toggle("side-open");
    $("clModel").onclick = () => this.toggleMenu();
    $("clEffort").onchange = e => this.setEffort(e.target.value);
    this.parallel = new ParallelWork($("clParallel"), this.act.bind(this), this.toast.bind(this), () => this.ensureChat());
    $("clMode").onchange = e => {
      this.renderParallel();
      if (!this.chat) return;
      const id = this.chat.id, mode = e.target.value;
      this.try(async () => {
        try {
          const r = await this.act("chat_update", { id, mode });
          if (this.chat?.id === id) this.chat = r.chat;
        } finally {
          if (this.chat?.id === id) this.syncMode();
        }
      });
    };
    $("clTools").onclick = () => this.tools();
    if ($("clToolbox")) $("clToolbox").onclick = () => this.togglePane(this.paneOpen && (this.tab === "toolbox" || this.tab === "tools") ? false : true, "toolbox");
    $("clAttach").onclick = () => $("clFileInput").click();
    $("clFileInput").onchange = e => { this.upload([...e.target.files]); e.target.value = ""; };
    const main = document.querySelector(".cl-main");
    main.addEventListener("dragover", e => { if ([...(e.dataTransfer?.types || [])].includes("Files")) { e.preventDefault(); main.classList.add("cl-drop"); } });
    main.addEventListener("dragleave", e => { if (e.target === main || !main.contains(e.relatedTarget)) main.classList.remove("cl-drop"); });
    main.addEventListener("drop", e => { if (e.dataTransfer?.files?.length) { e.preventDefault(); main.classList.remove("cl-drop"); this.upload([...e.dataTransfer.files]); } });
    $("clText").addEventListener("paste", e => { const list = [...(e.clipboardData?.files || [])]; if (list.length) { e.preventDefault(); this.upload(list); } });
    $("clFiles").onclick = e => this.fileClick(e, false);
    $("clPinned").onclick = e => this.fileClick(e, true);
    $("clOrch").onclick = () => Orch.open();
    $("clKit").onclick = () => Kit.open();
    $("clMem").onclick = () => Memory.open();
    $("clPaneBtn").onclick = () => this.togglePane();
    $("clPaneClose").onclick = () => this.togglePane(false);
    $("clDrawerClose").onclick = () => { $("clDrawer").hidden = true; };
    $("clDrawer").onclick = e => { if (e.target.id === "clDrawer") $("clDrawer").hidden = true; };
    if (typeof Panes !== "undefined" && typeof Panes.ensureLiveTab === "function") Panes.ensureLiveTab();
    document.querySelectorAll(".cl-tabs [data-tab]").forEach(b => b.onclick = () => { this.tab = b.dataset.tab; this.renderPane(); });
    const side = $("clChats");
    side.addEventListener("dragstart", e => { const c = e.target.closest("[data-chat]"); if (c) e.dataTransfer.setData("text/bf-chat", c.dataset.chat); });
    side.addEventListener("dragover", e => { if (e.target.closest("[data-proj], .cl-sidehead")) e.preventDefault(); });
    side.addEventListener("drop", e => {
      const cid = e.dataTransfer.getData("text/bf-chat"); if (!cid) return;
      const p = e.target.closest("[data-proj]"); e.preventDefault();
      this.try(() => this.moveChat(cid, p ? p.dataset.proj : ""));
    });
    side.onclick = e => {
      if (ChatPick.click(e)) return;
      const q = s => e.target.closest(s);
      if (q("[data-pnew]")) return this.editProject("");
      const pe = q("[data-pedit]"); if (pe) { e.stopPropagation(); return this.editProject(pe.dataset.pedit); }
      const ni = q("[data-newin]"); if (ni) { e.stopPropagation(); this.newProject = ni.dataset.newin; this.blank(); $("clRoot").classList.remove("side-open"); return; }
      const tg = q("[data-toggle]"); if (tg) { const id = tg.dataset.toggle; this.openProjects.has(id) ? this.openProjects.delete(id) : this.openProjects.add(id); this.saveOpen(); return this.renderChats(); }
      const del = e.target.closest("[data-del]"); if (del) { e.stopPropagation(); return this.remove(del.dataset.del); }
      const row = e.target.closest("[data-chat]"); if (row) { this.open(row.dataset.chat); $("clRoot").classList.remove("side-open"); }
    };
    $("clLog").onclick = e => this.logClick(e);
    document.addEventListener("click", e => { if (!e.target.closest(".cl-pick")) this.toggleMenu(false); });
    document.addEventListener("keydown", e => { if (e.key === "Escape") { this.toggleMenu(false); $("clDrawer").hidden = true; } });
  },
  renderMe() {
    const d = this.data, role = { dev_admin: "DevAdmin", super_admin: "супер-админ", admin: "администратор", user: "пользователь" }[d.role] || d.role;
    $("clMe").innerHTML = `<span>${esc(Client.name)} · ${esc(role)}</span>${this.embed ? "" : '<a href="/" target="_top">Хаб</a>'}${d.restricted ? "" : '<a href="/#terminal" target="_top">Студия</a>'}<button class="cl-ico" id="clTheme" title="Тема" aria-label="Сменить тему">◐</button>`;
    $("clTheme").onclick = () => { const r = document.documentElement, next = r.dataset.theme === "light" ? "dark" : "light"; r.dataset.theme = next;
      try { const ui = JSON.parse(this.load("bf.ui") || "{}"); ui.theme = next; this.store("bf.ui", JSON.stringify(ui)); } catch (e) {} };
  },

  // ---- модели ----
  models() { return (this.data && this.data.models) || []; },
  model(engine, model) { return this.models().find(m => m.engine === engine && (m.model || "") === (model || "")); },
  sideOf(m) { return m.side === "cloud" ? "cloud" : m.side === "local" ? "local" : m.side === "cli" ? "cli" : "own"; },
  seatOf(m, effort) { return { engine: m.engine, model: m.model || "", name: m.name, effort: effort || "" }; },
  seats() {
    // Схема чата Студии: участники без связей отвечают все сразу, каждый своей веткой
    return this.pick.map((p, i) => ({ id: "s" + (i + 1), engine: p.engine, model: p.model || "", name: (p.name || "").slice(0, 80) || "Модель", effort: p.effort || "", role: p.role || "",
      ...(this.orch && p.duty ? { duty: p.duty } : {}), ...(p.kit ? { kit: p.kit } : {}), x: .2 + .6 * (i / Math.max(1, this.pick.length - 1)), y: .5 }));
  },
  pickLabel() {
    if (!this.pick.length) return "Выберите модель";
    return this.pick.length === 1 ? this.pick[0].name : `${this.pick[0].name} + ещё ${this.pick.length - 1}`;
  },
  toggleMenu(open) {
    const menu = $("clModelMenu"), on = open === undefined ? menu.hidden : open;
    menu.hidden = !on; $("clModel").setAttribute("aria-expanded", String(on));
    if (on) {
      this.renderMenu();
      // список мог устареть (вход в CLI, новые варианты Gemini, узел вернулся): перечитать и перерисовать открытое меню
      this.act("models").then(r => { if (r && r.models) { this.data.models = r.models; if (!menu.hidden) this.renderMenu(); } }).catch(() => {});
    }
  },
  renderMenu() {
    const menu = $("clModelMenu"), sel = new Set(this.pick.map(p => p.engine + "|" + (p.model || "")));
    const opt = (m, i) => {
      const key = m.engine + "|" + (m.model || ""), on = sel.has(key);
      const why = !m.ready ? (m.why || "не готова") : "";
      return `<button type="button" class="cl-opt${on ? " sel" : ""}" role="option" aria-selected="${on}" data-i="${i}" ${m.ready ? "" : 'aria-disabled="true"'} title="${esc(why || m.label || "")}">
        <span class="chk" data-add="${i}" title="Добавить к выбранным: ответят все">${on ? "✓" : ""}</span>
        <span>${esc(m.name)}<small>${esc(why || m.label || "")}</small></span><span class="tag">${m.efforts && m.efforts.length ? "усилие" : ""}</span></button>`;
    };
    const all = this.models();
    menu.innerHTML = this.GROUPS.map(([g, title]) => {
      const rows = all.map((m, i) => [m, i]).filter(([m]) => this.sideOf(m) === g);
      return rows.length ? `<div class="cl-group">${title}</div>` + rows.map(([m, i]) => opt(m, i)).join("") : "";
    }).join("") + `<div class="cl-menu-foot">Щелчок — переключиться на модель. Квадрат слева — добавить ещё одну: ответят все выбранные, их ответы можно сравнить.</div>`;
    if (!all.length) menu.innerHTML = '<div class="cl-menu-foot">Хаб не предложил ни одной модели: включите узлы кластера или облако Sky.</div>';
    menu.onclick = e => {
      const b = e.target.closest("[data-i]"); if (!b) return;
      const m = all[Number(b.dataset.i)]; if (!m || !m.ready) return;
      const add = e.target.closest("[data-add]"), key = m.engine + "|" + (m.model || "");
      const keep = this.pick.find(p => p.engine + "|" + (p.model || "") === key);
      if (this.orch) { this.orch = null; this.orchName = ""; this.toast("Режим оркестратора выключен: выбрана модель вручную", ""); this.pick = this.pick.map(p => ({ ...p, role: "", duty: "" })); }
      if (add) this.pick = keep ? (this.pick.length > 1 ? this.pick.filter(p => p !== keep) : this.pick) : [...this.pick, this.seatOf(m, this.defaultEffort(m))].slice(0, 6);
      else { this.pick = [keep || this.seatOf(m, this.defaultEffort(m))]; this.toggleMenu(false); }
      this.applyPick();
    };
  },
  defaultEffort(m) { const cur = this.pick[0] && this.pick[0].effort; return m.efforts && m.efforts.includes(cur) ? cur : ""; },
  async applyPick() {
    this.store("bf.app.pick", JSON.stringify(this.orch ? [] : this.pick));
    this.renderPick();
    this.warm();
    if (this.chat && !this.running) await this.try(async () => { this.chat = (await this.act("chat_update", { id: this.chat.id, participants: this.seats(), links: [], loops: [], branches: [], orch: this.orch })).chat; this.renderParallel(); });
  },
  renderPick() {
    Room.render(this.chat);
    $("clModelName").textContent = this.orch ? (this.orchName || this.ORCH_NAME[this.orch.mode]) : this.pickLabel();
    this.renderOrchChip();
    const m = this.pick[0] && this.model(this.pick[0].engine, this.pick[0].model), sel = $("clEffort");
    const levels = (m && m.efforts) || [];
    sel.hidden = !levels.length;
    sel.innerHTML = ["", ...levels].map(l => `<option value="${esc(l)}">${esc(this.EFFORT[l] || l)}</option>`).join("");
    sel.value = levels.includes(this.pick[0] && this.pick[0].effort) ? this.pick[0].effort : "";
    const hint = this.pick.length > 1 ? "Ответят все выбранные модели. " : "";
    const cloud = this.pick.some(p => p.engine.startsWith("sky:") || p.engine.startsWith("cli:") || (this.model(p.engine, p.model) || {}).side === "go");
    $("clHint").textContent = hint + (cloud ? "Запрос уйдёт в облако: секреты хаб вычищает перед отправкой." : this.pick.length ? "Запрос остаётся в вашей сети." : "");
    this.renderParallel();
    if (this.chat?.room) $("clHint").textContent = "Два круга на сообщение. Чтобы вмешаться, нажмите ■ и отправьте свою реплику. Изменение состава останавливает обмен.";
  },
  setEffort(level) {
    this.pick = this.pick.map(p => { const m = this.model(p.engine, p.model); return { ...p, effort: m && m.efforts && m.efforts.includes(level) ? level : "" }; });
    this.applyPick();
  },
  warm() { const p = this.pick.find(x => x.engine.startsWith("sky:")); if (p) this.act("warm", { engine: p.engine }).catch(() => {}); },
  renderModes() {
    const modes = this.data.modes || [], sel = $("clMode");
    sel.hidden = modes.length < 2;
    sel.innerHTML = modes.map(m => `<option value="${esc(m.id)}" title="${esc(m.hint)}">${esc(m.name)}</option>`).join("");
  },

  // ---- чаты ----
  // Боковая панель: «Проекты» (папка чатов с общими указаниями, у админов — и рабочая папка) и «Чаты» без проекта.
  // Поиск: от двух символов — по названиям и тексту реплик на сервере (act_search), иначе — по названиям на месте.
  openProjects: (() => { try { return new Set(JSON.parse(localStorage.getItem("bf.app.open") || "[]")); } catch (e) { return new Set(); } })(),
  newProject: "",
  renderChats() {
    const run = new Set(Object.keys((this.data && this.data.running) || {}));
    const decisions = new Set([...(this.data?.team_notifications || []), ...(this.data?.queue_notifications || []).map(j => j.chat)]);
    const chat = c => `<div class="cl-chat${this.chat && this.chat.id === c.id ? " on" : ""}" data-chat="${esc(c.id)}" role="button" tabindex="0" draggable="true">
      ${run.has(c.id) ? '<i class="run"></i>' : ""}<span class="t">${esc(c.title || "Новый чат")}${decisions.has(c.id) ? '<small class="cl-snip">Требуется решение</small>' : ""}</span><span class="del" data-del="${esc(c.id)}" title="Удалить чат" role="button" aria-label="Удалить чат">✕</span></div>`;
    if (this.found) {
      $("clChats").innerHTML = `<div class="cl-sidehead">Найдено: ${this.found.length}</div>` + (this.found.map(r => `<div class="cl-chat" data-chat="${esc(r.chat_id)}" role="button" tabindex="0">
        <span class="t">${esc(r.title || "Чат")}<small class="cl-snip">${esc(r.where === "title" ? "в названии" : r.snippet)}</small></span></div>`).join("") || '<div class="cl-muted" style="padding:8px">Ничего не найдено</div>');
      ChatPick.decorate();
      this._chatsSig = this.chatsSignature();
      return;
    }
    const all = ((this.data && this.data.chats) || []).filter(c => !this.filter || String(c.title || "").toLowerCase().includes(this.filter));
    const projects = (this.data && this.data.projects) || [];
    const inProject = new Set(projects.map(p => p.id));
    const tree = projects.map(p => {
      const chats = all.filter(c => c.project_id === p.id), open = this.openProjects.has(p.id) || (this.chat && this.chat.project_id === p.id);
      return `<div class="cl-proj${open ? " open" : ""}" data-proj="${esc(p.id)}"><div class="cl-proj-head" data-toggle="${esc(p.id)}" role="button" tabindex="0">
        <span class="cl-caret">${open ? "▾" : "▸"}</span><span class="t">📁 ${esc(p.name)}</span><small>${chats.length}</small>
        <span class="cl-proj-act" data-newin="${esc(p.id)}" title="Новый чат в проекте" role="button">＋</span><span class="cl-proj-act" data-pedit="${esc(p.id)}" title="Настроить проект" role="button">⚙</span></div>
        ${open ? `<div class="cl-proj-chats">${chats.map(chat).join("") || '<div class="cl-muted cl-indent">Чатов нет</div>'}</div>` : ""}</div>`;
    }).join("");
    const loose = all.filter(c => !c.project_id || !inProject.has(c.project_id));
    $("clChats").innerHTML = `<div class="cl-sidehead">Проекты <button type="button" class="cl-mini" data-pnew="1" title="Новый проект">＋</button></div>${tree || '<div class="cl-muted cl-indent">Проектов пока нет</div>'}
      <div class="cl-sidehead">Чаты</div>${loose.map(chat).join("") || '<div class="cl-muted cl-indent">Чатов пока нет</div>'}`;
    ChatPick.decorate();
    this._chatsSig = this.chatsSignature();
  },
  // Сигнатура данных, от которых зависит список чатов: по ней пропускаем пересборку сайдбара на опросе, когда ничего не менялось.
  chatsSignature() {
    const chats = (this.data && this.data.chats) || [];
    const projects = (this.data && this.data.projects) || [];
    const run = (this.data && this.data.running) || {};
    return JSON.stringify([
      chats.map(c => c.id + ":" + (c.title || "") + ":" + (c.project_id || "")),
      projects.map(p => p.id + ":" + (p.name || "")),
      Object.keys(run).sort(),
      this.chat ? this.chat.id : "",
      this.filter || "",
      this.found ? this.found.map(r => (r.chat_id || "") + ":" + (r.title || "") + ":" + (r.snippet || "") + ":" + (r.where || "")) : null,
      [...this.openProjects].sort(),
      // «Требуется решение»: метка решений (team_notifications + queue_notifications) — та же, что читает renderChats
      [...(this.data?.team_notifications || [])],
      (this.data?.queue_notifications || []).map(j => j.chat),
    ]);
  },
  renderChatsIfChanged() {
    if (this.chatsSignature() !== this._chatsSig) this.renderChats();
  },
  saveOpen() { this.store("bf.app.open", JSON.stringify([...this.openProjects])); },
  editProject(id) {
    const p = id ? (this.data.projects || []).find(x => x.id === id) : { name: "", instructions: "", description: "" };
    const sup = !this.data.restricted && (this.data.role === "super_admin" || this.data.role === "dev_admin");
    // Рабочая папка — исполнение на машине хаба: задаёт супер-админ, хаб попросит пароль ещё раз (project_* с path — stepup)
    const folder = !sup ? "" : p.path ? `<p class="small" style="margin-top:8px">Рабочая папка: <code>${esc(p.path)}</code> · ${p.isolation === "direct" ? "прямо в папке" : "у каждого чата своя ветка"}</p>`
      : `<label style="display:block;margin-top:8px">Рабочая папка на машине хаба (для работы с кодом)<input type="text" id="clPPath" maxlength="400" style="width:100%" placeholder="C:\\Projects\\my-app — можно оставить пустым"></label>
        <p class="small">Папка с репозиторием git: каждый чат проекта работает в своей ветке, правки видны во вкладке «Изменения». Хаб попросит пароль ещё раз.</p>`;
    UI.modal(id ? "Проект" : "Новый проект", `<label>Название<input type="text" id="clPName" maxlength="120" style="width:100%" value="${esc(p.name)}"></label>
      <label style="display:block;margin-top:8px">Указания для моделей во всех чатах проекта<textarea id="clPInstr" rows="6" maxlength="20000" style="width:100%">${esc(p.instructions || "")}</textarea></label>${folder}
      ${id ? '<p style="margin-top:10px"><button type="button" class="btn sm" id="clPDel">Удалить проект</button> <span class="small">чаты останутся, без проекта</span></p>' : ""}`, async () => {
      const name = $("clPName").value.trim(); if (!name) { this.toast("Введите название", "err"); return true; }
      const path = ($("clPPath") || {}).value, extra = path && path.trim() ? { path: path.trim() } : {};
      const r = id ? await this.act("project_update", { id, name, instructions: $("clPInstr").value, ...extra }) : await this.act("project_create", { name, instructions: $("clPInstr").value, ...extra });
      this.data = await this.act("bootstrap"); Work.renderBar(); this.openProjects.add(r.project.id); this.saveOpen(); this.renderChats();
    }, "Сохранить");
    const del = $("clPDel");
    if (del) del.onclick = () => this.try(async () => { await this.act("project_delete", { id }); UI.closeModal(); this.data = await this.act("bootstrap"); this.renderChats(); });
  },
  async moveChat(cid, pid) {
    const r = await this.act("chat_update", { id: cid, project_id: pid || "" });
    const row = this.data.chats.find(c => c.id === cid); if (row) row.project_id = r.chat.project_id;
    if (this.chat && this.chat.id === cid) this.chat = r.chat;
    this.renderChats();
  },
  blank() {
    this.running = false; this.syncRun();
    this.stopPoll(); this.chat = null; this.parallelStates = {}; this.items.clear(); this.seenAppsTools.clear(); this.clearRenderThrottle(); this.rev = 0; this.store("bf.app.chat"); this.pendingPins = null;
    this.renderPick(); this.renderChats(); this.syncMode(); this.renderFiles(); if (typeof Panes !== "undefined") Panes.updateCounter();
    if (typeof Agents !== "undefined") Agents.badge();
    const names = this.pick.map(p => p.name).join(", ");
    $("clLog").innerHTML = `<div class="cl-empty"><h2>Чем помочь?</h2><p>${names ? "Отвечает: " + esc(names) + ". " : ""}Модель можно сменить в любой момент — вверху слева.</p>
      <div class="cl-sugg">${["Объясни простыми словами, как работает ", "Найди в интернете свежие новости о ", "Сделай HTML-страницу: ", "Проверь этот код и предложи исправления:\n", "Изучи проект и предложи план: "].map(s => `<button type="button" data-sugg="${esc(s)}">${esc(s.trim())}…</button>`).join("")}</div></div>`;
    if (this.paneOpen) this.renderPane();
    Work.onChat();
    $("clText").focus();
  },
  async open(id) {
    this.stopPoll(); this.parallelStates = {};
    try { this.chat = (await this.act("poll", { chat_id: id, after: 0 })).chat; } catch (e) { this.toast(e.message, "err"); return this.blank(); }
    HubQueue.startChat();
    this.items.clear(); this.seenAppsTools.clear(); this.clearRenderThrottle(); this.rev = 0; this.store("bf.app.chat", id); this.artView = null; this.browserAt = 0;
    const seats = this.chat.participants || [];
    if (seats.length) this.pick = seats.map(s => ({ engine: s.engine, model: s.model || "", name: s.name, effort: s.effort || "", role: s.role || "", duty: s.duty || "", ...(s.kit ? { kit: s.kit } : {}) }));
    this.orch = this.chat.orch || null; this.orchName = this.orch ? (this.load("bf.app.orch." + id) || "") : "";
    this.renderPick(); this.renderChats(); this.syncMode(); this.renderFiles(); if (typeof Panes !== "undefined") Panes.updateCounter();
    $("clLog").innerHTML = "";
    await this.poll();
    if (this.paneOpen) this.renderPane();
    Work.onChat();
  },
  syncMode() {
    const sel = $("clMode");
    if (!sel.hidden) sel.value = this.chat?.mode || "chat";
    this.renderParallel();
  },
  renderParallel() {
    const active = !$("clMode").hidden && $("clMode").value === "parallelFiles";
    this.parallel?.render(active, this.chat, this.chat?.participants || this.seats(), this.data?.role, this.running, this.parallelStates);
    $("clText").placeholder = active ? "Общие указания для всех моделей (по желанию)" : "Напишите сообщение… / — команды, @ — файлы";
    const send = $("clSend"), label = active ? "Запустить модели" : "Отправить";
    send.textContent = active ? "Запустить" : "➤";
    send.dataset.parallel = active ? "true" : "";
    send.setAttribute("aria-label", label);
    const empty = $("clLog").querySelector(".cl-empty");
    if (empty) empty.hidden = active;
  },
  async ensureChat() {
    if (this.chat) return this.chat;
    const mode = $("clMode").hidden ? "chat" : $("clMode").value;
    this.chat = (await this.act("chat_create", { participants: this.seats(), links: [], orch: this.orch, project_id: this.newProject || "" })).chat;
    this.newProject = "";
    if (this.orchName) this.store("bf.app.orch." + this.chat.id, this.orchName);
    if (mode && mode !== this.chat.mode) this.chat = (await this.act("chat_update", { id: this.chat.id, mode })).chat;
    this.data.chats.unshift(this.chat);
    this.store("bf.app.chat", this.chat.id);
    Work.moveNewDraft(this.chat.id);
    $("clLog").innerHTML = "";
    this.renderChats(); Work.renderBar();
    return this.chat;
  },
  remove(id) {
    UI.confirm("Удалить чат?", "Чат и его артефакты будут удалены без возможности восстановления.", () => this.try(async () => {
      await this.act("chat_delete", { id });
      this.data.chats = this.data.chats.filter(c => c.id !== id);
      if (this.chat && this.chat.id === id) this.blank(); else this.renderChats();
    }), "Удалить");
  },

  // ---- отправка и опрос ----
  // given — текст из очереди или повтора (Work): поле ввода при этом не читается и не очищается
  async send(given) {
    const ta = $("clText"), queued = typeof given === "string", text = queued ? given : ta.value.trim() || (this.files.length ? "Посмотри приложенные файлы." : "");
    const active = !$("clMode").hidden && $("clMode").value === "parallelFiles";
    if (!queued && !active && text && Work.runSlash(text)) { ta.value = ""; ta.style.height = "auto"; Work.saveDraft(); Work.closePalette(); return; }
    const durable = HubQueue.active();
    if (!durable && !queued && !active && text && this.running && !this.sending) return Work.enqueue(text);
    if ((!text && !active) || this.sending || (this.running && !durable)) return;
    if (this.uploading) return this.toast("Дождитесь окончания загрузки файлов", "");
    if (this.chat?.room && this.chat.participants.length < 2) return this.toast("Добавьте в комнату хотя бы две модели", "err");
    if (!this.chat?.room && !this.pick.length) return this.toast("Сначала выберите модель", "err");
    const composerAtSubmit = ta.value, draftEdit = HubQueue.edits;
    this.sending = true; $("clSend").disabled = true;
    try {
      const jobs = active ? this.parallel.payload() : {};
      const { id } = await this.ensureChat();
      await this.syncPins();
      if (this.chat?.id !== id) return;
      const attached = this.files.slice();
      const body = { chat_id: id, text, files: attached.filter(f => !f.pin).map(f => f.id), ...jobs };
      const clearSubmitted = () => {
        if (this.chat?.id !== id) return;
        let cleared = false;
        if (active) { this.parallel.clearJobs(Object.keys(jobs.file_jobs)); this.renderParallel(); }
        if (!queued && ta.value === composerAtSubmit && HubQueue.edits === draftEdit) {
          ta.value = ""; ta.style.height = "auto"; cleared = Work.saveDraft();
        }
        this.files = this.files.filter(f => !attached.includes(f)); this.renderFiles();
        if (HubQueue.active()) HubQueue.draw();
        return cleared;
      };
      // Pairing credentials belong to the in-memory Claude bridge only.
      const useQueue = durable && !body.claude_code;
      const receipt = useQueue ? await HubQueue.send(body, null, clearSubmitted, queued ? undefined : draftEdit) : await this.act("send", body);
      if (this.chat?.id !== id) return;
      if (!useQueue) clearSubmitted();
      this.running = this.running || receipt.status === "started"; this.syncRun();
      this.poll();
    } catch (e) { this.toast(e.message, "err"); }
    finally { this.sending = false; $("clSend").disabled = false; }
  },
  stopPoll() { clearTimeout(this.timer); this.timer = 0; },
  async poll() {
    if (!this.chat) return;
    this.stopPoll();
    const id = this.chat.id, roomRevision = Room.revision;
    let r;
    try { r = await this.act("poll", { chat_id: id, after: this.rev, event_after: HubQueue.chat === id ? HubQueue.cursor : 0 }); }
    catch (e) { if (e.status === 404) { this.toast("Чат удалён", "err"); return this.blank(); } this.timer = setTimeout(() => this.poll(), 3000); return; }
    if (!this.chat || this.chat.id !== id || roomRevision !== Room.revision || r.rev < this.rev) return;
    const fresh = r.items || [], wasRunning = this.running;
    for (const it of fresh) { this.items.set(it.id, it); this.renderItem(it); }
    Panes.updateCounter();
    // живые вкладки: окно контекста, терминал и код обновляются по мере работы модели (файлы — по запросу)
    if (fresh.length && this.paneOpen && ["context", "term", "code"].includes(this.tab) && !Panes.code) Panes.render(this.tab, $("clPaneBody"));
    this.rev = r.rev; this.running = r.running; this.chat = r.chat || this.chat;
    if (this.paneOpen && this.tab === "team") this.try(() => TeamPanel.render($("clPaneBody")));
    if (HubQueue.active()) HubQueue.observe(id,r.queue);
    this.parallelStates = r.seats || {}; this.renderParallel();
    Room.render(this.chat, r);
    $("clStatus").textContent = r.running ? (r.status || "работает…") : "";
    this.data.running = Object.fromEntries((r.running_chats || []).map(c => [c.id, c.status]));
    const title = r.chat && r.chat.title, row = this.data.chats.find(c => c.id === id);
    if (row && title && row.title !== title) { row.title = title; this.renderChatsIfChanged(); }
    if (r.browser_at && r.browser_at !== this.browserAt) { this.browserAt = r.browser_at; if (this.paneOpen && this.tab === "browser") this.renderBrowser(); else if (!this.paneOpen) this.togglePane(true, "browser"); }
    this.syncRun();
    Work.afterPoll(wasRunning, fresh);
    // Поток: пока модель пишет — частый опрос, ответ виден по мере генерации
    this.timer = setTimeout(() => this.poll(), r.running ? 300 : 4000);
  },
  syncRun() { $("clStop").hidden = !this.running; $("clSend").hidden = this.running && !HubQueue.active(); this.renderChatsIfChanged(); if (typeof Agents !== "undefined") Agents.badge(); },

  // ---- файлы: прикрепить к сообщению или закрепить за чатом ----
  FILE_ICON: { image: "🖼", text: "📄", binary: "📦" },
  async upload(list) {
    for (const file of list.slice(0, 20)) {
      if (file.size > 100 * 1024 * 1024) { this.toast(file.name + ": больше 100 МБ", "err"); continue; }
      const row = { id: "", name: file.name, size: file.size, kind: "", pin: false, busy: true };
      this.files.push(row); this.uploading++; this.renderFiles();
      try {
        const read = blob => new Promise((ok, fail) => { const r = new FileReader(); r.onload = () => ok(r.result); r.onerror = () => fail(r.error); r.readAsDataURL(blob); });
        // большой файл — частями по 16 МБ: тело одного запроса к хабу не больше 40 МБ
        const CH = 16 * 1024 * 1024, total = Math.max(1, Math.ceil(file.size / CH)), upload_id = [...crypto.getRandomValues(new Uint8Array(8))].map(b => b.toString(16).padStart(2, "0")).join("");
        let r;
        for (let index = 0; index < total; index++) {
          const body = { name: file.name, data: await read(file.slice(index * CH, (index + 1) * CH)), ...(total > 1 ? { upload_id, index, total, file_size: file.size } : {}) };
          try { r = await api("/api/files/upload", body); }
          catch (e) {
            const canRetry = total > 1 && (index === 0 || r?.chunk_version === 2);
            if (!canRetry || !(e instanceof TypeError || [408, 500, 502, 503, 504].includes(e.status))) throw e;
            await new Promise(resolve => setTimeout(resolve, 300));
            r = await api("/api/files/upload", body);
          }
          if (total > 1) { row.progress = Math.round(100 * (index + 1) / total); this.renderFiles(); }
        }
        Object.assign(row, r.file, { busy: false });
        if (r.file.note) this.toast(file.name + ": " + r.file.note, "");
      } catch (e) {
        this.files = this.files.filter(f => f !== row); this.toast(file.name + ": " + e.message, "err");
      } finally { this.uploading--; this.renderFiles(); }
    }
  },
  pinned() { return (this.chat && this.chat.pinned_files) || this.pendingPins || []; },
  renderFiles() {
    const chip = (f, pinnedRow) => `<span class="cl-file${f.busy ? " busy" : ""}" data-id="${esc(f.id)}" title="${esc(f.note || f.name)}">${this.FILE_ICON[f.kind] || "📎"} ${esc(f.name)}
      <small>${f.busy ? "загрузка" + (f.progress ? " " + f.progress + "%" : "…") : esc(f.size === 0 ? "0 Б" : f.size >= 1048576 ? (f.size / 1048576).toFixed(1) + " МБ" : Math.max(1, Math.round((f.size || 0) / 1024)) + " КБ")}</small>
      ${f.busy ? "" : pinnedRow ? `<button type="button" data-unpin="${esc(f.id)}" title="Открепить от чата">✕</button>`
        : `<button type="button" data-pin="${esc(f.id)}" class="${f.pin ? "on" : ""}" title="Закрепить за чатом: модели будут видеть файл в каждом сообщении">📌</button><button type="button" data-drop="${esc(f.id)}" title="Убрать">✕</button>`}</span>`;
    const pins = this.pinned(), box = $("clPinned"), att = $("clFiles");
    box.hidden = !pins.length;
    box.innerHTML = pins.length ? `<span class="cl-files-head" title="Модели видят эти файлы в каждом сообщении этого чата">📌 Закреплено:</span>` + pins.map(f => chip(f, true)).join("") : "";
    att.hidden = !this.files.length;
    att.innerHTML = this.files.map(f => chip(f, false)).join("");
  },
  fileClick(e, pinnedRow) {
    const b = e.target.closest("button"); if (!b) return;
    if (b.dataset.drop) { this.files = this.files.filter(f => f.id !== b.dataset.drop); return this.renderFiles(); }
    if (b.dataset.pin) { const f = this.files.find(x => x.id === b.dataset.pin); if (f) f.pin = !f.pin; return this.renderFiles(); }
    if (b.dataset.unpin) return this.try(async () => {
      const left = this.pinned().filter(f => f.id !== b.dataset.unpin);
      if (this.chat) this.chat = (await this.act("chat_update", { id: this.chat.id, pinned_files: left.map(f => f.id) })).chat;
      else this.pendingPins = left;
      this.renderFiles();
    });
  },
  async syncPins() {
    // 📌 у прикреплённого файла: он уходит в закреплённые чата и дальше идёт в каждом ходе, а не только в этом сообщении
    const add = this.files.filter(f => f.pin && f.id), base = this.pinned();
    if (!add.length && !(this.pendingPins && this.pendingPins.length)) return;
    const ids = [...new Set([...base.map(f => f.id), ...add.map(f => f.id)])].slice(0, 20);
    this.chat = (await this.act("chat_update", { id: this.chat.id, pinned_files: ids })).chat;
    this.pendingPins = null;
    this.renderFiles();
  },

  // ---- лента ----
  startLiveAppChat(spec = {}) {
    const app = String(spec.app || "").trim();
    const title = String(spec.title || app).trim();
    this.newProject = "";
    try { this.blank(); } catch (_) {}
    if (typeof Panes !== "undefined") Panes.liveApp = app;
    if (typeof Agents !== "undefined" && typeof Agents.toggleAddon === "function") {
      try { Agents.toggleAddon("apps", true); } catch (_) {}
    }
    const ta = $("clText");
    if (ta) {
      const base = spec.prompt || `Открыта программа «${title || app}» (${app}) на ПК хаба. Помоги поработать в ней: `;
      ta.value = base.includes("@apps") || base.startsWith("/apps") ? base : `@apps ${base}`;
      if (typeof ta.focus === "function") ta.focus();
    }
    if (app) this.togglePane(true, "live");
  },
  observeAppsTool(it) {
    if (!it || it.kind !== "tool") return "";
    const appId = typeof Live !== "undefined" && typeof Live.extractAppsTool === "function"
      ? Live.extractAppsTool(it)
      : (typeof Panes !== "undefined" && typeof Panes.extractAppsTool === "function" ? Panes.extractAppsTool(it) : "");
    if (!appId) return "";
    const sig = `${it.id || ""}:${it.status || ""}:${appId}`;
    if (this.seenAppsTools.has(sig)) return appId;
    this.seenAppsTools.add(sig);
    if (typeof Panes !== "undefined") Panes.liveApp = appId;
    if (typeof Live !== "undefined" && typeof Live.onAppsToolCall === "function") {
      Live.onAppsToolCall(appId);
    } else {
      this.togglePane(true, "live");
    }
    return appId;
  },
  renderItem(it, force = false) {
    if (it && it.kind === "tool") this.observeAppsTool(it);
    const log = $("clLog");
    if (!log) return;
    log.querySelector(".cl-empty")?.remove();
    const pinned = log.scrollHeight - log.scrollTop - log.clientHeight < 120;
    const escId = typeof CSS !== "undefined" && CSS.escape ? CSS.escape(it.id) : String(it.id);
    let node = log.querySelector(`[data-item="${escId}"]`);
    // Поток: markdown всего растущего сообщения не перерисовываем чаще раза в 600 мс (иначе полный разбор
    // и замена DOM 3-4 раза в секунду). Пропущенный кадр доигрывается отложенным таймером (scheduleRenderFlush):
    // если модель сделала паузу (ждёт инструмент/подтверждение), последний кусок ответа не остаётся невидимым.
    if (it.kind === "text" && it.status === "running" && node && !force) {
      const last = this.lastRender.get(it.id) || 0;
      if (Date.now() - last < 600) {
        this.pendingRender.set(it.id, it);
        this.scheduleRenderFlush();
        return;
      }
    }
    if (it.kind === "text" && it.status === "running") this.lastRender.set(it.id, Date.now());
    this.pendingRender.delete(it.id);
    const html = this.itemHtml(it);
    if (!html) { node?.remove(); return; }
    if (!node) {
      if (typeof document === "undefined" || typeof document.createElement !== "function") return;
      node = document.createElement("div"); node.dataset.item = it.id; node.dataset.seq = it.seq;
      let next = null;
      for (let c = log.lastElementChild; c && Number(c.dataset.seq) > it.seq; c = c.previousElementSibling) next = c;
      log.insertBefore(node, next);
    }
    const open = node.querySelector("details")?.open;
    try { node.innerHTML = html; } catch (e) { node.textContent = it.text || ""; }
    if (it.kind === "text" && it.status !== "running") node.querySelectorAll(".md pre").forEach((pre, n) => {
      const b = document.createElement("button"); b.type = "button"; b.className = "cl-codeopen"; b.textContent = "⧉ открыть"; b.title = "Открыть блок кода отдельно в правой панели";
      b.dataset.codeopen = it.id + ":" + n; pre.prepend(b);
    });
    Work.decorate(node, it);
    if (open) { const d = node.querySelector("details"); if (d) d.open = true; }
    if (pinned) log.scrollTop = log.scrollHeight;
  },
  // Отложенная доотрисовка пропущенных троттлингом кадров: один таймер на все отложенные сообщения.
  // Срабатывает, когда поток остановился (модель ждёт инструмент/подтверждение) — последний кусок ответа дорисовывается.
  scheduleRenderFlush() {
    if (this.renderTimer) return;
    this.renderTimer = setTimeout(() => {
      this.renderTimer = 0;
      const pending = [...this.pendingRender.values()];
      this.pendingRender.clear();
      for (const it of pending) this.renderItem(it, true);
    }, 600);
  },
  // Смена/очистка чата: забываем таймер и отложенные кадры, чтобы не дорисовать старый чат в новый.
  clearRenderThrottle() {
    this.lastRender.clear();
    this.pendingRender.clear();
    if (this.renderTimer) { clearTimeout(this.renderTimer); this.renderTimer = 0; }
  },
  itemHtml(it) {
    const who = it.author_name ? `<div class="who"><b>${esc(it.author_name)}</b>${it.branch_name && this.pick.length > 1 ? esc(it.branch_name) : ""}${it.kind === "text" && it.text && it.status !== "running" ? `<button type="button" class="cl-say" data-say="${esc(it.id)}" title="Прочитать вслух">🔊</button>${Work.textActs(it)}` : ""}</div>` : "";
    switch (it.kind) {
      case "user": return `<div class="cl-msg user">${who}${esc(it.text)}${(it.files || []).map(f => `<div class="cl-att">📎 ${esc(f.name)}</div>`).join("")}${it.pinned ? `<div class="cl-att">📌 закреплённых файлов: ${Number(it.pinned)}</div>` : ""}${Work.userActs(it)}</div>`;
      case "text": {
        if (it.status === "hidden" || !it.text) return it.status === "running" ? `<div class="cl-msg text">${who}<div class="md cl-cursor"></div></div>` : "";
        const running = it.status === "running";
        // Метка артефакта ⟦a:id:версия:название⟧ — служебная: кнопки строятся только по списку хаба (it.arts), а метку,
        // которую модель повторила из истории, видно как обычное название
        const plain = String(it.text).replace(/⟦a:[0-9a-f]+:\d+:([^⟧]{0,200})⟧/g, (m, title) => (it.arts || []).some(a => a.mark === m) ? "" : title);
        const body = md(running ? plain.replace(/<bf-artifact[\s\S]*$/, "\n\n*Создаётся артефакт…*") : plain);
        const arts = (it.arts || []).map(a => `<button type="button" class="cl-art" data-artifact="${esc(a.id)}" data-version="${Number(a.version) || 0}">◇ ${esc(a.title)} · версия ${Number(a.version) || 0}</button>`).join(" ");
        return `<div class="cl-msg text">${who}<div class="md${running ? " cl-cursor" : ""}">${body}</div>${arts}</div>`;
      }
      case "thinking": return it.text ? `<details class="cl-think"><summary>${esc(it.author_name || "")} · рассуждения</summary><div>${esc(it.text)}</div></details>` : "";
      case "tool": {
        if (it.name !== "browser" && it.name !== "connector") return Work.toolHtml(it);
        const cls = { ok: "ok", error: "err", running: "run" }[it.status] || "", mark = { ok: "✓", error: "✕", running: "…", interrupted: "⏸" }[it.status] || "";
        const icon = it.name === "browser" ? "🌐" : it.name === "connector" ? "🔌" : "🛠";
        return `<details class="cl-tool"><summary><i class="${cls}">${mark}</i>${icon} <b>${esc(it.name)}</b><span>${esc(it.summary || "")}</span></summary>${it.input ? `<pre>${esc(it.input)}</pre>` : ""}${it.result ? `<pre>${esc(it.result)}</pre>` : ""}</details>`;
      }
      case "approval": return it.status === "pending" ? `<div class="cl-approval"><b>Подтвердите: ${esc(it.tool)}</b><div>${esc(it.summary || "")}</div>${it.input ? `<pre>${esc(it.input)}</pre>` : ""}
        <div class="row"><button type="button" class="cl-btn primary" data-approve="1" data-rid="${esc(it.request_id)}">Разрешить</button>${it.remember === false ? "" : `<button type="button" class="cl-btn" data-approve="1" data-always="1" data-rid="${esc(it.request_id)}">Разрешать всегда в этом чате</button>`}<button type="button" class="cl-btn" data-approve="0" data-rid="${esc(it.request_id)}">Отклонить</button></div></div>`
        : `<div class="cl-note">${esc(it.tool)}: ${it.status === "allowed" ? "разрешено" : "отклонено"}</div>`;
      case "revision": return EvidenceUI.link(it);
      case "notice": return `<div class="cl-note">${esc(it.text)}</div>`;
      case "error": return `<div class="cl-err">${esc(it.text)}</div>`;
      case "context": return "";
      case "compact": return Work.compactHtml(it);
      case "usage": return `<div class="cl-usage">${esc(it.author_name || it.model || "")} · ввод ${Number(it.tokens_in) || 0} · вывод ${Number(it.tokens_out) || 0}${it.effort ? " · усилие " + esc(this.EFFORT[it.effort] || it.effort) : ""}${it.cost ? " · $" + Number(it.cost).toFixed(4) : ""}</div>`;
    }
    return "";
  },
  logClick(e) {
    if (Work.logClick(e)) return;
    const s = e.target.closest("[data-sugg]");
    if (s) { const ta = $("clText"); ta.value = s.dataset.sugg; ta.focus(); return; }
    const say = e.target.closest("[data-say]");
    if (say) { const it = this.items.get(say.dataset.say); if (it) Voice.speak(it.text); return; }
    const co = e.target.closest("[data-codeopen]");
    if (co) { Panes.code = co.dataset.codeopen; return this.togglePane(true, "code"); }
    const a = e.target.closest("[data-artifact]");
    if (a) return this.try(() => this.openArtifact(a.dataset.artifact, Number(a.dataset.version) || 0));
    const ap = e.target.closest("[data-approve]");
    if (ap) return this.try(async () => { const card = [...this.items.values()].find(it => it.kind === "approval" && it.request_id === ap.dataset.rid);
      if (!card) return; await HubQueue.approval(card,ap.dataset.approve === "1",!!ap.dataset.always); this.poll(); });
  },

  // ---- правая панель: артефакты и браузер ----
  togglePane(open, tab) {
    this.paneOpen = open === undefined ? !this.paneOpen : open;
    if (tab) this.tab = tab;
    if ($("clPane")) $("clPane").hidden = !this.paneOpen;
    if (!this.paneOpen && typeof Live !== "undefined" && typeof Live.leave === "function") Live.leave();
    if (this.paneOpen) this.renderPane();
  },
  paneIsCurrent(tab, chatId) {
    return this.paneOpen && this.tab === tab && this.chat?.id === chatId;
  },
  renderPane() {
    if (typeof Panes !== "undefined" && typeof Panes.ensureLiveTab === "function") Panes.ensureLiveTab();
    if (typeof document !== "undefined" && typeof document.querySelectorAll === "function") {
      document.querySelectorAll(".cl-tabs [data-tab]").forEach(b => b.classList.toggle("on", b.dataset.tab === this.tab || (b.dataset.tab === "live" && this.tab === "program")));
    }
    if (this.tab !== "live" && this.tab !== "program" && typeof Live !== "undefined" && typeof Live.leave === "function") Live.leave();
    if (this.tab === "live" || this.tab === "program") return this.try(() => typeof Live !== "undefined" ? Live.openChatPane($("clPaneBody"), { targetApp: typeof Panes !== "undefined" ? Panes.liveApp : "" }) : Panes.render("live", $("clPaneBody")));
    if (this.tab === "toolbox" || this.tab === "tools") return this.try(() => Toolbox.openChatPane($("clPaneBody")));
    if (this.tab === "evidence") return this.try(() => EvidenceUI.render($("clPaneBody")));
    if (this.tab === "team") return this.try(() => TeamPanel.render($("clPaneBody")));
    if (this.tab === "changes") return this.try(() => Work.changes($("clPaneBody")));
    if (Panes.render && ["context", "files", "term", "code", "live", "program"].includes(this.tab)) return this.try(() => Panes.render(this.tab, $("clPaneBody")));
    return this.try(() => this.tab === "browser" ? this.renderBrowser() : this.artView ? this.openArtifact(this.artView.id, this.artView.version) : this.renderArtifacts());
  },
  async renderArtifacts() {
    const body = $("clPaneBody");
    if (!this.chat) { body.innerHTML = '<div class="cl-muted">Артефакты появятся, когда модель сделает страницу, схему или документ.</div>'; return; }
    const chatId = this.chat.id;
    const r = await this.act("artifact_list", { chat_id: chatId });
    if (!this.paneIsCurrent("artifacts", chatId) || this.artView) return;
    body.innerHTML = (r.artifacts || []).map(a => `<button type="button" class="cl-art" data-artifact="${esc(a.id)}" data-version="0">◇ ${esc(a.title)} · версия ${Number(a.version)}</button>`).join("")
      || '<div class="cl-muted">Артефактов пока нет. Попросите модель сделать страницу, схему или документ.</div>';
    body.onclick = e => { const b = e.target.closest("[data-artifact]"); if (b) this.try(() => this.openArtifact(b.dataset.artifact, 0)); };
  },
  frameDoc(a) {
    // Кадр без своего origin (sandbox без allow-same-origin) и с запретом сети: страница модели не достанет ни хаб, ни интернет
    const guard = '<meta http-equiv="Content-Security-Policy" content="default-src \'none\'; style-src \'unsafe-inline\'; script-src \'unsafe-inline\'; img-src data: blob:; font-src data:">';
    if (a.kind === "html") return guard + a.content;
    if (a.kind === "svg") return guard + '<body style="margin:0;display:grid;place-items:center;min-height:100vh">' + a.content;
    if (a.kind === "markdown") return guard + '<body style="font:15px/1.6 system-ui;margin:20px;color:#111"><style>pre{white-space:pre-wrap;background:#f3f3f3;padding:8px 10px;border-radius:6px}</style>' + md(a.content);
    return guard + '<body style="font:14px/1.5 ui-monospace,monospace;margin:16px;color:#111"><pre style="white-space:pre-wrap">' + esc(a.content) + "</pre>";
  },
  async openArtifact(id, version) {
    if (!this.paneOpen) { this.paneOpen = true; $("clPane").hidden = false; }
    const chatId = this.chat?.id, view = { id, version };
    this.tab = "artifacts"; this.artView = view;
    document.querySelectorAll(".cl-tabs [data-tab]").forEach(b => b.classList.toggle("on", b.dataset.tab === "artifacts"));
    const a = (await this.act("artifact_get", { id, version: version || undefined })).artifact, body = $("clPaneBody");
    if (!this.paneIsCurrent("artifacts", chatId) || this.artView !== view) return;
    const versions = (a.versions || []).map(v => `<option value="${Number(v.version)}"${Number(v.version) === Number(a.shown) ? " selected" : ""}>версия ${Number(v.version)}</option>`).join("");
    body.innerHTML = `<div class="cl-row"><button type="button" class="cl-btn" id="clArtBack">← Все</button><b style="flex:1">${esc(a.title)}</b><select id="clArtVer" class="cl-effort">${versions}</select>
      <button type="button" class="cl-btn" id="clArtCode">Код</button><button type="button" class="cl-btn" id="clArtSave">Скачать</button></div><iframe id="clArtFrame" sandbox="allow-scripts" referrerpolicy="no-referrer" title="${esc(a.title)}"></iframe>`;
    $("clArtFrame").srcdoc = this.frameDoc(a);
    $("clArtBack").onclick = () => { this.artView = null; this.renderArtifacts(); };
    $("clArtVer").onchange = e => this.try(() => this.openArtifact(id, Number(e.target.value)));
    $("clArtCode").onclick = () => { const pre = document.createElement("pre"); pre.className = "cl-pre"; pre.textContent = a.content; $("clArtFrame").replaceWith(pre); };
    $("clArtSave").onclick = () => {
      const ext = { html: "html", svg: "svg", markdown: "md" }[a.kind] || "txt", link = document.createElement("a");
      link.href = URL.createObjectURL(new Blob([a.content], { type: "text/plain" })); link.download = (a.title || "artifact").replace(/[\\/:*?"<>|]+/g, "_").slice(0, 60) + "." + ext; link.click();
      setTimeout(() => URL.revokeObjectURL(link.href), 5000);
    };
  },
  async renderBrowser() {
    const body = $("clPaneBody");
    if (!this.data.browser) { body.innerHTML = '<div class="cl-muted">Встроенный браузер недоступен: на машине хаба нет Chrome или Edge, либо он выключен настройкой хаба.</div>'; return; }
    if (!this.chat) { body.innerHTML = '<div class="cl-muted">У каждого чата свой браузер. Начните чат и попросите модель открыть сайт — или откройте его сами.</div>'; return; }
    const chatId = this.chat.id;
    const s = await this.act("browser_last", { chat_id: chatId });
    if (!this.paneIsCurrent("browser", chatId)) return;
    body.innerHTML = `<form class="cl-row" id="clUrlForm"><button type="button" class="cl-btn" id="clBack" title="Назад">←</button><input type="url" id="clUrl" placeholder="https://…" value="${esc(s.url || "")}" aria-label="Адрес">
      <button class="cl-btn primary">Открыть</button><button type="button" class="cl-btn" id="clShot" title="Обновить снимок">⟳</button></form>
      ${s.image ? `<div class="cl-muted">${esc(s.title || "")}</div><img class="cl-shot" alt="Снимок страницы" src="${esc(s.image)}"><div class="cl-row"><button type="button" class="cl-btn" data-scroll="-700">▲</button><button type="button" class="cl-btn" data-scroll="700">▼</button><span class="cl-muted">Модель видит ту же вкладку: попросите её прочитать или нажать что-то на странице.</span></div>`
        : '<div class="cl-muted">Страница ещё не открыта. Внутренняя сеть хаба браузеру закрыта — только интернет.</div>'}`;
    const go = (op, extra) => this.try(async () => { const r = await this.act("browser", { chat_id: this.chat.id, op, ...(extra || {}) }); if (!r.ok && r.text) this.toast(r.text, "err"); this.browserAt = r.at || this.browserAt; this.renderBrowser(); });
    $("clUrlForm").onsubmit = e => { e.preventDefault(); go("open", { url: $("clUrl").value.trim() }); };
    $("clBack").onclick = () => go("back");
    $("clShot").onclick = () => go("screenshot");
    body.querySelectorAll("[data-scroll]").forEach(b => b.onclick = () => go("scroll", { dy: Number(b.dataset.scroll) }));
  },

  // ---- инструменты: браузер, коннекторы, скиллы, плагины ----
  tools() {
    const d = this.data, sup = d.role === "super_admin" || d.role === "dev_admin", reg = d.registry || {};
    const off = new Set((this.chat && this.chat.disabled_servers) || []);
    const conns = (d.settings.connectors || []).filter(c => c.enabled);
    const sec = (title, html) => `<section class="cl-sec"><h4>${title}</h4>${html}</section>`;
    const item = (name, about, ctrl) => `<div class="cl-item"><div><b>${esc(name)}</b><p>${esc(about || "")}</p></div>${ctrl}</div>`;
    let html = sec("🌐 Встроенный браузер", item("Браузер для моделей", d.browser ? "Модель сама открывает сайты, читает и нажимает. Внутренняя сеть закрыта, у каждого чата свои cookies." : "Недоступен: на машине хаба нет Chrome или Edge.",
      d.browser ? `<label><input type="checkbox" data-browser ${d.settings.browser !== false ? "checked" : ""}> вкл</label>` : ""));
    if (!d.restricted) {
      html += sec("🔌 Коннекторы", (conns.map(c => item(c.name, (c.type === "stdio" ? "программа на машине хаба" : c.url || c.type) + (this.chat ? "" : " · включаются для чата после первого сообщения"),
        this.chat ? `<label><input type="checkbox" data-conn="${esc(c.name)}" ${off.has(c.name) ? "" : "checked"}> в этом чате</label>` : "")).join("") || '<p class="cl-muted">Коннекторов нет.</p>')
        + `<p class="cl-muted">Коннекторы работают в режимах с инструментами. В «Разговоре» и «Плане» доступен только коннектор дополнения из меню 🤖 — каждый его вызов вы подтверждаете карточкой. ${sup ? 'Добавить и настроить — <a href="/#terminal">Студия → Настройки → Коннекторы</a>.' : "Добавляет их супер-админ."}</p>`);
      const skills = reg.skills || [], plugins = reg.plugins || [];
      html += sec("🧩 Скиллы", skills.map(s => item(s.name, s.description, sup ? `<label><input type="checkbox" data-toggle="skill:${esc(s.name)}" ${s.enabled ? "checked" : ""}> вкл</label>` : "")).join("") || '<p class="cl-muted">Скиллов нет.</p>');
      html += sec("🧱 Плагины", plugins.map(p => item(p.name, p.description, sup ? `<label><input type="checkbox" data-toggle="plugin:${esc(p.id)}" ${p.enabled ? "checked" : ""}> вкл</label>` : "")).join("") || '<p class="cl-muted">Плагинов нет.</p>');
    } else {
      html += '<p class="cl-muted">Коннекторы, скиллы, плагины и работа с файлами доступны администраторам хаба.</p>';
    }
    $("clDrawerTitle").textContent = "Инструменты";
    $("clDrawerBody").innerHTML = html;
    $("clDrawer").hidden = false;
    $("clDrawerBody").onchange = e => this.try(async () => {
      const t = e.target;
      if (t.dataset.browser !== undefined) { d.settings = (await this.act("settings_save", { browser: t.checked })).settings; return; }
      if (t.dataset.conn) {
        const next = new Set((this.chat.disabled_servers) || []); t.checked ? next.delete(t.dataset.conn) : next.add(t.dataset.conn);
        this.chat = (await this.act("chat_update", { id: this.chat.id, disabled_servers: [...next] })).chat; return;
      }
      if (t.dataset.toggle) d.registry = (await this.act("registry_toggle", { key: t.dataset.toggle, enable: t.checked })).registry;
    });
  },
};

if (typeof window !== "undefined" && typeof window.addEventListener === "function") {
  window.addEventListener("DOMContentLoaded", () => CL.start());
}
