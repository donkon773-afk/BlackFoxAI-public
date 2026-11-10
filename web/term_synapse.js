"use strict";
// ---------------------------------------------------------------------------
// Схема синапсов на вкладке «Терминал» (docs/TERMINAL_PANEL.md §3): локальная сеть вокруг хаба,
// облачная — вокруг ядра «Облако», между ядрами аксон-мост. Схема сама ничего не опрашивает —
// слушает Term ("data", "select", "sub", "leave"). Пинги и активность консоли идут «пакетами» по
// синапсам (rAF, только пока пакеты есть и панель видна); при prefers-reduced-motion — только вспышки.
// Имена, модели и прочие тексты узлов — недоверенные данные: в разметку только через esc().
// ---------------------------------------------------------------------------
const Syn = {
  W: 1000, H: 560,          // viewBox схемы
  LIMIT: 6,                 // одновременных пингов в pingAll
  SPEED: 0.55,              // скорость пакета, единиц схемы за мс
  BROKEN: ["offline", "disabled", "notready"],
  STATUS: { online: "в сети", offline: "нет связи", unknown: "неизвестно", disabled: "выключен", notready: "не готов", ready: "готов" },
  TR: { api: ["🔑", "API"], cli: ["⌨", "CLI"], desk: ["📮", "почтовый ящик"], neurolab: ["🧪", "NeuroLaB"] },

  box: null, mapEl: null, canvas: null, svgEl: null, layer: null, plate: null, hint: null,
  wired: false, sig: "", geo: null,
  known: new Set(),          // id, которые уже показывались: новые появляются с анимацией один раз
  els: new Map(), paths: new Map(), lks: new Map(), latEls: new Map(), cntEls: new Map(),
  packets: [], raf: 0,
  wait: {},                  // id -> сколько пингов ждут ответа
  act: {},                   // id -> "send" | "stream" (консоль)
  flashes: {}, flT: {},      // id -> "ok" | "err" (вспышка), таймеры
  pinging: {},               // id -> Promise текущего пинга
  net: "",                   // выбранное ядро ("hub" | "cloud"); в Term.select не уходит
  plateHidden: false, plateFor: "", plateSig: "",
  cloudPing: false, busyAll: false,

  // ---- монтирование -------------------------------------------------------------------
  mount(el) {
    if (!el || this.box === el) return;
    this.box = el;
    try { this.cloudPing = localStorage.getItem("bf.syn.cloudping") === "1"; } catch (e) { this.cloudPing = false; }
    el.innerHTML = `<div class="syn">
      <div class="syn-bar">
        <button class="btn sm" data-act="ping-all">⟲ Пинг всех</button>
        <label class="syn-opt" title="Проверять облачные нейросети настоящим коротким вызовом. Тратит обращения и дневной лимит."><span class="switch"><input type="checkbox" data-act="cloud-ping"><span class="slider"></span></span>облако вызовом</label>
        <button class="btn sm" data-act="link-all" title="Один вопрос всем нейросетям сразу — в консоли">⚡ Связь всех</button>
        <span class="syn-legend" aria-hidden="true"><span><i class="lg-on"></i>онлайн</span><span><i class="lg-wait"></i>ждёт</span><span><i class="lg-off"></i>обрыв</span></span>
        <span class="syn-count"></span>
      </div>
      <div class="syn-map"><div class="syn-canvas"></div><div class="syn-hint small" hidden></div><div class="syn-plate" role="group" hidden></div></div>
    </div>`;
    this.mapEl = el.querySelector(".syn-map");
    this.canvas = el.querySelector(".syn-canvas");
    this.plate = el.querySelector(".syn-plate");
    this.hint = el.querySelector(".syn-hint");
    this.svgEl = null; this.sig = "";
    if (typeof ResizeObserver !== "undefined") {
      let t = null;
      new ResizeObserver(() => { clearTimeout(t); t = setTimeout(() => { if (this.frame().h + "" !== (this.frameKey || "").split("x")[1]) this.render(); }, 150); }).observe(this.mapEl);
    }
    el.addEventListener("click", (e) => this.onClick(e));
    el.addEventListener("dblclick", (e) => this.onDbl(e));
    el.addEventListener("keydown", (e) => this.onKey(e));
    el.addEventListener("change", (e) => this.onChange(e));
    if (!this.wired) {
      this.wired = true;
      if (typeof Term !== "undefined" && typeof Term.on === "function") {
        Term.on("data", () => this.render());
        Term.on("select", () => { this.net = ""; this.plateHidden = false; this.render(); });
        Term.on("sub", (s) => { if (s !== "panel") this.finishAll(); else this.render(); });
        Term.on("leave", () => this.finishAll());
      }
      if (typeof document !== "undefined" && document.addEventListener)
        document.addEventListener("visibilitychange", () => { if (document.hidden) this.finishAll(); });
    }
    if (typeof ResizeObserver === "function") { this.ro = new ResizeObserver(() => this.placeAll()); this.ro.observe(this.mapEl); }
    else if (typeof window !== "undefined" && window.addEventListener) window.addEventListener("resize", () => this.placeAll());
    this.render(true);
  },

  // ---- чистые функции: раскладка, подпись, разметка ---------------------------------------
  /** Раскладка двух сетей: хаб слева, облако справа, нейроны кольцами (больше 10 — второе кольцо).
   *  Детерминирована: одинаковый вход — одинаковые координаты. */
  layout(neurons, o = {}) {
    const w = +o.w || this.W, h = +o.h || this.H;
    const seen = new Set(), loc = [], cld = [];
    for (const n of neurons || []) {
      if (!n || !n.id || seen.has(n.id)) continue;
      seen.add(n.id);
      (n.side === "cloud" ? cld : loc).push(n);
    }
    // масштаб — под размер сетей (радиус кольца + подписи), чтобы маленькая сеть не терялась в углу;
    // в высокой области сети стоят друг над другом: локальная сверху, облачная снизу
    // (шрифт подписей в SVG не масштабируется, поэтому масштаб только увеличивающий: s >= 1)
    const ext = (n) => (n > 10 ? 226 : 120 + 3 * n) + 64;
    const E = Math.max(ext(loc.length), ext(cld.length), 170);
    const sH = Math.min(w / (4 * E + 60), h / (2 * E)), sV = Math.min(w / (2 * E), h / (4 * E + 60));
    const vertical = o.vertical === undefined ? h > w * 0.85 && sV > sH && sV >= 1 : !!o.vertical;
    const s0 = Math.min(1, w / this.W, h / this.H), s = Math.max(s0, Math.min(1.6, vertical ? sV : sH));
    const along = vertical ? h : w, d = s > s0 ? Math.min(along / 2 - E * s, Math.max(E * s + 15 * s, along * 0.235)) : along * 0.235;
    const cy = vertical ? w / 2 : h * 0.485;
    const hub = vertical ? { x: cy, y: h / 2 - d, r: 34 * s } : { x: w / 2 - d, y: cy, r: 34 * s };
    const cloud = vertical ? { x: cy, y: h / 2 + d, r: 34 * s, empty: !cld.length } : { x: w / 2 + d, y: cy, r: 34 * s, empty: !cld.length };
    const skyOn = o.skyOn === undefined ? cld.some(n => n.enabled) : !!o.skyOn;
    const nodes = {}, links = [], r = 15 * s, CH = 6.6 * s;       // радиус сомы, ширина символа подписи
    const ring = (list, c, toward, side) => {
      const n = list.length;
      if (!n) return;
      // сектор в сторону моста пустой: там аксон-мост и соседняя сеть
      const gap = 0.5, span = Math.PI * 2 - gap * 2, R1 = 128, R2 = 226;
      let rings = [[n, 120 + 3 * n]];
      if (n > 10) { const a = Math.min(10, Math.round(n * R1 / (R1 + R2))); rings = [[a, R1], [n - a, R2]]; }
      let i = 0;
      rings.forEach(([m, rr], k) => {
        const step = span / m, rad = rr * s;
        for (let j = 0; j < m; j++, i++) {
          const a = toward + gap + step * (j + 0.5), nn = list[i], x = c.x + rad * Math.cos(a);
          // символов в подписи: чтобы соседи не слипались и подпись не вылезала за край схемы
          const max = Math.max(5, Math.min(14, Math.floor(Math.min(rad * step * 0.9, 2 * (x - 4), 2 * (w - 4 - x)) / CH)));
          const p = { x, y: c.y + rad * Math.sin(a), side, r, ring: k, max };
          nodes[nn.id] = p;
          links.push({ id: nn.id, from: side === "cloud" ? "cloud" : "hub", to: nn.id, d: this.curve(c, p, i, s), broken: this.BROKEN.includes(nn.status) });
        }
      });
    };
    ring(loc, hub, vertical ? Math.PI / 2 : 0, "local");
    ring(cld, cloud, vertical ? -Math.PI / 2 : Math.PI, "cloud");
    const ready = cld.some(n => n.status === "ready" || n.status === "online");
    const f = (v) => v.toFixed(1), bx = cloud.x - hub.x, by = cloud.y - hub.y;
    links.unshift({ id: "bridge", from: "hub", to: "cloud", broken: !skyOn || !ready, d: vertical
      ? `M${f(hub.x)} ${f(hub.y)} C${f(cy + 34 * s)} ${f(hub.y + by * 0.33)} ${f(cy - 34 * s)} ${f(hub.y + by * 0.67)} ${f(cloud.x)} ${f(cloud.y)}`
      : `M${f(hub.x)} ${f(hub.y)} C${f(hub.x + bx * 0.33)} ${f(cy - 34 * s)} ${f(hub.x + bx * 0.67)} ${f(cy + 34 * s)} ${f(cloud.x)} ${f(cloud.y)}` });
    return { w, h, s, hub, cloud, nodes, links, skyOn, vertical };
  },

  // аксон к нейрону: квадратичная кривая, контрольная точка смещена перпендикулярно (знак чередуется)
  curve(c, p, i, s = 1) {
    const dx = p.x - c.x, dy = p.y - c.y, len = Math.hypot(dx, dy) || 1;
    const k = (i % 2 ? -1 : 1) * (10 + (i % 3) * 6) * s;
    const qx = (c.x + p.x) / 2 - (dy / len) * k, qy = (c.y + p.y) / 2 + (dx / len) * k;
    const f = (v) => v.toFixed(1);
    return `M${f(c.x)} ${f(c.y)} Q${f(qx)} ${f(qy)} ${f(p.x)} ${f(p.y)}`;
  },

  /** Подпись для перерисовки: состав, статусы, включённость, имена, выбор. Задержки сюда не входят — они обновляются на месте. */
  signature(neurons, selected, skyOn) {
    return JSON.stringify([(neurons || []).map(n => [n.id, n.status, !!n.enabled, n.name, n.avatar, n.color, n.transport, n.model]), selected || "", !!skyOn]);
  },

  counts(neurons) {
    const c = { local: { on: 0, total: 0 }, cloud: { on: 0, total: 0 } };
    for (const n of neurons || []) {
      const k = n.side === "cloud" ? c.cloud : c.local;
      k.total++;
      if (n.status === "online" || (n.side === "cloud" && n.status === "ready")) k.on++;
    }
    return c;
  },

  latText(n) {
    const ms = (v) => typeof fmtMs === "function" ? fmtMs(v) : v + " мс";
    if ((n.status === "online" || n.status === "ready") && n.latency_ms != null) return ms(n.latency_ms);
    return { online: "в сети", offline: "нет связи", disabled: "выключен", notready: "не готов", ready: "готов" }[n.status] || "…";
  },

  short(s, n) { const a = Array.from(String(s ?? "")); return a.length > n ? a.slice(0, n - 1).join("") + "…" : a.join(""); },

  // цвет узла идёт в style — пропускаем только простые значения цвета
  color(c) {
    c = String(c || "").trim();
    return /^#[0-9a-f]{3,8}$/i.test(c) || /^[a-z]{3,20}$/i.test(c) || /^(rgb|hsl)a?\([\d\s.,%]+\)$/i.test(c) ? c : "var(--accent)";
  },

  hash(s) { let h = 2166136261; for (const ch of String(s)) { h ^= ch.codePointAt(0); h = Math.imul(h, 16777619); } return h >>> 0; },

  // дендриты: короткие изогнутые отростки с веточкой; вниз не растут — там подпись
  dendrites(r, id) {
    const h = this.hash(id), f = (v) => v.toFixed(1), out = [];
    const base = (h % 360) * Math.PI / 180;
    for (let k = 0; k < 6; k++) {
      const a = base + k * Math.PI / 3 + (((h >>> (k * 3)) & 7) - 3.5) * 0.06;
      const deg = ((a * 180 / Math.PI) % 360 + 360) % 360;
      if (deg > 50 && deg < 130) continue;
      const len = r * (0.42 + ((h >>> (k * 2 + 5)) & 3) * 0.09), c = Math.cos(a), sn = Math.sin(a);
      const pt = (rad, ang) => `${f(rad * Math.cos(ang))} ${f(rad * Math.sin(ang))}`;
      out.push(`M${f(r * c)} ${f(r * sn)}Q${pt(r + len * 0.6, a - 0.12)} ${pt(r + len, a)}`);
      out.push(`M${pt(r + len * 0.5, a)}L${pt(r + len * 0.85, a + 0.35)}`);
    }
    return out.join("");
  },

  /** SVG схемы строкой. o: {selected, known:Set, cls:id=>классы, lk:id=>классы связи, sub:{hub,cloud}} */
  svg(neurons, g, o = {}) {
    const f = (v) => (+v).toFixed(1), sel = o.selected || "", known = o.known || null;
    const cls = o.cls || (() => ""), lkc = o.lk || (() => "");
    const by = new Map((neurons || []).map(n => [n.id, n]));
    const fresh = (id) => known && !known.has(id) ? " is-new" : "";
    const c = this.counts(neurons), sub = o.sub || {};
    const out = [`<svg class="syn-svg" style="--k:${(+g.s || 1).toFixed(3)}" viewBox="0 0 ${g.w} ${g.h}" preserveAspectRatio="xMidYMid meet" role="group" aria-label="Схема сети: локальных ${c.local.total}, облачных ${c.cloud.total}">`,
      `<defs><linearGradient id="syn-grad" gradientUnits="userSpaceOnUse" x1="${f(g.hub.x)}" y1="${f(g.hub.y)}" x2="${f(g.cloud.x)}" y2="${f(g.cloud.y)}"><stop offset="0" class="syn-g1"/><stop offset="1" class="syn-g2"/></linearGradient></defs>`];
    for (const l of g.links) {
      if (l.id === "bridge") {
        out.push(`<g class="syn-bridge${l.broken ? " broken" : ""}" data-lk="bridge"><path class="syn-glow" d="${l.d}"/><path class="syn-ax" d="${l.d}"/><path class="syn-flow" d="${l.d}"/></g>`);
        continue;
      }
      const n = by.get(l.to) || {};
      const st = l.broken ? " broken" : n.status === "online" ? " on" : "";
      out.push(`<g class="syn-lk${st}${fresh(l.to)}${lkc(l.to)}" data-lk="${esc(l.id)}" style="--nc:${esc(this.color(n.color))}"><path class="syn-glow" d="${l.d}"/><path class="syn-ax" d="${l.d}"/></g>`);
    }
    out.push(`<g class="syn-pk"></g>`);
    const dim = g.cloud.empty || !g.skyOn;
    out.push(this.coreSvg("hub", g.hub, "Хаб", sub.hub || "локальная сеть", sel === "hub", false, f));
    out.push(this.coreSvg("cloud", g.cloud, "Облако", sub.cloud || "облачная сеть", sel === "cloud", dim, f));
    for (const n of neurons || []) {
      const p = g.nodes[n.id];
      if (!p) continue;
      const r = p.r, stt = this.STATUS[n.status] || n.status || "";
      const tr = n.side === "cloud" ? this.TR[n.transport] : null;
      const aria = `${n.name || n.id}: ${stt}${n.side === "cloud" ? ", облако" + (tr ? ", " + tr[1] : "") : ", локальный узел"}`;
      const k = ["syn-n", "st-" + (n.status || "unknown"), n.enabled ? "" : "is-off", n.id === sel ? "is-sel" : ""].filter(Boolean).join(" ") + fresh(n.id) + cls(n.id);
      const core = n.avatar ? `<text class="syn-av">${esc(this.short(n.avatar, 2))}</text>` : `<circle class="syn-nucl" r="${f(r * 0.36)}"/>`;
      const badge = tr ? `<g class="syn-tr" transform="translate(${f(r * 0.78)} ${f(-r * 0.78)})"><circle r="${f(r * 0.5)}"/><text>${tr[0]}</text></g>` : "";
      out.push(`<g class="${k}" data-id="${esc(n.id)}" transform="translate(${f(p.x)} ${f(p.y)})" style="--nc:${esc(this.color(n.color))}" tabindex="0" role="button" aria-label="${esc(aria)}">` +
        `<title>${esc(`${n.name || n.id} · ${stt}${n.model ? " · " + n.model : ""}`)}</title><g class="syn-b">` +
        `<circle class="syn-halo" r="${f(r)}"/><circle class="syn-ring" r="${f(r + 6)}"/><path class="syn-den" d="${this.dendrites(r, n.id)}"/>` +
        `<circle class="syn-soma" r="${f(r)}"/>${core}${badge}` +
        `<text class="syn-name" y="${f(r * 2)}">${esc(this.short(n.name || n.id, p.max))}</text>` +
        `<text class="syn-lat" data-lat="${esc(n.id)}" y="${f(r * 2.8)}">${esc(this.latText(n))}</text></g></g>`);
    }
    out.push(`</svg>`);
    return out.join("");
  },

  coreSvg(id, c, name, sub, sel, dim, f) {
    const R = c.r;
    return `<g class="syn-core syn-${id}${dim ? " dim" : ""}${sel ? " is-sel" : ""}" data-id="${id}" transform="translate(${f(c.x)} ${f(c.y)})" tabindex="0" role="button" aria-label="${esc(name + ": " + sub)}">` +
      `<title>${esc(name + " · " + sub)}</title><g class="syn-b">` +
      `<circle class="syn-halo" r="${f(R)}"/><circle class="syn-ring" r="${f(R + 9)}"/><circle class="syn-orbit" r="${f(R + 4)}"/>` +
      `<circle class="syn-soma" r="${f(R)}"/><circle class="syn-inner" r="${f(R * 0.62)}"/><circle class="syn-nucl" r="${f(R * 0.26)}"/>` +
      `<text class="syn-name" y="${f(R * 1.53)}">${esc(name)}</text><text class="syn-lat" data-cnt="${id}" y="${f(R * 1.91)}">${esc(sub)}</text></g></g>`;
  },

  // ---- отрисовка ----------------------------------------------------------------------
  neurons() { return typeof Term !== "undefined" && typeof Term.neurons === "function" ? Term.neurons() || [] : []; },
  neuron(id) {
    if (typeof Term !== "undefined" && typeof Term.neuron === "function") return Term.neuron(id);
    return this.neurons().find(n => n.id === id) || null;
  },
  skyOn(ns) {
    const s = typeof Term !== "undefined" ? Term.sky : null;
    return s && s.settings ? !!s.settings.enabled : (ns || []).some(n => n.side === "cloud" && n.enabled);
  },
  selId(ns) {
    if (this.net) return this.net;
    const id = typeof Term !== "undefined" ? Term.selected || "" : "";
    return id && (ns || []).some(n => n.id === id) ? id : "";
  },
  coreSub(ns, sky) {
    const c = this.counts(ns);
    return {
      hub: c.local.total ? `в сети ${c.local.on} из ${c.local.total}` : "узлов нет",
      cloud: !c.cloud.total ? "нет нейросетей" : !sky ? "облако выключено" : `готовы ${c.cloud.on} из ${c.cloud.total}`,
    };
  },

  // кадр SVG под пропорции области схемы: ширина 1000, высота — по форме области
  frame() {
    const el = this.mapEl, cw = el && el.clientWidth, ch = el && el.clientHeight;
    if (!cw || !ch) return { w: this.W, h: this.H };
    return { w: this.W, h: Math.round(Math.max(420, Math.min(1900, this.W * ch / cw))) };
  },

  render(force) {
    if (!this.canvas) return;
    const fr = this.frame(), fk = fr.w + "x" + fr.h;
    if (fk !== this.frameKey) { this.frameKey = fk; force = true; }
    const ns = this.neurons(), sel = this.selId(ns), sky = this.skyOn(ns);
    const sig = this.signature(ns, sel, sky);
    if (force || sig !== this.sig || !this.svgEl) {
      this.sig = sig;
      const fr = this.frame();
      this.geo = this.layout(ns, { w: fr.w, h: fr.h, skyOn: sky });
      const ae = typeof document !== "undefined" ? document.activeElement : null;
      const fid = ae && ae.dataset && this.canvas.contains(ae) ? ae.dataset.id || "" : "";
      this.canvas.innerHTML = this.svg(ns, this.geo, { selected: sel, known: this.known, sub: this.coreSub(ns, sky),
        cls: (id) => this.cls(id), lk: (id) => (this.act[id] || this.wait[id] ? " is-live" : "") });
      ns.forEach(n => this.known.add(n.id));
      this.index();
      const back = fid && this.els.get(fid);
      if (back && back.focus) { try { back.focus({ preventScroll: true }); } catch (e) {} }
    }
    this.update(ns, sky);
  },

  index() {
    const q = (s) => this.canvas.querySelectorAll(s);
    this.svgEl = this.canvas.querySelector("svg");
    this.layer = this.canvas.querySelector(".syn-pk");
    this.els = new Map(); this.paths = new Map(); this.lks = new Map(); this.latEls = new Map(); this.cntEls = new Map();
    q("[data-id]").forEach(g => this.els.set(g.dataset.id, g));
    q("[data-lk]").forEach(g => { this.lks.set(g.dataset.lk, g); const p = g.querySelector(".syn-ax"); if (p) this.paths.set(g.dataset.lk, p); });
    q("[data-lat]").forEach(t => this.latEls.set(t.dataset.lat, t));
    q("[data-cnt]").forEach(t => this.cntEls.set(t.dataset.cnt, t));
    if (this.layer) this.packets.forEach(p => this.layer.appendChild(p.el.g));      // пакеты в полёте переживают перерисовку
  },

  // задержки, подписи ядер, счётчики, плашка и подсказка — на месте, без перерисовки SVG
  update(ns, sky) {
    for (const n of ns) {
      const t = this.latEls.get(n.id), v = this.latText(n);
      if (t && t.textContent !== v) t.textContent = v;
    }
    const sub = this.coreSub(ns, sky);
    for (const k of ["hub", "cloud"]) { const t = this.cntEls.get(k); if (t && t.textContent !== sub[k]) t.textContent = sub[k]; }
    const c = this.counts(ns), cnt = this.box && this.box.querySelector(".syn-count");
    if (cnt) cnt.textContent = `локальных ${c.local.on}/${c.local.total} · облачных ${c.cloud.on}/${c.cloud.total}`;
    this.bar();
    this.renderHint(ns, sky);
    this.renderPlate(ns);
  },

  bar() {
    if (!this.box) return;
    const b = this.box.querySelector('[data-act="ping-all"]');
    if (b) {
      b.disabled = this.busyAll;
      b.textContent = this.busyAll ? "⟲ Пингую…" : "⟲ Пинг всех";
      b.title = this.cloudPing ? "Пинг локальных узлов и облачных нейросетей (облако — настоящим вызовом)" : "Пинг локальных узлов; облако — только с переключателем «облако вызовом»";
    }
    const c = this.box.querySelector('[data-act="cloud-ping"]');
    if (c) c.checked = this.cloudPing;
  },

  renderHint(ns, sky) {
    if (!this.hint) return;
    const t = typeof Term !== "undefined" ? Term : {};
    const has = ns.some(n => n.side === "cloud");
    const btn = `<button class="btn sm" data-act="open-cloud">🔑 Подключения</button>`;
    const html = !has && t.skyErr ? `Облако недоступно: ${esc(t.skyErr)}`
      : !has && t.sky ? `Подключите нейросеть во вкладке ${btn}`
      : has && !sky ? `Облако выключено — включается во вкладке ${btn}` : "";
    if (!html) { this.hint.hidden = true; return; }
    if (this.hint.dataset.sig !== html) { this.hint.innerHTML = html; this.hint.dataset.sig = html; }
    this.hint.hidden = false;
    this.placeHint();
  },

  plateHtml(id, ns) {
    const b = (act, label, extra = "") => `<button class="btn sm" data-act="${act}"${extra}>${label}</button>`;
    const head = (av, name, badge) => `<div class="syn-pl-h"><span class="syn-pl-av">${av}</span><b>${name}</b>${badge}` +
      `<button class="btn ghost sm syn-pl-x" data-act="close" aria-label="Закрыть" title="Закрыть (Esc)">×</button></div>`;
    const busy = !!this.pinging[id];
    if (id === "hub" || id === "cloud") {
      const c = this.counts(ns), sky = this.skyOn(ns);
      const ping = b("ping-net", busy ? "⟲ Пингую…" : "⟲ Пинг сети", busy ? " disabled" : "");
      if (id === "hub") {
        const exec = ns.filter(n => n.side !== "cloud" && n.exec).length;
        return head("⬢", "Хаб · локальная сеть", "") +
          `<div class="syn-pl-m">в сети ${c.local.on} из ${c.local.total}${exec ? ` · с «Агентом ПК»: ${exec}` : ""}</div>` +
          `<div class="syn-pl-a">${ping}${b("link-all", "⚡ Связь всех")}</div>`;
      }
      return head("☁", "Облако · Sky", `<span class="badge ${sky ? "ok" : ""}">${sky ? "включено" : "выключено"}</span>`) +
        `<div class="syn-pl-m">готовы ${c.cloud.on} из ${c.cloud.total}</div>` +
        (this.cloudPing ? "" : `<div class="syn-pl-why">Пинг сети только обновит готовность. Проверка вызовом — переключатель «облако вызовом» (тратит обращения).</div>`) +
        `<div class="syn-pl-a">${ping}${b("link-all", "⚡ Связь всех")}${b("open-cloud", "🔑 Подключения")}</div>`;
    }
    const n = ns.find(x => x.id === id);
    if (!n) return "";
    const cloud = n.side === "cloud", tr = cloud ? this.TR[n.transport] : null;
    const kind = n.status === "online" || n.status === "ready" ? "ok" : n.status === "offline" ? "err" : n.status === "notready" ? "warn" : "";
    const meta = [n.model, cloud ? (tr ? tr[1] : n.transport) : n.exec ? "Агент ПК" : "", this.latText(n)].filter(Boolean).map(esc).join(" · ");
    const why = n.why && n.status !== "online" && n.status !== "ready" ? `<div class="syn-pl-why">${esc(n.why)}</div>` : "";
    const on = cloud && n.raw && "enabled" in n.raw ? !!n.raw.enabled : !!n.enabled;
    const pingOff = busy || (cloud && !n.enabled);
    const pingTitle = cloud ? (n.enabled ? " title=\"Настоящий короткий вызов: тратит обращение\"" : " title=\"Нейросеть не подключена\"") : "";
    return head(esc(this.short(n.avatar || (cloud ? "☁" : "●"), 2)), esc(n.name || n.id), `<span class="badge ${kind}">${esc(this.STATUS[n.status] || n.status || "")}</span>`) +
      `<div class="syn-pl-m">${meta}</div>${why}<div class="syn-pl-a">` +
      b("ping", busy ? "⟲ Пингую…" : "⟲ Пинг", (pingOff ? " disabled" : "") + pingTitle) +
      b("console", "⌨ В консоль", n.callable ? "" : ` disabled title="${esc("Сейчас не ответит" + (n.why ? ": " + n.why : ""))}"`) +
      b("toggle", on ? "⏻ Выключить" : "⏻ Включить") + b("config", "⚙ Настроить") +
      `<button class="btn sm danger" data-act="remove" title="${cloud ? "Удалить нейросеть из облака — она пропадёт со схемы" : "Удалить узел из кластера — он пропадёт со схемы"}">🗑 Удалить</button></div>`;
  },

  renderPlate(ns) {
    if (!this.plate) return;
    const id = this.plateHidden ? "" : this.selId(ns);
    const html = id ? this.plateHtml(id, ns) : "";
    if (!html) { this.plate.hidden = true; this.plateFor = ""; return; }
    if (html !== this.plateSig || this.plateFor !== id) { this.plate.innerHTML = html; this.plateSig = html; }
    const n = ns.find(x => x.id === id);
    this.plate.style.setProperty("--nc", n ? this.color(n.color) : id === "cloud" ? "var(--signal)" : "var(--accent)");
    this.plateFor = id;
    this.plate.hidden = false;
    this.place();
  },

  refreshPlate(id) { if (this.plate && this.plateFor === id) this.renderPlate(this.neurons()); },

  // ---- позиционирование HTML поверх SVG ----------------------------------------------------
  px(x, y) {
    const m = this.svgEl && this.svgEl.getScreenCTM ? this.svgEl.getScreenCTM() : null;
    const r = this.mapEl && this.mapEl.getBoundingClientRect ? this.mapEl.getBoundingClientRect() : null;
    if (!m || !r || !r.width) return null;
    return { x: m.a * x + m.c * y + m.e - r.left + this.mapEl.scrollLeft, y: m.b * x + m.d * y + m.f - r.top + this.mapEl.scrollTop, k: m.a };
  },

  place() {
    const id = this.plateFor, g = this.geo;
    if (!id || !g || !this.plate || this.plate.hidden) return;
    const p = id === "hub" ? g.hub : id === "cloud" ? g.cloud : g.nodes[id];
    const q = p && this.px(p.x, p.y);
    if (!q) return;
    const m = this.mapEl, W = m.clientWidth, H = m.clientHeight, sl = m.scrollLeft, st = m.scrollTop;
    const pw = this.plate.offsetWidth, ph = this.plate.offsetHeight, rr = p.r * q.k + 12;
    let x = q.x + rr;
    if (x + pw > sl + W - 6) x = q.x - rr - pw;          // справа не влезает — слева от нейрона
    x = Math.max(sl + 6, Math.min(x, sl + W - pw - 6));
    const y = Math.max(st + 6, Math.min(q.y - ph / 2, st + H - ph - 6));
    this.plate.style.left = Math.round(x) + "px";
    this.plate.style.top = Math.round(y) + "px";
  },

  placeHint() {
    const g = this.geo;
    if (!g || !this.hint || this.hint.hidden) return;
    const q = this.px(g.cloud.x, g.cloud.y + g.cloud.r + 44);
    if (!q) return;
    const m = this.mapEl, hw = this.hint.offsetWidth;
    this.hint.style.left = Math.round(Math.max(m.scrollLeft + 6, Math.min(q.x - hw / 2, m.scrollLeft + m.clientWidth - hw - 6))) + "px";
    this.hint.style.top = Math.round(q.y) + "px";
  },

  placeAll() { this.place(); this.placeHint(); },

  // ---- взаимодействие ------------------------------------------------------------------
  onClick(e) {
    const a = e.target.closest && e.target.closest("[data-act]");
    if (a && this.box.contains(a)) { if (a.dataset.act !== "cloud-ping") this.action(a.dataset.act); return; }
    const g = e.target.closest && e.target.closest("[data-id]");
    if (g && this.canvas.contains(g)) { this.pick(g.dataset.id); return; }
    if (e.target.closest && e.target.closest(".syn-canvas")) { this.plateHidden = true; this.renderPlate(this.neurons()); }
  },

  onDbl(e) {
    const g = e.target.closest && e.target.closest("[data-id]");
    if (!g || !this.canvas.contains(g)) return;
    const id = g.dataset.id;
    if (id === "hub" || id === "cloud") return;
    this.pick(id);
    if (typeof Con !== "undefined" && typeof Con.focus === "function") Con.focus();
  },

  onKey(e) {
    if (e.key === "Escape" && this.plate && !this.plate.hidden) {
      this.plateHidden = true; this.renderPlate(this.neurons());
      const g = this.els.get(this.selId(this.neurons()));
      if (g && g.focus) { try { g.focus({ preventScroll: true }); } catch (x) {} }
      return;
    }
    if (e.key !== "Enter" && e.key !== " " && e.key !== "Spacebar") return;
    const g = e.target.closest && e.target.closest("[data-id]");
    if (!g || !this.canvas.contains(g)) return;
    e.preventDefault();
    const id = g.dataset.id, was = !this.plateHidden && this.selId(this.neurons()) === id;
    this.pick(id);
    // повторный Enter по выбранному нейрону — как двойной клик: в консоль
    if (e.key === "Enter" && was && id !== "hub" && id !== "cloud" && typeof Con !== "undefined" && typeof Con.focus === "function") Con.focus();
  },

  onChange(e) {
    const t = e.target;
    if (!t || !t.dataset || t.dataset.act !== "cloud-ping") return;
    this.setCloudPing(t.checked);
    if (this.cloudPing) this.toast("Облачные нейросети будут проверяться настоящим коротким вызовом — это тратит обращения и дневной лимит.", "warn", 4500);
  },

  setCloudPing(on) {
    this.cloudPing = !!on;
    try { localStorage.setItem("bf.syn.cloudping", this.cloudPing ? "1" : ""); } catch (e) {}
    this.bar();
    this.refreshPlate("cloud");
  },

  pick(id) {
    this.plateHidden = false;
    if (id === "hub" || id === "cloud") { this.net = id; this.render(); return; }
    this.net = "";
    if (typeof Term !== "undefined" && typeof Term.select === "function") Term.select(id);
    this.render();
  },

  action(a) {
    const id = this.plateFor, n = id && id !== "hub" && id !== "cloud" ? this.neuron(id) : null;
    if (a === "ping-all") return this.pingAllUi();
    if (a === "link-all") { if (typeof Con !== "undefined" && typeof Con.setMode === "function") { Con.setMode("all"); if (typeof Con.focus === "function") Con.focus(); } return; }
    if (a === "open-cloud") { if (typeof Term !== "undefined" && typeof Term.showSub === "function") Term.showSub("cloud"); return; }
    if (a === "close") { this.plateHidden = true; this.renderPlate(this.neurons()); return; }
    if (a === "ping-net") return this.pingNetUi(id);
    if (!n) return;
    if (a === "ping") return this.pingUi(n);
    if (a === "console") return this.toConsole(n.id);
    if (a === "toggle") return this.toggle(n);
    if (a === "config") return this.configure(n);
    if (a === "remove") return this.remove(n);
  },

  // Полное удаление: узел — из кластера (Nodes.remove), нейросеть — из списка Sky (Cloud.remove).
  // Подтверждение и тосты — у них; схема перерисуется по Term "data", когда список изменится.
  remove(n) {
    if (n.side !== "cloud") {
      if (typeof Nodes === "undefined" || typeof Nodes.remove !== "function") return;
      Nodes.remove(n.key);
      return;
    }
    if (typeof Cloud === "undefined" || typeof Cloud.remove !== "function") { this.toast("Подключения облака ещё не загружены", "warn"); return; }
    Cloud.remove(n.key);
  },

  toConsole(id) {
    if (typeof Con === "undefined") return;
    if (typeof Con.setMode === "function" && Con.mode !== "one") Con.setMode("one");
    if (typeof Term !== "undefined" && typeof Term.select === "function") Term.select(id);
    if (typeof Con.focus === "function") Con.focus();
  },

  async toggle(n) {
    if (n.side !== "cloud") {
      if (typeof Nodes === "undefined" || typeof Nodes.toggle !== "function") return;
      await Nodes.toggle(n.key, !n.enabled);                 // ошибки Nodes.toggle показывает сам
      if (typeof Term !== "undefined" && typeof Term.emit === "function") Term.emit("data");
      return;
    }
    if (typeof Cloud === "undefined" || typeof Cloud.setEnabled !== "function") { this.toast("Подключения облака ещё не загружены", "warn"); return; }
    const on = !(n.raw && "enabled" in n.raw ? !!n.raw.enabled : n.enabled);
    try { await Cloud.setEnabled(n.key, on); } catch (e) { this.toast(esc((e && e.message) || "не удалось"), "err"); }
  },

  configure(n) {
    if (n.side !== "cloud") { if (typeof Nodes !== "undefined" && typeof Nodes.menu === "function") Nodes.menu(n.key); return; }
    if (typeof Term !== "undefined" && typeof Term.showSub === "function") Term.showSub("cloud");
    if (typeof Cloud !== "undefined" && typeof Cloud.edit === "function") Cloud.edit(n.key);
  },

  toast(msg, kind, ms) { if (typeof UI !== "undefined" && typeof UI.toast === "function") UI.toast(msg, kind, ms); },
  fms(v) { return typeof fmtMs === "function" ? fmtMs(v) : v + " мс"; },

  async pingUi(n) {
    const r = await this.ping(n.id);
    const name = esc(n.name || n.id);
    this.toast(r.ok ? `${name}: на связи${r.latency_ms != null ? " · " + esc(this.fms(r.latency_ms)) : ""}` : `${name}: ${esc(r.error || "нет ответа")}`, r.ok ? "ok" : "err");
  },

  async pingNetUi(id) {
    if (id !== "hub" && id !== "cloud") return;
    const r = await this.ping(id);
    if (r.skipped) { this.toast("Готовность облака обновлена. Проверить вызовом — переключатель «облако вызовом».", ""); return; }
    this.summary(r.results || []);
  },

  async pingAllUi() {
    if (this.busyAll) return;
    this.busyAll = true; this.bar();
    try { this.summary(await this.pingAll({ cloud: this.cloudPing })); }
    finally { this.busyAll = false; this.bar(); }
  },

  summary(res) {
    if (!res.length) { this.toast("Пинговать некого: узлов нет", "warn"); return; }
    const ok = res.filter(r => r.ok).length;
    this.toast(ok === res.length ? `Все на связи: ${ok}` : `Ответили ${ok} из ${res.length}`, ok === res.length ? "ok" : "warn");
  },

  // ---- пинги ----------------------------------------------------------------------------
  /** Пинг нейрона с анимацией. "hub" — все локальные, "cloud" — обновить Sky и (если разрешено) пинг готовых облачных. */
  ping(id) {
    if (id === "hub") return this.pingNet("local");
    if (id === "cloud") return this.pingNet("cloud");
    if (this.pinging[id]) return this.pinging[id];
    const n = this.neuron(id);
    if (!n) return Promise.resolve({ ok: false, latency_ms: null, error: "нет такого узла" });
    const p = this.ping1(n).finally(() => { delete this.pinging[id]; this.refreshPlate(id); });
    this.pinging[id] = p;
    this.refreshPlate(id);
    return p;
  },

  async ping1(n) {
    const id = n.id;
    if (n.side === "cloud" && !n.enabled) {       // выключенную облачную сеть вызовом не тратим
      this.flash(id, "err");
      return { ok: false, latency_ms: null, error: n.why || "нейросеть не подключена" };
    }
    this.wait[id] = (this.wait[id] || 0) + 1;
    this.sync(id);
    const up = this.send(id, "up", "ping");
    let res;
    try { res = await this.request(n); }
    catch (e) { res = { ok: false, latency_ms: null, error: String((e && e.message) || e || "ошибка") }; }
    if (typeof Term !== "undefined") {
      if (!Term.pings) Term.pings = {};
      Term.pings[id] = { ok: res.ok, latency_ms: res.latency_ms, error: res.error, ts: Date.now() };
    }
    await up;
    await this.send(id, "down", res.ok ? "ok" : "err");
    if (this.wait[id] > 1) this.wait[id]--; else delete this.wait[id];
    this.sync(id);
    this.flash(id, res.ok ? "ok" : "err");
    if (typeof Term !== "undefined" && typeof Term.emit === "function") Term.emit("data");
    return res;
  },

  async request(n) {
    const lat = (v) => v == null || v === "" || isNaN(+v) ? null : +v;
    if (n.side !== "cloud") {
      const r = await api("/api/node/ping", { node_key: n.key });
      const x = (r && r.result) || {}, ok = x.status === "online";
      return { ok, latency_ms: ok ? lat(x.latency_ms) : null, error: ok ? "" : String(x.error || "нет связи") };
    }
    const r = (await api("/api/sky/test", { agent_id: n.key })) || {};
    return { ok: !!r.ok, latency_ms: lat(r.latency_ms), error: r.ok ? "" : String(r.error || "нет ответа") };
  },

  cloudTargets(ns) { return ns.filter(n => n.side === "cloud" && n.enabled && n.status !== "notready"); },

  async pingNet(side) {
    let ids;
    if (side === "cloud") {
      if (typeof Term !== "undefined" && typeof Term.refreshSky === "function") { try { await Term.refreshSky(); } catch (e) {} }
      if (!this.cloudPing) { this.flash("cloud", "ok"); return { ok: true, latency_ms: null, error: "", skipped: true, results: [] }; }
      ids = this.cloudTargets(this.neurons()).map(n => n.id);
    } else ids = this.neurons().filter(n => n.side !== "cloud").map(n => n.id);
    const results = await this.pool(ids, (id) => this.ping(id));
    const bad = results.filter(r => !r.ok).length;
    return { ok: !bad, latency_ms: null, error: bad ? `без ответа: ${bad} из ${results.length}` : "", results };
  },

  /** Локальные — всегда, облачные — только при cloud:true. Не больше LIMIT пингов одновременно.
   *  -> [{id, ok, latency_ms, error}] */
  async pingAll(o) {
    const cloud = !!(o && o.cloud);
    if (cloud && typeof Term !== "undefined" && typeof Term.refreshSky === "function") { try { await Term.refreshSky(); } catch (e) {} }
    const ns = this.neurons();
    const ids = ns.filter(n => n.side !== "cloud").concat(cloud ? this.cloudTargets(ns) : []).map(n => n.id);
    return this.pool(ids, (id) => this.ping(id));
  },

  async pool(items, fn, limit = this.LIMIT) {
    const out = new Array(items.length);
    let i = 0;
    const worker = async () => {
      while (i < items.length) {
        const k = i++;
        try { out[k] = Object.assign({ id: items[k] }, await fn(items[k])); }
        catch (e) { out[k] = { id: items[k], ok: false, latency_ms: null, error: String((e && e.message) || e) }; }
      }
    };
    await Promise.all(Array.from({ length: Math.min(limit, items.length) }, worker));
    return out;
  },

  // ---- активность консоли -----------------------------------------------------------------
  /** state: "send" | "stream" | "done" | "error" | "idle" */
  activity(id, state) {
    if (!id) return;
    if (state === "send") { this.act[id] = "send"; this.sync(id); this.send(id, "down", "send"); }
    else if (state === "stream") { this.act[id] = "stream"; this.sync(id); }
    else if (state === "done" || state === "error") {
      delete this.act[id]; this.sync(id);
      this.flash(id, state === "done" ? "ok" : "err");
      if (state === "done") this.send(id, "up", "ok");
    } else { delete this.act[id]; this.sync(id); }
  },

  waiting(id) { return !!this.wait[id] || this.act[id] === "send"; },
  cls(id) { return (this.waiting(id) ? " is-wait" : "") + (this.act[id] === "stream" ? " is-stream" : "") + (this.flashes[id] ? " fl-" + this.flashes[id] : ""); },

  sync(id) {
    const el = this.els.get(id);
    if (el && el.classList) { el.classList.toggle("is-wait", this.waiting(id)); el.classList.toggle("is-stream", this.act[id] === "stream"); }
    const lk = this.lks.get(id);
    if (lk && lk.classList) lk.classList.toggle("is-live", !!(this.act[id] || this.wait[id]));
    this.refreshPlate(id);
  },

  later(fn, ms) { return typeof setTimeout === "function" ? setTimeout(fn, ms) : (fn(), 0); },

  flash(id, kind) {
    this.flashes[id] = kind;
    const el = this.els.get(id);
    if (el && el.classList) {
      el.classList.remove("fl-ok", "fl-err");
      if (el.getBoundingClientRect) el.getBoundingClientRect();          // перезапуск CSS-анимации вспышки
      el.classList.add("fl-" + kind);
    }
    if (this.flT[id] && typeof clearTimeout === "function") clearTimeout(this.flT[id]);
    this.flT[id] = this.later(() => {
      delete this.flashes[id]; delete this.flT[id];
      const g = this.els.get(id);
      if (g && g.classList) g.classList.remove("fl-ok", "fl-err");
    }, 1200);
  },

  // ---- пакеты ----------------------------------------------------------------------------
  /** Маршрут пакета: up — узел → хаб, down — хаб → узел. Облачный идёт через ядро «Облако» и мост. */
  route(id, dir) {
    const p = this.geo && this.geo.nodes[id];
    if (!p) return [];
    const up = p.side === "cloud" ? [{ lk: id, rev: true }, { lk: "bridge", rev: true }] : [{ lk: id, rev: true }];
    return dir === "up" ? up : up.slice().reverse().map(s => ({ lk: s.lk, rev: !s.rev }));
  },

  still() {
    try { return typeof matchMedia === "function" && matchMedia("(prefers-reduced-motion: reduce)").matches; } catch (e) { return false; }
  },

  visible() {
    if (typeof UI !== "undefined" && UI.tab !== "terminal") return false;
    if (typeof Term !== "undefined" && (Term.sub || "panel") !== "panel") return false;
    if (typeof document !== "undefined" && document.hidden) return false;
    return true;
  },

  /** Пустить пакет по маршруту; Promise — когда дошёл (сразу, если анимации нет). */
  send(id, dir, kind) {
    const route = this.route(id, dir);
    if (!route.length) return Promise.resolve();
    if (!this.layer || this.still() || !this.visible() || typeof document === "undefined" || !document.createElementNS || typeof requestAnimationFrame !== "function") {
      this.live(route);
      return Promise.resolve();
    }
    return new Promise((done) => {
      this.packets.push({ route, seg: 0, t0: null, len: 0, dur: 0, el: this.pktEl(kind), done });
      this.loop();
    });
  },

  // без движения: связи маршрута коротко подсвечиваются
  live(route) {
    for (const s of route) {
      const el = this.lks.get(s.lk);
      if (!el || !el.classList) continue;
      el.classList.add("is-flash");
      this.later(() => el.classList.remove("is-flash"), 700);
    }
  },

  pktEl(kind) {
    const NS = "http://www.w3.org/2000/svg";
    const g = document.createElementNS(NS, "g"), tail = document.createElementNS(NS, "circle"), head = document.createElementNS(NS, "circle");
    g.setAttribute("class", "syn-pkt pk-" + kind);
    tail.setAttribute("class", "syn-tail"); tail.setAttribute("r", "2.6");
    head.setAttribute("r", "4.4");
    g.appendChild(tail); g.appendChild(head);
    this.layer.appendChild(g);
    return { g, head, tail };
  },

  loop() { if (!this.raf) this.raf = requestAnimationFrame((t) => this.tick(t)); },

  seg(p, now) {
    const s = p.route[p.seg], path = this.paths.get(s.lk);
    p.t0 = now;
    p.len = path && path.getTotalLength ? path.getTotalLength() : 0;
    p.dur = Math.max(220, Math.min(950, p.len / this.SPEED));
  },

  tick(now) {
    this.raf = 0;
    if (!this.visible()) { this.finishAll(); return; }
    for (const p of this.packets.slice()) {
      if (p.t0 == null) this.seg(p, now);
      let t = p.len ? (now - p.t0) / p.dur : 1;
      if (t >= 1) {
        p.seg++;
        if (p.seg >= p.route.length) { this.drop(p); continue; }
        this.seg(p, now);
        t = 0;
      }
      const s = p.route[p.seg], path = this.paths.get(s.lk);
      if (!path || !p.len || !path.getPointAtLength) continue;
      const e = 0.5 - 0.5 * Math.cos(Math.PI * Math.min(1, Math.max(0, t)));
      const at = (k) => path.getPointAtLength(Math.min(1, Math.max(0, s.rev ? 1 - k : k)) * p.len);
      const h = at(e), tl = at(Math.max(0, e - 0.06));
      p.el.head.setAttribute("cx", h.x.toFixed(1)); p.el.head.setAttribute("cy", h.y.toFixed(1));
      p.el.tail.setAttribute("cx", tl.x.toFixed(1)); p.el.tail.setAttribute("cy", tl.y.toFixed(1));
    }
    if (this.packets.length) this.loop();
  },

  drop(p) {
    const i = this.packets.indexOf(p);
    if (i >= 0) this.packets.splice(i, 1);
    try { p.el.g.remove(); } catch (e) {}
    p.done();
  },

  /** Вкладка скрыта или ушли с панели: все пакеты «доходят» мгновенно, цикл останавливается. */
  finishAll() {
    if (this.raf && typeof cancelAnimationFrame === "function") cancelAnimationFrame(this.raf);
    this.raf = 0;
    const ps = this.packets;
    this.packets = [];
    for (const p of ps) { try { p.el.g.remove(); } catch (e) {} p.done(); }
  },
};
