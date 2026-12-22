/* BlackFox AI Workstation — frontend v3: core, threads, chat, nodes strip, polling */
"use strict";

// ---------------------------------------------------------------------------
// Client identity + API wrapper
// ---------------------------------------------------------------------------
const Client = {
  id: null, name: "",
  init() {
    try {
      this.id = localStorage.getItem("bf.client.id");
      if (!this.id) { this.id = (crypto.randomUUID ? crypto.randomUUID() : Math.random().toString(36).slice(2)).replace(/-/g, "").slice(0, 16); localStorage.setItem("bf.client.id", this.id); }
      this.name = localStorage.getItem("bf.client.name") || "";
    } catch (e) { this.id = "tmp" + Date.now(); }
    if (!this.name) { this.name = "Пользователь-" + this.id.slice(0, 4); this.setName(this.name); }
  },
  setName(n) { this.name = (n || "").trim().slice(0, 40); try { localStorage.setItem("bf.client.name", this.name); } catch (e) {} },
  headers() { return { "X-BF-Client-Id": this.id, "X-BF-Client-Name": encodeURIComponent(this.name) }; },
  async deviceInfo() {
    const d = { platform: navigator.platform || "", language: navigator.language, timezone: (Intl.DateTimeFormat().resolvedOptions().timeZone || ""),
      screen: `${screen.width}×${screen.height}@${window.devicePixelRatio || 1}x`, cores: navigator.hardwareConcurrency || 0, memory_gb: navigator.deviceMemory || 0,
      touch: (navigator.maxTouchPoints || 0) > 0, connection: (navigator.connection && navigator.connection.effectiveType) || "", browser: "", os: "", brands: "", mobile: false, model: "" };
    const ua = navigator.userAgent;
    const b = /Edg\/([\d.]+)/.exec(ua) ? "Edge " + RegExp.$1 : /OPR\/([\d.]+)/.exec(ua) ? "Opera " + RegExp.$1 : /Firefox\/([\d.]+)/.exec(ua) ? "Firefox " + RegExp.$1 : /Chrome\/([\d.]+)/.exec(ua) ? "Chrome " + RegExp.$1 : /Version\/([\d.]+).*Safari/.exec(ua) ? "Safari " + RegExp.$1 : "";
    d.browser = b.split(".")[0];
    try {
      if (navigator.userAgentData) {
        d.mobile = !!navigator.userAgentData.mobile; d.brands = (navigator.userAgentData.brands || []).map(x => x.brand + " " + x.version).filter(x => !/Not/.test(x)).join(", ");
        const h = await navigator.userAgentData.getHighEntropyValues(["platform", "platformVersion", "model", "architecture"]);
        d.os = `${h.platform} ${h.platformVersion || ""}`.trim(); d.model = h.model || ""; if (h.architecture) d.os += ` (${h.architecture})`;
      }
    } catch (e) {}
    if (!d.os) d.os = /Windows NT 10/.test(ua) ? "Windows 10/11" : /Mac OS X ([\d_]+)/.exec(ua) ? "macOS " + RegExp.$1.replace(/_/g, ".") : /Android ([\d.]+)/.exec(ua) ? "Android " + RegExp.$1 : /iPhone OS ([\d_]+)/.exec(ua) ? "iOS " + RegExp.$1.replace(/_/g, ".") : /Linux/.test(ua) ? "Linux" : "";
    return d;
  },
};

// Bastion Э1 (ADR L6): сессия — cookie __Host-bf_s (HttpOnly, браузер шлёт её сам: credentials "same-origin") и, пока идёт
// переходный релиз, X-BF-Auth; X-BF-CSRF (Auth.headers) — для запросов, которые хаб узнаёт только по cookie.
async function api(path, body, opt) {
  const opts = { credentials: "same-origin", headers: { ...Client.headers(), ...(typeof Auth !== "undefined" ? Auth.headers() : {}) } };
  if (body !== undefined) { opts.method = "POST"; opts.headers["Content-Type"] = "application/json"; opts.body = JSON.stringify(body); }
  const r = await fetch(path, opts);
  let data = null;
  try { data = await r.json(); } catch (e) { data = {}; }
  // опасное действие требует повторного пароля супер-админа (step-up, 5 мин): спросить пароль и повторить запрос один раз.
  // Хаб отвечает 403 (не 401: старые вкладки на 401 сбрасывали вход), распознаём по error на любом коде (C7)
  if (!r.ok && data.error === "stepup_required" && typeof Auth !== "undefined" && !(opt && opt.noStepup)) {
    await Auth.stepup(data.message);
    return api(path, body, { ...(opt || {}), noStepup: true });
  }
  // хаб ждёт первичной настройки (нет пароля владельца): удалённым — 503 setup_required, окно с объяснением вместо ошибок
  if (data.error === "setup_required" && typeof Auth !== "undefined") { Auth.setupRequired(); throw new Error(data.message || "Хаб ждёт первичной настройки"); }
  if (r.status === 401 && data.error !== "stepup_required" && typeof Auth !== "undefined" && !(opt && opt.noAuthRetry)) { Auth.required(opts.headers["X-BF-Auth"] || null); throw new Error(data.error || "Требуется вход"); }
  if (!r.ok) throw Object.assign(new Error(data.message || data.error || ("HTTP " + r.status)), { status: r.status });
  return data;
}

