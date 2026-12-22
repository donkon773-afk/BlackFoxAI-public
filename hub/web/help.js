/* BlackFox AI Workstation — вкладка «Справка» v2: движок.
   Главы лежат в help_ch*.js и регистрируются через Help.add(); схемы строит HelpFig (help_fig.js).
   Здесь: оглавление, поиск, переходы между главами, пошаговые схемы, вкладки внутри схем, виджеты. */
"use strict";

const Help = {
  chapters: [],
  rendered: false,
  cur: null,                 // id открытой главы; null — главная
  idx: null,                 // поисковый индекс (строится при первом запросе)
  playTimer: null,

  /** Регистрирует главу. sections[i].html — строка или функция (вычисляется при показе). */
  add(ch) {
    this.chapters.push(ch);
    this.chapters.sort((a, b) => a.no - b.no);
    this.idx = null;
  },
  plural(n, one, few, many) { const m = n % 100, d = n % 10; return m >= 11 && m <= 14 ? many : d === 1 ? one : d >= 2 && d <= 4 ? few : many; },
  chapter(id) { return this.chapters.find(c => c.id === id); },
  secHtml(s) { return typeof s.html === "function" ? s.html() : s.html; },

  /* ---------- вставки для текстов глав ---------- */
  h: {
    call(kind, icon, title, html) { return `<div class="hl-call ${kind}"><span class="ci">${icon}</span><div class="cb">${title ? `<b class="ct">${title}</b>` : ""}${html}</div></div>`; },
    tip(html, title) { return Help.h.call("tip", "💡", title || "", html); },
    note(html, title) { return Help.h.call("note", "ℹ️", title || "", html); },
    warn(html, title) { return Help.h.call("warn", "⚠️", title || "", html); },
    danger(html, title) { return Help.h.call("danger", "⛔", title || "", html); },
    steps(items) { return `<ol class="hl-steps">${items.map(i => `<li>${i}</li>`).join("")}</ol>`; },
    /** Карточки: [{icon, t, d, go}] — go вида «chat» или «chat/modes». */
    cards(items) {
      return `<div class="hl-cards">${items.map(c => c.go
        ? `<a class="hl-card" data-go="${c.go}"><span class="t"><span class="ic">${c.icon || ""}</span>${c.t}</span><span class="d">${c.d}</span></a>`
        : `<div class="hl-card"><span class="t"><span class="ic">${c.icon || ""}</span>${c.t}</span><span class="d">${c.d}</span></div>`).join("")}</div>`;
    },
    go(target, text) { return `<a class="hl-go" data-go="${target}">${text}</a>`; },
    kbd(k) { return `<span class="kbd">${k}</span>`; },
    /** Таблица: head — массив заголовков, rows — массив массивов ячеек (HTML). */
    table(head, rows, id) {
      return `<table class="tbl"${id ? ` id="${id}"` : ""}><thead><tr>${head.map(x => `<th>${x}</th>`).join("")}</tr></thead><tbody>${rows.map(r => `<tr>${r.map(c => `<td>${c}</td>`).join("")}</tr>`).join("")}</tbody></table>`;
    },
    code(text) { return `<pre class="hl-code">${esc(text)}</pre>`; },
    find(tableId, placeholder) { return `<input type="search" class="hl-find" data-hfilter="${tableId}" placeholder="${placeholder || "Фильтр по таблице…"}">`; },
  },

  ROLE: { u: ["u", "👤 все"], a: ["a", "🛠 администратор"], s: ["s", "👑 супер-админ"] },
  roleChip(r) { const x = this.ROLE[r]; return x ? `<span class="hl-chip ${x[0]}">${x[1]}</span>` : ""; },

  /** Тропы для разных людей на главной. */
  PATHS: [
    { icon: "👤", t: "Я только начинаю", d: "Вы — пользователь кластера: пишете в чат и хотите получать хорошие ответы.",
      go: ["start", "arch", "ui", "chat", "mobile"] },
    { icon: "🛠", t: "Я администратор", d: "Подключаете узлы и модели, настраиваете роли, следите за кластером.",
      go: ["nodes", "models", "legion-guide", "hands", "terminal", "admin", "fix"] },
    { icon: "👑", t: "Я отвечаю за безопасность", d: "Супер-админ: пароли, сессии, опасные действия, аудит и аварийная остановка.",
      go: ["security", "admin", "hands", "terminal", "fix"] },
  ],

  /* ---------- построение ---------- */
  render() {
    if (!this.rendered) {
      this.rendered = true;
      this.buildNav();
      this.bind();
      let start = null;
      try { start = localStorage.getItem("bf.help.ch"); } catch (e) { /* без хранилища — главная */ }
      this.show(start && this.chapter(start) ? start : null, null, true);
    }
  },

  text(html) {
    const d = document.createElement("div");
    d.innerHTML = html;
    d.querySelectorAll("svg,script,style").forEach(n => n.remove());
    return d.textContent.replace(/\s+/g, " ").trim();
  },

  minutes(ch) {
    const words = ch.sections.reduce((n, s) => n + this.text(this.secHtml(s)).split(" ").length, 0);
    return Math.max(2, Math.round(words / 170));
  },

  buildNav() {
    const nav = $("helpNav");
    nav.innerHTML = `
      <div class="hn-search"><svg viewBox="0 0 24 24"><circle cx="11" cy="11" r="6.5"/><path d="M20 20l-4.2-4.2"/></svg><input type="search" id="helpSearch" placeholder="Поиск по справке…" autocomplete="off" aria-label="Поиск по справке"></div>
      <a class="hn-home" data-go="home"><span class="ico">🏠</span>Содержание</a>
      <div class="hn-list" id="hnList">${this.chapters.map(c => `<a class="hn-ch" data-ch="${c.id}" data-go="${c.id}"><span class="no">${c.no}</span><span class="ico">${c.icon}</span><span>${esc(c.short || c.title)}</span></a>`).join("")}</div>
      <div class="hn-foot">Справка обновлена <b>27.11.2026</b>. Схемы поддерживают пошаговый показ, вкладки и подсказки.</div>`;
  },

  bind() {
    const root = $("view-help");
    root.addEventListener("click", (e) => {
      const t = e.target;
      const go = t.closest("[data-go]");
      if (go) { e.preventDefault(); this.go(go.dataset.go); return; }
      const play = t.closest(".hf-play");
      if (play) { this.play(play.closest("figure")); return; }
      const step = t.closest(".hf-steps li[data-s]");
      if (step) { this.stepTo(step.closest("figure"), +step.dataset.s, true); return; }
      const reg = t.closest("figure.hf [data-m]");
      if (reg) { this.mark(reg.closest("figure"), reg.dataset.m); return; }
      const tab = t.closest(".hf-tabs button");
      if (tab) { this.tab(tab); return; }
      const pick = t.closest(".hl-widget .picks button");
      if (pick) { this.pick(pick); return; }
      const sub = t.closest("[data-sec]");
      if (sub) { e.preventDefault(); this.scrollTo(sub.dataset.sec); }
    });
    root.addEventListener("input", (e) => {
      const t = e.target;
      if (t.id === "helpSearch") { clearTimeout(this._st); this._st = setTimeout(() => this.search(t.value), 140); }
      else if (t.dataset && t.dataset.hfilter) this.filterTable(t);
      else if (t.closest && t.closest(".hl-widget")) this.widgetUpdate(t.closest(".hl-widget"));
    });
    root.addEventListener("keydown", (e) => {
      if (e.key === "Escape" && e.target.id === "helpSearch") { e.target.value = ""; this.search(""); }
    });
    $("helpBody").addEventListener("scroll", () => {
      if (this._raf) return;
      this._raf = requestAnimationFrame(() => { this._raf = 0; this.spy(); });
    }, { passive: true });
  },

  /** Переход: «home», «глава» или «глава/раздел». Если вкладка не открыта — открывает её. */
  go(target) {
    if (typeof UI !== "undefined" && UI.tab !== "help") UI.showTab("help");
    this.render();
    if (!target || target === "home") return this.show(null);
    const [ch, sec] = target.split("/");
    if (!this.chapter(ch)) return this.show(null);
    this.show(ch, sec || null);
  },
  open(ch, sec) { this.go(sec ? `${ch}/${sec}` : ch); },

  show(chId, secId, quiet) {
    this.stopPlay();
    const body = $("helpBody");
    this.cur = chId;
    try { localStorage.setItem("bf.help.ch", chId || ""); } catch (e) { /* не страшно */ }
    const s = $("helpSearch"); if (s && s.value) s.value = "";
    body.innerHTML = chId ? this.chapterHtml(this.chapter(chId)) : this.homeHtml();
    this.after(body);
    this.navState();
    if (secId) this.scrollTo(`${chId}/${secId}`, true); else body.scrollTop = 0;
    if (!quiet) this.spy();
  },

  navState() {
    document.querySelectorAll("#helpNav .hn-ch").forEach(a => a.classList.toggle("active", a.dataset.ch === this.cur));
    const home = document.querySelector("#helpNav .hn-home"); if (home) home.classList.toggle("active", !this.cur);
    document.querySelectorAll("#helpNav .hn-sub").forEach(n => n.remove());
    if (!this.cur) return;
    const ch = this.chapter(this.cur), a = document.querySelector(`#helpNav .hn-ch[data-ch="${this.cur}"]`);
    if (!ch || !a) return;
    const sub = document.createElement("div");
    sub.className = "hn-sub";
    sub.innerHTML = ch.sections.map(s => `<a data-sec="${ch.id}/${s.id}" data-sid="${s.id}">${esc(s.title)}</a>`).join("");
    a.after(sub);
    const act = a; if (act.scrollIntoView && window.innerWidth > 900) act.scrollIntoView({ block: "nearest" });
  },

  scrollTo(key, instant) {
    const el = document.getElementById("hs-" + key.replace("/", "-"));
    if (el) el.scrollIntoView({ block: "start", behavior: instant ? "instant" : "smooth" });
  },

  spy() {
    if (!this.cur) return;
    const body = $("helpBody"), top = body.getBoundingClientRect().top + 90;
    let on = null;
    body.querySelectorAll(".hl-sec[data-sid]").forEach(s => { if (s.getBoundingClientRect().top <= top) on = s.dataset.sid; });
    document.querySelectorAll("#helpNav .hn-sub a").forEach(a => a.classList.toggle("on", a.dataset.sid === on));
  },

  /* ---------- страницы ---------- */
  homeHtml() {
    const roleOf = (c) => ["u", "a", "s"].includes(c.roles) ? this.roleChip(c.roles) : "";
    const fig = typeof HelpFig !== "undefined" ? HelpFig.overview() : "";
    return `<div class="hl-page">
      <div class="hl-hero hl-home-hero">
        <div class="no">Справка BlackFox AI</div>
        <h1>Как работает кластер и как им управлять</h1>
        <p class="lead">Хаб соединяет ваши компьютеры в одну сеть узлов с локальными моделями. Справка разбита на главы: от первого сообщения в чате до безопасности и MCP-шлюза. Начните с карты ниже или с тропы для вашей роли.</p>
        <div class="meta"><span class="hl-chip">${this.chapters.length} ${this.plural(this.chapters.length, "глава", "главы", "глав")}</span><span class="hl-chip">схемы с пошаговым показом</span><span class="hl-chip">поиск по тексту</span></div>
      </div>
      ${fig}
      <h2 class="hl-h2">С чего начать</h2>
      <div class="hl-paths">${this.PATHS.map(p => `<div class="hl-path"><h3><span>${p.icon}</span>${p.t}</h3><p>${p.d}</p><ol>${p.go.filter(id => this.chapter(id)).map(id => `<li><a data-go="${id}">${esc(this.chapter(id).title)}</a></li>`).join("")}</ol></div>`).join("")}</div>
      <h2 class="hl-h2">Все главы</h2>
      <div class="hl-toc">${this.chapters.map(c => `<a class="hl-card" data-go="${c.id}"><span class="no">ГЛАВА ${c.no}</span><span class="t"><span class="ic">${c.icon}</span>${esc(c.title)}</span><span class="d">${c.blurb || c.lead}</span><span>${roleOf(c)} <span class="hl-chip">≈ ${this.minutes(c)} мин</span></span></a>`).join("")}</div>
    </div>`;
  },

  chapterHtml(ch) {
    const i = this.chapters.indexOf(ch), prev = this.chapters[i - 1], next = this.chapters[i + 1];
    const pg = (c, cls, dir) => c ? `<a class="${cls}" data-go="${c.id}"><small>${dir}</small><b>${c.icon} ${esc(c.title)}</b></a>` : "";
    const who = { u: "для всех", a: "для администратора", s: "для супер-админа" }[ch.roles];
    return `<div class="hl-page">
      <div class="hl-crumbs"><a data-go="home">Справка</a><span>›</span><span>Глава ${ch.no}</span></div>
      <div class="hl-hero"><div class="no">Глава ${ch.no}</div><h1>${ch.icon} ${esc(ch.title)}</h1><p class="lead">${ch.lead}</p>
        <div class="meta">${ch.roles ? this.roleChip(ch.roles).replace(/>[^<]*</, `>${{ u: "👤", a: "🛠", s: "👑" }[ch.roles]} ${who}<`) : ""}<span class="hl-chip">≈ ${this.minutes(ch)} мин чтения</span><span class="hl-chip">${ch.sections.length} ${Help.plural(ch.sections.length, "раздел", "раздела", "разделов")}</span></div></div>
      ${ch.sections.map(s => `<section class="hl-sec" id="hs-${ch.id}-${s.id}" data-sid="${s.id}"><h2>${esc(s.title)}${s.role ? this.roleChip(s.role) : ""}</h2>${this.secHtml(s)}</section>`).join("")}
      <div class="hl-pager">${pg(prev, "prev", "← Предыдущая глава")}${pg(next, "next", "Следующая глава →")}</div>
    </div>`;
  },

  /* ---------- поиск ---------- */
  norm(s) { return String(s).toLowerCase().replace(/ё/g, "е"); },

  buildIndex() {
    this.idx = [];
    for (const c of this.chapters) {
      this.idx.push({ ch: c, sec: null, title: c.title, text: this.text(c.lead) });
      for (const s of c.sections) this.idx.push({ ch: c, sec: s, title: s.title, text: this.text(this.secHtml(s)) });
    }
    this.idx.forEach(r => { r.tn = this.norm(r.title); r.xn = this.norm(r.text); });
  },

  search(q) {
    q = (q || "").trim();
    const body = $("helpBody");
    if (!q) { this.show(this.cur); return; }
    if (!this.idx) this.buildIndex();
    const words = this.norm(q).split(/\s+/).filter(Boolean);
    const hits = [];
    for (const r of this.idx) {
      if (!words.every(w => r.tn.includes(w) || r.xn.includes(w))) continue;
      let sc = 0;
      for (const w of words) { if (r.tn.includes(w)) sc += 10; sc += Math.min(5, r.xn.split(w).length - 1); }
      hits.push({ r, sc });
    }
    hits.sort((a, b) => b.sc - a.sc);
    const mark = (t) => { let o = esc(t); for (const w of words) o = o.replace(new RegExp(w.replace(/[.*+?^${}()|[\]\\]/g, "\\$&"), "gi"), m => `<mark>${m}</mark>`); return o; };
    const snip = (r) => {
      const i = Math.max(0, ...words.map(w => r.xn.indexOf(w)).filter(x => x >= 0).slice(0, 1));
      const from = Math.max(0, i - 70), seg = r.text.slice(from, from + 220);
      return (from > 0 ? "… " : "") + seg + (from + 220 < r.text.length ? " …" : "");
    };
    body.innerHTML = `<div class="hl-page"><div class="hl-crumbs"><a data-go="home">Справка</a><span>›</span><span>Поиск</span></div>
      <h2 class="hl-h2">Поиск: «${esc(q)}» <span class="hl-chip">${hits.length}</span></h2>
      ${hits.length ? `<div class="hl-res">${hits.slice(0, 40).map(({ r }) => `<a data-go="${r.ch.id}${r.sec ? "/" + r.sec.id : ""}"><div class="rp">Глава ${r.ch.no} · ${esc(r.ch.title)}</div><div class="rt">${mark(r.title)}</div><div class="hl-snip">${mark(snip(r))}</div></a>`).join("")}</div>`
        : `<div class="hl-call note"><span class="ci">🔎</span><div class="cb"><b>Ничего не нашлось</b><p>Попробуйте другое слово или его часть: «узел», «пароль», «токен». Оглавление — слева, кнопка «Содержание».</p></div></div>`}
    </div>`;
    body.scrollTop = 0;
  },

  /* ---------- схемы и виджеты ---------- */
  after(root) {
    root.querySelectorAll(".hl-widget[data-widget]").forEach(w => this.widgetInit(w));
    root.querySelectorAll("figure.hf[data-first-tab]").forEach(f => this.tabInit(f));
  },

  filterTable(inp) {
    const t = document.getElementById(inp.dataset.hfilter); if (!t) return;
    const q = this.norm(inp.value.trim());
    t.querySelectorAll("tbody tr").forEach(tr => tr.classList.toggle("hl-hide", !!q && !this.norm(tr.textContent).includes(q)));
  },

  tabInit(f) { const b = f.querySelector(".hf-tabs button"); if (b) this.tab(b); },
  tab(btn) {
    const f = btn.closest("figure");
    f.querySelectorAll(".hf-tabs button").forEach(b => b.classList.toggle("on", b === btn));
    f.querySelectorAll(".hf-pane").forEach(p => p.classList.toggle("on", p.dataset.pane === btn.dataset.pane));
  },

  /** Выделяет метку m в схеме-«анатомии» и строку пояснения с тем же номером. */
  mark(fig, m) {
    const was = fig.querySelector(`.reg.on[data-m="${m}"]`);
    fig.querySelectorAll("[data-m]").forEach(el => el.classList.remove("on"));
    if (was) return;
    fig.querySelectorAll(`[data-m="${m}"]`).forEach(el => el.classList.add("on"));
    const li = fig.querySelector(`.hf-steps li[data-m="${m}"]`);
    if (li && li.scrollIntoView) li.scrollIntoView({ block: "nearest" });
  },

  stepTo(fig, n, manual) {
    if (manual) this.stopPlay(fig);
    fig.classList.add("stepping");
    fig.querySelectorAll("[data-s]").forEach(el => {
      const k = +el.dataset.s;
      el.classList.toggle("cur", k === n); el.classList.toggle("done", k < n);
      if (el.tagName === "LI") el.classList.toggle("on", k === n);
    });
  },
  play(fig) {
    if (fig._playing) { this.stopPlay(fig); return; }
    const max = Math.max(...[...fig.querySelectorAll(".hf-steps li[data-s]")].map(l => +l.dataset.s));
    let n = 1;
    fig._playing = true;
    const btn = fig.querySelector(".hf-play"); if (btn) btn.textContent = "■ Остановить";
    this.stepTo(fig, n);
    this.playTimer = setInterval(() => {
      n += 1;
      if (n > max) { this.stopPlay(fig); return; }
      this.stepTo(fig, n);
    }, 1700);
    this._playFig = fig;
  },
  stopPlay(fig) {
    clearInterval(this.playTimer); this.playTimer = null;
    const f = fig || this._playFig;
    if (f) {
      f._playing = false;
      const btn = f.querySelector(".hf-play"); if (btn) btn.textContent = "▶ Показать по шагам";
    }
    this._playFig = null;
  },

  pick(btn) {
    const w = btn.closest(".hl-widget");
    w.querySelectorAll(".picks button").forEach(b => b.classList.toggle("on", b === btn));
    w.dataset.pick = btn.dataset.v;
    this.widgetUpdate(w);
  },
  widgetInit(w) { if (HelpWidgets[w.dataset.widget]) HelpWidgets[w.dataset.widget].init(w); this.widgetUpdate(w); },
  widgetUpdate(w) { const k = HelpWidgets[w.dataset.widget]; if (k) k.update(w); },
};

