/* Панель у чата вкладки «Модели»: спидометры чтения и генерации токенов и загрузка машины (GPU, память, ОЗУ, CPU, диск).
   Сворачивается в узкую полосу. Скорости берутся из /api/models/live, пока идёт ответ, потом из самого ответа.
   «≈» — движок скорость не сообщил, хаб оценил её по приходу кусков ответа. */
"use strict";

const SPEED_SCALES = [10, 20, 50, 100, 200, 500, 1000, 2000, 5000, 10000, 20000, 50000];
const LOAD_POINTS = 60;

Object.assign(Models, {
  mon: { timer: null, busy: false, liveId: "", liveNode: "", runs: {}, peaks: {}, load: {}, hist: {} },

  monOpen() { const v = this.store("monitor"); return v == null ? innerWidth >= 1200 : !!v; },
  monHtml() { return '<aside class="ms-mon" id="msMon" aria-label="Скорость и нагрузка"></aside>'; },
  monToggle() { this.store("monitor", !this.monOpen()); this.monBuild(); this.monSchedule(0); },

  // каркас с кнопкой строится один раз на открытие чата, дальше меняется только тело — фокус с кнопки не пропадает
  monBuild() {
    const box = $("msMon"); if (!box) return;
    const open = this.monOpen();
    box.className = "ms-mon" + (open ? "" : " min");
    box.innerHTML = `<div class="ms-mon-h">${open ? "<b>Нагрузка</b>" : ""}
        <button type="button" class="btn sm ghost" data-a="monToggle" aria-expanded="${open}" title="${open ? "Свернуть панель" : "Развернуть: скорость и нагрузка"}" aria-label="${open ? "Свернуть панель нагрузки" : "Развернуть панель нагрузки"}">${open ? "⟩" : "⟨"}</button></div>
      <div class="ms-mon-b" id="msMonBody"></div>`;
    this.monRender();
  },
  monStart() { this.monBuild(); this.monSchedule(0); },
  monSchedule(ms) {
    clearTimeout(this.mon.timer);
    this.mon.timer = setTimeout(() => this.monTick(), ms);
  },
  async monTick() {
    if (!$("msMon") || (typeof UI !== "undefined" && UI.tab !== "models")) { this.mon.timer = null; return; }
    const node = this.node;
    if (!document.hidden && node && !this.mon.busy) {
      this.mon.busy = true;
      const rid = this.mon.liveId && this.mon.liveNode === node ? this.mon.liveId : "";
      try {
        const r = await api(`/api/models/live?node_key=${encodeURIComponent(node)}${rid ? "&id=" + rid : ""}`);
        // пока шёл запрос, ответ мог прийти целиком — тогда итоговые цифры новее этих
        if (r.run && this.mon.liveId === rid) this.monRun(node, r.run);
        this.monLoad(node, r.load || {});
      } catch (e) { this.monLoad(node, { online: false, error: e.message }); }
      this.mon.busy = false;
      this.monRender();
    }
    this.monSchedule(this.mon.liveId ? 700 : this.monOpen() ? 2000 : 4000);
  },

  monBegin(node) {
    this.mon.liveId = "m" + Date.now().toString(36) + Math.random().toString(36).slice(2, 10);
    this.mon.liveNode = node;
    this.mon.runs[node] = { phase: "reading", tokens: 0, elapsed_s: 0 };
    this.monRender();
    this.monSchedule(250);
    return this.mon.liveId;
  },
  monEnd(node, speed, error) {
    this.mon.liveId = "";
    if (speed) this.monRun(node, speed);
    else this.mon.runs[node] = { phase: "done", error: error || "нет данных о скорости", tokens: 0 };
    this.monRender();
  },
  monRun(node, run) {
    this.mon.runs[node] = run;
    const peak = this.mon.peaks[node] = this.mon.peaks[node] || { read: 0, gen: 0 };
    peak.read = Math.max(peak.read, Number(run.read_tps) || 0);
    peak.gen = Math.max(peak.gen, Number(run.gen_tps) || 0);
  },
  monLoad(node, load) {
    this.mon.load[node] = load;
    if (!load.online) return;
    const h = this.mon.hist[node] = this.mon.hist[node] || {};
    this.monRows(load).forEach(r => {
      const list = h[r.id] = h[r.id] || [];
      list.push(r.percent || 0);
      if (list.length > LOAD_POINTS) list.shift();
    });
  },

  // строки загрузки: что показать и сколько процентов от предела это занимает
  monRows(load) {
    const rows = [], gpus = load.gpus || [], gb = (v) => (Number(v) || 0).toFixed(1);
    const pct = (v) => v == null ? null : Math.max(0, Math.min(100, Number(v) || 0));
    gpus.forEach((g, i) => {
      const n = gpus.length > 1 ? " " + (i + 1) : "";
      rows.push({ id: "gpu" + i, short: "G", label: "GPU" + n, title: g.name || "", percent: pct(g.util_percent), text: `${Math.round(g.util_percent || 0)} %${g.temp_c ? " · " + Math.round(g.temp_c) + " °C" : ""}` });
      if (g.mem_total_mb) rows.push({ id: "vram" + i, short: "V", label: (g.unified ? "Общая память" : "Память GPU") + n, title: g.name || "", percent: pct(g.mem_used_mb / g.mem_total_mb * 100), text: `${gb(g.mem_used_mb / 1024)} / ${gb(g.mem_total_mb / 1024)} ГБ` });
    });
    const ram = load.ram || {};
    if (ram.total_gb) rows.push({ id: "ram", short: "О", label: "ОЗУ", percent: pct(ram.percent), text: `${gb(ram.used_gb)} / ${gb(ram.total_gb)} ГБ` });
    if (load.cpu != null) rows.push({ id: "cpu", short: "Ц", label: "ЦП", percent: pct(load.cpu), text: `${Math.round(load.cpu)} %` });
    const d = load.disk_io;
    if (d) rows.push({ id: "disk", short: "Д", label: "Диск", percent: pct(d.busy_percent), text: `чт ${this.monNum(d.read_mb_s)} · зп ${this.monNum(d.write_mb_s)} МБ/с`, title: d.busy_percent == null ? "" : "Занятость самого загруженного диска: " + Math.round(d.busy_percent) + " %" });
    return rows;
  },
  monNum(v) { v = Number(v) || 0; return v >= 100 ? String(Math.round(v)) : v.toFixed(1).replace(".", ","); },

  monGauge(label, value, exact, peak, live) {
    const max = SPEED_SCALES.find(s => s >= Math.max(peak, Number(value) || 0)) || SPEED_SCALES[SPEED_SCALES.length - 1];
    const has = value != null, frac = has ? Math.min(1, value / max) : 0;
    const text = has ? (exact ? "" : "≈") + this.monNum(value) : "—";
    return `<figure class="ms-gauge${live ? " live" : ""}" title="${esc(label)}: ${esc(text)} токенов в секунду${has && !exact ? " (оценка хаба)" : ""}">
      <svg viewBox="0 0 120 72" role="img" aria-label="${esc(label)} ${esc(text)} ток/с">
        <path class="track" d="M10 62 A50 50 0 0 1 110 62" pathLength="100"/>
        <path class="value" d="M10 62 A50 50 0 0 1 110 62" pathLength="100" stroke-dasharray="${(frac * 100).toFixed(1)} 100" ${frac ? "" : 'visibility="hidden"'}/>
        <line class="needle" x1="60" y1="62" x2="60" y2="22" transform="rotate(${(frac * 180 - 90).toFixed(1)} 60 62)" ${has ? "" : 'visibility="hidden"'}/>
        <circle cx="60" cy="62" r="4"/>
        <text x="10" y="71">0</text><text x="110" y="71" text-anchor="end">${max}</text>
      </svg>
      <figcaption><b class="mono">${esc(text)}</b><span>${esc(label)}, ток/с</span></figcaption></figure>`;
  },
  monStatus(run) {
    if (!run) return "Скорости появятся, когда модель начнёт отвечать.";
    const sec = (ms) => this.monNum(ms / 1000) + " с";
    if (run.error) return "Запрос не удался.";
    if (run.phase === "reading") return `Читает промпт${run.read_total && run.read_done != null ? " · " + Math.min(100, Math.round(run.read_done / run.read_total * 100)) + " %" : ""} · ${this.monNum(run.elapsed_s)} с`;
    if (run.phase === "generating") return `Генерирует · ${Number(run.tokens) || 0} ток.`;
    return ["Последний ответ", run.ttft_ms != null && "первый токен через " + sec(run.ttft_ms), run.prompt_tokens && `промпт ${Number(run.prompt_tokens)} ток.`, run.cache_tokens && `из кэша ${Number(run.cache_tokens)}`, run.tokens && `ответ ${Number(run.tokens)} ток.`].filter(Boolean).join(" · ");
  },
  monSpark(list) {
    if (!list || list.length < 2) return "";
    const step = 100 / (LOAD_POINTS - 1), from = LOAD_POINTS - list.length;
    return `<svg class="ms-spark" viewBox="0 0 100 20" preserveAspectRatio="none" aria-hidden="true"><polyline points="${list.map((v, i) => ((from + i) * step).toFixed(1) + "," + (19 - v * 0.18).toFixed(1)).join(" ")}"/></svg>`;
  },
  monRender() {
    const body = $("msMonBody"); if (!body) return;
    const node = this.node, run = this.mon.runs[node], load = this.mon.load[node], peak = this.mon.peaks[node] || { read: 0, gen: 0 };
    const rows = load && load.online ? this.monRows(load) : [];
    const level = (p) => p >= 95 ? "err" : p >= 80 ? "warn" : "";
    if (!this.monOpen()) {
      const mini = (label, v, exact) => `<div class="ms-mon-mini" title="${label}, ток/с"><small>${label}</small><b class="mono">${v == null ? "—" : (exact ? "" : "≈") + Math.round(v)}</b></div>`;
      // в узкой полосе только то, что помещается: две скорости и столбики загрузки с буквой (подробности — в подсказке)
      body.innerHTML = mini("чт", run && run.read_tps, run && run.read_exact) + mini("ген", run && run.gen_tps, run && run.gen_exact)
        + `<div class="ms-mon-bars">${rows.filter(r => r.percent != null).map(r => `<div class="ms-mon-v ${level(r.percent)}" title="${esc(r.label)}: ${esc(r.text)}"><i style="height:${r.percent}%"></i><small>${r.short}</small></div>`).join("")}</div>`;
      return;
    }
    const hist = this.mon.hist[node] || {};
    const gauges = this.monGauge("Чтение", run ? run.read_tps ?? null : null, run && run.read_exact, peak.read, run && run.phase === "reading")
      + this.monGauge("Генерация", run ? run.gen_tps ?? null : null, run && run.gen_exact, peak.gen, run && run.phase === "generating");
    const meters = rows.map(r => `<div class="ms-meter ${level(r.percent)}" title="${esc(r.title || r.label)}">
        <div class="ms-meter-h"><span>${esc(r.label)}</span><b class="mono">${esc(r.text)}</b></div>
        <div class="bar">${r.percent == null ? "" : `<i style="width:${r.percent}%"></i>`}</div>${this.monSpark(hist[r.id])}</div>`).join("");
    const note = !load ? "Получаю нагрузку…" : !load.online ? "Узел не отдаёт телеметрию." : !load.disk_io ? "Диск: нет данных. Нужен свежий агент узла." : "";
    body.innerHTML = `<div class="ms-gauges">${gauges}</div><div class="small muted ms-mon-st" aria-live="polite">${esc(this.monStatus(run))}</div>
      <div class="ms-meters">${meters}</div>${note ? `<div class="small muted">${esc(note)}</div>` : ""}
      <div class="small muted ms-mon-foot">Нагрузка всей машины узла, не только модели.</div>`;
  },
});
