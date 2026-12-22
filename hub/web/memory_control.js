"use strict";

// BFCTL/1 в интерфейсе (docs/MEMORY_SWITCHING.md): профиль памяти ветки чата и его смена по стадиям,
// прерванный ответ и состав памяти запроса в карточке, профили, умолчание узла, отчёты сжатия, сверка действий.
// Строки сервера — только через esc() или textContent. Обработчики — только addEventListener, в разметке их нет.
// Сервер без /api/control (404) — ничего не показываем; функция выключена — только короткая пометка.
const MemoryControl = {
  OFF_NOTE: "Управление памятью выключено (включает супер-админ в настройках)",
  KINDS: {project: "Проект", private: "Только личная", shared: "Общая", shared_readonly: "Общая, только чтение",
    mixed: "Смешанная", temporary: "Временная", none: "Без памяти"},
  POLICIES: {quality_first: "Сначала качество", strict_budget: "Строгий бюджет", preserve_full_context: "Сохранить полный контекст",
    prefer_speed: "Приоритет скорости", off: "Без сжатия"},
  STAGES: [["accepted", "Запрос принят"], ["committed", "Коммит выполнен"], ["active", "Новый профиль активен"]],
  TERMINAL: ["active", "failed", "paused"],
  EXTENSIONS: [["context.plan", "План контекста"], ["inference.capabilities.get", "Возможности движка"], ["kv.status", "Каталог KV"], ["inspector.status", "Инспектор"]],
  state: null, stateAt: 0, statePending: null, profiles: null, profilesAt: 0,
  // gen — поколение ветки: ответ для прежней ветки панель не трогает; bindSeq и opSeq — то же для запросов внутри ветки.
  gen: 0, bindSeq: 0, opSeq: 0, thread: null, binding: null, loaded: false, switching: false, observed: "",
  pollDelay: 600, pollLimit: 400, box: null,

  call(op, body, quiet) { return api("/api/control", Object.assign({}, body || {}, {op}), quiet ? {noAuthRetry: true} : undefined); },
  sleep(ms) { return new Promise(resolve => setTimeout(resolve, ms)); },
  requestId() {
    try { if (crypto.randomUUID) return crypto.randomUUID(); } catch (e) {}
    return Date.now().toString(36) + "-" + Math.random().toString(36).slice(2, 12);
  },
  // null — сервер без BFCTL или ошибка; {enabled:false} — выключено; {enabled:true} — работает.
  async status(force) {
    if (!force && this.stateAt && Date.now() - this.stateAt < 30000) return this.state;
    if (!force && this.statePending) return this.statePending;
    const pending = (async () => {
      let s = null;
      try { s = await this.call("status", {}, true); } catch (e) { s = null; }
      this.state = s && typeof s.enabled === "boolean" ? s : null;
      this.stateAt = Date.now();
      if (!this.state?.enabled) this.profiles = null;
      return this.state;
    })();
    this.statePending = pending;
    try { return await pending; } finally { if (this.statePending === pending) this.statePending = null; }
  },
  on() { return this.state?.enabled === true; },
  async loadProfiles(force) {
    if (!force && this.profiles && Date.now() - this.profilesAt < 30000) return this.profiles;
    const r = await this.call("memory.profiles.list", {}, true);
    this.profiles = Array.isArray(r.profiles) ? r.profiles : [];
    this.profilesAt = Date.now();
    return this.profiles;
  },
  profile(id) { return (this.profiles || []).find(p => p.id === id) || null; },
  profileName(id) { const p = this.profile(id); return p ? String(p.name || p.id) : String(id || "—"); },
  policy(p) { return this.POLICIES[p?.compression_policy] || String(p?.compression_policy || "по умолчанию хаба"); },
  quality(q) { return q === "measured" ? "точно" : q === "estimated" ? "оценка" : "нет данных"; },
  pct(x) { return Number.isFinite(x) ? (x * 100).toFixed(1) + "%" : "—"; },
  num(x) { return Number.isFinite(x) ? String(x) : "—"; },
  when(sec) { return Number.isFinite(sec) ? new Date(sec * 1000).toLocaleString() : "—"; },
  space(n) {
    const project = String(n?.project || "");
    return (n?.scope === "hub" ? "общая" : "личная") + (project.startsWith("tmp:") ? " · временная" : project && project !== "*" ? " · " + project : "");
  },
  access(p) {
    const r = Array.isArray(p.readable) ? p.readable : [];
    return `читает: ${r.length ? r.map(n => this.space(n)).join(", ") : "ничего"}; пишет: ${p.writable ? this.space(p.writable) : "никуда"}`;
  },

  // ---- заголовок чата: бейдж профиля и панель переключения
  mountChat() {
    if (this.box) return this.box;
    const box = $("chatMemory");
    if (!box) return null;
    box.innerHTML = `<span class="badge mc-badge" data-mc-badge></span>
      <button type="button" class="btn sm" data-mc="toggle" aria-haspopup="dialog" aria-expanded="false" title="Сменить профиль памяти ветки">⇄<span class="bl"> Память</span></button>
      <div class="popover mc-pop" data-mc-pop role="dialog" aria-label="Профиль памяти ветки">
        <b>Профиль памяти ветки</b>
        <label class="mc-field">Новый профиль<select data-mc-profile></select></label>
        <p class="muted small" data-mc-policy></p>
        <label class="mc-field">Когда<select data-mc-apply><option value="after_step">после текущего шага</option><option value="interrupt_restart">остановить и переключить</option></select></label>
        <label class="mc-field">Перенос<select data-mc-carry><option value="none">ничего не переносить</option><option value="history">перенести историю беседы</option></select></label>
        <p class="muted small">Без переноса прежние ответы модели в новый контекст не попадут. Ваши сообщения останутся.</p>
        <button type="button" class="btn sm primary" data-mc="switch">Переключить</button>
        <ol class="mc-stages" data-mc-stages></ol>
        <p class="small" data-mc-status role="status" aria-live="polite"></p>
      </div>`;
    box.addEventListener("click", e => {
      const b = e.target.closest("[data-mc]");
      if (!b) return;
      if (b.dataset.mc === "toggle") this.toggle();
      else if (b.dataset.mc === "switch") this.requestSwitch();
    });
    box.querySelector("[data-mc-profile]").addEventListener("change", () => this.renderPolicy());
    this.box = box;
    return box;
  },
  el(sel) { return this.box ? this.box.querySelector(sel) : null; },
  say(text, kind) {
    const el = this.el("[data-mc-status]");
    if (!el) return;
    el.textContent = text || "";
    ["ok", "warn", "err"].forEach(k => el.classList.toggle("mc-" + k, k === kind));
  },
  lock(on) {
    const b = this.el('[data-mc="switch"]'), s = this.el("[data-mc-profile]");
    if (b) b.disabled = !!on;
    if (s) s.disabled = !!on;
  },
  closePop() {
    const p = this.el("[data-mc-pop]"), t = this.el('[data-mc="toggle"]');
    if (p) p.classList.remove("open");
    if (t) t.setAttribute("aria-expanded", "false");
  },
  resetPanel() {
    if (!this.box) return;
    this.el("[data-mc-stages]").innerHTML = "";
    this.say("");
    this.lock(false);
    this.closePop();
  },
  hide() { const b = $("chatMemory"); if (b) b.hidden = true; this.closePop(); },
  async chat(t) {
    const id = t && t.id && t.is_owner !== false ? t.id : null;   // привязка принадлежит владельцу ветки
    if (id !== this.thread) {
      this.gen++; this.thread = id; this.binding = null; this.loaded = false; this.switching = false; this.observed = "";
      this.resetPanel();
    }
    if (!id) { this.hide(); return; }
    const g = this.gen;
    const s = await this.status();
    if (g !== this.gen) return;
    if (!s?.enabled || !this.mountChat()) { this.hide(); return; }
    await this.refreshBinding();
  },
  async refreshBinding() {
    const g = this.gen, seq = ++this.bindSeq, thread = this.thread;
    if (!thread) return;
    try {
      const [r] = await Promise.all([this.call("memory.bindings.get", {session_id: thread, agent_id: "chat"}, true), this.loadProfiles().catch(() => null)]);
      if (g !== this.gen || seq !== this.bindSeq) return;
      this.binding = r && r.binding ? r.binding : null;
      this.loaded = true;
      $("chatMemory").hidden = false;
      this.renderBadge();
      if (this.el("[data-mc-pop]")?.classList.contains("open") && !this.switching) this.renderProfiles();
    } catch (e) {
      if (g !== this.gen || seq !== this.bindSeq) return;
      this.binding = null; this.loaded = false; this.hide();    // чужая ветка, выключено или ошибка — без управления
    }
  },
  renderBadge() {
    const badge = this.el("[data-mc-badge]");
    if (!badge) return;
    const b = this.binding;
    if (!b) {
      badge.textContent = "◈ профиль по умолчанию";
      badge.title = "Профиль закрепится за веткой с первым запросом модели";
      badge.classList.remove("warn");
      return;
    }
    const paused = b.state === "paused";
    badge.textContent = `◈ ${this.profileName(b.profile_id)} · эпоха ${Number(b.epoch) || 0}${paused ? " · пауза" : b.state === "quiescing" ? " · переключается" : ""}`;
    badge.title = "Профиль памяти этой ветки. Эпоха растёт с каждым переключением.";
    badge.classList.toggle("warn", paused);
    if (paused && !this.switching) this.say("Сессия на паузе: выберите профиль заново", "warn");
  },
  async toggle() {
    const pop = this.el("[data-mc-pop]");
    if (!pop) return;
    if (pop.classList.contains("open")) { this.closePop(); return; }
    document.querySelectorAll(".popover.open").forEach(x => x.classList.remove("open"));
    pop.classList.add("open");
    this.el('[data-mc="toggle"]').setAttribute("aria-expanded", "true");
    const g = this.gen;
    try { await this.loadProfiles(true); } catch (e) { if (g === this.gen) this.say("Профили недоступны: " + (e.message || "ошибка запроса"), "err"); return; }
    if (g === this.gen && !this.switching) this.renderProfiles();
  },
  renderProfiles() {
    const sel = this.el("[data-mc-profile]");
    if (!sel) return;
    const cur = this.binding?.profile_id;
    sel.innerHTML = (this.profiles || []).map(p => `<option value="${esc(p.id)}"${p.id === cur ? " selected" : ""}>${esc(p.name || p.id)}${p.id === cur ? " (сейчас)" : ""}</option>`).join("");
    this.renderPolicy();
  },
  renderPolicy() {
    const el = this.el("[data-mc-policy]");
    if (!el) return;
    const p = this.profile(this.el("[data-mc-profile]")?.value);
    el.textContent = p ? `${this.KINDS[p.kind] || p.kind} · сжатие истории: ${this.policy(p)}` : "";
  },
  async requestSwitch() {
    const thread = this.thread, g = this.gen;
    if (!thread || this.switching) return;
    if (!this.loaded) { this.say("Профиль ветки ещё загружается. Повторите через секунду.", "warn"); return; }
    const pid = this.el("[data-mc-profile]")?.value;
    if (!pid) { this.say("Выберите профиль", "warn"); return; }
    const s = ++this.opSeq, live = () => g === this.gen && s === this.opSeq && thread === this.thread;
    const apply = this.el("[data-mc-apply]")?.value === "interrupt_restart" ? "interrupt_restart" : "after_step";
    const history = this.el("[data-mc-carry]")?.value === "history";
    const epoch = Number.isInteger(this.binding?.epoch) && this.binding.epoch > 0 ? this.binding.epoch : 1;
    const request = {request_id: this.requestId(), node_id: "*", agent_id: "chat", session_id: thread, expected_epoch: epoch,
      target_profile: {id: pid}, operation: "replace", apply, carry_over: history ? {mode: "allowlist", sources: [], history: true} : {mode: "none"}};
    this.switching = true;
    this.lock(true);
    this.el("[data-mc-stages]").innerHTML = "";
    this.say("Отправляем запрос…");
    try {
      let op = (await this.call("memory.bindings.switch", {request})).operation;
      if (!op && live()) { this.say("Сервер не вернул операцию переключения", "err"); return; }
      for (let i = 0; live() && op && !this.TERMINAL.includes(op.stage); i++) {
        this.renderOp(op);
        if (i >= this.pollLimit) { this.say("Сервер долго не подтверждает переключение. Проверьте позже по бейджу ветки.", "warn"); return; }
        await this.sleep(Math.min(2000, this.pollDelay + i * 100));
        if (!live()) return;
        op = (await this.call("memory.switches.get", {id: op.id}, true)).operation;
      }
      if (!live() || !op) return;
      this.renderOp(op);
      await this.refreshBinding();
    } catch (e) {
      if (live()) this.say("Не удалось переключить: " + (e.message || "ошибка запроса"), "err");
    } finally {
      if (live()) { this.switching = false; this.lock(false); }
    }
  },
  renderOp(op) {
    const reached = {accepted: 1, committed: 2, paused: 2, active: 3}[op.stage] || 1;
    const waiting = !this.TERMINAL.includes(op.stage);
    this.el("[data-mc-stages]").innerHTML = this.STAGES.slice(0, reached).map(([, label]) => `<li class="done">${label}</li>`).join("") +
      (waiting ? '<li class="wait">ждём следующую стадию…</li>' : "");
    if (op.stage === "active") this.say(`Готово: эпоха ${Number(op.committed_epoch) || "—"}. Следующий ответ модели пойдёт с новым профилем.`, "ok");
    else if (op.stage === "failed") this.say("Не удалось: " + String(op.error || "сервер не объяснил причину"), "err");
    else if (op.stage === "paused") this.say("Сессия на паузе: выберите профиль заново", "warn");
    else this.say(op.stage === "committed" ? "Включаем новый профиль…" : "Ждём коммита…");
  },
  // Новая эпоха в сообщениях ветки (переключили в другой вкладке) — обновить бейдж один раз на эпоху.
  observe(t) {
    if (!this.on() || !t || t.id !== this.thread || this.switching) return;
    let epoch = 0;
    for (const m of t.messages || []) if (Number.isInteger(m.memory_epoch) && m.memory_epoch > epoch) epoch = m.memory_epoch;
    const key = t.id + ":" + epoch;
    if (!epoch || key === this.observed || (this.binding && this.binding.epoch >= epoch)) return;
    this.observed = key;
    this.refreshBinding();
  },

  // ---- карточка ответа: прерванный ответ и состав памяти запроса
  sig(m) {
    const x = m.resources?.manifest, h = x?.history_compression, p = m.interrupted_previous;
    return JSON.stringify([m.memory_epoch ?? null, m.memory_profile ?? null, m.interrupted ? 1 : 0,
      p ? [p.epoch ?? null, String(p.content || "").length, p.reason || ""] : null,
      x ? [x.epoch ?? null, x.profile_id ?? null, (x.memory_included || []).length, (x.memory_omitted || []).length, x.history_dropped_by_barrier ?? null, x.token_quality || "",
        h ? [h.accepted, h.context_reduction, h.token_quality, h.baseline_tokens, h.compressed_tokens, h.rejection_reason] : null] : null]);
  },
  messageHtml(m, part) {
    if (part === "interrupted") {
      let out = "";
      const p = m.interrupted_previous;
      if (p && typeof p === "object") {
        const why = p.reason === "memory_switch" ? "переключение памяти" : String(p.reason || "остановка");
        out += `<details class="mc-interrupted" data-k="mi"><summary>Прерванный ответ (эпоха ${esc(p.epoch ?? "—")}, ${esc(why)})</summary><div class="mc-prev">${esc(p.content || "") || '<span class="muted">текста ещё не было</span>'}</div></details>`;
      }
      if (m.interrupted && m.status !== "streaming") out += '<p class="muted small mc-note">Ответ остановлен: память ветки переключена.</p>';
      return out;
    }
    const x = m.resources?.manifest;
    return x && typeof x === "object" ? this.manifestHtml(x) : "";
  },
  manifestHtml(x) {
    const inc = Array.isArray(x.memory_included) ? x.memory_included : [], omit = Array.isArray(x.memory_omitted) ? x.memory_omitted : [];
    const h = x.history_compression && typeof x.history_compression === "object" ? x.history_compression : null;
    const ref = r => `${r.id}@${r.rev ?? "?"}`;
    const list = (a, f) => a.slice(0, 12).map(f).join(", ") + (a.length > 12 ? ` и ещё ${a.length - 12}` : "");
    const tokens = h && Number.isFinite(h.baseline_tokens) && Number.isFinite(h.compressed_tokens) ? ` (${h.baseline_tokens} → ${h.compressed_tokens} ток.)` : "";
    const compression = !h ? "не применялось"
      : h.accepted ? `принято · сокращение ${this.pct(h.context_reduction)}${tokens} · ${this.quality(h.token_quality)}`
      : `отклонено${h.rejection_reason ? ": " + h.rejection_reason : ""} · ${this.quality(h.token_quality)}`;
    const dropped = Number(x.history_dropped_by_barrier) || 0;
    const rows = [["Профиль", this.profileName(x.profile_id)], ["Эпоха", x.epoch ?? "—"],
      ["Память в запросе", inc.length ? `${inc.length}: ${list(inc, r => ref(r) + (r.compressed ? " (сжата)" : ""))}` : "0"],
      ["Пропущено", omit.length ? `${omit.length}: ${list(omit, r => ref(r) + (r.reason ? " — " + r.reason : ""))}` : "0"],
      ["Сжатие истории", compression],
      ["Отсечено барьером", dropped ? `${dropped} сообщ. прежней эпохи` : "нет"],
      ["Подсчёт токенов", this.quality(x.token_quality)]];
    return `<details class="mc-manifest" data-k="mm"><summary>◈ Память запроса: ${esc(this.profileName(x.profile_id))} · эпоха ${esc(x.epoch ?? "—")} · записей ${inc.length}</summary><dl class="work-metrics">${rows.map(([k, v]) => `<dt>${k}</dt><dd>${esc(v)}</dd>`).join("")}</dl></details>`;
  },

  // ---- раздел «Память»: профили, умолчание узла, отчёты сжатия, сверка, расширения
  async workspace(box) {
    if (!box) return;
    const g = (box._mcGen = (box._mcGen || 0) + 1);
    box.innerHTML = "";
    const s = await this.status(true);
    if (g !== box._mcGen) return;
    if (!s) { box.hidden = true; return; }                    // сервер без BFCTL: раздела нет
    box.hidden = false;
    if (!s.enabled) { box.innerHTML = `<p class="muted mc-off">${this.OFF_NOTE}</p>`; return; }
    const options = (map, disabled = []) => Object.entries(map).map(([k, v]) => `<option value="${k}"${disabled.includes(k) ? " disabled" : ""}>${v}</option>`).join("");
    const pending = Number(s.tools_needing_reconciliation) || 0;
    box.innerHTML = `<div class="work-heading mc-head"><div><h2>Профили памяти</h2><p class="muted">Профиль решает, какую память модель читает и куда пишет. Профиль ветки меняется кнопкой ⇄ в заголовке чата.</p></div>
        <button type="button" class="btn sm" data-mcw="refresh">Обновить</button></div>
      <div data-mcw-profiles class="mc-profiles"></div>
      <details class="mc-create"><summary>Новый профиль</summary><div class="work-settings-grid">
        <label>Вид<select data-mcw-f="kind">${options(this.KINDS, State.isSuperAdmin ? [] : ["shared"])}</select></label>
        <label>Название<input data-mcw-f="name" maxlength="120" placeholder="Например, «Диплом»"></label>
        <label>Проект<input data-mcw-f="project" maxlength="100" placeholder="legacy"></label>
        <label>Сжатие истории<select data-mcw-f="policy">${options(this.POLICIES)}</select></label>
        <div class="wide mc-mixed" data-mcw-mixed hidden>Что читает смешанный профиль:
          <label><input type="checkbox" data-mcw-f="read_user" checked> личную память проекта</label>
          <label><input type="checkbox" data-mcw-f="read_hub" checked> общую память проекта</label>
          <span class="muted small">Пишет он в вашу личную память проекта.</span></div>
        <div class="wide"><button type="button" class="btn sm primary" data-mcw="create">Создать профиль</button></div></div></details>
      <h3>Профиль по умолчанию для новых сессий узла</h3>
      <div class="work-inline"><select data-mcw-node aria-label="Узел"></select><select data-mcw-default aria-label="Профиль по умолчанию"></select>
        <button type="button" class="btn sm" data-mcw="default">Назначить</button></div>
      <p class="muted small">Действует только на новые сессии. Начатые ветки сохраняют свой профиль, пока его не сменят вручную.</p>
      <h3>Сжатие истории: последние отчёты</h3><div data-mcw-reports class="mc-table-wrap"></div>
      <h3>Действия, ждущие сверки${pending ? ` (${pending})` : ""}</h3>
      <p class="muted small">Итог этих действий неизвестен: оборвалась связь или перезапустился хаб. Проверьте результат сами и отметьте его. Повторного запуска не будет.</p>
      <div data-mcw-tools></div>
      <h3>Расширения</h3><div data-mcw-ext class="small"></div>
      <p data-mcw-status role="status" aria-live="polite"></p>`;
    if (!box._mcBound) {
      box._mcBound = true;
      box.addEventListener("click", e => { const b = e.target.closest("[data-mcw]"); if (b) this.wsAction(box, b); });
      box.addEventListener("change", e => {
        if (e.target?.dataset?.mcwF === "kind") box.querySelector("[data-mcw-mixed]").hidden = e.target.value !== "mixed";
      });
    }
    await this.wsLoad(box, g);
  },
  wsSay(box, text, err) {
    const el = box.querySelector("[data-mcw-status]");
    if (!el) return;
    el.textContent = text || "";
    el.classList.toggle("error", !!err);
  },
  wsLoad(box, g) {
    const live = () => g === box._mcGen;
    return Promise.all([this.wsProfiles(box, live), this.wsReports(box, live), this.wsTools(box, live), this.wsExtensions(box, live)]);
  },
  async wsProfiles(box, live) {
    let list;
    try { list = await this.loadProfiles(true); }
    catch (e) { if (live()) box.querySelector("[data-mcw-profiles]").textContent = "Профили недоступны: " + (e.message || "ошибка запроса"); return; }
    if (!live()) return;
    box.querySelector("[data-mcw-profiles]").innerHTML = list.length ? list.map(p => `<article class="work-memory-item mc-profile"><div class="work-heading"><b>${esc(p.name || p.id)}</b>
        <span class="badge">${esc(this.KINDS[p.kind] || p.kind)}${p.builtin ? " · встроенный" : p.owner_scope === "hub" ? " · общий" : ""}</span></div>
        <p class="muted small">${esc(this.access(p))} · сжатие: ${esc(this.policy(p))} · ред. ${Number(p.revision) || 1}</p></article>`).join("")
      : '<p class="muted">Профилей нет.</p>';
    box.querySelector("[data-mcw-default]").innerHTML = '<option value="">Без умолчания (как раньше)</option>' +
      list.map(p => `<option value="${esc(p.id)}">${esc(p.name || p.id)}</option>`).join("");
    const nodes = typeof State.nodeList === "function" ? State.nodeList() : [];
    box.querySelector("[data-mcw-node]").innerHTML = nodes.length ? nodes.map(n => `<option value="${esc(n.key)}">${esc(n.name || n.key)}</option>`).join("")
      : '<option value="">Узлов нет</option>';
    box.querySelector('[data-mcw="default"]').disabled = !nodes.length;
  },
  async wsReports(box, live) {
    const el = box.querySelector("[data-mcw-reports]");
    let rows;
    try { rows = ((await this.call("memory.compression.report", {limit: 10}, true)).reports || []).slice(0, 10); }
    catch (e) { if (live()) el.textContent = "Отчёты недоступны: " + (e.message || "ошибка запроса"); return; }
    if (!live()) return;
    const fields = x => x && typeof x === "object" ? (Number.isFinite(x.total) ? `${x.preserved ?? "?"} из ${x.total}` : "—") : x == null ? "—" : String(x);
    el.innerHTML = rows.length ? `<table class="mc-table"><thead><tr><th>Когда</th><th>Метод</th><th>Токенов до</th><th>После</th><th>После восстановления</th><th>Сокращение</th><th>Защищённые поля</th><th>Итог</th></tr></thead><tbody>${
      rows.map(r => `<tr><td>${esc(this.when(r.created_at))}</td><td>${esc(r.method || "—")}</td><td>${esc(this.num(r.baseline_tokens))}</td><td>${esc(this.num(r.compressed_tokens))}</td><td>${esc(this.num(r.rehydrated_tokens))}</td><td>${esc(this.pct(r.compression_ratio))}</td><td>${esc(fields(r.protected_fields_result))}</td><td>${r.accepted ? "принято" : esc("отклонено" + (r.rejection_reason ? ": " + r.rejection_reason : ""))}</td></tr>`).join("")
    }</tbody></table>` : '<p class="muted">Отчётов пока нет.</p>';
  },
  async wsTools(box, live) {
    const el = box.querySelector("[data-mcw-tools]");
    let ops;
    try { ops = (await this.call("tools.list", {status: "needs_reconciliation"}, true)).operations || []; }
    catch (e) { if (live()) el.textContent = "Список недоступен: " + (e.message || "ошибка запроса"); return; }
    if (!live()) return;
    const button = (o, outcome, label) => `<button type="button" class="btn sm" data-mcw="reconcile" data-id="${esc(o.id)}" data-tool="${esc(o.tool)}" data-outcome="${outcome}">${label}</button>`;
    el.innerHTML = ops.length ? ops.map(o => `<article class="work-memory-item mc-tool"><div class="work-heading"><b>${esc(o.tool)}</b><span class="muted small">${esc(this.when(o.created))}</span></div>
        <p class="muted small">${esc(o.id)} · сверка: ${esc(o.reconciliation_status || "ожидает")}</p>
        <div class="work-inline">${button(o, "succeeded", "выполнено")}${button(o, "failed", "не выполнено")}</div></article>`).join("")
      : '<p class="muted">Таких действий нет.</p>';
  },
  async wsExtensions(box, live) {
    const rows = await Promise.all(this.EXTENSIONS.map(async ([op, label]) => {
      try {
        const r = await this.call(op, {}, true);
        return `<li><b>${label}</b>: доступно <details><summary>ответ сервера</summary><pre class="work-context">${esc(JSON.stringify(r, null, 2).slice(0, 4000))}</pre></details></li>`;
      } catch (e) {
        return `<li><b>${label}</b>: <span class="muted">недоступно: ${esc(e.message || "HTTP " + (e.status || "?"))}</span></li>`;
      }
    }));
    if (live()) box.querySelector("[data-mcw-ext]").innerHTML = `<ul class="mc-ext">${rows.join("")}</ul>`;
  },
  async wsAction(box, b) {
    const g = box._mcGen, live = () => g === box._mcGen, f = k => box.querySelector(`[data-mcw-f="${k}"]`);
    const action = b.dataset.mcw;
    try {
      if (action === "refresh") { this.wsSay(box, ""); await this.wsLoad(box, g); return; }
      if (action === "create") {
        const kind = f("kind").value, project = f("project").value.trim() || "legacy";
        const profile = {kind, project, name: f("name").value.trim() || this.KINDS[kind] || kind, compression_policy: f("policy").value};
        if (kind === "mixed") {
          profile.readable = [...(f("read_user").checked ? [{scope: "user", project}] : []), ...(f("read_hub").checked ? [{scope: "hub", project}] : [])];
          if (!profile.readable.length) throw new Error("Отметьте хотя бы один источник");
          profile.writable = {scope: "user", project};
        }
        b.disabled = true;
        try { await this.call("memory.profiles.create", {profile}); } finally { b.disabled = false; }
        f("name").value = "";
        await this.wsProfiles(box, live);
        if (live()) this.wsSay(box, "Профиль создан.");
        return;
      }
      if (action === "default") {
        const node = box.querySelector("[data-mcw-node]").value, pid = box.querySelector("[data-mcw-default]").value || null;
        if (!node) throw new Error("Выберите узел");
        await this.call("memory.node_default", {node_id: node, profile_id: pid});
        const nodeName = State.nodes?.[node]?.name || node;
        if (live()) this.wsSay(box, pid ? `Новые сессии узла «${nodeName}» начнут с профиля «${this.profileName(pid)}». Начатые ветки не меняются.`
          : `Умолчание узла «${nodeName}» снято: новые сессии начнут как раньше.`);
        return;
      }
      if (action === "reconcile") {
        const outcome = b.dataset.outcome === "failed" ? "failed" : "succeeded";
        if (!confirm(`Отметить действие «${b.dataset.tool || b.dataset.id}» как ${outcome === "succeeded" ? "выполненное" : "не выполненное"}?\nПовторно оно не запустится: хаб только запишет итог сверки.`)) return;
        await this.call("tools.reconcile", {id: b.dataset.id, outcome});
        await this.wsTools(box, live);
        if (live()) this.wsSay(box, "Итог сверки записан.");
      }
    } catch (e) {
      if (live()) this.wsSay(box, e.message || "Ошибка запроса", true);
    }
  },
};
