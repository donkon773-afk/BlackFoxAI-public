/* BlackFox AI Workstation — вкладка «Агентные системы».

   Каталог агентов хаба: agent_systems/registry.json, отдаёт POST /api/agents {action: "list"}.
   Записи двух типов. «Панель» — свой агент со своей интерактивной страницей web/agents/<id>/index.html:
   она открывается здесь во фрейме с того же адреса и зовёт хаб через api() этого окна (вход, CSRF и
   повторный пароль — общие). «Ссылка» — агент, который уже живёт в хабе на своей вкладке (Sky, Студия,
   функциональная сеть…): карточка ведёт туда. Новый агент появляется здесь, как только его внесли
   в каталог (docs/AGENT_SYSTEMS.md). Скрытой вкладке страница агента не опрашивает хаб: ей уходит
   сообщение bf-agent-visibility.                                                                    */
"use strict";

const AgentSys = {
  list: null,
  cur: "",
  error: "",
  filter: "all",
  shown: false,

  KIND: { optimizer: "оптимизатор", team: "команда моделей", coder: "кодер", router: "маршрутизатор", network: "сеть моделей",
          cloud: "облачные агенты", executor: "исполнитель", security: "безопасность", developer: "разработчик", "skill-agent": "агент-скилл" },
  STATUS: { active: ["работает", "ok"], draft: ["черновик", "warn"], experimental: ["эксперимент", "warn"], paused: ["на паузе", "muted"] },
  TAB_TITLE: { terminal: "Терминал", sky: "Sky", cog: "Сеть", chat: "Чат", lab: "Лаборатория", telemetry: "Узлы", models: "Модели", aichat: "Чат ИИ" },

  // обложки карточек: символ вида агента, цвета — от акцента карточки (--ac) и темы хаба (классы обложек «Атласов»)
  cover(kind) {
    const nodes = (pts, hot) => pts.map(([x, y], i) => `<circle class="cv-n${hot.includes(i) ? " hot" : ""}" cx="${x}" cy="${y}" r="8"/>`).join("");
    const lines = (pairs) => pairs.map(([[a, b], [c, d]]) => `<line class="cv-l" x1="${a}" y1="${b}" x2="${c}" y2="${d}"/>`).join("");
    const svg = {
      optimizer: () => {
        const bars = [[70, .45], [120, .8], [170, .3], [220, .62]];
        return bars.map(([x, p], i) => `<rect class="cv-bg" x="${x}" y="30" width="26" height="90" rx="6"/><rect class="cv-bar${i === 1 ? " hot" : ""}" x="${x}" y="${30 + 90 * (1 - p)}" width="26" height="${90 * p}" rx="6"/>`).join("")
          + `<path class="cv-l" d="M60 128 Q160 92 262 112"/>`;
      },
      team: () => { const p = [[160, 32], [92, 108], [228, 108]]; return lines([[p[0], p[1]], [p[0], p[2]], [p[1], p[2]]]) + nodes(p, [0]); },
      coder: () => `<text class="cv-br" x="70" y="98">&lt;</text><text class="cv-br" x="224" y="98">&gt;</text>`
        + [44, 66, 88, 110].map((y, i) => `<rect class="cv-${i === 1 ? "bar hot" : "bg"}" x="${112 + (i % 2) * 14}" y="${y}" width="${88 - (i % 3) * 18}" height="9" rx="4"/>`).join(""),
      router: () => { const p = [[70, 75], [160, 75], [250, 35], [250, 115]]; return lines([[p[0], p[1]], [p[1], p[2]], [p[1], p[3]]]) + nodes(p, [1, 2]); },
      network: () => {
        const p = [[60, 40], [60, 110], [150, 30], [150, 75], [150, 120], [250, 55], [250, 100]];
        return lines([[p[0], p[2]], [p[0], p[3]], [p[1], p[3]], [p[1], p[4]], [p[2], p[5]], [p[3], p[5]], [p[3], p[6]], [p[4], p[6]]]) + nodes(p, [3, 5]);
      },
      cloud: () => `<path class="cv-hub" d="M100 98 a28 28 0 0 1 10-52 a38 38 0 0 1 72-6 a30 30 0 0 1 38 58 z"/>`
        + lines([[[130, 104], [118, 132]], [[160, 104], [160, 134]], [[190, 104], [202, 132]]]) + nodes([[118, 132], [160, 134], [202, 132]], [1]),
      executor: () => `<rect class="cv-box" x="70" y="34" width="180" height="88" rx="8"/><text class="cv-t" x="88" y="70">$ run</text>`
        + `<rect class="cv-bar hot" x="88" y="84" width="96" height="10" rx="5"/><circle class="cv-n hot" cx="226" cy="58" r="7"/>`,
      // агент-скилл: инструкция и справочники, а модель подставляется любая
      "skill-agent": () => `<rect class="cv-box" x="96" y="28" width="76" height="96" rx="8"/>`
        + [46, 62, 78, 94].map((y, i) => `<rect class="cv-${i ? "bg" : "bar hot"}" x="108" y="${y}" width="${52 - (i % 2) * 14}" height="7" rx="3"/>`).join("")
        + lines([[[172, 76], [214, 44]], [[172, 76], [214, 76]], [[172, 76], [214, 108]]]) + nodes([[222, 44], [222, 76], [222, 108]], [1]),
    }[kind];
    return `<svg viewBox="0 0 320 150" aria-hidden="true">${svg ? svg() : nodes([[160, 75]], [0])}</svg>`;
  },

  // иллюстрация агента-скилла (web/agent_art.js); у прочих агентов — обложка по виду
  art(a) {
    const pic = a.skill && typeof AgentArt !== "undefined" ? AgentArt[a.skill] : null;
    return pic ? `<div class="ag-art">${pic.svg}</div>` : "";
  },

  async open() {
    this.shown = true;
    if (!this.list || this.readOnly === State.isAdmin) await this.load();
    let last = "";
    try { last = localStorage.getItem("bf.agentsys") || ""; } catch (e) {}
    const a = last && this.find(last);
    if (!this.readOnly && a && a.type !== "link" && a.available) this.read(last, true); else this.renderList();
  },

  leave() { this.shown = false; this.postVisible(false); },

  async load() {
    try {
      const r = await api("/api/agents", { action: "list" });
      this.readOnly = r.read_only === true;
      this.list = Array.isArray(r.agents) ? r.agents : [];
      this.error = "";
    } catch (e) {
      this.list = null;
      this.error = e.message;
    }
  },

  find(id) { return (this.list || []).find(a => a.id === id); },

  fmtDate(iso) { if (!iso) return "—"; const [y, m, d] = String(iso).slice(0, 10).split("-"); return `${d}.${m}.${y}`; },

  setFilter(f) { this.filter = f; this.renderList(); },
  // разделы каталога: агенты для чата (свои панели чата у агентов-скиллов), прочие панели, агенты на вкладках хаба
  group(a) { return a.kind === "skill-agent" ? "skill" : a.type !== "link" ? "panel" : "link"; },

  card(a) {
    const link = a.type === "link";
    const [stText, stCls] = this.STATUS[a.status] || [a.status || "", "muted"];
    const where = link ? (a.open?.hint || this.TAB_TITLE[a.open?.tab] || a.open?.tab || "") : "";
    const action = this.readOnly ? "" : link
      ? `<button class="btn" onclick="AgentSys.go(${jsArg(a.id)})" title="Агент работает на своей вкладке хаба">Перейти: ${esc(where)}</button>`
      : a.available
        ? `<button class="btn primary" onclick="AgentSys.read(${jsArg(a.id)})">Открыть панель</button>`
        : `<button class="btn" disabled title="${esc(a.problem || "")}">Недоступен</button>`;
    return `
      <article class="atlas-card agent-card${a.available ? "" : " off"}" style="--ac:${esc(a.accent || "var(--accent)")}" tabindex="0"
        onclick="AgentSys.activate(${jsArg(a.id)})" onkeydown="if(event.key==='Enter'){AgentSys.activate(${jsArg(a.id)})}">
        <div class="atlas-cover">${this.art(a) || this.cover(a.kind)}</div>
        <div class="atlas-body">
          <div class="agent-badges">
            <span class="agent-chip ${link ? "link" : "panel"}">${link ? "во вкладке хаба" : "своя панель"}</span>
            ${a.kind ? `<span class="agent-chip">${esc(this.KIND[a.kind] || a.kind)}</span>` : ""}
            ${stText ? `<span class="agent-chip st-${esc(stCls)}">${esc(stText)}</span>` : ""}
          </div>
          <div class="atlas-sub">${esc(a.subtitle || "")}</div>
          <h3>${esc(a.title)}</h3>
          <p>${esc(a.about || "")}</p>
          ${(a.tags || []).length ? `<div class="agent-tags">${a.tags.map(t => `<span>#${esc(t)}</span>`).join("")}</div>` : ""}
          <div class="atlas-meta">
            <span title="Когда агент появился в хабе">с ${esc(this.fmtDate(a.added))}</span>
            ${a.author ? `<span title="Кто написал агента">автор: ${esc(a.author)}</span>` : ""}
            ${a.source ? `<span class="agent-src" title="${esc(a.source)}">${esc(a.source.split(/[ ,]/)[0])}</span>` : ""}
          </div>
          ${!a.available && a.problem ? `<div class="agent-problem">${esc(a.problem)}</div>` : ""}
          ${action ? `<div class="atlas-actions" onclick="event.stopPropagation()">${action}</div>` : ""}
        </div>
      </article>`;
  },

  renderList() {
    this.cur = "";
    this.postVisible(false);
    try { localStorage.setItem("bf.agentsys", ""); } catch (e) {}
    const box = $("agentsWrap");
    $("view-agents").classList.remove("reading");
    if (!this.list) {
      box.innerHTML = `<div class="empty"><div class="t">Каталог агентов не загрузился</div>
        <div class="muted small" style="margin-top:8px">${esc(this.error || "")}</div>
        <button class="btn" style="margin-top:12px" onclick="AgentSys.reload()">↻ Проверить снова</button></div>`;
      return;
    }
    const panels = this.list.filter(a => this.group(a) === "panel").length;
    const skills = this.list.filter(a => a.kind === "skill-agent").length;
    const group = this.group;
    const shown = this.list.filter(a => this.filter === "all" || group(a) === this.filter);
    const seg = [["all", `Все · ${this.list.length}`], ["panel", `Свои панели · ${panels}`], ["skill", `Агенты для чата · ${skills}`], ["link", `Во вкладках хаба · ${this.list.filter(a => this.group(a) === "link").length}`]]
      .map(([k, t]) => `<button class="${this.filter === k ? "active" : ""}" onclick="AgentSys.setFilter(${jsArg(k)})">${esc(t)}</button>`).join("");
    box.innerHTML = `<div class="atlas-lib">
      <div class="atlas-hero">
        <div><h2>Агентные системы</h2>
        <div class="muted">Откройте карточку агента, чтобы посмотреть его возможности.</div></div>
        <div class="seg mini">${seg}</div>
      </div>
      <div class="atlas-grid">${shown.map(a => this.card(a)).join("") || `<div class="muted">В этом разделе пока нет агентов.</div>`}</div>
    </div>`;
  },

  activate(id) { if (this.readOnly) return; const a = this.find(id); if (!a) return; if (a.type === "link") this.go(id); else if (a.available) this.read(id); },

  go(id) {
    const a = this.find(id); if (!a || a.type !== "link") return;
    UI.showTab(a.open.tab);
    if (a.open.hint) UI.toast?.(esc(a.title) + ": " + esc(a.open.hint));
  },

  read(id, silent) {
    const a = this.find(id);
    if (!a || a.type === "link" || !a.available) return this.renderList();
    this.cur = id;
    try { localStorage.setItem("bf.agentsys", id); } catch (e) {}
    $("view-agents").classList.add("reading");
    const tabs = this.list.filter(x => x.type !== "link" && x.available && this.group(x) === this.group(a))   // переключатель — внутри своего раздела
      .map(x => `<button class="${x.id === id ? "active" : ""}" onclick="AgentSys.read(${jsArg(x.id)})">${esc(x.title)}</button>`).join("");
    $("agentsWrap").innerHTML = `<div class="atlas-reader">
      <div class="atlas-bar">
        <button class="btn ghost sm" onclick="AgentSys.renderList()" title="К каталогу агентов">◀ Агенты</button>
        <div class="seg mini atlas-switch">${tabs}</div>
        <span class="grow"></span>
        ${a.author ? `<span class="muted small">автор: ${esc(a.author)}</span>` : ""}
        <button class="btn ghost sm" onclick="AgentSys.reloadFrame()" title="Перезагрузить панель агента">↻</button>
      </div>
      <iframe id="agentFrame" class="atlas-frame" title="${esc(a.title)}" src="/${esc(a.page)}"
        sandbox="allow-scripts allow-popups allow-popups-to-escape-sandbox allow-downloads allow-modals allow-forms"></iframe>
    </div>`;
    $("agentFrame").addEventListener("load", () => { this.syncTheme(); this.postVisible(this.shown); });
    if (!silent) $("agentFrame").focus();
  },

  // Панель агента — в песочнице (B16): у неё свой непрозрачный источник, поэтому адрес получателя "*". Сообщения
  // уходят только в окно этого фрейма; данные в них — состояние вкладки и ответы самому агенту.
  post(msg) {
    const f = $("agentFrame");
    try { f?.contentWindow?.postMessage(msg, "*"); } catch (e) {}
  },

  postVisible(on) { this.post({ type: "bf-agent-visibility", visible: !!on }); },

  reloadFrame() { const f = $("agentFrame"); if (f) f.src = f.getAttribute("src"); },

  /** Мост панели агента к хабу: панель просит операцию, оболочка вызывает /api/agents от имени вошедшего человека.
   *  Какой агент — решает оболочка (открытая панель), а не панель; другие маршруты хаба через мост недоступны. */
  async onMessage(e) {
    const f = $("agentFrame"), d = e.data;
    if (!f || e.source !== f.contentWindow || !d || d.type !== "bf-agent-call" || !this.cur) return;
    const rid = d.rid, op = String(d.op || "").slice(0, 40);
    const args = d.args && typeof d.args === "object" && !Array.isArray(d.args) ? d.args : {};
    try {
      const extra = op === "send" && typeof args.temporary_path === "string" && args.temporary_path.trim();
      if (extra && !window.confirm("Разрешить агенту читать и изменять файлы по указанному пути для текущего задания?\n" + extra))
        throw new Error("Разовый доступ не подтверждён");
      if (op === "workspace" && !window.confirm("Назначить рабочую область агента?\n" + (args.path || "Папка агента по умолчанию")))
        throw new Error("Рабочая область не изменена");
      const aid = this.cur;
      const data = await api("/api/agents", { action: "call", id: aid, op, args });
      if (this.cur !== aid || $("agentFrame") !== f) return;
      this.post({ type: "bf-agent-reply", rid, ok: true, data });
    } catch (err) {
      this.post({ type: "bf-agent-reply", rid, ok: false, error: String((err && err.message) || "ошибка") });
    }
  },

  async reload() { this.list = null; await this.load(); this.renderList(); },

  // у страниц агентов две темы; цветные темы хаба тёмные, поэтому для них панель открывается в тёмной
  syncTheme() {
    if (!$("agentFrame")) return;
    this.post({ type: "bf-theme", theme: document.documentElement.dataset.theme === "light" ? "light" : "dark" });
  },
};

if (typeof window !== "undefined") window.addEventListener("message", (e) => AgentSys.onMessage(e));

// смена темы хаба сразу перекрашивает открытую панель агента
(function () {
  const orig = UI.applyUi;
  UI.applyUi = function (...a) { const r = orig.apply(this, a); try { AgentSys.syncTheme(); } catch (e) {} return r; };
})();
