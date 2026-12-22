"use strict";
// ---------------------------------------------------------------------------
// Пакет «Инструменты» (web/toolbox.js): единый модуль интерфейса поверх POST /api/toolbox.
// Рисует в любой переданный контейнер: используется во вкладке хаба «🧰 Инструменты» (#toolboxRoot)
// и в правой панели «Чата ИИ» (#clPaneBody, кнопка 🛠 в шапке и команда /tools).
// Все динамические строки проходят строго через tbEsc() или textContent — никакого сырого innerHTML.
// ---------------------------------------------------------------------------

const tbEsc = (s) => {
  if (typeof esc === "function") return esc(s);
  return String(s ?? "")
    .replace(/&/g, "&amp;")
    .replace(/</g, "&lt;")
    .replace(/>/g, "&gt;")
    .replace(/"/g, "&quot;")
    .replace(/'/g, "&#39;");
};

const Toolbox = {
  MAX_FILES_BYTES: 24 * 1024 * 1024,
  MAX_FILES_COUNT: 20,
  MAX_CHAIN_STEPS: 10,

  RISK_INFO: {
    safe: {
      cls: "risk-safe",
      label: "Обычный доступ · данные из формы",
      title: "Вычисление только над данными, которые вы ввели или приложили в форме",
    },
    net: {
      cls: "risk-net",
      label: "Сеть · администратор",
      title: "Инструмент обращается к сети с машины хаба (доступно администраторам)",
    },
    system: {
      cls: "risk-system",
      label: "Система · супер-админ",
      title: "Чтение состояния и файлов машины хаба или запуск внешних программ (только супер-админ)",
    },
    change: {
      cls: "risk-change",
      label: "Изменение · супер-админ + пароль",
      title: "Изменение на машине хаба: требует роли супер-админа и повторного подтверждения паролем",
    },
  },

  root: null,
  opts: {},
  tab: "catalog",
  loading: false,
  loadError: "",
  tools: [],
  categories: [],
  programs: null,
  budget: null,
  dailyLimit: null,
  dailyUsed: null,
  dailyRemaining: null,

  search: "",
  category: "all",
  selectedToolId: "",
  detailOpen: false,
  pendingQuery: "",

  formValues: new Map(),
  formFiles: new Map(),
  fieldErrors: new Map(),

  running: false,
  runError: "",
  lastResult: null,

  chains: [],
  chainsLoaded: false,
  chainDraft: { id: "", title: "", steps: [] },
  chainRunning: false,
  chainError: "",
  chainNotice: "",
  chainResult: null,

  history: [],
  historyLoaded: false,

  installInfo: null,
  installError: "",
  installTimer: 0,

  apps: null,
  appsLoaded: false,
  appsError: "",
  appOpeningId: "",
  appOpenError: "",

  // ---- определение роли и окружения ----
  role() {
    if (this.opts && this.opts.role) return this.opts.role;
    if (typeof CL !== "undefined" && CL.data && CL.data.role) return CL.data.role;
    if (typeof State !== "undefined" && State.you && State.you.role) return State.you.role;
    if (typeof Auth !== "undefined" && Auth.role) return Auth.role;
    if (typeof State !== "undefined" && State.isSuperAdmin) return "super_admin";
    if (typeof State !== "undefined" && State.isAdmin) return "admin";
    return "user";
  },

  isSuperAdmin() {
    const r = this.role();
    if (r === "super_admin" || r === "dev_admin") return true;
    return typeof State !== "undefined" && !!State.isSuperAdmin;
  },

  isAdmin() {
    if (this.isSuperAdmin()) return true;
    const r = this.role();
    if (r === "admin") return true;
    if (Array.isArray(this.programs)) return true;
    return typeof State !== "undefined" && !!State.isAdmin;
  },

  isInChat() {
    if (this.opts && this.opts.inChat !== undefined) return !!this.opts.inChat;
    return typeof CL !== "undefined" && !!CL.act;
  },

  toast(msg, kind = "") {
    if (typeof CL !== "undefined" && typeof CL.toast === "function") return CL.toast(String(msg || ""), kind);
    if (typeof UI !== "undefined" && typeof UI.toast === "function") return UI.toast(tbEsc(String(msg || "")), kind);
  },

  fmtBytes(bytes) {
    const b = Number(bytes) || 0;
    if (b <= 0) return "0 Б";
    if (b >= 1024 * 1024) return (b / (1024 * 1024)).toFixed(1) + " МБ";
    if (b >= 1024) return Math.max(1, Math.round(b / 1024)) + " КБ";
    return b + " Б";
  },

  fmtDuration(ms) {
    if (ms == null) return "—";
    const n = Number(ms) || 0;
    return n >= 1000 ? (n / 1000).toFixed(1) + " с" : n + " мс";
  },

  fmtStamp(iso) {
    if (!iso) return "";
    if (typeof fmtDate === "function") return fmtDate(iso);
    const d = new Date(iso);
    if (isNaN(d)) return String(iso);
    return d.toLocaleString("ru-RU", { day: "2-digit", month: "2-digit", hour: "2-digit", minute: "2-digit" });
  },

  // ---- вызов POST /api/toolbox ----
  async call(action, body = {}) {
    const payload = { action, ...(body || {}) };
    try {
      const res = await api("/api/toolbox", payload);
      if (res && res.error === "stepup_required" && typeof Auth !== "undefined" && typeof Auth.stepup === "function") {
        await Auth.stepup(res.message || "Подтвердите действие паролем супер-админа");
        return await api("/api/toolbox", payload, { noStepup: true });
      }
      return res;
    } catch (err) {
      if (err && (err.error === "stepup_required" || err.message === "stepup_required") && typeof Auth !== "undefined" && typeof Auth.stepup === "function") {
        await Auth.stepup(err.reason || err.message || "Подтвердите действие паролем супер-админа");
        return await api("/api/toolbox", payload, { noStepup: true });
      }
      throw err;
    }
  },

  // ---- точки входа для хаба и «Чата ИИ» ----
  open(container, opts) {
    const box = container || (typeof $ === "function" ? $("toolboxRoot") : null);
    if (!box) return;
    return this.mount(box, { inChat: false, ...(opts || {}) });
  },

  leave() {
    this.stopInstallPoll();
  },

  openChatPane(container) {
    const box = container || (typeof $ === "function" ? $("clPaneBody") : null);
    if (!box) return;
    return this.mount(box, {
      inChat: true,
      onInsert: (text) => this.insertIntoChat(text),
    });
  },

  openInChat(query = "") {
    const q = String(query || "").trim();
    if (q) this.pendingQuery = q;
    if (typeof CL !== "undefined" && typeof CL.togglePane === "function") {
      CL.togglePane(true, "toolbox");
    } else if (typeof $ === "function" && $("clPaneBody")) {
      this.openChatPane($("clPaneBody"));
    }
    if (q && this.tools.length) this.applyQuickQuery(q);
  },

  applyQuickQuery(q) {
    const clean = String(q || "").trim();
    if (!clean) return;
    this.tab = "catalog";
    const exact = this.tools.find(
      (t) => t.id.toLowerCase() === clean.toLowerCase() || t.title.toLowerCase() === clean.toLowerCase()
    );
    if (exact) {
      this.selectTool(exact.id, true);
      this.search = "";
    } else {
      this.search = clean;
      this.category = "all";
      this.detailOpen = false;
      const matches = this.filteredTools();
      if (matches.length === 1) this.selectTool(matches[0].id, true);
    }
    this.render();
  },

  insertIntoChat(text) {
    const str = String(text ?? "").trim();
    if (!str) return false;
    const ta = (typeof $ === "function" && ($("clText") || $("taskInput"))) || null;
    if (!ta) return false;
    const prev = String(ta.value || "");
    ta.value = prev ? prev.replace(/\s*$/, "\n\n") + str : str;
    if (typeof ta.dispatchEvent === "function" && typeof Event !== "undefined") {
      try { ta.dispatchEvent(new Event("input")); } catch (_) {}
    }
    if (typeof Work !== "undefined" && typeof Work.saveDraft === "function") {
      try { Work.saveDraft(); } catch (_) {}
    }
    if (typeof ta.focus === "function") ta.focus();
    this.toast("Результат вставлен в поле сообщения", "ok");
    return true;
  },

  // ---- монтирование в переданный контейнер ----
  async mount(container, opts = {}) {
    if (!container) return;
    const sameRoot = this.root === container;
    this.root = container;
    this.opts = { ...(opts || {}) };
    if (!sameRoot || !container.dataset || container.dataset.tbBound !== "1") {
      this.bindContainer(container);
      if (container.dataset) container.dataset.tbBound = "1";
    }
    if (!this.chainDraft.steps.length) {
      this.resetChainDraft();
    }
    await this.loadCatalog();
    if (this.pendingQuery) {
      const q = this.pendingQuery;
      this.pendingQuery = "";
      this.applyQuickQuery(q);
    }
    return this;
  },

  async loadCatalog() {
    this.loading = true;
    this.loadError = "";
    this.render();
    try {
      const res = await this.call("catalog");
      this.tools = Array.isArray(res.tools) ? res.tools : [];
      this.categories = Array.isArray(res.categories) ? res.categories : [];
      this.programs = Array.isArray(res.programs) ? res.programs : null;
      this.budget = res.budget || null;
      if (res.daily_limit !== undefined) this.dailyLimit = Number(res.daily_limit);
      if (res.daily_used !== undefined) this.dailyUsed = Number(res.daily_used);
      if (res.daily_remaining !== undefined) this.dailyRemaining = Number(res.daily_remaining);

      for (const tool of this.tools) {
        if (!this.formValues.has(tool.id)) {
          this.formValues.set(tool.id, this.defaultValuesFor(tool));
        }
      }
      if (!this.selectedToolId || !this.tools.some((t) => t.id === this.selectedToolId)) {
        this.selectedToolId = this.tools[0] ? this.tools[0].id : "";
      }
      if (!this.chainDraft.steps.length && this.tools.length) {
        this.resetChainDraft();
      } else {
        for (const st of this.chainDraft.steps) {
          if (!st.tool && this.tools[0]) {
            st.tool = this.tools[0].id;
            st.args = this.defaultValuesFor(this.tools[0]);
          }
        }
      }
    } catch (err) {
      this.loadError = err && err.message ? err.message : String(err);
    } finally {
      this.loading = false;
      this.render();
    }
  },

  async loadChains() {
    try {
      const res = await this.call("chains");
      this.chains = Array.isArray(res.chains) ? res.chains : [];
      this.chainsLoaded = true;
    } catch (err) {
      this.chainError = err && err.message ? err.message : String(err);
    }
    this.render();
  },

  async loadHistory() {
    try {
      const res = await this.call("history");
      this.history = Array.isArray(res.history) ? res.history : [];
      this.historyLoaded = true;
    } catch (err) {
      this.loadError = err && err.message ? err.message : String(err);
    }
    this.render();
  },

  // ---- значения по умолчанию и построение формы из params ----
  defaultValuesFor(tool) {
    const out = {};
    if (!tool || !Array.isArray(tool.params)) return out;
    for (const p of tool.params) {
      if (p.default !== undefined && p.default !== null) {
        out[p.name] = p.default;
      } else if (p.type === "bool") {
        out[p.name] = false;
      } else if (p.type === "choice" && Array.isArray(p.choices) && p.choices.length) {
        const first = p.choices[0];
        out[p.name] = Array.isArray(first) ? first[0] : first;
      } else if (p.type === "file" || p.type === "files") {
        out[p.name] = null;
      } else {
        out[p.name] = "";
      }
    }
    return out;
  },

  getTool(toolId) {
    return this.tools.find((t) => t.id === toolId) || null;
  },

  boundsLabel(p) {
    if (p.type !== "int" && p.type !== "float") return "";
    const hasMin = p.min !== undefined && p.min !== null;
    const hasMax = p.max !== undefined && p.max !== null;
    if (hasMin && hasMax) return `от ${tbEsc(p.min)} до ${tbEsc(p.max)}`;
    if (hasMin) return `не меньше ${tbEsc(p.min)}`;
    if (hasMax) return `не больше ${tbEsc(p.max)}`;
    return p.type === "int" ? "целое число" : "число";
  },

  fieldHelpText(p) {
    const base = String(p.help || "").trim();
    if (p.type === "path") {
      const pathNote = "Путь к файлу или папке на машине хаба (доступно только инструментам чтения и настройки системы).";
      return base ? `${base} · ${pathNote}` : pathNote;
    }
    if (p.type === "file" || p.type === "files") {
      const fileNote = "Файлы передаются в запрос локально (суммарно до 24 МБ; в одно поле можно приложить до 20 файлов).";
      return base ? `${base} · ${fileNote}` : fileNote;
    }
    return base;
  },

  buildParamHtml(p, values = {}, opts = {}) {
    const prefix = opts.prefix || `tool:${opts.toolId || ""}`;
    const fieldKey = `${prefix}:${p.name}`;
    const hasVal = values && Object.prototype.hasOwnProperty.call(values, p.name);
    const rawVal = hasVal ? values[p.name] : p.default;
    const reqMark = p.required ? `<span class="tb-req" title="Обязательное поле">*</span>` : "";
    const bounds = this.boundsLabel(p);
    const boundsHtml = bounds ? `<span class="tb-bounds">(${bounds})</span>` : "";
    const helpText = this.fieldHelpText(p);
    const helpHtml = helpText ? `<div class="tb-field-help">${tbEsc(helpText)}</div>` : "";
    const fErr = this.fieldErrors.get(fieldKey);
    const errHtml = fErr ? `<div class="tb-alert err" data-field-err="${tbEsc(fieldKey)}">${tbEsc(fErr)}</div>` : "";

    if (opts.autoFromPrev) {
      return `<div class="tb-field" data-field="${tbEsc(p.name)}">
        <div class="tb-label"><span>${tbEsc(p.label)}</span>${reqMark}</div>
        <div class="tb-auto-note">↳ Сюда автоматически подставится результат предыдущего шага (${p.type === "file" || p.type === "files" ? "выходной файл" : "текстовый ответ"}).</div>
        ${helpHtml}
      </div>`;
    }

    if (p.type === "bool") {
      const checked = rawVal === true || rawVal === "true" || rawVal === 1 || rawVal === "1" || rawVal === "да";
      return `<div class="tb-field" data-field="${tbEsc(p.name)}">
        <label class="tb-check">
          <input title="${tbEsc(helpText || p.label)}" type="checkbox" name="${tbEsc(p.name)}" data-tb-input="${tbEsc(fieldKey)}" data-param="${tbEsc(p.name)}" data-ptype="bool"${checked ? " checked" : ""}>
          <span>${tbEsc(p.label)}</span>
        </label>
        ${helpHtml}${errHtml}
      </div>`;
    }

    let controlHtml = "";
    if (p.type === "text") {
      const textVal = rawVal == null ? "" : String(rawVal);
      controlHtml = `<textarea title="${tbEsc(helpText || p.label)}" name="${tbEsc(p.name)}" rows="4" data-tb-input="${tbEsc(fieldKey)}" data-param="${tbEsc(p.name)}" data-ptype="text"${p.required ? " required" : ""}>${tbEsc(textVal)}</textarea>`;
    } else if (p.type === "choice") {
      const choices = Array.isArray(p.choices) ? p.choices : [];
      const cur = rawVal == null ? (choices[0] ? (Array.isArray(choices[0]) ? choices[0][0] : choices[0]) : "") : String(rawVal);
      const optionsHtml = choices
        .map((c) => {
          const val = Array.isArray(c) ? c[0] : c;
          const label = Array.isArray(c) ? (c[1] !== undefined ? c[1] : c[0]) : c;
          const sel = String(val) === String(cur) ? " selected" : "";
          return `<option value="${tbEsc(val)}"${sel}>${tbEsc(label)}</option>`;
        })
        .join("");
      controlHtml = `<select title="${tbEsc(helpText || p.label)}" name="${tbEsc(p.name)}" data-tb-input="${tbEsc(fieldKey)}" data-param="${tbEsc(p.name)}" data-ptype="choice">${optionsHtml}</select>`;
    } else if (p.type === "int" || p.type === "float") {
      const numVal = rawVal === undefined || rawVal === null ? "" : String(rawVal);
      const minAttr = p.min !== undefined && p.min !== null ? ` min="${tbEsc(p.min)}"` : "";
      const maxAttr = p.max !== undefined && p.max !== null ? ` max="${tbEsc(p.max)}"` : "";
      const stepAttr = p.type === "int" ? ' step="1"' : ' step="any"';
      controlHtml = `<input title="${tbEsc(helpText || p.label)}" type="number" name="${tbEsc(p.name)}" data-tb-input="${tbEsc(fieldKey)}" data-param="${tbEsc(p.name)}" data-ptype="${tbEsc(p.type)}"${stepAttr}${minAttr}${maxAttr} value="${tbEsc(numVal)}"${p.required ? " required" : ""}>`;
    } else if (p.type === "file" || p.type === "files") {
      const multiple = p.type === "files";
      const attached = this.formFiles.get(fieldKey) || [];
      const chipsHtml = attached
        .map(
          (f, idx) => `<div class="tb-file-chip">
            <span class="tb-file-name" title="${tbEsc(f.name)}">📄 ${tbEsc(f.name)}</span>
            <span class="tb-file-size">${tbEsc(this.fmtBytes(f.size))}</span>
            <button type="button" class="tb-btn sm" data-act="file-remove" data-fkey="${tbEsc(fieldKey)}" data-fidx="${idx}" title="Убрать файл">✕</button>
          </div>`
        )
        .join("");
      controlHtml = `<div class="tb-dropzone" data-dropzone="${tbEsc(fieldKey)}" data-multiple="${multiple ? "1" : "0"}">
        <input title="${tbEsc(helpText || p.label)}" type="file" data-file-input="${tbEsc(fieldKey)}"${multiple ? " multiple" : ""} hidden>
        <div class="tb-drop-row">
          <button title="Выбрать файлы на вашем устройстве и приложить их к запросу" type="button" class="tb-btn sm" data-act="file-pick" data-fkey="${tbEsc(fieldKey)}">📎 ${multiple ? "Выбрать файлы" : "Выбрать файл"}</button>
          <span class="tb-drop-hint">${multiple ? "или перетащите файлы сюда (до 20 файлов, суммарно до 24 МБ)" : "или перетащите файл сюда (до 24 МБ)"}</span>
        </div>
        ${chipsHtml ? `<div class="tb-file-list">${chipsHtml}</div>` : ""}
      </div>`;
    } else if (p.type === "path") {
      const pathVal = rawVal == null ? "" : String(rawVal);
      controlHtml = `<input title="${tbEsc(helpText || p.label)}" type="text" name="${tbEsc(p.name)}" data-tb-input="${tbEsc(fieldKey)}" data-param="${tbEsc(p.name)}" data-ptype="path" placeholder="Например: C:\\folder\\file.txt или /var/log" value="${tbEsc(pathVal)}"${p.required ? " required" : ""}>`;
    } else {
      const strVal = rawVal == null ? "" : String(rawVal);
      controlHtml = `<input title="${tbEsc(helpText || p.label)}" type="text" name="${tbEsc(p.name)}" data-tb-input="${tbEsc(fieldKey)}" data-param="${tbEsc(p.name)}" data-ptype="str" value="${tbEsc(strVal)}"${p.required ? " required" : ""}>`;
    }

    return `<div class="tb-field" data-field="${tbEsc(p.name)}">
      <label class="tb-label"><span>${tbEsc(p.label)}</span>${reqMark}${boundsHtml}</label>
      ${controlHtml}
      ${helpHtml}${errHtml}
    </div>`;
  },

  buildFormHtml(tool, values = null, opts = {}) {
    if (!tool) return `<div class="tb-empty">Инструмент не выбран.</div>`;
    const params = Array.isArray(tool.params) ? tool.params : [];
    if (!params.length) {
      return `<div class="tb-field-help">Этому инструменту не нужны входные поля — нажмите «Запустить».</div>`;
    }
    const vals = values || this.formValues.get(tool.id) || this.defaultValuesFor(tool);
    const prefix = opts.prefix || `tool:${tool.id}`;
    return `<div class="tb-form" data-form-prefix="${tbEsc(prefix)}">
      ${params
        .map((p) =>
          this.buildParamHtml(p, vals, {
            toolId: tool.id,
            prefix,
            autoFromPrev: opts.autoParam === p.name,
          })
        )
        .join("")}
    </div>`;
  },

  // ---- работа с файлами (выбор и перетаскивание, лимит 24 МБ) ----
  bytesToBase64(bytes) {
    if (typeof Buffer !== "undefined" && typeof Buffer.from === "function") {
      return Buffer.from(bytes).toString("base64");
    }
    let bin = "";
    const arr = bytes instanceof Uint8Array ? bytes : new Uint8Array(bytes);
    const chunk = 0x8000;
    for (let i = 0; i < arr.length; i += chunk) {
      bin += String.fromCharCode.apply(null, arr.subarray(i, i + chunk));
    }
    return btoa(bin);
  },

  base64ByteLength(b64) {
    const s = String(b64 || "").trim();
    if (!s) return 0;
    const pad = s.endsWith("==") ? 2 : s.endsWith("=") ? 1 : 0;
    return Math.max(0, Math.floor((s.length * 3) / 4) - pad);
  },

  async readOneFile(file) {
    if (!file || typeof file !== "object") {
      throw new Error("Некорректный файл");
    }
    const name = String(file.name || "file").replace(/^.*[\\/]/, "").trim() || "file";
    if (typeof file.b64 === "string") {
      const size = file.size !== undefined ? Number(file.size) : this.base64ByteLength(file.b64);
      return { name, size, b64: file.b64 };
    }
    if (file.data !== undefined) {
      if (typeof file.data === "string") {
        const bytes = typeof TextEncoder !== "undefined" ? new TextEncoder().encode(file.data) : Buffer.from(file.data, "utf8");
        return { name, size: bytes.length, b64: this.bytesToBase64(bytes) };
      }
      const bytes = file.data instanceof Uint8Array ? file.data : new Uint8Array(file.data);
      return { name, size: bytes.byteLength, b64: this.bytesToBase64(bytes) };
    }
    if (typeof file.arrayBuffer === "function") {
      const buf = await file.arrayBuffer();
      const bytes = new Uint8Array(buf);
      return { name, size: bytes.byteLength, b64: this.bytesToBase64(bytes) };
    }
    if (typeof FileReader !== "undefined") {
      const dataUrl = await new Promise((resolve, reject) => {
        const reader = new FileReader();
        reader.onload = () => resolve(String(reader.result || ""));
        reader.onerror = () => reject(reader.error || new Error("Не удалось прочитать файл"));
        reader.readAsDataURL(file);
      });
      const comma = dataUrl.indexOf(",");
      const b64 = comma >= 0 ? dataUrl.slice(comma + 1) : dataUrl;
      const size = file.size !== undefined ? Number(file.size) : this.base64ByteLength(b64);
      return { name, size, b64 };
    }
    throw new Error("Чтение файлов недоступно в этом окружении");
  },

  formScopePrefix(fieldKey) {
    const parts = String(fieldKey || "").split(":");
    return parts.length >= 2 ? `${parts[0]}:${parts[1]}` : String(fieldKey || "");
  },

  totalBytesInScope(scopePrefix, excludeFieldKey = "") {
    let sum = 0;
    for (const [k, list] of this.formFiles.entries()) {
      if (k === excludeFieldKey) continue;
      if (k.startsWith(scopePrefix + ":")) {
        for (const f of list || []) sum += Number(f.size) || 0;
      }
    }
    return sum;
  },

  async addFilesToField(fieldKey, rawFiles, isMultiple = false) {
    const list = Array.from(rawFiles || []);
    if (!list.length) return false;
    this.fieldErrors.delete(fieldKey);
    const scope = this.formScopePrefix(fieldKey);
    const existing = isMultiple ? (this.formFiles.get(fieldKey) || []).slice() : [];
    if (isMultiple && existing.length + list.length > this.MAX_FILES_COUNT) {
      const msg = `Можно приложить не более ${this.MAX_FILES_COUNT} файлов в одно поле.`;
      this.fieldErrors.set(fieldKey, msg);
      this.toast(msg, "err");
      this.render();
      return false;
    }

    const otherBytes = this.totalBytesInScope(scope, fieldKey);
    const existingBytes = existing.reduce((acc, f) => acc + (Number(f.size) || 0), 0);
    let incomingBytes = 0;
    for (const f of list) {
      const sz = f.size !== undefined ? Number(f.size) : typeof f.b64 === "string" ? this.base64ByteLength(f.b64) : f.data ? (f.data.length || f.data.byteLength || 0) : 0;
      incomingBytes += sz;
    }
    if (otherBytes + existingBytes + incomingBytes > this.MAX_FILES_BYTES) {
      const totalMb = ((otherBytes + existingBytes + incomingBytes) / (1024 * 1024)).toFixed(1);
      const msg = `Суммарный размер входных файлов превышает 24 МБ (выбрано ${totalMb} МБ). Выберите файлы меньшего размера.`;
      this.fieldErrors.set(fieldKey, msg);
      this.toast(msg, "err");
      this.render();
      return false;
    }

    const converted = [];
    let runningBytes = otherBytes + existingBytes;
    for (const f of isMultiple ? list : [list[0]]) {
      const item = await this.readOneFile(f);
      runningBytes += item.size;
      if (runningBytes > this.MAX_FILES_BYTES) {
        const totalMb = (runningBytes / (1024 * 1024)).toFixed(1);
        const msg = `Суммарный размер входных файлов превышает 24 МБ (${totalMb} МБ). Файл «${item.name}» отклонён.`;
        this.fieldErrors.set(fieldKey, msg);
        this.toast(msg, "err");
        this.render();
        return false;
      }
      converted.push(item);
    }

    const finalFiles = isMultiple ? existing.concat(converted) : converted.slice(0, 1);
    this.formFiles.set(fieldKey, finalFiles);
    this.render();
    return true;
  },

  removeFileFromField(fieldKey, idx) {
    const list = (this.formFiles.get(fieldKey) || []).slice();
    if (idx >= 0 && idx < list.length) {
      list.splice(idx, 1);
      if (list.length) this.formFiles.set(fieldKey, list);
      else this.formFiles.delete(fieldKey);
      this.fieldErrors.delete(fieldKey);
      this.render();
    }
  },

  // ---- сбор и проверка аргументов перед отправкой в /api/toolbox ----
  collectArgs(tool, valuesObj, prefix, skipParam = "") {
    if (!tool) return {};
    const vals = valuesObj || this.formValues.get(tool.id) || this.defaultValuesFor(tool);
    const out = {};
    let totalFileBytes = 0;

    for (const p of tool.params || []) {
      if (skipParam && p.name === skipParam) continue;
      const fieldKey = `${prefix}:${p.name}`;
      const raw = vals[p.name];

      if (p.type === "file" || p.type === "files") {
        const attached = this.formFiles.get(fieldKey) || [];
        if (!attached.length) {
          if (p.required) {
            throw new Error(`Приложите файл в поле «${p.label}»`);
          }
          continue;
        }
        for (const f of attached) {
          totalFileBytes += Number(f.size) || this.base64ByteLength(f.b64);
          if (totalFileBytes > this.MAX_FILES_BYTES) {
            throw new Error("Суммарный размер входных файлов превышает 24 МБ");
          }
        }
        if (p.type === "file") {
          out[p.name] = { name: attached[0].name, b64: attached[0].b64 };
        } else {
          out[p.name] = attached.map((f) => ({ name: f.name, b64: f.b64 }));
        }
        continue;
      }

      if (p.type === "bool") {
        out[p.name] = Boolean(raw === true || raw === "true" || raw === 1 || raw === "1" || raw === "да");
        continue;
      }

      if (p.type === "int" || p.type === "float") {
        const str = raw === undefined || raw === null ? "" : String(raw).trim();
        if (str === "") {
          if (p.required) throw new Error(`Заполните поле «${p.label}»`);
          if (p.default !== undefined && p.default !== null) out[p.name] = p.default;
          continue;
        }
        const num = p.type === "int" ? Number(str) : Number(str.replace(",", "."));
        if (!Number.isFinite(num) || (p.type === "int" && !Number.isInteger(num))) {
          throw new Error(`«${p.label}»: укажите ${p.type === "int" ? "целое число" : "число"}`);
        }
        if (p.min !== undefined && p.min !== null && num < p.min) {
          throw new Error(`«${p.label}»: значение должно быть не меньше ${p.min}`);
        }
        if (p.max !== undefined && p.max !== null && num > p.max) {
          throw new Error(`«${p.label}»: значение должно быть не больше ${p.max}`);
        }
        out[p.name] = num;
        continue;
      }

      const strVal = raw === undefined || raw === null ? "" : String(raw);
      if (strVal === "" && p.required) {
        throw new Error(`Заполните поле «${p.label}»`);
      }
      if (strVal === "" && p.type === "path" && !p.required) {
        continue;
      }
      out[p.name] = strVal;
    }
    return out;
  },

  // ---- запуск одного инструмента ----
  selectTool(toolId, openDetail = true) {
    const tool = this.getTool(toolId);
    if (!tool) return;
    this.selectedToolId = tool.id;
    if (!this.formValues.has(tool.id)) {
      this.formValues.set(tool.id, this.defaultValuesFor(tool));
    }
    if (openDetail) this.detailOpen = true;
    this.runError = "";
    this.render();
  },

  resetToolForm(toolId) {
    const tool = this.getTool(toolId || this.selectedToolId);
    if (!tool) return;
    this.formValues.set(tool.id, this.defaultValuesFor(tool));
    const prefix = `tool:${tool.id}:`;
    for (const k of Array.from(this.formFiles.keys())) {
      if (k.startsWith(prefix)) this.formFiles.delete(k);
    }
    for (const k of Array.from(this.fieldErrors.keys())) {
      if (k.startsWith(prefix)) this.fieldErrors.delete(k);
    }
    this.runError = "";
    this.render();
  },

  async runSelectedTool() {
    const tool = this.getTool(this.selectedToolId);
    if (!tool || this.running) return;
    this.runError = "";
    let args;
    try {
      args = this.collectArgs(tool, this.formValues.get(tool.id), `tool:${tool.id}`);
    } catch (err) {
      this.runError = err && err.message ? err.message : String(err);
      this.render();
      return;
    }

    this.running = true;
    this.render();
    try {
      const res = await this.call("run", { tool: tool.id, args });
      this.lastResult = res;
      if (res.daily_remaining !== undefined) {
        this.dailyRemaining = Number(res.daily_remaining);
        if (this.dailyLimit != null) this.dailyUsed = Math.max(0, this.dailyLimit - this.dailyRemaining);
      }
      this.historyLoaded = false;
    } catch (err) {
      this.runError = err && err.message ? err.message : String(err);
    } finally {
      this.running = false;
      this.render();
    }
  },

  // ---- форматирование, копирование и скачивание результатов ----
  formatResultText(res) {
    if (!res) return "";
    const parts = [];
    if (res.text && String(res.text).trim()) {
      parts.push(String(res.text).trim());
    }
    if (Array.isArray(res.table) && res.table.length === 2) {
      const [cols, rows] = res.table;
      if (Array.isArray(cols) && cols.length && (!parts.length || Array.isArray(rows))) {
        const mdHeader = "| " + cols.map((c) => String(c ?? "")).join(" | ") + " |";
        const mdSep = "| " + cols.map(() => "---").join(" | ") + " |";
        const mdRows = (rows || []).map((r) => "| " + (Array.isArray(r) ? r : []).map((v) => String(v ?? "")).join(" | ") + " |");
        if (!parts.length) {
          parts.push([mdHeader, mdSep, ...mdRows].join("\n"));
        }
      }
    }
    return parts.join("\n\n");
  },

  copyResult(res) {
    const text = this.formatResultText(res || this.lastResult);
    if (!text) return;
    if (typeof navigator !== "undefined" && navigator.clipboard && typeof navigator.clipboard.writeText === "function") {
      navigator.clipboard.writeText(text).then(
        () => this.toast("Скопировано в буфер обмена", "ok"),
        () => this.toast("Браузер не разрешил запись в буфер обмена", "err")
      );
    } else {
      this.toast("Скопировано", "ok");
    }
  },

  downloadOutputFile(fileSpec) {
    if (!fileSpec || !fileSpec.b64 || typeof document === "undefined") return;
    const bin = typeof atob === "function" ? atob(fileSpec.b64) : "";
    const bytes = new Uint8Array(bin.length);
    for (let i = 0; i < bin.length; i++) bytes[i] = bin.charCodeAt(i);
    const blob = new Blob([bytes], { type: "application/octet-stream" });
    const a = document.createElement("a");
    a.href = URL.createObjectURL(blob);
    a.download = String(fileSpec.name || "result.bin").replace(/[\\/:*?"<>|]+/g, "_");
    a.click();
    setTimeout(() => URL.revokeObjectURL(a.href), 5000);
  },

  renderTableHtml(table) {
    if (!Array.isArray(table) || table.length < 2) return "";
    const cols = Array.isArray(table[0]) ? table[0] : [];
    const rows = Array.isArray(table[1]) ? table[1] : [];
    if (!cols.length && !rows.length) return "";
    const thead = cols.length
      ? `<thead><tr>${cols.map((c) => `<th>${tbEsc(c == null ? "" : String(c))}</th>`).join("")}</tr></thead>`
      : "";
    const tbody = `<tbody>${rows
      .map(
        (r) =>
          `<tr>${(Array.isArray(r) ? r : [r])
            .map((cell) => `<td>${tbEsc(cell == null ? "" : String(cell))}</td>`)
            .join("")}</tr>`
      )
      .join("")}</tbody>`;
    return `<div class="tb-table-wrap"><table class="tb-table">${thead}${tbody}</table></div>`;
  },

  renderResultHtml(res, scope = "tool") {
    if (!res) return "";
    const hasText = res.text !== undefined && res.text !== null && String(res.text) !== "";
    const tableHtml = this.renderTableHtml(res.table);
    const files = Array.isArray(res.files) ? res.files : [];
    const filesHtml = files.length
      ? `<div class="tb-out-files">${files
          .map(
            (f, idx) => `<div class="tb-out-file">
              <div class="tb-out-file-info">
                <b>📎 ${tbEsc(f.name || "файл")}</b>
                <span class="tb-file-size">${tbEsc(this.fmtBytes(f.size))}</span>
              </div>
              ${f.b64 ? `<button title="Скачать этот файл с результатом на ваше устройство" type="button" class="tb-btn sm" data-act="dl-file" data-scope="${tbEsc(scope)}" data-fidx="${idx}">⬇ Скачать</button>` : ""}
            </div>`
          )
          .join("")}</div>`
      : "";

    const insertBtn = this.isInChat()
      ? `<button title="Вставить результат в поле сообщения, чтобы вы могли отправить его модели" type="button" class="tb-btn sm primary" data-act="insert-chat" data-scope="${tbEsc(scope)}">↵ Вставить в поле сообщения</button>`
      : "";

    const stepsHtml =
      Array.isArray(res.steps) && res.steps.length
        ? `<div class="tb-step-log">
            <div class="tb-label">Пошаговое выполнение цепочки (${res.steps.length}):</div>
            ${res.steps
              .map((st, idx) => {
                const stTool = this.getTool(st.tool);
                const stTitle = stTool ? stTool.title : st.tool;
                const stTable = this.renderTableHtml(st.table);
                return `<details${idx === res.steps.length - 1 ? " open" : ""}>
                  <summary>Шаг ${idx + 1}: ${tbEsc(stTitle)} · ${tbEsc(this.fmtDuration(st.duration_ms))}</summary>
                  ${st.text ? `<pre class="tb-pre">${tbEsc(st.text)}</pre>` : ""}
                  ${stTable}
                </details>`;
              })
              .join("")}
          </div>`
        : "";

    return `<div class="tb-result" data-result-scope="${tbEsc(scope)}">
      <div class="tb-result-head">
        <span class="tb-result-meta">✓ Выполнено за ${tbEsc(this.fmtDuration(res.duration_ms))}</span>
        <div class="tb-actions">
          <button title="Скопировать текст результата в буфер обмена" type="button" class="tb-btn sm" data-act="copy-result" data-scope="${tbEsc(scope)}">⧉ Копировать</button>
          ${insertBtn}
        </div>
      </div>
      ${hasText ? `<pre class="tb-pre">${tbEsc(res.text)}</pre>` : ""}
      ${tableHtml}
      ${filesHtml}
      ${stepsHtml}
    </div>`;
  },

  // ---- цепочки (конструктор, сохранение, запуск, удаление) ----
  resetChainDraft() {
    const first = this.tools[0] || null;
    const second = this.tools[1] || first;
    const secondInput =
      second && Array.isArray(second.params) && second.params[0] ? second.params[0].name : "";
    this.chainDraft = {
      id: "",
      title: "",
      steps: first
        ? [
            { tool: first.id, input: "", args: this.defaultValuesFor(first) },
            ...(second ? [{ tool: second.id, input: secondInput, args: this.defaultValuesFor(second) }] : []),
          ]
        : [],
    };
    this.chainError = "";
    this.chainNotice = "";
  },

  loadChainIntoDraft(chainId) {
    const found = this.chains.find((c) => c.id === chainId);
    if (!found) return;
    this.chainDraft = {
      id: found.id,
      title: found.title || "",
      steps: (found.steps || []).map((st) => {
        const tool = this.getTool(st.tool);
        const defs = tool ? this.defaultValuesFor(tool) : {};
        return {
          tool: st.tool,
          input: st.input || "",
          args: { ...defs, ...(st.args || {}) },
        };
      }),
    };
    this.chainError = "";
    this.chainNotice = `Открыта цепочка «${found.title}»`;
    this.render();
  },

  addChainStep() {
    if (this.chainDraft.steps.length >= this.MAX_CHAIN_STEPS) {
      this.chainError = `В цепочке может быть не более ${this.MAX_CHAIN_STEPS} шагов`;
      this.render();
      return;
    }
    const tool = this.tools[0] || null;
    if (!tool) return;
    const defaultInput =
      this.chainDraft.steps.length > 0 && Array.isArray(tool.params) && tool.params[0] ? tool.params[0].name : "";
    this.chainDraft.steps.push({
      tool: tool.id,
      input: defaultInput,
      args: this.defaultValuesFor(tool),
    });
    this.chainError = "";
    this.render();
  },

  removeChainStep(idx) {
    if (this.chainDraft.steps.length <= 1) {
      this.chainError = "В цепочке должен остаться хотя бы один шаг";
      this.render();
      return;
    }
    this.chainDraft.steps.splice(idx, 1);
    if (this.chainDraft.steps[0]) this.chainDraft.steps[0].input = "";
    this.chainError = "";
    this.render();
  },

  moveChainStep(idx, dir) {
    const target = idx + dir;
    if (target < 0 || target >= this.chainDraft.steps.length) return;
    const tmp = this.chainDraft.steps[idx];
    this.chainDraft.steps[idx] = this.chainDraft.steps[target];
    this.chainDraft.steps[target] = tmp;
    if (this.chainDraft.steps[0]) this.chainDraft.steps[0].input = "";
    this.render();
  },

  setChainStepTool(idx, toolId) {
    const step = this.chainDraft.steps[idx];
    const tool = this.getTool(toolId);
    if (!step || !tool) return;
    step.tool = tool.id;
    step.args = this.defaultValuesFor(tool);
    if (idx > 0 && Array.isArray(tool.params) && tool.params.length) {
      const stillValid = tool.params.some((p) => p.name === step.input);
      if (!stillValid) step.input = tool.params[0].name;
    } else {
      step.input = "";
    }
    this.render();
  },

  buildChainPayloadSteps() {
    if (!this.chainDraft.steps.length) {
      throw new Error("Добавьте хотя бы один шаг в цепочку");
    }
    return this.chainDraft.steps.map((st, idx) => {
      const tool = this.getTool(st.tool);
      if (!tool) throw new Error(`Шаг ${idx + 1}: выберите инструмент`);
      const autoInput = idx > 0 ? String(st.input || "").trim() : "";
      const args = this.collectArgs(tool, st.args || {}, `chain:${idx}`, autoInput);
      return {
        tool: tool.id,
        input: autoInput,
        args,
      };
    });
  },

  async saveChainDraft() {
    this.chainError = "";
    this.chainNotice = "";
    const title = String(this.chainDraft.title || "").trim() || `Цепочка ${this.chains.length + 1}`;
    let steps;
    try {
      steps = this.buildChainPayloadSteps();
    } catch (err) {
      this.chainError = err && err.message ? err.message : String(err);
      this.render();
      return;
    }
    try {
      const payload = { title, steps };
      if (this.chainDraft.id) payload.id = this.chainDraft.id;
      const res = await this.call("chain_save", payload);
      if (res && res.chain) {
        this.chainDraft.id = res.chain.id;
        this.chainDraft.title = res.chain.title;
        const existingIdx = this.chains.findIndex((c) => c.id === res.chain.id);
        if (existingIdx >= 0) this.chains[existingIdx] = res.chain;
        else this.chains.push(res.chain);
      }
      this.chainNotice = `Цепочка «${title}» сохранена`;
      this.toast(this.chainNotice, "ok");
    } catch (err) {
      this.chainError = err && err.message ? err.message : String(err);
    }
    this.render();
  },

  async deleteChainById(chainId) {
    if (!chainId) return;
    this.chainError = "";
    this.chainNotice = "";
    try {
      await this.call("chain_delete", { id: chainId });
      this.chains = this.chains.filter((c) => c.id !== chainId);
      if (this.chainDraft.id === chainId) this.chainDraft.id = "";
      this.chainNotice = "Цепочка удалена";
      this.toast("Цепочка удалена", "ok");
    } catch (err) {
      this.chainError = err && err.message ? err.message : String(err);
    }
    this.render();
  },

  async runChain(savedId = "") {
    if (this.chainRunning) return;
    this.chainError = "";
    this.chainNotice = "";
    let body;
    if (savedId) {
      body = { id: savedId };
    } else {
      try {
        body = { steps: this.buildChainPayloadSteps() };
      } catch (err) {
        this.chainError = err && err.message ? err.message : String(err);
        this.render();
        return;
      }
    }
    this.chainRunning = true;
    this.render();
    try {
      const res = await this.call("chain_run", body);
      this.chainResult = res;
      if (res.daily_remaining !== undefined) {
        this.dailyRemaining = Number(res.daily_remaining);
        if (this.dailyLimit != null) this.dailyUsed = Math.max(0, this.dailyLimit - this.dailyRemaining);
      }
      this.historyLoaded = false;
    } catch (err) {
      this.chainError = err && err.message ? err.message : String(err);
    } finally {
      this.chainRunning = false;
      this.render();
    }
  },

  // ---- установка внешних программ (супер-админ, подтверждение с лицензией, повторный пароль, install_status) ----
  confirmInstallProgram(progId) {
    if (!this.isSuperAdmin()) {
      this.installError = "Устанавливать программы на машину хаба может только супер-админ";
      this.render();
      return;
    }
    const prog = (this.programs || []).find((p) => p.id === progId);
    if (!prog) return;
    const license = prog.license || "свободная открытая лицензия";
    const title = `Установить программу «${prog.title}»?`;
    const bodyText = `Программа «${tbEsc(prog.title)}» будет установлена на машину хаба. Лицензия: <b>${tbEsc(license)}</b>. Для запуска установки потребуется повторный пароль супер-админа.`;
    const proceed = () => {
      if (typeof UI !== "undefined" && typeof UI.closeModal === "function") {
        try { UI.closeModal(); } catch (_) {}
      }
      return this.doInstallProgram(prog);
    };
    if (typeof UI !== "undefined" && typeof UI.confirm === "function") {
      UI.confirm(title, bodyText, proceed, "Установить");
    } else {
      proceed();
    }
  },

  async doInstallProgram(prog) {
    if (!prog) return;
    this.installError = "";
    const reason = `Установка программы «${prog.title}» (лицензия: ${prog.license || "FOSS"})`;
    try {
      const hasStepup =
        typeof Stepup !== "undefined" && typeof Stepup.remaining === "function" && Stepup.remaining() > 0;
      if (!hasStepup) {
        if (typeof Stepup !== "undefined" && typeof Stepup.confirm === "function" && Stepup.available && Stepup.available()) {
          await Stepup.confirm(reason);
        } else if (typeof Auth !== "undefined" && typeof Auth.stepup === "function" && this.role() !== "dev_admin") {
          await Auth.stepup(reason);
        }
      }
      const res = await this.call("install", { program: prog.id });
      this.installInfo = res.install || null;
      this.render();
      if (this.installInfo && this.installInfo.running) {
        this.startInstallPoll();
      } else {
        await this.loadCatalog();
      }
    } catch (err) {
      this.installError = err && err.message ? err.message : String(err);
      this.render();
    }
  },

  startInstallPoll() {
    this.stopInstallPoll();
    if (typeof setTimeout !== "function") return;
    this.installTimer = setTimeout(() => this.pollInstallStatus(), 1200);
  },

  stopInstallPoll() {
    if (this.installTimer) {
      clearTimeout(this.installTimer);
      this.installTimer = 0;
    }
  },

  async pollInstallStatus() {
    this.stopInstallPoll();
    if (!this.isSuperAdmin()) return;
    try {
      const res = await this.call("install_status");
      this.installInfo = res.install || null;
      if (this.installInfo && this.installInfo.running) {
        this.render();
        this.startInstallPoll();
      } else {
        await this.loadCatalog();
      }
    } catch (err) {
      this.installError = err && err.message ? err.message : String(err);
      this.render();
    }
  },

  // ---- приложения на ПК хаба (только супер-админ): список и открытие с повторным паролем ----
  async loadApps() {
    if (!this.isSuperAdmin()) return;
    try {
      const res = await this.call("apps");
      this.apps = Array.isArray(res.apps) ? res.apps : [];
      this.appsLoaded = true;
      this.appsError = "";
    } catch (err) {
      this.appsError = err && err.message ? err.message : String(err);
    }
    this.render();
  },

  async openApp(appId) {
    if (!this.isSuperAdmin() || this.appOpeningId) return;
    const app = (this.apps || []).find((a) => a.id === appId);
    if (!app || !app.installed) return;
    this.appOpenError = "";
    const reason = `Открытие приложения «${app.title}» на ПК хаба`;
    try {
      const hasStepup =
        typeof Stepup !== "undefined" && typeof Stepup.remaining === "function" && Stepup.remaining() > 0;
      if (!hasStepup) {
        if (typeof Stepup !== "undefined" && typeof Stepup.confirm === "function" && Stepup.available && Stepup.available()) {
          await Stepup.confirm(reason);
        } else if (typeof Auth !== "undefined" && typeof Auth.stepup === "function" && this.role() !== "dev_admin") {
          await Auth.stepup(reason);
        }
      }
      this.appOpeningId = app.id;
      this.render();
      const res = await this.call("app_open", { app: app.id });
      if (res && res.ok === false) throw new Error(res.message || res.error || "Не удалось открыть приложение");
      this.toast(`Приложение «${app.title}» открыто на ПК хаба`, "ok");
    } catch (err) {
      this.appOpenError = err && err.message ? err.message : String(err);
      this.toast(this.appOpenError, "err");
    } finally {
      this.appOpeningId = "";
      this.render();
    }
  },

  // ---- фильтрация и отрисовка разделов ----
  filteredTools() {
    const q = String(this.search || "").trim().toLowerCase();
    return this.tools.filter((t) => {
      if (this.category !== "all" && t.category !== this.category) return false;
      if (!q) return true;
      return (
        String(t.title || "").toLowerCase().includes(q) ||
        String(t.help || "").toLowerCase().includes(q) ||
        String(t.id || "").toLowerCase().includes(q) ||
        String(t.category || "").toLowerCase().includes(q)
      );
    });
  },

  renderBadgesHtml(tool) {
    const rk = this.RISK_INFO[tool.risk] || this.RISK_INFO.safe;
    const needs = Array.isArray(tool.needs) ? tool.needs : [];
    let progBadge = "";
    if (needs.length) {
      const names = needs.join(" или ");
      if (tool.available === false) {
        progBadge = `<span class="tb-badge miss" title="Для работы требуется программа ${tbEsc(names)}">⚠ нужна программа ${tbEsc(names)} — не установлена</span>`;
      } else {
        progBadge = `<span class="tb-badge ok" title="Использует внешнюю программу ${tbEsc(names)}">✓ программа ${tbEsc(names)}</span>`;
      }
    }
    return `<div class="tb-badges">
      <span class="tb-badge ai-free" title="Точный алгоритм без нейросети и без расхода токенов">⚡ без ИИ</span>
      <span class="tb-badge ${tbEsc(rk.cls)}" title="${tbEsc(rk.title)}">🔒 ${tbEsc(rk.label)}</span>
      ${progBadge}
    </div>`;
  },

  renderBannerHtml() {
    const b = this.budget;
    const gb = n => typeof n === "number" ? (n / 1073741824).toFixed(1) + " ГБ" : "нет данных";
    const memoryHtml = b && this.isAdmin() ? `<div class="tb-alert" role="status">Режим: ${tbEsc(b.mode_title)} ·
      Свободная ОЗУ: ${gb(b.ram_free)} · Виртуальная память: ${gb(b.virtual_free)}
      ${b.warning ? "<p>" + tbEsc(b.warning) + "</p>" : ""}<p>Режим и запас памяти меняются во вкладке «Программы и приложения».</p></div>` : "";
    let quotaHtml = "";
    if (!this.isAdmin() && this.dailyRemaining !== null) {
      const rem = Math.max(0, Number(this.dailyRemaining) || 0);
      const lim = Number(this.dailyLimit) || 500;
      const cls = rem <= 0 ? " err" : rem <= 50 ? " warn" : "";
      quotaHtml = `<span class="tb-quota${cls}" data-tb-quota="1" title="Показывает, сколько запусков осталось вашей учётной записи сегодня; каждый шаг цепочки расходует один запуск">Осталось запусков сегодня: ${rem} из ${lim}</span>`;
    }
    return `${memoryHtml}<section class="tb-banner" aria-label="О пакете Инструменты">
      <div class="tb-banner-head">
        <div class="tb-banner-title">🧰 Инструменты — быстрые вычисления и обработка файлов без ИИ</div>
        ${quotaHtml}
      </div>
      <div class="tb-banner-points">
        <div class="tb-point"><b>Что это:</b> готовые инструменты для текста, расчётов, таблиц, документов, архивов и проверки данных.</div>
        <div class="tb-point"><b>Работает без ИИ:</b> строгие алгоритмы без галлюцинаций и без расхода токенов — ответ всегда точный.</div>
        <div class="tb-point"><b>Где выполняется:</b> локально на машине хаба в вашей сети, данные не отправляются во внешние облака.</div>
      </div>
    </section>`;
  },

  renderNavHtml() {
    const admin = this.isAdmin();
    const progCount = Array.isArray(this.programs)
      ? `${this.programs.filter((p) => p.installed).length}/${this.programs.length}`
      : "";
    const appCount = Array.isArray(this.apps)
      ? `${this.apps.filter((a) => a.installed).length}/${this.apps.length}`
      : "";
    return `<div class="tb-nav">
      <div class="tb-tabs" role="tablist" aria-label="Разделы пакета Инструменты">
        <button title="Открыть выбранный раздел пакета «Инструменты»" type="button" class="tb-tab${this.tab === "catalog" ? " on" : ""}" role="tab" aria-selected="${this.tab === "catalog"}" data-act="switch-tab" data-tab="catalog">
          <span>Каталог</span><span class="tb-count">${this.tools.length}</span>
        </button>
        <button title="Открыть выбранный раздел пакета «Инструменты»" type="button" class="tb-tab${this.tab === "chains" ? " on" : ""}" role="tab" aria-selected="${this.tab === "chains"}" data-act="switch-tab" data-tab="chains">
          <span>Цепочки</span>${this.chainsLoaded ? `<span class="tb-count">${this.chains.length}</span>` : ""}
        </button>
        ${
          admin
            ? `<button title="Открыть выбранный раздел пакета «Инструменты»" type="button" class="tb-tab${this.tab === "programs" ? " on" : ""}" role="tab" aria-selected="${this.tab === "programs"}" data-act="switch-tab" data-tab="programs">
                <span>Программы</span>${progCount ? `<span class="tb-count">${tbEsc(progCount)}</span>` : ""}
              </button>`
            : ""
        }
        ${
          this.isSuperAdmin()
            ? `<button title="Открыть выбранный раздел пакета «Инструменты»" type="button" class="tb-tab${this.tab === "apps" ? " on" : ""}" role="tab" aria-selected="${this.tab === "apps"}" data-act="switch-tab" data-tab="apps">
                <span>Приложения</span>${appCount ? `<span class="tb-count">${tbEsc(appCount)}</span>` : ""}
              </button>`
            : ""
        }
        <button title="Открыть выбранный раздел пакета «Инструменты»" type="button" class="tb-tab${this.tab === "history" ? " on" : ""}" role="tab" aria-selected="${this.tab === "history"}" data-act="switch-tab" data-tab="history">
          <span>История</span>${this.historyLoaded ? `<span class="tb-count">${this.history.length}</span>` : ""}
        </button>
      </div>
    </div>`;
  },

  renderCatalogHtml() {
    const catCounts = new Map();
    for (const t of this.tools) {
      catCounts.set(t.category, (catCounts.get(t.category) || 0) + 1);
    }
    const cats = (this.categories.length ? this.categories : Array.from(catCounts.keys())).filter((c) => catCounts.has(c));
    const catsHtml = [
      `<button title="Показать инструменты выбранной категории" type="button" class="tb-cat${this.category === "all" ? " on" : ""}" data-act="pick-cat" data-cat="all">Все <span class="tb-count">${this.tools.length}</span></button>`,
      ...cats.map(
        (c) =>
          `<button title="Показать инструменты выбранной категории" type="button" class="tb-cat${this.category === c ? " on" : ""}" data-act="pick-cat" data-cat="${tbEsc(c)}">${tbEsc(c)} <span class="tb-count">${catCounts.get(c) || 0}</span></button>`
      ),
    ].join("");

    const list = this.filteredTools();
    const cardsHtml = list.length
      ? list
          .map(
            (t) => `<button title="Открыть описание инструмента и поля для его запуска" type="button" class="tb-card${t.id === this.selectedToolId ? " on" : ""}" data-act="pick-tool" data-tool="${tbEsc(t.id)}">
              <div class="tb-card-top">
                <span class="tb-card-title">${tbEsc(t.title)}</span>
                <span class="tb-card-cat">${tbEsc(t.category)}</span>
              </div>
              <div class="tb-card-help">${tbEsc(t.help)}</div>
              ${this.renderBadgesHtml(t)}
            </button>`
          )
          .join("")
      : `<div class="tb-empty">По вашему запросу инструментов не найдено. Попробуйте изменить поиск или выбрать раздел «Все».</div>`;

    const tool = this.getTool(this.selectedToolId);
    let detailHtml = `<div class="tb-panel"><div class="tb-empty">Выберите инструмент из списка слева, чтобы открыть его форму.</div></div>`;
    if (tool) {
      const missingProg = tool.available === false && Array.isArray(tool.needs) && tool.needs.length;
      const missingWarn = missingProg
        ? `<div class="tb-alert warn">
            <div>⚠ Для запуска нужна программа <b>${tbEsc(tool.needs.join(" или "))}</b> — сейчас она не установлена на машине хаба.</div>
            ${this.isAdmin() ? `<div><button title="Открыть выбранный раздел пакета «Инструменты»" type="button" class="tb-btn sm" data-act="switch-tab" data-tab="programs">Открыть вкладку «Программы»</button></div>` : ""}
          </div>`
        : "";
      const errHtml = this.runError ? `<div class="tb-alert err">${tbEsc(this.runError)}</div>` : "";
      const resHtml = this.lastResult && this.lastResult.tool === tool.id ? this.renderResultHtml(this.lastResult, "tool") : "";

      detailHtml = `<div class="tb-panel">
        <div class="tb-back-row">
          <button title="Вернуться к списку инструментов" type="button" class="tb-btn sm" data-act="back-list">← К списку инструментов</button>
        </div>
        <div class="tb-tool-head">
          <h3 class="tb-tool-title">${tbEsc(tool.title)}</h3>
          <p class="tb-tool-help">${tbEsc(tool.help)}</p>
          ${this.renderBadgesHtml(tool)}
        </div>
        ${missingWarn}
        ${this.buildFormHtml(tool, this.formValues.get(tool.id), { prefix: `tool:${tool.id}` })}
        ${errHtml}
        <div class="tb-actions">
          <button title="Запустить выбранный инструмент с данными из формы" type="button" class="tb-btn primary" data-act="run-tool"${this.running || missingProg ? " disabled" : ""}>
            ${this.running ? "⏳ Выполняется…" : "▶ Запустить"}
          </button>
          <button title="Очистить введённые данные и вернуть начальные значения полей" type="button" class="tb-btn" data-act="reset-tool"${this.running ? " disabled" : ""}>Сбросить поля</button>
        </div>
      </div>
      ${resHtml}`;
    }

    return `<div class="tb-catalog${this.detailOpen ? " tb-detail-open" : ""}">
      <div class="tb-list-col">
        <div class="tb-search-row">
          <input title="Введите часть названия или описания, чтобы отобрать инструменты" type="search" class="tb-search" data-tb-search="1" placeholder="Поиск по названию или описанию…" value="${tbEsc(this.search)}" aria-label="Поиск инструмента">
          ${this.search ? `<button type="button" class="tb-btn sm" data-act="clear-search" title="Очистить поиск">✕</button>` : ""}
        </div>
        <div class="tb-cats" role="region" aria-label="Разделы инструментов">${catsHtml}</div>
        <div class="tb-cards">${cardsHtml}</div>
      </div>
      <div class="tb-detail-col">${detailHtml}</div>
    </div>`;
  },

  renderChainsHtml() {
    const savedHtml = this.chains.length
      ? `<div class="tb-saved-list">${this.chains
          .map((c) => {
            const stepNames = (c.steps || [])
              .map((st) => {
                const t = this.getTool(st.tool);
                return t ? t.title : st.tool;
              })
              .join(" → ");
            return `<div class="tb-saved-row${this.chainDraft.id === c.id ? " on" : ""}">
              <div class="tb-saved-info">
                <b>${tbEsc(c.title || "Цепочка")}</b>
                <span class="tb-saved-sub">Шагов: ${(c.steps || []).length} · ${tbEsc(stepNames)}</span>
              </div>
              <div class="tb-actions">
                <button title="Запустить все шаги сохранённой цепочки по порядку" type="button" class="tb-btn sm primary" data-act="chain-run-saved" data-cid="${tbEsc(c.id)}"${this.chainRunning ? " disabled" : ""}>▶ Запустить</button>
                <button title="Открыть сохранённую цепочку для изменения её шагов и полей" type="button" class="tb-btn sm" data-act="chain-load" data-cid="${tbEsc(c.id)}">✎ Изменить</button>
                <button title="Удалить сохранённую цепочку" type="button" class="tb-btn sm danger" data-act="chain-delete" data-cid="${tbEsc(c.id)}">🗑 Удалить</button>
              </div>
            </div>`;
          })
          .join("")}</div>`
      : `<div class="tb-empty">Сохранённых цепочек пока нет. Соберите шаги ниже и нажмите «Сохранить цепочку».</div>`;

    const toolOptions = (selectedId) =>
      this.tools
        .map(
          (t) =>
            `<option value="${tbEsc(t.id)}"${t.id === selectedId ? " selected" : ""}>${tbEsc(t.category)} · ${tbEsc(t.title)}</option>`
        )
        .join("");

    const stepsHtml = this.chainDraft.steps
      .map((st, idx) => {
        const tool = this.getTool(st.tool) || this.tools[0] || null;
        const params = tool && Array.isArray(tool.params) ? tool.params : [];
        const pipeHtml =
          idx > 0
            ? `<div class="tb-step-pipe">
                <label class="tb-label">Куда передать результат шага ${idx}:</label>
                <select title="Выберите поле, куда поступит текст или первый файл предыдущего шага; пустой выбор оставляет ввод вручную" data-chain-input="${idx}">
                  <option value=""${!st.input ? " selected" : ""}>— Не подставлять автоматически (задать вручную) —</option>
                  ${params
                    .map(
                      (p) =>
                        `<option value="${tbEsc(p.name)}"${st.input === p.name ? " selected" : ""}>В поле «${tbEsc(p.label)}» (${p.type === "file" || p.type === "files" ? "выходной файл прошлого шага" : "текст прошлого шага"})</option>`
                    )
                    .join("")}
                </select>
                <div class="tb-field-help">Текстовый ответ или первый созданный файл из шага ${idx} автоматически поступит в выбранное поле.</div>
              </div>`
            : `<div class="tb-field-help">Первый шаг получает исходные данные, которые вы укажете в полях ниже.</div>`;

        return `<div class="tb-step-card" data-step-idx="${idx}">
          <div class="tb-step-head">
            <span class="tb-step-num">Шаг ${idx + 1}</span>
            <div class="tb-actions">
              <button type="button" class="tb-btn sm" data-act="step-up" data-sidx="${idx}"${idx === 0 ? " disabled" : ""} title="Переместить шаг выше">↑</button>
              <button type="button" class="tb-btn sm" data-act="step-down" data-sidx="${idx}"${idx === this.chainDraft.steps.length - 1 ? " disabled" : ""} title="Переместить шаг ниже">↓</button>
              <button title="Убрать этот шаг из цепочки" type="button" class="tb-btn sm danger" data-act="step-remove" data-sidx="${idx}"${this.chainDraft.steps.length <= 1 ? " disabled" : ""}>✕ Убрать шаг</button>
            </div>
          </div>
          <div class="tb-field">
            <label class="tb-label">Инструмент шага ${idx + 1}:</label>
            <select title="Выберите инструмент, который выполнит этот шаг цепочки" data-chain-tool="${idx}">${toolOptions(tool ? tool.id : "")}</select>
            ${tool ? `<div class="tb-field-help">${tbEsc(tool.help)}</div>` : ""}
          </div>
          ${pipeHtml}
          ${tool ? this.buildFormHtml(tool, st.args || {}, { prefix: `chain:${idx}`, autoParam: idx > 0 ? st.input : "" }) : ""}
        </div>`;
      })
      .join("");

    return `<div class="tb-chains-grid">
      <div class="tb-panel">
        <div class="tb-tool-head">
          <h3 class="tb-tool-title">🔗 Цепочки инструментов</h3>
          <p class="tb-tool-help">Соединяйте несколько инструментов подряд (до 10 шагов): выход предыдущего шага автоматически передаётся во входное поле следующего шага. Все шаги выполняются на хабе без ИИ.</p>
        </div>
        <div class="tb-label">Сохранённые цепочки</div>
        ${savedHtml}
      </div>

      <div class="tb-panel">
        <div class="tb-step-head">
          <h3 class="tb-tool-title">${this.chainDraft.id ? "Редактирование цепочки" : "Сборка цепочки"}</h3>
          <button title="Начать новую цепочку с одним шагом" type="button" class="tb-btn sm" data-act="chain-new">＋ Новая цепочка</button>
        </div>
        <div class="tb-field">
          <label class="tb-label">Название цепочки</label>
          <input title="Введите название цепочки до 120 символов; пустое название при сохранении заменится на «Цепочка» с номером" type="text" data-chain-title="1" maxlength="120" placeholder="Например: Очистка текста и подсчёт слов" value="${tbEsc(this.chainDraft.title)}">
          <div class="tb-field-help">Понятное название поможет быстро находить цепочку в списке сохранённых.</div>
        </div>
        ${stepsHtml}
        ${this.chainError ? `<div class="tb-alert err">${tbEsc(this.chainError)}</div>` : ""}
        ${this.chainNotice ? `<div class="tb-alert ok">${tbEsc(this.chainNotice)}</div>` : ""}
        <div class="tb-actions">
          <button title="Добавить шаг в конец цепочки; всего можно до 10 шагов" type="button" class="tb-btn" data-act="step-add"${this.chainDraft.steps.length >= this.MAX_CHAIN_STEPS ? " disabled" : ""}>＋ Добавить шаг</button>
          <button title="Выполнить шаги текущей цепочки по порядку" type="button" class="tb-btn primary" data-act="chain-run-draft"${this.chainRunning ? " disabled" : ""}>
            ${this.chainRunning ? "⏳ Выполняется…" : "▶ Запустить цепочку"}
          </button>
          <button title="Сохранить название, шаги и поля цепочки для повторного запуска; можно хранить до 50 цепочек на пользователя" type="button" class="tb-btn" data-act="chain-save"${this.chainRunning ? " disabled" : ""}>💾 Сохранить цепочку</button>
        </div>
      </div>
      ${this.chainResult ? this.renderResultHtml(this.chainResult, "chain") : ""}
    </div>`;
  },

  renderProgramsHtml() {
    const progs = Array.isArray(this.programs) ? this.programs : [];
    const superAdmin = this.isSuperAdmin();
    const inst = this.installInfo;
    const isRunning = Boolean(inst && inst.running);

    let statusBox = "";
    if (inst && inst.state && inst.state !== "idle") {
      const kindCls = inst.running ? "info" : inst.ok ? "ok" : "err";
      const stateTitle = inst.running
        ? `⏳ Устанавливается программа «${tbEsc(inst.program)}»…`
        : inst.ok
        ? `✓ Программа «${tbEsc(inst.program)}» успешно установлена (${tbEsc(this.fmtDuration(inst.duration_ms))})`
        : `✕ Ошибка установки «${tbEsc(inst.program)}»`;
      statusBox = `<div class="tb-alert ${kindCls}" data-install-status="${tbEsc(inst.state)}">
        <div class="tb-result-head">
          <b>${stateTitle}</b>
          ${superAdmin ? `<button title="Запросить текущее состояние установки программы" type="button" class="tb-btn sm" data-act="install-poll">↻ Проверить статус</button>` : ""}
        </div>
        ${inst.error ? `<div>${tbEsc(inst.error)}</div>` : ""}
        ${inst.output ? `<pre class="tb-pre">${tbEsc(inst.output)}</pre>` : ""}
      </div>`;
    }

    const cardsHtml = progs.length
      ? `<div class="tb-prog-grid">${progs
          .map((p) => {
            const installed = Boolean(p.installed);
            const exes = Array.isArray(p.executables) ? p.executables.join(", ") : "";
            const license = p.license || "свободная лицензия";
            return `<div class="tb-prog-card" data-prog-card="${tbEsc(p.id)}">
              <div class="tb-prog-head">
                <span class="tb-prog-title">${tbEsc(p.title)}</span>
                <span class="tb-badge ${installed ? "ok" : "miss"}">${installed ? "✓ Установлена" : "Не установлена"}</span>
              </div>
              <div class="tb-badges">
                <span class="tb-badge" title="Лицензия распространения программы">📜 Лицензия: ${tbEsc(license)}</span>
                ${p.size_mb ? `<span class="tb-badge">~${Number(p.size_mb)} МБ</span>` : ""}
              </div>
              <p class="tb-prog-about">${tbEsc(p.about || "")}</p>
              <div class="tb-prog-meta">Команды: ${tbEsc(exes)}${installed && p.path ? ` · Путь: ${tbEsc(p.path)}` : ""}</div>
              <div class="tb-prog-foot">
                ${
                  installed
                    ? `<span class="tb-field-help">Доступна инструментам хаба</span>`
                    : superAdmin
                    ? `<button title="Установить программу на ПК хаба после подтверждения паролем" type="button" class="tb-btn sm primary" data-act="prog-install" data-prog="${tbEsc(p.id)}"${isRunning ? " disabled" : ""}>⬇ Установить</button>`
                    : `<button type="button" class="tb-btn sm" disabled title="Устанавливать программы на машину хаба может только супер-админ">🔒 Только супер-админ</button>`
                }
              </div>
            </div>`;
          })
          .join("")}</div>`
      : `<div class="tb-empty">Список внешних программ пуст или недоступен.</div>`;

    return `<div class="tb-panel">
      <div class="tb-tool-head">
        <h3 class="tb-tool-title">📦 Внешние программы на машине хаба</h3>
        <p class="tb-tool-help">Свободные программы с открытым исходным кодом для конвертации документов, PDF, архивов, распознавания текста (OCR) и медиафайлов. Установка выполняется системным пакетным менеджером только с подтверждением супер-админа и повторным вводом пароля.</p>
      </div>
      ${this.installError ? `<div class="tb-alert err">${tbEsc(this.installError)}</div>` : ""}
      ${statusBox}
      ${cardsHtml}
    </div>`;
  },

  renderAppsHtml() {
    const apps = Array.isArray(this.apps) ? this.apps : [];
    const noteHtml = `<div class="tb-alert info tb-apps-note">
      <b>Как дать эти программы нейросети:</b> в «Чате ИИ» напишите <b>@apps</b>, выберите режим с инструментами — каждое действие модель согласует с вами.
    </div>`;

    const cardsHtml = apps.length
      ? `<div class="tb-app-grid">${apps
          .map((a) => {
            const installed = Boolean(a.installed);
            const badge = installed
              ? `<span class="tb-badge ok">✓ Установлена</span>`
              : a.id === "vscode"
              ? `<span class="tb-badge miss">✗ Нет — поставьте на вкладке «Программы»</span>`
              : `<span class="tb-badge miss">✗ Нет — поставьте через ArtCraft Launcher</span>`;
            const pathHtml = a.path
              ? `<div class="tb-app-path" title="${tbEsc(a.path)}">Путь: ${tbEsc(a.path)}</div>`
              : "";
            const footHtml = installed
              ? `<button title="Открыть приложение на ПК хаба после подтверждения паролем" type="button" class="tb-btn sm primary" data-act="app-open" data-app="${tbEsc(a.id)}"${this.appOpeningId ? " disabled" : ""}>🚀 Открыть на ПК хаба</button>`
              : `<span class="tb-field-help">${
                  a.id === "vscode" ? "Установка — на вкладке «Программы»" : "Установка — через ArtCraft Launcher"
                }</span>`;
            return `<div class="tb-app-card" data-app-card="${tbEsc(a.id)}">
              <div class="tb-prog-head">
                <span class="tb-prog-title">${tbEsc(a.title)}</span>
                ${badge}
              </div>
              <p class="tb-prog-about">${tbEsc(a.about || "")}</p>
              ${pathHtml}
              <div class="tb-prog-foot">${footHtml}</div>
            </div>`;
          })
          .join("")}</div>`
      : `<div class="tb-empty">${this.appsLoaded ? "Список приложений пуст или недоступен." : "Загрузка списка приложений…"}</div>`;

    return `<div class="tb-panel">
      <div class="tb-step-head">
        <div>
          <h3 class="tb-tool-title">🖥 Приложения на ПК хаба</h3>
          <p class="tb-tool-help">Программы, уже установленные на компьютере хаба. Открыть можно только от имени супер-админа — потребуется повторно ввести пароль. Это не внешние программы для инструментов со вкладки «Программы».</p>
        </div>
        <button title="Заново проверить список и состояние приложений на ПК хаба" type="button" class="tb-btn sm" data-act="apps-refresh"${this.appOpeningId ? " disabled" : ""}>↻ Обновить</button>
      </div>
      ${noteHtml}
      ${this.appsError ? `<div class="tb-alert err">${tbEsc(this.appsError)}</div>` : ""}
      ${this.appOpenError ? `<div class="tb-alert err">${tbEsc(this.appOpenError)}</div>` : ""}
      ${cardsHtml}
    </div>`;
  },

  renderHistoryHtml() {
    const rows = Array.isArray(this.history) ? this.history : [];
    const listHtml = rows.length
      ? `<div class="tb-hist-list">${rows
          .map(
            (h) => `<div class="tb-hist-row">
              <div class="tb-hist-main">
                <span class="tb-badge ${h.ok ? "ok" : "risk-change"}">${h.ok ? "✓ Успешно" : "✕ Ошибка"}</span>
                <b>${tbEsc(h.title || h.tool)}</b>
                <span class="tb-bounds">${tbEsc(h.tool)}</span>
              </div>
              <div class="tb-hist-meta">
                <span>${tbEsc(this.fmtDuration(h.duration_ms))}</span>
                <span>${tbEsc(this.fmtStamp(h.ts))}</span>
                <button title="Открыть форму инструмента из этой записи истории" type="button" class="tb-btn sm" data-act="hist-open" data-tool="${tbEsc(h.tool)}">Открыть</button>
              </div>
            </div>`
          )
          .join("")}</div>`
      : `<div class="tb-empty">История запусков пока пуста. Запустите любой инструмент в каталоге или цепочку.</div>`;

    return `<div class="tb-panel">
      <div class="tb-step-head">
        <div>
          <h3 class="tb-tool-title">🕓 История запусков</h3>
          <p class="tb-tool-help">Последние запуски инструментов и цепочек для вашей учётной записи.</p>
        </div>
        <button title="Заново загрузить историю запусков инструментов" type="button" class="tb-btn sm" data-act="hist-refresh">↻ Обновить</button>
      </div>
      ${listHtml}
    </div>`;
  },

  render() {
    const box = this.root;
    if (!box) return;
    const inChatCls = this.isInChat() ? " tb-in-chat" : "";

    if (this.loading && !this.tools.length) {
      box.innerHTML = `<div class="tb-wrap${inChatCls}">${this.renderBannerHtml()}<div class="tb-panel"><div class="tb-empty">Загрузка каталога инструментов…</div></div></div>`;
      return;
    }

    if (this.loadError && !this.tools.length) {
      box.innerHTML = `<div class="tb-wrap${inChatCls}">
        ${this.renderBannerHtml()}
        <div class="tb-panel">
          <div class="tb-alert err">${tbEsc(this.loadError)}</div>
          <div class="tb-actions"><button title="Повторно загрузить список инструментов с хаба" type="button" class="tb-btn primary" data-act="reload-catalog">↻ Повторить загрузку</button></div>
        </div>
      </div>`;
      return;
    }

    let bodyHtml = "";
    if (this.tab === "chains") bodyHtml = this.renderChainsHtml();
    else if (this.tab === "programs" && this.isAdmin()) bodyHtml = this.renderProgramsHtml();
    else if (this.tab === "apps" && this.isSuperAdmin()) bodyHtml = this.renderAppsHtml();
    else if (this.tab === "history") bodyHtml = this.renderHistoryHtml();
    else bodyHtml = this.renderCatalogHtml();

    box.innerHTML = `<div class="tb-wrap${inChatCls}">
      ${this.renderBannerHtml()}
      ${this.renderNavHtml()}
      ${bodyHtml}
    </div>`;
  },

  // ---- синхронизация ввода формы и делегирование событий ----
  writeFieldValue(fieldKey, val) {
    const parts = String(fieldKey || "").split(":");
    if (parts.length < 3) return;
    const kind = parts[0];
    const idOrIdx = parts[1];
    const paramName = parts.slice(2).join(":");
    if (kind === "tool") {
      const cur = this.formValues.get(idOrIdx) || {};
      cur[paramName] = val;
      this.formValues.set(idOrIdx, cur);
    } else if (kind === "chain") {
      const step = this.chainDraft.steps[Number(idOrIdx)];
      if (step) {
        step.args = step.args || {};
        step.args[paramName] = val;
      }
    }
  },

  bindContainer(container) {
    container.onclick = (e) => {
      const btn = e.target && e.target.closest ? e.target.closest("[data-act]") : null;
      if (!btn) return;
      const act = btn.dataset.act;
      if (act === "reload-catalog") {
        this.loadCatalog();
      } else if (act === "switch-tab") {
        const nextTab = btn.dataset.tab || "catalog";
        this.tab = nextTab;
        if (nextTab === "chains" && !this.chainsLoaded) this.loadChains();
        else if (nextTab === "history") this.loadHistory();
        else if (nextTab === "programs" && this.isSuperAdmin() && !this.installInfo) {
          this.render();
          this.pollInstallStatus();
        } else if (nextTab === "apps" && this.isSuperAdmin() && !this.appsLoaded) {
          this.render();
          this.loadApps();
        } else {
          this.render();
        }
      } else if (act === "pick-cat") {
        this.category = btn.dataset.cat || "all";
        this.detailOpen = false;
        this.render();
      } else if (act === "clear-search") {
        this.search = "";
        this.render();
      } else if (act === "pick-tool") {
        this.selectTool(btn.dataset.tool, true);
      } else if (act === "back-list") {
        this.detailOpen = false;
        this.render();
      } else if (act === "run-tool") {
        this.runSelectedTool();
      } else if (act === "reset-tool") {
        this.resetToolForm(this.selectedToolId);
      } else if (act === "file-pick") {
        const fkey = btn.dataset.fkey;
        const inp = container.querySelector(`[data-file-input="${CSS && CSS.escape ? CSS.escape(fkey) : fkey}"]`);
        if (inp && typeof inp.click === "function") inp.click();
      } else if (act === "file-remove") {
        this.removeFileFromField(btn.dataset.fkey, Number(btn.dataset.fidx));
      } else if (act === "copy-result") {
        const res = btn.dataset.scope === "chain" ? this.chainResult : this.lastResult;
        this.copyResult(res);
      } else if (act === "insert-chat") {
        const res = btn.dataset.scope === "chain" ? this.chainResult : this.lastResult;
        const text = this.formatResultText(res);
        if (this.opts && typeof this.opts.onInsert === "function") this.opts.onInsert(text);
        else this.insertIntoChat(text);
      } else if (act === "dl-file") {
        const res = btn.dataset.scope === "chain" ? this.chainResult : this.lastResult;
        const fileSpec = res && Array.isArray(res.files) ? res.files[Number(btn.dataset.fidx)] : null;
        if (fileSpec) this.downloadOutputFile(fileSpec);
      } else if (act === "chain-new") {
        this.resetChainDraft();
        this.render();
      } else if (act === "step-add") {
        this.addChainStep();
      } else if (act === "step-remove") {
        this.removeChainStep(Number(btn.dataset.sidx));
      } else if (act === "step-up") {
        this.moveChainStep(Number(btn.dataset.sidx), -1);
      } else if (act === "step-down") {
        this.moveChainStep(Number(btn.dataset.sidx), 1);
      } else if (act === "chain-save") {
        this.saveChainDraft();
      } else if (act === "chain-run-draft") {
        this.runChain("");
      } else if (act === "chain-run-saved") {
        this.runChain(btn.dataset.cid || "");
      } else if (act === "chain-load") {
        this.loadChainIntoDraft(btn.dataset.cid || "");
      } else if (act === "chain-delete") {
        this.deleteChainById(btn.dataset.cid || "");
      } else if (act === "prog-install") {
        this.confirmInstallProgram(btn.dataset.prog || "");
      } else if (act === "install-poll") {
        this.pollInstallStatus();
      } else if (act === "app-open") {
        this.openApp(btn.dataset.app || "");
      } else if (act === "apps-refresh") {
        this.appsLoaded = false;
        this.appsError = "";
        this.loadApps();
      } else if (act === "hist-refresh") {
        this.loadHistory();
      } else if (act === "hist-open") {
        this.tab = "catalog";
        this.selectTool(btn.dataset.tool || "", true);
      }
    };

    container.oninput = (e) => {
      const t = e.target;
      if (!t) return;
      if (t.dataset && t.dataset.tbSearch) {
        this.search = t.value || "";
        this.detailOpen = false;
        this.render();
        const searchEl = container.querySelector("[data-tb-search]");
        if (searchEl && typeof searchEl.focus === "function") {
          searchEl.focus();
          if (typeof searchEl.setSelectionRange === "function") {
            const len = searchEl.value.length;
            try { searchEl.setSelectionRange(len, len); } catch (_) {}
          }
        }
        return;
      }
      if (t.dataset && t.dataset.chainTitle) {
        this.chainDraft.title = t.value || "";
        return;
      }
      if (t.dataset && t.dataset.tbInput && t.dataset.ptype !== "bool") {
        this.writeFieldValue(t.dataset.tbInput, t.value);
      }
    };

    container.onchange = (e) => {
      const t = e.target;
      if (!t || !t.dataset) return;
      if (t.dataset.fileInput) {
        const fkey = t.dataset.fileInput;
        const zone = container.querySelector(`[data-dropzone="${CSS && CSS.escape ? CSS.escape(fkey) : fkey}"]`);
        const mult = zone && zone.dataset.multiple === "1";
        this.addFilesToField(fkey, t.files, mult);
        t.value = "";
        return;
      }
      if (t.dataset.chainTool !== undefined) {
        this.setChainStepTool(Number(t.dataset.chainTool), t.value);
        return;
      }
      if (t.dataset.chainInput !== undefined) {
        const step = this.chainDraft.steps[Number(t.dataset.chainInput)];
        if (step) {
          step.input = t.value || "";
          this.render();
        }
        return;
      }
      if (t.dataset.tbInput) {
        const val = t.dataset.ptype === "bool" ? Boolean(t.checked) : t.value;
        this.writeFieldValue(t.dataset.tbInput, val);
      }
    };

    if (typeof container.addEventListener === "function") {
      container.addEventListener("dragover", (e) => {
        const zone = e.target && e.target.closest ? e.target.closest("[data-dropzone]") : null;
        if (!zone) return;
        e.preventDefault();
        zone.classList.add("dragover");
      });
      container.addEventListener("dragleave", (e) => {
        const zone = e.target && e.target.closest ? e.target.closest("[data-dropzone]") : null;
        if (!zone) return;
        if (!zone.contains || !zone.contains(e.relatedTarget)) {
          zone.classList.remove("dragover");
        }
      });
      container.addEventListener("drop", (e) => {
        const zone = e.target && e.target.closest ? e.target.closest("[data-dropzone]") : null;
        if (!zone) return;
        e.preventDefault();
        zone.classList.remove("dragover");
        const files = e.dataTransfer && e.dataTransfer.files;
        if (files && files.length) {
          this.addFilesToField(zone.dataset.dropzone, files, zone.dataset.multiple === "1");
        }
      });
    }
  },
};

// ---- Подключение вкладки хаба «🧰 Инструменты» без правки web/app.js ----
(() => {
  if (typeof Shell !== "undefined" && Shell.TITLES) {
    Shell.TITLES.toolbox = ["Инструменты", "программы хаба без ИИ · таблицы · файлы · цепочки"];
  }
  if (typeof UI !== "undefined" && typeof UI.showTab === "function") {
    const origShowTab = UI.showTab.bind(UI);
    UI.showTab = function (name, silent) {
      if (this.tab === "toolbox" && name !== "toolbox") Toolbox.leave();
      const res = origShowTab(name, silent);
      if (typeof Shell !== "undefined" && Shell.TITLES && !Shell.TITLES.toolbox) {
        Shell.TITLES.toolbox = ["Инструменты", "программы хаба без ИИ · таблицы · файлы · цепочки"];
      }
      if (name === "toolbox") {
        if (typeof $ === "function") {
          const pt = $("pageTitle"), ps = $("pageSub");
          if (pt && pt.textContent === "toolbox") {
            pt.textContent = "Инструменты";
            if (ps) ps.textContent = "программы хаба без ИИ · таблицы · файлы · цепочки";
          }
        }
        Toolbox.open();
      }
      return res;
    };
  }
})();
