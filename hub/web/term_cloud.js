"use strict";
// ---------------------------------------------------------------------------
// Терминал → «🔑 Подключения» (администратор): облачные нейросети Sky — ключи API, клиенты CLI,
// почтовый ящик и доска NeuroLaB. Каталог готовых карточек: вводится только ключ, остальное — в «✎».
// sky.agents в /api/settings заменяется целиком, поэтому перед каждой правкой — свежий GET /api/sky/status,
// правка одного агента по id, POST всего списка, затем Term.refreshSky() (docs/TERMINAL_PANEL.md §5).
// Ключ живёт только в поле ввода до отправки: не в атрибутах, не в localStorage, не в тостах и не в консоли.
// Тексты агентов и статусов — недоверенные данные: в разметку только через esc(), id — в data-*.
// ---------------------------------------------------------------------------
const Cloud = {
  el: null,
  mode: "api",              // внутренняя вкладка: api | cli | desk
  catalogOpen: false,
  editing: new Set(),       // id карточек с открытой формой «✎»
  drafts: {},               // id -> поля формы, которые правил пользователь (без ключей)
  testing: new Set(),
  saving: false,            // одна запись за раз: sky.agents заменяется целиком
  focusKey: "",             // после добавления — фокус на поле ключа этой карточки
  reveal: "",               // прокрутить к карточке
  pendingEdit: "",          // Cloud.edit() пришёл раньше данных Sky
  forceIds: new Set(),      // карточки, которые перерисовать даже с фокусом внутри
  stale: true,
  sigHead: "", sigCat: "", cardSig: new Map(),

  GROUPS: [["api", "🔑 API-ключи"], ["cli", "⌨ CLI-клиенты"], ["desk", "📮 Ящик и доска"]],
  PROVIDERS: ["anthropic", "openai", "gemini", "vertex", "openai_compat", "cli", "desk", "neurolab"],
  EFFORTS: ["", "low", "medium", "high", "xhigh", "max"],
  KINDS: { solve: { icon: "🧩", name: "Решить" }, research: { icon: "🔎", name: "Углублённый поиск" },
    recall: { icon: "🧠", name: "Память агента" }, review: { icon: "🧐", name: "Проверка" } },
  // запасная копия sky_support.CLI_PRESETS — если /api/sky/status их не отдал
  CLI_PRESETS: { claude: ["claude", "-p", "--output-format", "text"], codex: ["codex", "exec", "--skip-git-repo-check", "--sandbox", "read-only", "-"], gemini: ["gemini"] },
  // вход по подписке выполняется один раз в терминале машины хаба; хаб входом не управляет
  CLI_HELP: {
    claude: { install: "npm install -g @anthropic-ai/claude-code", steps: [["claude", "запустить клиент"], ["/login", "внутри клиента: вход по подписке Claude"]] },
    codex: { install: "npm install -g @openai/codex", steps: [["codex login", "вход по подписке ChatGPT"]] },
    gemini: { install: "npm install -g @google/gemini-cli", steps: [["gemini", "запустить клиент и выбрать вход через Google"]] },
  },

  // Готовые карточки: заполнено всё, кроме ключа. Модель Claude/GPT/Gemini — по умолчанию провайдера из /api/sky/status.
  // Для openai_compat хаб шлёт запрос на base_url + "/chat/completions". key_hint — только текст, хаб туда не ходит.
  CATALOG: [
    { key: "claude_api", group: "api", name: "Claude", avatar: "🟠", color: "#d97757", provider: "anthropic", kinds: ["solve", "research", "review", "recall"], priority: 1,
      description: "Сильнейший в коде, архитектуре, длинных рассуждениях и проверке.", key_hint: "https://console.anthropic.com/settings/keys" },
    { key: "gpt_api", group: "api", name: "GPT", avatar: "🟢", color: "#10a37f", provider: "openai", kinds: ["solve", "research", "review"], priority: 2,
      description: "Широкие общие знания, математика, быстрые ответы.", key_hint: "https://platform.openai.com/api-keys" },
    { key: "gemini_api", group: "api", name: "Gemini", avatar: "🔷", color: "#4285f4", provider: "gemini", kinds: ["research", "solve", "review"], priority: 3,
      description: "Длинный контекст, свежие знания, разбор больших документов.", key_hint: "https://aistudio.google.com/apikey" },
    { key: "gemini_vertex", group: "api", name: "Gemini (Vertex AI)", avatar: "☁️", color: "#34a853", provider: "vertex", kinds: ["research", "solve", "review"], priority: 3,
      description: "Gemini через Google Cloud: оплата из кредитов Cloud. Ключ не нужен, если на машине хаба выполнен вход gcloud (ADC); иначе — JSON служебного аккаунта (роль Vertex AI User) или ключ API Vertex. Регион и проект — в адресе: …/v1 (global), https://europe-west4-aiplatform.googleapis.com/v1 или …/v1/projects/<проект>/locations/<регион>.", key_hint: "https://console.cloud.google.com/iam-admin/serviceaccounts" },
    { key: "openrouter", group: "api", name: "OpenRouter", avatar: "🔀", color: "#6467f2", provider: "openai_compat", base_url: "https://openrouter.ai/api/v1", model: "openrouter/auto",
      kinds: ["solve", "research", "review"], description: "Один ключ — сотни моделей разных компаний; auto сам выбирает модель под запрос.", key_hint: "https://openrouter.ai/keys" },
    { key: "deepseek", group: "api", name: "DeepSeek", avatar: "🐋", color: "#4d6bfe", provider: "openai_compat", base_url: "https://api.deepseek.com/v1", model: "deepseek-chat", max_tokens: 8000,
      kinds: ["solve", "review"], description: "Сильный и недорогой в коде и математике.", key_hint: "https://platform.deepseek.com/api_keys" },
    { key: "mistral", group: "api", name: "Mistral", avatar: "🌀", color: "#fa520f", provider: "openai_compat", base_url: "https://api.mistral.ai/v1", model: "mistral-large-latest",
      kinds: ["solve", "research", "review"], description: "Европейская модель: тексты, перевод, код.", key_hint: "https://console.mistral.ai/api-keys" },
    { key: "groq", group: "api", name: "Groq", avatar: "⚡", color: "#f55036", provider: "openai_compat", base_url: "https://api.groq.com/openai/v1", model: "llama-3.3-70b-versatile",
      kinds: ["solve", "review"], description: "Очень быстрые ответы открытых моделей.", key_hint: "https://console.groq.com/keys" },
    { key: "xai", group: "api", name: "xAI Grok", avatar: "✖️", color: "#9ca3af", provider: "openai_compat", base_url: "https://api.x.ai/v1", model: "grok-4",
      kinds: ["solve", "research", "review"], description: "Рассуждения, математика, свежие знания.", key_hint: "https://console.x.ai" },
    { key: "moonshot", group: "api", name: "Moonshot Kimi", avatar: "🌙", color: "#7c83ff", provider: "openai_compat", base_url: "https://api.moonshot.ai/v1", model: "kimi-k2-0905-preview",
      kinds: ["solve", "research", "review"], description: "Длинный контекст, код и многошаговые задачи.", key_hint: "https://platform.moonshot.ai/console/api-keys" },
    { key: "zhipu", group: "api", name: "Zhipu GLM", avatar: "🔵", color: "#3b6cf6", provider: "openai_compat", base_url: "https://open.bigmodel.cn/api/paas/v4", model: "glm-4.6",
      kinds: ["solve", "review"], description: "Код и рассуждения, длинный контекст.", key_hint: "https://open.bigmodel.cn/usercenter/apikeys" },
    { key: "qwen", group: "api", name: "Qwen (DashScope)", avatar: "🟣", color: "#615ced", provider: "openai_compat", base_url: "https://dashscope-intl.aliyuncs.com/compatible-mode/v1", model: "qwen-max", max_tokens: 8000,
      kinds: ["solve", "research", "review"], description: "Модели Alibaba: многоязычные тексты и код.", key_hint: "https://modelstudio.console.alibabacloud.com" },
    { key: "together", group: "api", name: "Together", avatar: "🤝", color: "#0f6fff", provider: "openai_compat", base_url: "https://api.together.xyz/v1", model: "meta-llama/Llama-3.3-70B-Instruct-Turbo",
      kinds: ["solve", "review"], description: "Открытые модели в облаке: Llama, Qwen, DeepSeek и другие.", key_hint: "https://api.together.ai/settings/api-keys" },
    { key: "perplexity", group: "api", name: "Perplexity", avatar: "🔎", color: "#20808d", provider: "openai_compat", base_url: "https://api.perplexity.ai", model: "sonar-pro", max_tokens: 8000,
      kinds: ["research", "solve"], description: "Поиск в интернете со ссылками на источники.", key_hint: "https://www.perplexity.ai/settings/api" },
    { key: "claude_code", group: "cli", name: "Claude Code", avatar: "✳️", color: "#d97757", provider: "cli", cli: "claude", kinds: ["solve", "recall", "review"], priority: 4, timeout_s: 900,
      description: "Клиент Claude по подписке. С рабочей папкой проекта видит его CLAUDE.md и память.", key_hint: "https://github.com/anthropics/claude-code" },
    { key: "codex_cli", group: "cli", name: "Codex CLI", avatar: "⬛", color: "#94a3b8", provider: "cli", cli: "codex", kinds: ["solve", "review"], priority: 5, timeout_s: 900,
      description: "Клиент OpenAI Codex по подписке, песочница только на чтение.", key_hint: "https://github.com/openai/codex" },
    { key: "gemini_cli", group: "cli", name: "Gemini CLI", avatar: "💠", color: "#4285f4", provider: "cli", cli: "gemini", kinds: ["solve", "research", "review"], priority: 5, timeout_s: 900,
      description: "Клиент Google Gemini, вход через аккаунт Google.", key_hint: "https://github.com/google-gemini/gemini-cli" },
  ],

  // ---- чистые функции ---------------------------------------------------------------------
  // id агента — как ID_RE в sky_support.py: [a-z0-9_], 1…32, без «_» по краям
  slug(s) {
    const v = String(s || "").toLowerCase().replace(/[^a-z0-9_]+/g, "_").replace(/^_+|_+$/g, "").slice(0, 32).replace(/_+$/, "");
    return v || "agent";
  },
  uniqueId(base, existingIds) {
    const taken = new Set((existingIds || []).map(x => String(x).toLowerCase()));
    const b = this.slug(base);
    if (!taken.has(b)) return b;
    for (let n = 2; ; n++) {
      const suf = "_" + n;
      const id = b.slice(0, 32 - suf.length).replace(/_+$/, "") + suf;
      if (!taken.has(id)) return id;
    }
  },
  // новый список: агент с тем же id заменяется на месте, иначе добавляется в конец
  mergeAgent(freshAgents, agent) {
    const list = JSON.parse(JSON.stringify(Array.isArray(freshAgents) ? freshAgents : []));
    if (!agent || !agent.id) return list;
    const copy = JSON.parse(JSON.stringify(agent));
    const i = list.findIndex(a => a && a.id === copy.id);
    if (i >= 0) list[i] = copy; else list.push(copy);
    return list;
  },
  entryModel(entry, sky) { return entry.model || (((sky && sky.providers) || {})[entry.provider] || {}).model || ""; },
  entryUrl(entry, sky) { return entry.base_url || (((sky && sky.providers) || {})[entry.provider] || {}).base_url || ""; },
  entryArgv(entry, sky) {
    const p = (sky && sky.cli_presets) || {};
    return [...(p[entry.cli] || this.CLI_PRESETS[entry.cli] || this.CLI_PRESETS.claude)];
  },
  newAgentFrom(entry, existingIds, sky) {
    const id = this.uniqueId(entry.key, existingIds);
    const n = id === this.slug(entry.key) ? "" : id.split("_").pop();
    const a = { id, name: entry.name + (n ? ` (${n})` : ""), avatar: entry.avatar || "☁️", color: this.safeColor(entry.color), provider: entry.provider,
      enabled: true, kinds: [...(entry.kinds || ["solve"])], priority: entry.priority ?? 5, description: entry.description || "",
      daily_limit: 0, timeout_s: entry.timeout_s || 300, max_tokens: entry.max_tokens || 16000 };
    if (entry.group === "cli") a.cli = { argv: this.entryArgv(entry, sky), cwd: "", model: "", effort: "" };
    else {
      const model = this.entryModel(entry, sky), url = this.entryUrl(entry, sky);
      if (model) a.model = model;
      if (url) a.base_url = url;
      if (entry.provider === "anthropic") { a.effort = "high"; a.fallbacks = true; }
    }
    return a;
  },
  cmdName(argv0) { return String(argv0 || "").split(/[\\/]/).pop().toLowerCase().replace(/\.(cmd|exe|bat|ps1)$/, ""); },
  normUrl(u) { return String(u || "").trim().replace(/\/+$/, "").toLowerCase(); },
  host(u) { return String(u || "").replace(/^https?:\/\//i, "").split("/")[0]; },
  // уже добавлена? API — тот же провайдер, адрес и модель; CLI — та же команда. -> агент или null
  presentIn(entry, agents, sky) {
    const list = agents || [];
    if (entry.group === "cli") {
      const c = this.cmdName(this.entryArgv(entry, sky)[0]);
      return list.find(a => a.provider === "cli" && this.cmdName(((a.cli || {}).argv || [])[0]) === c) || null;
    }
    const prov = ((sky && sky.providers) || {})[entry.provider] || {};
    const url = this.normUrl(this.entryUrl(entry, sky)), model = this.entryModel(entry, sky);
    return list.find(a => a.provider === entry.provider && this.normUrl(a.base_url || prov.base_url) === url && (a.model || prov.model || "") === model) || null;
  },
  transportOf(a, P) { return ((P || {})[a.provider] || {}).transport || { cli: "cli", desk: "desk", neurolab: "neurolab" }[a.provider] || "api"; },
  groupOf(a, P) { const t = this.transportOf(a, P); return t === "api" || t === "cli" ? t : "desk"; },
  // цвет агента попадает в style="--nc:…": только #hex или имя цвета, иначе — по умолчанию
  safeColor(c) { const v = String(c || "").trim(); return /^#[0-9a-f]{3,8}$/i.test(v) || /^[a-z]{3,20}$/i.test(v) ? v : "#38bdf8"; },
  hexColor(c) {
    const v = String(c || "").trim();
    if (/^#[0-9a-f]{6}$/i.test(v)) return v.toLowerCase();
    if (/^#[0-9a-f]{3}$/i.test(v)) return "#" + v.slice(1).split("").map(x => x + x).join("").toLowerCase();
    return "#38bdf8";
  },
  // форма «✎» -> {agent} или {error}; меняются только поля, которые правил пользователь
  buildPatch(agent, draft, transport) {
    const d = draft || {}, a = JSON.parse(JSON.stringify(agent || {}));
    const has = (k) => Object.prototype.hasOwnProperty.call(d, k);
    if (has("name")) { const v = String(d.name).trim(); if (!v) return { error: "Имя не может быть пустым" }; a.name = v.slice(0, 60); }
    if (has("avatar")) { const v = String(d.avatar).trim(); if (v) a.avatar = v.slice(0, 8); }
    if (has("color")) a.color = this.safeColor(d.color);
    if (has("description")) a.description = String(d.description).slice(0, 400);
    const ints = [["max_tokens", 64, 128000, "max_tokens"], ["timeout_s", 10, 7200, "Таймаут"], ["priority", 0, 99, "Приоритет"], ["daily_limit", 0, 100000, "Лимит в день"]];
    for (const [k, lo, hi, label] of ints) {
      if (!has(k)) continue;
      const n = Math.round(Number(d[k]));
      if (String(d[k]).trim() === "" || !Number.isFinite(n)) return { error: `${label}: нужно число` };
      a[k] = Math.max(lo, Math.min(hi, n));
    }
    if (has("kinds")) { if (!Array.isArray(d.kinds) || !d.kinds.length) return { error: "Отметьте хотя бы один вид задач" }; a.kinds = [...d.kinds]; }
    if (transport === "api") {
      if (has("model")) { const v = String(d.model).trim(); if (!v) return { error: "Укажите модель" }; a.model = v.slice(0, 120); }
      if (has("base_url") && (a.provider === "openai_compat" || a.provider === "vertex")) {
        const v = String(d.base_url).trim().replace(/\/+$/, "");
        if (!/^https?:\/\/[^\s/]+\S*$/i.test(v)) return { error: "Адрес API должен начинаться с https:// (или http:// для своего сервера)" };
        a.base_url = v;
      }
      if (has("effort") && a.provider === "anthropic") a.effort = this.EFFORTS.includes(d.effort) ? d.effort : "high";
    } else if (transport === "cli") {
      const cli = { argv: [], cwd: "", model: "", effort: "", ...(a.cli || {}) };
      if (has("argv")) { const v = String(d.argv).trim().split(/\s+/).filter(Boolean); if (!v.length) return { error: "Укажите команду клиента" }; cli.argv = v.slice(0, 40); }
      if (has("cwd")) cli.cwd = String(d.cwd).trim();
      if (has("cli_model")) cli.model = String(d.cli_model).trim().slice(0, 120);
      if (has("cli_effort")) cli.effort = this.EFFORTS.includes(d.cli_effort) ? d.cli_effort : "";
      a.cli = cli;
    }
    return { agent: a };
  },

  // ---- данные ------------------------------------------------------------------------------
  skyData() { return typeof Term !== "undefined" && Term.sky && Term.sky.settings ? Term.sky : null; },
  skyOn(sky) { const s = sky || this.skyData(); return !!(s && s.settings && s.settings.enabled); },
  providers() { const s = this.skyData(); return (s && s.providers) || {}; },
  kinds() { const s = this.skyData(); return (s && s.kinds) || this.KINDS; },
  presets() { const s = this.skyData(); return (s && s.cli_presets) || this.CLI_PRESETS; },
  agentById(id) { const s = this.skyData(); return s ? (s.settings.agents || []).find(a => a.id === id) || null : null; },
  statusOf(id, sky) { const s = sky || this.skyData(); return ((s && s.status && s.status.agents) || []).find(a => a.id === id) || {}; },
  agentsIn(mode, sky) { const P = sky.providers || {}; return (sky.settings.agents || []).filter(a => this.groupOf(a, P) === mode); },
  keyHint(a, P) {
    const e = a.provider === "openai_compat"
      ? this.CATALOG.find(x => x.provider === "openai_compat" && this.host(x.base_url) === this.host(a.base_url))
      : this.CATALOG.find(x => x.group === "api" && x.provider === a.provider);
    return e ? e.key_hint : "";
  },
  cliHelp(argv0) { return this.CLI_HELP[this.cmdName(argv0)] || null; },

  // ---- разметка ----------------------------------------------------------------------------
  stateOf(a, st, skyOn) {
    const p = typeof Term !== "undefined" && Term.pings ? Term.pings["sky:" + a.id] : null;
    if (!skyOn) return ["", "облако выключено", "Включите «☁ Облако (Sky)» вверху вкладки"];
    if (!a.enabled) return ["", "не подключена", "Переключатель «Подключено» выключен"];
    if (!("ready" in st)) return ["", "проверяю…", ""];
    if (st.ready === false) return ["warn", st.why || "не готова", ""];
    if (p && p.ok) return ["ok", "на связи" + (p.latency_ms != null ? " · " + fmtMs(p.latency_ms) : ""), ""];
    if (p) return ["err", "нет связи", p.error || ""];
    return ["ok", typeof st.why === "string" && st.why ? st.why : "готова", ""];
  },
  badge(a, st) {
    const [cls, text, title] = this.stateOf(a, st, this.skyOn());
    return `<span class="badge ${cls}" title="${esc(title)}">● ${esc(text)}</span>`;
  },
  ro(rows) {
    return `<div class="cld-ro">${rows.filter(r => r[1] !== "" && r[1] != null).map(([k, v, cls]) =>
      `<div class="${cls || ""}"><span>${esc(k)}</span><b title="${esc(v)}">${esc(v)}</b></div>`).join("")}</div>`;
  },
  kindsText(a) { const K = this.kinds(); return (a.kinds || []).map(k => K[k] ? K[k].icon + " " + K[k].name : k).join(", "); },
  cardHead(a, st, P, sub) {
    const prov = P[a.provider] || {};
    return `<div class="cld-card-h">
        <span class="cld-ava">${esc(a.avatar || "☁️")}</span>
        <div class="cld-title"><b>${esc(a.name || a.id)}</b><span class="small muted">${esc(prov.label || a.provider)}${sub ? " · " + esc(sub) : ""}</span></div>
        <span class="cld-st">${this.badge(a, st)}</span>
        <label class="cld-on" title="Подключено: нейросеть участвует в работе кластера">
          <span class="small muted">Подключено</span><span class="switch"><input type="checkbox" data-sw="enable" ${a.enabled ? "checked" : ""} aria-label="Подключено"><span class="slider"></span></span>
        </label>
      </div>`;
  },
  wrapCard(a, inner, extra) {
    return `<div class="cld-card ${a.enabled ? "" : "off"} ${extra || ""}" data-id="${esc(a.id)}" style="--nc:${this.safeColor(a.color)}">${inner}</div>`;
  },
  cardHtml(a, st, P) {
    st = st || {}; P = P || {};
    const t = this.transportOf(a, P);
    if (t === "cli") return this.cliCard(a, st, P);
    if (t === "desk" || t === "neurolab") return this.briefCard(a, st, P, t);
    return this.apiCard(a, st, P);
  },
  apiCard(a, st, P) {
    const prov = P[a.provider] || {}, edit = this.editing.has(a.id);
    const src = st.key === "hub" ? ["ok", "ключ в хабе", ""]
      : st.key === "env" ? ["ok", "из переменной " + (prov.env || "окружения"), "Ключ из переменной окружения хаба; ключ, сохранённый здесь, важнее"]
      : st.key === "adc" ? ["ok", "вход gcloud (ADC)", "Ключ не нужен: хаб входит в Google Cloud учётной записью gcloud на этой машине; ключ, сохранённый здесь, важнее"]
      : a.provider === "openai_compat" ? ["", "без ключа", "Своему серверу ключ может быть не нужен; облачным сервисам — нужен"] : ["warn", "нет ключа", ""];
    const hint = this.keyHint(a, P);
    const inner = this.cardHead(a, st, P, a.model) + `
      <div class="cld-meta small"><span class="badge ${src[0]} cld-keysrc" title="${esc(src[2])}">🔑 ${esc(src[1])}</span><span class="mono muted">@${esc(a.id)}</span>${st.used_today ? `<span class="muted">сегодня: ${esc(st.used_today)} выз.</span>` : ""}</div>
      <div class="cld-key">
        <input type="password" class="cld-keyin" autocomplete="off" spellcheck="false" placeholder="${st.key === "hub" ? "новый ключ заменит прежний" : "вставьте ключ API"}" aria-label="Ключ API">
        <button type="button" class="btn sm primary" data-act="key-save">Сохранить</button>
        ${st.key === "hub" ? '<button type="button" class="btn sm ghost" data-act="key-del">Удалить ключ</button>' : ""}
      </div>
      ${hint ? `<div class="small muted cld-hint">Где взять ключ: <span class="mono">${esc(hint)}</span></div>` : ""}
      ${this.ro([["Модель", a.model, "wide mono"], ["Адрес API", a.base_url || prov.base_url, "wide mono"],
        ["Глубина (effort)", a.provider === "anthropic" ? (a.effort || "не передавать") : ""], ["max_tokens", a.max_tokens],
        ["Таймаут", a.timeout_s != null ? a.timeout_s + " с" : ""], ["Приоритет", a.priority], ["Лимит в день", a.daily_limit ? a.daily_limit : "нет"],
        ["Задачи", this.kindsText(a), "wide"]])}
      ${this.actsHtml(a, edit)}
      ${edit ? this.editorHtml(a, "api") : ""}`;
    return this.wrapCard(a, inner, edit ? "editing" : "");
  },
  cliCard(a, st, P) {
    const cli = a.cli || {}, argv = cli.argv || [], help = this.cliHelp(argv[0]), edit = this.editing.has(a.id);
    const found = st.cli_path ? ["ok", "найден: " + st.cli_path] : ["warn", "не найден на машине хаба"];
    const cmd = (c, note) => `<div class="cld-cmd"><code class="mono">${esc(c)}</code><span class="small muted">${esc(note)}</span><button type="button" class="btn sm ghost" data-act="copy" data-copy="${esc(c)}" title="Копировать">📋</button></div>`;
    const login = help ? `<div class="cld-login"><div class="small"><b>Вход по подписке</b> — один раз в терминале машины хаба; хаб входом не управляет.</div>
        ${help.steps.map(([c, n]) => cmd(c, n)).join("")}${st.cli_path ? "" : cmd(help.install, "если клиента ещё нет — установить (нужен Node.js)")}</div>` : "";
    const inner = this.cardHead(a, st, P, cli.model || "") + `
      <div class="cld-meta small"><span class="badge ${found[0]}" title="${esc(found[1])}">${esc(found[1])}</span><span class="mono muted">@${esc(a.id)}</span>${st.used_today ? `<span class="muted">сегодня: ${esc(st.used_today)} выз.</span>` : ""}</div>
      ${this.ro([["Команда (задача уходит в stdin)", argv.join(" "), "wide mono"], ["Рабочая папка", cli.cwd || "изолированная (data/sky/work)", "wide mono"],
        ["Модель", cli.model || "из настроек клиента"], ["Глубина", cli.effort || "из настроек клиента"], ["Таймаут", a.timeout_s != null ? a.timeout_s + " с" : ""],
        ["Приоритет", a.priority], ["Лимит в день", a.daily_limit ? a.daily_limit : "нет"], ["Задачи", this.kindsText(a), "wide"]])}
      ${login}
      ${this.actsHtml(a, edit)}
      ${edit ? this.editorHtml(a, "cli") : ""}`;
    return this.wrapCard(a, inner, edit ? "editing" : "");
  },
  briefCard(a, st, P, t) {
    const rows = t === "neurolab"
      ? [["Агент площадки", (a.neurolab || {}).agent], ["Ветка", (a.neurolab || {}).branch], ["Ждать ответ", (a.neurolab || {}).wait_min != null ? a.neurolab.wait_min + " мин" : ""]]
      : [["Папка ящика", st.desk_path, "wide mono"], ["В очереди", st.queue], ["Токен HTTP", st.desk_token ? "выпущен" : "нет"], ["Ждать ответ", (a.desk || {}).wait_min != null ? a.desk.wait_min + " мин" : ""]];
    const inner = this.cardHead(a, st, P, "") + `
      ${a.description ? `<div class="small muted">${esc(a.description)}</div>` : ""}
      ${this.ro(rows)}
      <div class="cld-acts"><span class="mono small muted">@${esc(a.id)}</span><span class="grow"></span><button type="button" class="btn sm" data-act="to-sky">⚙ Настроить на вкладке ☁ Sky</button><button type="button" class="btn sm danger" data-act="remove" title="Убрать из облака и со схемы">🗑 Удалить</button></div>`;
    return this.wrapCard(a, inner, "cld-brief");
  },
  actsHtml(a, edit) {
    const busy = this.testing.has(a.id);
    return `<div class="cld-acts">
        <button type="button" class="btn sm" data-act="test" ${busy ? "disabled" : ""} title="Настоящий короткий вызов: тратит обращение и дневной лимит">${busy ? "⟲ проверяю…" : "⟲ Проверить"}</button>
        <button type="button" class="btn sm ${edit ? "primary" : ""}" data-act="edit" aria-expanded="${edit ? "true" : "false"}">✎ Редактировать</button>
      </div>`;
  },
  draftVal(id, k, def) { const d = this.drafts[id]; return d && Object.prototype.hasOwnProperty.call(d, k) ? d[k] : def; },
  editorHtml(a, t) {
    const id = a.id, v = (k, def) => this.draftVal(id, k, def), K = this.kinds(), kinds = v("kinds", a.kinds || []);
    const txt = (k, label, def, attrs, cls) => `<label class="${cls || ""}">${label}<input type="text" data-ed="${k}" value="${esc(v(k, def ?? ""))}" ${attrs || ""}></label>`;
    const num = (k, label, def, lo, hi) => `<label>${label}<input type="number" data-ed="${k}" min="${lo}" max="${hi}" value="${esc(v(k, def))}"></label>`;
    const sel = (k, label, def, opts) => `<label>${label}<select data-ed="${k}">${opts.map(([val, l]) => `<option value="${esc(val)}" ${String(v(k, def)) === val ? "selected" : ""}>${esc(l)}</option>`).join("")}</select></label>`;
    let f = txt("name", "Имя", a.name, 'maxlength="60"') + txt("avatar", "Аватар", a.avatar, 'maxlength="8"') +
      `<label>Цвет<input type="color" data-ed="color" value="${esc(this.hexColor(v("color", a.color)))}"></label>`;
    if (t === "api") {
      f += txt("model", "Модель", a.model, 'maxlength="120" spellcheck="false"');
      if (a.provider === "openai_compat") f += txt("base_url", "Адрес API (base_url)", a.base_url, 'placeholder="https://…/v1" spellcheck="false"', "wide");
      if (a.provider === "vertex") f += txt("base_url", "Адрес Vertex: регион и проект", a.base_url, 'placeholder="https://aiplatform.googleapis.com/v1/projects/<проект>/locations/global" spellcheck="false"', "wide");
      if (a.provider === "anthropic") f += sel("effort", "Глубина (effort)", a.effort ?? "high", this.EFFORTS.map(e => [e, e || "не передавать"]));
    } else {
      const cli = a.cli || {};
      f += txt("argv", "Команда (задача уходит в stdin)", (cli.argv || []).join(" "), 'spellcheck="false"', "wide") +
        sel("preset", "Готовые команды", "", [["", "—"], ...Object.keys(this.presets()).map(p => [p, p])]) +
        txt("cwd", "Рабочая папка (пусто — изолированная)", cli.cwd, 'placeholder="папка проекта с CLAUDE.md" spellcheck="false"', "wide") +
        txt("cli_model", "Модель CLI", cli.model, 'placeholder="из настроек клиента"') +
        sel("cli_effort", "Глубина", cli.effort || "", this.EFFORTS.map(e => [e, e || "из настроек клиента"]));
    }
    f += num("max_tokens", "max_tokens", a.max_tokens ?? 16000, 64, 128000) + num("timeout_s", "Таймаут, с", a.timeout_s ?? 300, 10, 7200) +
      num("priority", "Приоритет (меньше — раньше)", a.priority ?? 5, 0, 99) + num("daily_limit", "Лимит в день (0 — нет)", a.daily_limit ?? 0, 0, 100000);
    return `<div class="cld-edit">
        <div class="cld-grid">${f}</div>
        <div class="cld-kinds"><span class="small muted">Берёт задачи:</span>${Object.entries(K).map(([k, x]) =>
          `<button type="button" class="chip ${kinds.includes(k) ? "on" : ""}" data-act="ed-kind" data-kind="${esc(k)}" aria-pressed="${kinds.includes(k) ? "true" : "false"}">${esc(x.icon)} ${esc(x.name)}</button>`).join("")}</div>
        <label class="cld-desc">Описание — его читают узлы и диспетчер, выбирая нейросеть<textarea data-ed="description" rows="2" maxlength="400">${esc(v("description", a.description || ""))}</textarea></label>
        <div class="cld-acts"><button type="button" class="btn sm primary" data-act="ed-save">💾 Сохранить</button><button type="button" class="btn sm" data-act="ed-cancel">Отмена</button>
          <span class="grow"></span><button type="button" class="btn sm danger" data-act="remove">🗑 Удалить нейросеть</button></div>
      </div>`;
  },
  headHtml(sky) {
    const on = this.skyOn(sky), agents = (sky.settings && sky.settings.agents) || [], P = sky.providers || {};
    const cnt = (g) => { const xs = agents.filter(a => this.groupOf(a, P) === g); return `${xs.filter(a => a.enabled).length}/${xs.length}`; };
    const hint = {
      api: "Ключ хранится только на хабе и в интерфейс не возвращается. Без ключа хаб возьмёт переменную окружения, если она задана.",
      cli: "Клиент работает на машине хаба по вашей подписке: задача уходит ему в stdin. Войти в клиент нужно один раз в терминале.",
      desk: "Почтовый ящик и доска NeuroLaB отвечают не сразу и в консоль не зовутся. Их подробные настройки — на вкладке ☁ Sky.",
    }[this.mode] || "";
    return `<div class="cld-top">
        <label class="cld-main ${on ? "on" : ""}" title="Главный выключатель облака: выключено — наружу не уходит ничего">
          <span class="switch"><input type="checkbox" data-sw="sky" ${on ? "checked" : ""} aria-label="Облако (Sky)"><span class="slider"></span></span>
          <span><b>☁ Облако (Sky)</b><span class="small muted">${on ? "включено — узлы и консоль могут звать подключённые нейросети" : "выключено — в облако ничего не уходит"}</span></span>
        </label>
        <span class="grow"></span>
        <button type="button" class="btn ${this.catalogOpen ? "" : "primary"}" data-act="catalog" aria-expanded="${this.catalogOpen ? "true" : "false"}">${this.catalogOpen ? "✕ Закрыть каталог" : "＋ Добавить нейросеть"}</button>
      </div>
      <div class="cld-segrow"><div class="seg cld-seg" role="tablist">${this.GROUPS.map(([g, l]) =>
        `<button type="button" role="tab" data-act="seg" data-seg="${g}" class="${this.mode === g ? "active" : ""}" aria-selected="${this.mode === g ? "true" : "false"}" title="подключено / всего">${l} <span class="cld-cnt">${cnt(g)}</span></button>`).join("")}</div></div>
      <div class="small muted cld-hintline">${esc(hint)}</div>`;
  },
  catalogHtml(sky) {
    const agents = (sky.settings && sky.settings.agents) || [];
    const item = (e) => {
      const have = this.presentIn(e, agents, sky);
      const what = e.group === "cli" ? this.entryArgv(e, sky).join(" ") : this.entryModel(e, sky);
      const host = e.group === "cli" ? "" : this.host(this.entryUrl(e, sky));
      return `<div class="cld-cat-item ${have ? "have" : ""}" style="--nc:${this.safeColor(e.color)}">
          <span class="cld-ava">${esc(e.avatar)}</span>
          <div class="cld-cat-b"><b>${esc(e.name)}</b><span class="small mono muted">${esc(what)}${host ? " · " + esc(host) : ""}</span><span class="small muted">${esc(e.description)}</span></div>
          ${have ? `<button type="button" class="btn sm" data-act="cat-open" data-agent="${esc(have.id)}" title="Уже добавлена — открыть её карточку">✓ Открыть</button>`
            : `<button type="button" class="btn sm primary" data-act="cat-add" data-key="${esc(e.key)}" title="Добавить и подключить">＋ Добавить</button>`}
        </div>`;
    };
    const g = (grp) => this.CATALOG.filter(e => e.group === grp).map(item).join("");
    return `<div class="card cld-catbox"><div class="card-h">Каталог нейросетей <span class="muted small">— заполнено всё, кроме ключа; модель по умолчанию можно поменять в ✎</span></div>
        <div class="card-b"><div class="cld-cat-g">🔑 По ключу API</div><div class="cld-cat-grid">${g("api")}</div>
        <div class="cld-cat-g">⌨ Клиенты CLI по подписке</div><div class="cld-cat-grid">${g("cli")}</div></div></div>`;
  },
  emptyHtml(mode) {
    return `<div class="cld-empty muted small" data-mode="${esc(mode)}">${{
      api: "Нейросетей с ключом API пока нет — нажмите «＋ Добавить нейросеть».",
      cli: "Клиентов CLI пока нет — добавьте Claude Code, Codex или Gemini CLI из каталога.",
      desk: "Почтового ящика и агента доски нет. Их добавляют на вкладке ☁ Sky.",
    }[mode] || ""}</div>`;
  },

  // ---- отрисовка с сохранением ввода -------------------------------------------------------
  mount(el) {
    if (!el || this.el === el) return;
    this.el = el;
    try { const m = localStorage.getItem("bf.cloud.seg"); if (this.GROUPS.some(g => g[0] === m)) this.mode = m; } catch (e) {}
    el.addEventListener("click", (ev) => {
      const b = ev.target.closest && ev.target.closest("button[data-act]");
      if (!b || !el.contains(b) || b.disabled) return;
      const card = b.closest("[data-id]");
      this.act(b.dataset.act, card ? card.dataset.id : "", b);
    });
    el.addEventListener("change", (ev) => {
      const t = ev.target, card = t.closest ? t.closest("[data-id]") : null, id = card ? card.dataset.id : "";
      if (t.dataset.sw === "sky") return this.setSky(t.checked);
      if (t.dataset.sw === "enable" && id) return this.setEnabled(id, t.checked);
      if (t.dataset.ed && id) {
        if (t.dataset.ed !== "preset") return this.setDraft(id, t.dataset.ed, t.value);
        const p = this.presets()[t.value];
        if (p) { this.setDraft(id, "argv", p.join(" ")); this.force(id); }
      }
    });
    el.addEventListener("input", (ev) => {
      const t = ev.target;
      if (!t.dataset || !t.dataset.ed || t.dataset.ed === "preset") return;
      const card = t.closest("[data-id]");
      if (card) this.setDraft(card.dataset.id, t.dataset.ed, t.value);
    });
    el.addEventListener("keydown", (ev) => {
      const t = ev.target, card = t.closest ? t.closest("[data-id]") : null;
      if (!card) return;
      if (ev.key === "Enter" && t.classList.contains("cld-keyin")) { ev.preventDefault(); this.saveKey(card.dataset.id, t); }
      else if (ev.key === "Enter" && t.dataset.ed && t.tagName === "INPUT") { ev.preventDefault(); this.saveEdit(card.dataset.id); }
      else if (ev.key === "Escape" && t.dataset.ed) { ev.stopPropagation(); this.act("ed-cancel", card.dataset.id, t); }
    });
    if (typeof Term !== "undefined" && Term.on) {
      Term.on("data", () => this.render());
      Term.on("sub", (name) => { if (name === "cloud") this.render(); });
    }
    this.render();
  },

  act(act, id, b) {
    switch (act) {
      case "seg": return this.setMode(b.dataset.seg);
      case "catalog": this.catalogOpen = !this.catalogOpen; return this.render();
      case "cat-add": return this.add(b.dataset.key);
      case "cat-open": this.catalogOpen = false; return this.show(b.dataset.agent);
      case "key-save": return this.saveKey(id);
      case "key-del": return this.deleteKey(id);
      case "test": return this.test(id);
      case "edit": return this.editing.has(id) ? this.act("ed-cancel", id, b) : this.edit(id);
      case "ed-cancel": delete this.drafts[id]; this.editing.delete(id); return this.force(id);
      case "ed-save": return this.saveEdit(id);
      case "ed-kind": return this.toggleKind(id, b.dataset.kind);
      case "remove": return this.remove(id);
      case "copy": return this.copy(b.dataset.copy || "");
      case "to-sky": if (typeof UI !== "undefined") UI.showTab("sky"); return;
      case "reload": if (typeof Term !== "undefined") Term.refreshSky(); return;
    }
  },

  setMode(m) {
    if (!this.GROUPS.some(g => g[0] === m)) return;
    this.mode = m;
    try { localStorage.setItem("bf.cloud.seg", m); } catch (e) {}
    this.render();
  },
  setDraft(id, k, v) { (this.drafts[id] || (this.drafts[id] = {}))[k] = v; },
  toggleKind(id, k) {
    const a = this.agentById(id); if (!a || !k) return;
    const s = new Set(this.draftVal(id, "kinds", a.kinds || []));
    s.has(k) ? s.delete(k) : s.add(k);
    this.setDraft(id, "kinds", Object.keys(this.kinds()).filter(x => s.has(x)));
    this.force(id);
  },
  force(id) { this.forceIds.add(id); this.cardSig.delete(id); this.render(); },
  show(id) {
    const a = this.agentById(id); if (!a) return;
    this.mode = this.groupOf(a, this.providers());
    this.reveal = id;
    this.render();
  },
  // открыть форму «✎» карточки (зовёт и схема синапсов: «⚙ Настроить»)
  edit(id) {
    const a = this.agentById(id);
    if (!a) { this.pendingEdit = id; return; }
    this.pendingEdit = "";
    this.catalogOpen = false;
    this.mode = this.groupOf(a, this.providers());
    if (this.mode !== "desk") this.editing.add(id);      // ящик и доска настраиваются на вкладке ☁ Sky
    this.reveal = id;
    this.force(id);
  },

  cardEl(id) {
    const list = this.el && this.el.querySelector(".cld-list");
    if (!list) return null;
    for (const c of list.children) if (c.dataset && c.dataset.id === id) return c;
    return null;
  },
  keyInput(id) { const c = this.cardEl(id); return c ? c.querySelector(".cld-keyin") : null; },
  // фокус в поле ввода внутри карточки — фоновая перерисовка её не трогает (кнопки не считаются)
  typingIn(node) {
    const ae = typeof document !== "undefined" ? document.activeElement : null;
    return !!(ae && node && node.contains(ae) && /^(INPUT|TEXTAREA|SELECT)$/.test(ae.tagName) && ae.type !== "checkbox");
  },
  render(force) {
    const el = this.el;
    if (!el) return;
    if (typeof Term !== "undefined" && Term.sub && Term.sub !== "cloud") { this.stale = true; return; }
    if (force || this.stale) { this.sigHead = this.sigCat = ""; this.cardSig.clear(); this.stale = false; }
    const sky = this.skyData();
    if (!sky) {
      const err = typeof Term !== "undefined" ? Term.skyErr : "";
      el.innerHTML = `<div class="cld-empty muted">${err ? "Облако недоступно: " + esc(err) + ' <button type="button" class="btn sm" data-act="reload">⟳ Повторить</button>' : "Загружаю подключения…"}</div>`;
      this.sigHead = this.sigCat = ""; this.cardSig.clear();
      return;
    }
    if (this.pendingEdit && this.agentById(this.pendingEdit)) return this.edit(this.pendingEdit);
    let root = el.querySelector(".cld");
    if (!root) {
      el.innerHTML = '<div class="cld"><div class="cld-head"></div><div class="cld-cat"></div><div class="cld-list"></div></div>';
      root = el.querySelector(".cld"); this.sigHead = this.sigCat = ""; this.cardSig.clear();
    }
    const head = this.headHtml(sky);
    if (head !== this.sigHead) { root.querySelector(".cld-head").innerHTML = head; this.sigHead = head; }
    const cat = this.catalogOpen ? this.catalogHtml(sky) : "";
    if (cat !== this.sigCat) { root.querySelector(".cld-cat").innerHTML = cat; this.sigCat = cat; }

    const list = root.querySelector(".cld-list"), P = sky.providers || {};
    const agents = this.agentsIn(this.mode, sky), want = new Set(agents.map(a => a.id));
    for (const c of [...list.children]) if (!c.dataset.id || !want.has(c.dataset.id)) { if (c.dataset.id) this.cardSig.delete(c.dataset.id); c.remove(); }
    let prev = null;
    for (const a of agents) {
      const st = this.statusOf(a.id, sky), html = this.cardHtml(a, st, P);
      let card = this.cardEl(a.id);
      if (!card || this.cardSig.get(a.id) !== html) {
        if (card && this.typingIn(card) && !this.forceIds.has(a.id)) {
          // человек печатает — меняем на месте только статус, карточку целиком — потом
          const s = card.querySelector(".cld-st"); if (s) s.innerHTML = this.badge(a, st);
        } else {
          const tmp = document.createElement("div"); tmp.innerHTML = html;
          const fresh = tmp.firstElementChild;
          const old = card && card.querySelector(".cld-keyin"), typed = old ? old.value : "";
          if (card) card.replaceWith(fresh); else list.appendChild(fresh);
          if (typed) { const ni = fresh.querySelector(".cld-keyin"); if (ni) ni.value = typed; }   // недопечатанный ключ — только в свойство поля
          card = fresh;
          this.cardSig.set(a.id, html);
          this.forceIds.delete(a.id);
        }
      }
      const next = prev ? prev.nextSibling : list.firstChild;
      if (card !== next) list.insertBefore(card, next);
      prev = card;
    }
    if (!agents.length && !list.querySelector(`.cld-empty[data-mode="${this.mode}"]`)) list.innerHTML = this.emptyHtml(this.mode);
    this.paintBusy();
    this.afterRender();
  },
  afterRender() {
    const smooth = !(typeof matchMedia === "function" && matchMedia("(prefers-reduced-motion: reduce)").matches);
    if (this.reveal) {
      const c = this.cardEl(this.reveal);
      if (c) {
        c.scrollIntoView({ block: "nearest", behavior: smooth ? "smooth" : "auto" });
        c.classList.add("cld-flash"); setTimeout(() => c.classList.remove("cld-flash"), 1600);
        const f = this.editing.has(this.reveal) ? c.querySelector("[data-ed]") : null;
        if (f) f.focus({ preventScroll: true });
      }
      this.reveal = "";
    }
    if (this.focusKey && !this.saving) {
      const inp = this.keyInput(this.focusKey);
      if (inp) { inp.focus({ preventScroll: true }); inp.closest(".cld-card").scrollIntoView({ block: "nearest", behavior: smooth ? "smooth" : "auto" }); }
      this.focusKey = "";
    }
  },
  // на время записи — кнопки и переключатели неактивны (повторный клик не затрёт свежий список)
  paintBusy() {
    if (!this.el) return;
    this.el.classList.toggle("cld-busy", this.saving);
    this.el.querySelectorAll("button[data-act], input[data-sw]").forEach(b => {
      if (this.saving) { if (!b.disabled) { b.disabled = true; b.dataset.busy = "1"; } }
      else if (b.dataset.busy) { b.disabled = false; delete b.dataset.busy; }
    });
  },
  setSaving(v) { this.saving = !!v; this.paintBusy(); },
  async refresh() {
    if (typeof Term !== "undefined" && Term.refreshSky) await Term.refreshSky();
    if (typeof Poll !== "undefined" && Poll.tick) Poll.tick();      // композер чата видит готовые нейросети
  },

  // ---- запись ------------------------------------------------------------------------------
  // fn(свежий агент, свежий статус) -> изменённый агент; null — агента нет
  async saveAgent(id, fn) {
    if (this.saving) { UI.toast("Подождите: предыдущее изменение ещё сохраняется", "warn", 2000); return false; }
    this.setSaving(true);
    try {
      const fresh = await api("/api/sky/status");
      const list = (fresh.settings && fresh.settings.agents) || [];
      const cur = list.find(a => a.id === id);
      if (!cur) throw new Error("нейросеть не найдена — возможно, её уже удалили");
      const next = fn(JSON.parse(JSON.stringify(cur)), fresh);
      await api("/api/settings", { sky: { agents: this.mergeAgent(list, next) } });
      return true;
    } catch (e) {
      UI.toast("Не сохранилось: " + esc(e.message || "ошибка"), "err", 5000);
      return false;
    } finally {
      this.setSaving(false);
      await this.refresh();
    }
  },
  async setEnabled(id, on) {
    const ok = await this.saveAgent(id, a => Object.assign(a, { enabled: !!on }));
    if (!ok) { this.force(id); return false; }
    const a = this.agentById(id);
    if (on && !this.skyOn()) UI.toast("Нейросеть подключена, но облако (Sky) выключено — включите его вверху вкладки «🔑 Подключения»", "warn", 5000);
    else UI.toast(`${esc(a ? a.name : id)}: ${on ? "подключена" : "отключена"}`, on ? "ok" : "", 2000);
    return true;
  },
  async setSky(on) {
    if (this.saving) { this.sigHead = ""; this.render(); return false; }
    this.setSaving(true);
    let ok = false;
    try {
      await api("/api/settings", { sky: { enabled: !!on } });      // без agents — частичное обновление
      ok = true;
      UI.toast(on ? "☁ Облако включено" : "☁ Облако выключено — в облако ничего не уходит", on ? "ok" : "", 2500);
    } catch (e) {
      UI.toast("Не удалось: " + esc(e.message || "ошибка"), "err");
    } finally {
      this.setSaving(false);
      this.sigHead = "";
      await this.refresh();
    }
    return ok;
  },
  async saveEdit(id) {
    const a = this.agentById(id); if (!a) return false;
    const t = this.transportOf(a, this.providers()), draft = { ...(this.drafts[id] || {}) };
    const check = this.buildPatch(a, draft, t);
    if (check.error) { UI.toast(esc(check.error), "warn"); return false; }
    const ok = await this.saveAgent(id, cur => {
      const r = this.buildPatch(cur, draft, t);
      if (r.error) throw new Error(r.error);
      return r.agent;
    });
    if (ok) {
      delete this.drafts[id]; this.editing.delete(id);
      UI.toast("Сохранено: " + esc((this.agentById(id) || a).name), "ok", 2000);
      this.force(id);
    }
    return ok;
  },
  async add(key) {
    const entry = this.CATALOG.find(e => e.key === key);
    if (!entry) return false;
    if (this.saving) { UI.toast("Подождите: предыдущее изменение ещё сохраняется", "warn", 2000); return false; }
    this.setSaving(true);
    let added = null;
    try {
      const fresh = await api("/api/sky/status");
      const list = (fresh.settings && fresh.settings.agents) || [];
      const have = this.presentIn(entry, list, fresh);
      if (have) { this.reveal = have.id; this.mode = entry.group; this.catalogOpen = false; UI.toast(`«${esc(have.name)}» уже есть — открываю её карточку`); return false; }
      added = this.newAgentFrom(entry, list.map(a => a.id), fresh);
      await api("/api/settings", { sky: { agents: this.mergeAgent(list, added) } });
      this.catalogOpen = false; this.mode = entry.group; this.reveal = added.id;
      if (entry.group === "api") this.focusKey = added.id;          // ключ — только к уже сохранённой нейросети
      UI.toast(`Добавлено: ${esc(added.name)}. ${entry.group === "api" ? "Осталось вставить ключ." : "Войдите в клиент в терминале машины хаба."}`, "ok", 4500);
      return true;
    } catch (e) {
      UI.toast("Не удалось добавить: " + esc(e.message || "ошибка"), "err", 5000);
      return false;
    } finally {
      this.setSaving(false);
      await this.refresh();
      this.render(true);
    }
  },
  remove(id) {
    const a = this.agentById(id); if (!a) return;
    const st = this.statusOf(id);
    UI.confirm("Удалить нейросеть", `«${esc(a.name)}» пропадёт из списка облака и со схемы.${st.key === "hub" ? " Ключ на хабе тоже будет стёрт." : ""}${st.desk_token ? " Токен её почтового ящика будет отозван." : ""} Вернуть её можно из каталога.`, async () => {
      if (this.saving) return;
      this.setSaving(true);
      try {
        if (st.key === "hub") await api("/api/sky/key", { agent_id: id, key: "" });     // пока агент есть — иначе 404
        // токен ящика удалённого агента иначе так и пускал бы к его ящику
        if (st.desk_token) await api("/api/sky/desk/token", { agent_id: id, action: "revoke" });
        const fresh = await api("/api/sky/status");
        const list = ((fresh.settings && fresh.settings.agents) || []).filter(x => x.id !== id);
        await api("/api/settings", { sky: { agents: list } });
        this.editing.delete(id); delete this.drafts[id];
        UI.toast(`Удалено: ${esc(a.name)}`, "ok", 2000);
      } catch (e) {
        UI.toast("Не удалось удалить: " + esc(e.message || "ошибка"), "err", 5000);
      } finally {
        this.setSaving(false);
        await this.refresh();
      }
    }, "Удалить");
  },
  async saveKey(id, input) {
    const inp = input || this.keyInput(id);
    if (!inp) return false;
    let key = String(inp.value || "").trim();
    if (!key) { UI.toast("Вставьте ключ в поле", "warn", 2000); return false; }
    if (key.length < 8 || /\s/.test(key)) { key = ""; UI.toast("Ключ выглядит неверно: без пробелов и не короче 8 символов", "warn"); return false; }
    if (this.saving) { key = ""; UI.toast("Подождите: предыдущее изменение ещё сохраняется", "warn", 2000); return false; }
    if (!this.agentById(id)) { key = ""; UI.toast("Сначала сохраните нейросеть — ключ привязывается к ней", "warn"); return false; }
    this.setSaving(true);
    let ok = false;
    try {
      await api("/api/sky/key", { agent_id: id, key });
      inp.value = "";
      ok = true;
      UI.toast("Ключ сохранён на хабе", "ok", 2500);
    } catch (e) {
      UI.toast("Ключ не сохранён: " + esc(e.message || "ошибка"), "err", 5000);
    } finally {
      key = "";
      this.setSaving(false);
    }
    this.forceIds.add(id);
    await this.refresh();
    return ok;
  },
  deleteKey(id) {
    const a = this.agentById(id); if (!a) return;
    const env = (this.providers()[a.provider] || {}).env;
    UI.confirm("Удалить ключ", `Ключ «${esc(a.name)}» будет стёрт на хабе.${env ? ` Если задана переменная окружения <span class="mono">${esc(env)}</span>, хаб возьмёт ключ из неё.` : " Без ключа нейросеть перестанет отвечать."}`, async () => {
      if (this.saving) return;
      this.setSaving(true);
      try { await api("/api/sky/key", { agent_id: id, key: "" }); UI.toast("Ключ удалён", "ok", 2000); }
      catch (e) { UI.toast("Не удалось: " + esc(e.message || "ошибка"), "err"); }
      finally { this.setSaving(false); this.forceIds.add(id); await this.refresh(); }
    }, "Удалить ключ");
  },
  async test(id) {
    if (this.testing.has(id)) return null;
    const a = this.agentById(id), name = a ? a.name : id;
    this.testing.add(id); this.force(id);
    let r = null;
    try {
      if (typeof Syn !== "undefined" && Syn && typeof Syn.ping === "function") r = await Syn.ping("sky:" + id);     // анимируется и схема
      else {
        const x = await api("/api/sky/test", { agent_id: id });
        r = { ok: !!x.ok, latency_ms: x.latency_ms, error: x.error || "" };
        if (typeof Term !== "undefined" && Term.pings) { Term.pings["sky:" + id] = { ...r, ts: Date.now() }; Term.emit("data"); }
      }
      r = r || { ok: false, error: "нет ответа" };
      UI.toast(r.ok ? `✓ ${esc(name)} на связи${r.latency_ms != null ? " · " + fmtMs(r.latency_ms) : ""}` : `✗ ${esc(name)}: ${esc(r.error || "нет ответа")}`, r.ok ? "ok" : "err", 5000);
    } catch (e) {
      UI.toast(`✗ ${esc(name)}: ${esc(e.message || "ошибка")}`, "err", 5000);
    } finally {
      this.testing.delete(id); this.force(id);
    }
    return r;
  },
  copy(text) {
    if (typeof navigator === "undefined" || !navigator.clipboard) { UI.toast("Буфер обмена недоступен — выделите текст вручную", "warn"); return; }
    navigator.clipboard.writeText(text).then(() => UI.toast("Скопировано", "ok", 1200), () => UI.toast("Не удалось скопировать", "err"));
  },
};
// terminal.js монтирует модули через window[имя]; верхний const свойством window не становится
if (typeof window !== "undefined") window.Cloud = Cloud;
