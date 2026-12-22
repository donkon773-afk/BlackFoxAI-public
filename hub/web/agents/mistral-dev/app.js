/* Панель агента «Mistral Dev» (вкладка «Агенты» хаба BlackFox): чат с соразработчиком хаба и журнал его действий.

   Данные даёт хаб: POST /api/agents {action: "call", id: "mistral-dev", op: "state" | "send" | "poll" | "stop" | "reset", args}.
   Страница открывается во фрейме вкладки и зовёт хаб через api() родительского окна: вход и CSRF — общие с хабом.
   Журнал общий: в него попадают и ходы этого чата, и вызовы внешнего клиента Mistral по MCP (scope hub_dev).
   View — чистые функции «событие журнала → HTML» (их проверяет tests/test_hub_dev.py), App — состояние, опрос и обработчики
   (делегирование событий, без встроенных обработчиков: CSP). Скрытой вкладке хаб присылает bf-agent-visibility
   {visible: false} — тогда панель не опрашивает хаб.                                                                    */
"use strict";

const esc = (s) => String(s ?? "").replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;").replace(/"/g, "&quot;").replace(/'/g, "&#39;");

const View = {
  // текст модели без блоков ```tool: их показывают карточки инструментов
  prose(text) { return String(text || "").replace(/```tool[\s\S]*?(\n```|$)/g, "").trim(); },

  source(origin) {
    const o = String(origin || "");
    return o.startsWith("mcp:") ? "MCP · " + o.slice(4) : "";
  },

  tool(e, open) {
    const cls = e.status !== "done" ? "run" : e.ok ? "ok" : "bad";
    const arg = e.name === "run_command" ? (e.command || "") : String(e.summary || "").replace(e.name, "").trim();
    const src = this.source(e.origin);
    const state = e.status !== "done" ? "выполняется" : e.ok ? "готово" : "не выполнено";
    return `<details class="tool ${cls}" data-id="${esc(e.id)}"${open ? " open" : ""}>
      <summary><span class="dot" title="${state}"></span><span class="name">${esc(e.name || "?")}</span><span class="arg">${esc(arg.split("\n")[0])}</span>${src ? `<span class="src">${esc(src)}</span>` : ""}</summary>
      ${e.name === "run_command" && e.command ? `<pre class="cmd">${esc(e.command)}</pre>` : ""}
      <pre>${esc(e.result || (e.status !== "done" ? "…" : "(пусто)"))}</pre></details>`;
  },

  event(e, open) {
    if (e.kind === "user") return `<div class="msg user"><span class="who">${esc(String(e.origin || "").replace(/^agent:/, "") || "вы")} · ${esc(String(e.ts || "").slice(11, 16))}</span>${esc(e.text)}</div>`;
    if (e.kind === "tool") return this.tool(e, open);
    if (e.kind === "final") return `<div class="msg final"><span class="who">Mistral Dev</span>${esc(e.text)}</div>`;
    if (e.kind === "error") return `<div class="msg err">${esc(e.text)}</div>`;
    if (e.kind === "status") return `<div class="msg note">— ${esc(e.text)}</div>`;
    if (e.kind === "think") {
      const text = this.prose(e.content);
      if (e.status !== "done") return `<div class="msg think">${esc(text || "думает…")}</div>`;
      // законченная мысль без вызова инструмента — это итоговый ответ, его покажет событие final
      return text && /```tool/.test(e.content || "") ? `<div class="msg think">${esc(text)}</div>` : "";
    }
    return "";
  },

  log(events, openIds) {
    const html = events.map(e => this.event(e, openIds && openIds.has(e.id))).join("");
    return html || `<div class="empty">Журнал пуст. Напишите задачу — агент сам прочитает код, внесёт правки и проверит их.
      <ul><li>«Найди, где считается лимит запросов MCP, и объясни»</li><li>«Добавь в справку раздел про scope hub_dev и закоммить»</li>
      <li>«Прогони tests/test_hub_dev.py и покажи, что упало»</li></ul></div>`;
  },

  engines(list, current) {
    if (!list.length) return `<option value="">нет нейросетей Sky по API</option>`;
    return list.map(e => `<option value="${esc(e.id)}"${e.id === current ? " selected" : ""}${e.ready ? "" : " disabled"}>${esc(e.name || e.id)}${e.model ? " · " + esc(e.model) : ""}${e.ready ? "" : " — не готова"}</option>`).join("");
  },
};

const Bridge = {
  seq: 0, wait: new Map(),
  call(op, args) {
    const rid = "r" + (++this.seq) + "-" + Date.now();
    return new Promise((resolve, reject) => {
      const t = setTimeout(() => { this.wait.delete(rid); reject(new Error("хаб не ответил")); }, 120000);
      this.wait.set(rid, { resolve, reject, t });
      window.parent.postMessage({ type: "bf-agent-call", rid, op, args: args || {} }, "*");
    });
  },
  onReply(d) {
    const w = this.wait.get(d.rid); if (!w) return;
    clearTimeout(w.t); this.wait.delete(d.rid);
    d.ok ? w.resolve(d.data) : w.reject(new Error(d.error || "ошибка"));
  },
};
if (typeof window !== "undefined") {
  window.addEventListener("message", (e) => {
    if (e.source !== window.parent || !e.data) return;
    if (e.data.type === "bf-agent-reply") Bridge.onReply(e.data);
    else if (e.data.type === "bf-theme") document.documentElement.dataset.theme = e.data.theme === "light" ? "light" : "dark";
  });
}

const App = {
  ID: "mistral-dev",
  st: { events: new Map(), cursor: 0, running: false, visible: true, timer: 0, busy: false, open: new Set(), engine: "" },

  // B16: панель открыта в песочнице, окно хаба ей недоступно. Хаб зовётся через мост оболочки (agentsys.js):
  // сообщение bf-agent-call с операцией агента, ответ bf-agent-reply. Прямой window.parent.api — для старой оболочки.
  hub() {
    try { if (window.parent !== window && typeof window.parent.api === "function") return window.parent.api.bind(window.parent); } catch (e) {}
    if (window.parent === window) return null;
    return (path, body) => Bridge.call(body && body.op, body && body.args);
  },
  $(id) { return document.getElementById(id); },
  call(op, args) { return this.hub()("/api/agents", { action: "call", id: this.ID, op, args: args || {} }); },

  banner(text) {
    const b = this.$("banner");
    b.hidden = !text;
    b.textContent = text || "";
  },

  applyState(d) {
    this.st.running = !!d.running;
    this.$("stop").hidden = !d.running;
    this.$("send").disabled = d.running;
    this.$("reset").disabled = d.running;
    this.$("state").textContent = d.running ? "агент работает…" : d.turns ? "ходов в разговоре: " + d.turns : "";
    const mode = this.$("mode");
    mode.textContent = d.live ? "боевой хаб" : "копия хаба";
    mode.className = "chip" + (d.live ? " live" : "");
    mode.title = d.live ? "Правки и команды идут в рабочую папку боевого хаба" : "Это копия: перезапуск боевого хаба отсюда недоступен";
  },

  render() {
    const log = this.$("log"), stick = log.scrollHeight - log.scrollTop - log.clientHeight < 80;
    log.innerHTML = View.log([...this.st.events.values()], this.st.open);
    if (stick) log.scrollTop = log.scrollHeight;
  },

  async load() {
    if (!this.hub()) { this.banner("Откройте панель во вкладке «Агенты» хаба: отдельно от хаба она не работает."); return; }
    try {
      const d = await this.call("state");
      this.st.engine = this.st.engine || d.default_engine || "";
      this.$("engine").innerHTML = View.engines(d.engines || [], this.st.engine);
      this.applyState(d);
      this.banner((d.engines || []).some(e => e.ready) ? "" : "Нет готовой нейросети: включите карточку Mistral во вкладке Sky и задайте ключ API.");
      await this.poll();
    } catch (e) { this.banner("Агент недоступен: " + (e.message || "ошибка")); }
  },

  async poll() {
    clearTimeout(this.st.timer);
    if (this.st.busy) return;
    this.st.busy = true;
    try {
      const d = await this.call("poll", { after: this.st.cursor });
      for (const e of d.events || []) this.st.events.set(e.id, Object.assign(this.st.events.get(e.id) || {}, e));
      const changed = (d.events || []).length > 0;
      this.st.cursor = d.cursor || this.st.cursor;
      this.applyState(d);
      if (changed || !this.$("log").dataset.ready) { this.$("log").dataset.ready = "1"; this.render(); }
    } catch (e) { this.banner("Нет связи с хабом: " + (e.message || "ошибка") + ". Если шёл перезапуск, подождите полминуты."); }
    finally { this.st.busy = false; this.schedule(); }
  },

  schedule() {
    clearTimeout(this.st.timer);
    if (this.st.visible) this.st.timer = setTimeout(() => this.poll(), this.st.running ? 1000 : 4000);
  },

  async send() {
    const box = this.$("prompt"), prompt = box.value.trim();
    if (!prompt || this.st.running) return;
    this.banner("");
    try {
      this.applyState(await this.call("send", { prompt, engine: this.$("engine").value }));
      box.value = "";
      this.$("log").scrollTop = this.$("log").scrollHeight;
      await this.poll();
    } catch (e) { this.banner("Не отправлено: " + (e.message || "ошибка")); }
  },

  async act(op) {
    try { this.applyState(await this.call(op)); this.banner(""); }
    catch (e) { this.banner(e.message || "ошибка"); }
  },

  init() {
    this.$("composer").addEventListener("submit", (ev) => { ev.preventDefault(); this.send(); });
    this.$("prompt").addEventListener("keydown", (ev) => { if (ev.key === "Enter" && !ev.shiftKey && !ev.isComposing) { ev.preventDefault(); this.send(); } });
    this.$("stop").addEventListener("click", () => this.act("stop"));
    this.$("reset").addEventListener("click", () => this.act("reset"));
    this.$("engine").addEventListener("change", (ev) => { this.st.engine = ev.target.value; });
    this.$("log").addEventListener("toggle", (ev) => {
      const id = ev.target.dataset && ev.target.dataset.id;
      if (id) ev.target.open ? this.st.open.add(id) : this.st.open.delete(id);
    }, true);
    window.addEventListener("message", (e) => {
      if (e.source !== window.parent || !e.data || e.data.type !== "bf-agent-visibility") return;
      this.st.visible = !!e.data.visible;
      if (this.st.visible) this.poll(); else clearTimeout(this.st.timer);
    });
    this.load();
  },
};

if (typeof document !== "undefined") document.addEventListener("DOMContentLoaded", () => App.init());
if (typeof module !== "undefined") module.exports = { View, esc };