const $ = (id) => document.getElementById(id);
const esc = (s) => String(s ?? "").replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;").replace(/"/g, "&quot;").replace(/'/g, "&#39;");
// Значение как аргумент-строка в обработчике: onclick="Obj.method(${jsArg(id)})". Одного esc мало: браузер сначала раскрывает
// HTML-сущности атрибута и только потом разбирает JS, поэтому кавычка в данных закрыла бы строку и исполнилась как код.
const jsArg = (v) => esc(JSON.stringify(String(v ?? "")).replace(/</g, "\\u003c"));
const fmtTime = (iso) => { if (!iso) return ""; const d = new Date(iso); return isNaN(d) ? iso : d.toLocaleTimeString("ru-RU", { hour: "2-digit", minute: "2-digit" }); };
const fmtDate = (iso) => { if (!iso) return ""; const d = new Date(iso); if (isNaN(d)) return iso; const t = new Date(); return d.toDateString() === t.toDateString() ? fmtTime(iso) : d.toLocaleDateString("ru-RU", { day: "2-digit", month: "2-digit" }) + " " + fmtTime(iso); };
const fmtMs = (ms) => ms == null ? "—" : ms >= 1000 ? (ms / 1000).toFixed(1) + " с" : ms + " мс";
const fmtGB = (b) => b == null ? "—" : (b / 1024 ** 3).toFixed(2) + " ГБ";
const MODE_LABEL = { single: "🎯 Один узел", all: "⚡ Все узлы", pipeline: "🔄 Конвейер", hybrid: "🧩 Гибрид", council: "🤝 Консилиум", aml: "🧪 AML-консилиум", aml_ab: "⚖ A/B: проза ↔ AML", sky: "☁ Sky" };

// ---------------------------------------------------------------------------
// Global state
// ---------------------------------------------------------------------------
const State = {
  nodes: {}, settings: null, threads: [], active: [], tunnel: "", port: 8765, you: { is_admin: false },
  currentThreadId: null, thread: null, models: {}, telemetry: null, clients: [],
  ui: { theme: "dark", font: 13, density: "comfortable", accent: "#6d5efc", poll: 1500, sidebar: 270, strip: true, reasoning: false, confirmClear: true, zoom: 1, zoomAuto: false },
  get isAdmin() { return !!(this.you && this.you.is_admin); },
  get isSuperAdmin() { return !!(this.you && this.you.is_super_admin); },
  nodeList() { return Object.values(this.nodes); },
};

// ---------------------------------------------------------------------------
// UI helpers
// ---------------------------------------------------------------------------
const UI = {
  tab: "chat",
  // темы: тёмная, светлая и цветные (тёмная основа, окрашенная в свой цвет; акцент в них задаёт сама тема)
  THEMES: [["dark", "Тёмная"], ["light", "Светлая"], ["amber", "Янтарная"], ["green", "Зелёная"], ["orange", "Оранжевая"], ["red", "Красная"]],
  COLOR_THEMES: ["amber", "green", "orange", "red"],
  ACCENTS: ["#6d5efc", "#3b82f6", "#c026d3", "#0891b2", "#059669", "#d97706", "#e11d48"],
  init() {
    try { Object.assign(State.ui, JSON.parse(localStorage.getItem("bf.ui") || "{}")); } catch (e) {}
    // дизайн v3: прежний акцент по умолчанию (синий) один раз меняется на новый; выбранный вручную другой цвет не трогаем
    if ((State.ui.uiv || 0) < 3) { if (State.ui.accent === "#3b82f6") State.ui.accent = this.ACCENTS[0]; State.ui.uiv = 3; try { localStorage.setItem("bf.ui", JSON.stringify(State.ui)); } catch (e) {} }
    this.applyUi();
    const t = location.hash.replace("#", "");
    if (t && (t === "lab" || $("view-" + t))) this.showTab(t, true);
    if (localStorage.getItem("bf.sidebar") === "0") $("app").classList.add("sidebar-collapsed");
    window.addEventListener("hashchange", () => { const h = location.hash.replace("#", ""); if (h && h !== this.tab && (h === "lab" || $("view-" + h))) this.showTab(h, true); });
    document.addEventListener("click", (e) => { if (!e.target.closest(".pop-anchor")) document.querySelectorAll(".popover.open").forEach(p => p.classList.remove("open")); });
    document.addEventListener("keydown", (e) => { if (e.key === "Escape") { this.closeModal(); document.querySelectorAll(".popover.open").forEach(p => p.classList.remove("open")); } });
    // масштаб: Ctrl+Alt+= / Ctrl+Alt+− / Ctrl+Alt+0 (обычные Ctrl+=/− остаются браузеру)
    document.addEventListener("keydown", (e) => {
      if (!(e.ctrlKey && e.altKey)) return;
      if (e.key === "=" || e.key === "+") { e.preventDefault(); this.zoomStep(1); }
      else if (e.key === "-" || e.key === "_") { e.preventDefault(); this.zoomStep(-1); }
      else if (e.key === "0") { e.preventDefault(); this.setZoom(1); }
    });
    let zoomTick = 0;
    window.addEventListener("resize", () => { if (State.ui.zoomAuto) { cancelAnimationFrame(zoomTick); zoomTick = requestAnimationFrame(() => this.applyZoom()); } });
  },
  applyUi() {
    const u = State.ui;
    const sys = window.matchMedia && window.matchMedia("(prefers-color-scheme: light)").matches ? "light" : "dark";
    document.documentElement.dataset.theme = u.theme === "system" ? sys : u.theme;
    document.documentElement.dataset.density = u.density;
    document.documentElement.style.setProperty("--font-size", u.font + "px");
    const rs = document.documentElement.style;
    if (this.COLOR_THEMES.includes(document.documentElement.dataset.theme)) ["--accent", "--accent-2", "--accent-soft"].forEach(k => rs.removeProperty(k));
    else { rs.setProperty("--accent", u.accent); rs.setProperty("--accent-2", u.accent); rs.setProperty("--accent-soft", u.accent + "24"); }
    const tn = this.THEMES.find(t => t[0] === document.documentElement.dataset.theme);
    if ($("themeBtn")) $("themeBtn").title = `Тема: ${tn ? tn[1] : u.theme} — клик переключает на следующую`;
    document.documentElement.style.setProperty("--sidebar-w", u.sidebar + "px");
    $("app").classList.toggle("hide-strip", !u.strip);
    this.applyZoom();
  },
  // ---- масштаб интерфейса (хранится в браузере устройства): весь интерфейс как единое целое, через CSS zoom.
  // Высота оболочки делится на масштаб (--ui-zoom), иначе при уменьшении внизу остаётся пустая полоса.
  ZOOM_MIN: 0.6, ZOOM_MAX: 1.5,
  zoomLevel() {
    const u = State.ui;
    if (!u.zoomAuto) return Math.max(this.ZOOM_MIN, Math.min(this.ZOOM_MAX, +u.zoom || 1));
    // «вписать в экран»: только уменьшение и только в настольной вёрстке (у телефона своя)
    if (window.matchMedia && window.matchMedia("(max-width: 760px), (max-width: 950px) and (max-height: 500px) and (orientation: landscape)").matches) return 1;
    const fit = Math.min(window.innerWidth / 1280, window.innerHeight / 760);
    return Math.max(this.ZOOM_MIN, Math.min(1, Math.floor(fit * 20) / 20));
  },
  applyZoom() {
    const z = this.zoomLevel(), root = document.documentElement;
    root.style.zoom = z === 1 ? "" : String(z);
    root.style.setProperty("--ui-zoom", String(z));
    const pct = $("zoomPct");
    if (pct) { pct.textContent = (State.ui.zoomAuto ? "авто " : "") + Math.round(z * 100) + "%"; pct.classList.toggle("on", !!State.ui.zoomAuto); }
  },
  setZoom(z) {
    State.ui.zoomAuto = false;
    State.ui.zoom = Math.max(this.ZOOM_MIN, Math.min(this.ZOOM_MAX, Math.round(z * 10) / 10));
    this.saveUi();
    if (typeof Settings !== "undefined" && Settings.fillUi) Settings.fillUi();
  },
  zoomStep(d) { this.setZoom(this.zoomLevel() + d * 0.1); },
  zoomFit() {
    State.ui.zoomAuto = !State.ui.zoomAuto;
    if (!State.ui.zoomAuto) State.ui.zoom = 1;
    this.saveUi();
    if (typeof Settings !== "undefined" && Settings.fillUi) Settings.fillUi();
    this.toast(State.ui.zoomAuto ? `Интерфейс вписан в экран: ${Math.round(this.zoomLevel() * 100)}%` : "Масштаб 100%", "ok");
  },
  saveUi() { try { localStorage.setItem("bf.ui", JSON.stringify(State.ui)); } catch (e) {} this.applyUi(); },
  // кнопка темы перебирает все темы по кругу; конкретную можно выбрать в Настройках или палитре Ctrl+K
  toggleTheme() { const ids = this.THEMES.map(t => t[0]); const i = ids.indexOf(document.documentElement.dataset.theme); this.setTheme(ids[(i + 1) % ids.length]); },
  setTheme(id) { State.ui.theme = id; this.saveUi(); if (typeof Settings !== "undefined") Settings.fillUi(); },
  toggleSidebar() { const c = $("app").classList.toggle("sidebar-collapsed"); try { localStorage.setItem("bf.sidebar", c ? "0" : "1"); } catch (e) {} },
  applyAdmin() {
    const a = State.isAdmin;
    document.querySelectorAll(".admin-only").forEach(el => { el.style.display = a ? "" : "none"; });
    document.querySelectorAll(".super-admin-only").forEach(el => { el.style.display = State.you && State.you.is_super_admin ? "" : "none"; });
    document.querySelectorAll(".non-admin-only").forEach(el => { el.style.display = a ? "none" : ""; });
    this.applyAccountFeatures();
    if (this.tab === "accounts" && State.you && !State.you.is_super_admin) this.showTab("chat");
    const badge = $("meAdminBadge");
    badge.style.display = a ? "" : "none";
    // супер-админ виден явно: он читает и чужие личные ветки
    badge.textContent = State.you?.role === "dev_admin" ? "DEVADMIN" : State.you && State.you.is_super_admin ? "SUPER-ADMIN" : "ADMIN";
    badge.title = State.you && State.you.is_super_admin
      ? "Супер-админ: полная правка хаба, доступ ко всем чатам (просмотр чужих личных веток пишется в журнал безопасности)"
      : "Доступны функции администратора";
    const lo = $("logoutBtn"); if (lo) lo.style.display = (State.you && State.you.auth_enabled) ? "" : "none";
    if (!a && ["admin", "config", "legion"].includes(this.tab)) this.showTab("chat");
  },
  applyAccountFeatures() {
    const f = State.you?.features || [];
    const agents = document.querySelector('[data-tab="agents"]');
    if (agents) agents.style.display = State.isAdmin || f.includes("agents") ? "" : "none";
    document.querySelectorAll("[data-legion-entry]").forEach(entry => {
      entry.style.display = State.isAdmin && State.legionEnabled ? "" : "none";
    });
    const features = document.querySelector('[data-tab="account-access"]');
    if (features) features.style.display = !State.isAdmin && (f.includes("usage") || f.includes("requests")) ? "" : "none";
  },
  showTab(name, silent) {
    if (name === "neurolab") name = "tasks";
    if (name === "legion" && !(State.isAdmin && State.legionEnabled)) return;
    if (name === "accounts" && State.you && !State.you.is_super_admin) return;
    const view = name === "lab" ? "chat" : name;          // test-lab — тот же чат, но со своими ветками и режимами
    if (!$("view-" + view)) return;
    if (typeof ReasoningHistory !== "undefined") ReasoningHistory.close(false);
    if (this.tab === "accounts" && name !== "accounts" && typeof Accounts !== "undefined") Accounts.leave();
    this.tab = name;
    document.querySelectorAll(".tab").forEach(b => b.classList.toggle("active", b.dataset.tab === name));
    document.querySelectorAll(".view").forEach(v => v.classList.toggle("active", v.id === "view-" + view));
    if (view === "chat" && typeof Lab !== "undefined") Lab.enter(name === "lab");
    if (!silent) history.replaceState(null, "", "#" + name);
    const hooks = { telemetry: () => Telemetry.refresh(true), users: () => Users.refresh(), prompts: () => Prompts.render(), settings: () => WorkNavigation.openPersonal(),
      tasks: () => WorkNavigation.openTasks(), config: () => WorkNavigation.openConfig(), models: () => Models.open(), admin: () => Admin.open(), accounts: () => Accounts.open(), "account-access": () => Accounts.features(), help: () => Help.render(), atlases: () => Atlases.open(), agents: () => AgentSys.open(), sky: () => Sky.open(), cog: () => Cog.open(), legion: () => Legion.open(), builder: () => Builder.open(), neurolab: () => UI.showTab("tasks"), logs: () => Logs.open(), terminal: () => Term.open() };
    if (name !== "terminal" && name !== "tasks" && typeof NeuroLab !== "undefined") NeuroLab.leave();      // скрытая лаборатория не опрашивает сервер
    if (name !== "builder" && typeof Builder !== "undefined") Builder.leave();
    if (name !== "legion" && typeof Legion !== "undefined") Legion.leave();
    if (name !== "logs" && typeof Logs !== "undefined") Logs.leave();                  // лента логов перестаёт опрашивать при уходе
    if (name !== "agents" && typeof AgentSys !== "undefined") AgentSys.leave();        // панель агента не опрашивает хаб со скрытой вкладки
    if (name !== "terminal" && typeof Term !== "undefined") Term.leave();              // терминал — тоже
    try { if (hooks[name]) hooks[name](); } catch (e) { console.error(e); }
  },
  togglePopover(id) { const p = $(id); const open = p.classList.contains("open"); document.querySelectorAll(".popover.open").forEach(x => x.classList.remove("open")); if (!open) p.classList.add("open"); },
  toast(msg, kind = "", ms = 3200) {
    const el = document.createElement("div"); el.className = "toast " + kind; el.appendChild(this.safeInline(msg)); $("toasts").appendChild(el);
    setTimeout(() => { el.style.opacity = "0"; el.style.transition = "opacity .3s"; setTimeout(() => el.remove(), 300); }, ms);
  },
  // Уведомление: из разметки остаются только b, i, code, br без атрибутов, всё остальное — текст (NS2-3).
  safeInline(html) {
    const t = document.createElement("template"); t.innerHTML = String(html == null ? "" : html);
    const clean = node => { for (const c of Array.from(node.childNodes)) {
      if (c.nodeType === 3) continue;
      if (c.nodeType !== 1 || !/^(B|I|CODE|BR)$/.test(c.tagName)) { c.replaceWith(document.createTextNode(c.textContent || "")); continue; }
      for (const at of Array.from(c.attributes)) c.removeAttribute(at.name);
      clean(c);
    } };
    clean(t.content); return t.content;
  },
  copyTunnel() { const url = `${location.protocol}//${State.tunnel}:${State.port}`; navigator.clipboard?.writeText(url); this.toast("Скопировано: " + url, "ok"); },
  modal(title, bodyHtml, onOk, okLabel = "OK", wide = false) {
    $("modalTitle").textContent = title; $("modalBody").innerHTML = bodyHtml; $("modalBox").classList.toggle("wide", !!wide);
    $("modalFoot").innerHTML = onOk ? `<button class="btn" onclick="UI.closeModal()">Отмена</button><button class="btn primary" id="modalOk">${esc(okLabel || "OK")}</button>` : '<button class="btn" onclick="UI.closeModal()">Закрыть</button>';
    if (onOk) $("modalOk").onclick = async () => { try { const keep = await onOk(); if (keep !== true) this.closeModal(); } catch (e) { UI.toast("Ошибка: " + esc(e.message), "err"); } };
    $("modal").classList.add("open");
    const inp = $("modalBody").querySelector("input[type=text],textarea"); if (inp) { inp.focus(); inp.select && inp.select(); if (inp.tagName === "INPUT" && onOk) inp.addEventListener("keydown", e => { if (e.key === "Enter") $("modalOk").click(); }); }
  },
  closeModal() { $("modal").classList.remove("open"); },
  confirm(title, text, onOk, okLabel = "Да") { if (State.you?.role === "dev_admin") { onOk?.(); return; } this.modal(title, `<div style="line-height:1.5">${text}</div>`, onOk, okLabel); },
  prompt(title, value, onOk) { this.modal(title, `<input type="text" id="modalInput" style="width:100%" value="${esc(value)}">`, () => onOk($("modalInput").value), "Сохранить"); },
  info(title, html, wide) { this.modal(title, html, null, "", wide); },
};

// ---------------------------------------------------------------------------
// Sparklines + markdown
// ---------------------------------------------------------------------------
function spark(canvas, data, color, max = 100) {
  if (!canvas) return;
  const dpr = window.devicePixelRatio || 1;
  const w = canvas.clientWidth || 120, h = canvas.clientHeight || 28;
  if (canvas.width !== w * dpr || canvas.height !== h * dpr) { canvas.width = w * dpr; canvas.height = h * dpr; }
  const ctx = canvas.getContext("2d"); ctx.setTransform(dpr, 0, 0, dpr, 0, 0); ctx.clearRect(0, 0, w, h);
  if (!data || data.length < 2) return;
  const pts = data.slice(-80); const mx = max === "auto" ? Math.max(1, ...pts) * 1.1 : max;
  const step = w / (pts.length - 1);
  ctx.beginPath();
  pts.forEach((v, i) => { const y = h - 2 - Math.min(1, Math.max(0, (v || 0) / mx)) * (h - 4); i ? ctx.lineTo(i * step, y) : ctx.moveTo(0, y); });
  ctx.strokeStyle = color; ctx.lineWidth = 1.5; ctx.stroke();
  ctx.lineTo(w, h); ctx.lineTo(0, h); ctx.closePath(); ctx.fillStyle = color + "22"; ctx.fill();
}

// Разбор линеен на любом входе: у каждого шаблона пустая серия и ограничитель не пересекаются, поэтому откат не умножается,
// поиск пары из inline идёт только до следующего такого же символа, а скобки ссылки ищет links вперёд, с запоминанием.
// whole: разобрать всё. Для показа не нужно: DOM из мегабайт разметки занял бы вкладку и при линейном разборе.
function md(src, whole) {
  if (!src) return "";
  src = String(src);
  const head = whole ? src : mdHead(src), note = head.length < src.length ? mdNote(src, head.length) : "";
  // Точка в регулярках не проходит через CR и U+2028/9, а NUL — метка блока кода: до разбора их во входе быть не должно.
  src = head.replace(/\r\n?|[\u2028\u2029]/g, "\n").replace(/\x00/g, "");
  const fences = [];
  let s = src.replace(/```([\w+-]*)[ \t]*\n([\s\S]*?)```/g, (m, lang, code) => { fences.push({ lang, code }); return ` F${fences.length - 1} `; });
  s = s.replace(/```([\w+-]*)[ \t]*\n([\s\S]*)$/g, (m, lang, code) => { fences.push({ lang, code }); return ` F${fences.length - 1} `; });
  s = esc(s);
  // Ссылка markdown и голый адрес — один проход: иначе второй поиск войдёт в готовый тег и вынесет текст модели из href.
  // close и stop — ближайшие ] и конец адреса: для всех [ до них это один и тот же ответ, поэтому хвост просматривается один раз.
  const links = (t) => {
    if (!t.includes("http")) return t;
    const find = /\[|(^|[\s(])(https?:\/\/[^\s<)\x00]+)/g, scheme = /https?:\/\//y, urlEnd = /[)\s\x00]/g;
    let out = "", from = 0, close = -1, stop = -1, m;
    while ((m = find.exec(t))) {
      if (m[2]) { out += t.slice(from, m.index) + `${m[1]}<a href="${m[2]}" target="_blank" rel="noopener">${m[2]}</a>`; from = find.lastIndex; continue; }
      if (close <= m.index) { close = t.indexOf("]", m.index + 1); if (close < 0) close = t.length; }
      if (close === m.index + 1 || t[close + 1] !== "(") continue;
      scheme.lastIndex = close + 2;
      if (!scheme.test(t)) continue;
      const url = scheme.lastIndex;
      if (stop < url) { urlEnd.lastIndex = url; const e = urlEnd.exec(t); stop = e ? e.index : t.length; }
      if (stop === url || t[stop] !== ")") continue;
      out += t.slice(from, m.index) + `<a href="${t.slice(close + 2, stop)}" target="_blank" rel="noopener">${t.slice(m.index + 1, close)}</a>`;
      from = find.lastIndex = stop + 1;
    }
    return out + t.slice(from);
  };
  const inline = (t) => !/[`*_~[]|http/.test(t) ? t : links(t
    .replace(/`([^`\n]+)`/g, (m, c) => `<code>${c}</code>`)
    .replace(/\*\*([^*\n]+)\*\*/g, "<strong>$1</strong>")
    .replace(/(^|[\s(])\*([^*\n]+)\*(?=[\s).,;:!?]|$)/g, "$1<em>$2</em>")
    .replace(/(^|[\s(])_([^_\n]+)_(?=[\s).,;:!?]|$)/g, "$1<em>$2</em>")
    .replace(/~~([^~\n]+)~~/g, "<del>$1</del>"));
  const lines = s.split("\n"); const out = []; let i = 0;
  // trim, а не \s* по краям: пробелы рядом с необязательной чертой давали N² разбиений на строке из N пробелов.
  const isTableSep = (l) => /^\|?\s*:?-{2,}:?\s*(\|\s*:?-{2,}:?\s*)*\|?$/.test(l.trim());
  while (i < lines.length) {
    let l = lines[i];
    if (/^\s*$/.test(l)) { i++; continue; }
    let m;
    if ((m = l.match(/^\s*(#{1,4})\s+(.*)$/))) { out.push(`<h${m[1].length}>${inline(m[2])}</h${m[1].length}>`); i++; continue; }
    if (/^\s*([-*_])\s*\1\s*\1[\s\1]*$/.test(l)) { out.push("<hr>"); i++; continue; }
    if (/^\s*&gt;/.test(l)) { const b = []; while (i < lines.length && /^\s*&gt;/.test(lines[i])) { b.push(lines[i].replace(/^\s*&gt;\s?/, "")); i++; } out.push(`<blockquote>${inline(b.join("<br>"))}</blockquote>`); continue; }
    if (l.includes("|") && i + 1 < lines.length && isTableSep(lines[i + 1])) {
      const cells = (r) => r.trim().replace(/^\|/, "").replace(/\|$/, "").split("|").map(c => inline(c.trim()));
      const head = cells(l); i += 2; const rows = [];
      while (i < lines.length && lines[i].includes("|") && !/^\s*$/.test(lines[i])) { rows.push(cells(lines[i])); i++; }
      out.push(`<table><thead><tr>${head.map(c => `<th>${c}</th>`).join("")}</tr></thead><tbody>${rows.map(r => `<tr>${r.map(c => `<td>${c}</td>`).join("")}</tr>`).join("")}</tbody></table>`);
      continue;
    }
    if ((m = l.match(/^\s*([-*+•]|\d+[.)])\s+/))) {
      const ordered = /\d/.test(m[1]); const items = [];
      while (i < lines.length && (m = lines[i].match(/^\s*([-*+•]|\d+[.)])\s+(.*)$/))) {
        let item = m[2]; i++;
        while (i < lines.length && /^\s{2,}\S/.test(lines[i]) && !/^\s*([-*+•]|\d+[.)])\s+/.test(lines[i])) { item += " " + lines[i].trim(); i++; }
        items.push(`<li>${inline(item)}</li>`);
      }
      // внешняя проверка мягче внутренней: строка, которую цикл не взял, уходит в абзац, иначе i не растёт
      if (!items.length) { out.push(`<p>${inline(l)}</p>`); i++; continue; }
      out.push(`<${ordered ? "ol" : "ul"}>${items.join("")}</${ordered ? "ol" : "ul"}>`); continue;
    }
    if (/^\s* F\d+ \s*$/.test(l)) { out.push(l.trim()); i++; continue; }
    const p = []; while (i < lines.length && !/^\s*$/.test(lines[i]) && !/^\s*(#{1,4}\s|&gt;|([-*+•]|\d+[.)])\s| F)/.test(lines[i]) && !(lines[i].includes("|") && i + 1 < lines.length && isTableSep(lines[i + 1]))) { p.push(lines[i]); i++; }
    // строка, которую не забрал ни один блок (например, «    <метка кода> текст»), — в абзац,
    // иначе i не растёт и вкладка виснет навсегда (test-lab 24.09: ``` внутри списка с отступом)
    if (!p.length) { p.push(lines[i]); i++; }
    if (p.length) out.push(`<p>${inline(p.join("<br>"))}</p>`);
  }
  let html = out.join("\n") + note;
  html = html.replace(/ F(\d+) /g, (m, idx) => { const f = fences[+idx]; if (!f) return ""; const id = "c" + Math.random().toString(36).slice(2, 9); return `<pre><span class="lang">${esc(f.lang)}</span><button class="btn sm copy" onclick="copyCode(${jsArg(id)},this)">📋</button><code id="${id}">${esc(f.code.replace(/\n$/, ""))}</code></pre>`; });
  return html;
}
const MD_SHOW = 200000;      // символов за один показ
const mdLong = new Map();    // id -> { text, at }: весь текст для кнопок пометки. Текст живёт, пока сообщение на экране, поэтому записей немного
function mdHead(text) {
  if (text.length <= MD_SHOW) return text;
  const line = text.lastIndexOf("\n", MD_SHOW);
  return text.slice(0, line > MD_SHOW * .9 ? line : MD_SHOW - (text.charCodeAt(MD_SHOW - 1) >> 10 === 54 ? 1 : 0));   // суррогатную пару не разрезать
}
function mdNote(text, at) {
  const id = "m" + Math.random().toString(36).slice(2, 9);
  mdLong.set(id, { text, at });
  for (const old of mdLong.keys()) { if (mdLong.size <= 64) break; mdLong.delete(old); }
  return `<div class="md-cut"><span>${mdShown(at, text)}</span> <button class="btn sm ghost" onclick="mdMore(${jsArg(id)},this)">Показать ещё</button> <button class="btn sm ghost" onclick="mdSave(${jsArg(id)},this)">Скачать весь текст</button></div>`;
}
const mdShown = (at, text) => `Показано ${at.toLocaleString("ru")} из ${text.length.toLocaleString("ru")} символов`;
// Продолжение идёт простым текстом и той же порцией: и разбор, и показ остаются ограниченными.
function mdMore(id, btn) {
  const rec = mdLong.get(id), box = btn.parentElement;
  if (!rec) { box.firstElementChild.textContent = "Текст обновился: откройте сообщение заново"; return; }
  const part = mdHead(rec.text.slice(rec.at)), pre = document.createElement("pre");
  pre.className = "md-rest"; pre.textContent = part;
  box.before(pre);
  rec.at += part.length;
  box.firstElementChild.textContent = mdShown(rec.at, rec.text);
  if (rec.at >= rec.text.length) btn.remove();
}
function mdSave(id, btn) {
  const rec = mdLong.get(id);
  if (!rec) { btn.parentElement.firstElementChild.textContent = "Текст обновился: откройте сообщение заново"; return; }
  const link = document.createElement("a"), url = URL.createObjectURL(new Blob([rec.text], { type: "text/plain" }));
  link.href = url; link.download = "текст.txt"; link.click();
  setTimeout(() => URL.revokeObjectURL(url), 5000);
}
function copyCode(id, btn) { const el = $(id); if (!el) return; navigator.clipboard?.writeText(el.textContent).then(() => { btn.textContent = "✅"; setTimeout(() => btn.textContent = "📋", 1500); }); }

