/* BlackFox AI Workstation — вкладка «Модели» по образцу LM Studio.
   Слева полоса разделов: Чат · Разработчик · Мои модели · Поиск · Загрузки · Движки; сверху — узел и загрузчик модели (Ctrl+L).
   Движки: LM Studio и Ollama (службы узла), llama.cpp, ik_llama.cpp, RustingStrata, QuestWend, ExLlamaV3 (загрузчик BlackFox).
   Все обработчики — делегированные по data-a: имена моделей и файлов приходят извне и в код не подставляются. */
"use strict";

const Calc = {
  QUANT: [["iq4_xs", 4.25], ["q2_k", 3.35], ["q3_k_s", 3.5], ["q3_k_m", 3.9], ["q3_k_l", 4.3], ["q4_k_s", 4.58], ["q4_k_m", 4.85], ["q4_0", 4.55], ["q4_1", 5.0], ["q5_k_s", 5.5], ["q5_k_m", 5.7], ["q5_0", 5.5], ["q6_k", 6.6], ["q8_0", 8.5], ["mxfp4", 4.25], ["bf16", 16], ["f16", 16], ["f32", 32], ["8bit", 8.5], ["6bit", 6.5], ["4bit", 4.5], ["3bit", 3.5], ["2bit", 2.5]],
  bpw(q) { q = (q || "").toLowerCase().replace(/-/g, "_"); for (const [k, v] of this.QUANT) if (q.includes(k)) return v; return 4.85; },
  parseParams(id) { let m = /(?<![\d.])(\d{1,3}(?:\.\d+)?)\s*[bB](?![a-zA-Z0-9])/.exec(id || ""); if (m) { const v = +m[1]; return v >= 0.1 && v <= 2000 ? v : null; } m = /(?<![\d.])(\d{3,4})\s*[mM](?![a-zA-Z0-9])/.exec(id || ""); return m ? +(m[1] / 1000).toFixed(2) : null; },
  parseQuant(s) { const m = /(iq\d_[a-z]+|q\d_k_[sml]|q\d_k|q\d_\d|mxfp4|bf16|f16|f32|\d+bit)/i.exec(s || ""); return m ? m[1].toUpperCase() : ""; },
  estimate(params_b, bpw, ctx, vram_gb, ram_gb, bandwidth, unified, size_bytes) {
    if (!params_b) return null;
    const weights = size_bytes ? size_bytes / 1024 ** 3 : params_b * bpw / 8;
    const kv = 0.012 * params_b * (ctx / 1000);
    const total = weights + kv + 0.6;
    const budget = unified ? ram_gb * 0.75 : vram_gb;
    const fit = total <= budget * 0.9 ? "ok" : total <= budget ? "tight" : total <= budget + ram_gb * 0.8 ? "offload" : "no";
    let tok = 0;
    if (fit === "ok" || fit === "tight") tok = bandwidth / Math.max(0.5, weights + kv * 0.3) * 0.7;
    else if (fit === "offload") { const f = Math.max(0.05, Math.min(0.95, budget * 0.9 / total)); const eff = 1 / (f / bandwidth + (1 - f) / 45); tok = eff / Math.max(0.5, weights) * 0.7; }
    const quality = params_b * (bpw < 3.6 ? 0.65 : bpw < 4.4 ? 0.8 : bpw < 5.4 ? 0.9 : bpw < 7 ? 0.96 : 1.0);
    return { weights_gb: +weights.toFixed(2), kv_gb: +kv.toFixed(2), total_gb: +total.toFixed(2), budget_gb: +budget.toFixed(1), fit, est_tok_s: +tok.toFixed(1), quality: +quality.toFixed(1) };
  },
  stars(q) { const n = q >= 60 ? 5 : q >= 25 ? 4 : q >= 12 ? 3 : q >= 6 ? 2 : 1; return "★".repeat(n) + "☆".repeat(5 - n); },
  hwOf(hw) {
    const gpus = hw.gpus || []; const ram = +((hw.ram || {}).total_gb || 0);
    const unified = gpus.some(g => g.unified) || (/darwin/i.test(hw.platform || "") && !gpus.some(g => /nvidia/i.test(g.name || "")));
    const gpu = gpus.length ? gpus.reduce((a, b) => (b.mem_total_mb || 0) > (a.mem_total_mb || 0) ? b : a) : null;
    const vram = unified ? +(ram * 0.75).toFixed(1) : gpu ? +(gpu.mem_total_mb / 1024).toFixed(1) : 0;
    return { gpu: gpu ? gpu.name : "", vram, ram, unified, bandwidth: hw.bandwidth_gbs || 300 };
  },
};

// Поля окна загрузки: [ключ профиля, подпись, вид, значения/границы, подсказка]. Показываются только те, что принимает движок.
const LOAD_FIELDS = [
  ["gpu_layers", "Слоёв на GPU", "num", [-1, 1024], "-1 — расчёт по бюджету памяти GPU"],
  ["threads", "Потоков CPU", "num", [1, 256]],
  ["flash_attn", "Flash Attention", "sel", ["", "auto", "on", "off"]],
  ["cache_type_k", "Тип KV-кэша K", "sel", "cache"],
  ["cache_type_v", "Тип KV-кэша V", "sel", "cache"],
  ["batch", "Batch size", "num", [0, 65536], "0 — по умолчанию движка"],
  ["ubatch", "Ubatch size", "num", [0, 65536], "0 — по умолчанию движка"],
  ["parallel", "Параллельных запросов", "num", [1, 64]],
  ["split_mode", "Разделение по GPU", "sel", ["", "none", "layer", "row", "tensor", "graph"]],
  ["tensor_split", "Доли GPU", "text", null, "например 70,30"],
  ["main_gpu", "Основной GPU", "num", [-1, 15], "-1 — по умолчанию"],
  ["seed", "Seed", "num", [-1, 4294967295], "-1 — случайный"],
  ["cache_ram_mib", "Кэш промптов в ОЗУ, МиБ", "num", [-1, 1048576], "-1 — по умолчанию"],
  ["vram_margin_mib", "Запас VRAM, МиБ", "num", [0, 65536]],
  ["idle_ttl_s", "Выгрузить после простоя, с", "num", [0, 86400], "0 — не выгружать"],
  ["experts", "Эксперты MoE вне GPU", "sel", ["", "auto", "ram", "ssd"]],
  ["moe_cache_mib", "Кэш экспертов на GPU, МиБ", "num", [0, 1048576]],
  ["mmproj", "Проектор изображений (mmproj)", "text", null, "путь к .gguf в каталоге моделей"],
  ["draft_model", "Черновая модель (speculative)", "text", null, "путь к .gguf в каталоге моделей"],
  ["draft_tokens", "Токенов черновика", "num", [0, 64], "0 — по умолчанию"],
  ["reasoning", "Рассуждения", "sel", ["", "auto", "on", "off"]],
  ["mtp", "MTP speculative decoding", "bool"],
  ["mlock", "Держать в ОЗУ (mlock)", "bool"],
  ["disk_offload", "Читать веса с диска (mmap)", "bool"],
  ["cpu_experts", "Эксперты MoE на CPU", "bool"],
];
const CACHE_OPTS = { llama: ["", "f16", "q8_0", "q4_0", "q4_1", "q5_0", "q5_1", "iq4_nl", "bf16", "f32"], rustingstrata: ["", "q8", "q4", "q2", "turbo4", "turbo3", "turbo2"] };
const LOAD_DEFAULTS = { engine: "llamacpp", exe: "", port: 1237, context: 4096, gpu_layers: -1, gpu_gib: 8, ram_gib: 16, disk_offload: true, cpu_experts: false, moe_cache_mib: 0, threads: 6, alias: "blackfox-local", flash_attn: "", cache_type_k: "", cache_type_v: "", batch: 0, ubatch: 0, parallel: 1, mlock: false, main_gpu: -1, split_mode: "", tensor_split: "", seed: -1, mmproj: "", draft_model: "", mtp: false, draft_tokens: 0, reasoning: "", cache_ram_mib: -1, vram_margin_mib: 0, experts: "", idle_ttl_s: 0 };
const CHAT_DEFAULTS = { system: "", temperature: 0.7, top_p: "", top_k: "", min_p: "", repeat_penalty: "", presence_penalty: "", frequency_penalty: "", seed: "", stop: "", max_tokens: 2048 };

const ENGINE_NAMES = { llamacpp: "llama.cpp", ik_llama: "ik_llama", rustingstrata: "RustingStrata", questwend: "QuestWend", exllamav3: "ExLlamaV3", lmstudio: "LM Studio", ollama: "Ollama" };

