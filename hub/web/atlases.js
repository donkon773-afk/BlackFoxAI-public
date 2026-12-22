/* BlackFox AI Workstation — вкладка «Атласы».

   Библиотека интерактивных атласов (нейросети, хаб BlackFox, Jev). Атласы лежат
   в web/atlas/ — их выкладывает `sh atlas/build.sh hub` вместе с каталогом
   library.json. Атлас открывается прямо в хабе во фрейме с того же адреса;
   его тема (тёмная/светлая) следует теме хаба.                                */
"use strict";

const Atlases = {
  lib: null,
  cur: "",
  error: "",

  // обложки карточек: схема-символ атласа, цвета — от акцента карточки (--ac) и темы хаба
  COVERS: {
    neural: `<svg viewBox="0 0 320 150" aria-hidden="true">${(() => {
      const L = [[60, [40, 75, 110]], [130, [25, 58, 92, 125]], [200, [25, 58, 92, 125]], [265, [60, 95]]];
      let s = "";
      for (let i = 0; i < L.length - 1; i++) L[i][1].forEach(y1 => L[i + 1][1].forEach(y2 =>
        s += `<line class="cv-l" x1="${L[i][0]}" y1="${y1}" x2="${L[i + 1][0]}" y2="${y2}"/>`));
      L.forEach(([x, ys], i) => ys.forEach(y => s += `<circle class="cv-n${i === 1 && y === 58 || i === 2 && y === 92 ? " hot" : ""}" cx="${x}" cy="${y}" r="7"/>`));
      return s;
    })()}</svg>`,
    cluster: `<svg viewBox="0 0 320 150" aria-hidden="true">${(() => {
      const pts = [[70, 40], [250, 38], [62, 112], [258, 112], [160, 132], [160, 18]];
      let s = pts.map(([x, y]) => `<path class="cv-l" d="M160 75 Q${(160 + x) / 2 + (y - 75) * .25} ${(75 + y) / 2 - (x - 160) * .1} ${x} ${y}"/>`).join("");
      s += `<circle class="cv-hub" cx="160" cy="75" r="17"/><circle class="cv-core" cx="160" cy="75" r="7"/>`;
      s += pts.map(([x, y], i) => `<circle class="cv-n${i < 2 ? " hot" : ""}" cx="${x}" cy="${y}" r="8"/>`).join("");
      return s;
    })()}</svg>`,
    typesafe: `<svg viewBox="0 0 320 150" aria-hidden="true">
      <text class="cv-br" x="38" y="98">{</text><text class="cv-br" x="262" y="98">}</text>
      ${[["да", .82], ["нет", .18]].map(([t, p], i) => `<text class="cv-t" x="78" y="${52 + i * 26}">${t}</text>
        <rect class="cv-bg" x="112" y="${41 + i * 26}" width="130" height="12" rx="6"/><rect class="cv-bar${i ? "" : " hot"}" x="112" y="${41 + i * 26}" width="${130 * p}" height="12" rx="6"/>`).join("")}
      <rect class="cv-box" x="96" y="98" width="62" height="34" rx="4"/><circle class="cv-n" cx="196" cy="115" r="7"/><circle class="cv-n hot" cx="222" cy="115" r="7"/>
    </svg>`,
    issues: `<svg viewBox="0 0 320 150" aria-hidden="true">${[[64, 46, "hot"], [96, 92, ""], [128, 48, ""], [150, 104, "hot"], [188, 62, ""], [214, 110, ""], [246, 44, "hot"], [270, 88, ""]]
      .map(([x, y, h]) => `<circle class="cv-n${h ? " hot" : ""}" cx="${x}" cy="${y}" r="${h ? 7 : 5}"/>`).join("")}
      <path class="cv-l" d="M64 46 L96 92 L128 48 L150 104 L188 62 L214 110 L246 44 L270 88"/>
      <circle class="cv-hub" cx="160" cy="76" r="14"/><circle class="cv-core" cx="160" cy="76" r="5"/></svg>`,
  },
  ACCENT: { neural: "#8b7bff", cluster: "#22d3ee", typesafe: "#34d399", issues: "#f472b6" },

  async open() {
    if (!this.lib) await this.load();
    let last = "";
    try { last = localStorage.getItem("bf.atlas") || ""; } catch (e) {}
    if (last && this.find(last)) this.read(last, true); else this.renderLibrary();
  },

  async load() {
    try {
      const r = await fetch("/atlas/library.json", { cache: "no-store" });
      if (!r.ok) throw new Error("HTTP " + r.status);
      this.lib = await r.json();
      this.error = "";
    } catch (e) {
      this.lib = null;
      this.error = e.message;
    }
  },

  find(id) { return (this.lib?.atlases || []).find(a => a.id === id); },

  fmtDate(iso) { if (!iso) return "—"; const [y, m, d] = iso.slice(0, 10).split("-"); return `${d}.${m}.${y}`; },

  renderLibrary() {
    this.cur = "";
    try { localStorage.setItem("bf.atlas", ""); } catch (e) {}
    const box = $("atlasWrap");
    $("view-atlases").classList.remove("reading");
    if (!this.lib) {
      box.innerHTML = `<div class="empty"><div class="t">Атласы не выложены в хаб</div>
        <div>На хост-машине соберите их: <code>sh atlas/build.sh</code>, затем <code>sh atlas/build.sh hub</code>.</div>
        <div class="muted small" style="margin-top:8px">${esc(this.error || "")}</div>
        <button class="btn" style="margin-top:12px" onclick="Atlases.reload()">↻ Проверить снова</button></div>`;
      return;
    }
    const cards = this.lib.atlases.map(a => `
      <article class="atlas-card" style="--ac:${this.ACCENT[a.id] || "var(--accent)"}" onclick="Atlases.read(${jsArg(a.id)})" tabindex="0"
        onkeydown="if(event.key==='Enter'){Atlases.read(${jsArg(a.id)})}">
        <div class="atlas-cover">${this.COVERS[a.id] || ""}</div>
        <div class="atlas-body">
          <div class="atlas-sub">${esc(a.subtitle || "")}</div>
          <h3>${esc(a.title)}</h3>
          <p>${esc(a.about || "")}</p>
          <div class="atlas-meta">
            <span title="Сколько разделов в атласе">${a.sections || "?"} разделов</span>
            <span title="Когда собрана страница">обновлён ${esc(this.fmtDate(a.updated))}</span>
            <span>${Math.round((a.size || 0) / 1024)} КБ</span>
          </div>
          <div class="atlas-actions" onclick="event.stopPropagation()">
            <button class="btn primary" onclick="Atlases.read(${jsArg(a.id)})">Открыть</button>
            <a class="btn ghost" href="/${esc(a.path)}" target="_blank" rel="noopener" title="Открыть атлас в отдельной вкладке браузера">↗ В новой вкладке</a>
            ${a.published ? `<a class="btn ghost" href="${esc(a.published)}" target="_blank" rel="noopener noreferrer" title="Опубликованная версия на claude.ai (доступ — по вашей ссылке)">claude.ai</a>` : ""}
          </div>
        </div>
      </article>`).join("");
    box.innerHTML = `<div class="atlas-lib">
      <div class="atlas-hero">
        <div><h2>Библиотека атласов</h2>
        <div class="muted">Интерактивные учебники проекта: схемы, графики, лаборатории. Открываются прямо в хабе и работают без интернета.</div></div>
        <span class="muted small">собрано ${esc(this.fmtDate(this.lib.built))}</span>
      </div>
      <div class="atlas-grid">${cards}</div>
    </div>`;
  },

  read(id, silent) {
    const a = this.find(id); if (!a) return this.renderLibrary();
    this.cur = id;
    try { localStorage.setItem("bf.atlas", id); } catch (e) {}
    $("view-atlases").classList.add("reading");
    const tabs = this.lib.atlases.map(x => `<button class="${x.id === id ? "active" : ""}" onclick="Atlases.read(${jsArg(x.id)})">${esc(x.title)}</button>`).join("");
    $("atlasWrap").innerHTML = `<div class="atlas-reader">
      <div class="atlas-bar">
        <button class="btn ghost sm" onclick="Atlases.renderLibrary()" title="К библиотеке атласов">◀ Библиотека</button>
        <div class="seg mini atlas-switch">${tabs}</div>
        <span class="grow"></span>
        <span class="muted small atlas-upd">обновлён ${esc(this.fmtDate(a.updated))}</span>
        <button class="btn ghost sm" onclick="Atlases.reloadFrame()" title="Перезагрузить атлас">↻</button>
        <a class="btn ghost sm" href="/${esc(a.path)}" target="_blank" rel="noopener" title="Открыть в отдельной вкладке браузера">↗</a>
      </div>
      <iframe id="atlasFrame" class="atlas-frame" title="${esc(a.title)}" src="/${esc(a.path)}"
        sandbox="allow-scripts allow-popups allow-popups-to-escape-sandbox allow-downloads allow-modals allow-forms"></iframe>
    </div>`;
    $("atlasFrame").addEventListener("load", () => this.syncTheme());
    if (!silent) $("atlasFrame").focus();
  },

  reloadFrame() { const f = $("atlasFrame"); if (f) f.src = f.getAttribute("src"); },      // фрейм в песочнице (B16)

  async reload() { this.lib = null; await this.load(); this.renderLibrary(); },

  // у атласов две темы; цветные темы хаба тёмные, поэтому для них атлас открывается в тёмной
  syncTheme() {
    const f = $("atlasFrame"); if (!f) return;
    try { f.contentDocument.documentElement.dataset.theme = document.documentElement.dataset.theme === "light" ? "light" : "dark"; } catch (e) {}
  },
};

// смена темы хаба сразу перекрашивает открытый атлас
(function () {
  const orig = UI.applyUi;
  UI.applyUi = function (...a) { const r = orig.apply(this, a); try { Atlases.syncTheme(); } catch (e) {} return r; };
})();