// ---------------------------------------------------------------------------
// Threads (sidebar)
// ---------------------------------------------------------------------------
const Threads = {
  filter: localStorage.getItem("bf.threadFilter") || "all",
  // Хаб отдаёт свежие чаты, остальные догружаются кнопкой под списком. Опрос заменяет только свежие, поэтому догруженные хранятся отдельно.
  older: [], total: 0,
  absorb(s) {
    const fresh = new Set(s.threads.map(t => t.id));
    this.older = this.older.filter(t => !fresh.has(t.id));
    this.total = s.threads_total ?? s.threads.length;
    State.threads = s.threads.concat(this.older);
  },
  async more() {
    try {
      const r = await api("/api/threads?offset=" + State.threads.length);
      const known = new Set(State.threads.map(t => t.id)), added = r.threads.filter(t => !known.has(t.id));
      this.older.push(...added); State.threads = State.threads.concat(added);
      this.total = r.threads_total ?? this.total;
      this.render();
    } catch (e) { UI.toast(esc(e.message), "err"); }
  },
  async create() {
    const lab = Lab.on;
    const mode = lab ? (Lab.isLabMode(Chat.mode) ? Chat.mode : "aml") : (Chat.mode === "aml_ab" ? "single" : Chat.mode);
    const payload = { title: lab ? "Тест AML" : "Новый чат", mode, node: $("targetNode").value || "pc_primary", visibility: "private", lab };
    if (mode === "pipeline") { payload.pipeline_protocol = $("pipelineProtocol").value; payload.pipeline_plan = Chat.pipelineDraft; }
    if (mode === "hybrid") payload.plan = Chat.planDraft || Chat.pipelineAsPlan(true);
    let r;
    try { r = await api("/api/threads/create", payload); } catch (e) { UI.toast(esc(e.message), "err", 6000); return; }      // квота хаба: отказ должен быть виден
    State.threads.unshift({ ...r.thread, count: 0, preview: "" });
    this.select(r.thread.id); this.render(); UI.showTab(lab ? "lab" : "chat"); $("taskInput").focus();
  },
  // Общая комната: переписка между пользователями; модель — по желанию владельца.
  createRoom() {
    UI.prompt("Название комнаты", "Общая комната", async (title) => {
      let r;
      try { r = await api("/api/threads/create", { title: title || "Общая комната", mode: Chat.mode, node: $("targetNode").value || "pc_primary", visibility: "shared", llm_enabled: false }); } catch (e) { UI.toast(esc(e.message), "err", 6000); return; }
      State.threads.unshift({ ...r.thread, count: 0, preview: "" });
      this.select(r.thread.id); this.render(); UI.showTab("chat");
      UI.toast("Комната создана — её видят все пользователи хаба", "ok");
      $("taskInput").focus();
    });
  },
  async setLlm(on) {
    if (!State.currentThreadId) return;
    await api("/api/threads/meta", { thread_id: State.currentThreadId, llm_enabled: !!on });
    if (State.thread) State.thread.llm_enabled = !!on;
    const t = State.threads.find(x => x.id === State.currentThreadId); if (t) t.llm_enabled = !!on;
    Chat.applyThreadToComposer(State.thread); this.render();
    UI.toast(on ? "Модель подключена к комнате" : "Модель отключена от комнаты", "ok");
  },
  async showParticipants() {
    if (!State.currentThreadId) return;
    try {
      const r = await api("/api/threads/participants", { thread_id: State.currentThreadId });
      const rows = (r.participants || []).map(p => {
        const ban = State.isSuperAdmin && p.id && p.id !== (State.you && State.you.id)
          ? (p.banned ? `<button class="btn sm" onclick="Threads.unban(${esc(JSON.stringify(p.ban_ids || [p.id]))})">Разбанить</button>`
                      : `<button class="btn sm danger" onclick="Threads.ban(${jsArg(p.id)},${jsArg(p.name)})">Забанить</button>`)
          : "";
        // адреса устройства — только супер-админу; бан по адресу закрывает и новые client_id с него (B20)
        // кнопка — у каждого ещё не забаненного адреса, в том числе после бана только по client_id (B20, critic 02.10)
        const ipsBanned = p.ips_banned || [];
        const ips = State.isSuperAdmin && (p.ips || []).length
          ? `<div class="small muted" style="padding:0 0 4px 0">Устройство: ${(p.ips || []).map(ip => `<span class="mono">${esc(ip)}</span> ` + (ipsBanned.includes(ip)
              ? '<span class="small">(адрес забанен)</span>'
              : `<button class="btn sm danger" onclick="Threads.banIp(${jsArg(ip)},${jsArg(p.name)})" title="Закрыть хаб для всех, кто входит с этого адреса">Бан по адресу</button>`)).join(" ")}${p.banned && ipsBanned.length < (p.ips || []).length ? " — бан по идентификатору браузера не закрывает новые идентификаторы с этого адреса" : ""}</div>`
          : (State.isSuperAdmin && p.id ? '<div class="small muted" style="padding:0 0 4px 0">Адрес устройства неизвестен — бан будет только по идентификатору браузера</div>' : "");
        return `<div class="row" style="justify-content:space-between;padding:4px 0">
          <span>${p.is_owner ? "👑 " : ""}${esc(p.name)}${p.banned ? ' <span class="muted small">(забанен)</span>' : ""}</span>
          <span class="row small muted">${p.messages} сообщ. ${ban}</span></div>${ips}`;
      }).join("") || '<div class="muted small">Пока никто не писал</div>';
      UI.modal("Участники чата", rows);
    } catch (e) { UI.toast("Ошибка: " + esc(e.message), "err"); }
  },
  ban(cid, name) {
    UI.prompt(`Причина бана — ${name || "участник"}`, "", async (reason) => {
      const r = await api("/api/admin/ban", { client_id: cid, name, reason });
      UI.toast(r.warning ? "Забанен только по идентификатору браузера: " + esc(r.warning) : "Участник забанен", r.warning ? "warn" : "ok", r.warning ? 7000 : 3000);
      this.showParticipants();
    });
  },
  banIp(ip, name) {
    UI.prompt(`Бан устройства ${ip} — ${name || "участник"}. Все, кто входит с этого адреса, потеряют доступ. Причина:`, "", async (reason) => {
      await api("/api/admin/ban", { ip, name, reason });
      UI.toast(`Устройство ${esc(ip)} забанено`, "ok"); this.showParticipants();
    });
  },
  async unban(ids) {          // бан участника может лежать и под его client_id, и под адресом устройства ip:<адрес>
    for (const cid of [].concat(ids)) await api("/api/admin/unban", { client_id: cid }).catch(() => {});
    UI.toast("Бан снят", "ok"); this.showParticipants();
  },
  setFilter(f) { this.filter = f; try { localStorage.setItem("bf.threadFilter", f); } catch (e) {} this.render(); },
  select(id) {
    if (!id) return;
    if (State.currentThreadId !== id) {
      Chat.flushPlanDraft();
      if (typeof ReasoningHistory !== "undefined") ReasoningHistory.reset();
      State.thread = null;
      Chat.msgEls = {};
      $("messages").querySelectorAll(".msg,.active-banner").forEach(e => e.remove());
      const cached = State.threads.find(x => x.id === id);
      if (cached) Chat.applyThreadToComposer(cached);
    }
    State.currentThreadId = id; try { localStorage.setItem("bf.thread", id); } catch (e) {}
    this.render(); Chat.loadThread(true, true);
    if (window.innerWidth < 900) $("app").classList.add("sidebar-collapsed");
  },
  render() {
    document.querySelectorAll("#threadFilter button").forEach(b => b.classList.toggle("active", b.dataset.f === this.filter));
    const q = ($("threadSearch").value || "").toLowerCase();
    const list = $("threadList"); list.innerHTML = "";
    let items = State.threads.filter(t => Lab.kindOk(t) && (!q || (t.title || "").toLowerCase().includes(q) || (t.preview || "").toLowerCase().includes(q)));
    if (this.filter === "mine") items = items.filter(t => t.visibility !== "shared" && (t.is_owner || t.id === State.currentThreadId));
    if (this.filter === "rooms") items = items.filter(t => t.visibility === "shared");
    const pinned = items.filter(t => t.pinned), rest = items.filter(t => !t.pinned);
    const group = (label, arr) => {
      if (!arr.length) return;
      if (label) { const g = document.createElement("div"); g.className = "thread-group-label"; g.textContent = label; list.appendChild(g); }
      arr.forEach(t => {
        const el = document.createElement("div"); el.className = "thread-item" + (t.id === State.currentThreadId ? " active" : "");
        const mine = t.is_owner;
        const room = t.visibility === "shared";
        // 👥 — общая комната, 🔒 — чужая личная ветка (её видит только супер-админ)
        const kind = room ? '<span title="Общая комната — видят все">👥</span>'
          : (!mine ? '<span title="Личная ветка другого пользователя — открыта вам как супер-админу">🔒</span>' : "");
        el.innerHTML = `<div class="thread-title">${t.pinned ? '<span class="pin">📌</span> ' : ""}${kind ? kind + " " : ""}${esc(t.title || "Без названия")}</div>
          <div class="thread-meta">${t.busy ? '<span class="busy">⏳</span>' : ""}<span>${room && !t.llm_enabled ? "без модели" : (MODE_LABEL[t.mode] || "")}</span><span>· ${t.count}</span><span>· ${fmtDate(t.updated_at)}</span>${!mine ? `<span class="owner" title="Владелец ветки">· 👤 ${esc(t.owner_name || "?")}</span>` : ""}</div>
          <div class="thread-actions">
            <button class="btn ghost sm" title="Переименовать" onclick="event.stopPropagation();Threads.rename(${jsArg(t.id)})">✎</button>
            <button class="btn ghost sm" title="${t.pinned ? "Открепить" : "Закрепить"}" onclick="event.stopPropagation();Threads.pin(${jsArg(t.id)},${!t.pinned})">📌</button>
            <button class="btn ghost sm" title="Удалить ветку" onclick="event.stopPropagation();Threads.remove(${jsArg(t.id)})">🗑</button>
          </div>`;
        el.onclick = () => this.select(t.id);
        list.appendChild(el);
      });
    };
    group(pinned.length ? "Закреплённые" : "", pinned); group(pinned.length ? "Остальные" : "", rest);
    if (!items.length && Lab.on) list.innerHTML = `<div class="muted small" style="padding:10px">Тестовых веток пока нет — нажмите «＋ Личный чат», чтобы начать тест AML</div>`;
    else if (!items.length) list.innerHTML = `<div class="muted small" style="padding:10px">${this.filter === "mine" ? "У вас пока нет личных веток — создайте новый чат" : this.filter === "rooms" ? "Комнат пока нет — создайте общую комнату" : "Ничего не найдено"}</div>`;
    const hidden = this.total - State.threads.length;
    if (hidden > 0) { const more = document.createElement("button"); more.className = "btn ghost sm"; more.style.margin = "8px 10px"; more.textContent = `Показать ещё (${hidden})`; more.onclick = () => this.more(); list.appendChild(more); }
  },
  rename(id) { const t = State.threads.find(x => x.id === id); UI.prompt("Название ветки", t?.title || "", async (v) => { await api("/api/threads/rename", { thread_id: id, title: v }); if (t) t.title = v; this.render(); if (id === State.currentThreadId) $("chatTitle").value = v; }); },
  async renameCurrent(v) { if (!State.currentThreadId) return; await api("/api/threads/rename", { thread_id: State.currentThreadId, title: v }); const t = State.threads.find(x => x.id === State.currentThreadId); if (t) t.title = v; this.render(); },
  async pin(id, val) { await api("/api/threads/meta", { thread_id: id, pinned: val }); const t = State.threads.find(x => x.id === id); if (t) t.pinned = val; this.render(); },
  remove(id) {
    const t = State.threads.find(x => x.id === id);
    UI.confirm("Удалить ветку", `Удалить «${esc(t?.title || "")}» со всеми сообщениями?${t && !t.is_owner ? "<br><b>Это чат другого пользователя.</b>" : ""}`, async () => {
      const r = await api("/api/threads/delete", { thread_id: id }); this.absorb(r);
      if (State.currentThreadId === id) { State.currentThreadId = null; if (State.threads[0]) this.select(State.threads[0].id); else this.create(); } else this.render();
      UI.toast("Ветка удалена", "ok");
    }, "Удалить");
  },
};

