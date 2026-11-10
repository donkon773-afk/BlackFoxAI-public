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
          cloud: "облачные агенты", executor: "исполнитель" },
  STATUS: { active: ["работает", "ok"], draft: ["черновик", "warn"], experimental: ["эксперимент", "warn"], paused: ["на паузе", "muted"] },
  TAB_TITLE: { terminal: "Терминал", sky: "Sky", cog: "Сеть", chat: "Чат", lab: "Лаборатория", telemetry: "Узлы", models: "Модели" },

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
    }[kind];
    return `<svg viewBox="0 0 320 150" aria-hidden="true">${svg ? svg() : nodes([[160, 75]], [0])}</svg>`;
  },

  async open() {
    this.shown = true;
    if (!this.list) await this.load();
    let last = "";
    try { last = localStorage.getItem("bf.agentsys") || ""; } catch (e) {}
    const a = last && this.find(last);
    if (a && a.type !== "link" && a.available) this.read(last, true); else this.renderList();
  },

  leave() { this.shown = false; this.postVisible(false); },

  async load() {
    try {
      const r = await api("/api/agents", { action: "list" });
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

  card(a) {
    const link = a.type === "link";
    const [stText, stCls] = this.STATUS[a.status] || [a.status || "", "muted"];
    const where = link ? (a.open?.hint || this.TAB_TITLE[a.open?.tab] || a.open?.tab || "") : "";
    const action = link
      ? `<button class="btn" onclick="AgentSys.go('${esc(a.id)}')" title="Агент работает на своей вкладке хаба">Перейти: ${esc(where)}</button>`
      : a.available
        ? `<button class="btn primary" onclick="AgentSys.read('${esc(a.id)}')">Открыть панель</button>`
        : `<button class="btn" disabled title="${esc(a.problem || "")}">Недоступен</button>`;
    return `
      <article class="atlas-card agent-card${a.available ? "" : " off"}" style="--ac:${esc(a.accent || "var(--accent)")}" tabindex="0"
        onclick="AgentSys.activate('${esc(a.id)}')" onkeydown="if(event.key==='Enter'){AgentSys.activate('${esc(a.id)}')}">
        <div class="atlas-cover">${this.cover(a.kind)}</div>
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
          <div class="atlas-actions" onclick="event.stopPropagation()">${action}</div>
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
    const panels = this.list.filter(a => a.type !== "link").length;
    const shown = this.list.filter(a => this.filter === "all" || (this.filter === "panel") === (a.type !== "link"));
    const seg = [["all", `Все · ${this.list.length}`], ["panel", `Свои панели · ${panels}`], ["link", `Во вкладках хаба · ${this.list.length - panels}`]]
      .map(([k, t]) => `<button class="${this.filter === k ? "active" : ""}" onclick="AgentSys.setFilter('${k}')">${esc(t)}</button>`).join("");
    box.innerHTML = `<div class="atlas-lib">
      <div class="atlas-hero">
        <div><h2>Агентные системы</h2>
        <div class="muted">Агенты кластера с интерактивными панелями. Новые появляются здесь, как только их вносят в каталог
          <code>agent_systems/registry.json</code>; решения агентов — рекомендации, исполняет человек.</div></div>
        <div class="seg mini">${seg}</div>
      </div>
      <div class="atlas-grid">${shown.map(a => this.card(a)).join("") || `<div class="muted">В этом разделе пока нет агентов.</div>`}</div>
    </div>`;
  },

  activate(id) { const a = this.find(id); if (!a) return; if (a.type === "link") this.go(id); else if (a.available) this.read(id); },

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
    const tabs = this.list.filter(x => x.type !== "link" && x.available)
      .map(x => `<button class="${x.id === id ? "active" : ""}" onclick="AgentSys.read('${esc(x.id)}')">${esc(x.title)}</button>`).join("");
    $("agentsWrap").innerHTML = `<div class="atlas-reader">
      <div class="atlas-bar">
        <button class="btn ghost sm" onclick="AgentSys.renderList()" title="К каталогу агентов">◀ Агенты</button>
        <div class="seg mini atlas-switch">${tabs}</div>
        <span class="grow"></span>
        ${a.author ? `<span class="muted small">автор: ${esc(a.author)}</span>` : ""}
        <button class="btn ghost sm" onclick="AgentSys.reloadFrame()" title="Перезагрузить панель агента">↻</button>
      </div>
      <iframe id="agentFrame" class="atlas-frame" title="${esc(a.title)}" src="/${esc(a.page)}"></iframe>
    </div>`;
    $("agentFrame").addEventListener("load", () => { this.syncTheme(); this.postVisible(this.shown); });
    if (!silent) $("agentFrame").focus();
  },

  postVisible(on) {
    const f = $("agentFrame");
    try { f?.contentWindow?.postMessage({ type: "bf-agent-visibility", visible: !!on }, location.origin); } catch (e) {}
  },

  reloadFrame() { const f = $("agentFrame"); if (f) f.contentWindow?.location.reload(); },

  async reload() { this.list = null; await this.load(); this.renderList(); },

  // у страниц агентов две темы; цветные темы хаба тёмные, поэтому для них панель открывается в тёмной
  syncTheme() {
    const f = $("agentFrame"); if (!f) return;
    try { f.contentDocument.documentElement.dataset.theme = document.documentElement.dataset.theme === "light" ? "light" : "dark"; } catch (e) {}
  },
};

// смена темы хаба сразу перекрашивает открытую панель агента
(function () {
  const orig = UI.applyUi;
  UI.applyUi = function (...a) { const r = orig.apply(this, a); try { AgentSys.syncTheme(); } catch (e) {} return r; };
})();
