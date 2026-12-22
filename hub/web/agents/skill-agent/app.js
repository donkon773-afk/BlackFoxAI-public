/* Панель агента-скилла (вкладка «Агентные системы» хаба BlackFox, 19.11.2026): свой чат у каждого агента studio_skills/.

   Одна страница на все 17 агентов: какой агент открыт, решает оболочка вкладки (agentsys.js) — она передаёт id карточки
   в /api/agents {action: "call", id, op, args}, а ответ "state" сообщает имя, название, значок и описание агента.
   Чаты панели — обычные чаты Студии с закреплённым агентом: их видно и в Студии, и в «Чате ИИ».
   Страница открыта в песочнице (B16): хаб зовётся только через мост оболочки — bf-agent-call / bf-agent-reply.
   View — чистые функции «данные → HTML», всё с сервера проходит через esc(); App — состояние, опрос и обработчики
   (делегирование событий, без встроенных обработчиков: CSP). Скрытой вкладке хаб присылает bf-agent-visibility. */
"use strict";

const esc = (s) => String(s ?? "").replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;").replace(/"/g, "&quot;").replace(/'/g, "&#39;");

const View = {
  // Небольшой markdown: код, заголовки, списки, жирный, ссылки не делаем. Сначала экранирование — потом разметка.
  md(src) {
    const out = [], parts = String(src || "").split(/```/);
    parts.forEach((part, i) => {
      if (i % 2) {
        const nl = part.indexOf("\n"), body = nl >= 0 ? part.slice(nl + 1) : part;
        out.push(`<pre><code>${esc(body.replace(/\n$/, ""))}</code></pre>`);
        return;
      }
      const lines = esc(part).split("\n"), html = [];
      let list = false;
      for (const raw of lines) {
        const line = raw.replace(/`([^`]+)`/g, "<code>$1</code>").replace(/\*\*([^*]+)\*\*/g, "<b>$1</b>");
        const li = /^\s*(?:[-*•]|\d+[.)])\s+(.*)$/.exec(line), h = /^(#{1,4})\s+(.*)$/.exec(line);
        if (li) { if (!list) { html.push("<ul>"); list = true; } html.push(`<li>${li[1]}</li>`); continue; }
        if (list) { html.push("</ul>"); list = false; }
        if (h) html.push(`<p class="h">${h[2]}</p>`);
        else if (line.trim()) html.push(`<p>${line}</p>`);
      }
      if (list) html.push("</ul>");
      out.push(html.join(""));
    });
    return out.join("");
  },

  item(it) {
    const who = it.author_name ? `<span class="who">${esc(it.author_name)}</span>` : "";
    switch (it.kind) {
      case "user": return `<div class="msg user">${esc(it.text)}${(it.files || []).map(f => `<div class="att">📎 ${esc(f.name)}</div>`).join("")}</div>`;
      case "text":
        if (!it.text) return it.status === "running" ? `<div class="msg text">${who}<div class="md cursor"></div></div>` : "";
        return `<div class="msg text">${who}<div class="md${it.status === "running" ? " cursor" : ""}">${this.md(it.text)}</div></div>`;
      case "thinking": return it.text ? `<details class="think"><summary>${esc(it.author_name || "")} · рассуждения</summary><div>${esc(it.text)}</div></details>` : "";
      case "tool": {
        const cls = { ok: "ok", error: "bad", running: "run" }[it.status] || "", mark = { ok: "✓", error: "✕", running: "…", interrupted: "⏸" }[it.status] || "";
        return `<details class="tool ${cls}"><summary><i>${mark}</i><b>${esc(it.name)}</b><span>${esc(it.summary || "")}</span></summary>${it.input ? `<pre>${esc(it.input)}</pre>` : ""}${it.result ? `<pre>${esc(it.result)}</pre>` : ""}</details>`;
      }
      case "approval":
        if (it.status !== "pending") return `<div class="msg note">${esc(it.tool)}: ${it.status === "allowed" ? "разрешено" : "отклонено"}</div>`;
        return `<div class="approval"><b>Подтвердите: ${esc(it.tool)}</b><div>${esc(it.summary || "")}</div>${it.input ? `<pre>${esc(it.input)}</pre>` : ""}
          <div class="row"><button type="button" class="btn primary" data-approve="1" data-rid="${esc(it.request_id)}">Разрешить</button>
          <button type="button" class="btn" data-approve="1" data-always="1" data-rid="${esc(it.request_id)}">Разрешать всегда в этом чате</button>
          <button type="button" class="btn" data-approve="0" data-rid="${esc(it.request_id)}">Отклонить</button></div></div>`;
      case "notice": return `<div class="msg note">${esc(it.text)}</div>`;
      case "error": return `<div class="msg err">${esc(it.text)}</div>`;
      case "usage": return `<div class="usage">${esc(it.author_name || it.model || "")} · ввод ${Number(it.tokens_in) || 0} · вывод ${Number(it.tokens_out) || 0}</div>`;
      default: return "";
    }
  },

  empty(agent) {
    const a = agent || {};
    return `<div class="empty"><div class="big ag-art" aria-hidden="true">${(typeof AgentArt !== "undefined" && AgentArt[a.name] || {}).svg || ""}</div>
      <h2>${esc((a.icon ? a.icon + " " : "") + (a.title || a.name || "Агент"))}</h2><p>${esc(a.description || "")}</p>
      ${a.argument_hint ? `<p class="muted">Что написать: ${esc(a.argument_hint)}</p>` : ""}
      <p class="muted small">Выберите модель — любую из хаба. Агент работает в чате Студии: этот же чат будет виден в Студии и в «Чате ИИ».
        Там агента тоже можно вызвать: <code>/${esc(a.name || "")} задача</code> или кнопкой 🤖.</p></div>`;
  },

  chats(rows, current) {
    if (!rows.length) return `<p class="muted small pad">Чатов с агентом пока нет.</p>`;
    return rows.map(c => `<div class="chat${c.id === current ? " on" : ""}" data-chat="${esc(c.id)}" tabindex="0" role="button">
      <b>${esc(c.title)}</b><span>${esc(c.model || "")}</span><button type="button" class="del" data-del="${esc(c.id)}" title="Удалить чат" aria-label="Удалить чат">✕</button></div>`).join("");
  },

  models(list, current) {
    const groups = { cloud: "Облако", local: "Кластер", cli: "По подписке", own: "Свои модели" };
    const key = m => m.engine + "|" + (m.model || "");
    const by = {};
    for (const m of list) (by[m.side || "other"] = by[m.side || "other"] || []).push(m);
    return Object.entries(by).map(([side, rows]) => `<optgroup label="${esc(groups[side] || "Другие")}">${rows.map(m =>
      `<option value="${esc(key(m))}"${key(m) === current ? " selected" : ""}${m.ready === false ? " disabled" : ""}>${esc(m.name || m.model || m.engine)}${m.ready === false ? " — не готова" : ""}</option>`).join("")}</optgroup>`).join("")
      || `<option value="">нет готовых моделей</option>`;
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

const App = {
  st: { agent: null, chats: [], models: [], chat: null, items: new Map(), rev: 0, running: false, visible: true, timer: 0, busy: false, model: "" },
  $(id) { return document.getElementById(id); },
  call(op, args) { return Bridge.call(op, args); },
  // у страницы в песочнице нет своего хранилища: localStorage может бросить — тогда просто не запоминаем
  store(key, value) { try { localStorage.setItem(key, value); } catch (e) {} },
  load(key) { try { return localStorage.getItem(key) || ""; } catch (e) { return ""; } },
  banner(text) { const b = this.$("banner"); b.hidden = !text; b.textContent = text || ""; },
  modelOf(key) { return this.st.models.find(m => m.engine + "|" + (m.model || "") === key); },

  async boot() {
    if (window.parent === window) { this.banner("Откройте панель во вкладке «Агентные системы» хаба: отдельно от хаба она не работает."); return; }
    try {
      const d = await this.call("state");
      this.st.agent = d.info; this.st.chats = d.chats || []; this.st.models = d.models || [];
      const a = d.info, art = typeof AgentArt !== "undefined" && AgentArt[a.name];
      if (art) { document.documentElement.style.setProperty("--ac", art.accent); this.$("art").innerHTML = art.svg; }
      document.title = a.title || a.name;
      this.$("title").textContent = (a.icon ? a.icon + " " : "") + (a.title || a.name);
      this.$("about").textContent = a.description || "";
      this.$("hint").textContent = a.argument_hint ? "Что написать: " + a.argument_hint : "";
      this.$("modeLabel").hidden = !!d.scoped;
      this.$("workspace").hidden = !d.workspace;
      this.$("workspacePath").value = d.workspace?.path || "";
      this.$("mode").innerHTML = (d.modes || []).map(m => `<option value="${esc(m.id)}">${esc(m.name)}</option>`).join("");
      // модель: запомненная для этого агента, иначе первая готовая облачная (облако — в приоритете), иначе любая готовая
      const saved = this.load("bf.skill-agent.model." + a.name), ready = this.st.models.filter(m => m.ready !== false);
      const preferred = a.name === "mistral-dev" && ready.find(m => /mistral/i.test(m.engine + " " + m.name + " " + m.model));
      const first = preferred || ready.find(m => m.side === "cloud") || ready[0];
      this.st.model = this.modelOf(saved) && this.modelOf(saved).ready !== false ? saved : first ? first.engine + "|" + (first.model || "") : "";
      this.$("model").innerHTML = View.models(this.st.models, this.st.model);
      this.banner(ready.length ? "" : "Нет готовых моделей: подключите облако во вкладке Sky или узел кластера.");
      this.renderChats();
      // открыть запомненный чат, а если панели нечего помнить (в песочнице хранилища нет) — самый свежий; ＋ — новый
      const saved_chat = this.load("bf.skill-agent.chat." + a.name);
      const last = this.st.chats.some(c => c.id === saved_chat) ? saved_chat : (this.st.chats[0] || {}).id;
      if (last) await this.open(last); else this.blank();
    } catch (e) { this.banner("Агент недоступен: " + (e.message || "ошибка")); this.$("about").textContent = ""; }
  },

  renderChats() { this.$("chats").innerHTML = View.chats(this.st.chats, this.st.chat && this.st.chat.id); },

  blank() {
    clearTimeout(this.st.timer);
    this.st.chat = null; this.st.items.clear(); this.st.rev = 0; this.st.running = false;
    this.$("log").innerHTML = View.empty(this.st.agent);
    this.sync(); this.renderChats();
    this.$("text").focus();
  },

  async open(id) {
    clearTimeout(this.st.timer);
    const d = await this.call("open", { chat_id: id });
    this.st.chat = d.chat; this.st.items.clear(); this.st.rev = 0;
    this.store("bf.skill-agent.chat." + this.st.agent.name, id);
    const seat = (d.chat.participants || [])[0];
    if (seat) { const key = seat.engine + "|" + (seat.model || ""); if (this.modelOf(key)) { this.st.model = key; this.$("model").value = key; } }
    if (d.chat.mode) this.$("mode").value = d.chat.mode;
    this.$("log").innerHTML = "";
    this.apply(d);
    this.renderChats();
  },

  apply(d) {
    const log = this.$("log"), stick = log.scrollHeight - log.scrollTop - log.clientHeight < 80;
    for (const it of d.items || []) this.st.items.set(it.id, it);
    if ((d.items || []).length || !log.children.length) {
      log.innerHTML = [...this.st.items.values()].map(it => View.item(it)).join("") || View.empty(this.st.agent);
      if (stick) log.scrollTop = log.scrollHeight;
    }
    if (typeof d.rev === "number") this.st.rev = d.rev;
    this.st.running = !!d.running;
    if (d.chat) {
      this.st.chat = d.chat;
      const row = this.st.chats.find(c => c.id === d.chat.id);
      if (row && d.chat.title && row.title !== d.chat.title) { row.title = d.chat.title; this.renderChats(); }
    }
    this.$("status").textContent = d.running ? (d.status || "агент работает…") : "";
    this.sync(); this.schedule();
  },

  sync() { this.$("stop").hidden = !this.st.running; this.$("send").hidden = this.st.running; },

  schedule() {
    clearTimeout(this.st.timer);
    if (this.st.visible && this.st.chat) this.st.timer = setTimeout(() => this.poll(), this.st.running ? 600 : 4000);
  },

  async poll() {
    if (!this.st.chat || this.st.busy) return;
    this.st.busy = true;
    const id = this.st.chat.id;
    try {
      const d = await this.call("poll", { chat_id: id, after: this.st.rev });
      if (this.st.chat && this.st.chat.id === id) this.apply(d);
    } catch (e) { this.banner("Нет связи с хабом: " + (e.message || "ошибка") + ". Если шёл перезапуск, подождите полминуты."); this.st.timer = setTimeout(() => this.poll(), 4000); }
    finally { this.st.busy = false; }
  },

  async send() {
    const box = this.$("text"), text = box.value.trim();
    if (!text || this.st.running || this.$("send").disabled) return;
    const model = this.modelOf(this.st.model);
    if (!model) return this.banner("Выберите модель");
    this.banner("");
    this.$("send").disabled = true;
    try {
      if (!this.st.chat) {
        const r = await this.call("new", { model, mode: this.$("mode").value, title: text.slice(0, 60) });
        this.st.chats.unshift({ id: r.chat.id, title: r.chat.title, model: model.name });
        this.st.chat = r.chat; this.st.items.clear(); this.st.rev = 0; this.$("log").innerHTML = "";
        this.store("bf.skill-agent.chat." + this.st.agent.name, r.chat.id);
        this.renderChats();
      }
      const once = this.$("workspaceOnce");
      await this.call("send", { chat_id: this.st.chat.id, text, ...(once.value.trim() ? { temporary_path: once.value.trim() } : {}) });
      once.value = "";
      box.value = "";
      this.st.running = true; this.sync();
      await this.poll();
    } catch (e) { this.banner("Не отправлено: " + (e.message || "ошибка")); }
    finally { this.$("send").disabled = false; }
  },

  async settings(fields) {
    if (!this.st.chat) return;
    try { this.st.chat = (await this.call("settings", { chat_id: this.st.chat.id, ...fields })).chat; this.banner(""); }
    catch (e) { this.banner(e.message || "ошибка"); }
  },

  async click(e) {
    const t = e.target;
    const del = t.closest("[data-del]");
    if (del) {
      e.stopPropagation();
      if (!confirm("Удалить чат с агентом? Это действие не отменить.")) return;
      try {
        await this.call("delete", { chat_id: del.dataset.del });
        this.st.chats = this.st.chats.filter(c => c.id !== del.dataset.del);
        if (this.st.chat && this.st.chat.id === del.dataset.del) this.blank(); else this.renderChats();
      } catch (err) { this.banner(err.message || "ошибка"); }
      return;
    }
    const chat = t.closest("[data-chat]");
    if (chat) { document.body.classList.remove("side-open"); try { await this.open(chat.dataset.chat); } catch (err) { this.banner(err.message || "ошибка"); } return; }
    const ap = t.closest("[data-approve]");
    if (ap && this.st.chat) {
      try { await this.call("approve", { chat_id: this.st.chat.id, request_id: ap.dataset.rid, allow: ap.dataset.approve === "1", always: !!ap.dataset.always }); await this.poll(); }
      catch (err) { this.banner(err.message || "ошибка"); }
    }
  },

  init() {
    window.addEventListener("message", (e) => {
      if (e.source !== window.parent || !e.data) return;
      if (e.data.type === "bf-agent-reply") Bridge.onReply(e.data);
      else if (e.data.type === "bf-theme") document.documentElement.dataset.theme = e.data.theme === "light" ? "light" : "dark";
      else if (e.data.type === "bf-agent-visibility") { this.st.visible = !!e.data.visible; if (this.st.visible) this.poll(); else clearTimeout(this.st.timer); }
    });
    this.$("composer").addEventListener("submit", (ev) => { ev.preventDefault(); this.send(); });
    this.$("text").addEventListener("keydown", (ev) => { if (ev.key === "Enter" && !ev.shiftKey && !ev.isComposing) { ev.preventDefault(); this.send(); } });
    this.$("stop").addEventListener("click", async () => { try { if (this.st.chat) await this.call("stop", { chat_id: this.st.chat.id }); } catch (e) { this.banner(e.message || "ошибка"); } });
    this.$("new").addEventListener("click", () => this.blank());
    this.$("side").addEventListener("click", () => document.body.classList.toggle("side-open"));
    this.$("model").addEventListener("change", (ev) => {
      this.st.model = ev.target.value;
      if (this.st.agent) this.store("bf.skill-agent.model." + this.st.agent.name, this.st.model);
      const m = this.modelOf(this.st.model);
      if (m && this.st.chat && !this.st.running) this.settings({ model: m });
    });
    this.$("workspaceSave").addEventListener("click", async () => {
      try {
        const r = await this.call("workspace", { path: this.$("workspacePath").value.trim() });
        this.$("workspacePath").value = r.path;
        this.banner("Рабочая область сохранена");
      } catch (e) { this.banner(e.message || "Ошибка"); }
    });
    this.$("mode").addEventListener("change", (ev) => this.settings({ mode: ev.target.value }));
    this.$("chats").addEventListener("click", (e) => this.click(e));
    this.$("chats").addEventListener("keydown", (e) => { if (e.key === "Enter" && e.target.dataset.chat) this.click(e); });
    this.$("log").addEventListener("click", (e) => this.click(e));
    this.boot();
  },
};

if (typeof document !== "undefined") document.addEventListener("DOMContentLoaded", () => App.init());
if (typeof module !== "undefined") module.exports = { View, esc };
