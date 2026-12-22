/* Панель агента-оптимизатора (вкладка «Агентные системы» хаба BlackFox).

   Данные даёт хаб: POST /api/agents {action: "call", id: "hub-optimizer", op: "plan" | "simulate", args}.
   Страница открывается во фрейме вкладки и зовёт хаб через api() родительского окна: вход, CSRF и повторный
   пароль — общие с хабом. View — чистые функции «ответ агента → HTML» (их проверяет tests/test_agent_systems.py),
   App — состояние, таймер, песочница и обработчики (делегирование событий, без встроенных обработчиков: CSP).
   Скрытой вкладке хаб присылает bf-agent-visibility {visible: false} — тогда панель не опрашивает хаб.        */
"use strict";

const esc = (s) => String(s ?? "").replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;").replace(/"/g, "&quot;").replace(/'/g, "&#39;");
const num = (v) => typeof v === "number" && isFinite(v);

const View = {
  MODES: { single: "один узел", council: "консилиум", pipeline: "конвейер", hybrid: "гибрид" },
  LEVELS: { critical: "критично", warn: "внимание", info: "сведения" },
  ACTIONS: { restart_llm: ["⟳", "перезапустить LLM-сервер"], switch_model: ["⇄", "сменить модель"], notify: ["🔔", "уведомить оператора"] },
  METRICS: { gpu_temp_c: "температура GPU, °C", gpu_mem_pct: "видеопамять, %", llm_latency_ms: "задержка LLM, мс", ram_pct: "ОЗУ, %", cpu_pct: "CPU, %" },
  COLORS: ["#22d3ee", "#a78bfa", "#f59e0b", "#34d399", "#f472b6", "#60a5fa", "#fb7185", "#facc15"],

  tone(score) { return score >= 70 ? "good" : score >= 40 ? "mid" : "bad"; },

  gauge(score) {
    const s = num(score) ? Math.max(0, Math.min(100, score)) : 0, c = 2 * Math.PI * 34;
    return `<svg class="gauge ${this.tone(s)}" viewBox="0 0 84 84" role="img" aria-label="Оценка ${s.toFixed(1)} из 100">
      <circle class="g-bg" cx="42" cy="42" r="34"/>
      <circle class="g-val" cx="42" cy="42" r="34" stroke-dasharray="${(c * s / 100).toFixed(1)} ${c.toFixed(1)}" transform="rotate(-90 42 42)"/>
      <text x="42" y="47" text-anchor="middle">${s.toFixed(0)}</text></svg>`;
  },

  // полоска метрики: warn/crit — пороги, выше которых значение тревожное
  bar(label, value, { unit = "%", max = 100, warn = 80, crit = 92, extra = "" } = {}) {
    if (!num(value)) return `<div class="mt"><span>${esc(label)}</span><span class="muted">нет данных</span></div>`;
    const p = Math.max(0, Math.min(100, value / max * 100)), cls = value >= crit ? "crit" : value >= warn ? "warn" : "";
    return `<div class="mt"><span>${esc(label)}</span><span class="mv ${cls}">${esc(Math.round(value))}${esc(unit)}${extra ? ` <i>${esc(extra)}</i>` : ""}</span>
      <div class="mb"><div class="mf ${cls}" style="width:${p.toFixed(1)}%"></div></div></div>`;
  },

  summary(d) {
    const c = d.report?.cluster || {};
    const crit = (d.report?.summary || []).find(s => s.startsWith("КРИТИЧНО"));
    return `<section class="strip">
      <div class="kpi"><b>${esc(c.nodes_total ?? "—")}</b><span>узлов</span></div>
      <div class="kpi"><b>${esc(c.nodes_online ?? "—")}</b><span>онлайн</span></div>
      <div class="kpi ${c.llm_online ? "" : "bad"}"><b>${esc(c.llm_online ?? "—")}</b><span>с работающей LLM</span></div>
      <div class="kpi"><b>${esc((d.report?.anomalies || []).length)}</b><span>аномалий</span></div>
      <div class="kpi"><b>${esc((d.decisions || []).length)}</b><span>решений агента</span></div>
      ${crit ? `<div class="crit-note">${esc(crit)}</div>` : ""}
    </section>`;
  },

  nodes(d) {
    const scores = Object.fromEntries((d.report?.scores || []).map(s => [s.key, s]));
    const r = d.report?.routing || {};
    const cards = (d.nodes || []).map(n => {
      const s = scores[n.key] || {};
      const role = n.key === r.primary ? `<span class="role prim">выбран для задачи</span>` : n.key === r.fallback ? `<span class="role fb">запасной</span>` : "";
      const gpuTotal = num(n.gpu_mem_total_mb) ? `из ${(n.gpu_mem_total_mb / 1024).toFixed(0)} ГБ` : "";
      return `<article class="node ${n.key === r.primary ? "primary" : ""}" data-node="${esc(n.key)}">
        <div class="nh">${this.gauge(s.score)}
          <div class="nt"><h3>${esc(n.name)}</h3><div class="muted small">${esc(n.key)}${n.model ? " · " + esc(n.model) : ""}</div>
            <div class="chips">
              <span class="chip ${n.online ? "ok" : "bad"}">${n.online ? "онлайн" : "офлайн"}</span>
              <span class="chip ${s.llm_online ? "ok" : "bad"}">LLM ${s.llm_online ? "работает" : "офлайн"}</span>
              ${n.vision ? `<span class="chip">зрение</span>` : ""}${n.exec_enabled ? `<span class="chip">исполнение</span>` : ""}
              ${role}
            </div></div></div>
        <div class="metrics">
          ${n.has_gpu ? this.bar("GPU · память", n.gpu_mem, { extra: gpuTotal }) + this.bar("GPU · температура", n.gpu_temp, { unit: "°C", max: 100, warn: 80, crit: 88 }) : `<div class="mt"><span>GPU</span><span class="muted">нет данных</span></div>`}
          ${this.bar("CPU", n.cpu, { warn: 85, crit: 95 })}${this.bar("ОЗУ", n.ram, { warn: 85, crit: 95 })}
          ${this.bar("Задержка LLM", n.latency_ms, { unit: " мс", max: 2000, warn: 800, crit: 1500 })}
        </div>
        ${(s.reasons || []).length ? `<ul class="why">${s.reasons.map(x => `<li>${esc(x)}</li>`).join("")}</ul>` : ""}
        ${(s.warnings || []).length ? `<ul class="warns">${s.warnings.map(x => `<li>${esc(x)}</li>`).join("")}</ul>` : ""}
      </article>`;
    }).join("");
    return `<section class="card wide"><h2>Узлы и их оценка</h2><div class="nodes">${cards || `<div class="muted">Узлов нет.</div>`}</div></section>`;
  },

  routing(d, st) {
    const r = d.report?.routing || {}, names = Object.fromEntries((d.nodes || []).map(n => [n.key, n.name]));
    const seg = (d.task_classes || []).map(t => `<button type="button" class="${t.id === st.taskClass ? "active" : ""}" data-tc="${esc(t.id)}" title="${esc(t.desc)}">${esc(t.id)}</button>`).join("");
    const nm = (k) => k ? esc(names[k] || k) : "—";
    const body = r.error ? `<div class="warns">${esc(r.error)}</div>` : `
      <div class="route">
        <div><span class="muted small">задача</span><b>${esc(r.task_desc || st.taskClass)}</b></div>
        <div><span class="muted small">режим оркестрации</span><b>${esc(this.MODES[r.mode] || r.mode || "—")}</b></div>
        <div><span class="muted small">основной узел</span><b class="${r.primary ? "" : "bad"}">${r.primary ? nm(r.primary) : "нет подходящего"}</b></div>
        <div><span class="muted small">запасной</span><b>${nm(r.fallback)}</b></div>
      </div>
      ${(r.candidates || []).length ? `<div class="cands"><span class="muted small">порядок кандидатов:</span> ${r.candidates.map((k, i) => `<span class="cand">${i + 1}. ${nm(k)}</span>`).join("")}</div>` : ""}
      ${(r.reasons || []).length ? `<ul class="why">${r.reasons.map(x => `<li>${esc(x)}</li>`).join("")}</ul>` : ""}
      ${(r.warnings || []).length ? `<ul class="warns">${r.warnings.map(x => `<li>${esc(x)}</li>`).join("")}</ul>` : ""}`;
    return `<section class="card"><h2>Маршрутизация задачи</h2><div class="seg">${seg}</div>${body}</section>`;
  },

  anomalies(d) {
    const list = d.report?.anomalies || [];
    const rows = list.map(a => `<li class="lv-${esc(a.level)}"><span class="lv">${esc(this.LEVELS[a.level] || a.level)}</span>
      <div><div>${esc(a.message)}</div>${a.action ? `<div class="muted small">→ ${esc(a.action)}</div>` : ""}</div></li>`).join("");
    return `<section class="card"><h2>Аномалии</h2>${rows ? `<ul class="alist">${rows}</ul>` : `<div class="ok-note">Аномалий нет.</div>`}</section>`;
  },

  decisions(d) {
    const rows = (d.decisions || []).map(x => {
      const [ic, title] = this.ACTIONS[x.action] || ["•", x.action];
      const args = Object.entries(x.args || {}).filter(([k]) => k !== "node" && k !== "code").map(([k, v]) => `${esc(k)}: ${esc(v)}`).join(", ");
      return `<li class="lv-${esc(x.level)}"><span class="ic">${ic}</span><div><b>${esc(title)}</b> · ${esc(x.node || "кластер")}${args ? ` <span class="muted small">(${args})</span>` : ""}
        <div class="muted small">${esc(x.reason)}</div></div></li>`;
    }).join("");
    return `<section class="card"><h2>Решения агента <span class="tag">не исполняются</span></h2>
      ${rows ? `<ul class="alist">${rows}</ul>` : `<div class="ok-note">Действовать не нужно.</div>`}</section>`;
  },

  trends(d) {
    const list = d.trends || [];
    const rows = list.map(t => `<li class="lv-${esc(t.level)}"><span class="lv">${t.delta > 0 ? "▲" : "▼"} ${esc(Math.abs(t.delta))}</span>
      <div>${esc(t.node)} · ${esc(this.METRICS[t.metric] || t.metric)} <span class="muted small">за ${esc(t.points)} снимков</span></div></li>`).join("");
    const note = d.simulated ? "В песочнице тренды не считаются." : "Трендов нет: агент копит снимки раз в 20 с и сравнивает окно из трёх и больше.";
    return `<section class="card"><h2>Тренды</h2>${rows ? `<ul class="alist">${rows}</ul>` : `<div class="muted small">${note}</div>`}</section>`;
  },

  history(st, d) {
    const keys = Object.keys(st.history || {}), names = Object.fromEntries((d.nodes || []).map(n => [n.key, n.name]));
    const len = Math.max(0, ...keys.map(k => st.history[k].length));
    if (len < 2) return `<section class="card wide"><h2>История оценок</h2><div class="muted small">График появится после второго обновления.</div></section>`;
    const W = 600, H = 140, x = (i) => 30 + i * (W - 40) / Math.max(1, len - 1), y = (v) => 10 + (100 - v) * (H - 30) / 100;
    const grid = [0, 50, 100].map(v => `<line class="grid" x1="30" x2="${W - 10}" y1="${y(v)}" y2="${y(v)}"/><text class="axis" x="4" y="${y(v) + 4}">${v}</text>`).join("");
    const lines = keys.map((k, i) => {
      const pts = st.history[k], off = len - pts.length;
      return `<polyline fill="none" stroke="${this.COLORS[i % this.COLORS.length]}" stroke-width="2" points="${pts.map((v, j) => `${x(j + off).toFixed(1)},${y(v).toFixed(1)}`).join(" ")}"/>`;
    }).join("");
    const legend = keys.map((k, i) => `<span><i style="background:${this.COLORS[i % this.COLORS.length]}"></i>${esc(names[k] || k)}</span>`).join("");
    return `<section class="card wide"><h2>История оценок</h2><svg class="chart" viewBox="0 0 ${W} ${H}" preserveAspectRatio="none">${grid}${lines}</svg><div class="legend">${legend}</div></section>`;
  },

  // песочница: поля узлов, исходно — живые показания; поверх — применённые изменения и черновик (он переживает автообновление)
  sandbox(d, st) {
    const ov = {};
    for (const src of [st.sandbox || {}, st.draft || {}]) for (const [k, f] of Object.entries(src)) ov[k] = { ...(ov[k] || {}), ...f };
    const row = (n) => {
      const o = ov[n.key] || {};
      const pick = (f, live) => (f in o ? o[f] : live);
      const slider = (f, label, live, max, unit) => {
        const v = pick(f, num(live) ? live : 0);
        return `<label class="sl"><span>${esc(label)}</span><input type="range" min="0" max="${max}" step="1" value="${esc(Math.round(v))}" data-f="${f}" data-k="${esc(n.key)}"><output>${esc(Math.round(v))}${unit}</output></label>`;
      };
      const flag = (f, label, live) => `<label class="fl"><input type="checkbox" data-f="${f}" data-k="${esc(n.key)}" ${pick(f, live) ? "checked" : ""}> ${esc(label)}</label>`;
      return `<div class="sbx-node"><h4>${esc(n.name)}</h4>
        <div class="flags">${flag("online", "узел онлайн", n.online)}${flag("llm_online", "LLM работает", n.llm_status === "online")}</div>
        ${n.has_gpu ? slider("gpu_temp_c", "GPU °C", n.gpu_temp, 120, "°") + slider("gpu_mem_percent", "видеопамять", n.gpu_mem, 100, "%") : ""}
        ${slider("cpu_percent", "CPU", n.cpu, 100, "%")}${slider("ram_percent", "ОЗУ", n.ram, 100, "%")}${slider("llm_latency_ms", "задержка", n.latency_ms, 3000, " мс")}
      </div>`;
    };
    return `<section class="card wide sandbox"><h2>Песочница «что если»</h2>
      <div class="muted small">Измените состояние узлов и пересчитайте: агент покажет оценки, маршрут, аномалии и решения для этого состояния. В хаб изменения не попадают.</div>
      <div class="sbx-grid">${(d.nodes || []).map(row).join("")}</div>
      <div class="sbx-act"><button type="button" class="btn primary" data-act="simulate">Пересчитать для этого состояния</button>
        ${d.simulated ? `<button type="button" class="btn" data-act="live">Вернуться к живым данным</button>` : ""}</div>
    </section>`;
  },

  page(d, st) {
    return this.summary(d) + `<div class="grid">${this.nodes(d)}${this.routing(d, st)}${this.anomalies(d)}${this.decisions(d)}${this.trends(d)}${this.history(st, d)}${this.sandbox(d, st)}</div>`;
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
  // sandbox — изменения, по которым посчитан показанный результат; draft — правки в форме, ещё не пересчитанные;
  // again — пользователь нажал что-то, пока шёл запрос: повторить сразу после него, а не терять нажатие
  st: { taskClass: "chat", sandbox: null, draft: {}, history: {}, auto: 30, visible: true, busy: false, again: false, data: null, timer: 0 },
  HISTORY_MAX: 40,

  // B16: панель открыта в песочнице, окно хаба ей недоступно. Хаб зовётся через мост оболочки (agentsys.js):
  // сообщение bf-agent-call с операцией агента, ответ bf-agent-reply. Прямой window.parent.api — для старой оболочки.
  hub() {
    try { if (window.parent !== window && typeof window.parent.api === "function") return window.parent.api.bind(window.parent); } catch (e) {}
    if (window.parent === window) return null;
    return (path, body) => Bridge.call(body && body.op, body && body.args);
  },

  $(id) { return document.getElementById(id); },

  banner(html, cls) {
    const b = this.$("banner");
    if (!html) { b.hidden = true; b.innerHTML = ""; return; }
    b.className = "banner " + (cls || ""); b.innerHTML = html; b.hidden = false;
  },

  async load() {
    const api = this.hub();
    if (!api) {
      this.$("app").innerHTML = `<div class="pad">Панель работает внутри хаба: откройте вкладку <a href="/#agents" target="_top">«Агентные системы»</a>.</div>`;
      return;
    }
    if (this.st.busy) { this.st.again = true; return; }
    this.st.busy = true;
    clearTimeout(this.st.timer);
    const sim = !!this.st.sandbox;
    try {
      const d = await api("/api/agents", { action: "call", id: "hub-optimizer", op: sim ? "simulate" : "plan",
        args: sim ? { task_class: this.st.taskClass, overrides: this.st.sandbox } : { task_class: this.st.taskClass } });
      if (!sim) this.remember(d);
      this.st.data = d;
      this.render();
      this.banner(sim ? "Песочница: расчёт для изменённого вручную состояния. Автообновление на паузе." : "", "sim");
    } catch (e) {
      this.banner("Не удалось получить ответ агента: " + esc(e.message), "err");
    } finally {
      this.st.busy = false;
      if (this.st.again) { this.st.again = false; this.load(); } else this.schedule();
    }
  },

  remember(d) {
    for (const s of d.report?.scores || []) {
      const h = this.st.history[s.key] = this.st.history[s.key] || [];
      if (num(s.score)) h.push(s.score);
      if (h.length > this.HISTORY_MAX) h.shift();
    }
  },

  render() {
    const d = this.st.data; if (!d) return;
    this.$("app").innerHTML = View.page(d, this.st);
    const ts = d.telemetry_ts ? new Date(d.telemetry_ts) : null;
    this.$("live").textContent = (d.simulated ? "песочница · " : "") + (ts && !isNaN(ts) ? "показания " + ts.toLocaleTimeString("ru-RU") : "—");
  },

  schedule() {
    clearTimeout(this.st.timer);
    if (this.st.auto > 0 && this.st.visible && !this.st.sandbox) this.st.timer = setTimeout(() => this.load(), this.st.auto * 1000);
  },

  // правка в форме песочницы → черновик (форму перерисовывает автообновление, черновик остаётся)
  remember_draft(el) {
    const k = el.dataset.k, f = el.dataset.f;
    (this.st.draft[k] = this.st.draft[k] || {})[f] = el.type === "checkbox" ? el.checked : Number(el.value);
  },

  // в расчёт уходят только поля, отличные от живых показаний
  collectSandbox() {
    const live = Object.fromEntries((this.st.data?.nodes || []).map(n => [n.key, n]));
    const all = {};
    for (const src of [this.st.sandbox || {}, this.st.draft]) for (const [k, f] of Object.entries(src)) all[k] = { ...(all[k] || {}), ...f };
    const out = {};
    for (const [k, fields] of Object.entries(all)) {
      const n = live[k] || {};
      const base = { online: n.online, llm_online: n.llm_status === "online", gpu_temp_c: n.gpu_temp, gpu_mem_percent: n.gpu_mem,
                     cpu_percent: n.cpu, ram_percent: n.ram, llm_latency_ms: n.latency_ms };
      for (const [f, v] of Object.entries(fields)) {
        // нет показаний — ползунок стоит на 0, и этот ноль не считается изменением
        const same = typeof v === "boolean" ? v === !!base[f] : num(base[f]) ? Math.round(base[f]) === v : v === 0;
        if (!same) (out[k] = out[k] || {})[f] = v;
      }
    }
    return out;
  },

  bind() {
    document.addEventListener("click", (e) => {
      const tc = e.target.closest("[data-tc]");
      if (tc) { this.st.taskClass = tc.dataset.tc; this.load(); return; }
      const act = e.target.closest("[data-act]")?.dataset.act;
      if (act === "simulate") { const ov = this.collectSandbox(); this.st.sandbox = Object.keys(ov).length ? ov : null; this.st.draft = {}; this.load(); }
      if (act === "live") { this.st.sandbox = null; this.st.draft = {}; this.load(); }
    });
    document.addEventListener("input", (e) => {
      const el = e.target;
      if (!el.matches(".sandbox [data-f]")) return;
      this.remember_draft(el);
      if (el.type === "range") { const o = el.nextElementSibling; if (o) o.textContent = el.value + o.textContent.replace(/^[\d.]+/, ""); }
    });
    document.addEventListener("change", (e) => { if (e.target.matches(".sandbox input[type=checkbox][data-f]")) this.remember_draft(e.target); });
    this.$("auto").addEventListener("change", (e) => { this.st.auto = Number(e.target.value) || 0; this.schedule(); });
    this.$("refresh").addEventListener("click", () => this.load());
    window.addEventListener("message", (e) => {
      if (e.source !== window.parent || !e.data || e.data.type !== "bf-agent-visibility") return;
      const was = this.st.visible;
      this.st.visible = !!e.data.visible;
      if (this.st.visible && !was) this.load(); else this.schedule();
    });
  },

  start() { this.bind(); this.load(); },
};

if (typeof document !== "undefined" && document.getElementById("app")) App.start();
if (typeof globalThis !== "undefined") globalThis.HubOptView = View;
