"use strict";
/* Вкладка «Модели», вторая часть: настройки под каждый движок и модель, установка движков, переводчик английских
   описаний, пометки возможностей моделей. Дополняет объект Models из models.js (подключается после него).
   Всё, что приходит от узла, движка или Hugging Face, перед вставкой в разметку проходит esc() или md(). */

const MODEL_TAGS = [
  ["uncensored", "🔓 без цензуры", /uncensored|abliterat|heretic|derestrict|unaligned|unfiltered|jailbr/i, "Отказы убраны автором сборки (по названию модели)"],
  ["vision", "👁 изображения", /(^|[-_ ./])(vl|vision|llava)([-_ ./\d]|$)|qwen\d*vl|multimodal|mmproj/i, "Понимает изображения"],
  ["tools", "🛠 инструменты", /tool|function.?call/i, "Обучена вызывать инструменты"],
  ["reasoning", "🧠 рассуждения", /think|reason|[-_]r1([-_.]|$)|deepseek-?r1|qwq/i, "Рассуждает перед ответом"],
  ["coder", "💻 код", /coder|codestral|devstral|starcoder|(^|[-_ ])code([-_ ]|$)/i, "Заточена под программирование"],
  ["moe", "🧩 MoE", /moe|\d+x\d+b/i, "Смесь экспертов: часть весов можно держать в ОЗУ или на диске"],
  ["embedding", "📎 эмбеддинги", /embed|nomic-bert|\bbert\b/i, "Строит векторы для поиска, а не отвечает"],
];

/* Русские названия самых нужных параметров движков; у остальных показывается оригинал из справки (его можно перевести). */
const FLAG_NAMES = {
  "--n-gpu-layers": "Слоёв на видеокарте", "--gpu-layers": "Слоёв на видеокарте", "--ctx-size": "Длина контекста", "--threads": "Потоков CPU",
  "--threads-batch": "Потоков CPU на обработке запроса", "--batch-size": "Размер батча", "--ubatch-size": "Размер микробатча",
  "--load-mode": "Как загружать веса (mmap / mlock)", "--no-mmap": "Не читать веса с диска (без mmap)", "--mlock": "Держать веса в ОЗУ",
  "--numa": "Режим NUMA", "--override-tensor": "Куда класть тензоры вручную", "--cpu-moe": "Эксперты MoE на CPU", "--n-cpu-moe": "Сколько слоёв экспертов на CPU",
  "--split-mode": "Деление между видеокартами", "--tensor-split": "Доли видеокарт", "--main-gpu": "Главная видеокарта", "--device": "Устройства",
  "--cache-ram": "Кэш диалогов в ОЗУ, МиБ", "--kv-offload": "KV-кэш на видеокарте", "--op-offload": "Вычисления на видеокарте", "--fit": "Автоподбор под память",
  "--cache-type-k": "Тип KV-кэша K", "--cache-type-v": "Тип KV-кэша V", "--flash-attn": "Flash Attention", "--parallel": "Параллельных запросов",
  "--cont-batching": "Непрерывный батчинг", "--rope-scaling": "Растяжение контекста (RoPE)", "--defrag-thold": "Порог дефрагментации KV",
  "--temp": "Температура", "--top-k": "top-k", "--top-p": "top-p", "--min-p": "min-p", "--repeat-penalty": "Штраф за повторы", "--seed": "Зерно случайности",
  "--reasoning": "Режим рассуждений", "--reasoning-budget": "Бюджет рассуждений", "--vram-budget": "Сколько видеопамяти занять, ГБ", "--experts": "Где держать экспертов",
  "--vram-margin": "Оставить свободной видеопамяти, МБ", "--ram-margin": "Оставить свободной ОЗУ, МБ", "--max-ram": "Предел ОЗУ, МБ", "--auto-unload": "Выгружать после простоя, с",
  "--mtp": "Спекулятивная генерация MTP", "--draft": "Длина черновика", "--ngram": "n-gram таблица: диск, ОЗУ, выкл", "--ssd-direct": "Читать SSD напрямую",
  "--resident-decode": "Не догружать экспертов на каждом токене", "--cache-mode": "Квантование KV-кэша", "--cache-size": "Размер KV-кэша",
  "--gpu-split-auto": "Делить между GPU автоматически", "--gpu-split": "Память по видеокартам, ГБ", "--autosplit-reserve": "Резерв видеопамяти, МБ",
  "--cpu-moe-offload-layers": "Слоёв экспертов на CPU", "--max-seq-len": "Длина контекста", "--max-batch-size": "Максимальный батч", "--chunk-size": "Размер куска промпта",
  "--embed-stream-from-disk": "Читать эмбеддинги с диска", "--ngram-ram": "n-gram таблица в ОЗУ", "--fast-cpu": "Ускоренный CPU", "--kv": "Формат KV-кэша", "--split": "Доли слоёв по устройствам",
  "--ngram-cache": "Кэш n-gram в ОЗУ, МБ", "--embd-q8": "Эмбеддинги в Q8_0 (−45% VRAM)", "--resident-warmup": "Токенов прогрева маски экспертов",
  "--resident-refill": "Подкачка экспертов за токен", "--expert-alloc": "Аллокатор пула экспертов (quota / lru)", "--batch-chunk": "Чанк prefill (токенов)",
  "--pf-chunk": "Срез prefill сервера", "--cache-slots": "Слоты кэша промптов", "--heartbeat": "SSE-пульс при prefill",
  "--defer-ple": "Держать PLE / n-gram на диске (Windows/Linux)", "--moe-cache-policy": "Политика кэша MoE (classlru / lru)", "--merge-qkv": "Слияние матриц Q, K, V",
  "--merge-up-gate-experts": "Слияние up/gate экспертов MoE", "--graph-reuse": "Переиспользование графа вычислений", "--scheduler-async": "Асинхронный планировщик графа",
  "--run-time-repack": "Перепаковка весов на лету", "--swa-compress": "Сжатие SWA KV по окну", "--k-cache-hadamard": "Адамар для K-кэша (Q4)",
  "--v-cache-hadamard": "Адамар для V-кэша (Q4)", "--spec-type": "Спекулятивный черновик (MTP / n-gram)", "--spec-autotune": "Автоподбор спекуляции",
  "--spec-draft-n-max": "Макс. токенов черновика", "--preserve-thinking": "Кэшировать <think> между ходами", "--think": "Режим рассуждений по умолчанию",
  "--presence-penalty": "Штраф присутствия (против циклов Qwen)", "--dry-multiplier": "DRY множитель (против повторов абзацев)", "--dry-allowed-length": "Свободная длина повтора DRY",
  "--lazy-mode": "Ленивая подгрузка PLE с диска", "--cache-prompt": "Кэшировать промпт", "--cache-reuse": "Повторное использование кэша (мин. токенов)",
  "--fit-target": "Запас VRAM для автоподбора, МиБ", "--reasoning-format": "Формат блока рассуждений", "--reasoning-preserve": "Сохранять историю рассуждений",
  "--jinja": "Jinja-шаблон чата", "--output-chunking": "Чанкинг буфера ответа (EXL3)", "--warmup": "Прогрев ядер и CUDA-графов при старте",
  "--dynamic-draft": "Динамическая длина черновика", "--hybrid-draft-tokens": "Гибридный черновик из контекста", "--draft-mode": "Режим спекуляции (mtp / ngram)",
  "--draft-num-tokens": "Токенов черновика на шаг", "--cpu-moe-threads": "Потоки CPU для MoE", "--cpu-moe-pinned-arena": "Pinned RAM арена для MoE",
  "--sysmem-recurrent-cache": "Рекуррентный кэш в ОЗУ, МБ", "--vision": "Поддержка изображений (Vision)", "--vision-offload": "Выгрузка Vision-энкодера в ОЗУ",
  "--pooling": "Пулинг эмбеддингов", "--embd-normalize": "Нормализация векторов (L2 = 2)", "--spm-infill": "SPM-формат автодополнения кода",
  "--threads-mtmd": "Потоки CPU для обработки изображений",
};
const FLAG_GROUPS = [
  ["Выгрузка: видеокарта · ОЗУ · CPU · диск", /gpu|(^|-)ngl|offload|mmap|mlock|load-mode|numa|override-tensor|cpu|moe|expert|(^|-)v?ram(-|$)|(^|-)ssd|disk|direct-io|split|device|(^|-)fit|^ngram$|stream-from|layer-map|autosplit|arena/],
  ["Контекст и кэш", /ctx|cache|kv|batch|rope|yarn|defrag|keep|seq-len|chunk|checkpoint|slot|context/],
  ["Спекулятивная генерация", /draft|spec|mtp|lookup/],
  ["Ответы и рассуждения", /temp|top-|min-p|typical|penalty|mirostat|dry|xtc|seed|reason|think|predict|max-tokens|samplers?|dynatemp|ignore-eos|loops/],
  ["Скорость и потоки", /thread|poll|prio|parallel|cont-batching|flash|warmup|perf|time-slice|heartbeat|timeout/],
];
const OLLAMA_FIELDS = [
  ["num_gpu", "Слоёв на видеокарте", "число; 0 — только CPU"], ["num_thread", "Потоков CPU"], ["num_batch", "Размер батча"], ["main_gpu", "Главная видеокарта"],
  ["num_keep", "Сколько токенов начала сохранять"], ["num_predict", "Максимум токенов ответа"], ["temperature", "Температура"], ["top_k", "top-k"], ["top_p", "top-p"],
  ["min_p", "min-p"], ["repeat_penalty", "Штраф за повторы"], ["seed", "Зерно случайности"],
];
const PLACEMENT_FIELDS = ["gpu_layers", "gpu_gib", "ram_gib", "disk_offload", "mlock", "cpu_experts", "moe_cache_mib", "experts", "vram_margin_mib", "cache_ram_mib", "tensor_split", "split_mode", "main_gpu"];

