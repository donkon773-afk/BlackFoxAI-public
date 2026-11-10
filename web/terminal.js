// ---------------------------------------------------------------------------
// Вкладка «Терминал» (администратор) — панель MCP-сервера хаба. Каркас: внутренние вкладки
// «Панель» (схема синапсов + консоль ввода/вывода), «Логи», «Подключения», «MCP-сервер»,
// общая модель узлов («нейронов») для модулей term_synapse.js, term_console.js, term_cloud.js,
// term_mcp.js и прежняя лента рассуждений и команд LLM по всем чатам (GET /api/terminal).
// Команды, ждущие подтверждения, подтверждаются в ленте (/api/tools/approve, /api/code).
// Все тексты — недоверенные данные: в разметку попадают только через esc().
// Устройство и контракты модулей — docs/TERMINAL_PANEL.md.
// ---------------------------------------------------------------------------
const Term = {
  cursor: null,          // курсор ленты на сервере (null = ещё не загружали)
  timer: null,
  busy: false,
  events: new Map(),     // id -> событие
  order: [],             // id в порядке первого появления
  expand: new Map(),     // id -> true/false: явный выбор пользователя для блока рассуждений
  execNodes: [],         // узлы, где «Агент ПК» включён: для режима Shell в консоли
  filters: { think: true, command: true, gui: true, code: true, answer: false },
  node: "",
  chat: "",
  MAX: 800,
  SHELLS: { powershell: "PS", cmd: "CMD", bash: "$" },
  SUBS: ["panel", "logs", "cloud", "dev", "usage", "mcp"],

  sub: "panel",
  sky: null,             // последний ответ /api/sky/status
  skyErr: "",
  skyAt: 0,
  pings: {},             // id нейрона -> {ok, latency_ms, error, ts}
  selected: "",
  handlers: {},
  dataSig: "",
  mounted: false,
  logSrc: "feed",        // источник во вкладке «Логи»: feed | security | hub | control
  log: { security: { cursor: null, rows: [] }, hub: { offset: null, text: "" }, control: { offset: null, text: "" } },
  logTimer: null,
  logBusy: false,

  // ---- шина событий для модулей -------------------------------------------------------
  on(evt, fn) { (this.handlers[evt] || (this.handlers[evt] = [])).push(fn); },
  emit(evt, arg) {
    for (const fn of this.handlers[evt] || []) { try { fn(arg); } catch (e) { console.error("Term." + evt, e); } }
  },
  isSuper() { return typeof State !== "undefined" && State.isSuperAdmin; },

  // ---- модель «нейронов»: локальные узлы + облачные агенты Sky ----------------------------
  neurons() {
    const out = [];
    const nodes = typeof State !== "undefined" && State.nodes ? Object.values(State.nodes) : [];
    for (const n of nodes) {
      const id = "node:" + n.key, p = this.pings[id];
      let status = !n.enabled ? "disabled" : ["online", "offline"].includes(n.status) ? n.status : "unknown";
      let why = status === "offline" ? (n.last_error || "узел не отвечает") : "";
      if (n.enabled && p && p.ts > (this.nodeSeen[n.key] || 0)) {   // свежий пинг важнее фонового статуса
        status = p.ok ? "online" : "offline";
        if (!p.ok) why = p.error || "нет ответа";
      }
      out.push({ id, side: "local", key: n.key, name: n.name || n.key, avatar: n.avatar || "", color: n.color || "", model: n.model || "",
        transport: "llm", provider: "", enabled: !!n.enabled, status, why,
        latency_ms: p && p.ok && p.ts > (this.nodeSeen[n.key] || 0) ? p.latency_ms : n.latency_ms,
        callable: !!n.enabled && status !== "offline", exec: !!n.exec_enabled, is_local: !!n.is_local, raw: n });
    }
    const sky = this.sky;
    if (sky && sky.settings) {
      const st = new Map(((sky.status || {}).agents || []).map(a => [a.id, a]));
      const prov = sky.providers || {};
      const on = !!sky.settings.enabled;
      for (const a of sky.settings.agents || []) {
        const id = "sky:" + a.id, s = st.get(a.id) || {};
        // пинг устарел, если после него сменились готовность, ключ или настройки агента (например, вписали ключ)
        const p = this.pings[id] && this.pings[id].ts > (this.skySeen[a.id] || 0) ? this.pings[id] : null;
        const transport = (prov[a.provider] || {}).transport || (a.provider === "cli" ? "cli" : "api");
        const enabled = on && !!a.enabled;
        let status = "ready", why = typeof s.why === "string" ? s.why : "";
        if (!enabled) { status = "disabled"; why = on ? "нейросеть не подключена" : "облако (Sky) выключено"; }
        else if (s.ready === false) status = "notready";
        else if (p) { status = p.ok ? "online" : "offline"; if (!p.ok) why = p.error || "нет ответа"; }
        out.push({ id, side: "cloud", key: a.id, name: a.name || a.id, avatar: a.avatar || "", color: a.color || "",
          model: a.model || (a.cli && a.cli.model) || "", transport, provider: a.provider, enabled, status, why,
          latency_ms: p && p.ok ? p.latency_ms : null,
          callable: enabled && s.ready !== false && status !== "offline" && (transport === "api" || transport === "cli"),
          exec: false, is_local: false, raw: a });
      }
    }
    return out;
  },
  nodeSeen: {},          // node_key -> когда фоновый статус узла последний раз менялся (мс)
  skySeen: {},           // agent_id -> когда готовность/ключ/настройки агента последний раз менялись (мс)
  neuron(id) { return this.neurons().find(n => n.id === id) || null; },

  select(id) {
    this.selected = id || "";
    this.emit("select", this.selected);
  },

  // Фоновый статус узла (из /api/state) свежее пинга, если он изменился после пинга.
  trackNodes() {
    const nodes = typeof State !== "undefined" && State.nodes ? Object.values(State.nodes) : [];
    this.nodeStat = this.nodeStat || {};
    const now = Date.now();
    for (const n of nodes) {
      const s = (n.enabled ? 1 : 0) + ":" + n.status;
      if (this.nodeStat[n.key] !== undefined && this.nodeStat[n.key] !== s) this.nodeSeen[n.key] = now;
      this.nodeStat[n.key] = s;
    }
    const sky = this.sky;
    if (sky && sky.settings) {
      this.skyStat = this.skyStat || {};
      const st = new Map(((sky.status || {}).agents || []).map(a => [a.id, a]));
      for (const a of sky.settings.agents || []) {
        const r = st.get(a.id) || {};
        const s = JSON.stringify([sky.settings.enabled, a.enabled, a.model, a.base_url, a.cli, r.ready, r.why, r.key]);
        if (this.skyStat[a.id] !== undefined && this.skyStat[a.id] !== s) this.skySeen[a.id] = now;
        this.skyStat[a.id] = s;
      }
    }
  },

  checkData(force) {
    this.trackNodes();
    const sig = JSON.stringify(this.neurons().map(n => [n.id, n.name, n.avatar, n.color, n.model, n.status, n.enabled, n.callable, n.why, n.latency_ms, n.exec]));
    if (force || sig !== this.dataSig) {
      this.dataSig = sig;
      this.renderSummary();
      this.emit("data");
    }
  },

  async refreshSky() {
    if (typeof State !== "undefined" && !State.isAdmin) return;
    try {
      this.sky = await api("/api/sky/status");
      this.skyErr = "";
    } catch (e) {
      this.skyErr = e.message || "облако недоступно";
    }
    this.skyAt = Date.now();
    this.checkData(true);
  },

  // ---- вкладка целиком ------------------------------------------------------------------
  open() {
    if (!this.mounted) this.mount();
    let sub = this.sub;
    try { sub = localStorage.getItem("bf.term.sub") || sub; } catch (e) {}
    this.showSub(this.SUBS.includes(sub) ? sub : "panel", true);
    this.refreshSky();
    this.poll();
  },

  mount() {
    this.mounted = true;
    const out = $("termOut");
    // обработчики на контейнере: в разметку события идентификаторы не попадают
    out.addEventListener("click", (ev) => {
      const btn = ev.target.closest("[data-act]"), card = ev.target.closest(".tev");
      if (btn && card) this.decide(card.dataset.id, btn.dataset.act === "approve");
    });
    out.addEventListener("toggle", (ev) => {      // toggle не всплывает — ловим на стадии перехвата
      const card = ev.target.closest && ev.target.closest(".tev");
      if (card && ev.target.matches("details.term-think")) this.expand.set(card.dataset.id, ev.target.open);
    }, true);
    $("tpTabs").addEventListener("click", (ev) => {
      const b = ev.target.closest("[data-sub]");
      if (b) this.showSub(b.dataset.sub);
    });
    $("tpLogSrc").addEventListener("click", (ev) => {
      const b = ev.target.closest("[data-src]");
      if (b) this.setLogSrc(b.dataset.src);
    });
    // модули объявлены через const — в window их нет, берём через typeof
    const mods = [["Syn", "synBox", () => typeof Syn !== "undefined" ? Syn : null], ["Con", "conBox", () => typeof Con !== "undefined" ? Con : null],
      ["Cloud", "tpCloud", () => typeof Cloud !== "undefined" ? Cloud : null],
      ["Dev", "tpDev", () => typeof Dev !== "undefined" ? Dev : null],
      ["Usage", "tpUsage", () => typeof Usage !== "undefined" ? Usage : null], ["McpPanel", "tpMcp", () => typeof McpPanel !== "undefined" ? McpPanel : null]];
    for (const [name, box, get] of mods) {
      const m = get();
      try { if (m && typeof m.mount === "function") m.mount($(box)); }
      catch (e) { console.error(name + ".mount", e); }
    }
    this.renderBar();
  },

  showSub(name, quiet) {
    if (!this.SUBS.includes(name)) return;
    this.sub = name;
    try { localStorage.setItem("bf.term.sub", name); } catch (e) {}
    document.querySelectorAll("#tpTabs [data-sub]").forEach(b => {
      b.classList.toggle("active", b.dataset.sub === name);
      b.setAttribute("aria-selected", String(b.dataset.sub === name));
    });
    const ids = { panel: "tpPanel", logs: "tpLogs", cloud: "tpCloud", dev: "tpDev", usage: "tpUsage", mcp: "tpMcp" };
    for (const [k, id] of Object.entries(ids)) { const el = $(id); if (el) el.classList.toggle("active", k === name); }
    if (name === "logs") { this.render(true); this.setLogSrc(this.logSrc); }
    else this.logLeave();
    this.emit("sub", name);
    if (!quiet && name === "cloud" && Date.now() - this.skyAt > 1500) this.refreshSky();
  },

  leave() {
    if (this.timer) { clearTimeout(this.timer); this.timer = null; }
    this.logLeave();
    this.emit("leave");
  },

  schedule() {
    if (this.timer) { clearTimeout(this.timer); this.timer = null; }
    if (UI.tab === "terminal") this.timer = setTimeout(() => this.poll(), document.hidden ? 4000 : 1000);
  },

  // ---- опрос: лента + облако + сверка модели ---------------------------------------------
  async poll() {
    if (UI.tab !== "terminal") { this.leave(); return; }
    if (this.busy) return;
    if (this.timer) { clearTimeout(this.timer); this.timer = null; }
    this.busy = true;
    try {
      const r = await api("/api/terminal?" + (this.cursor === null ? "limit=150" : "after=" + this.cursor));
      if (r.error) throw new Error(r.error);
      const first = this.cursor === null;
      this.cursor = r.cursor;
      this.execNodes = r.nodes || [];
      const fresh = [];
      for (const e of r.events || []) {
        if (!this.events.has(e.id)) this.order.push(e.id);
        this.events.set(e.id, e);
        fresh.push(e);
      }
      while (this.order.length > this.MAX) this.events.delete(this.order.shift());
      this.setStat("● live · " + this.order.length + " событий", "");
      this.renderBar();
      if (fresh.length || first) this.emit("feed", fresh);
      if ((fresh.length && !first) || !$("termOut").dataset.ready) { $("termOut").dataset.ready = "1"; if (this.sub === "logs") this.render(); }
    } catch (e) {
      this.setStat("ошибка опроса: " + (e.message || ""), "err");
    } finally {
      this.busy = false;
      if (Date.now() - this.skyAt > 4000 && !document.hidden) this.refreshSky();
      else this.checkData();
      this.schedule();
    }
  },

  setStat(text, cls) { const el = $("termStat"); if (el) { el.textContent = text; el.className = "small " + (cls === "err" ? "term-err" : "muted"); } },

  pendingCount() {
    let n = 0;
    for (const id of this.order) if ((this.events.get(id) || {}).status === "pending") n++;
    return n;
  },

  // Сводка в полосе вкладок: сколько узлов на связи и сколько команд ждут подтверждения.
  renderSummary() {
    const el = $("tpSummary"); if (!el) return;
    const ns = this.neurons();
    const loc = ns.filter(n => n.side === "local"), cl = ns.filter(n => n.side === "cloud");
    const live = (arr) => arr.filter(n => ["online", "ready"].includes(n.status)).length;
    const pend = this.pendingCount();
    el.innerHTML = `<span title="локальные узлы на связи / всего">🖥 ${live(loc)}/${loc.length}</span>` +
      `<span title="облачные нейросети готовы / всего">☁ ${live(cl)}/${cl.length}</span>` +
      (pend ? `<button class="tp-pend" data-sub="logs" title="Команды LLM ждут подтверждения — открыть ленту">⏳ ${pend}</button>` : "");
    const b = el.querySelector(".tp-pend");
    if (b) b.onclick = () => { this.showSub("logs"); this.setLogSrc("feed"); };
    const badge = $("tpLogsBadge");
    if (badge) { badge.textContent = pend ? String(pend) : ""; badge.style.display = pend ? "" : "none"; }
  },

  // ---- лента: фильтры ------------------------------------------------------------------
  renderBar() {
    const chip = (k, label) => `<span class="chip ${this.filters[k] ? "on" : "off"}" onclick="Term.toggleFilter('${k}')">${label}</span>`;
    $("termChips").innerHTML = chip("think", "💭 рассуждения") + chip("command", "⌨ команды") + chip("gui", "🖱 GUI") + chip("code", "🛠 код") + chip("answer", "💬 ответы");
    const nodes = new Map(), chats = new Map();
    for (const id of this.order) {
      const e = this.events.get(id);
      if (e.node_key) nodes.set(e.node_key, e.node_name || e.node_key);
      chats.set(e.thread_id, e.thread_title || "—");
    }
    const fill = (id, map, cur, all) => {
      const el = $(id); if (!el) return;
      const opts = `<option value="">${all}</option>` + [...map].map(([k, v]) => `<option value="${esc(k)}" ${k === cur ? "selected" : ""}>${esc(v)}</option>`).join("");
      if (el.dataset.sig !== opts) { el.innerHTML = opts; el.dataset.sig = opts; }
    };
    fill("termFilterNode", nodes, this.node, "все узлы");
    fill("termFilterChat", chats, this.chat, "все чаты");
    this.renderSummary();
  },

  toggleFilter(k) { this.filters[k] = !this.filters[k]; this.renderBar(); this.render(true); },
  setNode(v) { this.node = v; this.render(true); },
  setChat(v) { this.chat = v; this.render(true); },
  clear() { this.events.clear(); this.order = []; $("termOut").innerHTML = ""; this.renderBar(); },

  async decide(id, approve) {
    const e = this.events.get(id);
    try {
      if (e && e.code_session) await api("/api/code", { action: "approve", id: e.code_session, event_id: e.event_id, approve });   // команда агента в сессии кода
      else await api("/api/tools/approve", { call_id: id, approve });
      this.poll();
    }
    catch (e) { UI.toast(esc(e.message || "не удалось"), "err"); }
  },

  // ---- лента: отрисовка ----------------------------------------------------------------
  visible(e) {
    if (this.node && e.node_key !== this.node) return false;
    if (this.chat && e.thread_id !== this.chat) return false;
    if (e.kind === "think") return e.reasoning ? this.filters.think : this.filters.answer && !!e.content;
    return !!this.filters[e.kind];
  },

  head(e) {
    const who = e.origin === "manual" ? `✋ ${esc(e.by || "вы")}` : "🤖 LLM";
    const chat = e.thread_id ? ` · <span class="term-chat" title="чат">${esc(e.thread_title || "")}</span>` : "";
    return `<div class="term-head small muted"><span class="mono">${esc(fmtDate(e.ts))}</span> · ${who} · <b>${esc(e.node_name || e.node_key || "—")}</b>${chat}</div>`;
  },

  body(e) {
    if (e.kind === "think") {
      const live = e.status === "streaming";
      const open = this.expand.has(e.id) ? this.expand.get(e.id) : live;
      let h = "";
      if (e.reasoning && this.filters.think)
        h += `<details class="term-think" ${open ? "open" : ""}><summary>💭 рассуждения · ${e.reasoning.length} симв.${live ? ' <span class="term-live">● идёт</span>' : ""}</summary><pre class="term-pre">${esc(e.reasoning)}</pre></details>`;
      if (e.content && this.filters.answer) h += `<div class="term-ans">💬 ${esc(e.content)}</div>`;
      if (e.error) h += `<div class="term-err small">⚠ ${esc(e.error)}</div>`;
      return h;
    }
    if (e.kind === "code") {
      const st = e.status === "running" ? `<span class="term-live">● выполняется</span>` : `<span class="badge ${e.ok ? "ok" : "err"}">${e.ok ? "ok" : "ошибка"}</span>`;
      return `<div class="term-cmd">🛠 ${esc(e.summary || e.action)} ${st}</div>` + (e.status === "done" && !e.ok && e.output ? `<pre class="term-pre term-out">${esc(e.output)}</pre>` : "");
    }
    if (e.kind === "gui") {
      const st = e.status === "pending" ? this.approve(e) : e.status === "running" ? `<span class="term-live">● выполняется</span>` : e.denied ? `<span class="badge err">отклонено</span>` : `<span class="badge ${e.ok ? "ok" : "err"}">${e.ok ? "ok" : "ошибка"}</span>`;
      return `<div class="term-cmd">🖱 ${esc(e.summary || e.action)} ${st}</div>` + (e.status === "done" && !e.ok && e.output ? `<pre class="term-pre term-out">${esc(e.output)}</pre>` : "");
    }
    // команда
    const ps = this.SHELLS[e.shell] || "$";
    let h = `<div class="term-cmd"><span class="term-prompt">${esc(ps)}&gt;</span> ${esc(e.command)}</div>`;
    if (e.status === "pending") {
      // Кнопки над командой и закреплены: при любой её длине они рядом с началом, а не там, куда команда их отодвинула.
      const lines = Number(e.lines) || String(e.command || "").split("\n").length;
      return `<div class="term-wait">${lines > 1 ? `<div class="small muted">Строк в команде: ${lines}</div>` : ""}${this.approve(e)}</div>` + h;
    }
    if (e.status === "running") h += `<div class="small"><span class="term-live">● выполняется…</span></div>`;
    else {
      if (e.output) h += `<pre class="term-pre term-out">${esc(e.output)}</pre>`;
      const code = e.exit_code == null ? "" : e.exit_code;
      h += `<div class="term-foot small">${e.denied ? '<span class="badge err">отклонено</span>' : `<span class="badge ${e.ok ? "ok" : "err"}">${e.ok ? "ok" : "ошибка"} · код ${esc(code)}</span>`}` +
        `${e.timed_out ? ' <span class="badge warn">таймаут</span>' : ""} <span class="muted">${esc(fmtMs(e.duration_ms))}</span></div>`;
    }
    return h;
  },

  approve(e) {
    // подтверждает только супер-админ (/api/tools/approve и approve «Кода» — SUPER_ADMIN): admin кнопок не видит
    if (!this.isSuper()) return `<div class="term-approve small"><span class="badge warn">ждёт подтверждения супер-админа</span></div>`;
    return `<div class="term-approve small"><span class="badge warn">ждёт подтверждения</span> ` +
      `<button class="btn sm primary" data-act="approve">Выполнить</button> ` +
      `<button class="btn sm" data-act="deny">Отклонить</button></div>`;
  },

  sig(e) { return [e.status, e.ok, e.exit_code, (e.reasoning || "").length, (e.content || "").length, (e.output || "").length, this.expand.get(e.id)].join("|"); },

  render(force) {
    const out = $("termOut");
    if (!out) return;
    const near = out.scrollHeight - out.scrollTop - out.clientHeight < 80;
    const have = new Map([...out.children].map(el => [el.dataset.id, el]));
    let prev = null;
    for (const id of this.order) {
      const e = this.events.get(id);
      let el = have.get(id);
      const show = this.visible(e);
      if (!show) { if (el) el.remove(); continue; }
      const sig = this.sig(e) + "|" + JSON.stringify(this.filters);
      if (!el) {
        el = document.createElement("div");
        el.dataset.id = id;
        out.insertBefore(el, prev ? prev.nextSibling : out.firstChild);
      }
      if (force || el.dataset.sig !== sig) {
        el.className = "tev " + e.kind + (e.status === "pending" ? " pending" : "");
        el.innerHTML = this.head(e) + this.body(e);
        el.dataset.sig = sig;
      }
      prev = el;
    }
    const hint = out.querySelector(".term-empty");
    if (!out.querySelector(".tev")) {
      if (!hint) {
        const d = document.createElement("div");
        d.className = "term-empty muted small";
        d.textContent = "Пока пусто. Рассуждения и команды LLM появятся здесь, когда модель начнёт отвечать в любом чате; команду на узле можно выполнить в консоли — режим «Shell» на вкладке «Панель».";
        out.appendChild(d);
      }
    } else if (hint) hint.remove();
    if ($("termAuto").checked && near) {
      // Команда выше ленты читается с начала: автопрокрутка к концу оставила бы её первую строку за экраном.
      const tall = [...out.querySelectorAll(".tev.pending")].find(el => el.offsetHeight > out.clientHeight);
      out.scrollTop = tall ? out.scrollTop + tall.getBoundingClientRect().top - out.getBoundingClientRect().top : out.scrollHeight;
    }
  },

  // ---- «Логи»: лента LLM, журнал безопасности, hub.log, hub_control.log ------------------
  setLogSrc(src) {
    const superOnly = { security: 1, hub: 1, control: 1 };
    if (superOnly[src] && !this.isSuper()) src = "feed";
    this.logSrc = src;
    document.querySelectorAll("#tpLogSrc [data-src]").forEach(b => b.classList.toggle("active", b.dataset.src === src));
    $("tpLogFeed").style.display = src === "feed" ? "" : "none";
    $("tpLogFile").style.display = src === "feed" ? "none" : "";
    this.logLeave();
    if (src === "feed") { this.render(true); return; }
    this.renderLogFile();
    this.logPoll();
  },

  logLeave() { if (this.logTimer) { clearTimeout(this.logTimer); this.logTimer = null; } },

  async logPoll() {
    const src = this.logSrc;
    if (UI.tab !== "terminal" || this.sub !== "logs" || src === "feed") { this.logLeave(); return; }
    if (this.logBusy) { this.logAgain = true; return; }   // источник сменили во время запроса — дочитаем после
    this.logLeave();
    this.logBusy = true;
    this.logAgain = false;
    try {
      if (src === "security") {
        const st = this.log.security;
        const first = st.cursor === null;
        // при первом открытии берём последние события целиком, дальше — по курсору
        const r = first ? await api("/api/security/audit", { limit: 200 }) : await api("/api/logs", { after: st.cursor });
        if (first) {
          st.rows = (r.events || r.entries || []).slice(0, 400);
          const c = await api("/api/logs", { after: null });
          st.cursor = c.cursor;
        } else {
          st.cursor = r.cursor;
          for (const e of r.events || []) st.rows.unshift(e);
          if (st.rows.length > 600) st.rows.length = 600;
        }
      } else {
        const st = this.log[src];
        // offset в ответе — следующее значение after; rotated — файл начат заново
        const r = await api("/api/hublog?src=" + src + (st.offset === null ? "" : "&after=" + st.offset));
        if (r.rotated) st.text = "";
        st.text = (st.text + (r.text || "")).slice(-400000);
        st.offset = r.offset || 0;
        st.size = r.size;
      }
      if (this.logSrc === src) this.renderLogFile();
    } catch (e) {
      const box = $("tpLogStat"); if (box) box.textContent = "ошибка: " + (e.message || "");
    } finally {
      this.logBusy = false;
      if (this.logAgain || this.logSrc !== src) { this.logAgain = false; if (UI.tab === "terminal" && this.sub === "logs") this.logPoll(); }
      else if (UI.tab === "terminal" && this.sub === "logs" && this.logSrc === src && $("tpLogAuto").checked)
        this.logTimer = setTimeout(() => this.logPoll(), document.hidden ? 8000 : 3000);
    }
  },

  renderLogFile() {
    const box = $("tpLogBody"), stat = $("tpLogStat");
    if (!box) return;
    const src = this.logSrc;
    const near = box.scrollHeight - box.scrollTop - box.clientHeight < 80;
    if (src === "security") {
      const rows = this.log.security.rows;
      const rowHtml = typeof Logs !== "undefined" && Logs.rowHtml ? (e) => Logs.rowHtml(e)
        : (e) => `<div class="log-row"><span class="log-time mono small">${esc(fmtDate(e.ts))}</span><div class="log-main"><div class="log-label">${esc(e.event)}</div><div class="log-det small muted mono">${esc(e.detail || "")}</div></div></div>`;
      box.className = "tp-logbody logs-list";
      box.innerHTML = rows.length ? rows.map(rowHtml).join("") : `<div class="muted small" style="padding:14px">Журнал пуст.</div>`;
      if (stat) stat.textContent = rows.length + " событий · новые сверху";
      return;
    }
    const st = this.log[src];
    box.className = "tp-logbody tp-logtext mono";
    box.innerHTML = st.text ? `<pre>${esc(st.text)}</pre>` : `<div class="muted small" style="padding:14px">${src === "hub" ? "hub.log пуст или ещё не создан (его пишет launch_hub.ps1)." : "hub_control.log пуст: перезапусков и остановок ещё не было."}</div>`;
    if (stat) stat.textContent = st.size != null ? `${(st.size / 1024).toFixed(1)} КБ · секреты скрыты` : "";
    if ($("tpLogAuto").checked && (near || !box.dataset.seen)) { box.scrollTop = box.scrollHeight; box.dataset.seen = "1"; }
  },

  logReload() {
    const src = this.logSrc;
    if (src === "security") this.log.security = { cursor: null, rows: [] };
    else if (this.log[src]) this.log[src] = { offset: null, text: "" };
    if (src !== "feed") { const b = $("tpLogBody"); if (b) delete b.dataset.seen; this.renderLogFile(); this.logPoll(); }
  },
};