// ---------------------------------------------------------------------------
// Chat
// ---------------------------------------------------------------------------
const Chat = {
  mode: "single", msgEls: {}, busy: false, panel: null, planDraft: null, pipelineDraft: null, councilDraft: null, saveTimer: null,
  init() {
    // Ctrl+Enter: в комнате без подключённой модели отправляет сообщение людям
    $("taskInput").addEventListener("keydown", (e) => {
      if (e.key === "Enter" && (e.ctrlKey || e.metaKey)) {
        e.preventDefault();
        const t = State.thread;
        if (t && t.visibility === "shared" && !t.llm_enabled) this.say(); else this.submit();
      }
    });
    $("taskInput").addEventListener("input", (e) => { const t = e.target; t.style.height = "auto"; t.style.height = Math.min(260, t.scrollHeight) + "px"; });
    try { const p = JSON.parse(localStorage.getItem("bf.params") || "{}"); $("pTemp").value = p.temperature ?? ""; $("pMax").value = p.max_tokens ?? ""; $("pReason").value = p.reasoning_effort ?? ""; $("pHist").value = p.history_turns ?? ""; } catch (e) {}
    ["pTemp", "pMax", "pReason", "pHist"].forEach(id => $(id).addEventListener("change", () => this.saveParams()));
    Sky.initComposer();
  },
  saveParams() { try { localStorage.setItem("bf.params", JSON.stringify(this.params())); } catch (e) {} },
  resetParams() { $("pTemp").value = ""; $("pMax").value = ""; $("pReason").value = ""; $("pHist").value = ""; this.saveParams(); },
  params() { const o = {}; const t = $("pTemp").value, m = $("pMax").value, h = $("pHist").value, r = $("pReason").value; if (t !== "") o.temperature = +t; if (m !== "") o.max_tokens = +m; if (h !== "") o.history_turns = +h; if (r !== "") o.reasoning_effort = r; return o; },

  // ---- thread meta <-> composer (the thread is the source of truth)
  applyThreadToComposer(t) {
    this.mode = t.mode || "single";
    $("pipelineProtocol").value = t.pipeline_protocol || "text";
    document.querySelectorAll("#modeSeg button").forEach(b => b.classList.toggle("active", b.dataset.mode === this.mode));
    if (t.node && State.nodes[t.node]) $("targetNode").value = t.node;
    this.fillGuiTargets(t.gui_node);
    $("skillSelect").value = t.skill || "default"; if (!$("skillSelect").value) $("skillSelect").value = "default";
    $("noRoles").checked = !!t.no_roles;
    if ($("noHistory")) $("noHistory").checked = !!t.no_history;
    if (t.mode === "hybrid") {
      this.planDraft = (t.plan && Array.isArray(t.plan.stages))
        ? JSON.parse(JSON.stringify(t.plan))
        : this.pipelineAsPlan(true);
      if (!t.plan && t.id && !t.detail_omitted) this.saveMeta({ plan: this.planDraft }, t.id);   // detail_omitted: план есть, сводка его не несёт
    } else {
      this.planDraft = t.plan ? JSON.parse(JSON.stringify(t.plan)) : null;
    }
    this.pipelineDraft = t.pipeline_plan ? JSON.parse(JSON.stringify(t.pipeline_plan)) : this.pipelineAsPlan();
    this.councilDraft = t.council ? JSON.parse(JSON.stringify(t.council)) : null;
    Lab.draft = t.aml ? JSON.parse(JSON.stringify(t.aml)) : null;
    this.fillTargetModels();
    this.refreshModeUi();
    if (this.panel === "plan") this.renderPlanEditor();
    if (this.panel === "council") this.renderCouncilEditor();
    if (this.panel === "lab") Lab.renderPanel();
    this.applyThreadKind(t);
  },
  // Вид композера зависит от типа чата: в комнате можно писать людям, а модель —
  // только если её подключил владелец комнаты.
  applyThreadKind(t) {
    const room = t && t.visibility === "shared";
    const llm = !room || t.llm_enabled;
    const manage = !t || t.can_manage;
    $("btnSay").style.display = room ? "" : "none";
    $("btnSend").style.display = llm ? "" : "none";
    $("btnRoomPeople").style.display = room || (t && !t.is_owner) ? "" : "none";
    if (typeof Mobile !== "undefined" && Mobile._hint) Mobile._hint = "";   // не возвращать старую подсказку при выходе из моб. режима
    $("taskInput").placeholder = room
      ? (llm ? "Сообщение участникам (💬) или задача модели (🚀)…" : "Сообщение участникам комнаты… (Ctrl+Enter — отправить)")
      : "Опишите задачу или вставьте код… (Ctrl+Enter — отправить, Shift+Enter — новая строка)";
    const badges = [];
    if (room) badges.push('<span class="badge" title="Эту комнату видят все пользователи хаба">👥 Общая</span>');
    else if (t && t.is_owner) badges.push('<span class="badge" title="Личная ветка: её видите только вы и супер-админ">🔒 Личная</span>');
    else if (t) badges.push('<span class="badge warn" title="Чужая личная ветка, открыта вам как супер-админу">🔒 Чужая личная</span>');
    if (room) badges.push(llm ? '<span class="badge">🤖 Модель подключена</span>' : '<span class="badge muted">модель не подключена</span>');
    if (room && manage) badges.push(`<button class="btn sm" onclick="Threads.setLlm(${llm ? "false" : "true"})">${llm ? "Отключить модель" : "Подключить модель"}</button>`);
    const el = $("chatBadges"); if (el) el.innerHTML = badges.join(" ");
    if (typeof MemoryControl !== "undefined") MemoryControl.chat(t).catch(() => {});   // BFCTL/1: профиль памяти ветки
  },
  // Сообщение людям: в общую комнату, без обращения к модели.
  async say() {
    const input = $("taskInput"); const text = input.value.trim();
    if (!text || !State.currentThreadId) return;
    try {
      const files = this.attachments.length ? await this.uploadAttachments(State.currentThreadId) : [];
      await api("/api/messages/send", { thread_id: State.currentThreadId, content: text, files });
      input.value = ""; input.style.height = "auto"; this.attachments = []; this.renderAttach();
      this.loadThread(true);
    } catch (e) { UI.toast("Ошибка: " + esc(e.message), "err", 5000); }
  },
  saveMeta(patch, explicitThreadId) {
    const tid = explicitThreadId || State.currentThreadId;
    if (!tid) return;
    api("/api/threads/meta", { thread_id: tid, ...patch }).catch(() => {});
    const t = State.threads.find(x => x.id === tid); if (t) Object.assign(t, patch);
    if (State.thread && State.thread.id === tid) Object.assign(State.thread, patch);
  },
  setMode(mode) {
    if (mode === "pipeline" && this.mode !== "pipeline" && !State.thread?.pipeline_protocol) {
      $("pipelineProtocol").value = "aml";
      this.saveMeta({ pipeline_protocol: "aml" });
    }
    this.mode = mode;
    document.querySelectorAll("#modeSeg button").forEach(b => b.classList.toggle("active", b.dataset.mode === mode));
    this.saveMeta({ mode });
    if (mode === "hybrid") { if (!(this.planDraft && Array.isArray(this.planDraft.stages) && this.planDraft.stages.length)) { this.planDraft = this.pipelineAsPlan(true); this.saveMeta({ plan: this.planDraft }); } this.togglePanel("plan", true); }
    else if (mode === "pipeline") { if (!this.pipelineDraft) this.pipelineDraft = this.pipelineAsPlan(); this.togglePanel("plan", true); }
    else if (Lab.isLabMode(mode)) { Lab.ensureDrafts(); this.togglePanel("lab", true); }
    else if (mode === "council") { if (!this.councilDraft) { this.councilDraft = { nodes: State.nodeList().filter(n => n.enabled).map(n => n.key), moderator: $("targetNode").value, rounds: (State.settings?.council?.rounds ?? 1) }; this.saveMeta({ council: this.councilDraft }); } this.togglePanel("council", true); }
    else this.togglePanel(null);
    this.refreshModeUi();
  },
  // F1: «Авто» — хаб выбирает узел сам (POST /api/execute target_node=auto). Только для одного узла: модератор
  // консилиума, узел ветки и выбор модели по-прежнему берут узел из списка.
  autoNodeOn() { try { return localStorage.getItem("bf.autoNode") === "1"; } catch (e) { return false; } },
  sendTarget() { return this.mode === "single" && this.autoNodeOn() ? "auto" : $("targetNode").value; },
  toggleAutoNode() {
    const on = !this.autoNodeOn();
    try { localStorage.setItem("bf.autoNode", on ? "1" : "0"); } catch (e) {}
    this.refreshModeUi();
  },
  refreshModeUi() {
    const m = this.mode;
    const labMode = Lab.isLabMode(m);
    $("targetNode").style.display = (m === "single" || m === "council" || m === "sky" || labMode) ? "" : "none";
    const auto = $("autoNode");
    if (auto) {
      const on = m === "single" && this.autoNodeOn();
      auto.style.display = m === "single" ? "" : "none";
      auto.classList.toggle("primary", on); auto.setAttribute("aria-pressed", String(on));
      if (!auto.dataset.bound) { auto.dataset.bound = "1"; auto.addEventListener("click", () => this.toggleAutoNode()); }
    }
    $("targetModel").style.display = (m === "single" && State.isAdmin) ? "" : "none";
    $("planBtn").style.display = ["hybrid", "pipeline"].includes(m) ? "" : "none";
    $("planBtn").textContent = m === "pipeline" ? "🔄 Этапы" : "🧩 План ветки";
    $("councilBtn").style.display = m === "council" ? "" : "none";
    $("labBtn").style.display = labMode ? "" : "none";
    $("pipelineProtocolLabel").style.display = m === "pipeline" ? "" : "none";
    const executable = ["single", "aml", "pipeline", "hybrid"].includes(m);
    const guiAvailable = State.isAdmin && executable;
    ["toolsLabel", "devModeLabel", "guiTargetLabel", "guiApprovalLabel"].forEach(id => { if ($(id)) $(id).style.display = guiAvailable ? "" : "none"; });
    if ($("guiControls")) $("guiControls").style.display = guiAvailable ? "flex" : "none";
    $("guiTargetNode").disabled = !guiAvailable || !$("devModeOn").checked;
    $("guiApproval").disabled = !guiAvailable || !$("devModeOn").checked;
    this.refreshGuiApproval();
    $("targetNode").title = (m === "council" || labMode) ? "Модератор консилиума по умолчанию" : m === "sky" ? "Узел-диспетчер: составляет план и пишет итог" : "Целевой узел";
    const hints = { single: "Запрос уйдёт выбранному узлу вместе с историей этой ветки", all: "Запрос уйдёт параллельно на все включённые узлы — ответ каждого отдельно",
      pipeline: `Конвейер: ${this.planSummary(this.pipelineDraft)}. ${$("pipelineProtocol").value === "aml" ? "AML: передача предыдущего этапа, результаты протокола под ответами." : "Обычный текст: результаты предыдущих этапов."} Dev Mode и Агент ПК выполняет последний этап. Этапы можно изменить здесь`,
      hybrid: "Свой план ветки: этапы выполняются по очереди, узлы внутри этапа — параллельно. Агент ПК и Dev Mode выполняет первый узел последнего этапа", council: "Черновики → обсуждение между узлами → один общий ответ модератора",
      sky: "☁ Sky: узел-диспетчер делит задачу — простое локально, трудное облачным агентам — и собирает один ответ",
      aml: "Планы участников → замечания через AML/2 → ответ модератора. С Dev Mode модератор исполняет задачу на выбранном ПК", aml_ab: "test-lab: те же черновики, замечания прозой и кадрами AML — два ответа и таблица сравнения" };
    $("composerHint").textContent = hints[m] || "";
    $("planSummary").textContent = m === "hybrid" ? this.planSummary(this.planDraft) : m === "pipeline" ? this.planSummary(this.pipelineDraft) : m === "council" ? this.councilSummary(this.councilDraft) : labMode ? Lab.summary() : "";
    if ((this.panel === "plan" && !["hybrid", "pipeline"].includes(m)) || (this.panel === "council" && m !== "council") || (this.panel === "lab" && !labMode)) this.togglePanel(null);
  },
  planSummary(p) { if (!p || !p.stages || !p.stages.length) return "план пуст"; const stTxt = p.stages.map(s => (s.nodes || []).map(n => State.nodes[typeof n === "string" ? n : n.key]?.avatar || "?").join("+") || "∅").join(" → "); return (p.common_plan && p.common_plan.trim()) ? `🎯 [общий план] ${stTxt}` : stTxt; },
  councilSummary(c) { if (!c) return ""; const parts = (c.nodes || []).map(k => State.nodes[k]?.avatar || "?").join(""); return `${parts} · модератор ${State.nodes[c.moderator]?.avatar || "?"} · раундов ${c.rounds ?? 1}`; },
  pipelineAsPlan(keepHybridPlan = false) { return { common_plan: keepHybridPlan ? (this.planDraft?.common_plan || "") : "", stages: (State.settings?.pipeline || []).filter(s => State.nodes[s.node]).map((s, i) => ({ name: s.label || `Этап ${i + 1}`, nodes: [{ key: s.node, instruction: "" }], instruction: s.prompt || "", context: "all" })) }; },
  activePlanDraft() { return this.mode === "pipeline" ? this.pipelineDraft : this.planDraft; },
  setActivePlanDraft(plan) { if (this.mode === "pipeline") this.pipelineDraft = plan; else this.planDraft = plan; },
  onTargetChange() { const nk = $("targetNode").value; try { localStorage.setItem("bf.node", nk); } catch (e) {} this.fillTargetModels(); this.saveMeta({ node: nk }); },
  onSkillChange(v) { this.saveMeta({ skill: v }); const s = (State.settings?.skills || []).find(x => x.id === v); if (s) UI.toast(`${s.icon} <b>${esc(s.name)}</b>: ${esc(s.desc)}`, "", 2500); },
  onNoRoles(v) { this.saveMeta({ no_roles: v }); },
  onNoHistory(v) { this.saveMeta({ no_history: v }); },
  onPipelineProtocol(v) { this.saveMeta({ pipeline_protocol: v }); this.refreshModeUi(); if (this.panel === "plan") this.renderPlanEditor(); },

  // ---- panels: plan editor / council editor
  togglePanel(name, forceOpen) {
    const open = !!name && (forceOpen || this.panel !== name);
    this.panel = open ? name : null;
    $("panel-plan").style.display = this.panel === "plan" ? "" : "none";
    $("panel-council").style.display = this.panel === "council" ? "" : "none";
    $("panel-lab").style.display = this.panel === "lab" ? "" : "none";
    if (this.panel === "plan") this.renderPlanEditor();
    if (this.panel === "council") this.renderCouncilEditor();
    if (this.panel === "lab") Lab.renderPanel();
  },
  renderPlanEditor() {
    const sc = $("panel-plan")?.querySelector(".plan-stages");
    const prevScroll = sc ? sc.scrollTop : 0;
    const p = this.activePlanDraft() || { stages: [], common_plan: "" };
    if (!this.activePlanDraft()) this.setActivePlanDraft(p);
    if (typeof p.common_plan !== "string") p.common_plan = "";
    const nodes = State.nodeList();
    const allNodesPlan = esc(JSON.stringify({ common_plan: p.common_plan || "", stages: [{ name: "Все узлы", nodes: nodes.filter(n => n.enabled).map(n => ({ key: n.key, instruction: "" })), instruction: "", context: "none" }] }));   // в onclick: кавычка из текста плана не закроет атрибут
    const pipeline = this.mode === "pipeline";
    $("panel-plan").innerHTML = `<div class="row wrap plan-head" style="margin-bottom:6px"><b>${pipeline ? "🔄 Этапы конвейера" : "🧩 План этой ветки"}</b><span class="muted small">${pipeline ? "минимум два этапа, один узел на этап; при AML следующий получает передачу предыдущего" : "этапы идут по очереди, узлы внутри этапа — параллельно; следующий этап получает результаты предыдущих"}</span><span class="grow"></span>
        <button class="btn sm" onclick="Chat.setActivePlanDraft(Chat.pipelineAsPlan(${pipeline ? "false" : "true"}));Chat.planChanged(false,true)">${pipeline ? "Восстановить общий план" : "Взять конвейер"}</button>
        ${pipeline ? "" : `<button class="btn sm" onclick='Chat.setActivePlanDraft(${allNodesPlan});Chat.planChanged(false,true)'>Все узлы</button>`}
        <button class="btn sm" onclick="Chat.addStage()">＋ Этап</button><button class="btn ghost sm" onclick="Chat.togglePanel(null)">✕</button></div>
      <div class="plan-common" style="margin-bottom:8px">
        <div class="row" style="gap:6px;align-items:center;margin-bottom:3px">
          <span class="small" style="font-weight:600">🎯 Общий план:</span>
          <span class="muted small">сквозной план для всех этапов; узлы сопоставляют его с контекстом предшественника</span>
        </div>
        <textarea class="sm" style="width:100%;height:44px;min-height:36px;max-height:80px;resize:vertical;font-family:inherit;box-sizing:border-box" placeholder="Опишите общий план (цель и правила для всех этапов)…" oninput="Chat.activePlanDraft().common_plan=this.value;Chat.planChanged(true)">${esc(p.common_plan || "")}</textarea>
      </div>
      <div class="plan-stages">` +
      (p.stages.length ? p.stages.map((st, i) => `<div class="stage">
        <div class="row wrap"><span class="badge stage-n">${i + 1}</span><input type="text" class="sm" value="${esc(st.name || "")}" placeholder="Название этапа" style="width:170px" oninput="Chat.activePlanDraft().stages[${i}].name=this.value;Chat.planChanged(true)">
          <div class="row wrap" style="gap:4px">${nodes.map(n => { const sel = (st.nodes || []).some(x => (typeof x === "string" ? x : x.key) === n.key); return `<button class="chip ${sel ? "on" : ""} ${n.enabled ? "" : "off"}" style="--nc:${n.color}" title="${esc(n.name)}${n.enabled ? "" : " (выключен)"}" onclick="Chat.toggleStageNode(${i},${jsArg(n.key)})">${n.avatar} ${esc(n.name.length > 16 ? n.name.slice(0, 15) + "…" : n.name)}</button>`; }).join("")}</div>
          <span class="grow"></span>
          ${pipeline && $("pipelineProtocol").value === "aml" ? "" : `<select class="sm" onchange="Chat.activePlanDraft().stages[${i}].context=this.value;Chat.planChanged(false,true)" title="Какие результаты предыдущих этапов передавать"><option value="all" ${st.context === "all" ? "selected" : ""}>контекст: все этапы</option><option value="last" ${st.context === "last" ? "selected" : ""}>контекст: предыдущий узел</option><option value="none" ${st.context === "none" ? "selected" : ""}>без контекста</option></select>`}
          <button class="btn ghost sm" ${i === 0 ? "disabled" : ""} onclick="Chat.moveStage(${i},-1)">▲</button><button class="btn ghost sm" ${i === p.stages.length - 1 ? "disabled" : ""} onclick="Chat.moveStage(${i},1)">▼</button><button class="btn ghost sm danger" ${pipeline && p.stages.length <= 2 ? "disabled" : ""} onclick="Chat.activePlanDraft().stages.splice(${i},1);Chat.planChanged(false,true)">✕</button></div>
        <input type="text" class="sm" style="width:100%;margin-top:4px" value="${esc(st.instruction || "")}" placeholder="Инструкция этапа (добавляется перед задачей), например: «Проверь черновики и собери лучший ответ»" oninput="Chat.activePlanDraft().stages[${i}].instruction=this.value;Chat.planChanged(true)">
        </div>`).join("") : '<div class="muted small" style="padding:6px 0">Добавьте этап и выберите узлы</div>') +
      `</div>`;
    if (prevScroll) {
      const nextSc = $("panel-plan")?.querySelector(".plan-stages");
      if (nextSc) nextSc.scrollTop = prevScroll;
    }
  },
  addStage() {
    if (!this.activePlanDraft()) this.setActivePlanDraft({ stages: [], common_plan: "" });
    const plan = this.activePlanDraft();
    if (!plan.stages) plan.stages = [];
    const defaultNode = this.mode === "pipeline" ? (State.nodeList().find(n => n.enabled)?.key || "") : ($("targetNode")?.value || Object.keys(State.nodes || {})[0] || "");
    const nodes = defaultNode && State.nodes[defaultNode] ? [{ key: defaultNode, instruction: "" }] : [];
    plan.stages.push({ name: `Этап ${plan.stages.length + 1}`, nodes, instruction: "", context: "all" });
    this.planChanged(false, true);
    setTimeout(() => {
      const sc = $("panel-plan")?.querySelector(".plan-stages");
      if (sc) sc.scrollTop = sc.scrollHeight;
    }, 0);
  },
  moveStage(i, d) { const a = this.activePlanDraft().stages; const j = i + d; if (j < 0 || j >= a.length) return; [a[i], a[j]] = [a[j], a[i]]; this.planChanged(false, true); },
  toggleStageNode(i, key) {
    const st = this.activePlanDraft().stages; const stage = st[i]; stage.nodes = (stage.nodes || []).map(x => typeof x === "string" ? { key: x, instruction: "" } : x);
    if (this.mode === "pipeline") {
      if (!State.nodes[key]?.enabled) return;
      stage.nodes = [{ key, instruction: "" }];
    } else {
      const idx = stage.nodes.findIndex(x => x.key === key); if (idx >= 0) stage.nodes.splice(idx, 1); else stage.nodes.push({ key, instruction: "" });
    }
    this.planChanged(false, true);
  },
  planChanged(quiet, immediate) {
    if (!quiet) this.renderPlanEditor();
    const draft = this.activePlanDraft();
    $("planSummary").textContent = this.planSummary(draft);
    const targetId = State.currentThreadId;
    if (!targetId) return;
    clearTimeout(this.saveTimer);
    if (immediate) {
      this.saveTimer = null;
      this.saveMeta({ [this.mode === "pipeline" ? "pipeline_plan" : "plan"]: draft }, targetId);
    } else {
      const draftCopy = JSON.parse(JSON.stringify(draft));
      const field = this.mode === "pipeline" ? "pipeline_plan" : "plan";
      this.saveTimer = setTimeout(() => {
        this.saveTimer = null;
        this.saveMeta({ [field]: draftCopy }, targetId);
      }, 300);
    }
  },
  flushPlanDraft() {
    if (this.saveTimer) {
      clearTimeout(this.saveTimer);
      this.saveTimer = null;
    }
    const tid = State.currentThreadId;
    if (State.threads.find(x => x.id === tid)?.detail_omitted && State.thread?.id !== tid) return;   // черновик из сводки без плана: чат ещё не загружен
    if (tid && ["hybrid", "pipeline"].includes(this.mode) && this.activePlanDraft()) {
      const planCopy = JSON.parse(JSON.stringify(this.activePlanDraft()));
      this.saveMeta({ [this.mode === "pipeline" ? "pipeline_plan" : "plan"]: planCopy }, tid);
    }
  },
  renderCouncilEditor() {
    const c = this.councilDraft || (this.councilDraft = { nodes: State.nodeList().filter(n => n.enabled).map(n => n.key), moderator: $("targetNode").value, rounds: 1 });
    const nodes = State.nodeList();
    $("panel-council").innerHTML = `<div class="row wrap"><b>🤝 Консилиум</b><span class="muted small">участники пишут черновики и обсуждают их между собой; модератор выдаёт один общий ответ</span><span class="grow"></span><button class="btn ghost sm" onclick="Chat.togglePanel(null)">✕</button></div>
      <div class="row wrap" style="margin-top:6px"><span class="small muted">Участники:</span>${nodes.map(n => `<button class="chip ${(c.nodes || []).includes(n.key) ? "on" : ""} ${n.enabled ? "" : "off"}" style="--nc:${n.color}" onclick="Chat.toggleCouncilNode(${jsArg(n.key)})">${n.avatar} ${esc(n.name)}</button>`).join("")}</div>
      <div class="row wrap" style="margin-top:6px"><span class="small muted">Модератор:</span><select class="sm" onchange="Chat.councilDraft.moderator=this.value;Chat.councilChanged()">${nodes.map(n => `<option value="${n.key}" ${c.moderator === n.key ? "selected" : ""}>${n.avatar} ${esc(n.name)}</option>`).join("")}</select>
        <span class="small muted">Раундов обсуждения:</span><select class="sm" onchange="Chat.councilDraft.rounds=+this.value;Chat.councilChanged()">${[0, 1, 2, 3].map(r => `<option value="${r}" ${(c.rounds ?? 1) === r ? "selected" : ""}>${r}</option>`).join("")}</select>
        <span class="small muted">0 — сразу синтез черновиков; 1–2 обычно достаточно</span></div>`;
  },
  toggleCouncilNode(key) { const c = this.councilDraft; c.nodes = c.nodes || []; const i = c.nodes.indexOf(key); if (i >= 0) c.nodes.splice(i, 1); else c.nodes.push(key); this.councilChanged(); },
  councilChanged() { this.renderCouncilEditor(); $("planSummary").textContent = this.councilSummary(this.councilDraft); this.saveMeta({ council: this.councilDraft }); },

  // ---- selects
  fillTargets() {
    const sel = $("targetNode"); const cur = sel.value || State.thread?.node || localStorage.getItem("bf.node") || "pc_primary";
    sel.innerHTML = State.nodeList().map(n => `<option value="${n.key}" ${n.enabled ? "" : "disabled"}>${n.avatar} ${esc(n.name)} — ${esc(n.role)}${n.enabled ? "" : " (выкл.)"}</option>`).join("");
    sel.value = State.nodes[cur] ? cur : Object.keys(State.nodes)[0];
    this.fillTargetModels();
    this.fillGuiTargets();
    const ss = $("skillSelect"); const skills = (State.settings?.skills || []).filter(s => !s.hidden); const curS = ss.value || State.thread?.skill || "default";
    ss.innerHTML = skills.map(s => `<option value="${esc(s.id)}" title="${esc(s.desc)}">${s.icon} ${esc(s.name)}${s.web ? " 🌐" : ""}</option>`).join("");
    ss.value = skills.find(s => s.id === curS) ? curS : "default";
  },
  fillGuiTargets(preferred) {
    const sel = $("guiTargetNode"); if (!sel) return;
    const stored = preferred || State.thread?.gui_node || localStorage.getItem("bf.gui_node") || sel.value;
    const cur = stored || $("targetNode").value;
    const nodes = State.nodeList().filter(n => n.enabled && n.gui_enabled);
    sel.innerHTML = nodes.length ? nodes.map(n => `<option value="${esc(n.key)}">${esc(n.avatar || "💻")} ${esc(n.name)}</option>`).join("") : '<option value="">Нет узлов с разрешённым Dev Mode</option>';
    if (nodes.some(n => n.key === cur)) sel.value = cur;
    else if (stored && nodes.length) { sel.insertAdjacentHTML("afterbegin", '<option value="">Выбранный ПК недоступен — выберите другой</option>'); sel.value = ""; }
  },
  onGuiTargetChange(key) { localStorage.setItem("bf.gui_node", key); this.saveMeta({ gui_node: key }); },
  refreshGuiApproval() {
    const sel = $("guiApproval"); if (!sel) return;
    const policy = State.settings?.tools?.gui_approve || "auto";
    sel.options[0].textContent = "Общее правило: " + (policy === "auto" ? "без одобрений" : "подтверждать действия");
  },
  fillTargetModels() {
    const nk = $("targetNode").value; const n = State.nodes[nk]; const sel = $("targetModel"); if (!n) return;
    const models = State.models[nk]?.models || [];
    const opts = models.filter(m => m.type !== "embeddings").map(m => `<option value="${esc(m.id)}">${m.loaded === true ? "● " : m.loaded === false ? "○ " : ""}${esc(m.id)}${m.quant ? " · " + esc(m.quant) : ""}</option>`);
    if (!models.find(m => m.id === n.model)) opts.unshift(`<option value="${esc(n.model)}">${esc(n.model)}</option>`);
    sel.innerHTML = opts.join(""); sel.value = n.model;
  },
  async onModelPick(model) { await Nodes.setModel($("targetNode").value, model); },

  // ---- submit / stop / clear / export
  async submit() {
    const input = $("taskInput"); const submittedText = input.value, submittedFiles = this.attachments.slice(); const prompt = submittedText.trim(); if (!prompt && !submittedFiles.length) return;
    if (this.mode === "pipeline") {
      const stages = this.pipelineDraft?.stages || [];
      if (stages.length < 2 || stages.some(s => (s.nodes || []).length !== 1)) {
        UI.toast("Для конвейера нужны минимум два этапа, по одному узлу в каждом", "err", 5000);
        this.togglePanel("plan", true);
        return;
      }
    }
    // настройки test-lab берём до создания ветки: загрузка новой ветки сбрасывает черновики панели
    const lab = Lab.isLabMode(this.mode) ? (Lab.ensureDrafts(), { council: this.councilDraft, aml: Lab.draft }) : null;
    if (!State.currentThreadId) await Threads.create();
    try {
      const body = { thread_id: State.currentThreadId, mode: this.mode, target_node: this.sendTarget(), prompt: prompt || "Проанализируй приложенные файлы.", skill: $("skillSelect").value || "default", no_roles: $("noRoles").checked, no_history: !!($("noHistory") && $("noHistory").checked), ...this.params() };
      if (this.attachments.length) body.files = await this.uploadAttachments(State.currentThreadId);
      if (this.mode === "pipeline") { body.pipeline_protocol = $("pipelineProtocol").value; body.pipeline_plan = this.pipelineDraft; }
      if (State.isAdmin && $("toolsOn") && $("toolsOn").checked && ["single", "aml", "pipeline", "hybrid"].includes(this.mode)) body.tools = true;
      if (State.isAdmin && $("devModeOn") && $("devModeOn").checked && ["single", "aml", "pipeline", "hybrid"].includes(this.mode)) {
        if (!$("guiTargetNode").value) throw new Error("Выберите управляемый ПК с разрешённым Dev Mode");
        body.devmode = true; body.gui_node = $("guiTargetNode").value;
        body.gui_approve = $("guiApproval").value;
      }
      if (Sky.allowed() && $("skyOn") && $("skyOn").checked && this.mode !== "sky" && !Lab.isLabMode(this.mode)) body.sky = true;
      if (this.mode === "hybrid") body.plan = this.planDraft;
      if (this.mode === "council") body.council = this.councilDraft;
      if (lab) Object.assign(body, lab);
      if (typeof ChatDrafts !== "undefined") body.request_key = ChatDrafts.requestKey(body);
      const r = await api("/api/execute", body);
      if (body.devmode) $("guiApproval").value = "default";
      if (lab) { this.councilDraft = lab.council; Lab.draft = lab.aml; this.refreshModeUi(); }   // сервер сохранил их в ветке
      if (typeof ChatDrafts !== "undefined") ChatDrafts.sent(body.thread_id, submittedText);
      if (State.currentThreadId === body.thread_id) {
        if (input.value === submittedText) { input.value = ""; input.style.height = "auto"; }
        this.attachments = this.attachments.filter(f => !submittedFiles.includes(f)); this.renderAttach();
        if (r.thread_id !== State.currentThreadId) State.currentThreadId = r.thread_id;
        this.loadThread();
      }
    } catch (e) { if(typeof ChatDrafts!=="undefined")ChatDrafts.failed(); UI.toast("Ошибка: " + esc(e.message), "err", 5000); }
  },
  async stop() { if (!State.currentThreadId) return; await api("/api/cancel", { thread_id: State.currentThreadId }); UI.toast("Остановка генерации…", "warn"); },
  async steer() {
    if (!State.currentThreadId) return;
    const input = $("taskInput"); const text = input.value.trim();
    if (!text) { UI.toast("Напишите указание в поле ввода, затем «Вмешаться»", "warn"); input.focus(); return; }
    try {
      await api("/api/task/steer", { thread_id: State.currentThreadId, text });
      input.value = ""; input.dispatchEvent(new Event("input"));
      UI.toast("Указание отправлено — модель учтёт его на следующем шаге", "ok");
      this.loadThread();
    } catch (e) { UI.toast("Не удалось вмешаться: " + esc(e.message), "err"); }
  },
  clearThread() {
    if (!State.currentThreadId) return;
    const doClear = async () => { await api("/api/threads/clear", { thread_id: State.currentThreadId }); this.msgEls = {}; $("messages").querySelectorAll(".msg,.active-banner").forEach(e => e.remove()); this.loadThread(); UI.toast("Окно чата очищено", "ok"); };
    if (State.ui.confirmClear) UI.confirm("Очистить чат", "Удалить все сообщения этой ветки? Ветка и её настройки останутся.", doClear, "Очистить"); else doClear();
  },
  exportThread() {
    const t = State.thread; if (!t) return;
    let mdText = `# ${t.title}\n\n`;
    t.messages.forEach(m => {
      if (m.role === "user") mdText += `## 🧑 ${m.author || "Запрос"} (${m.time || ""})\n\n${m.content}\n\n`;
      else if (m.role === "sky") mdText += `### ${m.avatar || "☁"} ${m.agent_name || "облако"} (${m.kind}) — по запросу ${m.origin_name || "узла"}\n\n${m.ok ? m.content : "**Не получен:** " + (m.error || "")}\n\n`;
      else {
        mdText += `## ${m.node_avatar || ""} ${m.node_name || "Узел"}${m.step_label ? " — " + m.step_label : ""} (${m.model || ""}, ${fmtMs(m.latency_ms)})\n\n${m.error ? "**Ошибка:** " + m.error : m.content}\n\n`;
        if (m.discussion && m.discussion.length) mdText += `<details><summary>Обсуждение консилиума</summary>\n\n` + m.discussion.map(d => `### ${d.kind === "draft" ? "Черновик" : "Замечания"} — ${d.node_name} (раунд ${d.round})\n\n${d.content}\n`).join("\n") + `\n</details>\n\n`;
        if (m.sources && m.sources.length) mdText += "Источники:\n" + m.sources.map(s => `- [${s.n}] ${s.title} — ${s.url}`).join("\n") + "\n\n";
      }
    });
    const blob = new Blob([mdText], { type: "text/markdown" }); const a = document.createElement("a"); a.href = URL.createObjectURL(blob); a.download = (t.title || "chat").replace(/[^\w\dа-яё -]/gi, "_") + ".md"; a.click();
  },

  // ---- load / render
  async loadThread(scrollBottom, applyMeta) {
    if (!State.currentThreadId) return;
    const reqId = State.currentThreadId;
    try {
      const r = await api("/api/threads/" + reqId);
      if (State.currentThreadId !== reqId) return;
      const first = !State.thread || State.thread.id !== r.thread.id;
      State.thread = r.thread; this.busy = r.busy;
      if (applyMeta || first) this.applyThreadToComposer(r.thread);
      this.renderMessages(r.thread, r.active, scrollBottom);
    } catch (e) {
      if (State.currentThreadId !== reqId) return;
      if (String(e.message).includes("404") || String(e.message).includes("not found")) {
        State.currentThreadId = null;
        if (State.threads[0]) Threads.select(State.threads[0].id);
      }
    }
  },
  renderMessages(t, active, forceScroll) {
    if (typeof ReasoningHistory !== "undefined") ReasoningHistory.update(t);
    const box = $("messages"); const wasBottom = box.scrollHeight - box.scrollTop - box.clientHeight < 80;
    if (document.activeElement !== $("chatTitle")) $("chatTitle").value = t.title;
    const owner = t.owner_name && !t.is_owner ? ` · владелец: ${t.owner_name}` : "";
    $("chatMeta").textContent = `${t.messages.length} сообщ. · создана ${fmtDate(t.created_at)}${owner}`;
    $("chatEmpty").style.display = t.messages.length ? "none" : "";
    const seen = new Set();
    let lastEl = $("chatEmpty");
    t.messages.forEach(m => {
      seen.add(m.id);
      let el = this.msgEls[m.id];
      const sig = `${m.status}|${(m.content || "").length}|${(m.reasoning || "").length}|${m.error || ""}|${m.phase || ""}|${(m.discussion || []).map(d => d.status + (d.content || "").length).join(",")}|${(m.output || "").length}|${State.isAdmin}|${m.awaiting ? 1 : 0}${m.ok ? 1 : 0}|${(m.subtasks || []).map(s => s.status + s.to + (s.content || "").length).join(",")}|${m.lab ? JSON.stringify(m.lab_metrics || {}).length + "/" + (m.ab ? 1 : 0) : ""}|${JSON.stringify(m.pipeline_handoff || null)}|${JSON.stringify(m.pipeline_metrics || null)}|${typeof MemoryControl !== "undefined" ? MemoryControl.sig(m) : ""}`;
      if (!el) { el = document.createElement("div"); el.className = "msg " + m.role; this.msgEls[m.id] = el; el.dataset.sig = ""; box.insertBefore(el, lastEl.nextSibling); }
      else if (el.previousSibling !== lastEl) box.insertBefore(el, lastEl.nextSibling);
      if (el.dataset.sig !== sig) {
        const openDetails = [...el.querySelectorAll("details[open]")].map(d => d.dataset.k);
        el.innerHTML = m.role === "user" ? this.userHtml(m) : m.role === "tool" ? this.toolHtml(m) : m.role === "sky" ? Sky.cardHtml(m) : this.assistantHtml(m); el.dataset.sig = sig;
        openDetails.forEach(k => { const d = el.querySelector(`details[data-k="${k}"]`); if (d) d.open = true; });
      }
      lastEl = el;
    });
    Object.keys(this.msgEls).forEach(id => { if (!seen.has(id)) { this.msgEls[id].remove(); delete this.msgEls[id]; } });
    if (typeof MemoryControl !== "undefined") MemoryControl.observe(t);
    let banner = box.querySelector(".active-banner");
    if (active && active.length) {
      if (!banner) { banner = document.createElement("div"); banner.className = "active-banner"; }
      const a = active[0]; const stage = a.stages > 1 ? ` · этап ${a.stage || 1}/${a.stages}` : "";
      banner.innerHTML = `<div class="spinner"></div><div><b>Задача #${a.task_id}</b> ${MODE_LABEL[a.mode] || ""}${stage} · ${esc(a.status)}</div>`;
      box.appendChild(banner);
    } else if (banner) banner.remove();
    const busy = !!(active && active.length);
    // в комнате без подключённой модели кнопки запуска нет — остаётся «В комнату»
    const noLlm = t && t.visibility === "shared" && !t.llm_enabled;
    $("btnSend").style.display = (busy || noLlm) ? "none" : ""; $("btnStop").style.display = busy ? "" : "none";
    if ($("btnSteer")) $("btnSteer").style.display = busy && active[0].mode === "single" ? "" : "none";
    $("statusText").innerHTML = busy ? `<span style="color:var(--warn)">⏳ ${esc(active[0].status)}</span>` : "Кластер готов к приёму задач";
    if (forceScroll || (wasBottom && $("autoScroll").checked)) box.scrollTop = box.scrollHeight;
  },
  fileChip(f, removable) {
    const kb = f.size >= 1048576 ? (f.size / 1048576).toFixed(1) + " МБ" : Math.max(1, Math.round((f.size || 0) / 1024)) + " КБ";
    const icon = f.kind === "image" ? "🖼" : /\.(pdf|docx|xlsx|pptx)$/i.test(f.name) ? "📄" : "📎";
    const name = f.id && !removable ? `<a href="/api/files/get?id=${encodeURIComponent(f.id)}" data-file-id="${esc(f.id)}" data-file-name="${esc(f.name)}" onclick="Chat.downloadFile(event, this); return false" title="Скачать">${esc(f.name)}</a>` : esc(f.name);
    return `<span class="attach-chip ${f.id ? "up" : ""}" title="${esc(f.name)} · ${kb}${f.chars ? " · " + f.chars + " симв. текста" : ""}${f.note ? " · " + esc(f.note) : ""}">${icon} <span class="n">${name}</span><span class="muted">${kb}</span>${removable ? `<span class="x" onclick="Chat.removeFile(${jsArg(f._key)})">✕</span>` : ""}</span>`;
  },
  userHtml(m) {
    const skill = (State.settings?.skills || []).find(s => s.id === m.skill);
    const files = m.files && m.files.length ? `<div class="files">${m.files.map(f => this.fileChip(f, false)).join("")}</div>` : "";
    return `${files}<div class="bubble">${esc(m.content)}</div><div class="meta"><span>${m.author ? "👤 " + esc(m.author) + " ·" : ""} ${m.mode === "human" ? "сообщение участника" : (MODE_LABEL[m.mode] || "")}${skill && skill.id !== "default" ? " · " + skill.icon + " " + esc(skill.name) : ""}${m.tools ? " · 🖥 Агент ПК" : ""}${m.sky && m.mode !== "sky" ? " · ☁ Sky" : ""}</span><span>${m.time || fmtTime(m.ts)}</span><span class="actions"><button class="btn ghost sm" title="Повторить" onclick="Chat.reuse(${jsArg(m.id)})">↺</button><button class="btn ghost sm" title="Удалить" onclick="Chat.delMsg(${jsArg(m.id)})">🗑</button></span></div>`;
  },
  assistantHtml(m) {
    const streaming = m.status === "streaming"; const err = m.status === "error";
    const displayContent = m.pipeline_handoff?.metrics.valid ? m.pipeline_handoff.display : m.content;
    const stats = [];
    if (m.latency_ms) stats.push("⏱ " + fmtMs(m.latency_ms)); if (m.first_token_ms) stats.push("TTFT " + fmtMs(m.first_token_ms)); if (m.tok_per_s) stats.push(m.tok_per_s + " tok/s"); if (m.tokens) stats.push(m.tokens + " tok");
    if (m.status === "cancelled") stats.push("остановлено");
    let council = "";
    if (m.lab) council = Lab.discussionHtml(m, streaming);
    else if (m.sky_plan) council = Sky.planHtml(m, streaming);
    else if (m.council) {
      const disc = m.discussion || []; const phase = { drafts: "черновики", synthesis: "итоговый ответ", done: "" }[m.phase] || "";
      council = `<details class="council" data-k="c"><summary>🗣 Обсуждение узлов (${disc.length}${phase && streaming ? " · " + phase + "…" : ""}) — участники: ${(m.participants || []).map(p => `<span title="${esc(p.name)}">${p.avatar}</span>`).join(" ")}</summary><div class="council-body">${disc.map(d => `<div class="disc ${d.kind}" style="--nc:${d.color || "var(--line-2)"}"><div class="disc-h">${d.avatar || ""} <b>${esc(d.node_name)}</b> · ${d.kind === "draft" ? "черновик" : "замечания, раунд " + d.round}${d.latency_ms ? " · " + fmtMs(d.latency_ms) : ""}${d.status === "error" ? ' · <span style="color:var(--err)">ошибка: ' + esc(d.error) + "</span>" : d.status === "streaming" ? " · ⏳" : ""}</div><div class="md">${md(d.content)}</div></div>`).join("") || '<div class="muted small">ещё нет</div>'}</div></details>`;
    }
    const sources = m.sources && m.sources.length ? `<details class="sources" data-k="s"><summary>🌐 Источники (${m.sources.length})</summary><ol>${m.sources.map(s => `<li value="${s.n}"><a href="${esc(s.url)}" target="_blank" rel="noopener">${esc(s.title || s.url)}</a>${s.fetched ? "" : ' <span class="muted small">(только сниппет)</span>'}${s.snippet ? `<div class="muted small">${esc(s.snippet)}</div>` : ""}</li>`).join("")}</ol></details>` : "";
    const body = err ? `<div>❌ ${esc(m.error)}</div>${m.content ? '<div class="md" style="margin-top:8px;color:var(--text)">' + md(this.stripRun(m.content, m)) + "</div>" : ""}` : `<div class="md">${md(this.stripRun(displayContent, m)) || (streaming ? (m.council ? '<span class="muted">' + (m.phase === "synthesis" ? "модератор пишет итог…" : "узлы обсуждают…") + "</span>" : "") : '<span class="muted">пустой ответ</span>')}</div>`;
    const title = m.lab || m.sky_plan ? `<span class="name" style="color:${m.node_color}">${esc(m.node_name)}</span><span class="role">${esc(m.node_role || "")}</span>`
      : m.council ? `<span class="name" style="color:var(--warn)">🤝 Консилиум</span><span class="role">${esc(m.node_role || "")}</span>` : `<span class="name" style="color:${m.node_color || "inherit"}">${esc(m.node_name || "Узел")}</span><span class="role">${esc(m.node_tag || "")} · ${esc(m.model || "")}</span>`;
    return `<div class="resp ${err ? "error" : ""} ${m.council ? "council-msg" : ""}" style="--nc:${m.council ? "var(--warn)" : (m.node_color || "var(--line-2)")}">
      <div class="resp-h"><span>${m.council ? "" : (m.node_avatar || "💻")}</span>${m.step_label ? `<span class="step">${esc(m.step_label)}</span>` : ""}${title}<span class="stats">${stats.map(esc).join("<span class='muted'>|</span>")}</span>
        <span class="actions"><button class="btn ghost sm" title="Копировать ответ" onclick="Chat.copyMsg(${jsArg(m.id)})">📋</button><button class="btn ghost sm" title="Удалить" onclick="Chat.delMsg(${jsArg(m.id)})">🗑</button></span></div>
      <div class="resp-b ${streaming ? "streaming" : ""}">${council}${this.memoryHtml(m, "interrupted")}${body}${this.pipelineResultsHtml(m)}${this.memoryHtml(m, "manifest")}${sources}</div></div>`;
  },
  // BFCTL/1: прерванный при переключении ответ и состав памяти запроса (web/memory_control.js)
  memoryHtml(m, part) { return typeof MemoryControl !== "undefined" ? MemoryControl.messageHtml(m, part) : ""; },
  pipelineResultsHtml(m) {
    const h = m.pipeline_handoff, x = m.pipeline_metrics;
    let result = "";
    if (h) {
      const n = h.metrics;
      result += `<div class="lab-metrics"><span><i>Передача AML</i> ${n.valid ? "✓ кадр принят" : "⚠ кадр отклонён, этап остановлен"}</span><span>${esc(State.nodes[h.sender]?.name || h.sender)} → ${esc(State.nodes[h.recipient]?.name || h.recipient)}</span><span>полезная нагрузка ${n.sent_chars} симв. · ${n.sent_bytes} байт</span></div>`;
      if (n.valid && n.ignored_tail_chars) result += `<p class="muted small">После AML-объекта отброшено ${n.ignored_tail_chars} символов лишнего текста.</p>`;
      if (h.error) result += `<p class="muted small">${esc(h.error)}</p>`;
      if (n.valid) result += `<details data-k="ph"><summary>Компактные данные AML</summary><pre class="tool-out">${esc(h.text)}</pre></details>`;
    }
    if (x) {
      const invalid = x.invalid_frames ?? x.fallbacks ?? 0;
      const usage = x.usage_reported
        ? `<div class="lab-metrics"><span>вход моделей <b>${x.input_tokens}</b> токенов</span><span>выход моделей <b>${x.output_tokens}</b> токенов</span></div>`
        : `<p class="muted small">Узлы не сообщили точные счётчики токенов для всех этапов.</p>`;
      result += `<div class="lab-ab"><b>🔄 AML-конвейер · ${x.frames_valid}/${x.handoffs} кадров принято${invalid ? ` · ${invalid} отклонено` : ""}</b>${usage}<p class="muted small">Это фактический расход, если узлы вернули usage. Процент экономии относительно прозы не заявляется без точной токенизации обоих вариантов.</p></div>`;
    }
    return result;
  },
  // A proposal is not an execution record. Real results live in toolHtml cards.
  stripRun(text, message = {}) {
    const counts = {gui: 0, run: 0, sky: 0};
    const rest = (text || "").replace(/```(run:(?:powershell|pwsh|cmd|bash|sh)(?:@[\w.\-]+)?|gui|sky(?::[a-z]+)?(?:@[\w.\-]+)?)[ \t]*\r?\n[\s\S]*?(?:```|$)/gi, (_, kind) => {
      counts[kind.toLowerCase().startsWith("run:") ? "run" : kind.toLowerCase().startsWith("sky") ? "sky" : "gui"]++;
      return "";
    }).trim();
    const total = counts.gui + counts.run + counts.sky;
    if (!total) return rest;
    const names = [counts.gui ? `GUI: ${counts.gui}` : "", counts.run ? `команды ПК: ${counts.run}` : "", counts.sky ? `Sky: ${counts.sky}` : ""].filter(Boolean).join(", ");
    const state = message.status === "streaming" ? "Модель ещё пишет ответ; эти предложения пока не выполняются."
      : message.status === "cancelled" ? "Генерация отменена; предложения из этого ответа не отправлялись на выполнение."
      : "Это предложения модели. Выполнение и ошибки проверяйте по отдельным карточкам действий, если они появились.";
    return `${rest}${rest ? "\n\n" : ""}> Предложения действий (${names}). ${state}`;
  },
  toolHtml(m) {
    const pending = m.status === "pending", running = m.status === "running", done = m.status === "done";
    const st = pending ? (State.isAdmin ? "ждёт вашего подтверждения" : "ждёт подтверждения администратора") : running ? "выполняется…" : m.denied ? "отклонена" : m.gui_action ? (m.ok ? "выполнено" : "ошибка") : m.timed_out ? "превышено время" : `код выхода ${m.exit_code ?? "?"}${m.duration_ms ? " · " + fmtMs(m.duration_ms) : ""}`;
    const out = done ? `<details data-k="o" ${(m.output || "").length < 1500 || !m.ok ? "open" : ""}><summary>Вывод (${(m.output || "").length} симв.)</summary><pre class="tool-out">${esc(m.output || "(пусто)")}</pre></details>` : "";
    const actions = pending && State.isSuperAdmin ? `<div class="tool-actions"><button class="btn sm primary" onclick="Chat.approveTool(${jsArg(m.id)}, true)">✅ Выполнить</button><button class="btn sm danger" onclick="Chat.approveTool(${jsArg(m.id)}, false)">⛔ Отклонить</button><span class="muted small">Команда выполнится на узле от имени агента. Проверьте её перед подтверждением.</span></div>` : "";
    const command = m.gui_action ? `<div class="tool-cmd">${esc(m.gui_summary || m.gui_action)}${m.gui_approve ? `<span class="muted small"> · ${m.gui_action === "screenshot" ? "автоматически" : m.gui_approve === "auto" ? "без одобрений" : "с одобрением"}</span>` : ""}</div>` : `<pre class="tool-cmd">${esc(m.command || "")}</pre>`;
    return `<div class="tool-card ${m.status} ${m.ok ? "ok" : done ? "fail" : ""}"><div class="tool-h"><span>${m.gui_action ? "🧪" : "🖥"}</span><b>${esc(m.node_name || m.node_key || "узел")}</b><span class="muted">${esc(m.gui_action ? "Dev Mode · " + m.gui_action : m.shell || "")}</span><span class="st">${pending || running ? "⏳ " : ""}${esc(st)}</span></div>${command}${out}${actions}</div>`;
  },
  async approveTool(id, ok) {
    // отпечаток команды из сообщения (M11): подтверждение относится именно к этой команде на этом узле
    const m = ((State.thread && State.thread.messages) || []).find(x => x.id === id);
    try { await api("/api/tools/approve", { call_id: id, approve: ok, ...(m && m.approval_sha ? { sha256: m.approval_sha } : {}) }); UI.toast(ok ? "Команда подтверждена" : "Команда отклонена", ok ? "ok" : "warn", 1500); this.loadThread(); }
    catch (e) { UI.toast(esc(e.message), "err"); }
  },
  onTools(on) { localStorage.setItem("bf.tools", on ? "1" : ""); if (on) UI.toast("Агент ПК: модель сможет предлагать команды для узлов с разрешённым выполнением; каждая ждёт вашего подтверждения", "warn", 5000); },
  onDevMode(on) { localStorage.setItem("bf.devmode", on ? "1" : ""); this.fillGuiTargets(); this.refreshModeUi(); if (on) UI.toast("Dev Mode включён. Выберите управляемый ПК; в режиме AML действия выполняет модератор", "warn", 5000); },

  // ---- приложенные файлы
  attachments: [],
  async downloadFile(event, link) {
    event.preventDefault();
    try {
      const response = await fetch(`/api/files/get?id=${encodeURIComponent(link.dataset.fileId)}`, {
        credentials: "same-origin", headers: { ...Client.headers(), ...(typeof Auth !== "undefined" ? Auth.headers() : {}) }, cache: "no-store"
      });
      if (!response.ok) {
        const body = await response.json().catch(() => ({}));
        if (response.status === 401 && typeof Auth !== "undefined") Auth.required();
        throw new Error(body.error || `HTTP ${response.status}`);
      }
      const url = URL.createObjectURL(await response.blob());
      const a = document.createElement("a");
      a.href = url; a.download = link.dataset.fileName || "file";
      document.body.appendChild(a); a.click(); a.remove();
      setTimeout(() => URL.revokeObjectURL(url), 30000);
    } catch (e) { UI.toast(esc(e.message), "err"); }
  },
  pickFiles() { $("fileInput").click(); },
  addFiles(list) {
    const maxMb = State.settings?.files?.max_mb || 25;
    [...(list || [])].forEach(f => {
      if (f.size > maxMb * 1048576) { UI.toast(`${esc(f.name)}: больше ${maxMb} МБ`, "err"); return; }
      if (this.attachments.length >= 12) { UI.toast("Не больше 12 файлов за раз", "warn"); return; }
      const name = f.name || ("вставка-" + Date.now() + (f.type === "image/png" ? ".png" : ".txt"));
      this.attachments.push({ _key: Math.random().toString(36).slice(2), file: f, name, size: f.size, kind: /^image\//.test(f.type) ? "image" : "text" });
    });
    this.renderAttach();
  },
  removeFile(key) { this.attachments = this.attachments.filter(a => a._key !== key); this.renderAttach(); },
  renderAttach() {
    const box = $("attachChips"); if (!box) return;
    box.style.display = this.attachments.length ? "" : "none";
    box.innerHTML = this.attachments.map(a => this.fileChip(a, true)).join("");
  },
  async uploadAttachments(threadId) {
    const ids = [];
    for (const a of this.attachments) {
      if (a.id) { ids.push(a.id); continue; }
      $("composerHint").textContent = `Загрузка ${a.name}…`;
      const data = await new Promise((res, rej) => { const r = new FileReader(); r.onload = () => res(r.result); r.onerror = rej; r.readAsDataURL(a.file); });
      const r = await api("/api/files/upload", { name: a.name, data, thread_id: threadId });
      a.id = r.file.id; a.chars = r.file.chars; a.note = r.file.note; a.kind = r.file.kind;
      if (r.file.kind !== "image" && !r.file.chars) UI.toast(`${esc(a.name)}: ${esc(r.file.note || "текст не извлечён — модель увидит только имя файла")}`, "warn", 5000);
      ids.push(a.id);
    }
    $("composerHint").textContent = "Готово к работе";
    return ids;
  },
  initAttach() {
    const comp = document.querySelector(".composer"); const ta = $("taskInput"); if (!comp || !ta) return;
    ["dragenter", "dragover"].forEach(ev => comp.addEventListener(ev, e => { if ([...e.dataTransfer.types].includes("Files")) { e.preventDefault(); comp.classList.add("dragover"); } }));
    ["dragleave", "drop"].forEach(ev => comp.addEventListener(ev, e => { comp.classList.remove("dragover"); }));
    comp.addEventListener("drop", e => { if (e.dataTransfer.files.length) { e.preventDefault(); this.addFiles(e.dataTransfer.files); } });
    ta.addEventListener("paste", e => {
      const items = [...(e.clipboardData?.items || [])].filter(i => i.kind === "file");
      if (items.length) { e.preventDefault(); this.addFiles(items.map(i => i.getAsFile()).filter(Boolean)); }
    });
    if ($("toolsOn")) $("toolsOn").checked = localStorage.getItem("bf.tools") === "1";
    if ($("devModeOn")) $("devModeOn").checked = localStorage.getItem("bf.devmode") === "1";
  },
  reuse(id) { const m = State.thread?.messages.find(x => x.id === id); if (m) { $("taskInput").value = m.content; $("taskInput").dispatchEvent(new Event("input")); $("taskInput").focus(); } },
  copyMsg(id) { const m = State.thread?.messages.find(x => x.id === id); if (m) { navigator.clipboard?.writeText(m.content || ""); UI.toast("Ответ скопирован", "ok", 1500); } },
  async delMsg(id) { await api("/api/messages/delete", { thread_id: State.currentThreadId, message_id: id }); this.loadThread(); },
};

// ---------------------------------------------------------------------------
// Nodes strip + model switching
// ---------------------------------------------------------------------------
// адрес inference-сервера узла без схемы и хвоста /v1/chat/completions
function nodeAddr(n) { return (n.endpoint || "").replace(/^https?:\/\//, "").replace(/\/v1\/chat\/completions$/, ""); }

// «offline» у узла — не отвечает сервер модели; сам компьютер при этом может быть на связи (pc_online)
function nodeOff(n) { return n.pc_online ? "модель не запущена" : "offline"; }

const Nodes = {
  chipSig: {},
  renderStrip() {
    const strip = $("nodesStrip"); const admin = State.isAdmin;
    const keys = new Set(Object.keys(State.nodes));
    strip.querySelectorAll("[data-node]").forEach(el => { if (!keys.has(el.dataset.node)) el.remove(); });
    State.nodeList().forEach(n => {
      const models = State.models[n.key]?.models || [];
      const sig = `${n.enabled}|${n.status}|${n.pc_online}|${n.latency_ms}|${n.model}|${models.map(m => m.id + m.loaded).join(",")}|${n.name}|${n.color}|${admin}`;
      let chip = strip.querySelector(`[data-node="${n.key}"]`);
      if (chip && this.chipSig[n.key] === sig) return;
      if (!chip) { chip = document.createElement("div"); chip.dataset.node = n.key; strip.appendChild(chip); }
      this.chipSig[n.key] = sig;
      chip.oncontextmenu = admin ? (e) => { e.preventDefault(); Nodes.menu(n.key); } : null;
      chip.className = "node-chip" + (n.enabled ? "" : " off"); chip.style.setProperty("--nc", n.color);
      const opts = models.filter(m => m.type !== "embeddings").map(m => `<option value="${esc(m.id)}" ${m.id === n.model ? "selected" : ""}>${m.loaded === true ? "● " : m.loaded === false ? "○ " : ""}${esc(m.id)}</option>`);
      if (!models.find(m => m.id === n.model)) opts.unshift(`<option value="${esc(n.model)}" selected>${esc(n.model)}</option>`);
      chip.innerHTML = `<div class="nc-top"><span>${n.avatar}</span><span class="nc-name" title="${esc(n.role)} · ${esc(n.hardware)}">${esc(n.name)}</span>
          <span class="dot ${n.status === "online" ? "online" : n.status === "offline" ? "offline" : "unknown"}" title="${esc(n.status === "offline" && n.pc_online ? "Компьютер на связи, сервер модели не отвечает" : n.last_error || n.status)}"></span><span class="nc-lat">${n.status === "online" ? n.latency_ms + " мс" : n.status === "offline" ? nodeOff(n) : "…"}</span>
          ${admin ? `<label class="switch" title="Включить / отключить узел"><input type="checkbox" ${n.enabled ? "checked" : ""} onchange="Nodes.toggle(${jsArg(n.key)},this.checked)"><span class="slider"></span></label><button class="btn sm icon nc-more" title="Действия с узлом: настроить, отключить, удалить" onclick="Nodes.menu(${jsArg(n.key)})">⋯</button>` : ""}</div>
        <div class="nc-row">${admin ? `<select title="Активная модель узла (● загружена, ○ доступна)" onchange="Nodes.setModel(${jsArg(n.key)},this.value)" ${n.enabled ? "" : "disabled"}>${opts.join("")}</select>
          <button class="btn sm icon" title="Обновить список моделей" onclick="Nodes.loadModels(${jsArg(n.key)},true)">↻</button>` : `<span class="nc-model" title="${esc(n.model)}">${esc(n.model)}</span>`}
          <button class="btn sm icon" title="Пинг" onclick="Nodes.ping(${jsArg(n.key)})">📡</button></div>`;
    });
  },
  async loadModels(key, force) {
    try { const r = await api(`/api/node/models?node_key=${key}${force ? "&force=1" : ""}`); State.models[key] = r; this.renderStrip(); if ($("targetNode").value === key) Chat.fillTargetModels(); if (r.error && force) UI.toast(`${esc(State.nodes[key]?.name)}: ${esc(r.error)}`, "err"); }
    catch (e) { State.models[key] = { models: [], error: e.message }; }
  },
  async loadAllModels(force) { await Promise.all(Object.keys(State.nodes).map(k => this.loadModels(k, force))); },
  async setModel(key, model) {
    const n = State.nodes[key]; if (!n || n.model === model) return;
    const info = (State.models[key]?.models || []).find(m => m.id === model);
    const needWarm = info && info.loaded === false;
    UI.toast(`${esc(n.name)}: модель → <b>${esc(model)}</b>${needWarm ? " (загружаю…)" : ""}`, "");
    try {
      const r = await api("/api/node/set_model", { node_key: key, model, warmup: !!needWarm });
      n.model = model;
      if (r.warmup) { if (r.warmup.ok) UI.toast(`${esc(n.name)}: модель загружена за ${fmtMs(r.warmup.latency_ms)}`, "ok"); else UI.toast(`${esc(n.name)}: не удалось загрузить: ${esc(r.warmup.error)}`, "err", 6000); }
      this.loadModels(key, true);
    } catch (e) { UI.toast("Ошибка смены модели: " + esc(e.message), "err"); }
  },
  async toggle(key, enabled) { try { await api("/api/node/toggle", { node_key: key, enabled }); State.nodes[key].enabled = enabled; this.renderStrip(); Chat.fillTargets(); } catch (e) { UI.toast(esc(e.message), "err"); } },
  // меню узла: кнопка ⋯ на карточке или правый клик — все действия с узлом в одном месте
  menu(key) {
    const n = State.nodes[key]; if (!n || !State.isAdmin) return;
    const st = n.status === "online" ? `<span class="dot online"></span> online · ${n.latency_ms} мс` : `<span class="dot offline"></span> ${esc(n.status === "offline" ? nodeOff(n) : n.status || "offline")}`;
    const b = (icon, label, js, cls = "") => `<button class="btn ${cls}" style="justify-content:flex-start" onclick="UI.closeModal();${js}">${icon} ${label}</button>`;
    UI.info(`${n.avatar} ${n.name}`, `<div class="muted small" style="margin-bottom:10px">${st} · <span class="mono">${esc(n.key)}</span> · <span class="mono">${esc(nodeAddr(n))}</span></div>
      <div style="display:grid;gap:6px">
        ${b("⚙️", "Настроить узел", `Nodes.openSettings('${key}')`)}
        ${b("📡", "Пинг", `Nodes.ping('${key}')`)}
        ${b(n.enabled ? "⏸" : "▶️", n.enabled ? "Отключить (не удаляя)" : "Включить", `Nodes.toggle('${key}',${!n.enabled})`)}
        ${b("🗑", "Удалить узел из кластера…", `Nodes.remove('${key}')`, "danger")}
      </div>`);
  },
  openSettings(key) {
    UI.showTab("settings"); Settings.show("nodes");
    setTimeout(() => { const f = document.querySelector(`.node-form[data-node="${key}"]`); if (f) { f.scrollIntoView({ behavior: "smooth", block: "start" }); f.classList.add("flash"); setTimeout(() => f.classList.remove("flash"), 1600); } }, 80);
  },
  remove(key) {
    const n = State.nodes[key]; if (!n) return;
    if (State.nodeList().length <= 1) { UI.toast("Нельзя удалить последний узел кластера", "err"); return; }
    const steps = (State.settings?.pipeline || []).filter(s => s.node === key).length;
    const chats = State.threads.filter(t => t.node === key).length;
    const lose = [`настройки узла, его модель и промпт-роль`];
    if (steps) lose.push(`шаги конвейера с этим узлом: <b>${steps}</b>`);
    UI.confirm("Удалить узел", `<div style="margin-bottom:8px">${n.avatar} <b>${esc(n.name)}</b> · <span class="mono small">${esc(nodeAddr(n))}</span> · ${n.status === "online" ? "online" : nodeOff(n)}</div>
      Будут удалены: <ul style="margin:6px 0 8px 18px">${lose.map(x => `<li>${x}</li>`).join("")}</ul>
      Чаты и их история <b>не удаляются</b>${chats ? ` (веток, привязанных к узлу: ${chats} — им нужно будет выбрать другой узел)` : ""}.
      <div class="muted small" style="margin-top:8px">Если узел нужен позже — его можно отключить вместо удаления. На самой машине узла ничего не меняется: агент и LM Studio продолжат работать, пока их не остановить там.</div>`,
      async () => {
        await api("/api/node/delete", { node_key: key });
        delete State.nodes[key]; delete State.models[key]; delete this.chipSig[key];
        UI.toast(`Узел «${esc(n.name)}» удалён`, "ok");
        this.renderStrip(); this.renderClusterPill(); Chat.fillTargets();
        await Poll.tick();
        if (UI.tab === "settings") Settings.renderNodes();
        if (UI.tab === "telemetry") Telemetry.render();
      }, "Удалить узел");
  },
  async ping(key) { const r = await api("/api/node/ping", { node_key: key }); const res = r.result || {}; UI.toast(`${esc(State.nodes[key].name)}: ${res.status === "online" ? "online, " + res.latency_ms + " мс" : "offline — " + esc(res.error || "")}`, res.status === "online" ? "ok" : "err"); Poll.tick(); },
  renderClusterPill() {
    const ns = State.nodeList(); const on = ns.filter(n => n.status === "online").length;
    $("clusterDots").innerHTML = ns.map(n => `<span class="dot ${n.status === "online" ? "online" : n.status === "offline" ? "offline" : "unknown"}" style="${n.enabled ? "" : "opacity:.3"}" title="${esc(n.name)}: ${n.status === "offline" ? nodeOff(n) : n.status}"></span>`).join("");
    $("clusterText").textContent = `${on}/${ns.length} online`;
  },
};

// ---------------------------------------------------------------------------
// Polling loop
// ---------------------------------------------------------------------------
const Poll = {
  timer: null, n: 0, firstLoad: true,
  async tick() {
    clearTimeout(this.timer);
    try {
      // ?danger_after — курсор тостов об опасном исполнении (Halt в security.js): тот же опрос, без отдельного канала
      const s = await api("/api/state" + (typeof Halt !== "undefined" ? Halt.query() : ""));
      const nodesChanged = JSON.stringify(Object.keys(s.nodes)) !== JSON.stringify(Object.keys(State.nodes));
      const adminChanged = !!State.you?.is_admin !== !!s.you?.is_admin || this.firstLoad;
      State.nodes = s.nodes; State.settings = s.settings; Threads.absorb(s); State.active = s.active; State.tunnel = s.tunnel_host; State.port = s.port; State.you = s.you || {};
      Chat.refreshGuiApproval();
      const hadLegion = State.legionEnabled;
      State.legionEnabled = s.legion_enabled === true && State.isAdmin;
      if (!State.legionEnabled && (UI.tab === "legion" || location.hash === "#legion")) UI.showTab("chat");
      else if (!hadLegion && State.legionEnabled && location.hash === "#legion") UI.showTab("legion", true);
      State.sky = s.sky; Sky.applyComposer();
      // «Синапс»: вкладка «Лаборатория» (NeuroLaB) — администраторам, когда её включил супер-админ (/api/security/synapse)
      if (typeof NeuroLab !== "undefined") NeuroLab.sync();
      $("tunnelText").textContent = `${s.tunnel_host}:${s.port}`;
      if (adminChanged) { UI.applyAdmin(); Chat.refreshModeUi(); }
      else UI.applyAccountFeatures();
      if (typeof Halt !== "undefined") Halt.sync(s);       // kill-switch: кнопка в шапке, красная плашка, тосты danger_exec
      if (typeof Stepup !== "undefined") Stepup.sync(s);   // «🔐 Подтвердить пароль»: кнопка в шапке и остаток (you.stepup_left_s)
      if (typeof Auth !== "undefined" && s.you && s.you.csrf) Auth.setCsrf(s.you.csrf);   // CSRF своей сессии (Э1): старые вкладки получают его опросом
      if (s.threads_save_error && s.threads_save_error !== this.saveError) UI.toast("Чаты не сохраняются на диск: " + esc(s.threads_save_error), "err", 10000);
      this.saveError = s.threads_save_error;
      if (typeof LoginBanner !== "undefined") LoginBanner.sync(s);   // «Через N дней вход станет обязательным» (§6.1)
      Nodes.renderClusterPill(); Nodes.renderStrip(); Threads.render();
      if(UI.tab==="tasks"&&typeof WorkNavigation!=="undefined"&&(!$("workNativeTasks").dataset.ready||nodesChanged||adminChanged))WorkNavigation.openTasks();
      if (this.firstLoad || nodesChanged) { Chat.fillTargets(); Nodes.loadAllModels(); }
      else if (this.n % 40 === 0) Nodes.loadAllModels();
      if (this.firstLoad) {
        this.firstLoad = false;
        const saved = localStorage.getItem("bf.thread");
        const mine = s.threads.filter(t => Lab.kindOk(t));
        State.currentThreadId = mine.find(t => t.id === saved)?.id || mine.find(t => t.is_owner)?.id || mine[0]?.id || null;
        if (State.currentThreadId) { Threads.render(); if(typeof ChatDrafts!=="undefined")ChatDrafts.restore(); Chat.loadThread(true, true); } else if (!Lab.on) Threads.create(); else Lab.showEmpty();
      } else if ((UI.tab === "chat" || UI.tab === "lab") && State.currentThreadId) {
        const cur = State.threads.find(t => t.id === State.currentThreadId && Lab.kindOk(t));
        const first = State.threads.find(t => Lab.kindOk(t));
        const parked = !cur && Threads.total > State.threads.length && State.thread?.id === State.currentThreadId && Lab.kindOk(State.thread);   // открытый чат ушёл за страницу свежих, он не удалён
        if (parked) Chat.loadThread();
        else if (!cur) { if (first) Threads.select(first.id); else if (!Lab.on) Threads.create(); else Lab.showEmpty(); }
        else if (cur.busy || Chat.busy || this.n % 3 === 0) Chat.loadThread();
      }
      if (UI.tab === "telemetry" && this.n % 2 === 0) Telemetry.refresh();
      if (UI.tab === "users" && this.n % 2 === 0) Users.refresh();
      if (UI.tab === "models" && this.n % 3 === 0 && typeof Models !== "undefined") Models.pollDownloads();
    } catch (e) {
      $("statusText").innerHTML = '<span style="color:var(--err)">⚠ нет связи с хабом</span>';
    }
    this.n++;
    this.timer = setTimeout(() => this.tick(), State.ui.poll || 1500);
  },
};

// Объявление хаба: файл web/notice.json {id, level, title, text, until}. Видят все открытые страницы, в том числе на узлах.
const Notice = {
  async check() {
    let n = null;
    try { const r = await fetch("/notice.json?t=" + Date.now(), { cache: "no-store" }); if (r.ok) n = await r.json(); } catch (e) {}
    const old = document.getElementById("hubNotice");
    const gone = !n || !n.id || !n.text || (n.until && Date.parse(n.until) < Date.now()) || localStorage.getItem("bf.notice.seen") === String(n.id);
    if (gone) { if (old) old.remove(); return; }
    if (old && old.dataset.id === String(n.id)) return;
    if (old) old.remove();
    const warn = n.level !== "info";
    const bar = document.createElement("div");
    bar.id = "hubNotice"; bar.dataset.id = String(n.id); bar.setAttribute("role", "alert");
    bar.style.cssText = "position:fixed;top:0;left:0;right:0;z-index:100000;display:flex;gap:12px;align-items:center;padding:10px 14px;"
      + "font:600 14px/1.35 system-ui,sans-serif;color:#111;box-shadow:0 2px 14px rgba(0,0,0,.45);background:" + (warn ? "#fbbf24" : "#7dd3fc");
    const txt = document.createElement("div"); txt.style.flex = "1";
    const head = document.createElement("b"); head.textContent = (warn ? "⚠ " : "ℹ ") + (n.title || "Объявление хаба") + ". ";
    const body = document.createElement("span"); body.style.fontWeight = "400"; body.textContent = n.text;
    txt.append(head, body);
    const ok = document.createElement("button"); ok.type = "button"; ok.textContent = "Понятно";
    ok.style.cssText = "border:0;border-radius:8px;padding:6px 12px;font:600 13px system-ui,sans-serif;background:#111;color:#fff;cursor:pointer";
    ok.onclick = () => { localStorage.setItem("bf.notice.seen", String(n.id)); bar.remove(); };
    bar.append(txt, ok);
    document.body.appendChild(bar);
  },
  init() { this.check().finally(() => setTimeout(() => this.init(), 60000)); },
};

const Boot = {
  async start() {
    Client.init(); Auth.load();
    UI.init(); Chat.init(); Users.init(); Chat.initAttach(); Notice.init();
    const st = await Auth.refreshStatus();
    if (st && (st.needs_setup || (st.enabled && !st.authenticated))) { Auth.show(); if (st.needs_setup && !st.can_setup) return; }
    Client.deviceInfo().then(d => api("/api/client/hello", { device: d }).catch(() => {}));
    Poll.tick();
    window.addEventListener("resize", () => { if (UI.tab === "telemetry") Telemetry.render(); });
  },
};
