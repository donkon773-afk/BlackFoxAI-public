"use strict";
// ---------------------------------------------------------------------------
// Терминал → «🔌 MCP-сервер»: шлюз MCP хаба и настройки сервера кнопками, переключателями и ползунками.
// Шлюз, инструменты, токены, Origin и журнал вызовов — только супер-админ (POST /api/mcp/admin, проверка на сервере);
// облако (Sky) и команды узлам — администратор (POST /api/settings частичным обновлением).
// Токен MCP показывается один раз в окне и стирается из него при закрытии; в состоянии модуля не хранится.
// Старый хаб без новых полей статуса — соответствующий элемент скрыт с пояснением (docs/TERMINAL_PANEL.md §6, §7.2).
// ---------------------------------------------------------------------------
const McpPanel = {
  el: null,
  st: null,                 // последний ответ /api/mcp/admin (без токенов — только их записи)
  err: "",
  at: 0,
  loading: false,
  timer: null,
  sig: {},                  // секция -> разметка (перерисовка только при изменении)
  forceSecs: new Set(),
  debounce: {}, inflight: {}, queued: {},
  wantDisabled: null,       // выключенные инструменты, пока запрос set_tools в пути
  originDraft: null,        // редактор списка Origin: null — не редактируется
  tokName: "",
  scopes: { read: true, code: false, hub_edit: false, hub_dev: false },
  issuing: false,
  ORIGIN_RE: /^https?:\/\/[A-Za-z0-9.\-\[\]:]{1,100}$/,
  // ползунки: min/max ползунка, max числового поля (у лимита запросов оно шире), шаг
  CTL: {
    rate: { lo: 1, hi: 600, max: 10000, step: 1, unit: "в мин" },
    "sky.max_calls": { lo: 0, hi: 50, step: 1, unit: "" },
    "sky.max_context_chars": { lo: 500, hi: 400000, step: 500, unit: "симв." },
    "sky.max_answer_chars": { lo: 500, hi: 200000, step: 500, unit: "симв." },
    "tools.timeout_s": { lo: 10, hi: 600, step: 5, unit: "с" },
    "tools.max_steps": { lo: 1, hi: 30, step: 1, unit: "" },
  },
  EVENTS: {
    mcp_call: ["▶ вызов", ""], mcp_read: ["📄 чтение ресурса", ""], mcp_denied: ["⛔ отказ", "bad"], mcp_error: ["⚠ ошибка", "warn"],
    mcp_enable: ["шлюз включён", ""], mcp_disable: ["шлюз выключен", ""], mcp_token_issued: ["🔑 выпущен токен", ""],
    mcp_token_revoked: ["отозван токен", "warn"], mcp_token_scopes: ["изменены права токена", "warn"], mcp_origins: ["изменены Origin", ""], mcp_rate: ["изменён лимит", ""], mcp_tools: ["изменены инструменты", ""],
  },

  // ---- окружение ---------------------------------------------------------------------------
  isSuper() { return typeof Term !== "undefined" && Term.isSuper ? !!Term.isSuper() : !!(typeof State !== "undefined" && State.isSuperAdmin); },
  visible() {
    return !!this.el && (typeof UI === "undefined" || UI.tab === "terminal") && (typeof Term === "undefined" || Term.sub === "mcp");
  },
  origin() { return typeof location !== "undefined" && location.origin ? location.origin : ""; },
  url() { return this.origin() + ((this.st && this.st.endpoint) || "/api/mcp"); },
  skySettings() { return typeof Term !== "undefined" && Term.sky && Term.sky.settings ? Term.sky.settings : null; },
  toolsSettings() { return typeof State !== "undefined" && State.settings && State.settings.tools ? State.settings.tools : null; },
  fmtNum(v, unit) { const n = Number(v); return (Number.isFinite(n) ? n.toLocaleString("ru-RU") : "—") + (unit ? " " + unit : ""); },
  same(a, b) { return JSON.stringify(a) === JSON.stringify(b); },
  current(key) {
    if (key === "rate") return this.st ? this.st.rate_per_min : undefined;
    if (key === "tools_set") return this.st ? [...(this.st.disabled_tools || [])].sort() : undefined;
    const [sec, f] = key.split(".");
    if (sec === "sky") return (this.skySettings() || {})[f];
    if (sec === "tools") return (this.toolsSettings() || {})[f];
    return undefined;
  },
  clampCtl(key, raw) {
    const c = this.CTL[key]; if (!c) return null;
    if (String(raw).trim() === "") return null;
    const n = Math.round(Number(raw));
    return Number.isFinite(n) ? Math.max(c.lo, Math.min(c.max || c.hi, n)) : null;
  },

  // ---- жизненный цикл ----------------------------------------------------------------------
  mount(el) {
    if (!el || this.el === el) return;
    this.el = el;
    el.addEventListener("click", (ev) => {
      const b = ev.target.closest && ev.target.closest("button[data-act]");
      if (b && el.contains(b) && !b.disabled) this.act(b.dataset.act, b);
    });
    el.addEventListener("change", (ev) => {
      const t = ev.target, d = t.dataset || {};
      if (d.sw) return this.onSwitch(t);
      if (d.rng) { const v = this.clampCtl(d.rng, t.value); if (v != null) this.flush(d.rng, v); return; }
      if (d.num) { const v = this.clampCtl(d.num, t.value); if (v != null) { this.sync(d.num, v); this.flush(d.num, v); } return; }
      if (d.scopeChk) this.scopes[d.scopeChk] = !!t.checked;
      if (d.tokScope) { const row = t.closest("[data-tid]"); if (row) this.setTokScope(row.dataset.tid, d.tokScope, !!t.checked, t); }
    });
    el.addEventListener("input", (ev) => {
      const t = ev.target, d = t.dataset || {};
      if (d.rng || d.num) {
        const key = d.rng || d.num, v = this.clampCtl(key, t.value);
        if (v == null) return;
        this.sync(key, v, d.rng ? "rng" : "num");            // значение видно сразу, запрос — через 600 мс тишины
        this.queue(key, v);
      } else if (d.in === "tokname") this.tokName = t.value;
      else if (d.origin != null && this.originDraft) this.originDraft[+d.origin] = t.value;
    });
    el.addEventListener("keydown", (ev) => {
      const d = (ev.target && ev.target.dataset) || {};
      if (ev.key !== "Enter") return;
      if (d.in === "tokname") { ev.preventDefault(); this.issue(); }
      else if (d.origin != null) { ev.preventDefault(); this.saveOrigins(); }
    });
    if (typeof Term !== "undefined" && Term.on) {
      Term.on("sub", (name) => { if (name === "mcp") this.open(); else this.stop(); });
      Term.on("leave", () => this.stop());
      Term.on("data", () => { if (this.visible()) this.render(); });       // Term.sky обновился — ползунки облака
    }
    if (this.visible()) this.open();
  },
  open() {
    if (!this.el) return;
    this.render();
    this.refresh();
  },
  stop() { if (this.timer) { clearTimeout(this.timer); this.timer = null; } },
  schedule() {
    this.stop();
    if (this.visible()) this.timer = setTimeout(() => this.refresh(), 5000);
  },
  async refresh() {
    if (!this.visible()) { this.stop(); return; }
    if (this.loading) return;
    this.stop();
    const hidden = typeof document !== "undefined" && document.hidden;
    if (this.isSuper() && !hidden) {
      this.loading = true;
      try {
        const r = await api("/api/mcp/admin", { action: "status" });
        this.setStatus(r);
        this.err = "";
      } catch (e) {
        this.err = e.message || "нет ответа";
      } finally {
        this.loading = false;
      }
    }
    if (this.visible()) this.render();
    this.schedule();
  },
  setStatus(r) {
    if (!r || typeof r !== "object" || !("enabled" in r)) return;
    this.st = r;
    this.at = Date.now();
    if (!this.inflight.tools_set && !("tools_set" in this.queued)) this.wantDisabled = null;
  },

  // ---- разметка ----------------------------------------------------------------------------
  card(sec, title, extra, body, cls) {
    return `<section class="card mcpp-card ${cls || ""}" data-sec="${sec}"><div class="card-h">${title}${extra ? `<span class="grow"></span>${extra}` : ""}</div><div class="card-b">${body}</div></section>`;
  },
  sw(key, on, label, hint, attrs, cls) {
    return `<label class="mcpp-sw ${cls || ""}"><span class="switch"><input type="checkbox" data-sw="${key}" ${on ? "checked" : ""} ${attrs || ""}><span class="slider"></span></span>` +
      `<span class="mcpp-sw-t"><span>${label}</span>${hint ? `<span class="small muted">${hint}</span>` : ""}</span></label>`;
  },
  seg(key, cur, opts) {
    return `<div class="seg mini mcpp-seg" role="group">${opts.map(([v, l, title]) =>
      `<button type="button" data-act="seg" data-key="${key}" data-val="${esc(v)}" class="${cur === v ? "active" : ""}" aria-pressed="${cur === v ? "true" : "false"}" title="${esc(title || "")}">${l}</button>`).join("")}</div>`;
  },
  slider(key, label, value, hint) {
    const c = this.CTL[key], v = this.clampCtl(key, value) ?? c.lo;
    return `<div class="mcpp-ctl" data-ctl="${key}">
        <div class="mcpp-ctl-h"><span>${label}</span><output class="mono" data-out="${key}">${esc(this.fmtNum(v, c.unit))}</output></div>
        <div class="mcpp-ctl-b"><input type="range" data-rng="${key}" min="${c.lo}" max="${c.hi}" step="${c.step}" value="${Math.min(c.hi, v)}" aria-label="${esc(label)}">
          <input type="number" class="sm" data-num="${key}" min="${c.lo}" max="${c.max || c.hi}" step="1" value="${v}" aria-label="${esc(label)}, число"></div>
        ${hint ? `<div class="small muted">${hint}</div>` : ""}
      </div>`;
  },
  note(text, cls) { return `<div class="mcpp-note small ${cls || ""}">${text}</div>`; },

  topHtml() {
    const sup = this.isSuper(), st = this.st;
    const pill = !sup ? '<span class="badge">администратор</span>' : !st ? "" : st.enabled ? '<span class="badge ok"><span class="dot online"></span> шлюз работает</span>' : '<span class="badge">шлюз выключен</span>';
    const at = sup && this.at ? "обновлено " + new Date(this.at).toLocaleTimeString("ru-RU") : "";
    return `<b>🔌 MCP-сервер хаба</b>${pill}<span class="small muted">${esc(at)}</span><span class="grow"></span>` +
      (sup ? '<button type="button" class="btn sm" data-act="refresh" title="Перечитать состояние шлюза">⟳ Обновить</button>' : "");
  },
  gateHtml(st) {
    const on = !!st.enabled, rate = st.rate_per_min;
    const load = st.load && typeof st.load === "object" ? Object.values(st.load).reduce((s, n) => s + (Number(n) || 0), 0) : null;
    const body = this.sw("gate", on, "<b>MCP-шлюз</b>", on ? "работает: клиенты с токеном видят инструменты хаба" : "выключен: адрес отвечает 404, как будто его нет", "", "big") + `
      <div class="mcpp-kv"><span class="muted small">Адрес</span><code class="mono mcpp-url">${esc(this.url())}</code><button type="button" class="btn sm ghost" data-act="copy-url" title="Копировать адрес">📋</button></div>
      <div class="mcpp-kv"><span class="muted small">Протокол</span><span class="row wrap">${(st.protocol_versions || []).map(v => `<span class="badge">${esc(v)}</span>`).join("") || '<span class="muted small">—</span>'}</span></div>
      ${rate != null ? this.slider("rate", "Лимит запросов в минуту на токен", rate, "Сверх лимита клиент получает 429 и ждёт 10 с. Больше 600 — в числовом поле (до 10 000).")
        : this.note("Лимит запросов меняется только в новой версии хаба — сейчас действует значение из настроек.")}
      ${load != null ? `<div class="small muted">Нагрузка: <b class="mono">${esc(load)}</b> запр. за последнюю минуту по всем токенам</div>` : ""}`;
    return this.card("gate", "🛡 Шлюз", on ? '<span class="badge ok">включён</span>' : '<span class="badge">выключен</span>', body);
  },
  // список инструментов по scope; read_only/destructive — подсказки MCP (annotations)
  toolsHtml(status) {
    const st = status || {};
    if (!Array.isArray(st.tools)) return this.note("Список инструментов появится после обновления хаба (поле status.tools).");
    const canSet = Array.isArray(st.disabled_tools);
    const off = new Set(this.wantDisabled || st.disabled_tools || []);
    const groups = {};
    for (const t of st.tools) (groups[t.scope] || (groups[t.scope] = [])).push(t);
    const titles = { read: ["📖 Чтение", "scope read: состояние хаба, узлы, модели, общие чаты"], code: ["🛠 Код", "scope code: сессии разработки в своих ветках; сливает их только человек"],
      hub_edit: ["✏ Правка хаба", "scope hub_edit: чтение и правка отдельных файлов исходников работающего хаба"],
      hub_dev: ["⚡ Разработчик хаба", "scope hub_dev: рабочая папка хаба, команды без подтверждения, перезапуск боевого хаба"] };
    const order = Object.keys(groups).sort((a, b) => (a === "read" ? -1 : b === "read" ? 1 : a < b ? -1 : 1));
    const html = order.map(scope => {
      const items = groups[scope], on = items.filter(t => !off.has(t.name)).length;
      const [title, hint] = titles[scope] || ["scope " + scope, ""];
      return `<div class="mcpp-tgroup" data-scope="${esc(scope)}">
          <div class="mcpp-tgroup-h"><b>${esc(title)}</b><span class="small muted">${on} из ${items.length}</span><span class="grow"></span>
            ${canSet ? `<button type="button" class="btn sm ghost" data-act="tools-scope" data-scope="${esc(scope)}" data-on="1">все вкл</button><button type="button" class="btn sm ghost" data-act="tools-scope" data-scope="${esc(scope)}" data-on="0">все выкл</button>` : ""}</div>
          ${hint ? `<div class="small muted">${esc(hint)}</div>` : ""}
          <div class="mcpp-tools">${items.map(t => {
            const enabled = !off.has(t.name);
            const kind = t.read_only ? '<span class="badge ok">только чтение</span>' : t.destructive ? '<span class="badge err">разрушающий</span>' : '<span class="badge warn">запись</span>';
            return `<label class="mcpp-tool ${enabled ? "" : "off"}"><span class="switch"><input type="checkbox" data-sw="tool" data-tool="${esc(t.name)}" ${enabled ? "checked" : ""} ${canSet ? "" : "disabled"} aria-label="${esc(t.title || t.name)}"><span class="slider"></span></span>
                <span class="mcpp-tname"><b>${esc(t.title || t.name)}</b><span class="mono muted">${esc(t.name)}</span></span>${kind}</label>`;
          }).join("")}</div></div>`;
    }).join("");
    return html + (canSet ? "" : this.note("Выключать инструменты можно только в новой версии хаба (set_tools)."));
  },
  toolsCard(st) {
    const n = Array.isArray(st.tools) ? st.tools.length : 0, off = (this.wantDisabled || st.disabled_tools || []).length;
    return this.card("tools", "🧰 Инструменты", n ? `<span class="small muted">включено ${n - off} из ${n}</span>` : "", this.toolsHtml(st) +
      '<div class="small muted">Выключенный инструмент пропадает из tools/list, а его вызов отклоняется — без перезапуска хаба.</div>');
  },
  tokensHtml(st) {
    const toks = st.tokens || [], load = st.load && typeof st.load === "object" ? st.load : null, rate = Number(st.rate_per_min) || 0;
    const rows = toks.map(t => {
      const n = load ? Number(load[t.id]) || 0 : null, pct = n != null && rate ? Math.min(100, Math.round(n / rate * 100)) : 0;
      return `<div class="mcpp-tok" data-tid="${esc(t.id)}">
          <div class="mcpp-tok-h"><b>${esc(t.name)}</b><span class="grow"></span>
            <button type="button" class="btn sm danger" data-act="revoke">Отозвать</button></div>
          <div class="mcpp-tok-sc" role="group" aria-label="Права токена «${esc(t.name)}»">${this.TOK_SCOPES.map(([s, tip]) =>
            `<label class="row small" title="${esc(tip)}"><input type="checkbox" data-tok-scope="${s}" ${(t.scopes || []).includes(s) ? "checked" : ""}> ${s}${s === "read" ? "" : " ⚠"}</label>`).join("")}</div>
          <div class="small muted">создан ${esc(fmtDate(t.created))} · ${t.last_used ? "последний вызов " + esc(fmtDate(t.last_used)) : "ещё не использовался"}${n != null ? ` · <b class="mono">${n}</b> запр./мин` : ""} · <span class="mono">${esc(t.id)}</span></div>
          ${n != null && rate ? `<div class="mcpp-load ${pct >= 80 ? "hot" : ""}" title="${pct}% лимита"><i style="width:${pct}%"></i></div>` : ""}
        </div>`;
    }).join("");
    const form = `<div class="mcpp-issue">
        <input type="text" data-in="tokname" maxlength="60" value="${esc(this.tokName)}" placeholder="Имя: ноутбук, Claude Desktop…" aria-label="Имя нового токена">
        <label class="row small"><input type="checkbox" data-scope-chk="read" ${this.scopes.read ? "checked" : ""}> read — читать состояние</label>
        <label class="row small" title="Сессии разработки: правка, коммиты и команды в своих ветках"><input type="checkbox" data-scope-chk="code" ${this.scopes.code ? "checked" : ""}> code — правка кода ⚠</label>
        <label class="row small"><input type="checkbox" data-scope-chk="hub_edit" ${this.scopes.hub_edit ? "checked" : ""}> hub_edit — прямая правка исходников работающего хаба ⚠</label>
        <label class="row small" title="Соразработчик хаба: правки в рабочей папке, команды без подтверждения, перезапуск боевого хаба"><input type="checkbox" data-scope-chk="hub_dev" ${this.scopes.hub_dev ? "checked" : ""}> hub_dev — полный доступ разработчика: код, команды, перезапуск ⚠</label>
        <button type="button" class="btn sm primary" data-act="issue" ${this.issuing ? "disabled" : ""}>🔑 Выпустить токен</button>
      </div>`;
    return this.card("tokens", "🔑 Токены", `<span class="small muted">${toks.length} из 20</span>`,
      (rows || '<div class="muted small">Токенов нет — клиенты MCP пока не подключены.</div>') + form);
  },
  originsHtml(st) {
    const cur = st.allowed_origins || [];
    let body;
    if (this.originDraft) {
      const d = this.originDraft;
      body = `<div class="mcpp-orig">${d.map((o, i) => `<div class="mcpp-orig-row"><input type="text" data-origin="${i}" value="${esc(o)}" placeholder="https://host:port" spellcheck="false" aria-label="Origin ${i + 1}">
            <button type="button" class="btn sm ghost" data-act="origin-del" data-i="${i}" title="Убрать">✕</button></div>`).join("") || '<div class="muted small">Список пуст.</div>'}</div>
        <div class="row wrap"><button type="button" class="btn sm" data-act="origin-add" ${d.length >= 10 ? "disabled" : ""}>＋ адрес</button><span class="grow"></span>
          <button type="button" class="btn sm" data-act="origin-cancel">Отмена</button><button type="button" class="btn sm primary" data-act="origin-save">💾 Сохранить</button></div>`;
    } else {
      body = `<div class="row wrap">${cur.map(o => `<span class="chip mono">${esc(o)}</span>`).join("") || '<span class="muted small">не заданы</span>'}<span class="grow"></span>
          <button type="button" class="btn sm" data-act="origin-edit">✎ Изменить</button></div>`;
    }
    return this.card("origins", "🌐 Разрешённые Origin", `<span class="small muted">${cur.length} из 10</span>`, body +
      '<div class="small muted">Только для браузерных клиентов MCP. Адрес вида https://host[:port] без пути; CLI и stdio Origin не посылают и работают без списка.</div>');
  },
  recentHtml(st) {
    let body;
    if (!Array.isArray(st.recent)) body = this.note("Журнал вызовов появится после обновления хаба (поле status.recent).");
    else if (!st.recent.length) body = '<div class="muted small">Вызовов пока не было.</div>';
    else {
      const rows = [...st.recent].sort((a, b) => String(b.ts || "").localeCompare(String(a.ts || ""))).map(e => {
        const [label, cls] = this.EVENTS[e.event] || [e.event, ""];
        return `<tr><td class="mono">${esc(fmtDate(e.ts))}</td><td><span class="mcpp-ev ${cls}">${esc(label)}</span></td><td class="mono small">${esc(e.detail || "")}</td></tr>`;
      }).join("");
      body = `<div class="mcpp-recent"><table class="tbl"><tr><th>Время</th><th>Событие</th><th>Подробности</th></tr>${rows}</table></div>`;
    }
    return this.card("recent", "🧾 Последние вызовы", '<span class="small muted">из журнала безопасности</span>', body, "wide");
  },
  skyHtml() {
    const s = this.skySettings();
    const err = typeof Term !== "undefined" ? Term.skyErr : "";
    if (!s) return this.card("sky", "☁ Облако (Sky)", "", err ? this.note("Настройки облака недоступны: " + esc(err), "err") : '<div class="muted small">Загружаю настройки облака…</div>');
    const body = `<div class="mcpp-sws">
        ${this.sw("sky.enabled", !!s.enabled, "<b>Облако включено</b>", "выключено — наружу не уходит ничего")}
        ${this.sw("sky.redact", s.redact !== false, "Вычищать ключи, пароли и токены", "перед каждой отправкой в облако")}
        ${this.sw("sky.redact_ips", !!s.redact_ips, "Скрывать адреса сети и имена тейлнета", "")}
        ${this.sw("sky.fallback", s.fallback !== false, "Запасная нейросеть", "при сбое — следующая по приоритету")}
      </div>
      <div class="mcpp-kv"><span class="small">Отправка в облако</span>${this.seg("sky.approve", s.approve || "auto", [["auto", "сразу"], ["confirm", "после подтверждения", "Администратор подтверждает каждую отправку"]])}</div>
      ${this.slider("sky.max_calls", "Обращений к облаку за задачу", s.max_calls, "0 — узлы облако не зовут")}
      ${this.slider("sky.max_context_chars", "Символов в облако за раз", s.max_context_chars)}
      ${this.slider("sky.max_answer_chars", "Символов ответа узлу", s.max_answer_chars)}
      <div class="small muted">Ключи и сами нейросети — во вкладке <button type="button" class="btn sm ghost" data-act="to-cloud">🔑 Подключения</button></div>`;
    return this.card("sky", "☁ Облако (Sky)", s.enabled ? '<span class="badge ok">включено</span>' : '<span class="badge">выключено</span>', body);
  },
  execHtml() {
    const t = this.toolsSettings();
    if (!t) return this.card("exec", "⌨ Команды узлам (Агент ПК)", "", '<div class="muted small">Настройки хаба ещё не загружены.</div>');
    const ap = t.approve === "auto" ? "auto" : "confirm", gui = t.gui_approve === "confirm" ? "confirm" : "auto";
    const body = `
      <div class="mcpp-kv"><span class="small">Команды LLM на узлах</span>${this.seg("tools.approve", ap, [["confirm", "подтверждать", "Каждая команда ждёт вашего подтверждения"], ["auto", "сразу ⚠", "Команды выполняются без подтверждения"]])}</div>
      ${ap === "auto" ? this.note("Команды выполняются без подтверждения — на узлах с «Агентом ПК» модель действует сама.", "warn") : ""}
      <div class="mcpp-kv"><span class="small">Действия GUI (Dev Mode)</span>${this.seg("tools.gui_approve", gui, [["confirm", "подтверждать"], ["auto", "без одобрений"]])}</div>
      ${this.slider("tools.timeout_s", "Таймаут одной команды", t.timeout_s ?? 120)}
      ${this.slider("tools.max_steps", "Шагов агента за задачу", t.max_steps ?? 8)}`;
    return this.card("exec", "⌨ Команды узлам (Агент ПК)", ap === "auto" ? '<span class="badge warn">без подтверждения</span>' : '<span class="badge ok">с подтверждением</span>', body);
  },
  sections() {
    const out = [], sup = this.isSuper(), st = this.st;
    if (sup && st) out.push(["gate", this.gateHtml(st)], ["tools", this.toolsCard(st)], ["tokens", this.tokensHtml(st)], ["origins", this.originsHtml(st)]);
    else if (sup) out.push(["gate", this.card("gate", "🛡 Шлюз", "", this.err
      ? this.note(`Нет ответа шлюза: ${esc(this.err)} <button type="button" class="btn sm" data-act="refresh">⟳ Повторить</button>`, "err")
      : '<div class="muted small">Загружаю состояние шлюза…</div>')]);
    else out.push(["nosuper", this.card("nosuper", "🔒 Шлюз MCP", "", '<div class="small">Шлюз, инструменты, токены и журнал вызовов видит только супер-администратор (проверка — на сервере). Ниже — настройки облака и команд узлам: они доступны администратору.</div>')]);
    out.push(["sky", this.skyHtml()], ["exec", this.execHtml()]);
    if (sup && st) out.push(["recent", this.recentHtml(st)]);
    return out;
  },
  // ввод в секции (ползунок тянут, имя печатают) — фоновая перерисовка её не трогает
  busySec(node, key) {
    const ae = typeof document !== "undefined" ? document.activeElement : null;
    if (ae && node.contains(ae) && /^(INPUT|TEXTAREA|SELECT)$/.test(ae.tagName)) return true;
    return Object.keys(this.debounce).some(k => node.querySelector(`[data-ctl="${k}"]`)) || (key === "tools" && !!this.inflight.tools_set);
  },
  render(force) {
    const el = this.el;
    if (!el) return;
    if (force) this.sig = {};
    let root = el.querySelector(".mcpp");
    if (!root) { el.innerHTML = '<div class="mcpp"><div class="mcpp-top"></div><div class="mcpp-grid"></div></div>'; root = el.querySelector(".mcpp"); this.sig = {}; }
    const top = this.topHtml();
    if (this.sig._top !== top) { root.querySelector(".mcpp-top").innerHTML = top; this.sig._top = top; }
    const grid = root.querySelector(".mcpp-grid"), secs = this.sections(), want = new Set(secs.map(s => s[0]));
    for (const c of [...grid.children]) if (!want.has(c.dataset.sec)) { delete this.sig[c.dataset.sec]; c.remove(); }
    let prev = null;
    for (const [key, html] of secs) {
      let node = null;
      for (const c of grid.children) if (c.dataset.sec === key) { node = c; break; }
      if (!node || (this.sig[key] !== html && (this.forceSecs.has(key) || !this.busySec(node, key)))) {
        const tmp = document.createElement("div"); tmp.innerHTML = html;
        const fresh = tmp.firstElementChild;
        if (node) node.replaceWith(fresh); else grid.appendChild(fresh);
        node = fresh; this.sig[key] = html; this.forceSecs.delete(key);
      }
      const next = prev ? prev.nextSibling : grid.firstChild;
      if (node !== next) grid.insertBefore(node, next);
      prev = node;
    }
  },
  forceSec(key) { this.forceSecs.add(key); delete this.sig[key]; if (this.el) this.render(); },
  secOf(key) { return key === "rate" ? "gate" : key === "tools_set" ? "tools" : key.split(".")[0] === "sky" ? "sky" : "exec"; },

  // ---- ползунки: живое значение, запрос с задержкой и по отпусканию ---------------------------
  sync(key, v, from) {
    if (!this.el) return;
    const c = this.CTL[key];
    const out = this.el.querySelector(`[data-out="${key}"]`); if (out) out.textContent = this.fmtNum(v, c.unit);
    const rng = this.el.querySelector(`[data-rng="${key}"]`); if (rng && from !== "rng") rng.value = String(Math.min(c.hi, v));
    const num = this.el.querySelector(`[data-num="${key}"]`); if (num && from !== "num") num.value = String(v);
  },
  queue(key, v) {
    clearTimeout(this.debounce[key]);
    this.debounce[key] = setTimeout(() => { delete this.debounce[key]; this.apply(key, v); }, 600);
  },
  flush(key, v) {
    if (key in this.debounce) { clearTimeout(this.debounce[key]); delete this.debounce[key]; }
    return this.apply(key, v);
  },
  // один запрос на ключ за раз; пока он в пути — запоминается только последнее значение
  async apply(key, v) {
    if (this.inflight[key]) { this.queued[key] = v; return; }
    if (this.same(this.current(key), v)) return;
    this.inflight[key] = true;
    try {
      await this.send(key, v);
    } catch (e) {
      UI.toast("Не сохранилось: " + esc(e.message || "ошибка"), "err", 5000);
      if (key === "tools_set") this.wantDisabled = null;
      this.forceSec(this.secOf(key));
    } finally {
      delete this.inflight[key];
      if (key in this.queued) { const q = this.queued[key]; delete this.queued[key]; await this.apply(key, q); }
      else if (key === "tools_set") { this.wantDisabled = null; this.forceSec("tools"); }
    }
  },
  async send(key, v) {
    if (key === "rate") {
      this.setStatus(await api("/api/mcp/admin", { action: "set_rate", rate_per_min: v }));
      UI.toast(`Лимит: ${esc(this.fmtNum(v))} запросов в минуту на токен`, "ok", 1600);
    } else if (key === "tools_set") {
      this.setStatus(await api("/api/mcp/admin", { action: "set_tools", disabled_tools: v }));
    } else {
      const [sec, f] = key.split(".");
      const r = await api("/api/settings", { [sec]: { [f]: v } });       // частичное обновление раздела
      if (sec === "sky") { if (typeof Term !== "undefined" && Term.refreshSky) await Term.refreshSky(); }
      else if (typeof State !== "undefined" && State.settings) State.settings.tools = { ...(State.settings.tools || {}), ...((r && r.settings && r.settings.tools) || { [f]: v }) };
      if (this.CTL[key]) UI.toast("Сохранено", "ok", 1200);
    }
    // ползунок под рукой не перерисовываем; переключатель и сегмент — сразу, чтобы показать принятое значение
    if (!this.el) return;
    if (this.CTL[key]) this.render(); else this.forceSec(this.secOf(key));
  },

  // ---- переключатели и кнопки -------------------------------------------------------------
  onSwitch(t) {
    const k = t.dataset.sw, on = !!t.checked;
    if (k === "gate") return this.gate(on, t);
    if (k === "tool") return this.toggleTool(t.dataset.tool, on);
    if (k === "sky.redact" && !on) {
      t.checked = true;           // ослабление защиты — только после явного «да»
      return UI.confirm("Не вычищать секреты?", "Ключи, пароли и токены из задач будут уходить в облако как есть. Выключить вычистку?", () => this.apply(k, false), "Выключить");
    }
    if (k.startsWith("sky.") || k.startsWith("tools.")) return this.apply(k, on);
  },
  async gate(on, input) {
    try {
      this.setStatus(await api("/api/mcp/admin", { action: on ? "enable" : "disable" }));
      UI.toast(on ? "MCP-шлюз включён" : "MCP-шлюз выключен", on ? "ok" : "", 2000);
    } catch (e) {
      if (input) input.checked = !on;
      UI.toast("Не удалось: " + esc(e.message || "ошибка"), "err");
    }
    this.forceSec("gate");
  },
  toggleTool(name, on) {
    if (!this.st || !name) return;
    const off = new Set(this.wantDisabled || this.st.disabled_tools || []);
    if (on) off.delete(name); else off.add(name);
    this.wantDisabled = [...off].sort();
    return this.apply("tools_set", this.wantDisabled);
  },
  toolsScope(scope, on) {
    if (!this.st || !Array.isArray(this.st.tools)) return;
    const off = new Set(this.wantDisabled || this.st.disabled_tools || []);
    for (const t of this.st.tools) if (t.scope === scope) { if (on) off.delete(t.name); else off.add(t.name); }
    this.wantDisabled = [...off].sort();
    this.forceSec("tools");
    return this.apply("tools_set", this.wantDisabled);
  },
  setSeg(key, val) {
    if (key === "tools.approve" && val === "auto") {
      return UI.confirm("Команды без подтверждения", "Модель сможет выполнять команды на узлах с «Агентом ПК» сразу, без вашего подтверждения. Включить?", () => this.apply(key, "auto"), "Включить");
    }
    if (["sky.approve", "tools.approve", "tools.gui_approve"].includes(key) && ["auto", "confirm"].includes(val)) return this.apply(key, val);
  },
  act(a, b) {
    switch (a) {
      case "seg": return this.setSeg(b.dataset.key, b.dataset.val);
      case "refresh": return this.refresh();
      case "copy-url": return this.copy(this.url());
      case "issue": return this.issue();
      case "revoke": { const row = b.closest("[data-tid]"); return row ? this.revoke(row.dataset.tid) : null; }
      case "tools-scope": return this.toolsScope(b.dataset.scope, b.dataset.on === "1");
      case "origin-edit": this.originDraft = [...((this.st && this.st.allowed_origins) || [])]; if (!this.originDraft.length) this.originDraft.push(""); return this.forceSec("origins");
      case "origin-add": if (this.originDraft && this.originDraft.length < 10) this.originDraft.push(""); return this.forceSec("origins");
      case "origin-del": if (this.originDraft) this.originDraft.splice(+b.dataset.i, 1); return this.forceSec("origins");
      case "origin-cancel": this.originDraft = null; return this.forceSec("origins");
      case "origin-save": return this.saveOrigins();
      case "to-cloud": if (typeof Term !== "undefined") Term.showSub("cloud"); return;
    }
  },
  copy(text) {
    if (typeof navigator === "undefined" || !navigator.clipboard) { UI.toast("Буфер обмена недоступен — выделите текст вручную", "warn"); return; }
    navigator.clipboard.writeText(text).then(() => UI.toast("Скопировано", "ok", 1200), () => UI.toast("Не удалось скопировать", "err"));
  },
  async saveOrigins() {
    if (!this.originDraft) return;
    const list = [...new Set(this.originDraft.map(o => String(o || "").trim().replace(/\/+$/, "")).filter(Boolean))];
    const bad = list.filter(o => !this.ORIGIN_RE.test(o));
    if (bad.length) { UI.toast("Неверный адрес: " + esc(bad.join(", ")) + " — нужен https://host[:port] без пути", "warn", 5000); return; }
    if (list.length > 10) { UI.toast("Не больше 10 адресов", "warn"); return; }
    try {
      this.setStatus(await api("/api/mcp/admin", { action: "set_origins", allowed_origins: list }));
      this.originDraft = null;
      UI.toast("Origin сохранены", "ok", 1600);
    } catch (e) { UI.toast("Не сохранилось: " + esc(e.message || "ошибка"), "err"); }
    this.forceSec("origins");
  },
  // ---- права выданного токена: меняются без перевыпуска, действуют со следующего вызова клиента ----
  TOK_SCOPES: [["read", "читать состояние хаба, узлы, модели, общие чаты"],
    ["code", "сессии разработки: правка, коммиты и команды в своих ветках; сливает только человек"],
    ["hub_edit", "прямая правка исходников работающего хаба"],
    ["hub_dev", "полный доступ разработчика: правки в рабочей папке хаба, команды без подтверждения, перезапуск боевого хаба"]],
  setTokScope(id, scope, on, box) {
    const t = ((this.st && this.st.tokens) || []).find(x => x.id === id);
    if (!t) return;
    const next = new Set(t.scopes || []);
    if (on) next.add(scope); else next.delete(scope);
    const undo = () => { box.checked = !on; };
    if (!next.size) { undo(); UI.toast("Нужно хотя бы одно право — чтобы закрыть доступ совсем, отзовите токен", "warn", 3500); return; }
    const send = async () => {
      try { this.setStatus(await api("/api/mcp/admin", { action: "set_scopes", id, scopes: [...next] })); UI.toast(`Права «${esc(t.name)}»: ${esc([...next].sort().join(", "))}`, "ok", 1800); return true; }
      catch (e) { undo(); UI.toast("Не изменилось: " + esc(e.message || "ошибка"), "err"); }
      finally { this.forceSec("tokens"); }
    };
    if (!on) return send();          // отнять право безопасно: действует сразу, на следующем вызове клиента
    const warn = scope === "hub_dev" ? this.devWarn(t.name) : scope === "hub_edit"
      ? `Клиент с токеном «${esc(t.name)}» сможет прямо менять исходники основного checkout работающего хаба.`
      : scope === "code" ? `Клиент с токеном «${esc(t.name)}» сможет создавать сессии разработки, править файлы в их ветках и делать коммиты. Сливает ветки только человек.` : "";
    if (!warn) return send();
    let done = false;
    UI.confirm("Добавить право «" + scope + "»", warn + "<br><br>Хаб попросит пароль владельца. Добавить?", async () => { done = true; await send(); }, "Добавить");
    // «Отмена» просто закрывает окно (UI.modal без колбэка отмены) — тогда вернуть галочку
    const m = document.getElementById("modal");
    if (m) { const watch = setInterval(() => { if (!m.classList.contains("open")) { clearInterval(watch); if (!done) undo(); } }, 250); }
  },

  devWarn(name) {
    return `Клиент с токеном «${esc(name)}» станет соразработчиком хаба с полным доступом: правит файлы прямо в рабочей папке, запускает любые команды PowerShell на этом ПК без подтверждения человеком и может перезапустить боевой хаб. Это доступ к компьютеру от имени пользователя хаба. Выдавайте только своему клиенту.`;
  },

  revoke(id) {
    const t = ((this.st && this.st.tokens) || []).find(x => x.id === id);
    if (!t) return;
    UI.confirm("Отозвать токен", `Клиенты с токеном «${esc(t.name)}» сразу потеряют доступ к шлюзу.`, async () => {
      try { this.setStatus(await api("/api/mcp/admin", { action: "revoke", id })); UI.toast("Токен отозван", "ok", 1600); }
      catch (e) { UI.toast("Не удалось: " + esc(e.message || "ошибка"), "err"); }
      this.forceSec("tokens");
    }, "Отозвать");
  },

  // ---- выпуск токена: показ один раз ------------------------------------------------------
  issue() {
    const name = String(this.tokName || "").trim();
    const scopes = Object.keys(this.scopes).filter(s => this.scopes[s]);
    if (!name) { UI.toast("Назовите токен — по имени его потом узнают в списке", "warn"); return; }
    if (!scopes.length) { UI.toast("Отметьте хотя бы одно право", "warn"); return; }
    if (scopes.includes("hub_dev")) {
      return UI.confirm("Полный доступ разработчика", this.devWarn(name) + "<br><br>Хаб попросит пароль владельца. Выпустить?",
        async () => ((await this.doIssue(name, scopes)) ? true : undefined), "Выпустить");
    }
    if (scopes.includes("hub_edit")) {
      return UI.confirm("Прямая правка хаба", `Токен «${esc(name)}» даст клиенту право прямо менять исходники основного checkout. Изменения web видны работающему хабу сразу. Выдавайте его только доверенному клиенту. Выпустить?`,
        async () => ((await this.doIssue(name, scopes)) ? true : undefined), "Выпустить");
    }
    if (scopes.includes("code")) {
      // окно подтверждения сменится окном с токеном — true не даёт UI.modal закрыть его сразу
      return UI.confirm("Право «code»", `Клиент с этим токеном сможет создавать сессии разработки, править и удалять файлы в их ветках, делать коммиты и предлагать команды (команды — только после подтверждения человеком). Сливает ветки только человек.<br><br>Выпустить токен «${esc(name)}» с правом code?`,
        async () => ((await this.doIssue(name, scopes)) ? true : undefined), "Выпустить");
    }
    return this.doIssue(name, scopes);
  },
  async doIssue(name, scopes) {
    if (this.issuing) return false;
    this.issuing = true;
    try {
      const r = await api("/api/mcp/admin", { action: "issue", name, scopes });
      if (!r || !r.token) throw new Error("хаб не вернул токен");
      this.showToken(r.token, r.record || { name, scopes });
      this.tokName = ""; this.scopes = { read: true, code: false, hub_edit: false, hub_dev: false };
      return true;
    } catch (e) {
      UI.toast("Токен не выпущен: " + esc(e.message || "ошибка"), "err", 5000);
      return false;
    } finally {
      this.issuing = false;
      this.forceSec("tokens");
      this.refresh();
    }
  },
  tokenHtml(token, rec) {
    const url = this.url();
    const http = JSON.stringify({ mcpServers: { blackfox: { type: "http", url, headers: { Authorization: "Bearer " + token } } } }, null, 2);
    const cli = `claude mcp add --transport http blackfox ${url} --header "Authorization: Bearer ${token}"`;
    const stdio = JSON.stringify({ hub_url: this.origin(), token }, null, 2);
    const block = (k, title, text) => `<div class="mcpp-snip"><div class="mcpp-snip-h small"><span>${title}</span><button type="button" class="btn sm" data-mcpp-copy="${k}">📋 Копировать</button></div><pre class="tool-out" data-mcpp-snip="${k}">${esc(text)}</pre></div>`;
    return `<div class="mcpp-tokmodal" data-mcpp-token="1">
        <div class="small">Скопируйте токен сейчас: он показывается <b>один раз</b>, на хабе хранится только его хеш. Права: ${(rec.scopes || []).map(s => `<span class="badge ${s === "code" ? "warn" : ""}">${esc(s)}</span>`).join(" ")}</div>
        ${block("tok", "Токен", token)}
        ${block("http", "HTTP-клиент — файл .mcp.json (Claude Code, Cursor и другие)", http)}
        ${block("cli", "Claude Code одной командой", cli)}
        ${block("stdio", "stdio — файл blackfox_mcp.json рядом с blackfox_mcp_stdio.py", stdio)}
        ${block("cmd", "…и команда запуска клиента", "python blackfox_mcp_stdio.py --config blackfox_mcp.json")}
        ${this.st && !this.st.enabled ? this.note("Шлюз сейчас выключен — включите его в разделе «Шлюз», иначе клиент получит 404.", "warn") : ""}
      </div>`;
  },
  showToken(token, rec) {
    UI.info("🔑 Токен MCP: " + String(rec.name || ""), this.tokenHtml(token, rec), true);
    const body = $("modalBody");
    body.querySelectorAll("[data-mcpp-copy]").forEach(b => {
      b.onclick = () => { const pre = body.querySelector(`[data-mcpp-snip="${b.dataset.mcppCopy}"]`); if (pre) this.copy(pre.textContent); };
    });
    this.watchModal();
  },
  // окно закрыли — токен стирается из разметки (в памяти модуля его нет)
  watchModal() {
    const modal = $("modal"), body = $("modalBody");
    if (!modal || !body) return;
    const wipe = () => { if (body.querySelector("[data-mcpp-token]")) body.innerHTML = ""; };
    const closed = () => !modal.classList.contains("open");
    if (typeof MutationObserver !== "undefined") {
      const mo = new MutationObserver(() => {
        if (closed()) { mo.disconnect(); wipe(); }
        else if (!body.querySelector("[data-mcpp-token]")) mo.disconnect();     // окно заняли другим содержимым
      });
      mo.observe(modal, { attributes: true, attributeFilter: ["class"] });
      mo.observe(body, { childList: true });
    } else {
      const t = setInterval(() => {
        if (closed()) { clearInterval(t); wipe(); }
        else if (!body.querySelector("[data-mcpp-token]")) clearInterval(t);
      }, 500);
    }
  },
};
// terminal.js монтирует модули через window[имя]; верхний const свойством window не становится
if (typeof window !== "undefined") window.McpPanel = McpPanel;
