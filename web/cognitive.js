"use strict";
// 🧬 Функциональная сеть (сервер: cognitive/, docs/ADR_COGNITIVE_NETWORK.md, docs/COGNITIVE_REGISTRY.md).
// Вкладка администратора: допуски моделей, узлы и модели, которые сеть видит сейчас, запуск шаблона и живой
// журнал запроса. Адресов узлов сервер сюда не отдаёт; модели и тексты от узлов — данные, всё через esc().

const Cog = {
  data: null,          // /api/cognitive/nodes
  draft: null,         // редактируемые settings.cognitive
  dirty: false,
  rid: null,           // открытый запрос
  req: null,           // /api/cognitive/status
  timer: null,
  OPS: [["kv_expression", "выражение"], ["compose", "текст"], ["check:*", "проверка"]],
  STATE_BADGE: { accepted: "ok", completed: "ok", running: "", leased: "", checking: "", ready: "", candidate: "",
                 blocked: "", failed: "err", unknown: "warn", partial: "warn", insufficient_evidence: "warn",
                 cancelled: "warn", expired: "warn" },
  INPUTS: [["layers", "слоёв", 32], ["kv_heads", "KV-голов", 8], ["query_heads", "query-голов", 32], ["head_dim", "размер головы", 128],
           ["context", "контекст, токенов", 4096], ["batch", "batch", 1], ["bytes_per_elem", "байт на элемент", 2],
           ["weights_bytes", "веса, ГиБ", 5, true], ["other_bytes", "прочее, ГиБ", 1, true], ["budget_bytes", "бюджет памяти, ГиБ", 8, true]],

  async open() {
    try { this.rid = localStorage.getItem("bf.cog.rid") || this.rid; } catch (e) {}
    await this.load(false);
    if (this.rid) this.poll();
    clearInterval(this.timer);
    this.timer = setInterval(() => {
      if (UI.tab !== "cog") return clearInterval(this.timer);
      if (this.req && this.req.status === "running") this.poll();
      else this.load(false, true);
    }, 2000);
  },
  async load(refresh, quiet) {
    try {
      this.data = await api("/api/cognitive/nodes", { refresh: !!refresh });
      if (!this.dirty) this.draft = JSON.parse(JSON.stringify(this.data.settings));
      // фоновое обновление не трогает формы: меняются только «Что видит сеть» и список запросов
      // и только если что-то изменилось: иначе кнопки пересоздаются каждые 2 с и клик может не попасть
      if (quiet && $("cogNodes")) {
        const nh = this.nodesHtml(), rh = this.recentHtml();
        if (nh !== this._nh) { $("cogNodes").innerHTML = nh; this._nh = nh; }
        if (rh !== this._rh) { $("cogRecent").innerHTML = rh; this._rh = rh; }
      }
      else this.render();
    } catch (e) { if (!quiet) $("cogWrap").innerHTML = `<div class="muted">Вкладка доступна администратору: ${esc(e.message)}</div>`; }
  },
  async poll() {
    if (!this.rid) return;
    try { this.req = await api("/api/cognitive/status", { request_id: this.rid }); }
    catch (e) { this.req = { request_id: this.rid, status: "?", error: e.message }; }
    const box = $("cogReq"); if (box) box.innerHTML = this.reqHtml();
    const log = $("cogLog"); if (log) log.scrollTop = log.scrollHeight;
  },

  // ---- настройки
  changed() { this.dirty = true; const b = $("cogSave"); if (b) b.classList.add("primary"); },
  set(k, v) { this.draft[k] = v; this.changed(); },
  hubNodes() { return (this.data && this.data.hub_nodes) || []; },        // ключи и имена узлов хаба (без адресов)
  // в обработчики onclick/onchange идут только индексы: ключи узлов и id запросов в разметку JS не попадают
  togglePinned(i, op, on) {
    const key = this._nodes[i].key;
    const ex = this.draft.executors || (this.draft.executors = {});
    const s = new Set(ex[key] || []); on ? s.add(op) : s.delete(op);
    if (s.size) ex[key] = [...s].sort(); else delete ex[key];
    this.changed();
  },
  toggleJit(i, on) {
    const key = this._nodes[i].key;
    const s = new Set(this.draft.jit_nodes || []); on ? s.add(key) : s.delete(key);
    this.draft.jit_nodes = [...s].sort(); this.changed();
  },
  setProfile(i, k, v) { this.draft.profiles[i][k] = v; this.changed(); },
  toggleProfileOp(i, op, on) {
    const s = new Set(this.draft.profiles[i].operations || []); on ? s.add(op) : s.delete(op);
    this.draft.profiles[i].operations = [...s].sort(); this.changed();
  },
  addProfile() { (this.draft.profiles = this.draft.profiles || []).push({ match: "", operations: ["check:*"] }); this.changed(); this.render(); },
  delProfile(i) { this.draft.profiles.splice(i, 1); this.changed(); this.render(); },
  reset() { this.dirty = false; this.draft = JSON.parse(JSON.stringify(this.data.settings)); this.render(); },
  async save() {
    const d = this.draft;
    const body = { enabled: !!d.enabled, budget_calls: +d.budget_calls, llm_tokens: +d.llm_tokens, sync_s: +d.sync_s,
                   require_measured_checkers: !!d.require_measured_checkers, max_false_accept: +d.max_false_accept,
                   max_false_reject: +d.max_false_reject,
                   executors: d.executors || {}, jit_nodes: d.jit_nodes || [],
                   profiles: (d.profiles || []).filter(p => p.match.trim()).map(p => ({ match: p.match.trim(), operations: p.operations })) };
    try {
      await api("/api/settings", { cognitive: body });
      this.dirty = false; UI.toast("🧬 Настройки сети сохранены", "ok");
      await this.load(true);
    } catch (e) { UI.toast("Не сохранено: " + e.message, "err", 6000); }
  },

  // ---- замер проверяющего
  async calibrate(i) {
    const m = this._models[i];
    try {
      await api("/api/cognitive/calibrate", { node: m.node, model: m.model });
      UI.toast(`🧪 Замер ${m.model}: 12 проверок заведомо верных и испорченных текстов`, "ok", 5000);
      this.load(false, true);
    } catch (e) { UI.toast("Не запущен: " + e.message, "err", 6000); }
  },
  measureHtml(m, node, i) {
    const p = (this.data.measures || {})[m.fingerprint];
    const c = (this.data.calibrations || []).find(x => x.node === node && x.model === m.id);
    const pct = v => v == null ? "—" : Math.round(v * 100) + "%";
    let out = "";
    if (c && c.state === "running") out = `<span class="badge">замер ${c.done}/${c.total}</span>`;
    else if (c && c.state === "error") out = `<span class="badge err" title="${esc(c.error || "")}">замер не удался</span>`;
    if (p) out += ` <span class="badge ${p.admitted ? "ok" : "err"}" title="Замер ${esc(new Date(p.measured_ms).toLocaleString("ru-RU"))}: из ${p.n_bad} испорченных пропущено ${pct(p.false_accept)}, из ${p.n_good} верных отклонено ${pct(p.false_reject)}">проверка: пропуск ошибок ${pct(p.false_accept)} · ложн. отказ ${pct(p.false_reject)}</span>`;
    const can = m.loaded !== false && !(c && c.state === "running");
    return out + (can ? ` <button class="btn ghost sm" onclick="Cog.calibrate(${i})" title="Проверить, ловит ли модель заведомые ошибки">🧪 Замерить</button>` : "");
  },

  // ---- запуск
  async run() {
    const inputs = {};
    for (const [k, , def, gib] of this.INPUTS) {
      const v = +$("cogIn_" + k).value;
      if (!(v > 0)) return UI.toast(`Поле «${k}» — положительное число`, "warn");
      const n = gib ? Math.round(v * 1024 ** 3) : Math.round(v);
      if (n !== (gib ? Math.round(def * 1024 ** 3) : def)) inputs[k] = n;
    }
    try {
      const r = await api("/api/cognitive/run", { template: "kv_fit", inputs });
      this.show(r.request_id); UI.toast("▶ Запрос " + r.request_id + " запущен", "ok");
    } catch (e) { UI.toast("Не запущено: " + e.message, "err", 6000); }
  },
  showRecent(i) { this.show(this.data.recent[i].request_id); },
  show(rid) {
    this.rid = rid; this.req = null;
    try { localStorage.setItem("bf.cog.rid", rid); } catch (e) {}
    if ($("cogReq")) { $("cogReq").innerHTML = this.reqHtml(); $("cogRecent").innerHTML = this._rh = this.recentHtml(); }   // форма входов не сбрасывается
    else this.render();
    this.poll();
  },
  async cancel() {
    try { await api("/api/cognitive/cancel", { request_id: this.rid }); this.poll(); } catch (e) { UI.toast(e.message, "err"); }
  },

  // ---- отрисовка
  badge(s) { return `<span class="badge ${this.STATE_BADGE[s] || ""}">${esc(s)}</span>`; },
  render() {
    if (!this.data) return;
    const d = this.draft, D = this.data;
    const chk = (on, js, label) => `<label class="row" style="gap:4px"><input type="checkbox" ${on ? "checked" : ""} onchange="${js}"> ${label}</label>`;
    const num = (k, min, max) => `<input type="number" min="${min}" max="${max}" value="${esc(d[k])}" onchange="Cog.set('${k}', +this.value)">`;
    const ops = (have, js) => this.OPS.map(([op, l]) => chk((have || []).includes(op), js.replace("OP", op), l)).join("");
    const profiles = (d.profiles || []).map((p, i) => `<tr><td><input value="${esc(p.match)}" placeholder="qwen3.5*" style="width:100%"
        onchange="Cog.setProfile(${i}, 'match', this.value)"></td><td><div class="row wrap" style="gap:10px">${ops(p.operations,
        `Cog.toggleProfileOp(${i}, 'OP', this.checked)`)}</div></td><td><button class="btn ghost sm" onclick="Cog.delProfile(${i})">🗑</button></td></tr>`).join("");
    this._nodes = this.hubNodes();
    const pinned = this._nodes.map((n, i) => `<tr><td>${esc(n.name)} <span class="muted mono small">${esc(n.key)}</span></td>
        <td><div class="row wrap" style="gap:10px">${ops((d.executors || {})[n.key], `Cog.togglePinned(${i}, 'OP', this.checked)`)}</div></td>
        <td>${chk((d.jit_nodes || []).includes(n.key), `Cog.toggleJit(${i}, this.checked)`, "загрузка по требованию")}</td></tr>`).join("");
    const inputs = this.INPUTS.map(([k, l, def]) => `<label>${esc(l)}<input type="number" id="cogIn_${k}" min="0" step="any" value="${def}"></label>`).join("");
    $("cogWrap").innerHTML = `
      <div class="card"><div class="card-h">🧬 Функциональная сеть <span class="badge ${d.enabled ? "ok" : ""}">${d.enabled ? "включена" : "выключена"}</span>
        <span class="grow"></span><button class="btn sm" onclick="Cog.reset()">Отменить</button>
        <button class="btn sm ${this.dirty ? "primary" : ""}" id="cogSave" onclick="Cog.save()">💾 Сохранить</button></div>
        <div class="card-b">
          <div class="desc small muted" style="margin-bottom:10px">Задача делится на микрозадачи: модели пишут выражение и текст, калькулятор считает, а
            ответ модели принимается, только если его подтвердила <b>другая</b> модель или программа. Допуск даёт администратор: по имени модели
            (на любом узле, где она загружена) или узлу целиком. Узлы опрашиваются сами: пропавшие выключаются, вернувшиеся — включаются.</div>
          <div class="row wrap" style="gap:18px;margin-bottom:10px">${chk(d.enabled, "Cog.set('enabled', this.checked)", "<b>Включить сеть</b>")}</div>
          <div class="lab-grid"><label>Вызовов на запрос${num("budget_calls", 1, 200)}</label><label>Токенов на ответ модели${num("llm_tokens", 100, 32768)}</label>
            <label>Опрос узлов, с${num("sync_s", 5, 600)}</label></div>
          <div class="row wrap" style="gap:18px;margin:10px 0">${chk(d.require_measured_checkers, "Cog.set('require_measured_checkers', this.checked)",
            "<b>Допуск на проверку — только по замеру</b> (модель должна ловить заведомые ошибки)")}
            <label class="small">пропуск ошибок не больше <input type="number" min="0" max="1" step="0.05" style="width:70px" value="${esc(d.max_false_accept)}" onchange="Cog.set('max_false_accept', +this.value)"></label>
            <label class="small">ложных отказов не больше <input type="number" min="0" max="1" step="0.05" style="width:70px" value="${esc(d.max_false_reject)}" onchange="Cog.set('max_false_reject', +this.value)"></label></div>
          <h4 style="margin:14px 0 6px">Допуск по модели</h4>
          <table class="tbl"><tr><th>Имя модели (шаблон: * ?)</th><th>Операции</th><th></th></tr>${profiles || '<tr><td colspan="3" class="muted">нет — добавьте, например, «qwen*» → проверка</td></tr>'}</table>
          <button class="btn sm" style="margin-top:6px" onclick="Cog.addProfile()">＋ Модель</button>
          <h4 style="margin:14px 0 6px">Допуск узла целиком (модель из настроек узла)</h4>
          <table class="tbl"><tr><th>Узел</th><th>Операции</th><th>LM Studio</th></tr>${pinned || '<tr><td colspan="3" class="muted">узлов нет</td></tr>'}</table>
        </div></div>
      <div class="card" id="cogNodes">${this._nh = this.nodesHtml()}</div>
      <div class="card"><div class="card-h">▶ Оценка памяти модели (шаблон kv_fit)<span class="grow"></span>
        <button class="btn sm primary" onclick="Cog.run()" ${d.enabled && !this.dirty ? "" : 'disabled title="Включите сеть и сохраните настройки"'}>▶ Запустить</button></div>
        <div class="card-b"><div class="lab-grid">${inputs}</div>
          <div id="cogRecent">${this._rh = this.recentHtml()}</div>
          <div id="cogReq" style="margin-top:10px">${this.reqHtml()}</div></div></div>`;
  },
  nodesHtml() {
    const D = this.data;
    this._models = [];                                   // индекс → (узел, модель) для кнопок «Замерить»
    const mi = (node, m) => { this._models.push({ node, model: m.id }); return this._models.length - 1; };
    const nodes = (D.nodes || []).map(n => `<tr><td><b>${esc(n.node)}</b></td><td>${n.reachable ? this.badge(n.backend || "?") : '<span class="badge err">офлайн</span>'}
        ${n.error ? `<div class="muted small">${esc(n.error)}</div>` : ""}</td><td>${(n.models || []).map(m => `<div class="small">
        <span class="mono">${esc(m.id)}</span> ${m.loaded ? '<span class="badge ok">загружена</span>' : m.loaded === null ? '<span class="badge">отдаётся</span>' : '<span class="muted">не загружена</span>'}
        ${m.executor ? `→ <b class="mono">${esc(m.executor)}</b>` : ""} ${n.reachable && m.type !== "embeddings" ? this.measureHtml(m, n.node, mi(n.node, m)) : ""}</div>`).join("") || '<span class="muted small">нет списка моделей</span>'}</td></tr>`).join("");
    const execs = (D.executors || []).map(e => `<tr><td class="mono">${esc(e.executor)}</td><td class="mono small">${esc(e.model)}</td>
        <td>${esc((e.operations || []).join(", ") || "—")}${(e.gated || []).length ? ` <span class="muted small" title="Включён допуск на проверку только по замеру">· проверка снята: нет годного замера</span>` : ""}</td><td>${e.kind === "pinned" ? "узел" : "по модели"}</td>
        <td>${e.healthy ? '<span class="badge ok">в работе</span>' : `<span class="badge err">выключен</span>`}${e.misses ? ` <span class="muted small">промахов ${e.misses}</span>` : ""}</td></tr>`).join("");
    return `<div class="card-h">🛰 Что видит сеть <span class="muted small">${D.synced_ms ? "опрос " + esc(new Date(D.synced_ms).toLocaleTimeString("ru-RU")) : ""}</span>
        <span class="grow"></span><button class="btn sm" onclick="Cog.load(true)">↻ Опросить</button></div>
        <div class="card-b"><table class="tbl"><tr><th>Узел</th><th>Сервер</th><th>Модели</th></tr>${nodes || '<tr><td colspan="3" class="muted">нет узлов</td></tr>'}</table>
          <h4 style="margin:14px 0 6px">Исполнители</h4>
          <table class="tbl"><tr><th>Исполнитель</th><th>Модель</th><th>Допуск</th><th>Как</th><th>Состояние</th></tr>${execs || '<tr><td colspan="5" class="muted">нет: узлы офлайн, модели не загружены или нет допуска</td></tr>'}</table>
        </div>`;
  },
  recentHtml() {
    const D = this.data;
    const recent = (D.recent || []).map((r, i) => `<button class="btn sm ${r.request_id === this.rid ? "primary" : ""}" onclick="Cog.showRecent(${i})"
        title="${esc(new Date(r.created_ms).toLocaleString("ru-RU"))}">${esc(r.request_id.slice(-6))} ${this.badge(r.status)}</button>`).join(" ");
    return recent ? `<div class="row wrap" style="gap:6px;margin-top:10px"><span class="muted small">Последние:</span>${recent}</div>` : "";
  },
  reqHtml() {
    const r = this.req;
    if (!this.rid) return '<div class="muted small">Запросов пока нет.</div>';
    if (!r) return '<div class="muted small">Загрузка…</div>';
    if (r.error) return `<div class="muted small">Запрос ${esc(this.rid)}: ${esc(r.error)}</div>`;
    const res = r.results || {}, gib = b => b == null ? "—" : (b / 1024 ** 3).toFixed(2) + " ГиБ";
    const tasks = (r.tasks || []).map(t => `<span class="row" style="gap:4px"><b>${esc(t.task_id)}</b>${this.badge(t.state)}</span>`).join(" ");
    const out = res.C1 || res.S2 ? `<div class="kv"><span>KV-кэш</span><span class="mono">${gib((res.C1 || {}).kv_bytes)}</span></div>
      <div class="kv"><span>Всего</span><span class="mono">${gib((res.S2 || {}).total_bytes)}</span></div>
      <div class="kv"><span>Помещается</span><span>${res.S2 ? (res.S2.fits ? "да" : "нет") + ", запас " + gib(res.S2.headroom_bytes) : "—"}</span></div>` : "";
    const text = res.I1 && res.I1.text ? `<div class="md small" style="margin-top:6px">${esc(res.I1.text)}</div>` : "";
    const atts = (r.attempts || []).map(a => `<tr><td class="mono">${esc(a.attempt_id)}</td><td>${a.kind === "check" ? "проверка" : "решение"}</td>
      <td class="mono">${esc(a.executor)}</td><td>${this.badge(a.state)}</td><td>${a.finished_ms ? fmtMs(a.finished_ms - a.created_ms) : "…"}</td></tr>`).join("");
    const ev = (r.events || []).map(e => {
      let det = ""; try { det = Object.entries(JSON.parse(e.detail)).filter(([k]) => k !== "deadline_ms").map(([k, v]) => `${k}=${typeof v === "object" ? JSON.stringify(v) : v}`).join(" "); } catch (x) {}
      return `${new Date(e.ts_ms).toLocaleTimeString("ru-RU")}  ${e.kind.padEnd(14)} ${det}`;
    }).join("\n");
    return `<div class="row wrap" style="gap:10px;align-items:center"><b>Запрос <span class="mono">${esc(r.request_id)}</span></b>${this.badge(r.status)}
        <span class="muted small">вызовов ${r.used_calls}/${r.budget_calls}${r.metrics && r.metrics.wall_ms ? " · " + fmtMs(r.metrics.wall_ms) : ""}</span>
        ${r.status === "running" ? '<button class="btn sm danger" onclick="Cog.cancel()">⏹ Отменить</button>' : ""}</div>
      <div class="row wrap" style="gap:10px;margin:8px 0">${tasks}</div>${out}${text}
      <details ${r.status === "running" ? "open" : ""} style="margin-top:8px"><summary class="small">Попытки (${(r.attempts || []).length})</summary>
        <table class="tbl"><tr><th>Попытка</th><th>Вид</th><th>Исполнитель</th><th>Итог</th><th>Время</th></tr>${atts}</table></details>
      <details open style="margin-top:8px"><summary class="small">Журнал (живой)</summary>
        <pre id="cogLog" class="tool-out" style="max-height:260px;overflow:auto">${esc(ev)}</pre></details>`;
  },
};