/** Интерактивные мини-инструменты внутри глав. */
const HelpWidgets = {
  /** Калькулятор видеопамяти: веса + кэш контекста против карт кластера. */
  vram: {
    BITS: { "Q4_K_M": 4.85, "Q5_K_M": 5.7, "Q6_K": 6.6, "Q8_0": 8.5, "16-бит (FP16)": 16 },
    GPUS: [["GTX 1060", 6], ["RTX 3070 / 3070 Ti", 8], ["RTX 3060", 12], ["RTX 4070 Ti Super / 4080", 16], ["RTX 3090 / 4090", 24], ["Mac 32 ГБ", 24]],
    init(w) {
      w.innerHTML = `<h4>🧮 Поместится ли модель в видеопамять</h4>
        <div class="wg">
          <label>Размер модели, млрд параметров<input type="number" data-k="b" value="9" min="0.5" max="120" step="0.5"></label>
          <label>Квантизация<select data-k="q">${Object.keys(this.BITS).map(k => `<option${k === "Q4_K_M" ? " selected" : ""}>${k}</option>`).join("")}</select></label>
          <label>Контекст, тысяч токенов<input type="number" data-k="c" value="16" min="1" max="256" step="1"></label>
        </div>
        <div class="bar"><i class="w"></i><i class="k"></i><i class="o"></i></div>
        <div class="res"></div><div class="gpus"></div>`;
    },
    update(w) {
      const v = (k) => w.querySelector(`[data-k="${k}"]`).value;
      const b = Math.max(0.1, +v("b") || 0), c = Math.max(1, +v("c") || 1), bits = this.BITS[v("q")] || 4.85;
      const wt = b * bits / 8, kv = 0.011 * b * c, extra = 0.6, total = wt + kv + extra;
      const max = Math.max(total, 1);
      const bar = w.querySelectorAll(".bar i");
      bar[0].style.width = (wt / max * 100) + "%"; bar[1].style.width = (kv / max * 100) + "%"; bar[2].style.width = (extra / max * 100) + "%";
      w.querySelector(".res").innerHTML = `<b>≈ ${total.toFixed(1)} ГБ</b> = веса ${wt.toFixed(1)} ГБ (<span style="color:var(--accent)">■</span>) + кэш контекста ${kv.toFixed(1)} ГБ (<span style="color:var(--signal)">■</span>) + служебные ~0,6 ГБ (<span style="color:var(--text-3)">■</span>).`;
      w.querySelector(".gpus").innerHTML = this.GPUS.map(([n, g]) => {
        const cls = total <= g * 0.92 ? "fit" : total <= g * 1.04 ? "tight" : "no";
        const lbl = { fit: "помещается", tight: "впритык", no: "не помещается" }[cls];
        return `<span class="gpu ${cls}">${n} · ${g} ГБ — ${lbl}</span>`;
      }).join("");
    },
  },

  /** «Что мне нужно?» → какой режим выбрать. */
  mode: {
    CASES: {
      quick: ["🎯 Один узел", "Самый обычный случай: один вопрос — один узел вместе с историей ветки. Выберите узел под задачу (код — на мощном, проверка — на быстром).", "chat/modes"],
      compare: ["⚡ Все узлы", "Один и тот же вопрос уходит всем включённым узлам, ответы приходят рядом. Так сравнивают модели и роли.", "chat/modes"],
      chain: ["🔄 Конвейер", "Модели работают по очереди: первая пишет, вторая проверяет, третья оформляет. Этапы можно менять прямо в ветке.", "chat/modes"],
      custom: ["🧩 Гибрид", "Свой план: на одном этапе несколько узлов работают параллельно, следующий этап собирает результат.", "chat/modes"],
      verify: ["🤝 Консилиум", "Участники пишут черновики, критикуют друг друга, модератор выдаёт один проверенный ответ. Дороже в 3 раза, зато надёжнее.", "chat/modes"],
      hard: ["☁ Sky", "Простое остаётся на локальных узлах, трудное диспетчер отдаёт облачным агентам. Нужна вкладка Sky (администратор).", "clouds/sky"],
      pc: ["🖱 Dev Mode / 🖥 Агент ПК", "Нужно, чтобы модель что-то сделала на компьютере: нажала кнопку или выполнила команду. Включается галочками над полем ввода, действия подтверждаете вы.", "hands"],
    },
    init(w) {
      w.innerHTML = `<h4>🧭 Что вы хотите сделать?</h4>
        <div class="picks">${[["quick", "Быстро получить ответ"], ["compare", "Сравнить модели"], ["chain", "Пустить через несколько этапов"], ["custom", "Собрать свою схему"], ["verify", "Проверить важный ответ"], ["hard", "Решить трудную задачу"], ["pc", "Поработать на ПК"]].map(([k, t]) => `<button data-v="${k}">${t}</button>`).join("")}</div>
        <div class="res">Выберите задачу — подскажем режим.</div>`;
    },
    update(w) {
      const c = this.CASES[w.dataset.pick]; if (!c) return;
      w.querySelector(".res").innerHTML = `<b>${c[0]}</b><br>${c[1]} <a class="hl-go" data-go="${c[2]}">Подробнее →</a>`;
    },
  },
};
