/* BlackFox AI Workstation — оболочка интерфейса v3.

   Навигация (рейл с группами разделов), заголовок страницы, живая карта
   кластера (мини — в полосе узлов чата, большая — на вкладке «Узлы») и
   палитра команд Ctrl+K. Логику приложения не меняет: только оборачивает
   UI.showTab / UI.applyAdmin / Nodes.renderClusterPill, как mobile.js.   */
"use strict";

const Shell = {
  TITLES: {
    builder: ["Конструктор", "страницы и графы функций"],
    tasks: ["Задачи", "личные задачи, очередь и результаты"],
    config: ["Настройки хаба", "глобальная конфигурация · Админ"],
    chat: ["Чат", "разговор с узлами кластера"],
    aichat: ["Чат ИИ", "облачные и локальные модели · браузер · артефакты"],
    orch: ["Оркестратор", "шаблоны многомодельной работы · кооперация · аудит · рекомендации"],
    lab: ["test-lab", "тот же чат, узлы обмениваются замечаниями через AML"],
    telemetry: ["Узлы", "карта кластера и телеметрия"],
    models: ["Модели", "модели на узлах кластера"],
    prompts: ["Промпт-роли", "системные промпты узлов"],
    legion: ["Легион", "команда моделей и результаты задачи"],
    cog: ["Сеть", "функциональная сеть: микрозадачи и взаимная проверка"],
    sky: ["Sky Support", "облачные агенты в помощь кластеру"],
    agents: ["Агентные системы", "каталог агентов кластера и их интерактивные панели"],
    neurolab: ["NeuroLaB", "доска агентов, почта, запуски"],
    terminal: ["Терминал", "панель MCP-сервера: схема сети, консоль, логи, подключения"],
    logs: ["Логи", "лента действий и системных событий"],
    admin: ["Админ", "карта сети, подключение устройств, команды узлам"],
    users: ["Пользователи", "подключённые устройства и профиль"],
    accounts: ["Учётные записи", "приглашения, роли, права и логи пользователей"],
    "account-access": ["Доступные функции", ""],
    settings: ["Настройки", "личный интерфейс и память"],
    atlases: ["Атласы", "библиотека интерактивных учебников проекта"],
    help: ["Справка", "как устроен кластер"],
  },
  mapSig: {},

  init() {
    try { if (localStorage.getItem("bf.rail") === "mini") $("app").classList.add("rail-mini"); } catch (e) {}
    const wrap = (obj, name, after) => {
      if (!obj || typeof obj[name] !== "function") return;
      const orig = obj[name];
      obj[name] = function (...a) { const r = orig.apply(this, a); try { after.apply(Shell, [r, ...a]); } catch (e) { console.warn("Shell hook " + name, e); } return r; };
    };
    wrap(UI, "showTab", (r, name) => this.setView(name));
    wrap(UI, "applyAdmin", () => this.syncGroups());
    wrap(Nodes, "renderClusterPill", () => { this.syncGroups(); this.renderMaps(); });

    const strip = $("nodesStrip");
    if (strip && !$("synMini")) {
      const mini = document.createElement("div");
      mini.className = "syn-mini"; mini.id = "synMini"; mini.title = "Карта кластера — открыть «Узлы»";
      mini.onclick = (e) => { if (!e.target.closest("g[data-nk]") || !State.isAdmin) UI.showTab("telemetry"); };
      strip.prepend(mini);
    }
    document.addEventListener("keydown", (e) => {
      if ((e.ctrlKey || e.metaKey) && !e.altKey && e.code === "KeyK") { e.preventDefault(); this.palette(); }
    });
    this.setView(UI.tab);
  },

  setView(name) {
    if(name === "neurolab") name = "tasks";
    const view = name === "lab" ? "chat" : name;
    $("app").dataset.view = view;
    const t = this.TITLES[name] || [name, ""];
    $("pageTitle").textContent = t[0];
    $("pageSub").textContent = t[1];
    if (view === "telemetry") { this.mapSig.telMap = ""; this.renderMaps(); }
  },

  toggleRail() {
    const mini = $("app").classList.toggle("rail-mini");
    try { localStorage.setItem("bf.rail", mini ? "mini" : "full"); } catch (e) {}
  },

  // группа рейла без доступных разделов (например, «Лаборатория» у обычного пользователя) не показывается
  syncGroups() {
    document.querySelectorAll(".rail-group").forEach(g => {
      const any = [...g.querySelectorAll(".tab")].some(b => b.style.display !== "none");
      g.style.display = any ? "" : "none";
    });
  },

  // ---- карта кластера ------------------------------------------------------
  /** Узлы, которые сейчас работают над задачей: одиночный режим — целевой узел, остальные режимы — все включённые онлайн-узлы. */
  busyKeys() {
    const s = new Set();
    (State.active || []).forEach(a => {
      if (!a.mode || a.mode === "single") { if (a.target_node) s.add(a.target_node); }
      else State.nodeList().forEach(n => { if (n.enabled && n.status === "online") s.add(n.key); });
    });
    return s;
  },

  renderMaps() {
    const busy = this.busyKeys();
    const mini = $("synMini");
    if (mini && !$("app").classList.contains("hide-strip")) this.drawMap(mini, "mini", { w: 132, h: 70, labels: false }, busy);
    const big = $("telMap");
    if (big && UI.tab === "telemetry") this.drawMap(big, "telMap", { w: 860, h: 300, labels: true }, busy);
    const note = $("telMapNote");
    if (note) {
      const ns = State.nodeList(), on = ns.filter(n => n.status === "online").length;
      note.textContent = `${on} из ${ns.length} в сети` + (busy.size ? ` · работают: ${busy.size}` : "");
    }
  },

  drawMap(box, id, o, busy) {
    const ns = State.nodeList();
    // перерисовываем только при смене состава/состояний, чтобы не сбивать анимацию; задержка обновляется на месте
    const sig = ns.map(n => [n.key, n.status, n.pc_online, n.enabled, busy.has(n.key), n.color, n.name, o.labels ? n.model : ""].join("|")).join(";");
    if (this.mapSig[id] !== sig || !box.firstElementChild) {
      this.mapSig[id] = sig;
      box.innerHTML = this.mapSvg(ns, o, busy);
      box.querySelectorAll("g[data-nk]").forEach(g => {
        g.onclick = (e) => { e.stopPropagation(); if (State.isAdmin) Nodes.menu(g.dataset.nk); else UI.showTab("telemetry"); };
      });
    }
    if (o.labels) ns.forEach(n => {
      const t = box.querySelector(`text[data-lat="${n.key}"]`);
      if (t) t.textContent = this.latText(n);
    });
  },

  latText(n) { return n.status === "online" ? `${esc(String(n.latency_ms))} мс` : n.status === "offline" ? nodeOff(n) : n.status === "loading" ? "загрузка модели" : "…"; },

  mapSvg(ns, o, busy) {
    const { w, h } = o, cx = w / 2, cy = h / 2;
    const big = o.labels;
    const rx = big ? w * 0.36 : w / 2 - 12, ry = big ? h * 0.32 : h / 2 - 10;
    const rNode = big ? 13 : 5, rHub = big ? 20 : 8;
    const pts = ns.map((n, i) => {
      const a = -Math.PI / 2 + (i / Math.max(ns.length, 1)) * Math.PI * 2 + (ns.length === 2 ? Math.PI / 2 : 0);
      return { n, x: cx + rx * Math.cos(a), y: cy + ry * Math.sin(a) };
    });
    const links = pts.map(({ n, x, y }) => {
      // лёгкий изгиб «аксона»: контрольная точка смещена перпендикулярно связи
      const mx = (cx + x) / 2, my = (cy + y) / 2, dx = x - cx, dy = y - cy, len = Math.hypot(dx, dy) || 1;
      const k = big ? 18 : 6, qx = mx - (dy / len) * k, qy = my + (dx / len) * k;
      const cls = busy.has(n.key) ? "lk flow" : n.status === "online" && n.enabled ? "lk on" : "lk";
      return `<path class="${cls}" style="--nc:${esc(n.color || "")}" d="M${cx.toFixed(1)} ${cy.toFixed(1)} Q${qx.toFixed(1)} ${qy.toFixed(1)} ${x.toFixed(1)} ${y.toFixed(1)}"/>`;
    }).join("");
    const nodes = pts.map(({ n, x, y }) => {
      const st = n.status === "online" ? "on" : "off";
      const cls = [st, busy.has(n.key) ? "busy" : "", n.enabled ? "" : "disabled"].join(" ");
      const label = big ? `<text x="${x.toFixed(1)}" y="${(y + rNode + 16).toFixed(1)}" text-anchor="middle">${esc(n.name)}</text>
        <text class="sub" x="${x.toFixed(1)}" y="${(y + rNode + 29).toFixed(1)}" text-anchor="middle">${esc(this.short(n.model, 28))}</text>
        <text class="sub" data-lat="${esc(n.key)}" x="${x.toFixed(1)}" y="${(y + rNode + 41).toFixed(1)}" text-anchor="middle">${this.latText(n)}</text>` : "";
      return `<g data-nk="${esc(n.key)}" class="${cls}" style="--nc:${esc(n.color || "")}">
        <title>${esc(n.name)} · ${esc(n.status || "")}${busy.has(n.key) ? " · работает" : ""}${n.enabled ? "" : " · отключён"}</title>
        <circle class="halo" cx="${x.toFixed(1)}" cy="${y.toFixed(1)}" r="${rNode}"/>
        <circle class="nd" cx="${x.toFixed(1)}" cy="${y.toFixed(1)}" r="${rNode}"/>
        <circle class="nd-core" cx="${x.toFixed(1)}" cy="${y.toFixed(1)}" r="${(rNode * 0.4).toFixed(1)}"/>${label}</g>`;
    }).join("");
    const hubLabel = big ? `<text x="${cx}" y="${cy + rHub + 16}" text-anchor="middle">Хаб</text>` : "";
    return `<svg class="synmap" viewBox="0 0 ${w} ${h}" preserveAspectRatio="xMidYMid meet">${links}
      <circle class="hub" cx="${cx}" cy="${cy}" r="${rHub}"/><circle class="hub-core" cx="${cx}" cy="${cy}" r="${(rHub * 0.42).toFixed(1)}"/>${hubLabel}${nodes}</svg>`;
  },

  short(s, n) { s = String(s || ""); return s.length > n ? s.slice(0, n - 1) + "…" : s; },

  // ---- палитра команд (Ctrl+K) ----------------------------------------------
  pal: null, items: [], sel: 0,

  palette() {
    if (!this.pal) {
      const w = document.createElement("div");
      w.className = "pal-wrap"; w.id = "palWrap";
      w.innerHTML = `<div class="pal" role="dialog" aria-label="Палитра команд">
        <div class="pal-in"><svg class="ic"><use href="#i-search"/></svg><input id="palInput" type="text" autocomplete="off" spellcheck="false" placeholder="Раздел, ветка, узел или команда…"><span class="kbd">Esc</span></div>
        <div class="pal-list" id="palList"></div>
        <div class="pal-foot"><span><span class="kbd">↑</span> <span class="kbd">↓</span> выбор</span><span><span class="kbd">Enter</span> открыть</span><span><span class="kbd">Ctrl K</span> палитра</span></div></div>`;
      w.addEventListener("mousedown", (e) => { if (e.target === w) this.closePalette(); });
      document.body.appendChild(w);
      const inp = $("palInput");
      inp.addEventListener("input", () => { this.sel = 0; this.renderPalette(); });
      inp.addEventListener("keydown", (e) => {
        if (e.key === "ArrowDown") { e.preventDefault(); this.moveSel(1); }
        else if (e.key === "ArrowUp") { e.preventDefault(); this.moveSel(-1); }
        else if (e.key === "Enter") { e.preventDefault(); this.runSel(); }
        else if (e.key === "Escape") { e.preventDefault(); e.stopPropagation(); this.closePalette(); }
      });
      this.pal = w;
    }
    if (this.pal.classList.contains("open")) { this.closePalette(); return; }
    this.items = this.collect();
    this.sel = 0;
    $("palInput").value = "";
    this.pal.classList.add("open");
    this.renderPalette();
    $("palInput").focus();
  },

  closePalette() { if (this.pal) this.pal.classList.remove("open"); },

  collect() {
    const it = [];
    const svg = (id) => `<svg class="ic"><use href="#${id}"/></svg>`;
    document.querySelectorAll(".rail .tab[data-tab]").forEach(b => {
      if (b.style.display === "none") return;
      const tab = b.dataset.tab, use = b.querySelector("use");
      it.push({ sec: "Разделы", ic: use ? svg(use.getAttribute("href").slice(1)) : "•", t: b.querySelector(".tl")?.textContent || tab,
        s: (this.TITLES[tab] || [])[1] || "", run: () => UI.showTab(tab) });
    });
    const act = (ic, t, s, run) => it.push({ sec: "Команды", ic: svg(ic), t, s, run });
    act("i-plus", "Новый личный чат", "ветка с моделью, видна только вам", () => { UI.showTab("chat"); Threads.create(); });
    act("i-room", "Новая комната", "общая переписка пользователей", () => { UI.showTab("chat"); Threads.createRoom(); });
    UI.THEMES.forEach(([id, name]) => act(id === "light" ? "i-sun" : "i-moon", `Тема: ${name}`, id === document.documentElement.dataset.theme ? "включена сейчас" : "", () => UI.setTheme(id)));
    act("i-chev", "Свернуть / развернуть навигацию", "", () => this.toggleRail());
    act("i-panel", "Панель веток", "показать или скрыть", () => { if (UI.tab !== "chat" && UI.tab !== "lab") UI.showTab("chat"); UI.toggleSidebar(); });
    act("i-globe", "Скопировать адрес хаба", "для подключения через Tailscale", () => UI.copyTunnel());
    State.nodeList().forEach(n => it.push({ sec: "Узлы", ic: `<span class="dot ${n.status === "online" ? "online" : n.status === "offline" ? "offline" : "unknown"}"></span>`,
      t: n.name, s: `${n.model || ""} · ${this.latText(n)}`, run: () => { if (State.isAdmin) Nodes.menu(n.key); else UI.showTab("telemetry"); } }));
    [...State.threads].sort((a, b) => String(b.updated_at || "").localeCompare(String(a.updated_at || ""))).forEach(t => it.push({
      sec: "Ветки", ic: t.lab ? svg("i-flask") : t.visibility === "shared" ? svg("i-room") : svg("i-chat"),
      t: t.title || "Без названия", s: (t.lab ? "test-lab · " : "") + (t.preview || ""),
      run: () => { UI.showTab(t.lab ? "lab" : "chat"); Threads.select(t.id); } }));
    return it;
  },

  filtered() {
    const q = ($("palInput").value || "").toLowerCase().trim();
    if (!q) return this.items.filter(i => i.sec !== "Ветки").concat(this.items.filter(i => i.sec === "Ветки").slice(0, 8));
    const words = q.split(/\s+/);
    return this.items.filter(i => { const hay = (i.t + " " + i.s + " " + i.sec).toLowerCase(); return words.every(w => hay.includes(w)); }).slice(0, 60);
  },

  renderPalette() {
    const list = $("palList"), arr = this.filtered();
    this.shown = arr;
    if (!arr.length) { list.innerHTML = `<div class="pal-empty">Ничего не найдено</div>`; return; }
    let sec = "", html = "";
    arr.forEach((i, k) => {
      if (i.sec !== sec) { sec = i.sec; html += `<div class="pal-sec">${esc(sec)}</div>`; }
      html += `<div class="pal-item${k === this.sel ? " sel" : ""}" data-k="${k}"><span class="pi-ic">${i.ic}</span><span class="pi-t">${esc(i.t)}</span><span class="pi-s">${esc(i.s)}</span></div>`;
    });
    list.innerHTML = html;
    list.querySelectorAll(".pal-item").forEach(el => {
      el.onmousemove = () => { const k = +el.dataset.k; if (k !== this.sel) { this.sel = k; this.markSel(); } };
      el.onclick = () => { this.sel = +el.dataset.k; this.runSel(); };
    });
  },

  markSel() {
    $("palList").querySelectorAll(".pal-item").forEach(el => el.classList.toggle("sel", +el.dataset.k === this.sel));
    const cur = $("palList").querySelector(".pal-item.sel"); if (cur) cur.scrollIntoView({ block: "nearest" });
  },

  moveSel(d) { const n = (this.shown || []).length; if (!n) return; this.sel = (this.sel + d + n) % n; this.markSel(); },

  runSel() {
    const i = (this.shown || [])[this.sel]; if (!i) return;
    this.closePalette();
    try { i.run(); } catch (e) { console.error(e); }
  },
};

window.addEventListener("DOMContentLoaded", () => Shell.init());