const Models = {
  engine: "", tag: "", node: null, ctx: 8192, view: "models", catalog: {}, extra: {}, downloads: {}, timer: null, bound: false,
  sel: null, q: "", sortKey: "name", sortDir: 1, source: "all", showMatrix: false,
  presetQ: "", presetEngine: "", presetOnlyFeatured: false, presetTab: {},
  hf: { q: "", fmt: "gguf", sort: "downloads", results: [], error: "", busy: false, repo: null, data: null, fileQ: "", seq: 0 },
  chat: { id: null, sending: false },

  // ---------- хранилище браузера (чаты и пресеты — удобство одного устройства) ----------
  store(key, value) {
    try {
      if (value === undefined) return JSON.parse(localStorage.getItem("bf_models_" + key) || "null");
      localStorage.setItem("bf_models_" + key, JSON.stringify(value));
    } catch (e) { return null; }
    return value;
  },

  // ---------- открытие и данные ----------
  open() {
    if (!this.node || !State.nodes[this.node]) this.node = this.defaultNode();
    this.engine = this.store("engine") || "";
    const saved = this.store("view");
    if (saved) this.view = saved;
    this.view = !State.isAdmin && ["dev", "search", "downloads", "engines", "presets"].includes(this.view) ? "models" : this.view;
    this.bind();
    this.render();
    this.load();
    // таймер идёт и без прав: роль и список узлов приходят с опросом состояния позже открытия вкладки
    if (!this.timer) this.timer = setInterval(() => this.poll(), 3000);
    this.poll();
  },
  // сначала машина самого хаба, затем узел в сети, и только потом первый по списку
  defaultNode() {
    const all = State.nodeList();
    const n = all.find(x => (x.telemetry_resolved || {}).type === "local") || all.find(x => x.is_local) || all.find(x => x.status === "online") || all[0];
    return n && n.key;
  },
  ensureExtra(key) {
    if (!this.extra[key]) this.extra[key] = { ollama: {}, files: {}, runtime: {}, profiles: {}, savedKeys: [], presetCatalog: null, chatPresets: {}, presetLoaded: false, presetLoading: false, presetError: "" };
    return this.extra[key];
  },
  loadStaticPresets() {
    if (!this._staticPresetsPromise) {
      this._staticPresetsPromise = fetch("/model_presets.json?v=20261208a", { cache: "no-cache" })
        .then(r => (r.ok ? r.json() : null))
        .catch(() => null);
    }
    return this._staticPresetsPromise;
  },
  async loadPresetsFor(key, force) {
    if (!key) return;
    const ex = this.ensureExtra(key);
    if (ex.presetLoading && !force) return;
    ex.presetLoading = true;
    ex.presetError = "";
    try {
      const apiPromise = State.isAdmin
        ? api("/api/models/runtime", { action: "profiles", node_key: key }).catch(() => null)
        : Promise.resolve(null);
      const [prof, bundle] = await Promise.all([apiPromise, this.loadStaticPresets()]);
      if (prof && prof.catalog) {
        ex.profiles = prof.profiles || {};
        ex.savedKeys = prof.saved_keys || [];
        ex.presetCatalog = prof.catalog;
        ex.chatPresets = prof.chat_presets || {};
      } else if (bundle && bundle.nodes) {
        const hw = String((State.nodes[key] || {}).hardware || "").toLowerCase();
        const matchKey = bundle.nodes[key] ? key
          : /apple|mlx|mac/.test(hw) ? "macbook"
          : /3070|8gb/.test(hw) ? "laptop_3070"
          : /1650|4gb/.test(hw) ? "pc_1650ti"
          : "pc_3060";
        const saved = (prof && prof.profiles) || {};
        ex.profiles = { ...(bundle.profiles && bundle.profiles[matchKey] || {}), ...saved };
        ex.savedKeys = (prof && prof.saved_keys) || Object.keys(saved);
        ex.presetCatalog = bundle.nodes[matchKey] || null;
        ex.chatPresets = bundle.chat_presets || {};
      } else {
        ex.presetError = "Не удалось получить каталог пресетов с хаба. Перезапустите хаб (restart_rust_hub.ps1) и обновите страницу.";
      }
    } catch (e) {
      ex.presetError = e.message || "Ошибка загрузки пресетов";
    } finally {
      ex.presetLoading = false;
      ex.presetLoaded = true;
      if (key === this.node) this.refreshView();
    }
  },
  async load(force) {
    const key = this.node;
    if (!key) return;
    // Пресеты грузим сразу и независимо, чтобы страница «Пресеты» не ждала таймаута оффлайн-узлов
    this.loadPresetsFor(key, force);
    try { this.catalog[key] = await api(`/api/models/catalog?node_key=${encodeURIComponent(key)}${force ? "&force=1" : ""}`); }
    catch (e) { this.catalog[key] = { error: e.message, api_models: [] }; }
    if (key === this.node) this.refreshView();
    if (!State.isAdmin) return;
    // движки, Ollama, процессы загрузчика и файлы каталога моделей; старый агент узла этих действий не знает
    const ask = async (action) => { try { const r = await api("/api/admin/exec", { node_key: key, action, args: {} }); return (r.result || {}).ok ? r.result.output : { _error: (r.result || {}).error || "узел не ответил" }; } catch (e) { return { _error: e.message }; } };
    const runtime = async () => { try { return await api("/api/models/runtime", { action: "status", node_key: key }); } catch (e) { return { _error: e.message }; } };
    const [ollama, files, rt] = await Promise.all([ask("ollama_status"), ask("list_models_dir"), runtime()]);
    Object.assign(this.ensureExtra(key), { ollama, files, runtime: rt });
    if (key === this.node) this.refreshView();
  },
  async poll() {
    if (typeof UI !== "undefined" && UI.tab !== "models") { clearInterval(this.timer); this.timer = null; return; }
    if ((State.isAdmin !== this.renderedAdmin || !State.nodes[this.node]) && Object.keys(State.nodes).length) return this.open();
    if (!State.isAdmin) return;
    if (this.polling) return;                 // с выключенными узлами ответ идёт дольше интервала опроса
    this.polling = true;
    try { this.downloads = (await api("/api/models/downloads")).downloads || {}; } catch (e) { return; }
    finally { this.polling = false; }
    const active = this.allDownloads().filter(j => j.status === "running" || j.status === "queued").length;
    // движок доустановился — перечитать список движков, чтобы он стал доступен без перезагрузки страницы
    const installed = this.allDownloads().filter(j => j.status === "done" && j.source.startsWith("engine:")).map(j => j.id).join();
    if (this.installed !== undefined && installed !== this.installed) this.load(true);
    this.installed = installed;
    const badge = $("msDlBadge");
    if (badge) { badge.hidden = !active; badge.textContent = active; }
    if (this.view === "downloads") this.renderDownloads();
    const x = this.extra[this.node];
    if (x && (x.runtime.runs || []).some(r => r.state === "loading")) {
      try {
        const wasLoading = new Set((x.runtime.runs || []).filter(r => r.state === "loading").map(r => r.port));
        x.runtime = await api("/api/models/runtime", { action: "status", node_key: this.node });
        const becameReady = (x.runtime.runs || []).some(r => wasLoading.has(r.port) && r.state === "ready");
        if (becameReady) this.load(true);
        else this.refreshView();
      } catch (e) { /* следующий опрос */ }
    }
  },
  cat() { return this.catalog[this.node] || {}; },
  x() { return this.extra[this.node] || { ollama: {}, files: {}, runtime: {}, profiles: {}, savedKeys: [], presetCatalog: null, chatPresets: {}, presetLoaded: false, presetLoading: false, presetError: "" }; },
  hw() { const c = this.cat(); const h = Calc.hwOf(c.hardware || {}); h.bandwidth = c.bandwidth_gbs || h.bandwidth; return h; },
  nodeCfg() { return State.nodes[this.node] || {}; },
  allDownloads() {
    const all = [];
    Object.entries(this.downloads).forEach(([k, list]) => (list || []).forEach(j => all.push({ ...j, node: k })));
    return all.sort((a, b) => (b.started || 0) - (a.started || 0));
  },

  /* Единый список моделей узла: LM Studio (lms ls и /v1/models), Ollama, прочие файлы каталога моделей. */
  models() {
    const c = this.cat(), x = this.x(), active = this.nodeCfg().model, out = [], byId = new Map(), usedPaths = new Set();
    // числа приходят от узла: приводим к числу, иначе строка вместо числа попала бы в разметку без экранирования
    const add = (m) => { ["params", "size", "ctx"].forEach(k => { m[k] = Number(m[k]) || null; }); m.uid = m.source + "|" + m.id; if (!byId.has(m.uid)) { byId.set(m.uid, m); out.push(m); } };
    const lms = c.lms || {};
    const lmsLoaded = new Set((lms.loaded || []).map(m => m.modelKey || m.identifier));
    const apiById = new Map((c.api_models || []).map(m => [m.id, m]));
    (lms.models || []).forEach(lm => {
      const a = apiById.get(lm.modelKey) || {};
      if (lm.path) usedPaths.add(lm.path);
      add({ id: lm.modelKey, source: "lmstudio", name: this.niceName(lm.displayName || lm.modelKey, lm.path), publisher: lm.publisher || (lm.modelKey.includes("/") ? lm.modelKey.split("/")[0] : ""),
        arch: lm.architecture || a.arch || "", params: a.params_b || Calc.parseParams(lm.paramsString || "") || Calc.parseParams(lm.modelKey),
        quant: (lm.quantization && lm.quantization.name) || (typeof lm.quantization === "string" ? lm.quantization : "") || a.quant || Calc.parseQuant(lm.path || lm.modelKey),
        size: lm.sizeBytes || a.size_bytes || null, ctx: lm.maxContextLength || a.ctx || null, vision: !!lm.vision, tools: !!lm.trainedForToolUse,
        type: lm.type || a.type || "llm", path: lm.path || "", format: lm.format || (/mlx/i.test(lm.path || "") ? "mlx" : "gguf"), loaded: lmsLoaded.has(lm.modelKey) || a.loaded === true });
    });
    const aliases = new Set(((x.runtime || {}).runs || []).filter(r => r.state === "ready" && r.plan && r.plan.profile).map(r => r.model));
    // если адрес узла — это сам загрузчик, его /v1/models уже показан строкой файла (QuestWend называет модель по-своему)
    const endpoint = String(this.nodeCfg().endpoint || "");
    const ownServer = ((x.runtime || {}).runs || []).some(r => r.state === "ready" && endpoint.includes(":" + r.port + "/"));
    (ownServer ? [] : c.api_models || []).forEach(a => {
      if (byId.has("lmstudio|" + a.id) || aliases.has(a.id)) return;
      add({ id: a.id, source: "api", name: a.id, publisher: a.id.includes("/") ? a.id.split("/")[0] : "", arch: a.arch || "", params: a.params_b || Calc.parseParams(a.id),
        quant: a.quant || Calc.parseQuant(a.id), size: a.size_bytes || null, ctx: a.ctx || null, type: a.type || "llm", path: "", format: "", loaded: a.loaded === true });
    });
    const ol = x.ollama || {}, olLoaded = new Set((ol.loaded || []).map(m => m.name || m.model));
    (ol.models || []).forEach(m => {
      const d = m.details || {};
      add({ id: m.name || m.model, source: "ollama", name: m.name || m.model, publisher: "ollama", arch: d.family || "", params: Calc.parseParams(d.parameter_size || "") || Calc.parseParams(m.name),
        quant: d.quantization_level || "", size: m.size || null, ctx: null, type: "llm", path: "", format: d.format || "gguf", loaded: olLoaded.has(m.name || m.model) });
    });
    const files = ((x.files || {}).files || []);
    this.matchVirtual(out, files, usedPaths);
    const exl = new Map();
    files.forEach(f => {
      const p = f.path, dir = p.includes("/") ? p.slice(0, p.lastIndexOf("/")) : "";
      if (/\.safetensors$/i.test(p) && dir) { exl.set(dir, (exl.get(dir) || 0) + f.size_gb); return; }
      if (!/\.gguf$/i.test(p) || usedPaths.has(p) || /(^|\/)mmproj/i.test(p) || /-(?!00001)\d{5}-of-\d{5}\.gguf$/i.test(p)) return;
      const base = p.split("/").pop().replace(/\.gguf$/i, "");
      add({ id: p, source: "disk", name: base, publisher: p.split("/").length > 1 ? p.split("/")[0] : "", arch: "", params: Calc.parseParams(base), quant: Calc.parseQuant(base),
        size: f.size_gb * 1024 ** 3, ctx: null, type: "llm", path: p, format: "gguf", loaded: false });
    });
    exl.forEach((gb, dir) => {
      if ([...usedPaths].some(u => u === dir || u.startsWith(dir + "/"))) return;
      add({ id: dir, source: "disk", name: dir.split("/").pop(), publisher: dir.includes("/") ? dir.split("/")[0] : "", arch: "", params: Calc.parseParams(dir), quant: Calc.parseQuant(dir),
        size: gb * 1024 ** 3, ctx: null, type: "llm", path: dir, format: "exl3", loaded: false });
    });
    const runs = ((x.runtime || {}).runs || []).filter(r => r.state === "ready" || r.state === "loading");
    const archOf = new Map(files.filter(f => f.arch).map(f => [f.path, String(f.arch)]));
    out.forEach(m => {
      m.fileArch = archOf.get(m.path) || "";
      if (!m.arch) m.arch = m.fileArch;
      m.run = runs.find(r => { const mp = String(((r.plan || {}).profile || {}).model_path || "").replace(/\\/g, "/"); return m.path && (mp === m.path || mp.endsWith("/" + m.path)); }) || null;
      if (m.run) m.loaded = m.run.state === "ready";
      m.active = m.id === active || !!(m.run && m.run.model === active);
    });
    return out;
  },
  niceName(name, path) {
    const parts = String(path || "").split("/");
    return /^i?q\d[ _\dkml s]*$/i.test(name) && parts.length > 1 ? `${parts[parts.length - 2].replace(/-gguf$/i, "")} (${name})` : name;
  },
  /* У моделей из хаба LM Studio (google/…, qwen/…) вместо пути к файлу — имя. Их каталог узнаём по суммарному
     размеру .gguf (веса вместе с mmproj): тогда файлы не двоятся в списке, а модель можно загрузить и другим движком. */
  matchVirtual(models, files, usedPaths) {
    const dirs = new Map();
    files.forEach(f => {
      if (!/\.gguf$/i.test(f.path) || usedPaths.has(f.path) || !f.path.includes("/")) return;
      const dir = f.path.slice(0, f.path.lastIndexOf("/"));
      if (!dirs.has(dir)) dirs.set(dir, []);
      dirs.get(dir).push(f);
    });
    models.filter(m => m.source === "lmstudio" && m.path && !/\.gguf$/i.test(m.path) && m.size).forEach(m => {
      for (const [dir, list] of dirs) {
        const gb = list.reduce((s, f) => s + f.size_gb, 0);
        if (Math.abs(gb - m.size / 1024 ** 3) > 0.02 * list.length) continue;
        const main = list.find(f => !/(^|\/)mmproj/i.test(f.path));
        list.forEach(f => usedPaths.add(f.path));
        m.path = main ? main.path : "";
        dirs.delete(dir);
        return;
      }
      m.path = "";           // файл не нашли: другим движком не загрузить и удалить по этому имени нечего
    });
  },
  est(m) { const h = this.hw(); return Calc.estimate(m.params, Calc.bpw(m.quant), this.ctx, h.vram, h.ram, h.bandwidth, h.unified, m.size); },
  badge(e) { if (!e) return ""; const f = Recommend.fitLabel[e.fit]; return `<span class="badge ${f[1]}">${f[0]}</span>`; },
  short(n) { n = +n || 0; return n >= 1e6 ? (n / 1e6).toFixed(1) + "M" : n >= 1e3 ? (n / 1e3).toFixed(1) + "k" : String(n); },
  sourceLabel(s) { return { lmstudio: "LM Studio", ollama: "Ollama", disk: "Файл", api: "API узла" }[s] || s; },
  btn(a, label, data, cls, title) {
    const extra = Object.entries(data || {}).map(([k, v]) => ` data-${k}="${esc(v)}"`).join("");
    return `<button type="button" class="btn sm ${cls || ""}" data-a="${a}"${extra}${title ? ` title="${esc(title)}"` : ""}>${label}</button>`;
  },
  empty(icon, text) { return `<div class="ms-empty"><div class="ms-empty-i">${icon}</div><div>${text}</div></div>`; },

  // ---------- каркас ----------
  bind() {
    if (this.bound) return;
    this.bound = true;
    const root = $("modelsWrap");
    root.addEventListener("click", (e) => { const el = e.target.closest("[data-a]"); if (el && root.contains(el) && !el.matches("select,input,textarea")) this.act(el.dataset.a, el.dataset, el); });
    root.addEventListener("change", (e) => { const el = e.target.closest("[data-c]"); if (el) this.change(el.dataset.c, el); });
    root.addEventListener("input", (e) => { const el = e.target.closest("[data-i]"); if (el) this.input(el.dataset.i, el); });
    root.addEventListener("keydown", (e) => {
      if (e.key !== "Enter" || e.shiftKey || e.isComposing) return;
      if (e.target.id === "msChatIn") { e.preventDefault(); this.send(); }
      if (e.target.id === "msHfQ") { e.preventDefault(); this.hfSearch(); }
      if (e.target.id === "msUrl") { e.preventDefault(); this.download(e.target.value); }
    });
    document.addEventListener("keydown", (e) => {
      if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === "l" && UI.tab === "models") { e.preventDefault(); this.picker(); }
    });
  },
  render() {
    const admin = State.isAdmin;
    this.renderedAdmin = admin;
    const rail = [["chat", "💬", "Чат"], admin && ["dev", "&lt;/&gt;", "Разработчик"], ["models", "🗂", "Мои модели"], admin && ["presets", "⚡", "Пресеты"], admin && ["search", "🔎", "Поиск"], admin && ["downloads", "⬇", "Загрузки"], admin && ["engines", "⚙", "Движки"]].filter(Boolean);
    $("modelsWrap").innerHTML = `
      <nav class="ms-rail" aria-label="Разделы вкладки «Модели»">${rail.map(([v, i, t]) => `<button type="button" class="ms-rail-b ${this.view === v ? "on" : ""}" data-a="view" data-view="${v}" title="${t}"><span>${i}</span><small>${t}</small>${v === "downloads" ? '<b class="ms-rail-badge" id="msDlBadge" hidden></b>' : ""}</button>`).join("")}</nav>
      <div class="ms-col">
        <header class="ms-top">
          <select class="sm" data-c="node" aria-label="Узел">${State.nodeList().map(n => `<option value="${esc(n.key)}" ${n.key === this.node ? "selected" : ""}>${esc((n.avatar || "") + " " + n.name)}</option>`).join("")}</select>
          <button type="button" class="ms-loader" data-a="picker" id="msLoader"></button>
          <button type="button" class="btn ms-eject" data-a="unload" id="msEject" hidden></button>
          ${State.isAdmin ? '<select class="sm ms-engine-pick" data-c="engine" id="msEnginePick" aria-label="Движок" title="Каким движком загружать модели"></select>' : ""}
          <button type="button" class="btn sm primary" data-a="installAll" id="msInstall" hidden></button>
          <span class="ms-hw" id="msHw"></span>
          ${this.btn("refresh", "↻", {}, "", "Обновить данные узла")}
        </header>
        <div class="ms-page" id="msPage"></div>
      </div>`;
    this.renderTop();
    this.renderPage();
  },
  renderTop() {
    const loader = $("msLoader"); if (!loader) return;
    const loaded = this.models().filter(m => m.loaded), active = this.nodeCfg().model;
    loader.innerHTML = loaded.length
      ? `<span class="ms-dot"></span><span class="mono ms-ell">${esc(loaded[0].name)}</span>${loaded.length > 1 ? `<span class="badge">+${loaded.length - 1}</span>` : ""}<kbd>Ctrl+L</kbd>`
      : `<span class="ms-ell">${active ? "Активная: " + esc(active) + " · выбрать для загрузки" : "Выберите модель для загрузки"}</span><kbd>Ctrl+L</kbd>`;
    const eject = $("msEject"), mem = State.isAdmin ? this.loadedList() : [];
    eject.hidden = !mem.length;
    eject.disabled = !!this.unloading;
    eject.textContent = this.unloading ? "Выгружаю…" : "⏏ Выгрузить" + (mem.length > 1 ? " · " + mem.length : "");
    eject.title = mem.map(x => x.name + " (" + x.engine + ")").join("\n");
    const pick = $("msEnginePick");
    if (pick && document.activeElement !== pick) pick.innerHTML = this.engineOptions();
    const inst = $("msInstall"), missing = State.isSuperAdmin ? this.missingEngines() : [];
    if (inst) { inst.hidden = !missing.length; inst.textContent = "⬇ Установить движки: " + missing.length; inst.title = missing.map(e => e.title).join(", "); }
    const h = this.hw(), c = this.cat(), el = $("msHw");
    el.innerHTML = !c.hardware ? "" : `<span class="badge" title="${esc(h.gpu)}">${h.unified ? "UMA" : "VRAM"} ${h.vram} ГБ</span><span class="badge">ОЗУ ${h.ram} ГБ</span>${c.disks && c.disks[0] ? `<span class="badge">диск ${Number(c.disks[0].free_gb) || 0} ГБ</span>` : ""}${c.hardware.online === false ? '<span class="badge warn">нет телеметрии</span>' : ""}`;
  },
  refreshView() {
    this.renderTop();
    // не перерисовывать то, где человек сейчас печатает
    const f = document.activeElement;
    if (f && $("msPage") && $("msPage").contains(f) && f.matches("input,textarea")) {
      if (this.view === "models") this.renderTable();
      if (this.view === "presets") this.renderPresetList();
      return;
    }
    if (this.view !== "search") this.renderPage();
  },
  renderPage() {
    const page = $("msPage"); if (!page) return;
    page.dataset.view = this.view;
    const views = {
      chat: () => this.renderChat(page),
      dev: () => this.renderDev(page),
      models: () => this.renderModels(page),
      presets: () => this.renderPresets(page),
      search: () => this.renderSearch(page),
      downloads: () => { page.innerHTML = '<div class="ms-scroll" id="msDl"></div>'; this.renderDownloads(); },
      engines: () => this.renderEngines(page),
    };
    (views[this.view] || views.models)();
  },
  setView(v) { this.view = v; this.store("view", v); document.querySelectorAll(".ms-rail-b").forEach(b => b.classList.toggle("on", b.dataset.view === v)); this.renderPage(); },

  // ---------- какой движок что запускает ----------
  /* Движки, способные понять модель: формат файла плюс архитектура. fit: yes — есть в списке движка,
     maybe — архитектуру узнать не удалось, no — в списке движка её нет. */
  support(info) {
    const all = (this.x().runtime || {}).engines || [], norm = (s) => String(s || "").toLowerCase().replace(/[^a-z0-9]/g, "");
    const mk = (id, fit, why, found) => ({ id, fit, why: why || "", found: found !== false, title: ENGINE_NAMES[id] || id });
    const lms = !!(this.cat().lms || {}).path;
    if (info.source === "ollama") return [mk("ollama", "yes")];
    if (info.source === "api") return [];
    const format = info.format || "gguf", arch = norm(info.arch), out = [];
    all.forEach(e => {
      if (!e.formats.includes(format)) return out.push(mk(e.id, "no", "не читает " + format.toUpperCase(), e.found));
      if (info.hasFile === false) return out.push(mk(e.id, "no", "файл модели не найден", e.found));
      const list = (e.archs || []).map(norm);
      if (format !== "gguf" || e.id === "llamacpp") return out.push(mk(e.id, "yes", "", e.found));
      if (!list.length || !arch) return out.push(mk(e.id, "maybe", "архитектура неизвестна", e.found));
      out.push(list.includes(arch) ? mk(e.id, "yes", "", e.found) : mk(e.id, "no", "не знает архитектуру " + info.arch, e.found));
    });
    if (info.source === "lmstudio" || (info.source === "hf" && format !== "exl3")) out.push(mk("lmstudio", "yes", "", lms));
    return out;
  },
  supportOf(m) { return this.support({ source: m.source, format: m.format || "gguf", arch: m.fileArch || m.arch, hasFile: !!m.path }); },
  engineChips(list, uid, running) {
    const usable = list.filter(e => e.fit !== "no");
    if (!usable.length) return '<span class="muted small">—</span>';
    return usable.map(e => {
      const cls = ["ms-eng", e.fit === "maybe" ? "maybe" : "", e.found ? "" : "off", e.id === this.engine ? "pref" : "", e.id === running ? "on" : ""].filter(Boolean).join(" ");
      const tip = e.title + (e.id === running ? ": модель сейчас работает на нём" : !e.found ? ": не установлен на узле" : e.fit === "maybe" ? ": возможно, " + e.why : uid ? ": загрузить этим движком" : ": подходит");
      return uid && e.found && State.isAdmin
        ? `<button type="button" class="${cls}" data-a="loadWith" data-uid="${esc(uid)}" data-engine="${esc(e.id)}" title="${esc(tip)}">${esc(e.title)}</button>`
        : `<span class="${cls}" title="${esc(tip)}">${esc(e.title)}</span>`;
    }).join("");
  },
  runningEngine(m) { const x = this.loadedList().find(i => (m.run && i.port === m.run.port) || i.key === m.uid); return x ? (x.port ? x.engine : x.engine === "Ollama" ? "ollama" : "lmstudio") : ""; },
  fitsPreferred(list) { return !this.engine || list.some(e => e.id === this.engine && e.fit !== "no"); },
  engineOptions() {
    const list = ((this.x().runtime || {}).engines || []).filter(e => e.found).map(e => e.id);
    if ((this.cat().lms || {}).path) list.push("lmstudio");
    return `<option value="">Движок: любой</option>` + list.map(id => `<option value="${esc(id)}" ${id === this.engine ? "selected" : ""}>Движок: ${esc(ENGINE_NAMES[id] || id)}</option>`).join("");
  },
  setEngine(id) {
    this.engine = id; this.store("engine", id);
    if (id === "exllamav3") this.hf.fmt = "exl3"; else if (id && this.hf.fmt === "exl3") this.hf.fmt = "gguf";
    this.renderTop(); this.renderPage();
  },

  // ---------- Мои модели ----------
  renderModels(page) {
    const total = this.models().reduce((s, m) => s + (m.size || 0), 0);
    page.innerHTML = `
      <div class="ms-bar">
        <input type="search" id="msFilter" class="ms-input grow" placeholder="Фильтр моделей…" value="${esc(this.q)}" data-i="filter" aria-label="Фильтр моделей">
        <select class="sm" data-c="tag" aria-label="Возможности">${this.tagOptions()}</select>
        <select class="sm" data-c="source" aria-label="Источник">${[["all", "Все источники"], ["loaded", "Только в памяти"], ["lmstudio", "LM Studio"], ["ollama", "Ollama"], ["disk", "Файлы"], ["api", "API узла"]].map(([v, t]) => `<option value="${v}" ${this.source === v ? "selected" : ""}>${t}</option>`).join("")}</select>
        <label class="ms-ctx" title="Контекст для оценки памяти">контекст <input type="range" min="2048" max="131072" step="2048" value="${this.ctx}" data-i="ctx"> <b class="mono" id="msCtx">${this.ctx}</b></label>
        ${this.btn("matrix", this.showMatrix ? "← К списку" : "🗺 Размещение по узлам", {})}
        <span class="muted small">на диске ${fmtGB(total)}</span>
      </div>
      <div class="ms-split"><div class="ms-scroll" id="msTable"></div><aside class="ms-side" id="msDetail" hidden></aside></div>`;
    if (this.showMatrix) this.renderMatrix(); else this.renderTable();
  },
  renderTable() {
    const box = $("msTable"); if (!box || this.showMatrix) return;
    const c = this.cat();
    if (!c.api_models && !c.error) { box.innerHTML = '<div class="active-banner"><div class="spinner"></div>Загрузка списка моделей узла…</div>'; return; }
    const q = this.q.trim().toLowerCase();
    const rows = this.models().filter(m => (!q || (m.id + " " + m.name + " " + m.arch + " " + m.publisher).toLowerCase().includes(q)) && (this.source === "all" || (this.source === "loaded" ? m.loaded : m.source === this.source)) && (!this.tag || this.tagsOf(m).some(t => t[0] === this.tag)));
    const key = this.sortKey, dir = this.sortDir;
    rows.sort((a, b) => dir * (["params", "size", "ctx"].includes(key) ? (a[key] || 0) - (b[key] || 0) : String(a[key] || "").localeCompare(String(b[key] || ""))));
    const th = (k, t) => `<th><button type="button" class="ms-th" data-a="sort" data-k="${k}">${t}${this.sortKey === k ? (this.sortDir > 0 ? " ↑" : " ↓") : ""}</button></th>`;
    const warn = c.error || c.api_error ? `<div class="tel-hint ms-pad">Узел не ответил: ${esc(c.error || c.api_error)}</div>` : "";
    const note = this.engine ? `<div class="muted small ms-pad">Под движок ${esc(ENGINE_NAMES[this.engine] || this.engine)} подходит ${rows.filter(m => this.fitsPreferred(this.supportOf(m))).length} из ${rows.length}. Остальные приглушены: им нужен другой движок.</div>` : "";
    box.innerHTML = warn + note + (rows.length ? `<table class="tbl ms-table"><thead><tr>${th("arch", "Арх.")}${th("params", "Парам.")}${th("name", "Модель")}${th("quant", "Квант")}${th("size", "Размер")}${th("source", "Источник")}<th>Память</th>${State.isAdmin ? "<th>Движки</th>" : ""}<th></th></tr></thead><tbody>
      ${rows.map(m => `<tr class="${m.loaded ? "loaded" : ""} ${this.sel === m.uid ? "sel" : ""} ${this.fitsPreferred(this.supportOf(m)) || m.source === "api" ? "" : "ms-dim"}" data-a="select" data-uid="${esc(m.uid)}" tabindex="0">
        <td>${m.arch ? `<span class="ms-chip arch">${esc(m.arch)}</span>` : "—"}</td>
        <td>${m.params ? `<span class="ms-chip">${m.params}B</span>` : "—"}</td>
        <td><div class="ms-name">${m.loaded ? '<span class="ms-dot" title="в памяти"></span>' : ""}<span class="mono">${esc(m.name)}</span>${m.active ? ' <span class="badge ok">активная</span>' : ""}</div><div class="ms-tags">${m.publisher ? `<span class="small muted ms-pub">${esc(m.publisher)}</span>` : ""}${this.tagBadges(m)}</div></td>
        <td class="mono small">${esc(m.quant || "—")}</td>
        <td class="mono small">${m.size ? fmtGB(m.size) : "—"}</td>
        <td class="small">${this.sourceLabel(m.source)}${m.format === "exl3" ? " · EXL3" : ""}</td>
        <td>${this.badge(this.est(m))}</td>
        ${State.isAdmin ? `<td class="ms-engs">${this.engineChips(this.supportOf(m), m.type === "embeddings" || m.type === "embedding" ? "" : m.uid, this.runningEngine(m))}</td>` : ""}
        <td class="ms-acts">${this.rowActions(m)}</td></tr>`).join("")}
      </tbody></table>` : this.empty("🗂", this.models().length ? "Под фильтр ничего не подходит." : "На узле пока нет моделей. Скачайте первую в разделе «Поиск»."));
    this.renderDetail();
  },
  rowActions(m) {
    if (!State.isAdmin) return "";
    const swap = m.source !== "api" && m.path ? this.btn("load", "⇄", { uid: m.uid }, "", "Перезагрузить другим движком") : "";
    if (m.run) return this.btn("runStop", "⏏ Выгрузить", { port: m.run.port }, "ms-eject", "Остановить сервер модели и освободить память") + swap;
    if (m.loaded && m.source !== "api") return this.btn("eject", "⏏ Выгрузить", { uid: m.uid }, "ms-eject", "Выгрузить из памяти") + swap;
    return m.source === "api" ? "" : this.btn("load", "▶", { uid: m.uid }, "primary", "Загрузить с параметрами");
  },
  renderDetail() {
    const side = $("msDetail"); if (!side) return;
    const m = this.models().find(x => x.uid === this.sel);
    side.hidden = !m;
    if (!m) return;
    const e = this.est(m), admin = State.isAdmin;
    const row = (k, v) => v ? `<div class="ms-kv"><span>${k}</span><b>${v}</b></div>` : "";
    side.innerHTML = `
      <div class="ms-side-h"><b class="mono">${esc(m.name)}</b>${this.btn("select", "✕", { uid: "" }, "ghost", "Закрыть")}</div>
      ${row("Идентификатор", `<span class="mono">${esc(m.id)}</span>`)}${row("Издатель", esc(m.publisher))}${row("Архитектура", esc(m.arch))}${row("Параметры", m.params ? m.params + "B" : "")}
      ${row("Квантизация", esc(m.quant))}${row("Формат", esc(m.format))}${row("Размер", m.size ? fmtGB(m.size) : "")}${row("Макс. контекст", m.ctx ? m.ctx.toLocaleString("ru-RU") : "")}
      ${row("Путь", m.path ? `<span class="mono">${esc(m.path)}</span>` : "")}${row("Источник", this.sourceLabel(m.source))}
      ${e ? `<div class="ms-fit ${e.fit}">${this.badge(e)}<div class="small">~${e.total_gb} ГБ из ${e.budget_gb} ГБ при контексте ${this.ctx}${e.est_tok_s ? ` · ~${e.est_tok_s} ток/с` : ""}</div><div class="small muted">сила ${Calc.stars(e.quality)}. Это расчёт по формуле, не замер.</div></div>` : '<div class="muted small">Число параметров неизвестно, оценить память нельзя.</div>'}
      ${admin && m.source !== "api" ? `<div class="small muted">Чем запустить</div><div class="ms-engs">${this.engineChips(this.supportOf(m), m.uid, this.runningEngine(m))}</div>${this.supportOf(m).filter(e => e.fit === "no").map(e => `<div class="small muted">${esc(e.title)}: ${esc(e.why)}</div>`).join("")}` : ""}
      ${this.capabilities(m)}
      <div class="ms-side-acts">
        ${this.btn("describe", "📄 Описание модели", { uid: m.uid })}
        ${this.btn("chatWith", "💬 Открыть в чате", { uid: m.uid })}
        ${this.rowActions(m) ? this.rowActions(m).replace(/>▶</, ">▶ Загрузить<") : ""}
        ${admin && !m.active && m.run && m.run.state === "ready" ? this.btn("activateRun", "✔ Использовать на узле (" + (ENGINE_NAMES[m.run.engine] || m.run.engine) + ")", { port: m.run.port }) : ""}
        ${admin && !m.active && !m.run && (m.source === "lmstudio" || m.source === "api") ? this.btn("activate", "✔ Сделать активной", { uid: m.uid }) : ""}
        ${admin && m.source === "ollama" ? this.btn("useOllama", "✔ Использовать на узле", { uid: m.uid }, "", "Переключить узел на сервер Ollama и эту модель") : ""}
        ${admin && m.source === "lmstudio" ? this.btn("lmsEstimate", "📐 Точная оценка lms", { uid: m.uid }) : ""}
        ${admin && m.source === "ollama" ? this.btn("ollamaShow", "ℹ Шаблон и параметры", { uid: m.uid }) : ""}
        ${admin ? this.btn("findHf", "🔎 Найти на Hugging Face", { uid: m.uid }) : ""}
        ${admin && (m.source === "ollama" || (m.path && m.format !== "exl3")) ? this.btn("remove", "🗑 Удалить с диска", { uid: m.uid }, "danger") : ""}
      </div>`;
  },
  async renderMatrix() {
    const box = $("msTable"); if (!box) return;
    box.innerHTML = '<div class="active-banner"><div class="spinner"></div>Собираю списки моделей узлов…</div>';
    await Promise.all(Object.keys(State.nodes).map(k => this.catalog[k] ? null : api(`/api/models/catalog?node_key=${encodeURIComponent(k)}`).then(c => { this.catalog[k] = c; }).catch(() => {})));
    if (!$("msTable") || !this.showMatrix) return;
    const keys = Object.keys(State.nodes).filter(k => this.catalog[k]);
    const models = {}, hws = {};
    keys.forEach(k => {
      const c = this.catalog[k]; hws[k] = Calc.hwOf(c.hardware || {}); hws[k].bandwidth = c.bandwidth_gbs || hws[k].bandwidth;
      (c.api_models || []).forEach(m => { if (m.type === "embeddings") return; models[m.id] = models[m.id] || { id: m.id, params: m.params_b || Calc.parseParams(m.id), quant: m.quant || Calc.parseQuant(m.id), size: m.size_bytes || null, on: [] }; models[m.id].on.push(k); });
    });
    const order = { ok: 0, tight: 1, offload: 2, no: 3 };
    $("msTable").innerHTML = `<table class="tbl"><thead><tr><th>Модель</th>${keys.map(k => `<th>${esc(State.nodes[k].name)}<div class="muted small">${hws[k].vram} ГБ · ${hws[k].bandwidth} ГБ/с</div></th>`).join("")}<th>Лучший узел</th></tr></thead><tbody>
      ${Object.values(models).sort((a, b) => (b.params || 0) - (a.params || 0)).map(m => {
        let best = null;
        const cells = keys.map(k => { const h = hws[k]; const e = Calc.estimate(m.params, Calc.bpw(m.quant), this.ctx, h.vram, h.ram, h.bandwidth, h.unified, m.size); if (!e) return "<td>?</td>"; if (e.fit !== "no" && (!best || order[e.fit] < order[best.fit] || (e.fit === best.fit && e.est_tok_s > best.tok))) best = { k, fit: e.fit, tok: e.est_tok_s }; return `<td class="${m.on.includes(k) ? "has" : ""}">${this.badge(e)} <span class="mono small">${e.est_tok_s ? e.est_tok_s + " т/с" : ""}</span>${m.on.includes(k) ? " 💾" : ""}</td>`; });
        return `<tr><td class="mono small">${esc(m.id)}</td>${cells.join("")}<td class="small">${best ? esc(State.nodes[best.k].name) : "—"}</td></tr>`;
      }).join("") || '<tr><td colspan="99" class="muted">Моделей нет.</td></tr>'}</tbody></table>`;
  },

  // ---------- выбор модели (Ctrl+L) ----------
  picker() {
    const rows = () => this.models().filter(m => m.type !== "embeddings" && m.type !== "embedding");
    UI.info("Модель для загрузки · " + (this.nodeCfg().name || this.node), `<input type="text" id="msPickQ" class="ms-input" placeholder="Начните вводить имя…" autocomplete="off"><div class="ms-pick" id="msPickList"></div>`, true);
    const draw = () => {
      const q = $("msPickQ").value.trim().toLowerCase();
      $("msPickList").innerHTML = rows().filter(m => !q || (m.id + " " + m.name).toLowerCase().includes(q)).slice(0, 100)
        .map(m => `<button type="button" class="ms-pick-i" data-uid="${esc(m.uid)}">${m.loaded ? '<span class="ms-dot"></span>' : ""}<span class="mono ms-ell">${esc(m.name)}</span><span class="small muted">${this.sourceLabel(m.source)} · ${esc(m.quant || "")} · ${m.size ? fmtGB(m.size) : "—"}</span>${this.badge(this.est(m))}</button>`).join("") || '<div class="muted small ms-pad">Ничего не найдено.</div>';
    };
    const choose = (uid) => { const m = rows().find(x => x.uid === uid); if (!m) return; UI.closeModal(); if (m.loaded || m.source === "api" || !State.isAdmin) this.chatWith(uid); else this.loadDialog(uid); };
    $("msPickList").onclick = (e) => { const b = e.target.closest("[data-uid]"); if (b) choose(b.dataset.uid); };
    $("msPickQ").oninput = draw;
    $("msPickQ").onkeydown = (e) => { if (e.key === "Enter") { const first = $("msPickList").querySelector("[data-uid]"); if (first) choose(first.dataset.uid); } };
    draw();
    $("msPickQ").focus();
  },

  // ---------- окно загрузки ----------
  enginesFor(m) {
    const all = (this.x().runtime || {}).engines || [];
    if (m.source === "ollama") return [{ id: "ollama", title: "Ollama", found: true, params: [] }];
    const list = [], fits = new Map(this.supportOf(m).map(e => [e.id, e]));
    if (m.source === "lmstudio") list.push({ id: "lmstudio", title: "LM Studio", found: true, params: [] });
    if (m.path) all.filter(e => e.formats.includes(m.format || "gguf")).forEach(e => list.push(e));
    const rank = (e) => ((fits.get(e.id) || {}).fit === "no" ? 2 : 0) + (e.found ? 0 : 1);
    return list.map(e => ({ ...e, fit: (fits.get(e.id) || { fit: "yes" }).fit, why: (fits.get(e.id) || {}).why || "" })).sort((a, b) => rank(a) - rank(b));
  },
  loadDialog(uid, engineId, forcePreset) {
    const m = this.models().find(x => x.uid === uid); if (!m) return;
    this.loadDialogForModel(m, engineId, forcePreset);
  },
  loadDialogForModel(m, engineId, forcePreset) {
    const engines = this.enginesFor(m);
    if (!engines.length) { UI.info("Загрузка модели", this.x().runtime._error ? `Загрузчик узла недоступен: ${esc(this.x().runtime._error)}. Обновите агент узла.` : "Для этого формата нет подходящего движка. Посмотрите раздел «Движки»."); return; }
    const presetItem = this.presetItemFor ? this.presetItemFor(m) : null;
    const saved = (this.x().profiles || {})[m.id] || {};          // чем эту модель грузили в прошлый раз
    const usable = (id) => engines.find(e => e.id === id && e.found && e.fit !== "no");
    const first = engines.find(e => e.id === engineId) || usable(this.engine) || usable(saved.engine) || (presetItem && usable(presetItem.recommended)) || engines.find(e => e.found && e.fit !== "no") || engines[0];
    const now = this.loadedList().filter(i => (m.run && i.port === m.run.port) || i.key === m.uid);
    UI.modal("Загрузка: " + m.name, `<div class="ms-load">
      <div class="field"><div class="ms-lab"><label>Движок</label>${ParamHelp.button("engine")}</div><select id="msEngine">${engines.map(e => `<option value="${esc(e.id)}" ${e.id === first.id ? "selected" : ""}>${esc(e.title)}${!e.found ? " — не найден на узле" : e.fit === "no" ? " — " + esc(e.why) : e.fit === "maybe" ? " — не проверено" : ""}</option>`).join("")}</select></div>
      ${now.length ? `<div class="tel-hint">Сейчас модель загружена: ${esc(now.map(i => ENGINE_NAMES[i.engine] || i.engine).join(", "))}. Перед новой загрузкой она будет выгружена.</div>` : ""}
      <div id="msEngineWarn"></div>
      <div id="msLoadFields"></div><div id="msPlan"></div></div>`,
      () => this.doLoad(m), now.length ? "Переключить" : "Загрузить", true);
    let initialPreset = forcePreset || null;
    const fields = () => {
      const e = engines.find(x => x.id === $("msEngine").value);
      $("msEngineWarn").innerHTML = e.fit === "no" ? `<div class="tel-hint">${esc(e.title)} ${esc(e.why)}. Загрузка, скорее всего, завершится ошибкой.</div>` : "";
      this.loadFields(m, e, initialPreset);
      initialPreset = null;
    };
    $("msEngine").onchange = fields;
    fields();
  },
  async plan(m) {
    const box = $("msPlan"); box.innerHTML = '<div class="active-banner"><div class="spinner"></div>Расчёт на узле…</div>';
    try {
      const r = await api("/api/models/runtime", { action: "plan", node_key: this.node, profile: this.profileFor(m) });
      const parts = Object.entries(r.placement || {});
      box.innerHTML = `<div class="ms-placement">${parts.map(([k, v]) => `<span class="${esc(k)}" style="flex:${Math.max(+v || 0, 0.3)}">${{ gpu_gib: "GPU", ram_gib: "ОЗУ", disk_gib: "Диск" }[k] || esc(k)} · ${esc(v)} ГиБ</span>`).join("")}</div>
        ${(r.warnings || []).map(w => `<div class="muted small">${esc(w)}</div>`).join("")}<pre class="ms-code">${esc((r.command || []).join(" "))}</pre>`;
    } catch (e) { box.innerHTML = `<div class="tel-hint">${esc(e.message)}</div>`; }
  },
  async doLoad(m) {
    const engine = $("msEngine").value, v = this.loadValues();
    const profile = this.profileFor(m), remember = $("msRemember") && $("msRemember").checked;
    const old = this.loadedList().filter(i => (m.run && i.port === m.run.port) || i.key === m.uid);
    const own = engine !== "lmstudio" && engine !== "ollama";
    // запуск BlackFox на том же порту узел заменяет сам: адрес узла не меняется и хаб не откатывает его на прежний движок
    const toUnload = old.filter(i => !(own && i.port && i.port === Number(profile.port)));
    if (old.length) {
      try {                                                   // сначала убедиться, что новый запуск вообще возможен
        if (own) await api("/api/models/runtime", { action: "plan", node_key: this.node, profile });
      } catch (e) { UI.toast("Не переключаю: " + esc(e.message), "err", 8000); return true; }
      if (toUnload.length) {
        await this.unload(toUnload);
        if (this.loadedList().some(i => toUnload.some(o => o.name === i.name && o.port === i.port))) return true;
      }
    }
    if (engine === "lmstudio") {
      this.store("lms:" + m.id, v);
      this.exec("lms_load", { model: m.id, ctx: v.auto ? undefined : v.context || undefined, gpu: v.auto ? undefined : v.gpu || undefined, identifier: v.identifier || undefined, ttl: v.ttl || undefined, parallel: v.lparallel || undefined, auto: v.auto || undefined, mtp: v.mtp || undefined, draft_max: v.draft_max || undefined });
      return;
    }
    if (engine === "ollama") {
      this.exec("ollama_load", this.ollamaArgs(m, v));
      return;
    }
    const autoActivate = $("msAutoActivate") ? $("msAutoActivate").checked : false;
    if ($("msAutoActivate")) this.store("autoActivate", autoActivate);
    try {
      if (remember) await this.saveProfiles(m, profile);
      const r = await api("/api/models/runtime", { action: "start", node_key: this.node, profile, activate_when_ready: autoActivate });
      if (r && r.port_note) UI.toast(esc(r.port_note), "", 6000);
      if (r && r.activate_warning) UI.toast(esc(r.activate_warning), "warn", 7000);
      else UI.toast(autoActivate ? "Загрузка началась. После готовности узел переключится на " + esc(ENGINE_NAMES[engine] || engine) + "." : "Загрузка началась. Ход виден в разделе «Разработчик».", "ok", 5000);
      this.load();
    } catch (e) { UI.toast("Ошибка: " + esc(e.message), "err", 8000); return true; }       // окно не закрывать: поправить и повторить
  },

  // ---------- действия администратора ----------
  async exec(action, args) {
    UI.toast("Выполняется: " + esc(action) + "…", "", 2500);
    try {
      const res = (await api("/api/admin/exec", { node_key: this.node, action, args })).result || {};
      UI.toast(res.ok ? "✅ " + esc(typeof res.output === "string" && res.output ? res.output.slice(0, 160) : "Готово") : "❌ " + esc(res.error || "узел не ответил"), res.ok ? "ok" : "err", 6000);
      this.load(true);
      return res;
    } catch (e) { UI.toast("Ошибка: " + esc(e.message), "err", 6000); }
  },
  async activate(m) {
    if (m.run) {
      if (m.run.state === "ready") return this.activateRun(m.run.port);
      UI.toast("Модель ещё загружается в " + esc(ENGINE_NAMES[m.run.engine] || m.run.engine) + " — дождитесь готовности", "warn", 4000);
      return;
    }
    try { await Nodes.setModel(this.node, m.id); this.load(true); } catch (e) { UI.toast("Ошибка: " + esc(e.message), "err"); }
  },
  async useOllama(m) {
    const cfg = this.nodeCfg();
    let host;
    try { host = new URL(cfg.endpoint).hostname; } catch (e) { host = ""; }
    if (!["127.0.0.1", "localhost", "::1"].includes(host)) { UI.info("Ollama на удалённом узле", "Хаб переключает на Ollama только узел с локальным адресом. Для удалённого узла укажите адрес сервера в настройках узла."); return; }
    UI.confirm("Переключить узел на Ollama", `Узел «${esc(cfg.name)}» будет отправлять запросы на <span class="mono">127.0.0.1:11434</span>, модель <span class="mono">${esc(m.id)}</span>.`, async () => {
      await api("/api/node/update", { node_key: this.node, endpoint: "http://127.0.0.1:11434/v1/chat/completions", model: m.id });
      State.nodes[this.node] = { ...cfg, model: m.id, endpoint: "http://127.0.0.1:11434/v1/chat/completions" };
      this.load(true);
    }, "Переключить");
  },
  async activateRun(port) {
    try {
      const r = await api("/api/models/runtime", { action: "activate", node_key: this.node, port });
      this.nodeCfg().model = r.model;
      if (r.endpoint) this.nodeCfg().endpoint = r.endpoint;
      UI.toast("Узел переключён на эту модель", "ok");
      this.load(true);
    } catch (e) { UI.toast("Ошибка: " + esc(e.message), "err", 6000); }
  },
  // ---------- выгрузка ----------
  /* Всё, что сейчас занимает память узла: серверы загрузчика BlackFox, LM Studio и Ollama. */
  loadedList() {
    const x = this.x(), out = [];
    ((x.runtime || {}).runs || []).filter(r => r.state === "ready" || r.state === "loading").forEach(r =>
      out.push({ name: r.model, engine: r.engine || "llamacpp", port: r.port, loading: r.state === "loading" }));
    ((this.cat().lms || {}).loaded || []).forEach(m =>
      out.push({ name: m.identifier || m.modelKey, key: "lmstudio|" + m.modelKey, engine: "LM Studio", action: "lms_unload", args: { identifier: m.identifier || m.modelKey } }));
    (((x.ollama || {}).loaded) || []).forEach(m =>
      out.push({ name: m.name || m.model, key: "ollama|" + (m.name || m.model), engine: "Ollama", action: "ollama_unload", args: { model: m.name || m.model } }));
    return out;
  },
  unloadButton() {
    const list = this.loadedList();
    if (list.length < 2) return this.unload(list);
    UI.info("Что выгрузить", `<div class="ms-stack" id="msUnload">${list.map((x, i) => `<div class="row wrap"><b class="mono ms-ell grow">${esc(x.name)}</b><span class="ms-chip">${esc(x.engine)}</span><button type="button" class="btn sm ms-eject" data-i="${i}">⏏ Выгрузить</button></div>`).join("")}
      <button type="button" class="btn ms-eject" data-i="all">⏏ Выгрузить всё</button></div>`);
    $("msUnload").onclick = (e) => { const b = e.target.closest("[data-i]"); if (!b) return; UI.closeModal(); this.unload(b.dataset.i === "all" ? list : [list[+b.dataset.i]]); };
  },
  async unload(list) {
    if (this.unloading || !list.length) return;
    const node = this.node, x = this.x(), done = [], failed = [];
    this.unloading = true; this.renderTop();
    for (const item of list) {
      try {
        if (item.port) {
          await api("/api/models/runtime", { action: "stop", node_key: node, port: item.port });
          (x.runtime.runs || []).forEach(r => { if (r.port === item.port) r.state = "stopped"; });   // сразу, не дожидаясь обновления списка
        } else {
          const res = (await api("/api/admin/exec", { node_key: node, action: item.action, args: item.args })).result || {};
          if (!res.ok) throw new Error(res.error || "узел не ответил");
        }
        done.push(item.name);
      } catch (e) { failed.push(item.name + ": " + e.message); }
    }
    this.unloading = false;
    if (done.length) UI.toast("Выгружено: " + esc(done.join(", ")), "ok", 3500);
    if (failed.length) UI.toast("Не выгружено. " + esc(failed.join("; ")), "err", 8000);
    this.refreshView();
    this.load(true);
  },
  async showOutput(title, action, args) {
    UI.info(title, '<div class="active-banner"><div class="spinner"></div>Запрос к узлу…</div>', true);
    try {
      const res = (await api("/api/admin/exec", { node_key: this.node, action, args })).result || {};
      const out = res.output ?? res.error ?? "нет вывода";
      const text = typeof out === "string" ? out : JSON.stringify(out, null, 2);
      $("modalBody").innerHTML = this.translatable("msOut", `<pre class="ms-code">${esc(text)}</pre>`);
      this.keepOriginal("msOut", text);
    } catch (e) { $("modalBody").textContent = e.message; }
  },
  remove(m) {
    const ollama = m.source === "ollama";
    UI.confirm("Удалить модель", `Удалить с диска узла <span class="mono">${esc(ollama ? m.id : m.path)}</span>? Вернуть файл будет нельзя.`, () => this.exec(ollama ? "ollama_delete" : "delete_model", ollama ? { model: m.id } : { path: m.path }), "Удалить");
  },

  // ---------- Поиск (Hugging Face, Ollama, прямая ссылка) ----------
  renderSearch(page) {
    const h = this.hf;
    page.innerHTML = `<div class="ms-split">
      <div class="ms-results">
        <div class="ms-pad ms-stack">
          <div class="row"><input type="search" id="msHfQ" class="ms-input grow" placeholder="Поиск на Hugging Face или вставьте ссылку" value="${esc(h.q)}" aria-label="Поиск моделей">${this.btn("hfSearch", "🔎", {}, "primary", "Искать")}</div>
          <div class="row"><select class="sm" data-c="fmt" aria-label="Формат">${[["gguf", "GGUF"], ["mlx", "MLX"], ["exl3", "EXL3"]].map(([v, t]) => `<option value="${v}" ${h.fmt === v ? "selected" : ""}>${t}</option>`).join("")}</select>
            <select class="sm" data-c="hfSort" aria-label="Сортировка">${[["downloads", "по загрузкам"], ["likes", "по отметкам ❤"], ["created", "сначала новые"], ["name", "по имени"]].map(([v, t]) => `<option value="${v}" ${h.sort === v ? "selected" : ""}>${t}</option>`).join("")}</select></div>
          <div class="row wrap">${["qwen3", "gemma", "llama", "mistral", "deepseek", "gpt-oss", "coder", "uncensored", "abliterated"].map(t => this.btn("hfQuick", t, { q: t }, "ghost")).join("")}</div>
        </div>
        <div class="ms-list" id="msHfList"></div>
        <details class="ms-pad ms-adv"><summary>Скачать по имени или ссылке</summary>
          <div class="ms-stack"><div class="row"><input type="text" id="msOllama" class="ms-input grow" placeholder="Модель Ollama: qwen3:8b">${this.btn("pullOllama", "⬇", {}, "", "ollama pull")}</div>
          <div class="row"><input type="text" id="msUrl" class="ms-input grow" placeholder="https://… .gguf  ·  lms:имя@квант">${this.btn("pullUrl", "⬇", {}, "", "Скачать на узел")}</div></div></details>
      </div>
      <div class="ms-scroll" id="msRepo"></div></div>`;
    this.renderResults();
    this.renderRepo();
  },
  async hfSearch() {
    const h = this.hf, input = $("msHfQ");
    h.q = (input ? input.value : h.q).trim();
    const link = /huggingface\.co\/([\w.\-]+\/[\w.\-]+)/.exec(h.q);
    if (link) return this.openRepo(link[1]);
    if (!h.q) return;
    const seq = ++h.seq;
    h.busy = true; h.error = ""; this.renderResults();
    try { const r = await api(`/api/models/hf_search?q=${encodeURIComponent(h.q)}&format=${h.fmt}&limit=30`); if (seq !== h.seq) return; h.results = r.models || []; h.error = r.error || ""; }
    catch (e) { if (seq !== h.seq) return; h.results = []; h.error = e.message; }
    h.busy = false; this.renderResults();
  },
  renderResults() {
    const box = $("msHfList"); if (!box) return;
    const h = this.hf, hw = this.hw();
    if (h.busy) { box.innerHTML = '<div class="active-banner"><div class="spinner"></div>Поиск…</div>'; return; }
    if (!h.results.length) { box.innerHTML = `<div class="muted small ms-pad">${esc(h.error || (h.q ? "Ничего не найдено." : "Введите запрос или выберите тему."))}</div>`; return; }
    const by = { downloads: (a, b) => (b.downloads || 0) - (a.downloads || 0), likes: (a, b) => (b.likes || 0) - (a.likes || 0), created: (a, b) => String(b.created || "").localeCompare(String(a.created || "")), name: (a, b) => a.id.localeCompare(b.id) };
    box.innerHTML = [...h.results].sort(by[h.sort]).map(m => {
      const e = Calc.estimate(m.params_b, 4.85, this.ctx, hw.vram, hw.ram, hw.bandwidth, hw.unified);
      return `<button type="button" class="ms-item ${h.repo === m.id ? "on" : ""} ${this.fitsPreferred(this.hfSupport(m.arch)) ? "" : "ms-dim"}" data-a="repo" data-repo="${esc(m.id)}"><span class="mono ms-ell">${esc(m.id.split("/").pop())}</span>
        <span class="small muted ms-ell">${esc(m.author || m.id.split("/")[0])}</span>${State.isAdmin ? `<span class="ms-engs">${m.arch && m.arch !== "clip" ? `<span class="ms-chip arch">${esc(m.arch)}</span>` : ""}${this.engineChips(this.hfSupport(m.arch))}</span>` : ""}<span class="ms-tags">${this.tagBadges({ id: m.id, name: "", arch: m.arch, vision: m.pipeline === "image-text-to-text" })}</span><span class="ms-meta">${m.params_b ? `<span class="ms-chip">${m.params_b}B</span>` : ""}<span>⬇ ${this.short(m.downloads)}</span><span>❤ ${this.short(m.likes)}</span>${this.badge(e)}</span></button>`;
    }).join("");
  },
  // clip — это проектор изображений в том же репозитории, а не сама модель: её архитектура тогда неизвестна
  hfSupport(arch) { return this.support({ source: "hf", format: this.hf.fmt, arch: arch === "clip" ? "" : arch }); },
  engineVerdict(list) {
    const names = (f) => list.filter(f).map(e => e.title).join(", ");
    const yes = names(e => e.fit === "yes" && e.found), maybe = names(e => e.fit === "maybe" && e.found), no = names(e => e.fit === "no" && e.found);
    return `<div class="small"><b>Запустится:</b> ${esc(yes || "ни на одном установленном движке")}${maybe ? `<br><span class="muted">Не проверено: ${esc(maybe)}</span>` : ""}${no ? `<br><span class="muted">Не подойдёт: ${esc(no)}</span>` : ""}</div>`;
  },
  async openRepo(repo) {
    const h = this.hf;
    h.repo = repo; h.data = null; h.fileQ = "";
    this.renderResults(); this.renderRepo();
    try { const r = await api(`/api/models/hf_files?repo=${encodeURIComponent(repo)}`); if (h.repo !== repo) return; h.data = r; }
    catch (e) { if (h.repo !== repo) return; h.data = { error: e.message }; }
    this.renderRepo();
  },
  renderRepo() {
    const box = $("msRepo"); if (!box) return;
    const h = this.hf, d = h.data;
    if (!h.repo) { box.innerHTML = this.empty("🔎", "Найдите модель слева.<br>Здесь появятся варианты квантизации, оценка для узла и описание."); return; }
    if (!d) { box.innerHTML = '<div class="active-banner"><div class="spinner"></div>Читаю карточку модели…</div>'; return; }
    if (d.error) { box.innerHTML = `<div class="tel-hint ms-pad">${esc(d.error)}</div>`; return; }
    const card = d.card || {}, gm = d.gguf_meta || {};
    const chips = [d.params_b && d.params_b + "B", gm.architecture, gm.context_length && "контекст " + this.short(gm.context_length), card.pipeline_tag, card.license, card.base_model && "основа: " + [].concat(card.base_model)[0], card.quantized_by && "квант: " + card.quantized_by].filter(Boolean);
    const whole = h.fmt === "gguf" ? "" : this.btn("download", "⬇ Весь репозиторий", { source: "hf:" + h.repo }, "primary", "Все файлы репозитория в каталог моделей узла");
    box.innerHTML = `<div class="ms-repo">
      <div class="row wrap"><h3 class="mono">${esc(h.repo)}</h3><a class="btn sm ghost" href="https://huggingface.co/${esc(h.repo)}" target="_blank" rel="noopener">↗ Hugging Face</a><a class="btn sm ghost" href="https://translate.google.com/translate?sl=auto&tl=ru&u=${encodeURIComponent("https://huggingface.co/" + h.repo)}" target="_blank" rel="noopener" title="Откроется Google Переводчик: ему передаётся только адрес страницы">↗ с переводом (Google)</a><span class="grow"></span>${whole}${this.cat().lms && this.cat().lms.path ? this.btn("download", "⬇ Через lms (квант под железо)", { source: "lms:" + h.repo }) : ""}</div>
      <div class="row wrap">${chips.map(c => `<span class="ms-chip">${esc(c)}</span>`).join("")}</div>
      ${State.isAdmin ? this.engineVerdict(this.hfSupport(gm.architecture)) : ""}
      <div class="row"><b>Файлы для скачивания</b><span class="grow"></span><input type="search" class="ms-input" placeholder="Фильтр: q4, q8…" value="${esc(h.fileQ)}" data-i="fileQ" aria-label="Фильтр файлов"></div>
      <div id="msFiles"></div>
      <div class="ms-tags">${this.tagBadges({ id: h.repo, name: "", arch: gm.architecture, vision: card.pipeline_tag === "image-text-to-text" })}</div>
      ${d.readme ? `<details class="ms-adv" open><summary>Описание (README)</summary>${this.translatable("msRepoReadme", md(this.readmeText(d)))}</details>` : ""}</div>`;
    if (d.readme) this.keepOriginal("msRepoReadme", this.readmeText(d));
    this.renderFiles();
  },
  readmeText(d) { return String(d.readme || "").replace(/^---\r?\n[\s\S]*?\r?\n---\r?\n/, "").replace(/<br\s*\/?>/gi, "\n").trim(); },
  renderFiles() {
    const box = $("msFiles"); if (!box) return;
    const h = this.hf, d = h.data, hw = this.hw();
    const files = (d.files || []).filter(f => !/config\.json$/.test(f.file) && (!h.fileQ || f.file.toLowerCase().includes(h.fileQ.toLowerCase())));
    box.innerHTML = files.map(f => {
      const e = Calc.estimate(d.params_b, Calc.bpw(f.quant), this.ctx, hw.vram, hw.ram, hw.bandwidth, hw.unified, f.size_bytes);
      return `<div class="ms-file"><span class="ms-chip arch">${esc(f.quant || f.file.split(".").pop())}</span><span class="mono small ms-ell" title="${esc(f.file)}">${esc(f.file)}</span><span class="mono small">${f.size_bytes ? fmtGB(f.size_bytes) : "—"}</span>${this.badge(e) || "<span></span>"}${this.btn("download", "⬇ Скачать", { source: "url:" + f.url, subdir: h.repo }, "primary")}</div>`;
    }).join("") || '<div class="muted small">Файлов моделей не найдено.</div>';
  },
  download(source, subdir) {
    source = String(source || "").trim(); if (!source) return;
    if (/^https?:\/\//.test(source)) source = "url:" + source;
    const repo = this.view === "search" && this.hf.data && source.includes(this.hf.repo) ? this.hf.data : null;
    UI.confirm("Скачать модель", `Узел <b>${esc(this.nodeCfg().name)}</b> скачает:<br><span class="mono">${esc(source)}</span>${repo ? this.engineVerdict(this.hfSupport((repo.gguf_meta || {}).architecture)) : ""}`, async () => {
      const res = (await api("/api/models/download", { node_key: this.node, source, dest_subdir: subdir || "" })).result || {};
      if (res.ok === false || res.error) UI.toast("❌ " + esc(res.error || "ошибка"), "err", 6000);
      else UI.toast("Загрузка началась. Ход виден в разделе «Загрузки».", "ok");
      this.poll();
    }, "Скачать");
  },

  // ---------- Загрузки ----------
  renderDownloads() {
    const box = $("msDl"); if (!box) return;
    const all = this.allDownloads();
    box.innerHTML = all.length ? all.map(j => {
      const pct = j.progress != null ? Math.round(j.progress) : null;
      const st = { running: "warn", done: "ok", error: "err" }[j.status] || "";
      const label = { queued: "в очереди", running: "качается", done: "готово", error: "ошибка", cancelled: "отменена" }[j.status] || j.status;
      const live = j.status === "running" || j.status === "queued";
      return `<div class="ms-dl"><div class="row wrap"><span class="mono ms-ell grow">${esc(this.downloadTitle(j.source))}</span><span class="small muted">${esc((State.nodes[j.node] || {}).name || j.node)}</span><span class="badge ${st}">${esc(label)}</span>${live ? this.btn("cancel", "✕ Отменить", { node: j.node, id: j.id }, "danger") : ""}</div>
        <div class="bar ${st}"><i style="width:${pct != null ? pct : live ? 100 : 0}%;${pct == null ? "opacity:.35" : ""}"></i></div>
        <div class="small muted mono">${[pct != null && pct + "%", j.done_bytes && fmtGB(j.done_bytes) + (j.total_bytes ? " из " + fmtGB(j.total_bytes) : ""), j.speed_mbps && j.speed_mbps + " Мбит/с", (j.log || []).slice(-1)[0]].filter(Boolean).map(esc).join(" · ")}</div>
        ${j.error ? `<div class="small ms-err">${esc(j.error)}</div>` : ""}</div>`;
    }).join("") : this.empty("⬇", "Загрузок нет. Выберите модель в разделе «Поиск».");
  },

  // ---------- Разработчик: серверы и API ----------
  renderDev(page) {
    const cfg = this.nodeCfg(), c = this.cat(), x = this.x(), rt = x.runtime || {};
    // примеры копируют в терминал: из адреса и имени модели (они приходят от узла) убираем всё, что ломает кавычки
    const safe = (v) => String(v || "").replace(/[^\p{L}\p{N}_.\-\/@:+ \[\]()]/gu, "").replace(/\$\(/g, "(");
    const base = safe(String(cfg.endpoint || "").replace(/\/chat\/completions\/?$/, ""));
    const model = safe(cfg.model) || "имя-модели";
    const runs = (rt.runs || []);
    const ol = x.ollama || {};
    const loaded = [
      ...((c.lms || {}).loaded || []).map(m => ({ name: m.identifier || m.modelKey, engine: "LM Studio", eject: this.btn("execArg", "⏏ Выгрузить", { action: "lms_unload", arg: "identifier", value: m.identifier || m.modelKey }) })),
      ...(ol.loaded || []).map(m => ({ name: m.name || m.model, engine: "Ollama" + (m.size_vram != null ? " · в VRAM " + fmtGB(m.size_vram) : ""), eject: this.btn("execArg", "⏏ Выгрузить", { action: "ollama_unload", arg: "model", value: m.name || m.model }) })),
    ];
    const curl = `curl ${base}/chat/completions -H "Content-Type: application/json" -d "{\\"model\\": \\"${model}\\", \\"messages\\": [{\\"role\\": \\"user\\", \\"content\\": \\"Привет\\"}]}"`;
    const py = `from openai import OpenAI\n\nclient = OpenAI(base_url="${base}", api_key="local")\nr = client.chat.completions.create(\n    model="${model}",\n    messages=[{"role": "user", "content": "Привет"}],\n)\nprint(r.choices[0].message.content)`;
    page.innerHTML = `<div class="ms-scroll"><div class="ms-cards">
      <section class="ms-card"><h4>Сервер узла</h4>
        <div class="ms-url"><span class="ms-dot ${c.api_error || c.error ? "off" : ""}"></span><code>${esc(base || "адрес не задан")}</code>${this.btn("copy", "Копировать", { text: base })}</div>
        <div class="small muted">Тип: ${esc(c.kind || "openai")} · активная модель: <span class="mono">${esc(cfg.model || "—")}</span>${c.api_error ? " · " + esc(c.api_error) : ""}</div>
        <div class="row wrap">${this.btn("execArg", "▶ Запустить сервер LM Studio", { action: "lms_server", arg: "cmd", value: "start" })}${this.btn("execArg", "■ Остановить", { action: "lms_server", arg: "cmd", value: "stop" })}${this.btn("output", "Состояние", { action: "lms_server" })}${this.btn("output", "Процессы моделей", { action: "processes" })}${this.btn("output", "nvidia-smi", { action: "nvidia_smi" })}</div>
        <div class="small muted">Маршруты: GET /v1/models · POST /v1/chat/completions</div></section>
      <section class="ms-card"><h4>Загруженные модели</h4>
        ${runs.map(r => `<div class="ms-run"><div class="row wrap"><span class="ms-dot ${r.state === "ready" ? "" : r.state === "loading" ? "wait" : "off"}"></span><b class="mono">${esc(r.model)}</b><span class="ms-chip">${esc(r.engine || "llamacpp")}</span><span class="small muted">порт ${esc(r.port)} · ${esc({ loading: "загружается", ready: "готова", stopped: "выгружена", error: "ошибка" }[r.state] || r.state)}</span><span class="grow"></span>${r.state === "ready" ? this.btn("activateRun", "✔ Использовать на узле", { port: r.port }) : ""}${r.state === "ready" || r.state === "loading" ? this.btn("runStop", "⏏ Выгрузить", { port: r.port }) : ""}</div>
          ${r.error ? `<div class="small ms-err">${esc(r.error)}</div>` : ""}${r.log ? `<div class="small muted">Журнал на узле: <span class="mono">${esc(r.log)}</span></div>` : ""}</div>`).join("")}
        ${loaded.map(m => `<div class="ms-run row wrap"><span class="ms-dot"></span><b class="mono">${esc(m.name)}</b><span class="ms-chip">${esc(m.engine)}</span><span class="grow"></span>${m.eject}</div>`).join("")}
        ${!runs.length && !loaded.length ? '<div class="muted small">В памяти ничего нет.</div>' : ""}
        ${rt._error ? `<div class="small muted">Загрузчик BlackFox: ${esc(rt._error)}</div>` : ""}</section>
      <section class="ms-card"><h4>Пример запроса: curl ${this.btn("copy", "Копировать", { text: curl }, "ghost")}</h4><pre class="ms-code">${esc(curl)}</pre></section>
      <section class="ms-card"><h4>Пример запроса: Python ${this.btn("copy", "Копировать", { text: py }, "ghost")}</h4><pre class="ms-code">${esc(py)}</pre></section>
    </div></div>`;
  },

  // ---------- Движки ----------
  renderEngines(page) {
    const x = this.x(), rt = x.runtime || {}, ol = x.ollama || {}, lms = this.cat().lms || {};
    const card = (title, found, note, formats, home, more) => `<section class="ms-card"><h4><span class="ms-dot ${found ? "" : "off"}"></span>${esc(title)}<span class="grow"></span><span class="badge ${found ? "ok" : ""}">${found ? "найден" : "не найден"}</span></h4>
      <div class="row wrap">${(formats || []).map(f => `<span class="ms-chip">${esc(String(f).toUpperCase())}</span>`).join("")}</div><div class="small muted ms-break">${note}</div>
      ${/^https:\/\//.test(home || "") ? `<a class="small" href="${esc(home)}" target="_blank" rel="noopener">Где взять ↗</a>` : ""}${more || ""}</section>`;
    const folder = { llamacpp: "llama*", ik_llama: "ik*", rustingstrata: "rustingstrata*", questwend: "questwend*", exllamav3: "tabbyapi*" };
    page.innerHTML = `<div class="ms-scroll">
      ${rt._error
        ? `<div class="tel-hint ms-pad">Узел не сообщил о движках: ${esc(rt._error)}. Нужен свежий агент узла.</div>`
        : !(rt.engines || []).length && ("runs" in rt || "engine_found" in rt)
          ? `<div class="tel-hint ms-pad">Агент этого узла устарел (не передаёт список движков llama.cpp / ik_llama / RustingStrata / QuestWend / ExLlamaV3 и установщик). Обновите агент узла, затем нажмите ↻.</div>`
          : ""}
      ${this.missingEngines().length && State.isSuperAdmin ? `<div class="ms-pad">${this.btn("installAll", "⬇ Установить все недостающие движки (" + this.missingEngines().length + ")", {}, "primary")}</div>` : ""}
      <div class="ms-cards">
        ${card("LM Studio", !!lms.path, lms.path ? `CLI: <span class="mono">${esc(lms.path)}</span><br>Каталог моделей: <span class="mono">${esc(lms.models_dir || "")}</span>` : "Установите LM Studio и его консольную команду lms.", ["gguf", "mlx"], "https://lmstudio.ai")}
        ${card("Ollama", !!(ol.running || ol.installed), ol.running ? `Служба отвечает, моделей: ${(ol.models || []).length}` : ol.installed ? "Установлена, служба не запущена." : "Служба на 127.0.0.1:11434 не отвечает.", ["gguf"], "https://github.com/ollama/ollama")}
        ${(rt.engines || []).map(e => card(e.title, e.found, (e.id === "llamacpp" ? "Самый широкий список архитектур.<br>" : (e.archs || []).length ? `<details><summary>Архитектуры: ${e.archs.length}</summary>${esc(e.archs.join(", "))}</details>` : e.id === "exllamav3" ? "Только модели в формате EXL3.<br>" : "") + (e.found ? `<span class="mono">${esc(e.path)}</span>` : `Положите в <span class="mono">BlackFox/runtimes/${esc(folder[e.id] || e.id)}</span> или задайте путь при загрузке модели.`), e.formats, e.home, this.installNote(e))).join("")}
      </div>
      <div class="small muted ms-pad">Движки устанавливаются только по кнопке супер-админа, из официальных источников с зафиксированной версией. LM Studio и Ollama ставятся своими установщиками. Каждый загруженный через BlackFox сервер слушает только 127.0.0.1.</div></div>`;
  },

  // ---------- Чат ----------
  chats() { return (this.store("chats") || []); },
  saveChats(list) { this.store("chats", list.slice(0, 40)); },
  currentChat() {
    let list = this.chats(), c = list.find(x => x.id === this.chat.id) || list[0];
    if (!c) { c = { id: "c" + Date.now(), title: "Новый чат", model: "", messages: [], params: { ...CHAT_DEFAULTS } }; this.saveChats([c]); }
    this.chat.id = c.id;
    return c;
  },
  putChat(c) { const list = this.chats(); const i = list.findIndex(x => x.id === c.id); if (i >= 0) list[i] = c; else list.unshift(c); this.saveChats(list); },
  chatModels() { return this.models().filter(m => (m.source !== "disk" || m.run) && m.type !== "embeddings" && m.type !== "embedding"); },
  chatModel(c) { return State.isAdmin && c.model ? c.model : this.nodeCfg().model || ""; },
  chatRunFor(model) {
    const low = String(model || "").trim().toLowerCase();
    if (!low) return null;
    const hit = this.models().find(m => m.run && (m.run.model.toLowerCase() === low || m.id.toLowerCase() === low));
    if (hit) return hit.run;
    return (((this.x().runtime || {}).runs) || []).find(r => (r.state === "ready" || r.state === "loading") && String(r.model || "").toLowerCase() === low) || null;
  },
  chatWith(uid) {
    const m = this.models().find(x => x.uid === uid); if (!m) return;
    const c = this.currentChat();
    c.model = m.run ? m.run.model : m.source === "disk" ? "" : m.id;
    this.putChat(c); this.setView("chat");
  },
  renderChat(page) {
    const c = this.currentChat(), p = { ...CHAT_DEFAULTS, ...c.params }, hubPresets = this.x().chatPresets || {}, userPresets = this.store("presets") || {};
    const runIds = State.isAdmin ? (((this.x().runtime || {}).runs) || []).filter(r => r.state === "ready" || r.state === "loading").map(r => r.model) : [];
    const ids = [...new Set([...runIds, this.nodeCfg().model, ...(State.isAdmin ? this.chatModels().map(m => m.run ? m.run.model : m.id) : []), State.isAdmin ? c.model : ""].filter(Boolean))];
    const optLabel = (id) => {
      const r = this.chatRunFor(id);
      return r ? `${id} · ${ENGINE_NAMES[r.engine] || r.engine} :${r.port}${r.state === "loading" ? " (загружается)" : ""}` : id;
    };
    const lab = (k, label) => `<div class="ms-lab"><label>${label}</label>${ParamHelp.button("chat." + k)}</div>`;
    const num = (k, label, min, max, step) => `<div class="field">${lab(k, ParamHelp.title("chat." + k, label))}<input type="number" data-c="param" data-k="${k}" min="${min}" max="${max}" step="${step}" value="${esc(p[k])}" placeholder="по умолчанию"></div>`;
    const presetOpts = [
      Object.keys(hubPresets).length ? `<optgroup label="⚡ Идеальные пресеты BlackFox">${Object.keys(hubPresets).map(n => `<option value="${esc(n)}">${esc(n)}</option>`).join("")}</optgroup>` : "",
      Object.keys(userPresets).length ? `<optgroup label="Мои пресеты (браузер)">${Object.keys(userPresets).map(n => `<option value="${esc(n)}">${esc(n)}</option>`).join("")}</optgroup>` : "",
    ].join("");
    page.innerHTML = `<div class="ms-chat">
      <aside class="ms-chats">${this.btn("newChat", "+ Новый чат", {}, "primary")}<div class="ms-list">${this.chats().map(x => `<div class="ms-chat-i ${x.id === c.id ? "on" : ""}"><button type="button" class="ms-ell" data-a="openChat" data-id="${esc(x.id)}">${esc(x.title)}</button><button type="button" data-a="delChat" data-id="${esc(x.id)}" title="Удалить чат" aria-label="Удалить чат">✕</button></div>`).join("")}</div></aside>
      <div class="ms-chat-main">
        <div class="ms-bar"><select class="sm grow" data-c="chatModel" aria-label="Модель чата" ${State.isAdmin ? "" : "disabled"}>${ids.map(id => `<option value="${esc(id)}" ${id === this.chatModel(c) ? "selected" : ""}>${esc(optLabel(id))}</option>`).join("") || "<option>нет моделей</option>"}</select>${this.btn("toggleParams", "⚙ Параметры", {})}</div>
        <div class="ms-msgs" id="msMsgs"></div>
        <div class="ms-compose"><textarea id="msChatIn" rows="2" placeholder="Сообщение модели. Enter — отправить, Shift+Enter — новая строка." aria-label="Сообщение"></textarea>${this.btn("send", "➤", {}, "primary", "Отправить")}</div>
      </div>
      ${this.monHtml()}
      <aside class="ms-side ms-params" id="msParams" ${this.store("params") === false || innerWidth < 900 ? "hidden" : ""}>
        <div class="field">${lab("preset", "Пресет")}<div class="row"><select class="grow" data-c="preset"><option value="">— без пресета —</option>${presetOpts}</select>${this.btn("savePreset", "💾", {}, "", "Сохранить как пресет")}${this.btn("delPreset", "🗑", {}, "", "Удалить выбранный пресет")}</div></div>
        <div class="field">${lab("system", "Системный промпт")}<textarea rows="5" data-c="param" data-k="system" placeholder="Пусто — промпт узла">${esc(p.system)}</textarea></div>
        <div class="field">${lab("temperature", `Температура <b class="mono" id="msTemp">${esc(p.temperature)}</b>`)}<input type="range" min="0" max="2" step="0.05" value="${esc(p.temperature)}" data-c="param" data-k="temperature" oninput="$('msTemp').textContent=this.value"></div>
        ${num("max_tokens", "Максимум токенов ответа", 16, 32768, 16)}
        <details class="ms-adv"><summary>Подбор слов (сэмплинг)</summary>${num("top_k", "Top K", 0, 1000, 1)}${num("top_p", "Top P", 0, 1, 0.05)}${num("min_p", "Min P", 0, 1, 0.01)}${num("repeat_penalty", "Штраф за повтор", 0.5, 2, 0.05)}${num("presence_penalty", "Presence penalty", -2, 2, 0.1)}${num("frequency_penalty", "Frequency penalty", -2, 2, 0.1)}${num("seed", "Seed", 0, 4294967295, 1)}
          <div class="field">${lab("stop", `Стоп-строки <span class="muted small">по одной на строку</span>`)}<textarea rows="2" data-c="param" data-k="stop">${esc(p.stop)}</textarea></div></details>
        <div class="small muted">Чаты и пресеты этого раздела хранятся только в этом браузере.</div>
      </aside></div>`;
    this.renderMessages();
    this.monStart();
  },
  renderMessages() {
    const box = $("msMsgs"); if (!box) return;
    const c = this.currentChat();
    box.innerHTML = c.messages.map((m, i) => `<div class="ms-msg ${m.role}"><div class="ms-msg-who">${m.role === "user" ? "Вы" : esc(m.model || "модель")}</div>
        ${m.reasoning ? `<details class="ms-think"><summary>Рассуждения</summary><div>${md(m.reasoning)}</div></details>` : ""}
        <div class="ms-msg-body">${m.role === "assistant" ? md(m.content || "") : esc(m.content)}</div>
        ${m.error ? `<div class="small ms-err">⚠ ${esc(m.error)}</div>` : ""}
        <div class="ms-msg-foot">${m.meta ? `<span class="mono">${esc(m.meta)}</span>` : ""}${this.btn("copyMsg", "Копировать", { i }, "ghost")}${m.request ? this.btn("rawMsg", "JSON", { i }, "ghost") : ""}${m.role === "assistant" && i === c.messages.length - 1 ? this.btn("regenerate", "↻ Заново", {}, "ghost") : ""}</div></div>`).join("")
      + (this.chat.sending ? '<div class="active-banner"><div class="spinner"></div>Модель отвечает…</div>' : "")
      || this.empty("💬", "Напишите сообщение, чтобы проверить модель.<br>Параметры справа действуют на этот чат.");
    box.scrollTop = box.scrollHeight;
  },
  async send(again) {
    if (this.chat.sending) return;
    const c = this.currentChat(), input = $("msChatIn");
    const text = again ? "" : (input.value || "").trim();
    if (!again && !text) return;
    const model = this.chatModel(c);
    if (!model) { UI.toast("Сначала выберите модель", "warn"); return; }
    const activeRun = this.chatRunFor(model);
    if (activeRun && activeRun.state === "loading") {
      UI.toast("Модель ещё загружается в " + esc(ENGINE_NAMES[activeRun.engine] || activeRun.engine) + " — дождитесь готовности", "warn", 4000);
      return;
    }
    const targetModel = activeRun ? activeRun.model : model;
    if (!again) { c.messages.push({ role: "user", content: text }); input.value = ""; if (c.title === "Новый чат") c.title = text.slice(0, 48); }
    this.putChat(c);
    const p = { ...CHAT_DEFAULTS, ...c.params };
    const body = { node_key: this.node, model: targetModel, system: p.system.trim() || this.nodeCfg().system_prompt || "", messages: c.messages.filter(m => m.content).slice(-20).map(m => ({ role: m.role, content: m.content })), temperature: +p.temperature, max_tokens: +p.max_tokens || 2048 };
    if (activeRun && activeRun.port) body.runtime_port = activeRun.port;
    ["top_k", "top_p", "min_p", "repeat_penalty", "presence_penalty", "frequency_penalty", "seed"].forEach(k => { if (p[k] !== "" && p[k] != null) body[k] = +p[k]; });
    const stop = String(p.stop || "").split("\n").filter(Boolean); if (stop.length) body.stop = stop;
    this.chat.sending = true; this.renderMessages();
    let msg, speed;
    const node = this.node;
    body.live_id = this.monBegin(node);
    try {
      const r = await api("/api/models/console", body);
      speed = r.speed;
      const meta = [r.first_token_ms != null && `первый токен ${r.first_token_ms} мс`, r.latency_ms != null && `всего ${(r.latency_ms / 1000).toFixed(1)} с`, r.tok_per_s && `${r.tok_per_s} ток/с`, r.completion_tokens_reported && `${r.tokens} ток.`, r.finish_reason && `стоп: ${r.finish_reason}`].filter(Boolean).join(" · ");
      msg = { role: "assistant", model, content: r.content || "", reasoning: r.reasoning || "", error: r.error || "", meta, request: r.request };
    } catch (e) { msg = { role: "assistant", model, content: "", error: e.message }; }
    this.chat.sending = false;
    this.monEnd(node, speed, msg.error);
    const fresh = this.chats().find(x => x.id === c.id);                     // чат могли удалить, пока модель отвечала
    if (fresh) { fresh.messages.push(msg); this.putChat(fresh); }
    this.renderMessages();
  },
  copy(text) {
    const ok = () => UI.toast("Скопировано", "ok", 1200);
    if (navigator.clipboard) navigator.clipboard.writeText(text).then(ok, () => UI.info("Скопируйте вручную", `<pre class="ms-code">${esc(text)}</pre>`));
    else UI.info("Скопируйте вручную", `<pre class="ms-code">${esc(text)}</pre>`);
  },

  // ---------- события ----------
  act(a, d, el) {
    const m = d.uid ? this.models().find(x => x.uid === d.uid) : null;
    const acts = {
      view: () => this.setView(d.view), picker: () => this.picker(), refresh: () => this.load(true),
      sort: () => { this.sortDir = this.sortKey === d.k ? -this.sortDir : 1; this.sortKey = d.k; this.renderTable(); },
      select: () => { if (el.closest("tr") !== el && el.tagName === "TR") return; this.sel = d.uid || null; this.renderTable(); },
      matrix: () => { this.showMatrix = !this.showMatrix; this.renderPage(); },
      describe: () => m && this.describe(m), install: () => this.install([d.engine]), installAll: () => this.install(this.missingEngines().map(e => e.id)),
      load: () => this.loadDialog(d.uid), loadWith: () => this.loadDialog(d.uid, d.engine), unload: () => this.unloadButton(),
      eject: () => m && this.unload(this.loadedList().filter(x => x.key === m.uid)),       // identifier в LM Studio может отличаться от имени модели
      runStop: () => this.unload(this.loadedList().filter(x => x.port === +d.port)), activateRun: () => this.activateRun(+d.port),
      activate: () => m && this.activate(m), useOllama: () => m && this.useOllama(m), chatWith: () => this.chatWith(d.uid),
      lmsEstimate: () => m && this.showOutput("Оценка lms: " + m.name, "lms_estimate", { model: m.id, ctx: this.ctx }),
      ollamaShow: () => m && this.showOutput("Ollama: " + m.name, "ollama_show", { model: m.id }),
      findHf: () => { if (!m) return; this.hf.q = (m.id.split(/[/:]/).filter(Boolean).slice(-2)[0] || m.name).replace(/\.gguf$/i, "").replace(/-gguf$/i, ""); this.setView("search"); this.hfSearch(); },
      remove: () => m && this.remove(m),
      hfSearch: () => this.hfSearch(), hfQuick: () => { $("msHfQ").value = d.q; this.hfSearch(); }, repo: () => this.openRepo(d.repo),
      download: () => this.download(d.source, d.subdir), pullUrl: () => this.download($("msUrl").value),
      pullOllama: () => { const n = $("msOllama").value.trim(); if (n) this.download("ollama:" + n); },
      cancel: async () => { try { await api("/api/models/download/cancel", { node_key: d.node, id: d.id }); } catch (e) { UI.toast("Ошибка: " + esc(e.message), "err"); } this.poll(); },
      execArg: () => this.exec(d.action, { [d.arg]: d.value }), output: () => this.showOutput(d.action, d.action, d.action === "lms_server" ? { cmd: "status" } : {}),
      copy: () => this.copy(d.text),
      newChat: () => { const prev = this.currentChat(); const c = { id: "c" + Date.now(), title: "Новый чат", model: prev.model, messages: [], params: { ...prev.params } }; this.putChat(c); this.chat.id = c.id; this.renderPage(); },
      openChat: () => { this.chat.id = d.id; this.renderPage(); },
      delChat: () => UI.confirm("Удалить чат", "Переписка этого чата будет стёрта из браузера.", () => { this.saveChats(this.chats().filter(x => x.id !== d.id)); this.renderPage(); }, "Удалить"),
      toggleParams: () => { const box = $("msParams"); box.hidden = !box.hidden; this.store("params", !box.hidden); },
      send: () => this.send(), monToggle: () => this.monToggle(),
      regenerate: () => { const c = this.currentChat(); if (c.messages.length && c.messages[c.messages.length - 1].role === "assistant") { c.messages.pop(); this.putChat(c); this.send(true); } },
      copyMsg: () => this.copy(this.currentChat().messages[+d.i].content || ""),
      rawMsg: () => { const x = this.currentChat().messages[+d.i]; UI.info("Запрос и ответ", `<pre class="ms-code">${esc(JSON.stringify({ request: x.request, response: { content: x.content, reasoning: x.reasoning, error: x.error, meta: x.meta } }, null, 2))}</pre>`, true); },
      savePreset: () => UI.prompt("Название пресета", "", (name) => { name = name.trim(); if (!name) return; const all = this.store("presets") || {}; all[name] = this.currentChat().params; this.store("presets", all); setTimeout(() => this.renderPage(), 0); }),
      delPreset: () => { const sel = document.querySelector('[data-c="preset"]'); if (!sel || !sel.value) return; const all = this.store("presets") || {}; if (!(sel.value in all)) { UI.toast("Встроенный пресет BlackFox удалить нельзя — сохраните свою копию.", "warn", 4000); return; } delete all[sel.value]; this.store("presets", all); this.renderPage(); },
      presetEngine: () => { this.presetEngine = d.engine || ""; this.renderPresets($("msPage")); },
      presetFeatured: () => { this.presetOnlyFeatured = !this.presetOnlyFeatured; this.renderPresets($("msPage")); },
      presetTab: () => { if (!d.pid || !d.engine) return; this.presetTab[d.pid] = d.engine; this.renderPresetList(); },
      presetLoad: () => this.openPresetLoader(d.pid, d.engine),
      presetApplyChat: () => this.applyChatPreset(d.preset, d.pid),
      presetCopyJson: () => this.copyPresetJson(d.pid, d.engine),
    };
    if (acts[a]) acts[a]();
  },
  change(c, el) {
    if (c === "node") { this.node = el.value; this.sel = null; this.render(); this.load(); }
    if (c === "engine") this.setEngine(el.value);
    if (c === "tag") { this.tag = el.value; this.renderTable(); }
    if (c === "source") { this.source = el.value; this.renderTable(); }
    if (c === "fmt") { this.hf.fmt = el.value; if (this.hf.q) this.hfSearch(); }
    if (c === "hfSort") { this.hf.sort = el.value; this.renderResults(); }
    if (c === "chatModel") { const chat = this.currentChat(); chat.model = el.value; this.putChat(chat); }
    if (c === "param") { const chat = this.currentChat(); chat.params = { ...CHAT_DEFAULTS, ...chat.params, [el.dataset.k]: el.value }; this.putChat(chat); }
    if (c === "preset" && el.value) {
      const merged = { ...(this.x().chatPresets || {}), ...(this.store("presets") || {}) };
      const preset = merged[el.value]; if (!preset) return;
      const chat = this.currentChat(); chat.params = { ...CHAT_DEFAULTS, ...preset }; this.putChat(chat);
      const name = el.value; this.renderPage(); const again = document.querySelector('[data-c="preset"]'); if (again) again.value = name;
    }
  },
  input(i, el) {
    if (i === "filter") { this.q = el.value; if (!this.showMatrix) this.renderTable(); }
    if (i === "ctx") { this.ctx = +el.value; $("msCtx").textContent = el.value; if (this.showMatrix) this.renderMatrix(); else this.renderTable(); }
    if (i === "fileQ") { this.hf.fileQ = el.value; this.renderFiles(); }
    if (i === "presetQ") { this.presetQ = el.value; this.renderPresetList(); }
  },
};