Object.assign(Models, {
  // ---------- пометки возможностей ----------
  tagsOf(m) {
    const text = [m.id, m.name, m.path, m.arch].filter(Boolean).join(" ");
    return MODEL_TAGS.filter(([id, , re]) => re.test(text) || (id === "vision" && m.vision) || (id === "tools" && m.tools)
      || (id === "embedding" && (m.type === "embeddings" || m.type === "embedding")) || (id === "moe" && /moe/i.test(m.fileArch || m.arch || "")));
  },
  tagBadges(m, skip) { return this.tagsOf(m).filter(t => !(skip || []).includes(t[0])).map(t => `<span class="ms-tag ${t[0]}" title="${esc(t[3])}">${t[1]}</span>`).join(""); },
  tagOptions() { return `<option value="">Любые возможности</option>` + MODEL_TAGS.map(t => `<option value="${t[0]}" ${this.tag === t[0] ? "selected" : ""}>${t[1]}</option>`).join(""); },
  /* Репозиторий Hugging Face локальной модели: LM Studio раскладывает файлы как «автор/репозиторий/файл». */
  repoOf(m) {
    const parts = String(m.path || "").split("/");
    if (parts.length >= 3) return parts[0] + "/" + parts[1];
    if (parts.length === 2 && m.format === "exl3") return parts.join("/");
    return /^[\w.\-]+\/[\w.\-]+$/.test(m.id) ? m.id : "";
  },
  capabilities(m) {
    const out = this.tagsOf(m).map(t => `<li>${t[1]}: ${esc(t[3].charAt(0).toLowerCase() + t[3].slice(1))}</li>`);
    if (m.ctx) out.push(`<li>Контекст до ${Number(m.ctx).toLocaleString("ru-RU")} токенов</li>`);
    if (m.params) out.push(`<li>${m.params} млрд параметров${m.quant ? ", квантизация " + esc(m.quant) : ""}</li>`);
    const run = this.supportOf(m).filter(e => e.fit === "yes").map(e => e.title);
    if (run.length) out.push(`<li>Запускается: ${esc(run.join(", "))}</li>`);
    return out.length ? `<ul class="ms-caps">${out.join("")}</ul>` : "";
  },
  async describe(m) {
    const repo = this.repoOf(m);
    if (!repo) { UI.info("Описание модели", "Для этой модели неизвестен репозиторий Hugging Face. Найдите её в разделе «Поиск»."); return; }
    UI.info("Описание: " + esc(m.name), '<div class="active-banner"><div class="spinner"></div>Читаю карточку модели…</div>', true);
    try {
      const d = await api(`/api/models/hf_files?repo=${encodeURIComponent(repo)}`);
      const text = this.readmeText(d);
      $("modalBody").innerHTML = `<div class="small muted">Репозиторий <a href="https://huggingface.co/${esc(repo)}" target="_blank" rel="noopener">${esc(repo)}</a></div>${this.capabilities(m)}${text ? this.translatable("msCard", md(text)) : `<div class="muted">${esc(d.error || "Автор не оставил описания.")}</div>`}`;
      if (text) this.keepOriginal("msCard", text);
    } catch (e) { $("modalBody").textContent = e.message; }
  },

  // ---------- переводчик ----------
  originals: {},
  translators() {
    const out = [], cfg = this.nodeCfg();
    if (cfg.model) out.push(["node:" + this.node, "Модель узла (текст остаётся у вас)"]);
    ((State.sky || {}).allowed ? State.sky.agents || [] : []).filter(a => a.ready && a.transport === "api").forEach(a => out.push(["sky:" + a.id, "Облако: " + a.name]));
    return out;
  },
  translatable(id, html) {
    const list = this.translators(), chosen = this.store("translator") || "";
    return `<div class="ms-tr" id="${id}-bar"><button type="button" class="btn sm primary" onclick="Models.translate(${jsArg(id)}, this)">🌐 Перевести</button>
      <select class="sm" aria-label="Чем переводить" onchange="Models.store('translator', this.value)">${list.map(([v, t]) => `<option value="${esc(v)}" ${v === chosen ? "selected" : ""}>${esc(t)}</option>`).join("") || '<option value="">нет переводчика: загрузите модель или включите Sky</option>'}</select>
      <span class="small muted" id="${id}-state"></span></div><div class="ms-readme" id="${id}">${html}</div>`;
  },
  keepOriginal(id, text) { this.originals[id] = { text, html: null }; },
  chunks(text, limit) {
    const out = []; let cur = "";
    text.split(/(\n\s*\n)/).forEach(part => {
      while (part.length > limit) { if (cur) { out.push(cur); cur = ""; } out.push(part.slice(0, limit)); part = part.slice(limit); }
      if (cur.length + part.length > limit) { out.push(cur); cur = ""; }
      cur += part;
    });
    if (cur.trim()) out.push(cur);
    return out.filter(x => x.trim());
  },
  async translate(id, button) {
    const box = $(id), state = $(id + "-state"), o = this.originals[id];
    if (!box || !o) return;
    if (o.html !== null) { box.innerHTML = o.html; o.html = null; button.textContent = "🌐 Перевести"; state.textContent = ""; return; }
    const engine = button.parentElement.querySelector("select").value;
    if (!engine) { state.textContent = "Нечем переводить: загрузите модель на узле или включите облачного агента в Sky."; return; }
    const parts = this.chunks(o.text.slice(0, 16000), 3000), done = [];
    const before = box.innerHTML;
    button.disabled = true;
    try {
      for (let i = 0; i < parts.length; i++) {
        state.textContent = `Перевожу ${i + 1} из ${parts.length}…`;
        const r = await api("/api/translate", { text: parts[i], engine });
        done.push(r.text);
        if (!box.isConnected) return;                       // окно закрыли — дальше не тратить запросы
        box.innerHTML = md(done.join("\n\n"));
        state.textContent = "Перевёл: " + r.via;
      }
      o.html = before; button.textContent = "↩ Показать оригинал";
      if (o.text.length > 16000) state.textContent += " · переведено начало (16 000 знаков)";
    } catch (e) { box.innerHTML = before; state.textContent = e.message; }
    finally { button.disabled = false; }
  },

  // ---------- установка движков ----------
  missingEngines() { return (((this.x().runtime || {}).engines) || []).filter(e => !e.found && (e.install || {}).supported); },
  size(mb) { mb = Number(mb) || 0; return mb >= 1000 ? (mb / 1000).toFixed(1) + " ГБ" : mb + " МБ"; },
  installNote(e) {
    const i = e.install || {};
    if (!i.supported) return i.reason ? `<div class="small muted">Установить автоматически нельзя: ${esc(i.reason)}.</div>` : "";
    return State.isSuperAdmin ? `<div>${this.btn("install", `⬇ ${e.found ? "Переустановить" : "Установить"} (${this.size(i.download_mb)})`, { engine: e.id }, e.found ? "ghost" : "primary")}</div><div class="small muted">${esc(i.how)}</div>`
      : '<div class="small muted">Установка доступна супер-админу.</div>';
  },
  install(ids) {
    const all = ((this.x().runtime || {}).engines) || [];
    const list = ids.map(id => all.find(e => e.id === id)).filter(e => e && (e.install || {}).supported);
    if (!list.length) return;
    UI.confirm("Установить движок", `Узел <b>${esc(this.nodeCfg().name)}</b> скачает и установит:<ul>${list.map(e => `<li><b>${esc(e.title)}</b> — около ${this.size(e.install.download_mb)}: ${esc(e.install.how)}</li>`).join("")}</ul>Это официальные сборки и репозитории с зафиксированной версией. Ход установки виден в разделе «Загрузки».`, async () => {
      for (const e of list) {
        try {
          const res = (await api("/api/admin/exec", { node_key: this.node, action: "engine_install", args: { engine: e.id } })).result || {};
          if (!res.ok) UI.toast("❌ " + esc(e.title) + ": " + esc(res.error || "узел не ответил — возможно, нужен свежий агент"), "err", 8000);
          else UI.toast("Устанавливается " + esc(e.title), "ok");
        } catch (err) { UI.toast("Ошибка: " + esc(err.message), "err", 8000); }
      }
      this.setView("downloads"); this.poll();
    }, "Установить");
  },
  downloadTitle(source) {
    const m = /^engine:(\w+)$/.exec(source);
    return m ? "Установка движка " + (ENGINE_NAMES[m[1]] || m[1]) : source.replace(/^url:/, "");
  },

  // ---------- настройки загрузки: свои для каждого движка и каждой модели ----------
  profileName(m, engine) { return m.id + " @ " + engine; },
  presetCatalogItems() { return ((this.x().presetCatalog || {}).items) || []; },
  presetItemFor(m) {
    if (!m) return null;
    const items = this.presetCatalogItems();
    if (!items.length) return null;
    const norm = (s) => String(s || "").trim().toLowerCase().replace(/\\/g, "/");
    const mid = norm(m.id), mpath = norm(m.path), mname = norm(m.name);
    return items.find(it => norm(it.id) === mid)
      || items.find(it => (it.aliases || []).some(a => norm(a) === mid || norm(a) === mname))
      || (mpath && items.find(it => it.path && norm(it.path) === mpath))
      || (mpath && items.find(it => it.path && mpath.endsWith("/" + norm(it.path).split("/").pop())))
      || null;
  },
  presetFor(m, engine) {
    const item = this.presetItemFor(m);
    return (item && item.engines && item.engines[engine]) ? item.engines[engine] : null;
  },
  savedProfile(m, engine) {
    const all = this.x().profiles || {};
    const exact = all[this.profileName(m, engine)];
    if (exact && exact.engine === engine) return exact;
    if ((all[m.id] || {}).engine === engine) return all[m.id];
    return this.presetFor(m, engine) || {};
  },
  isCustomSaved(m, engine) {
    const keys = new Set(this.x().savedKeys || []);
    return keys.has(this.profileName(m, engine)) || (keys.has(m.id) && ((this.x().profiles || {})[m.id] || {}).engine === engine);
  },
  loadFields(m, engine, forcePreset) {
    const box = $("msLoadFields"); $("msPlan").innerHTML = "";
    const presetItem = this.presetItemFor(m);
    const ideal = forcePreset || this.presetFor(m, engine.id);
    const saved = forcePreset || this.savedProfile(m, engine.id);
    const isCustom = !forcePreset && this.isCustomSaved(m, engine.id);
    const baseCtx = (ideal && ideal.context) || Math.min(this.ctx, m.ctx || this.ctx);
    const p = { ...LOAD_DEFAULTS, context: baseCtx, gpu_gib: Math.max(1, Math.floor(this.hw().vram - 1)) || 8, ram_gib: Math.max(4, Math.floor(this.hw().ram * 0.6)) || 16, ...saved };
    const runs = ((this.x().runtime || {}).runs || []).filter(r => r.state === "ready" || r.state === "loading");
    // переключение движка сохраняет порт и имя, чтобы узел и клиенты ходили по тому же адресу; новая модель берёт свободный порт
    if (m.run) { p.port = m.run.port; if (m.format !== "exl3") p.alias = m.run.model; }
    else while (runs.some(r => r.port === p.port) && p.port < 65535) p.port++;
    this.extraArgs = { ...(saved.extra || {}) };
    this.optionList = null;
    this.optionEngine = engine.id;
    const maxCtx = Math.min(Math.max(m.ctx || 0, p.context || 0) || 262144, 262144);
    const extraCount = Object.keys((ideal && ideal.extra) || {}).length;
    const presetBanner = ideal ? `<div class="ms-preset-banner">
      <div class="ms-preset-banner-h"><span><b>⚡ Идеальный пресет BlackFox</b>${presetItem && presetItem.recommended === engine.id ? ' <span class="badge ok">★ рекомендуемый движок</span>' : ""}${isCustom ? ' <span class="ms-chip">ваш профиль</span>' : ' <span class="ms-chip">применён</span>'}${extraCount ? ` <span class="ms-chip">+${extraCount} доп. флагов</span>` : ""}</span>
      <button type="button" class="btn sm ghost" id="msApplyIdealBtn" title="Заполнить все поля и доп. флаги идеального пресета для этого узла и движка">⚡ Сбросить к идеальному</button></div>
      ${presetItem && presetItem.note ? `<div class="small muted">${esc(presetItem.note)}</div>` : ""}
    </div>` : "";
    const bindIdealBtn = (clearStoreKey) => {
      const btn = $("msApplyIdealBtn");
      if (!btn || !ideal) return;
      btn.onclick = () => {
        if (clearStoreKey) { try { localStorage.removeItem("bf_models_" + clearStoreKey); } catch (e) {} }
        this.loadFields(m, engine, ideal);
        UI.toast("Применён идеальный пресет BlackFox для " + esc(engine.title), "ok", 2500);
      };
    };
    const ctx = `<div class="field"><div class="ms-lab"><label>Длина контекста, токенов ${m.ctx ? `<span class="muted small">(модель поддерживает до ${m.ctx.toLocaleString("ru-RU")})</span>` : ""}</label>${ParamHelp.button("context")}</div><div class="ms-range"><input type="range" min="512" max="${maxCtx}" step="512" value="${p.context}" oninput="this.nextElementSibling.value=this.value"><input type="number" data-p="context" min="512" max="262144" value="${p.context}" oninput="this.previousElementSibling.value=this.value"></div></div>`;
    if (engine.id === "lmstudio") {
      const lmsIdeal = ideal || {};
      const userLms = forcePreset ? {} : (this.store("lms:" + m.id) || {});
      const s = { ...lmsIdeal, ...userLms };
      const lmsCtx = s.context || p.context;
      const ctxHtml = `<div class="field"><div class="ms-lab"><label>Длина контекста, токенов ${m.ctx ? `<span class="muted small">(модель поддерживает до ${m.ctx.toLocaleString("ru-RU")})</span>` : ""}</label>${ParamHelp.button("context")}</div><div class="ms-range"><input type="range" min="512" max="${maxCtx}" step="512" value="${lmsCtx}" oninput="this.nextElementSibling.value=this.value"><input type="number" data-p="context" min="512" max="262144" value="${lmsCtx}" oninput="this.previousElementSibling.value=this.value"></div></div>`;
      const lab = (k, t) => `<div class="ms-lab"><label>${t}</label>${ParamHelp.button("lms." + k)}</div>`;
      const num = (k, t, ph) => `<div class="field">${lab(k, t)}<input type="number" data-p="${k}" min="0" value="${esc(s[k] ?? "")}" placeholder="${ph}"></div>`;
      box.innerHTML = presetBanner + ctxHtml + `<h5 class="ms-group">Выгрузка</h5><div class="ms-grid">
        <div class="field">${lab("gpu", "Доля слоёв на видеокарте")}<select data-p="gpu">${[["", "Авто"], ["max", "Максимум"], ["0.75", "75%"], ["0.5", "50%"], ["0.25", "25%"], ["off", "Только CPU"]].map(([v, t]) => `<option value="${v}" ${String(s.gpu ?? "") === v ? "selected" : ""}>${t}</option>`).join("")}</select></div>
        ${num("ttl", "Выгрузить после простоя, с", "не выгружать")}</div>
        <div class="ms-check-row"><label class="ms-check"><input type="checkbox" data-p="auto" ${s.auto ? "checked" : ""}> Пусть LM Studio сама подберёт контекст и размещение</label>${ParamHelp.button("lms.auto")}</div>
        <h5 class="ms-group">Скорость и API</h5><div class="ms-grid">${num("lparallel", "Параллельных запросов", "по умолчанию")}${num("draft_max", "Длина черновика (спекуляция)", "по умолчанию")}
        <div class="field">${lab("identifier", "Идентификатор в API")}<input type="text" data-p="identifier" value="${esc(s.identifier || "")}" placeholder="по умолчанию — имя модели"></div></div>
        <div class="ms-check-row"><label class="ms-check"><input type="checkbox" data-p="mtp" ${s.mtp ? "checked" : ""}> Спекулятивная генерация MTP</label>${ParamHelp.button("lms.mtp")}</div>
        <div class="small muted">Остальные параметры этой модели LM Studio берёт из своих настроек. Эти значения запоминаются в этом браузере.</div>`;
      bindIdealBtn("lms:" + m.id);
      return;
    }
    if (engine.id === "ollama") {
      const olIdeal = ideal || {};
      const userOl = forcePreset ? {} : (this.store("ollama:" + m.id) || {});
      const s = { ...olIdeal, ...userOl };
      const olCtx = s.context || p.context;
      const ctxHtml = `<div class="field"><div class="ms-lab"><label>Длина контекста, токенов ${m.ctx ? `<span class="muted small">(модель поддерживает до ${m.ctx.toLocaleString("ru-RU")})</span>` : ""}</label>${ParamHelp.button("context")}</div><div class="ms-range"><input type="range" min="512" max="${maxCtx}" step="512" value="${olCtx}" oninput="this.nextElementSibling.value=this.value"><input type="number" data-p="context" min="512" max="262144" value="${olCtx}" oninput="this.previousElementSibling.value=this.value"></div></div>`;
      const lab = (k, t) => `<div class="ms-lab"><label>${t}</label>${ParamHelp.button("ollama." + k) || ParamHelp.button("chat." + k)}</div>`;
      box.innerHTML = presetBanner + ctxHtml + `<div class="ms-grid">${OLLAMA_FIELDS.map(([k, t, hint]) => `<div class="field">${lab(k, t)}<input type="number" step="any" data-p="o_${k}" value="${esc(s["o_" + k] ?? "")}" placeholder="${hint || "по умолчанию"}"></div>`).join("")}
        <div class="field">${lab("use_mmap", "Читать веса с диска (mmap)")}<select data-p="o_use_mmap">${[["", "по умолчанию"], ["true", "да"], ["false", "нет"]].map(([v, t]) => `<option value="${v}" ${String(s.o_use_mmap ?? "") === v ? "selected" : ""}>${t}</option>`).join("")}</select></div>
        <div class="field">${lab("use_mlock", "Держать веса в ОЗУ (mlock)")}<select data-p="o_use_mlock">${[["", "по умолчанию"], ["true", "да"], ["false", "нет"]].map(([v, t]) => `<option value="${v}" ${String(s.o_use_mlock ?? "") === v ? "selected" : ""}>${t}</option>`).join("")}</select></div>
        <div class="field">${lab("keep_alive", "Держать модель в памяти")}<select data-p="keep_alive">${[["5m", "5 минут"], ["30m", "30 минут"], ["2h", "2 часа"], ["-1s", "всегда"]].map(([v, t]) => `<option value="${v}" ${(s.keep_alive || "30m") === v ? "selected" : ""}>${t}</option>`).join("")}</select></div></div>`;
      bindIdealBtn("ollama:" + m.id);
      return;
    }
    const has = (k) => engine.params.includes(k) || (k === "gpu_gib" && engine.id !== "exllamav3") || (k === "ram_gib" && engine.id !== "exllamav3");
    const cacheList = engine.id === "rustingstrata" ? CACHE_OPTS.rustingstrata : CACHE_OPTS.llama;
    const all = [...LOAD_FIELDS, ["gpu_gib", "Бюджет памяти видеокарты, ГиБ", "num", [0, 4096]], ["ram_gib", "Бюджет ОЗУ, ГиБ", "num", [0, 4096]]];
    const field = ([key, plain, kind, opt, hint]) => {
      if (!has(key)) return "";
      const tip = hint ? `<span class="muted small">${hint}</span>` : "";
      const label = ParamHelp.title(key, plain), q = ParamHelp.button(key);
      if (kind === "bool") return `<div class="ms-check-row"><label class="ms-check"><input type="checkbox" data-p="${key}" ${p[key] ? "checked" : ""}> ${label}</label>${q}</div>`;
      if (kind === "sel") { const list = opt === "cache" ? cacheList : opt; return `<div class="field"><div class="ms-lab"><label>${label}</label>${q}</div><select data-p="${key}">${list.map(v => `<option value="${v}" ${p[key] === v ? "selected" : ""}>${v ? ParamHelp.choice(v) : "по умолчанию"}</option>`).join("")}</select></div>`; }
      return `<div class="field"><div class="ms-lab"><label>${label} ${tip}</label>${q}</div><input type="${kind === "num" ? "number" : "text"}" step="any" data-p="${key}" value="${esc(p[key])}" ${kind === "num" ? `min="${opt[0]}" max="${opt[1]}"` : ""}></div>`;
    };
    const place = all.filter(f => PLACEMENT_FIELDS.includes(f[0]) && has(f[0])), rest = all.filter(f => !PLACEMENT_FIELDS.includes(f[0]) && has(f[0]));
    const extraPreview = Object.keys(this.extraArgs).length ? `<div class="ms-preset-flags">${Object.entries(this.extraArgs).map(([k, v]) => `<code class="ms-flag-pill" title="${esc(FLAG_NAMES[k] || k)}">${esc(k)}${v === true ? "" : " " + esc(v)}</code>`).join("")}</div>` : "";
    box.innerHTML = presetBanner + ctx + `
      ${place.length ? `<h5 class="ms-group">Выгрузка: видеокарта · ОЗУ · CPU · диск</h5><div class="ms-grid">${place.map(field).join("")}</div>` : '<div class="small muted">Размещение весов этот движок настраивает своими параметрами ниже.</div>'}
      ${rest.length ? `<h5 class="ms-group">Контекст, скорость, ответы</h5><div class="ms-grid">${rest.map(field).join("")}</div>` : ""}
      ${extraPreview}
      <details class="ms-adv" id="msAllOpts"><summary>Все параметры движка ${esc(engine.title)} <span class="ms-chip" id="msOptCount">${Object.keys(this.extraArgs).length ? "задано " + Object.keys(this.extraArgs).length : ""}</span></summary><div id="msOptions"></div></details>
      <details class="ms-adv"><summary>Сервер и путь к движку</summary><div class="ms-grid">
        <div class="field"><div class="ms-lab"><label>Порт сервера</label>${ParamHelp.button("port")}</div><input type="number" data-p="port" min="1024" max="65535" value="${p.port}"></div>
        <div class="field"><div class="ms-lab"><label>Имя модели в API</label>${ParamHelp.button("alias")}</div><input type="text" data-p="alias" value="${esc(p.alias)}" maxlength="80"></div>
        <div class="field wide"><div class="ms-lab"><label>Свой путь к движку <span class="muted small">(пусто — найденный: ${esc(engine.path || "нет")})</span></label>${ParamHelp.button("exe")}</div><input type="text" data-p="exe" value="${esc(p.exe)}"></div></div></details>
      <div class="ms-check-row"><label class="ms-check"><input type="checkbox" id="msRemember" ${saved.model_path ? "checked" : ""}> Запомнить настройки этой модели для ${esc(engine.title)}</label>${ParamHelp.button("remember")}</div>
      ${State.isSuperAdmin ? `<div class="ms-check-row"><label class="ms-check"><input type="checkbox" id="msAutoActivate" ${this.store("autoActivate") !== false ? "checked" : ""}> Переключить узел на ${esc(engine.title)} после загрузки (чтобы чат не уходил в LM Studio)</label></div>` : ""}
      <div class="row wrap">${State.isSuperAdmin ? '<button type="button" class="btn sm" id="msPlanBtn">📐 Рассчитать размещение и показать команду</button>' : '<span class="muted small">Запуск загрузчика доступен супер-админу.</span>'}
        ${engine.found ? "" : this.installNote(engine)}</div>`;
    bindIdealBtn("");
    const planBtn = $("msPlanBtn");
    if (planBtn) planBtn.onclick = () => this.plan(m);
    const details = $("msAllOpts");
    details.ontoggle = () => { if (details.open) this.loadOptions(engine); };
    const inst = box.querySelector('[data-a="install"]');
    if (inst) inst.onclick = () => this.install([inst.dataset.engine]);
  },
  async loadOptions(engine) {
    const box = $("msOptions");
    if (!box || this.optionList) return;
    if (!engine.found) { box.innerHTML = '<div class="muted small">Сначала установите движок: список параметров берётся из него самого.</div>'; return; }
    box.innerHTML = '<div class="active-banner"><div class="spinner"></div>Спрашиваю у движка его параметры…</div>';
    const key = this.node + ":" + engine.id;
    try {
      this.optionCache = this.optionCache || {};
      if (!this.optionCache[key]) {
        const res = (await api("/api/admin/exec", { node_key: this.node, action: "engine_options", args: { engine: engine.id } })).result || {};
        if (!res.ok) throw new Error(res.error || "узел не ответил — возможно, нужен свежий агент");
        this.optionCache[key] = res.output.options || [];
      }
    } catch (e) { box.innerHTML = `<div class="tel-hint">${esc(e.message)}</div>`; return; }
    await ParamHelp.loadFlags();
    if (this.optionEngine !== engine.id || !$("msOptions")) return;
    this.optionList = this.optionCache[key];
    box.innerHTML = `<div class="small muted">Это параметры именно установленной у узла версии. Заданное здесь добавляется к команде запуска и имеет приоритет над полями выше. Сетевые и файловые параметры скрыты. Что делает параметр — нажмите «?».</div>
      <input type="search" class="ms-input" id="msOptQ" placeholder="Поиск: память, кэш, gpu, moe…" aria-label="Поиск параметра">
      <label class="ms-check"><input type="checkbox" id="msOptSet"> только заданные мной</label>
      <div class="ms-tr" id="msOptTrRow"><button type="button" class="btn sm" id="msOptTr">🌐 Перевести описания видимых</button><select class="sm" aria-label="Чем переводить" id="msOptTrBy">${this.translators().map(([v, t]) => `<option value="${esc(v)}" ${v === this.store("translator") ? "selected" : ""}>${esc(t)}</option>`).join("")}</select><span class="small muted" id="msOptTrState"></span></div>
      <div id="msOptRows"></div>`;
    this.translated = this.translated || {};
    $("msOptQ").oninput = () => this.drawOptions();
    $("msOptSet").onchange = () => this.drawOptions();
    $("msOptTr").onclick = () => this.translateOptions();
    // переводить нужно только то, чего нет в словаре подсказок (например, после обновления движка)
    $("msOptTrRow").hidden = this.optionList.every(o => ParamHelp.entry("flag:" + o.flag) || !o.desc);
    const rows = $("msOptRows");
    rows.oninput = rows.onchange = (e) => {
      const el = e.target.closest("[data-flag]"); if (!el) return;
      const value = el.type === "checkbox" ? el.checked : el.value.trim();
      if (value === "" || value === false) delete this.extraArgs[el.dataset.flag]; else this.extraArgs[el.dataset.flag] = value;
      el.closest(".ms-opt").classList.toggle("set", el.dataset.flag in this.extraArgs);
      $("msOptCount").textContent = Object.keys(this.extraArgs).length ? "задано " + Object.keys(this.extraArgs).length : "";
    };
    this.drawOptions();
  },
  optionGroup(o) {
    const name = o.flag.slice(2);
    // черновая модель и n-gram — это про спекуляцию, даже когда в имени есть gpu или cache
    const g = /draft|spec|mtp|lookup|ngram-/.test(name) ? FLAG_GROUPS[2] : FLAG_GROUPS.find(([, re]) => re.test(name));
    return g ? g[0] : "Прочее";
  },
  drawOptions() {
    const box = $("msOptRows"); if (!box) return;
    const q = $("msOptQ").value.trim().toLowerCase(), only = $("msOptSet").checked;
    const name = (o) => FLAG_NAMES[o.flag] || ParamHelp.title("flag:" + o.flag);
    const shown = this.optionList.filter(o => (!only || o.flag in this.extraArgs) && (!q || [o.flag, o.desc, name(o), (ParamHelp.entry("flag:" + o.flag) || [])[1]].join(" ").toLowerCase().includes(q)));
    const control = (o) => {
      const v = this.extraArgs[o.flag], a = `data-flag="${esc(o.flag)}" aria-label="${esc(o.flag)}"`;
      if (!o.meta) return `<input type="checkbox" ${a} ${v === true ? "checked" : ""} title="включить">`;
      if (o.choices.length) return `<select ${a}><option value="">по умолчанию</option>${o.choices.map(c => `<option value="${esc(c)}" ${v === c ? "selected" : ""}>${esc(ParamHelp.choice(c))}</option>`).join("")}</select>`;
      return `<input type="text" ${a} value="${esc(v === true ? "" : v || "")}" placeholder="${esc(ParamHelp.hint(o.meta))}">`;
    };
    const names = [...FLAG_GROUPS.map(g => g[0]), "Прочее"];
    box.innerHTML = names.map((group, i) => {
      const list = shown.filter(o => this.optionGroup(o) === group);
      if (!list.length) return "";
      return `<details class="ms-optgroup" ${i === 0 || q || only ? "open" : ""}><summary>${group} <span class="muted small">${list.length}</span></summary>${list.map(o => `<div class="ms-opt ${o.flag in this.extraArgs ? "set" : ""}">
        <div class="ms-opt-h"><span>${name(o) ? `<b>${esc(name(o))}</b> ` : ""}<code>${esc(o.flag)}</code>${ParamHelp.button("flag:" + o.flag, true)}</span>${control(o)}</div>
        ${ParamHelp.entry("flag:" + o.flag) ? "" : `<div class="small muted ms-break">${esc(this.translated[o.desc] || o.desc)}</div>`}</div>`).join("")}</details>`;
    }).join("") || '<div class="muted small">Ничего не найдено.</div>';
  },
  async translateOptions() {
    const engine = $("msOptTrBy").value, state = $("msOptTrState");
    if (!engine) { state.textContent = "Нечем переводить: загрузите модель или включите Sky."; return; }
    const visible = [...document.querySelectorAll("#msOptRows details[open] .ms-opt code")].map(c => c.textContent);
    const todo = this.optionList.filter(o => visible.includes(o.flag) && o.desc && !this.translated[o.desc]).slice(0, 60);
    $("msOptTr").disabled = true;
    try {
      for (let i = 0; i < todo.length; i += 12) {
        state.textContent = `Перевожу ${i + 1}–${Math.min(i + 12, todo.length)} из ${todo.length}…`;
        const part = todo.slice(i, i + 12);
        const r = await api("/api/translate", { engine, text: part.map((o, n) => `[${n + 1}] ${o.desc.slice(0, 300)}`).join("\n") });
        r.text.split(/\n(?=\[\d+\])/).forEach(line => { const m = /^\[(\d+)\]\s*([\s\S]*)$/.exec(line.trim()); if (m && part[m[1] - 1]) this.translated[part[m[1] - 1].desc] = m[2].trim(); });
        if (!$("msOptRows")) return;
        this.drawOptions();
      }
      state.textContent = todo.length ? "Готово" : "Всё видимое уже переведено";
    } catch (e) { state.textContent = e.message; }
    finally { if ($("msOptTr")) $("msOptTr").disabled = false; }
  },
  loadValues() {
    const out = {};
    $("msLoadFields").querySelectorAll("[data-p]").forEach(i => { out[i.dataset.p] = i.type === "checkbox" ? i.checked : i.type === "number" ? (i.value === "" ? null : Number(i.value)) : i.value.trim(); });
    return out;
  },
  profileFor(m) {
    const v = this.loadValues(), engine = $("msEngine").value, out = { engine, model_path: m.path };
    Object.keys(LOAD_DEFAULTS).forEach(k => { if (k !== "engine" && v[k] !== undefined && v[k] !== null) out[k] = v[k]; });
    const extra = {};
    Object.entries(this.extraArgs || {}).forEach(([k, val]) => { extra[k] = val === true ? true : String(val); });
    if (Object.keys(extra).length) out.extra = extra;
    return out;
  },
  async saveProfiles(m, profile) {
    for (const name of [this.profileName(m, profile.engine), m.id]) {
      const r = await api("/api/models/runtime", { action: "save", node_key: this.node, name, profile });
      this.x().profiles = r.profiles || this.x().profiles;
      if (r.saved_keys) this.x().savedKeys = r.saved_keys;
    }
  },
  /* Параметры службы Ollama из окна загрузки: пустые не передаются. */
  ollamaArgs(m, v) {
    this.store("ollama:" + m.id, v);
    const options = {};
    Object.entries(v).forEach(([k, val]) => { if (k.startsWith("o_") && val !== "" && val !== null) options[k.slice(2)] = val; });
    return { model: m.id, ctx: v.context || undefined, keep_alive: v.keep_alive, options };
  },

  // ---------- раздел «Пресеты»: идеальные настройки запуска по узлам и движкам ----------
  renderPresets(page) {
    if (!page) return;
    const ex = this.x();
    const cat = ex.presetCatalog;
    if (!cat) {
      if (!ex.presetLoaded) {
        if (!ex.presetLoading && this.node) this.loadPresetsFor(this.node);
        page.innerHTML = '<div class="ms-scroll"><div class="active-banner"><div class="spinner"></div>Загрузка пресетов узла…</div></div>';
        return;
      }
      page.innerHTML = `<div class="ms-scroll"><div class="ms-pad ms-stack"><div class="tel-hint">${esc(ex.presetError || "Каталог пресетов не найден.")}</div><div>${this.btn("refresh", "↻ Повторить загрузку", {}, "primary")}</div></div></div>`;
      return;
    }
    const items = cat.items || [];
    const totalConfigs = items.reduce((s, it) => s + Object.keys(it.engines || {}).length, 0);
    const allEngines = ["questwend", "rustingstrata", "ik_llama", "llamacpp", "exllamav3", "lmstudio", "ollama"]
      .filter(e => items.some(it => it.engines && it.engines[e]));
    page.innerHTML = `<div class="ms-scroll"><div class="ms-presets-wrap">
      <div class="ms-presets-hero">
        <div>
          <div class="ms-presets-eyebrow">⚡ ИДЕАЛЬНЫЕ ПРЕСЕТЫ ЗАПУСКА · ${esc(this.nodeCfg().name || this.node)}</div>
          <h3>${esc(cat.hardware || this.node)}</h3>
          <div class="small muted">Откалибровано под этот узел: бюджет GPU ${esc(cat.gpu_gib)} ГиБ · ОЗУ ${esc(cat.ram_gib)} ГиБ · CPU ${esc(cat.threads)} потоков · <b>${items.length}</b> моделей · <b>${totalConfigs}</b> конфигураций движков.</div>
        </div>
        <div class="row wrap">
          ${this.btn("presetFeatured", this.presetOnlyFeatured ? "★ Показаны флагманы" : "★ Флагманы (Qwen4 / основные)", {}, this.presetOnlyFeatured ? "primary" : "")}
        </div>
      </div>
      <div class="ms-presets-bar">
        <input type="search" id="msPresetQ" class="ms-input grow" placeholder="Поиск: Qwen4, Qwen3.6, Gemma, Coder, Vision…" value="${esc(this.presetQ)}" data-i="presetQ" aria-label="Поиск пресетов">
        <div class="ms-presets-pills">
          ${this.btn("presetEngine", "Все движки", { engine: "" }, !this.presetEngine ? "primary" : "ghost")}
          ${allEngines.map(e => this.btn("presetEngine", ENGINE_NAMES[e] || e, { engine: e }, this.presetEngine === e ? "primary" : "ghost")).join("")}
        </div>
      </div>
      <div id="msPresetList"></div>
      ${this.renderChatPresetsSection()}
    </div></div>`;
    this.renderPresetList();
  },
  presetSummaryChips(eng, prof) {
    const chips = [];
    if (prof.context) chips.push(`контекст ${Number(prof.context).toLocaleString("ru-RU")}`);
    if (eng === "lmstudio") {
      chips.push(`GPU: ${prof.gpu || "Авто"}`);
      if (prof.ttl) chips.push(`TTL ${prof.ttl}с`);
      if (prof.mtp) chips.push(`MTP draft=${prof.draft_max || 2}`);
      if (prof.identifier) chips.push(`id: ${prof.identifier}`);
      return chips;
    }
    if (eng === "ollama") {
      if (prof.o_num_gpu !== undefined && prof.o_num_gpu !== "") chips.push(`num_gpu ${prof.o_num_gpu}`);
      if (prof.o_num_thread) chips.push(`${prof.o_num_thread} потоков`);
      if (prof.o_num_batch) chips.push(`batch ${prof.o_num_batch}`);
      if (prof.keep_alive) chips.push(`keep_alive ${prof.keep_alive}`);
      if (prof.o_temperature !== "" && prof.o_temperature !== undefined) chips.push(`temp ${prof.o_temperature}`);
      return chips;
    }
    if (prof.gpu_gib) chips.push(`GPU ${prof.gpu_gib} ГиБ`);
    if (prof.ram_gib) chips.push(`RAM ${prof.ram_gib} ГиБ`);
    if (prof.gpu_layers !== undefined && prof.gpu_layers !== -1) chips.push(`слои GPU ${prof.gpu_layers}`);
    if (prof.cache_type_k) chips.push(`KV ${prof.cache_type_k}${prof.cache_type_v && prof.cache_type_v !== prof.cache_type_k ? "/" + prof.cache_type_v : ""}`);
    if (prof.flash_attn) chips.push(`FA ${prof.flash_attn}`);
    if (prof.experts) chips.push(`эксперты: ${prof.experts}`);
    if (prof.cpu_experts) chips.push(`CPU-MoE${prof.moe_cache_mib ? ` + кэш ${prof.moe_cache_mib} МиБ` : ""}`);
    if (prof.threads) chips.push(`${prof.threads} пот.`);
    if (prof.batch) chips.push(`batch ${prof.batch}/${prof.ubatch || 512}`);
    if (prof.mtp) chips.push(`MTP ×${prof.draft_tokens || 2}`);
    if (prof.reasoning) chips.push(`Think: ${prof.reasoning}`);
    if (prof.vram_margin_mib) chips.push(`запас ${prof.vram_margin_mib} МиБ`);
    if (prof.mmproj) chips.push(`mmproj ✓`);
    return chips;
  },
  presetInstalledSet() {
    const set = new Set();
    (((this.x().runtime || {}).engines) || []).forEach(e => { if (e.found) set.add(e.id); });
    if ((this.cat().lms || {}).path) set.add("lmstudio");
    if ((this.x().ollama || {}).running || (this.x().ollama || {}).installed) set.add("ollama");
    return set;
  },
  presetLocalMatch(item) {
    const norm = (s) => String(s || "").trim().toLowerCase().replace(/\\/g, "/");
    const ids = new Set([norm(item.id), ...(item.aliases || []).map(norm)]);
    const ipath = norm(item.path);
    const list = this.models();
    return list.find(m => ids.has(norm(m.id)) || ids.has(norm(m.name)))
      || (ipath && list.find(m => m.path && norm(m.path) === ipath))
      || null;
  },
  renderPresetList() {
    const box = $("msPresetList"); if (!box) return;
    const cat = this.x().presetCatalog; if (!cat) return;
    const q = (this.presetQ || "").trim().toLowerCase();
    const engFilter = this.presetEngine;
    const installed = this.presetInstalledSet();
    const items = (cat.items || []).filter(it => {
      if (this.presetOnlyFeatured && !it.featured) return false;
      if (engFilter && !(it.engines && it.engines[engFilter])) return false;
      if (q) {
        const hay = [it.id, it.title, it.arch, it.note, it.path, ...(it.aliases || []), ...Object.keys(it.engines || {})].join(" ").toLowerCase();
        if (!hay.includes(q)) return false;
      }
      return true;
    });
    if (!items.length) {
      box.innerHTML = this.empty("⚡", "По этому фильтру пресетов не найдено.");
      return;
    }
    box.innerHTML = `<div class="ms-presets-grid">${items.map(it => {
      const engIds = Object.keys(it.engines || {});
      const chosen = (engFilter && it.engines[engFilter] ? engFilter : this.presetTab[it.id]) || it.recommended || engIds[0];
      const prof = (it.engines || {})[chosen] || {};
      const extraEntries = Object.entries(prof.extra || {});
      const local = this.presetLocalMatch(it);
      const badges = [
        it.featured && '<span class="badge ok">★ Флагман</span>',
        it.arch && `<span class="ms-chip arch">${esc(it.arch)}</span>`,
        it.size_gb ? `<span class="ms-chip">${esc(it.size_gb)} ГБ</span>` : "",
        it.moe && '<span class="ms-tag moe">🧩 MoE</span>',
        it.ple && '<span class="ms-chip">PLE / n-gram</span>',
        it.mtp && '<span class="ms-chip">🚀 MTP</span>',
        it.reasoning && '<span class="ms-tag reasoning">🧠 Think</span>',
        it.vision && '<span class="ms-tag vision">👁 Vision</span>',
        it.coder && '<span class="ms-tag coder">💻 Код</span>',
        it.embedding && '<span class="ms-tag embedding">📎 Embed</span>',
        local ? '<span class="ms-chip">✓ на узле</span>' : '<span class="ms-chip muted">шаблон узла</span>',
      ].filter(Boolean).join("");
      const tabs = engIds.map(eid => {
        const isRec = eid === it.recommended, isAct = eid === chosen, isInst = installed.has(eid);
        return `<button type="button" class="ms-ptab ${isAct ? "on" : ""} ${isInst ? "" : "off"}" data-a="presetTab" data-pid="${esc(it.id)}" data-engine="${esc(eid)}" title="${esc((ENGINE_NAMES[eid] || eid) + (isRec ? " — рекомендуемый" : "") + (isInst ? " (установлен)" : " (не найден на узле)"))}">${isInst ? '<span class="ms-dot"></span>' : ""}${esc(ENGINE_NAMES[eid] || eid)}${isRec ? " ★" : ""}</button>`;
      }).join("");
      const mainChips = this.presetSummaryChips(chosen, prof).map(c => `<span class="ms-chip">${esc(c)}</span>`).join("");
      const extraHtml = extraEntries.length
        ? `<div class="ms-preset-extra"><div class="small muted">Дополнительные флаги <b>${esc(ENGINE_NAMES[chosen] || chosen)}</b> (${extraEntries.length}):</div><div class="ms-preset-flags">${extraEntries.map(([k, v]) => `<code class="ms-flag-pill" title="${esc(FLAG_NAMES[k] || k)}">${esc(k)}${v === true ? "" : " " + esc(v)}</code>`).join("")}</div></div>`
        : "";
      return `<article class="ms-card ms-preset-card ${it.featured ? "featured" : ""}">
        <div class="ms-preset-head">
          <div>
            <h4>${esc(it.title)}</h4>
            <div class="mono small muted ms-break">${esc(it.id)}${it.aliases && it.aliases.length ? " · " + esc(it.aliases.join(", ")) : ""}</div>
          </div>
        </div>
        <div class="row wrap">${badges}</div>
        ${it.note ? `<div class="small muted ms-preset-note">${esc(it.note)}</div>` : ""}
        <div class="ms-ptabs" role="tablist">${tabs}</div>
        <div class="ms-preset-body">
          <div class="row wrap">${mainChips}</div>
          ${prof.model_path ? `<div class="small muted mono ms-break">Файл: ${esc(prof.model_path)}</div>` : ""}
          ${extraHtml}
          <div class="ms-preset-acts row wrap">
            ${this.btn("presetLoad", "▶ Загрузить в " + (ENGINE_NAMES[chosen] || chosen), { pid: it.id, engine: chosen }, "primary")}
            ${it.chat_preset ? this.btn("presetApplyChat", "💬 Чат-пресет", { preset: it.chat_preset, pid: it.id }, "", "Применить сэмплинг: " + it.chat_preset) : ""}
            ${this.btn("presetCopyJson", "📋 JSON", { pid: it.id, engine: chosen }, "ghost", "Скопировать JSON-профиль пресета")}
          </div>
        </div>
      </article>`;
    }).join("")}</div>`;
  },
  renderChatPresetsSection() {
    const presets = this.x().chatPresets || {};
    const names = Object.keys(presets);
    if (!names.length) return "";
    return `<details class="ms-adv ms-chat-presets-box"><summary>💬 Готовые чат-пресеты сэмплинга (${names.length}) — доступны также в разделе «Чат → Пресет»</summary>
      <div class="ms-presets-grid">${names.map(name => {
        const p = presets[name] || {};
        const params = [
          p.temperature !== undefined && `temp ${p.temperature}`,
          p.top_k !== "" && p.top_k !== undefined && `top_k ${p.top_k}`,
          p.top_p !== "" && p.top_p !== undefined && `top_p ${p.top_p}`,
          p.min_p !== "" && p.min_p !== undefined && `min_p ${p.min_p}`,
          p.repeat_penalty !== "" && p.repeat_penalty !== undefined && `repeat ${p.repeat_penalty}`,
          p.presence_penalty !== "" && p.presence_penalty !== undefined && `presence ${p.presence_penalty}`,
          p.max_tokens && `max ${p.max_tokens}`,
        ].filter(Boolean);
        return `<div class="ms-card"><div class="row wrap"><b>${esc(name)}</b><span class="grow"></span>${this.btn("presetApplyChat", "Применить в чат", { preset: name, pid: "" }, "primary")}</div>
          <div class="row wrap">${params.map(x => `<span class="ms-chip">${esc(x)}</span>`).join("")}</div>
          ${p.system ? `<div class="small muted">${esc(p.system)}</div>` : ""}</div>`;
      }).join("")}</div></details>`;
  },
  openPresetLoader(pid, engineId) {
    const item = this.presetCatalogItems().find(it => it.id === pid);
    if (!item || !item.engines || !item.engines[engineId]) return;
    const prof = item.engines[engineId];
    const local = this.presetLocalMatch(item);
    const synthetic = {
      uid: "preset|" + item.id,
      id: item.id,
      name: item.title,
      path: prof.model_path || item.path || "",
      format: engineId === "exllamav3" ? "exl3" : "gguf",
      arch: item.arch || "",
      ctx: prof.context || 32768,
      source: engineId === "ollama" ? "ollama" : engineId === "lmstudio" ? "lmstudio" : "disk",
    };
    const target = (local && engineId !== "exllamav3" && (engineId === "lmstudio" ? local.source === "lmstudio" : engineId === "ollama" ? local.source === "ollama" : !!local.path)) ? local : synthetic;
    const engines = this.enginesFor(target);
    if (!engines.some(e => e.id === engineId)) {
      UI.info("Пресет: " + item.title + " (" + (ENGINE_NAMES[engineId] || engineId) + ")",
        `<div class="ms-stack"><div class="tel-hint">Узел <b>${esc(this.nodeCfg().name || this.node)}</b> сейчас оффлайн или движок <b>${esc(ENGINE_NAMES[engineId] || engineId)}</b> недоступен для этого типа модели. Профиль уже сохранён на хабе и применится автоматически, когда узел выйдет в сеть.</div>
        <pre class="ms-code">${esc(JSON.stringify(prof, null, 2))}</pre></div>`, true);
      return;
    }
    this.loadDialogForModel(target, engineId, prof);
  },
  applyChatPreset(presetName, pid) {
    const preset = (this.x().chatPresets || {})[presetName];
    if (!preset) return;
    const chat = this.currentChat();
    chat.params = { ...CHAT_DEFAULTS, ...preset };
    if (pid) {
      const item = this.presetCatalogItems().find(it => it.id === pid);
      const local = item && this.presetLocalMatch(item);
      if (local && local.source !== "disk") chat.model = local.run ? local.run.model : local.id;
    }
    this.putChat(chat);
    UI.toast("Чат-пресет применён: " + esc(presetName), "ok", 3500);
    this.setView("chat");
    const sel = document.querySelector('[data-c="preset"]');
    if (sel) sel.value = presetName;
  },
  copyPresetJson(pid, engineId) {
    const item = this.presetCatalogItems().find(it => it.id === pid);
    const prof = item && item.engines && item.engines[engineId];
    if (!prof) return;
    this.copy(JSON.stringify(prof, null, 2));
  },
});
