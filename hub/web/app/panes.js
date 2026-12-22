"use strict";
// ---------------------------------------------------------------------------
// «Чат ИИ» → правая панель (18.11.2026): «Контекст», «Файлы», «Терминал», «Код» и счётчик токенов в шапке.
// Данные — из ленты чата (CL.items): usage — точные токены поставщика, context — оценка запроса хабом (studio_context.py),
// tool — вызовы инструментов модели. Файлы рабочей папки — files_tree/files_read Студии (админам), вложения — file_text.
// Все тексты — через esc(), идентификаторы — в data-*.
// ---------------------------------------------------------------------------
const Panes = {
  COLORS: { system: "#6d5efc", role: "#8b5cf6", tools: "#22d3ee", mcp: "#0ea5e9", skills: "#f59e0b", agent: "#f97316", memory: "#34d399",
    files: "#a3e635", images: "#facc15", messages: "#e879f9", free: "var(--bg-3)" },
  dir: "", fileView: null, code: null, liveApp: "",

  fmt(n) { n = Number(n) || 0; return n >= 1e6 ? (n / 1e6).toFixed(1) + "M" : n >= 1e3 ? (n / 1e3).toFixed(1) + "K" : String(n); },
  rows(kind) { return [...CL.items.values()].filter(it => it.kind === kind).sort((a, b) => a.seq - b.seq); },
  usage() {
    let inp = 0, out = 0, cost = 0; const by = new Map();
    for (const u of this.rows("usage")) {
      inp += Number(u.tokens_in) || 0; out += Number(u.tokens_out) || 0; cost += Number(u.cost) || 0;
      const k = u.author_name || u.model || "модель", r = by.get(k) || { name: k, inp: 0, out: 0, calls: 0 };
      r.inp += Number(u.tokens_in) || 0; r.out += Number(u.tokens_out) || 0; r.calls++; by.set(k, r);
    }
    return { inp, out, cost, by: [...by.values()] };
  },
  lastContexts() {
    const by = new Map();
    for (const c of this.rows("context")) by.set(c.author_name || c.model, c);
    return [...by.values()];
  },

  // ---- счётчик в шапке ----
  updateCounter() {
    const b = $("clTokens"); if (!b) return;
    if (!CL.chat) { b.hidden = true; return; }
    const u = this.usage(), ctx = this.lastContexts().sort((x, y) => (y.limit ? y.total / y.limit : 0) - (x.limit ? x.total / x.limit : 0))[0];
    const fill = ctx && ctx.limit ? Math.min(100, Math.round(100 * ctx.total / ctx.limit)) : null;
    b.hidden = !(u.inp + u.out) && !ctx;
    b.innerHTML = `⏱ ${esc(this.fmt(u.inp + u.out))} ток.${fill !== null ? ` <span class="cl-fill${fill > 80 ? " hot" : ""}"><i style="width:${fill}%"></i></span> ${fill}%` : ""}`;
    b.title = `Израсходовано в чате: ввод ${u.inp}, вывод ${u.out}${u.cost ? ", $" + u.cost.toFixed(4) : ""}.` + (ctx ? ` Последний запрос «${ctx.model}»: ~${ctx.total} из ${ctx.limit || "?"} токенов окна.` : "");
    b.onclick = () => CL.togglePane(true, "context");
  },

  // ---- Контекст ----
  context(body) {
    const u = this.usage(), list = this.lastContexts();
    const bar = c => {
      const total = c.limit || c.total || 1;
      const parts = c.parts.map(p => `<i title="${esc(p.name)}: ~${p.tokens}" style="width:${(100 * p.tokens / total).toFixed(2)}%;background:${this.COLORS[p.key] || "#888"}"></i>`).join("");
      return `<div class="pn-bar">${parts}</div>`;
    };
    const block = c => `<section class="cl-sec"><h4>${esc(c.model)} <span class="cl-muted">· ~${this.fmt(c.total)}${c.limit ? " из " + this.fmt(c.limit) + " (" + Math.round(100 * c.total / c.limit) + "%)" : ""}</span></h4>${bar(c)}
      <table class="pn-table">${c.parts.map(p => `<tr><td><i class="pn-dot" style="background:${this.COLORS[p.key] || "#888"}"></i>${esc(p.name)}</td><td>~${this.fmt(p.tokens)}</td><td>${c.limit ? (100 * p.tokens / c.limit).toFixed(1) + "%" : ""}</td></tr>`).join("")}
      ${c.limit ? `<tr><td><i class="pn-dot" style="background:var(--bg-3);border:1px solid var(--line-2)"></i>Свободно</td><td>~${this.fmt(c.free)}</td><td>${(100 * c.free / c.limit).toFixed(1)}%</td></tr>` : '<tr><td colspan="3" class="cl-muted">Окно модели хабу неизвестно</td></tr>'}</table></section>`;
    body.innerHTML = `<section class="cl-sec"><h4>Израсходовано в этом чате</h4><p><b>${esc(this.fmt(u.inp + u.out))}</b> токенов: ввод ${esc(this.fmt(u.inp))}, вывод ${esc(this.fmt(u.out))}${u.cost ? " · $" + u.cost.toFixed(4) : ""}</p>
      ${u.by.length ? `<table class="pn-table">${u.by.map(r => `<tr><td>${esc(r.name)}</td><td>ввод ${esc(this.fmt(r.inp))}</td><td>вывод ${esc(this.fmt(r.out))}</td><td>${r.calls} выз.</td></tr>`).join("")}</table>` : ""}</section>`
      + (list.length ? `<p class="cl-muted">Окно контекста — из чего состоял последний запрос к каждой модели. Оценка хаба (символы / 3); точные токены поставщика — выше.</p>` + list.map(block).join("")
        : '<p class="cl-muted">Окно контекста появится после первого сообщения в этом чате.</p>');
    if (typeof Work !== "undefined") Work.contextExtra(body);
  },

  // ---- Файлы ----
  attachedFiles() {
    const seen = new Map();
    for (const f of CL.pinned()) seen.set(f.id, { ...f, pinned: true });
    for (const it of this.rows("user")) for (const f of it.files || []) if (!seen.has(f.id)) seen.set(f.id, f);
    return [...seen.values()];
  },
  async files(body) {
    if (this.fileView) return this.showFile(body);
    const att = this.attachedFiles(), admin = !CL.data.restricted && CL.chat, chatId = CL.chat?.id, directory = this.dir;
    let tree = null;
    if (admin) { try { tree = await CL.act("files_tree", { chat_id: CL.chat.id, path: this.dir }); } catch (e) { tree = { error: e.message }; } }
    if (!CL.paneIsCurrent("files", chatId) || this.fileView || this.dir !== directory) return;
    body.innerHTML = `<section class="cl-sec"><h4>Файлы чата</h4>${att.map(f => `<button type="button" class="pn-file" data-att="${esc(f.id)}">${f.pinned ? "📌" : "📎"} ${esc(f.name)} <small>${esc(CL.FILE_ICON[f.kind] || "")}</small></button>`).join("") || '<p class="cl-muted">Пока нет прикреплённых и закреплённых файлов.</p>'}</section>`
      + (admin ? `<section class="cl-sec"><h4>Рабочая папка модели${tree && tree.root ? ` <span class="cl-muted">${esc(tree.root)}</span>` : ""}</h4>
        ${tree && tree.error ? `<p class="cl-muted">${esc(tree.error)}</p>` : `<div class="cl-row"><button type="button" class="cl-btn" data-up="1" ${this.dir ? "" : "disabled"}>↑</button><code>/${esc(this.dir)}</code><button type="button" class="cl-btn" data-refresh="1">⟳</button></div>
        ${(tree.entries || []).map(e => `<button type="button" class="pn-file" data-${e.type === "dir" ? "dir" : "open"}="${esc((this.dir ? this.dir + "/" : "") + e.name)}">${e.type === "dir" ? "📁" : "📄"} ${esc(e.name)}${e.type === "dir" ? "" : ` <small>${esc(this.fmt(e.size))}Б</small>`}</button>`).join("") || '<p class="cl-muted">Папка пуста.</p>'}${tree.truncated ? '<p class="cl-muted">Показаны первые 500.</p>' : ""}`}</section>`
        : "");
    body.onclick = e => {
      const q = s => e.target.closest(s);
      const a = q("[data-att]"), d = q("[data-dir]"), o = q("[data-open]");
      if (a) { this.fileView = { kind: "att", id: a.dataset.att, offset: 0 }; return CL.renderPane(); }
      if (o) { this.fileView = { kind: "ws", path: o.dataset.open, offset: 0 }; return CL.renderPane(); }
      if (d) { this.dir = d.dataset.dir; return CL.renderPane(); }
      if (q("[data-up]")) { this.dir = this.dir.split("/").slice(0, -1).join("/"); return CL.renderPane(); }
      if (q("[data-refresh]")) return CL.renderPane();
    };
  },
  async showFile(body) {
    const v = this.fileView, chatId = CL.chat?.id, offset = v.offset, format = v.format;
    let name, text, more, next, position = "";
    if (v.kind === "att") {
      const r = await CL.act("file_text", { id: v.id, offset: v.offset, format: v.format || "text" });
      name = r.file.name; more = r.more; next = r.next_offset ?? (r.offset + r.text.length);
      if (r.format === "hex") {
        text = r.text || "(0 байт)"; position = r.total ? `Байты ${r.offset}–${r.next_offset - 1} из ${r.total}` : "Пустой файл";
      } else {
        text = r.text || "(" + (r.file.note || r.file.kind) + ")";
      }
    } else {
      const r = await CL.act("files_read", { chat_id: CL.chat.id, path: v.path, offset: v.offset, limit: 2000 });
      name = r.path; text = r.text; more = r.truncated || (r.offset + r.lines < r.total_lines); next = r.offset + r.lines;
    }
    if (!CL.paneIsCurrent("files", chatId) || this.fileView !== v || v.offset !== offset || v.format !== format) return;
    body.innerHTML = `<div class="cl-row"><button type="button" class="cl-btn" data-back="1">← Файлы</button><b style="flex:1;overflow:hidden;text-overflow:ellipsis">${esc(name)}</b>
      ${v.kind === "att" ? `<button type="button" class="cl-btn" data-format="1">${v.format === "hex" ? "Предпросмотр" : "Байты"}</button>` : ""}
      <button type="button" class="cl-btn" data-copy="1">Копировать</button></div>${position ? `<small>${esc(position)}</small>` : ""}<pre class="cl-pre pn-code">${esc(text)}</pre>${more ? '<button type="button" class="cl-btn" data-more="1">Дальше</button>' : ""}`;
    body.onclick = e => {
      if (e.target.closest("[data-back]")) { this.fileView = null; return CL.renderPane(); }
      if (e.target.closest("[data-format]")) { v.format = v.format === "hex" ? "text" : "hex"; v.offset = 0; return CL.renderPane(); }
      if (e.target.closest("[data-copy]")) return navigator.clipboard?.writeText(text).then(() => CL.toast("Скопировано", "ok"));
      if (e.target.closest("[data-more]")) { v.offset = next; return CL.renderPane(); }
    };
  },

  // ---- Терминал ----
  term(body) {
    const rows = this.rows("tool").filter(t => t.name === "run_command" || (t.name === "computer" && /launch/.test(t.summary || "")));
    body.innerHTML = rows.length ? `<div class="pn-term">${rows.map(t => `<div class="pn-cmd"><span class="pn-who">${esc(t.author_name || "")}</span><b>$ ${esc(t.summary || t.input || "")}</b>
        <span class="pn-st ${t.status === "ok" ? "ok" : t.status === "error" ? "err" : ""}">${esc({ ok: "готово", error: "ошибка", running: "выполняется…", interrupted: "прервано" }[t.status] || t.status || "")}</span>
        ${t.result ? `<pre>${esc(t.result)}</pre>` : ""}</div>`).join("")}</div>`
      : `<p class="cl-muted">Здесь появятся команды, которые модель выполняет в рабочей папке, и их вывод. Команды доступны в режимах с инструментами${CL.data.restricted ? " — у администраторов хаба" : ""}.</p>`;
    const box = body.querySelector(".pn-term"); if (box) box.scrollTop = box.scrollHeight;
    if (typeof Work !== "undefined") Work.termInput(body);
  },

  // ---- Код ----
  codeBlocks() {
    const out = [];
    for (const it of [...CL.items.values()].sort((a, b) => a.seq - b.seq)) {
      if (it.kind === "text" && it.text) {
        const re = /```([\w+-]*)[ \t]*\n([\s\S]*?)```/g; let m, n = 0;
        while ((m = re.exec(it.text))) out.push({ id: it.id + ":" + n++, lang: m[1] || "текст", code: m[2], who: it.author_name || "", kind: "блок кода" });
      }
      if (it.kind === "tool" && it.input) out.push({ id: it.id + ":in", lang: "json", code: it.input, who: it.author_name || "", kind: "вызов " + it.name });
    }
    return out;
  },
  codeView(body) {
    const blocks = this.codeBlocks(), cur = this.code && blocks.find(b => b.id === this.code);
    if (cur) {
      body.innerHTML = `<div class="cl-row"><button type="button" class="cl-btn" data-back="1">← Весь код</button><b style="flex:1">${esc(cur.kind)} · ${esc(cur.lang)}</b><button type="button" class="cl-btn" data-copy="1">Копировать</button><button type="button" class="cl-btn" data-save="1">Скачать</button></div>
        <pre class="cl-pre pn-code">${esc(cur.code)}</pre>`;
      body.onclick = e => {
        if (e.target.closest("[data-back]")) { this.code = null; return CL.renderPane(); }
        if (e.target.closest("[data-copy]")) return navigator.clipboard?.writeText(cur.code).then(() => CL.toast("Скопировано", "ok"));
        if (e.target.closest("[data-save]")) {
          const ext = { python: "py", py: "py", javascript: "js", js: "js", json: "json", html: "html", css: "css", bash: "sh", sh: "sh", sql: "sql", ts: "ts", cpp: "cpp", c: "c", rust: "rs", go: "go" }[cur.lang.toLowerCase()] || "txt";
          const a = document.createElement("a"); a.href = URL.createObjectURL(new Blob([cur.code], { type: "text/plain" })); a.download = "code." + ext; a.click(); setTimeout(() => URL.revokeObjectURL(a.href), 5000);
        }
      };
      return;
    }
    body.innerHTML = blocks.length ? blocks.map(b => `<button type="button" class="pn-file" data-code="${esc(b.id)}"><b>${esc(b.lang)}</b> <small>${esc(b.kind)} · ${esc(b.who)} · ${b.code.split("\n").length} стр.</small><span class="pn-snip">${esc(b.code.slice(0, 120))}</span></button>`).reverse().join("")
      : '<p class="cl-muted">Здесь соберутся блоки кода и JSON вызовов инструментов, которые пишут модели. Любой можно открыть отдельно, скопировать или скачать.</p>';
    body.onclick = e => { const b = e.target.closest("[data-code]"); if (b) { this.code = b.dataset.code; CL.renderPane(); } };
  },

  // ---- Программа (живое окно ПК хаба — общий код из web/live.js) ----
  ensureLiveTab() {
    if (typeof document === "undefined") return;
    if (document.head && typeof document.querySelector === "function") {
      if (!document.querySelector('link[href^="/live.css"]')) {
        const link = document.createElement("link");
        link.rel = "stylesheet";
        link.href = "/live.css?v=1";
        document.head.appendChild(link);
      }
      if (typeof Live === "undefined" && !document.querySelector('script[src^="/live.js"]')) {
        const sc = document.createElement("script");
        sc.src = "/live.js?v=1";
        document.head.appendChild(sc);
      }
    }
    if (typeof document.querySelector === "function") {
      const tabs = document.querySelector(".cl-tabs");
      if (tabs && !tabs.querySelector('[data-tab="live"]')) {
        const btn = document.createElement("button");
        btn.type = "button";
        btn.dataset.tab = "live";
        btn.setAttribute("role", "tab");
        btn.textContent = "🖥 Программа";
        btn.onclick = () => {
          if (typeof CL !== "undefined") {
            CL.tab = "live";
            CL.renderPane();
          }
        };
        const tb = tabs.querySelector('[data-tab="toolbox"]');
        const grow = tabs.querySelector(".cl-grow");
        if (tb && tb.nextSibling) tabs.insertBefore(btn, tb.nextSibling);
        else if (grow) tabs.insertBefore(btn, grow);
        else tabs.appendChild(btn);
      }
    }
  },
  extractAppsTool(it) {
    if (typeof Live !== "undefined" && typeof Live.extractAppsTool === "function") {
      return Live.extractAppsTool(it);
    }
    if (!it || it.kind !== "tool") return "";
    let server = String(it.server || "").trim();
    let tool = String(it.tool || "").trim();
    const name = String(it.name || "").trim();
    if (server === "apps" && !tool && name && name !== "connector") tool = name;
    if ((!server || !tool) && (name === "connector" || server === "apps")) {
      const m = /^apps[.:/]([\w-]+)$/i.exec(String(it.summary || "").trim());
      if (m) { server = "apps"; tool = m[1]; }
    }
    if ((!server || !tool) && typeof it.input === "string") {
      const sm = /(?:^|\n)server:\s*([\w-]+)\s*(?:\n|$)/i.exec(it.input);
      const tm = /(?:^|\n)tool:\s*([\w-]+)\s*(?:\n|$)/i.exec(it.input);
      if (sm && sm[1].toLowerCase() === "apps" && tm) { server = "apps"; tool = tm[1]; }
    }
    if (server.toLowerCase() !== "apps" || !tool) return "";
    if (["apps_list", "list_tools", "hubtools", "connector"].includes(tool.toLowerCase())) return "";
    return tool;
  },
  onToolItem(it) {
    const appId = this.extractAppsTool(it);
    if (!appId) return "";
    this.liveApp = appId;
    if (typeof Live !== "undefined" && typeof Live.onAppsToolCall === "function") {
      Live.onAppsToolCall(appId);
    } else if (typeof CL !== "undefined" && typeof CL.togglePane === "function") {
      CL.togglePane(true, "live");
    }
    return appId;
  },
  live(body) {
    if (typeof Live !== "undefined" && typeof Live.openChatPane === "function") {
      return Live.openChatPane(body, { targetApp: this.liveApp });
    }
    this.ensureLiveTab();
    if (body) {
      const app = this.liveApp;
      body.innerHTML = app
        ? `<div class="lv-prompt-card" data-live-prompt="${esc(app)}"><div class="lv-prompt-title">🤖 Программа «${esc(app)}»</div><button type="button" class="lv-btn primary" data-act="live-open" data-app="${esc(app)}">🖥 Открыть окно, чтобы видеть, что делает нейросеть</button></div>`
        : '<div class="cl-muted">Загрузка модуля живых окон…</div>';
    }
  },
  render(tab, body) {
    return ({ context: () => this.context(body), files: () => this.files(body), term: () => this.term(body), code: () => this.codeView(body), live: () => this.live(body), program: () => this.live(body) })[tab]();
  },
};
