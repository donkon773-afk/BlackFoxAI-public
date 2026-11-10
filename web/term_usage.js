// ---------------------------------------------------------------------------
// Вкладка «📊 Статистика» «Терминала» (#tpUsage, объект Usage) и счётчик токенов в шапке консоли.
// Данные — GET /api/usage?period=day|week|month|year|all[&since=<срез>] (usage_stats.py на хабе):
// вызовы и токены по нейронам за всё время работы хаба (чат, консилиум, конвейер, консоль, облако Sky).
// Счётчик: общий и по каждому нейрону; «💾 Сохранить срез» фиксирует значения на хабе, от среза можно
// считать заново («с момента среза»), «⤓ CSV» скачивает счётчик файлом.
// График — столбцы с накоплением по нейронам; палитра — 8 категориальных цветов (проверены на тёмной
// и светлой поверхности хаба), цвет закреплён за нейроном (localStorage["bf.usage.colors"]), девятый
// и дальше — «Другие». Рядом всегда таблица с теми же числами: цвет — не единственный носитель смысла.
// Имена нейронов — недоверенные данные: только через esc().
// ---------------------------------------------------------------------------
const Usage = {
  el: null,
  period: "week",
  metric: "tokens",          // tokens | calls
  since: "",                 // id среза, от которого считается счётчик ("" — за всё время)
  data: null,
  err: "",
  loading: false,
  timer: null,
  ro: null,
  colors: null,              // neuron id -> номер цвета 0..7
  POLL_MS: 20000,
  PERIODS: [["day", "День", "по часам, последние 24 часа"], ["week", "Неделя", "по дням, 7 дней"], ["month", "Месяц", "по дням, 30 дней"],
    ["year", "Год", "по месяцам, 12 месяцев"], ["all", "Всё время", "по месяцам с начала учёта"]],
  PAL: { dark: ["#3987e5", "#d95926", "#199e70", "#c98500", "#d55181", "#008300", "#9085e9", "#e66767"],
    light: ["#2a78d6", "#eb6834", "#1baf7a", "#eda100", "#e87ba4", "#008300", "#6250d6", "#e34948"] },

  // ---- чистые функции (tests/test_term_usage_ui.py) ---------------------------------------------
  fmt(n) {
    n = Number(n) || 0;
    const a = Math.abs(n), f = (v, d) => v.toLocaleString("ru-RU", { maximumFractionDigits: d });
    if (a >= 1e9) return f(n / 1e9, 2) + " млрд";
    if (a >= 1e6) return f(n / 1e6, 2) + " млн";
    if (a >= 1e4) return f(n / 1e3, 1) + " тыс.";
    return f(n, 0);
  },
  full(n) { return (Number(n) || 0).toLocaleString("ru-RU"); },
  sum(r) { return r ? (r.tokens_in || 0) + (r.tokens_out || 0) : 0; },

  // Счётчик по нейронам: за всё время или прирост после среза (since.totals). -> [{id,name,side,calls,ok,tokens_in,tokens_out,est,total}]
  counter(data) {
    if (!data) return [];
    const base = (data.since && data.since.totals) || {};
    const rows = [];
    for (const [id, r] of Object.entries(data.all_time || {})) {
      const b = base[id] || {};
      const d = (k) => Math.max(0, (r[k] || 0) - (b[k] || 0));
      const row = { id, name: r.name || id, side: r.side || (id.startsWith("sky:") ? "cloud" : "local"),
        calls: d("calls"), ok: d("ok"), tokens_in: d("tokens_in"), tokens_out: d("tokens_out"), est: d("est") };
      row.total = row.tokens_in + row.tokens_out;
      if (row.calls || row.total) rows.push(row);
    }
    return rows.sort((a, b) => b.total - a.total || b.calls - a.calls || a.name.localeCompare(b.name));
  },
  grand(rows) {
    const g = { calls: 0, ok: 0, tokens_in: 0, tokens_out: 0, est: 0, total: 0 };
    for (const r of rows) for (const k of Object.keys(g)) g[k] += r[k] || 0;
    return g;
  },

  csv(rows, label) {
    const q = (s) => /[",;\n\r]/.test(String(s)) ? '"' + String(s).replace(/"/g, '""') + '"' : String(s);
    const L = ["# " + label, "нейрон;имя;сторона;вызовов;успешных;токены_запрос;токены_ответ;токены_всего;оценено_вызовов"];
    for (const r of rows) L.push([r.id, r.name, r.side === "cloud" ? "облако" : "локальный", r.calls, r.ok, r.tokens_in, r.tokens_out, r.total, r.est].map(q).join(";"));
    const g = this.grand(rows);
    L.push(["ИТОГО", "", "", g.calls, g.ok, g.tokens_in, g.tokens_out, g.total, g.est].map(q).join(";"));
    return "﻿" + L.join("\r\n") + "\r\n";
  },

  // Закреплённые цвета: новый нейрон берёт первый свободный из 8, остальные — «Другие» (-1).
  colorOf(id) {
    if (!this.colors) {
      try { const v = JSON.parse(localStorage.getItem("bf.usage.colors") || "{}"); this.colors = v && typeof v === "object" && !Array.isArray(v) ? v : {}; }
      catch (e) { this.colors = {}; }
    }
    if (Number.isInteger(this.colors[id]) && this.colors[id] >= 0 && this.colors[id] < 8) return this.colors[id];
    const used = new Set(Object.values(this.colors));
    for (let i = 0; i < 8; i++) {
      if (!used.has(i)) {
        this.colors[id] = i;
        try { localStorage.setItem("bf.usage.colors", JSON.stringify(this.colors)); } catch (e) {}
        return i;
      }
    }
    return -1;
  },
  dark() { const t = typeof document !== "undefined" ? document.documentElement.dataset.theme : ""; return t !== "light"; },
  hex(slot) { return slot < 0 ? "var(--text-3)" : (this.dark() ? this.PAL.dark : this.PAL.light)[slot]; },

  // Серии графика: по нейрону на цвет, «Другие» — сумма остальных; порядок слоёв — по номеру цвета (стабильно).
  series(data, metric) {
    if (!data) return [];
    const k = metric === "calls" ? 2 : -1;
    const val = (v) => k >= 0 ? v[2] : v[0] + v[1];
    const n = (data.keys || []).length, out = new Map(), other = { id: "_other", name: "Другие", slot: -1, values: new Array(n).fill(0), members: [] };
    for (const nb of data.neurons || []) {
      const vals = (data.series[nb.id] || []).map(val);
      if (!vals.some(v => v > 0)) continue;
      const slot = this.colorOf(nb.id);
      if (slot < 0) { vals.forEach((v, i) => { other.values[i] += v; }); other.members.push(nb.name); continue; }
      out.set(nb.id, { id: nb.id, name: nb.name, side: nb.side, slot, values: vals });
    }
    const list = [...out.values()].sort((a, b) => a.slot - b.slot);
    if (other.members.length) list.push(other);
    return list;
  },

  niceMax(v) {
    if (v <= 0) return 1;
    // шаги делятся на 4 линии сетки без длинных дробей: 1007 → 1200 (по 300), а не 2000
    const p = Math.pow(10, Math.floor(Math.log10(v))), m = v / p;
    return ([1, 1.2, 1.6, 2, 2.4, 3, 4, 5, 6, 8, 10].find(s => m <= s + 1e-9) || 10) * p;
  },

  // Верхний сегмент столбца — со скруглёнными верхними углами (r ≤ 4), остальные — прямоугольники.
  barPath(x, y, w, h, round) {
    const r = round ? Math.min(4, w / 2, h) : 0;
    if (!r) return `M${x},${y}h${w}v${h}h${-w}z`;
    return `M${x},${y + h}V${y + r}Q${x},${y} ${x + r},${y}H${x + w - r}Q${x + w},${y} ${x + w},${y + r}V${y + h}z`;
  },

  chartSvg(data, metric, width) {
    const ser = this.series(data, metric), labels = data.labels || [], n = labels.length;
    const W = Math.max(280, Math.round(width || 640)), H = 240, L = 54, R = 10, T = 12, B = 28;
    const pw = W - L - R, ph = H - T - B, col = pw / Math.max(1, n);
    const totals = labels.map((_, i) => ser.reduce((s, x) => s + x.values[i], 0));
    const max = this.niceMax(Math.max(0, ...totals));
    const y = (v) => T + ph - (v / max) * ph;
    let g = "";
    for (let t = 0; t <= 4; t++) {
      const v = (max / 4) * t, yy = Math.round(y(v)) + 0.5;
      g += `<line x1="${L}" x2="${W - R}" y1="${yy}" y2="${yy}" class="us-grid${t ? "" : " base"}"/>` +
        `<text x="${L - 6}" y="${yy + 3.5}" class="us-ax" text-anchor="end">${esc(this.fmt(v))}</text>`;
    }
    const step = Math.max(1, Math.ceil(n / Math.max(1, Math.floor(pw / 46))));      // подписи по оси X не налезают
    const bw = Math.max(2, Math.min(28, col * 0.62)), gap = 2;
    let bars = "", hits = "";
    for (let i = 0; i < n; i++) {
      const x = L + col * i + (col - bw) / 2;
      if (i % step === 0 || i === n - 1) g += `<text x="${(L + col * i + col / 2).toFixed(1)}" y="${H - 9}" class="us-ax" text-anchor="middle">${esc(labels[i])}</text>`;
      let acc = 0;
      const segs = ser.map((s) => ({ s, v: s.values[i] })).filter(e => e.v > 0);
      segs.forEach((e, k) => {
        const y0 = y(acc), y1 = y(acc + e.v);
        acc += e.v;
        const top = k === segs.length - 1, h = Math.max(0, y0 - y1 - (top ? 0 : gap));
        if (h <= 0.3) return;
        bars += `<path d="${this.barPath(x.toFixed(1) * 1, (y1 + (top ? 0 : gap)).toFixed(1) * 1, bw.toFixed(1) * 1, h.toFixed(1) * 1, top)}" fill="${this.hex(e.s.slot)}"/>`;
      });
      hits += `<rect class="us-hit" data-i="${i}" x="${(L + col * i).toFixed(1)}" y="${T}" width="${col.toFixed(1)}" height="${ph}" tabindex="0" ` +
        `aria-label="${esc(labels[i] + ": " + this.fmt(totals[i]) + (metric === "calls" ? " вызовов" : " токенов"))}"/>`;
    }
    return `<svg class="us-svg" viewBox="0 0 ${W} ${H}" width="${W}" height="${H}" role="img" aria-label="${esc((metric === "calls" ? "Вызовы" : "Токены") + " по нейронам")}">${g}${bars}${hits}</svg>`;
  },

  tipHtml(data, metric, i) {
    const ser = this.series(data, metric), rows = ser.map(s => ({ s, v: s.values[i] })).filter(e => e.v > 0).sort((a, b) => b.v - a.v);
    const total = rows.reduce((t, e) => t + e.v, 0), unit = metric === "calls" ? "вызовов" : "токенов";
    return `<div class="us-tip-h">${esc((data.labels || [])[i] || "")} · ${esc(this.full(total))} ${unit}</div>` +
      (rows.length ? rows.map(e => `<div class="us-tip-r"><i style="background:${this.hex(e.s.slot)}"></i><span>${esc(e.s.name)}</span><b>${esc(this.full(e.v))}</b></div>`).join("")
        : `<div class="small muted">нет вызовов</div>`);
  },

  // ---- загрузка ---------------------------------------------------------------------------------
  live() { return typeof UI !== "undefined" && UI.tab === "terminal"; },
  async load() {
    if (this.loading) return;
    this.loading = true;
    try {
      const q = "/api/usage?period=" + encodeURIComponent(this.period) + (this.since ? "&since=" + encodeURIComponent(this.since) : "");
      this.data = await api(q);
      this.err = "";
    } catch (e) {
      if (this.since && /срез не найден/.test((e && e.message) || "")) { this.since = ""; this.saveSince(); this.loading = false; return this.load(); }
      this.err = (e && e.message) || "не удалось загрузить статистику";
    } finally {
      this.loading = false;
    }
    this.render();
    if (typeof Con !== "undefined" && typeof Con.renderTop === "function") Con.renderTop();
  },
  schedule() {
    if (this.timer) clearTimeout(this.timer);
    this.timer = null;
    if (!this.live()) return;
    this.timer = setTimeout(() => { this.timer = null; this.load().finally(() => this.schedule()); },
      typeof document !== "undefined" && document.hidden ? this.POLL_MS * 3 : this.POLL_MS);
  },
  soon() {                                  // задание консоли завершилось — обновить счётчик чуть позже
    if (this.soonT) return;
    this.soonT = setTimeout(() => { this.soonT = null; this.load(); }, 1500);
  },
  saveSince() { try { localStorage.setItem("bf.usage.since", this.since); } catch (e) {} },

  // ---- монтирование -----------------------------------------------------------------------------
  mount(el) {
    if (!el) return;
    this.el = el;
    try { this.since = localStorage.getItem("bf.usage.since") || ""; const p = localStorage.getItem("bf.usage.period"); if (this.PERIODS.some(e => e[0] === p)) this.period = p; } catch (e) {}
    el.innerHTML = `<div class="us"><div class="us-head" id="usHead"></div><div class="us-body" id="usBody"></div></div>`;
    el.addEventListener("click", (ev) => this.onClick(ev));
    el.addEventListener("change", (ev) => this.onChange(ev));
    const show = (ev) => { const h = ev.target.closest && ev.target.closest(".us-hit"); if (h) this.tip(h); };
    el.addEventListener("mouseover", show);
    el.addEventListener("focusin", show);
    el.addEventListener("mouseleave", () => this.tip(null));
    el.addEventListener("focusout", (ev) => { if (!el.contains(ev.relatedTarget)) this.tip(null); });
    if (typeof ResizeObserver !== "undefined") {
      let w = 0;
      this.ro = new ResizeObserver(() => { const nw = Math.round(el.clientWidth); if (nw && Math.abs(nw - w) > 24) { w = nw; this.renderChart(); } });
      this.ro.observe(el);
    }
    if (typeof Term !== "undefined" && typeof Term.on === "function") {
      Term.on("sub", () => { this.load(); this.schedule(); });
      Term.on("leave", () => { if (this.timer) clearTimeout(this.timer); this.timer = null; });
    }
    this.render();
    this.load();
    this.schedule();
  },

  onClick(ev) {
    const b = ev.target.closest && ev.target.closest("[data-us]");
    if (!b || b.disabled) return;
    const a = b.dataset.us;
    if (a === "period") { this.period = b.dataset.p; try { localStorage.setItem("bf.usage.period", this.period); } catch (e) {} this.render(); this.load(); }
    else if (a === "metric") { this.metric = b.dataset.m === "calls" ? "calls" : "tokens"; this.render(); }
    else if (a === "reload") this.load();
    else if (a === "save") this.askSnapshot();
    else if (a === "csv") this.download();
    else if (a === "from") { this.since = b.dataset.id || ""; this.saveSince(); this.load(); }
    else if (a === "del") this.delSnapshot(b.dataset.id);
  },
  onChange(ev) {
    const t = ev.target;
    if (t.dataset && t.dataset.us === "since") { this.since = t.value; this.saveSince(); this.load(); }
  },

  askSnapshot() {
    if (typeof UI === "undefined" || typeof UI.modal !== "function") return;
    UI.modal("💾 Сохранить срез счётчика",
      `<p class="small muted" style="margin:0 0 10px;line-height:1.5">Хаб запомнит текущие значения счётчика — общий итог и каждый нейрон. ` +
      `От среза можно потом считать заново («с момента среза»), сами данные при этом не стираются.</p>` +
      `<input type="text" id="usSnapName" maxlength="60" style="width:100%" placeholder="Название, например «до теста консилиума»">`,
      async () => {
        const inp = typeof $ === "function" ? $("usSnapName") : null;
        try {
          const r = await api("/api/usage/snapshot", { name: inp ? inp.value.trim() : "" });
          UI.toast("Срез сохранён: " + esc(r.snapshot.name), "ok", 2000);
        } catch (e) { UI.toast("Не удалось сохранить срез: " + esc(e.message || "ошибка"), "err", 4000); }
        this.load();
      }, "Сохранить");
  },
  delSnapshot(id) {
    const s = ((this.data && this.data.snapshots) || []).find(e => e.id === id);
    if (!s || typeof UI === "undefined") return;
    UI.confirm("Удалить срез", `Удалить срез «${esc(s.name)}»? Данные учёта не пострадают.`, async () => {
      try { await api("/api/usage/snapshot_delete", { id }); if (this.since === id) { this.since = ""; this.saveSince(); } }
      catch (e) { UI.toast("Не удалось удалить: " + esc(e.message || "ошибка"), "err"); }
      this.load();
    }, "Удалить");
  },
  download() {
    const rows = this.counter(this.data);
    const s = this.data && this.data.since;
    const label = s ? `Счётчик токенов BlackFox с момента среза «${s.name}» (${s.ts})` : "Счётчик токенов BlackFox за всё время";
    try {
      const url = URL.createObjectURL(new Blob([this.csv(rows, label + " · выгружено " + new Date().toLocaleString("ru-RU"))], { type: "text/csv;charset=utf-8" }));
      const a = document.createElement("a");
      const d = new Date(), p = (n) => String(n).padStart(2, "0");
      a.href = url;
      a.download = `blackfox-tokens-${d.getFullYear()}${p(d.getMonth() + 1)}${p(d.getDate())}-${p(d.getHours())}${p(d.getMinutes())}.csv`;
      document.body.appendChild(a); a.click(); a.remove();
      setTimeout(() => URL.revokeObjectURL(url), 4000);
    } catch (e) { UI.toast("Не удалось сохранить файл: " + esc(e.message || "ошибка"), "err"); }
  },

  // ---- отрисовка ------------------------------------------------------------------------------------
  render() {
    if (!this.el || typeof document === "undefined") return;
    const head = $("usHead"), body = $("usBody");
    const snaps = (this.data && this.data.snapshots) || [];
    if (head) head.innerHTML = `<div class="us-bar"><b class="us-title">📊 Использование моделей</b>` +
      `<div class="seg mini" role="group" aria-label="Период">` + this.PERIODS.map(([p, l, tip]) =>
        `<button type="button" data-us="period" data-p="${p}" class="${this.period === p ? "active" : ""}" title="${esc(tip)}" aria-pressed="${this.period === p}">${l}</button>`).join("") + `</div>` +
      `<div class="seg mini" role="group" aria-label="Что считать"><button type="button" data-us="metric" data-m="tokens" class="${this.metric === "tokens" ? "active" : ""}">Токены</button>` +
      `<button type="button" data-us="metric" data-m="calls" class="${this.metric === "calls" ? "active" : ""}">Вызовы</button></div>` +
      `<span class="grow"></span><button type="button" class="btn sm ghost" data-us="reload" title="Обновить сейчас">⟳</button></div>` +
      (this.err ? `<div class="con-errline">⚠ ${esc(this.err)}</div>` : "");
    if (!body) return;
    // опрос раз в 20 с: без изменений не перерисовываем — иначе сворачивались бы раскрытые списки и подсказка
    const sig = JSON.stringify([this.data, this.period, this.metric, this.since, this.err, this.dark()]);
    if (sig === this.sig && body.childElementCount) return;
    this.sig = sig;
    const wasOpen = !!(body.querySelector(".us-models") || {}).open;
    if (!this.data) { body.innerHTML = `<div class="small muted us-empty">${this.err ? "" : "Загружаем статистику…"}</div>`; return; }
    const rows = this.counter(this.data), g = this.grand(rows), since = this.data.since;
    const sel = `<select class="sm" data-us="since" aria-label="Отсчёт счётчика"><option value="">за всё время</option>` +
      snaps.slice().reverse().map(s => `<option value="${esc(s.id)}"${s.id === this.since ? " selected" : ""}>с момента среза «${esc(s.name)}»</option>`).join("") + `</select>`;
    const tile = (label, v, sub) => `<div class="us-tile"><div class="us-tl">${label}</div><div class="us-tv" title="${esc(this.full(v))}">${esc(this.fmt(v))}</div>${sub ? `<div class="us-ts small muted">${sub}</div>` : ""}</div>`;
    const estShare = g.calls ? Math.round((g.est / g.calls) * 100) : 0;
    let h = `<section class="us-card"><div class="us-card-h"><b>🪙 Счётчик токенов</b>${sel}<span class="grow"></span>` +
      `<button type="button" class="btn sm" data-us="save" title="Запомнить текущие значения на хабе">💾 Сохранить срез</button>` +
      `<button type="button" class="btn sm ghost" data-us="csv"${rows.length ? "" : " disabled"} title="Скачать счётчик таблицей">⤓ CSV</button></div>` +
      (since ? `<div class="small muted">Прирост после среза «${esc(since.name)}» от ${esc(typeof fmtDate === "function" ? fmtDate(since.ts) : since.ts)}${since.by ? " (" + esc(since.by) + ")" : ""}.</div>` : "") +
      `<div class="us-tiles">` + tile("Всего токенов", g.total, `запрос ${esc(this.fmt(g.tokens_in))} · ответ ${esc(this.fmt(g.tokens_out))}`) +
      tile("Вызовов", g.calls, g.calls - g.ok ? `неудачных ${esc(this.fmt(g.calls - g.ok))}` : "все успешные") +
      tile("Нейронов", rows.length, `локальных ${rows.filter(r => r.side !== "cloud").length} · облачных ${rows.filter(r => r.side === "cloud").length}`) + `</div>` +
      (estShare ? `<div class="small muted">У ${estShare}% вызовов модель не сообщила число токенов — для них оно оценено по длине текста (≈3 символа на токен).</div>` : "") +
      this.tableHtml(rows, g) + `</section>`;
    const per = this.data.period_grand || {}, pname = (this.PERIODS.find(p => p[0] === this.period) || [])[1] || "";
    h += `<section class="us-card"><div class="us-card-h"><b>📈 ${esc(pname)}: ${this.metric === "calls" ? "вызовы" : "токены"} по нейронам</b><span class="grow"></span>` +
      `<span class="small muted">за период: ${esc(this.fmt(this.sum(per)))} токенов · ${esc(this.fmt(per.calls || 0))} вызовов</span></div>` +
      `<div class="us-legend" id="usLegend"></div><div class="us-chart" id="usChart"></div><div class="us-tip" id="usTip" hidden></div>` + this.modelsHtml() + `</section>`;
    h += this.snapsHtml(snaps);
    body.innerHTML = h;
    const md = body.querySelector(".us-models");
    if (md && wasOpen) md.open = true;
    this.renderChart();
  },

  tableHtml(rows, g) {
    if (!rows.length) return `<div class="small muted us-empty">Пока ни одного вызова${this.data.since ? " после этого среза" : ""}. Счёт идёт с момента, когда хаб получил учёт: каждый ответ локального узла и облачной нейросети.</div>`;
    const max = Math.max(1, ...rows.map(r => r.total));
    return `<div class="us-tablewrap"><table class="us-table"><thead><tr><th>Нейрон</th><th>Вызовов</th><th>Запрос</th><th>Ответ</th><th>Всего</th><th class="us-share">Доля</th></tr></thead><tbody>` +
      rows.map(r => {
        const slot = this.colorOf(r.id);
        return `<tr><td><span class="us-sw" style="background:${this.hex(slot)}"></span>${esc(r.name)} <span class="small muted">${r.side === "cloud" ? "облако" : "локальный"}</span></td>` +
          `<td>${esc(this.full(r.calls))}</td><td>${esc(this.full(r.tokens_in))}</td><td>${esc(this.full(r.tokens_out))}</td><td><b>${esc(this.full(r.total))}</b></td>` +
          `<td class="us-share"><span class="us-bar-c"><i style="width:${(r.total / max * 100).toFixed(1)}%"></i></span>${g.total ? Math.round(r.total / g.total * 100) : 0}%</td></tr>`;
      }).join("") +
      `</tbody><tfoot><tr><td>Итого</td><td>${esc(this.full(g.calls))}</td><td>${esc(this.full(g.tokens_in))}</td><td>${esc(this.full(g.tokens_out))}</td><td><b>${esc(this.full(g.total))}</b></td><td class="us-share"></td></tr></tfoot></table></div>`;
  },

  modelsHtml() {
    const ms = (this.data.models || []).slice(0, 30), names = new Map((this.data.neurons || []).map(n => [n.id, n.name]));
    if (!ms.length) return "";
    return `<details class="us-models"><summary>Модели за период (${ms.length})</summary><div class="us-tablewrap"><table class="us-table"><thead><tr><th>Модель</th><th>Нейрон</th><th>Вызовов</th><th>Запрос</th><th>Ответ</th></tr></thead><tbody>` +
      ms.map(m => `<tr><td class="mono">${esc(m.model)}</td><td>${esc(names.get(m.neuron) || m.neuron)}</td><td>${esc(this.full(m.calls))}</td><td>${esc(this.full(m.tokens_in))}</td><td>${esc(this.full(m.tokens_out))}</td></tr>`).join("") +
      `</tbody></table></div></details>`;
  },

  snapsHtml(snaps) {
    if (!snaps.length) return "";
    return `<section class="us-card"><div class="us-card-h"><b>💾 Сохранённые срезы</b><span class="small muted">· ${snaps.length}</span></div><div class="us-snaps">` +
      snaps.slice().reverse().map(s => `<div class="us-snap${s.id === this.since ? " on" : ""}"><b>${esc(s.name)}</b>` +
        `<span class="small muted">${esc(typeof fmtDate === "function" ? fmtDate(s.ts) : s.ts)}${s.by ? " · " + esc(s.by) : ""}</span>` +
        `<span class="small">на тот момент: ${esc(this.fmt(this.sum(s.grand)))} токенов · ${esc(this.fmt((s.grand || {}).calls || 0))} вызовов</span><span class="grow"></span>` +
        (s.id === this.since ? `<button type="button" class="btn sm" data-us="from" data-id="">считать за всё время</button>`
          : `<button type="button" class="btn sm ghost" data-us="from" data-id="${esc(s.id)}">считать от него</button>`) +
        `<button type="button" class="btn sm ghost danger" data-us="del" data-id="${esc(s.id)}" aria-label="Удалить срез">🗑</button></div>`).join("") + `</div></section>`;
  },

  renderChart() {
    const box = typeof $ === "function" ? $("usChart") : null, leg = typeof $ === "function" ? $("usLegend") : null;
    if (!box || !this.data) return;
    const ser = this.series(this.data, this.metric);
    if (leg) leg.innerHTML = ser.length ? ser.map(s => `<span title="${esc(s.members ? s.members.join(", ") : s.name)}"><i style="background:${this.hex(s.slot)}"></i>${esc(s.name)}</span>`).join("") : "";
    if (!ser.length) { box.innerHTML = `<div class="small muted us-empty">За этот период вызовов не было.</div>`; return; }
    box.innerHTML = this.chartSvg(this.data, this.metric, box.clientWidth || 640);
  },

  tip(hit) {
    const t = typeof $ === "function" ? $("usTip") : null;
    if (!t) return;
    if (!hit || !this.data) { t.hidden = true; return; }
    const i = Number(hit.dataset.i);
    t.innerHTML = this.tipHtml(this.data, this.metric, i);
    t.hidden = false;
    const card = t.parentElement, cr = card.getBoundingClientRect(), hr = hit.getBoundingClientRect();
    let x = hr.left - cr.left + hr.width / 2 + 10;
    if (x + t.offsetWidth > card.clientWidth - 6) x = hr.left - cr.left + hr.width / 2 - t.offsetWidth - 10;
    t.style.left = Math.max(6, Math.round(x)) + "px";
    t.style.top = Math.round(hr.top - cr.top + 8) + "px";
  },
};

// ---- счётчик токенов в шапке консоли (Con из term_console.js) ------------------------------------------
Object.assign(Con, {
  // Токены текущей сессии вкладки: сумма по заданиям консоли на экране (локальные узлы считают сами, облако — по ответу API).
  sessionTokens() {
    let t = 0;
    for (const j of this.jobs.values()) t += (Number(j.tokens_in) || 0) + (Number(j.tokens_out) || 0);
    return t;
  },
  tokHtml() {
    const d = typeof Usage !== "undefined" ? Usage.data : null, sess = this.sessionTokens();
    if (!d && !sess) return "";
    const rows = d ? Usage.counter(d) : [], g = Usage.grand(rows);
    const tip = (d ? (d.since ? `С момента среза «${d.since.name}»` : "За всё время") + `: ${Usage.full(g.total)} токенов (запрос ${Usage.full(g.tokens_in)}, ответ ${Usage.full(g.tokens_out)}), ${Usage.full(g.calls)} вызовов` : "") +
      (sess ? `\nВ этой вкладке: ${Usage.full(sess)} токенов` : "") + "\nНажмите — счётчик по нейронам и графики";
    return `<button type="button" class="con-tok" data-tok="open" title="${esc(tip)}">🪙 ${d ? esc(Usage.fmt(g.total)) : "—"}${sess ? ` <span class="muted">· сессия ${esc(Usage.fmt(sess))}</span>` : ""}</button>`;
  },
  tokAct(a) {
    if (a === "open" && typeof Term !== "undefined" && typeof Term.showSub === "function") Term.showSub("usage");
  },
});
