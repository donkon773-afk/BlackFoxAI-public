/* BlackFox AI Workstation — authentication gate + security settings */
"use strict";

// ---------------------------------------------------------------------------
// Auth: token storage, login / first-run setup overlay
// ---------------------------------------------------------------------------
const Auth = {
  token: null, csrf: null, role: null, status: null, shown: false,
  load() {
    try { this.token = localStorage.getItem("bf.auth") || null; this.csrf = localStorage.getItem("bf.csrf") || null; } catch (e) {}
    this.preferCookie();
    return this.token;
  },
  // NS2-5: токен сессии в localStorage читает любой скрипт страницы. Если хаб узнаёт этот браузер по cookie, закрытой
  // от скриптов (__Host-bf_s), токен не хранится: в bf.auth остаётся пометка "cookie". Клиент, где cookie не работает,
  // живёт по-прежнему с X-BF-Auth.
  COOKIE: "cookie",
  async preferCookie() {
    const t = this.token;
    if (!t || t === this.COOKIE || typeof fetch !== "function") return;
    try {
      const ask = async extra => {
        const r = await fetch("/api/auth/status", { method: "POST", credentials: "same-origin", cache: "no-store", body: "{}",
          headers: { "Content-Type": "application/json", ...(typeof Client !== "undefined" ? Client.headers() : {}), ...extra } });
        return r.ok ? await r.json() : null;
      };
      const byCookie = await ask({});
      if (!byCookie || !byCookie.enabled || !byCookie.authenticated) return;
      const byToken = await ask({ "X-BF-Auth": t });
      if (!byToken || !byToken.authenticated || byToken.role !== byCookie.role || this.token !== t) return;
      this.token = this.COOKIE;
      try { localStorage.setItem("bf.auth", this.COOKIE); } catch (e) {}
    } catch (e) {}
  },
  // csrf — CSRF-токен сессии (Bastion Э1, ADR L6): хаб отдаёт его при входе и в /api/state (you.csrf);
  // с ним проходит изменяющий запрос, который хаб узнаёт только по cookie __Host-bf_s
  save(t, csrf) {
    if(this.token!==(t||null)) {
      if(typeof WorkTasks!=='undefined')WorkTasks.reset();
      if(typeof ChatDrafts!=='undefined')ChatDrafts.reset();
    }
    this.token = t || null;
    try { t ? localStorage.setItem("bf.auth", t) : localStorage.removeItem("bf.auth"); } catch (e) {}
    this.setCsrf(t ? csrf : null);
    this.preferCookie();
  },
  setCsrf(c) {
    if (c === undefined || c === this.csrf) return;
    this.csrf = c || null;
    try { c ? localStorage.setItem("bf.csrf", c) : localStorage.removeItem("bf.csrf"); } catch (e) {}
  },
  // X-BF-Auth — переходный релиз (web/, NeuroLaB через BlackFoxEmbed.headers, приложение); X-BF-CSRF — всегда, если известен
  headers() {
    const h = this.token && this.token !== this.COOKIE ? { "X-BF-Auth": this.token } : {};
    if (this.csrf) h["X-BF-CSRF"] = this.csrf;
    return h;
  },

  async refreshStatus() {
    try { this.status = await api("/api/auth/status", {}); return this.status; } catch (e) { return null; }
  },
  // called by api() when the hub answers 401; usedToken — токен, с которым
  // ушёл отказанный запрос. Если он уже не текущий (запрос стартовал до того,
  // как оболочка передала сессию), это не повод сбрасывать вход.
  async required(usedToken) {
    if (usedToken !== undefined && usedToken !== (this.token === this.COOKIE ? null : this.token || null)) return;
    this.save(null);
    if (typeof UI !== "undefined" && UI.tab === "accounts") UI.showTab("chat");
    await this.refreshStatus();
    // Пока статус был в пути, вход в браузере или оболочке мог уже завершиться.
    // Запоздалый 401 не должен поверх новой сессии снова открывать окно пароля.
    if (this.token) return;
    this.show();
  },
  show() {
    if (this.shown) return;
    const s = this.status || {};
    this.shown = true;
    const setup = s.needs_setup;
    const canSetup = s.can_setup;
    // первичная настройка (Bastion Э1, ADR L6): пароль владельца — только на машине хаба и только по коду BFS-… из консоли запуска
    document.body.insertAdjacentHTML("beforeend", `<div class="auth-overlay" id="authOverlay"><div class="auth-card">
      <div class="auth-brand"><span class="brand-logo">🦊</span><div><div class="brand-title">BLACKFOX AI</div><div class="brand-sub">Кластер LLM-узлов</div></div></div>
      ${setup ? (canSetup ? `
        <h3>🔒 Первичная настройка защиты</h3>
        <div class="small muted">Задайте пароль владельца (супер-админа). Код настройки хаб напечатал в окне запуска и в <code>data/hub.log</code>: <code>BFS-XXXX-XXXX</code>, действует 10 минут (истёк — откройте эту страницу заново, хаб напечатает новый).</div>
        <div class="field"><label>Код настройки</label><input type="text" id="auSetupCode" class="mono" autocomplete="off" placeholder="BFS-XXXX-XXXX" onkeydown="if(event.key==='Enter')Auth.doSetup()"></div>
        <div class="field"><label>Пароль супер-админа — владельца (минимум 8 символов)</label><input type="password" id="auSetupAdmin" autocomplete="new-password"><span class="hint">Всё: исполнение команд, узлы, ключи, безопасность. Пароль администратора («оператора») можно задать позже в «Безопасности»</span></div>
        <div class="field"><label>Пароль пользователя (необязательно, минимум 6)</label><input type="password" id="auSetupUser" autocomplete="new-password"><span class="hint">Только чат и просмотр. Оставьте пустым — тогда вход будет лишь у владельца</span></div>
        <div class="auth-err" id="authErr"></div>
        <button class="btn primary" id="authBtn" onclick="Auth.doSetup()">Включить защиту</button>
        <div class="small muted">Забыли пароль? На хост-машине: <code>bf-hub.exe --reset-auth</code></div>`
        : `<h3>🔒 Хаб ждёт первичной настройки</h3>
        <div class="small">Пароль владельца ещё не задан. Задать его можно только на машине, где запущен хаб (${esc(s.ip || "")} — не она): откройте там интерфейс по адресу localhost и введите код настройки из окна запуска хаба.</div>`)
      : `<h3>🔒 Вход</h3>
        <div class="small muted">Введите логин и пароль учётной записи.</div>
        <div class="field"><label>Пароль</label><input type="password" id="auPass" autocomplete="current-password" onkeydown="if(event.key==='Enter')Auth.doLogin()"></div>
        <div class="field"><label>Логин или имя для входа общим паролем</label><input type="text" autocomplete="username" id="auName" value="${esc(Client.name || "")}"></div>
        <div class="auth-err" id="authErr"></div>
        <button class="btn primary" id="authBtn" onclick="Auth.doLogin()">Войти</button>
        <div class="small muted">Подключение: ${esc(location.host)}${s.tls ? " · TLS включён 🔐" : ""}</div>`}
      </div></div>`);
    setTimeout(() => { const el = $("auPass") || $("auSetupCode"); if (el) el.focus(); }, 50);
  },
  // api(): хаб ответил 503 setup_required (удалённое устройство, пароля владельца ещё нет) — то же окно с объяснением
  async setupRequired() {
    if (this.shown) return;
    await this.refreshStatus();
    if (!this.shown) this.show();
  },
  // Повторный пароль супер-админа для опасного действия (step-up, ADR Bastion L7): общее окно интерфейса,
  // POST /api/auth/stepup; api() после него повторяет исходный запрос. Отмена — ошибка у вызывающего.
  stepup(reason) {
    if (this._stepup) return this._stepup;          // несколько запросов сразу — одно окно
    this._stepup = new Promise((resolve, reject) => {
      let done = false;
      const close = UI.closeModal.bind(UI);
      // окно, поверх которого спрашиваем пароль (например «Установить агент»), сохраняем вместе с его узлами и
      // обработчиками и возвращаем после пароля или отмены: вызывающий пишет результат в свой элемент окна (ревью Э0)
      const detach = el => { const f = document.createDocumentFragment(); while (el && el.firstChild) f.appendChild(el.firstChild); return f; };
      const saved = ($("modal") || { classList: { contains: () => false } }).classList.contains("open")
        ? { title: $("modalTitle").textContent, wide: $("modalBox").classList.contains("wide"), body: detach($("modalBody")), foot: detach($("modalFoot")) } : null;
      const restore = () => {
        if (!saved) return close();
        $("modalTitle").textContent = saved.title; $("modalBox").classList.toggle("wide", saved.wide);
        $("modalBody").innerHTML = ""; $("modalBody").appendChild(saved.body);
        $("modalFoot").innerHTML = ""; $("modalFoot").appendChild(saved.foot);
        $("modal").classList.add("open");
      };
      const finish = (err) => { if (done) return; done = true; UI.closeModal = close; this._stepup = null; restore(); err ? reject(err) : resolve(); };
      UI.modal("🔐 Повторите пароль", `<div class="small" style="line-height:1.5;margin-bottom:8px">${esc(reason || "Опасное действие (выполнение команд, коды установки, ключи)")} — подтвердите паролем супер-админа. Подтверждение действует 5 минут.</div>
        <input type="password" id="stepupPass" style="width:100%" autocomplete="current-password"><div class="auth-err" id="stepupErr"></div>`, async () => {
        const pass = ($("stepupPass") || {}).value || "";
        if (!pass) { $("stepupErr").textContent = "Введите пароль"; return true; }
        try { const r = await api("/api/auth/stepup", { password: pass }, { noStepup: true, noAuthRetry: true }); if (typeof Stepup !== "undefined") Stepup.note(r); }
        catch (e) { $("stepupErr").textContent = e.message; return true; }      // окно остаётся открытым
        finish();
        return true;                       // окно закрыло или вернуло прежнее само finish → restore
      }, "Подтвердить");
      UI.closeModal = () => finish(new Error("Действие отменено: нужен пароль супер-админа"));
      setTimeout(() => { const el = $("stepupPass"); if (el) { el.focus(); el.addEventListener("keydown", e => { if (e.key === "Enter") $("modalOk").click(); }); } }, 30);
    });
    return this._stepup;
  },
  hide() { const el = $("authOverlay"); if (el) el.remove(); this.shown = false; },
  err(msg) { const el = $("authErr"); if (el) el.textContent = msg || ""; },
  busy(on, label) { const b = $("authBtn"); if (b) { b.disabled = on; b.textContent = on ? "…" : label; } },

  async doLogin() {
    const pass = ($("auPass") || {}).value || "";
    if (!pass) return this.err("Введите пароль");
    const name = ($("auName") || {}).value || Client.name;
    this.busy(true, "Войти"); this.err("");
    try {
      const r = await api("/api/auth/login", { password: pass, name }, { noAuthRetry: true });
      this.save(r.token, r.csrf); this.role = r.role;
      const publicName = r.account ? r.name : name;
      if (publicName && publicName !== Client.name) { Client.setName(publicName); Users.renderMe(); }
      const roleLabel = { dev_admin: "DevAdmin", super_admin: "супер-админ", admin: "администратор", user: "пользователь" }[r.role] || r.role;
      this.hide(); UI.toast(`Вход выполнен: ${roleLabel}`, "ok");
      Poll.firstLoad = true; Poll.tick();
    } catch (e) { this.err(e.message); this.busy(false, "Войти"); }
  },
  async doSetup() {
    const code = (($("auSetupCode") || {}).value || "").trim(), a = ($("auSetupAdmin") || {}).value || "", u = ($("auSetupUser") || {}).value || "";
    if (!code) return this.err("Введите код настройки BFS-… из окна запуска хаба");
    if (a.length < 8) return this.err("Пароль супер-админа: минимум 8 символов");
    this.busy(true, "Включить защиту"); this.err("");
    try {
      const r = await api("/api/auth/setup", { code, password: a, user_password: u }, { noAuthRetry: true });
      this.save(r.token, r.csrf); this.role = r.role || "super_admin";
      this.hide(); UI.toast("Защита включена. Команды узлам теперь подписываются.", "ok", 6000);
      Poll.firstLoad = true; Poll.tick();
    } catch (e) { this.err(e.message); this.busy(false, "Включить защиту"); }
  },
  async logout() {
    try { await api("/api/auth/logout", {}); } catch (e) {}       // хаб гасит сессию и стирает cookie
    this.save(null); this.role = null;
    if (typeof UI !== "undefined" && UI.tab === "accounts") UI.showTab("chat");
    // NS2-6: черновики и выбранный чат прежнего пользователя не остаются следующему; стираем после save(null) — он сам сохраняет черновик
    for (const store of [() => localStorage, () => sessionStorage]) {
      try { const st = store(); Object.keys(st).filter(k => k === "bf.thread" || k.startsWith("bf.draft.v1:")).forEach(k => st.removeItem(k)); } catch (e) {}
    }
    location.reload();                                            // чат и состояние прежней сессии уходят из страницы целиком
  },
};

// ---------------------------------------------------------------------------
// Баннер окна перехода (Bastion Э1, ADR §6.1): на хабе, где вход ещё выключен, всем — «Через N дней вход станет
// обязательным»; опасное уже сейчас — только после входа владельца. /api/state → login_enforce {at, days, setup_required}.
// ---------------------------------------------------------------------------
const LoginBanner = {
  sync(s) {
    const bar = $("enforceBar"); if (!bar) return;
    const le = s && s.login_enforce;
    if (!le) { bar.hidden = true; bar.textContent = ""; delete bar.dataset.sig; return; }
    const signedIn = !!(Auth.token || (State.you && State.you.csrf));
    const sig = JSON.stringify([le.days, le.setup_required, State.isSuperAdmin, signedIn]);
    if (bar.dataset.sig === sig) return;
    bar.dataset.sig = sig;
    const d = Math.max(0, +le.days || 0), n = d % 10, nn = d % 100;
    const word = n === 1 && nn !== 11 ? "день" : n >= 2 && n <= 4 && (nn < 12 || nn > 14) ? "дня" : "дней";
    bar.innerHTML = `<span>🔑 <b>${d ? `Через ${d} ${word} вход станет обязательным.` : "Вход становится обязательным."}</b> Опасные действия уже сейчас доступны после входа владельца, без входа — только чаты.</span><span class="grow"></span>
      ${!signedIn && !le.setup_required ? '<button class="btn sm" type="button" data-act="login">Войти</button>' : ""}
      ${State.isSuperAdmin && !le.setup_required ? '<button class="btn sm primary" type="button" data-act="enforce">Включить вход сейчас</button>' : ""}`;
    const lb = bar.querySelector('[data-act="login"]'); if (lb) lb.addEventListener("click", async () => { await Auth.refreshStatus(); Auth.show(); });
    const eb = bar.querySelector('[data-act="enforce"]'); if (eb) eb.addEventListener("click", () => this.enforce());
    bar.hidden = false;
  },
  enforce() {
    UI.confirm("Включить вход сейчас", "Хаб сразу начнёт требовать пароль у всех устройств. Без входа на этой вкладке останется окно пароля. Включить?", async () => {
      try {
        const r = await api("/api/security/enforce_login", {});
        UI.toast("Вход по паролю включён", "ok", 5000);
        if (r.login_required) { await Auth.refreshStatus(); Auth.show(); }
      } catch (e) { UI.toast("Не включён: " + esc(e.message), "err", 6000); }
      if (typeof Poll !== "undefined") Poll.tick();
    }, "Включить");
  },
};

// ---------------------------------------------------------------------------
// Kill-switch «Остановить всё исполнение» (Bastion L7) и тосты об опасном исполнении (L9).
// Состояние приходит тем же опросом /api/state (Poll): killswitch {active, since, reason, by} и,
// супер-админу при security.notify.danger_toast, danger {cursor, items}. Обработчики — addEventListener.
// ---------------------------------------------------------------------------
const Halt = {
  ks: { active: false }, known: null, cursor: null, toasts: {}, bound: false, TOAST_MS: 15000,
  init() {
    if (this.bound) return;
    const b = $("haltBtn"); if (!b) return;
    this.bound = true;
    b.addEventListener("click", () => this.ask());
  },
  // параметр опроса: курсор тостов (первый опрос — без него, старые события при открытии страницы не всплывают)
  query() { return this.cursor == null ? "" : "?danger_after=" + encodeURIComponent(this.cursor); },
  sync(s) {
    this.init();
    const ks = (s && s.killswitch) || { active: false };
    const btn = $("haltBtn"); if (btn) btn.style.display = State.isSuperAdmin && !ks.active ? "" : "none";
    if (this.known !== null && this.known !== !!ks.active) {
      if (ks.active) UI.toast("⛔ Kill-switch включён: исполнение на кластере остановлено" + (ks.by ? " — " + esc(ks.by) : ""), "err", 6000);
      else UI.toast("Kill-switch снят: исполнение снова разрешено", "ok", 5000);
    }
    const changed = this.known !== !!ks.active;
    this.known = !!ks.active; this.ks = ks;
    this.renderBar();
    if (changed) this.renderCard();
    if (s && s.danger) { (s.danger.items || []).forEach(ev => this.toast(ev)); this.cursor = s.danger.cursor; }
    else this.cursor = null;                    // тосты выключены: при включении — только новые события
  },
  renderBar() {
    const bar = $("haltBar"); if (!bar) return;
    const ks = this.ks || {};
    if (!ks.active) { bar.hidden = true; bar.textContent = ""; delete bar.dataset.sig; return; }
    const sig = JSON.stringify([ks.since, ks.reason, ks.by, State.isSuperAdmin]);
    if (bar.dataset.sig === sig) return;
    bar.dataset.sig = sig;
    bar.innerHTML = `<span>⛔ <b>Исполнение на кластере остановлено</b> (kill-switch)${ks.since ? " с " + esc(fmtDate(ks.since)) : ""}${ks.by ? " · " + esc(ks.by) : ""}${ks.reason ? " · причина: " + esc(ks.reason) : ""}.</span>
      <span class="small muted">Команды, GUI, «Код», Sky CLI и синапс отклоняются; чат без исполнения, телеметрия и вход работают.</span><span class="grow"></span>
      ${State.isSuperAdmin ? '<button class="btn sm" type="button" data-act="resume" title="Снять остановку — с паролем супер-админа">Снять</button>' : ""}`;
    const r = bar.querySelector('[data-act="resume"]'); if (r) r.addEventListener("click", () => this.resume());
    bar.hidden = false;
  },
  ask() {
    UI.modal("⛔ Остановить всё исполнение", `<div class="small" style="line-height:1.5;margin-bottom:8px">Хаб сразу перестанет исполнять команды: Терминал, «Агент ПК», Dev Mode, «Код», Sky CLI, синапс, свои команды и обновление агентов. Идущие задачи остановятся на следующем шаге. Чат без исполнения, телеметрия и вход продолжают работать. Снять остановку можно с паролем супер-админа.</div>
      <input type="text" id="haltReason" style="width:100%" maxlength="200" placeholder="Причина (необязательно)">`, () => this.halt(($("haltReason") || {}).value || ""), "Остановить всё");
  },
  async halt(reason) {
    try {
      const r = await api("/api/security/halt", { reason: String(reason || "").trim() });
      this.known = true; this.ks = r.killswitch || { active: true }; this.renderBar(); this.renderCard();
      const btn = $("haltBtn"); if (btn) btn.style.display = "none";
      UI.toast("⛔ Исполнение на кластере остановлено" + (r.stopped ? ` · прервано ожиданий и агентов: ${+r.stopped}` : ""), "err", 6000);
    } catch (e) { UI.toast("Не удалось остановить: " + esc(e.message), "err", 6000); }
    if (typeof Poll !== "undefined") Poll.tick();
  },
  // снятие — с повторным паролем: окно пароля открывает api() (403 stepup_required), оно же и подтверждение
  async resume() {
    try {
      await api("/api/security/resume", {});
      this.known = false; this.ks = { active: false }; this.renderBar(); this.renderCard();
      UI.toast("Kill-switch снят: исполнение снова разрешено", "ok", 5000);
    } catch (e) { UI.toast("Не снят: " + esc(e.message), "err", 6000); }
    if (typeof Poll !== "undefined") Poll.tick();
  },
  async nodeOff(key, btn) {
    const name = (State.nodes[key] || {}).name || key;
    try {
      await api("/api/security/node_off", { node_key: key });
      if (btn) btn.disabled = true;
      UI.toast(`Узел «${esc(name)}» выключен, исполнение на нём запрещено`, "ok", 5000);
    } catch (e) { UI.toast("Узел не выключен: " + esc(e.message), "err", 6000); }
  },
  describe(ev) {
    const node = ev.node === "hub" ? "хаб" : ((State.nodes[ev.node] || {}).name || ev.node || "—");
    const who = [ev.kind, ev.who, ev.role ? "(" + ev.role + ")" : ""].filter(Boolean).join(" ");
    return `${who} → ${node} · ${ev.action} · #${ev.sha} (${ev.len} симв.) · ${ev.result}`;
  },
  // один тост на группу: повтор того же действия за 30 с (сервер склеивает) обновляет счётчик, а не плодит тосты
  toast(ev) {
    const wrap = $("toasts"); if (!wrap || !ev || !ev.id) return;
    let t = this.toasts[ev.id];
    if (!t || !t.el.isConnected) {
      const el = document.createElement("div");
      el.className = "toast danger-toast";
      el.innerHTML = `<div class="dt-h">⚠ Опасное исполнение<span class="dt-n" style="display:none"></span></div><div class="dt-d"></div>
        <div class="dt-a">${State.nodes[ev.node] ? '<button class="btn sm" type="button" data-act="node" title="Выключить узел и исполнение на нём">Отозвать узел</button>' : ""}<button class="btn sm danger" type="button" data-act="halt">Остановить всё</button><button class="btn ghost sm" type="button" data-act="close" title="Скрыть">✕</button></div>`;
      const close = () => { clearTimeout(t.timer); el.remove(); delete this.toasts[ev.id]; };
      t = this.toasts[ev.id] = { el, timer: 0 };
      const nodeKey = ev.node;
      const nb = el.querySelector('[data-act="node"]'); if (nb) nb.addEventListener("click", () => this.nodeOff(nodeKey, nb));
      el.querySelector('[data-act="halt"]').addEventListener("click", () => this.ask());
      el.querySelector('[data-act="close"]').addEventListener("click", close);
      t.close = close;
      wrap.appendChild(el);
    }
    const n = t.el.querySelector(".dt-n");
    n.textContent = "×" + (+ev.count || 1); n.style.display = (+ev.count || 1) > 1 ? "" : "none";
    t.el.querySelector(".dt-d").textContent = this.describe(ev);
    const hb = t.el.querySelector('[data-act="halt"]'); if (hb) hb.style.display = this.ks.active ? "none" : "";
    clearTimeout(t.timer);
    t.timer = setTimeout(() => t.close(), this.TOAST_MS);
  },
  // карточка раздела «Безопасность»: состояние, кнопка, настройка тостов
  renderCard() {
    const box = $("secHalt"); if (!box) return;
    const ks = this.ks || {}, on = !!ks.active;
    const toastOn = (((State.settings || {}).security || {}).notify || {}).danger_toast === true;     // умолчание — выключено (ADR §2.11)
    box.closest(".card")?.classList.toggle("on", on);
    box.innerHTML = `<div class="row wrap"><span class="badge ${on ? "err" : "ok"}">${on ? "исполнение остановлено" : "исполнение разрешено"}</span>
        ${on ? `<span class="small muted">${ks.since ? "с " + esc(fmtDate(ks.since)) : ""}${ks.by ? " · " + esc(ks.by) : ""}${ks.reason ? " · " + esc(ks.reason) : ""}</span>` : ""}
        <span class="grow"></span><button class="btn sm ${on ? "" : "danger"}" type="button" data-act="${on ? "resume" : "halt"}">${on ? "Снять (с паролем)" : "⛔ Остановить всё исполнение"}</button></div>
      <div class="small muted" style="margin-top:6px;line-height:1.5">Включается одним нажатием без пароля — при подозрении на захват сессии или узла. Пока включён, хаб отвечает 423 на shell, GUI, свои команды, Терминал, «Агент ПК», гибридные планы, «Код», MCP scope code, Sky CLI, синапс и обновление агентов; узлам такие команды не уходят. Снимается с паролем супер-админа. Состояние переживает перезапуск хаба.</div>
      <label class="row small chk" style="margin-top:10px"><input type="checkbox" id="secDangerToast" ${toastOn ? "checked" : ""}> Тост о каждом опасном действии с кнопками «Отозвать узел» и «Остановить всё»</label>
      <span class="hint">Событие danger_exec в журнал пишется всегда: кто, узел, действие, отпечаток команды без её текста. Одинаковые действия за 30 с — один тост со счётчиком. Изменение — с паролем.</span>`;
    box.querySelector('[data-act="' + (on ? "resume" : "halt") + '"]').addEventListener("click", () => on ? this.resume() : this.ask());
    const cb = $("secDangerToast");
    cb.addEventListener("change", async () => {
      const want = cb.checked;
      try { const r = await api("/api/settings", { security: { notify: { danger_toast: want } } }); State.settings = r.settings; UI.toast(want ? "Тосты об опасных действиях включены" : "Тосты выключены — события по-прежнему в журнале", "ok"); }
      catch (e) { cb.checked = !want; UI.toast("Не сохранено: " + esc(e.message), "err", 5000); }
    });
  },
};

// ---------------------------------------------------------------------------
// «🔐 Подтвердить пароль» (ревью C8): повторный пароль заранее — для страниц, которые сами окна пароля не открывают
// (площадка NeuroLaB во фрейме /lab/ получает 403 stepup_required). Кнопка — в шапке и в «Безопасности», видна супер-админу
// при включённом входе; остаток приходит опросом /api/state (you.stepup_left_s) и считается от момента ответа, а не
// по часам браузера. Запрос фрейма площадки с ответом stepup_required открывает то же окно сам (NeuroLab.guard, neurolab.js).
// ---------------------------------------------------------------------------
const Stepup = {
  left: 0, at: 0, timer: 0, bound: false,
  available() { return !!(State.isSuperAdmin && State.you && State.you.role !== "dev_admin" && State.you.auth_enabled); },
  remaining() { return Math.max(0, Math.round(this.left - (Date.now() - this.at) / 1000)); },
  untilText() { const d = new Date(this.at + this.left * 1000); return d.toLocaleTimeString("ru-RU", { hour: "2-digit", minute: "2-digit" }); },
  // ответ хаба: {stepup_left_s} из /api/auth/stepup или you из /api/state
  note(r) { this.left = Math.max(0, +((r || {}).stepup_left_s) || 0); this.at = Date.now(); this.render(); },
  sync(s) {
    if (!this.bound) { const b = $("stepupBtn"); if (b) { this.bound = true; b.addEventListener("click", () => this.confirm().catch(() => {})); } }
    this.note((s && s.you) || {});
  },
  // -> Promise({stepup_left_s}); при выключенном входе пароль не нужен — сразу
  async confirm(message) {
    if (State.you?.role === "dev_admin") return { stepup: false, auto_approve: true, stepup_left_s: 0 };
    if (State.you && State.you.auth_enabled === false) return { stepup: false, stepup_left_s: 0 };
    if (!this.available()) throw new Error("Повторный пароль подтверждает только супер-админ");
    await Auth.stepup(String(message || "Подтверждение заранее: опасные действия (в том числе на площадке NeuroLaB) пройдут без окна пароля").slice(0, 300));
    UI.toast(`🔐 Пароль подтверждён до ${this.untilText()}`, "ok", 4000);
    return { stepup: true, stepup_left_s: this.remaining() };
  },
  render() {
    const on = this.available(), left = on ? this.remaining() : 0;
    const label = left ? `до ${this.untilText()}` : "";
    const btn = $("stepupBtn");
    if (btn) {
      btn.style.display = on ? "" : "none";
      const bl = btn.querySelector(".bl"); if (bl) bl.textContent = left ? " " + label : " Подтвердить пароль";
      btn.title = left ? `Повторный пароль действует ${label} (ещё ${Math.floor(left / 60)}:${String(left % 60).padStart(2, "0")}). Нажмите, чтобы продлить на 5 минут`
        : "Подтвердить пароль супер-админа на 5 минут: опасные действия (в том числе в «Лаборатории») пройдут без окна пароля";
    }
    const card = $("secStepup");
    if (card) card.hidden = State.you?.role === "dev_admin";
    if (card && card.dataset.sig !== label) {                // опрос каждые 1,5 с: перерисовка — только при смене состояния
      card.dataset.sig = label;
      card.innerHTML = `<div class="row wrap"><span class="badge ${left ? "ok" : ""}">${left ? "пароль подтверждён " + esc(label) : "не подтверждён"}</span><span class="grow"></span>
      <button class="btn sm" type="button" data-act="stepup">🔐 Подтвердить пароль (5 мин)</button></div>
      <div class="small muted" style="margin-top:6px;line-height:1.5">Опасные действия (Терминал, «Агент ПК», ключи и коды установки, исполнение в «Лаборатории») требуют пароля супер-админа, введённого за последние 5 минут. Окно пароля открывается само (и для запуска в «Лаборатории»); подтвердить заранее можно здесь или кнопкой 🔐 в шапке.</div>`;
      card.querySelector('[data-act="stepup"]').addEventListener("click", () => this.confirm().catch(() => {}));
    }
    clearTimeout(this.timer);
    if (left) this.timer = setTimeout(() => this.render(), Math.min(left, 30) * 1000);     // погаснуть вовремя и без опроса
  },
};

// ---------------------------------------------------------------------------
// Settings → Security
// ---------------------------------------------------------------------------
const Security = {
  data: null, audit: [],
  async render() {
    const box = $("s-security"); if (!box) return;
    if (!State.isSuperAdmin) { box.innerHTML = `<h2>Безопасность</h2><div class="tel-hint">Раздел доступен только супер-админу.${State.isAdmin ? " Администратор управляет узлами, моделями и настройками во вкладке «Админ»." : ""}</div>`; return; }
    const s = (State.settings || {}).security || {};
    const st = Auth.status || await Auth.refreshStatus() || {};
    box.innerHTML = `<h2>Безопасность</h2>
      <div class="desc">Защита от посторонних подключений и перехвата управления узлами.</div>
      <div class="sec-status" id="secStatus">${this.statusHtml(s, st)}</div>

      ${State.you && State.you.auth_enabled ? `<div class="card" style="margin-top:12px"><div class="card-h">🔐 Повторный пароль супер-админа</div><div class="card-b" id="secStepup"></div></div>` : ""}

      <div class="card halt-card" style="margin-top:12px"><div class="card-h">⛔ Kill-switch — остановить всё исполнение</div><div class="card-b" id="secHalt"></div></div>

      <div class="card" style="margin-top:12px"><div class="card-h">🔑 Доступ по паролю</div><div class="card-b grid-3">
        <div class="field"><label>Вход обязателен</label>${s.enabled ? '<span class="badge ok">включён всегда</span>' : `<div class="row wrap"><span class="badge warn">выключен до ${esc(fmtDate(((s.web || {}).login_enforce_at) || ""))}</span><button class="btn sm primary" type="button" onclick="LoginBanner.enforce()">Включить вход сейчас</button></div>`}<span class="hint">Bastion: вход больше не выключается. Без входа — только чаты, опасное — после входа владельца</span></div>
        <div class="field"><label>Сессия: простой / абсолютный срок, часов</label><div class="row"><input type="number" id="secIdle" min="1" max="720" value="${(s.web || {}).session_idle_h ?? 12}" style="width:70px" title="Без активности дольше — выход"><input type="number" id="secMaxH" min="1" max="720" value="${(s.web || {}).session_max_h ?? 168}" style="width:80px" title="Не дольше этого срока с момента входа"></div></div>
        <div class="field"><label>Блокировка IP: попыток / минут</label><div class="row"><input type="number" id="secFails" min="3" max="20" value="${s.lockout_fails ?? 8}" style="width:70px"><input type="number" id="secLockMin" min="1" max="1440" value="${s.lockout_minutes ?? 15}" style="width:80px"></div><span class="hint">Счётчики раздельные: вход, повторный пароль, коды узлов. Переживают перезапуск хаба</span></div>
        <div class="field"><label>Сменить пароль</label><select id="secPwWhich" onchange="Security.onPwWhichChange()">
            <option value="user">пользователя</option>
            <option value="admin">администратора</option>
            <option value="dev_admin">DevAdmin — все действия без подтверждений</option>
            <option value="super_admin">супер-админа${st.super_admin_password_set ? "" : " — свой пароль ещё не задан"}</option>
          </select></div>
        <div class="field"><label>Новый пароль</label><input type="password" id="secPwNew" autocomplete="new-password" placeholder="пусто = убрать пароль пользователя"></div>
        <div class="field"><label>Текущий пароль супер-админа</label><div class="row"><input type="password" id="secPwCur" autocomplete="current-password" class="grow"><button class="btn sm" onclick="Security.changePassword()">Сменить</button></div></div>
        <div class="field" style="grid-column: span 3"><span class="hint" id="secPwHint">Пароль администратора («оператора») никогда не открывает роль супер-админа: администратор управляет узлами и моделями, супер-админ (владелец) исполняет команды, видит все чаты и меняет безопасность.</span></div>
      </div></div>

      <div class="card" style="margin-top:12px"><div class="card-h">🌐 Сеть и транспорт</div><div class="card-b grid-3">
        <div class="field"><label>Откуда принимать подключения</label><select id="secRestrict"><option value="true" ${s.restrict_network !== false ? "selected" : ""}>только приватные сети (Tailscale/LAN/localhost)</option><option value="false" ${s.restrict_network === false ? "selected" : ""}>отовсюду</option></select></div>
        <div class="field"><label>Дополнительные сети (CIDR)</label><input type="text" id="secCidrs" class="mono" value="${esc((s.allow_cidrs || []).join(", "))}" placeholder="например 203.0.113.7/32"></div>
        <div class="field"><label>Слушать интерфейс</label><select id="secBind"><option value="0.0.0.0" ${s.bind === "0.0.0.0" || !s.bind ? "selected" : ""}>все интерфейсы</option><option value="tailscale" ${s.bind === "tailscale" ? "selected" : ""}>только Tailscale</option><option value="127.0.0.1" ${s.bind === "127.0.0.1" ? "selected" : ""}>только эта машина</option></select><span class="hint">Смена требует перезапуска хаба</span></div>
        <div class="field" style="grid-column: span 3"><label>TLS — шифрование канала браузер ↔ хаб</label>
          <div class="row wrap"><span class="badge ${s.tls?.enabled ? "ok" : "warn"}">${s.tls?.enabled ? "включён" : "выключен — браузер пишет «Не защищено»"}</span>
            <button class="btn sm primary" onclick="Security.tlsCert()">① Сертификат Tailscale (без предупреждений)</button>
            <button class="btn sm" onclick="Security.tlsSelfSigned()">② Самоподписанный (работает сразу)</button>
            ${s.tls?.cert ? `<button class="btn sm" onclick="Security.downloadCert()">⬇ Сертификат для устройств</button>` : ""}
            <button class="btn sm danger" onclick="Security.tlsOff()" ${s.tls?.enabled ? "" : "disabled"}>Выключить</button></div>
          <span class="hint">Внутри Tailscale трафик и так шифруется WireGuard, но браузер об этом не знает и помечает http как незащищённый. <b>①</b> даёт настоящий сертификат и чистый замок — требуется один раз включить HTTPS Certificates в админке тейлнета. <b>②</b> шифрует канал немедленно, но браузер будет предупреждать, пока сертификат не установлен на устройстве (кнопка «Сертификат для устройств»).</span>
          ${s.tls?.cert ? `<span class="hint mono">${esc(s.tls.cert)}</span>` : ""}</div>
      </div></div>

      <div class="card" style="margin-top:12px"><div class="card-h">🧬 Внутренний контур поверх Tailscale<span class="grow"></span><button class="btn sm" onclick="Security.loadShield(true)">↻</button></div><div class="card-b" id="secShield"><div class="muted small">загрузка…</div></div></div>

      <div class="card" style="margin-top:12px"><div class="card-h">🛡 Управление узлами</div><div class="card-b">
        <div class="row wrap"><div class="field grow"><label>Подпись команд узлам (HMAC-SHA256 + метка времени + nonce)</label>
          <select id="secSign"><option value="true" ${s.sign_agents !== false ? "selected" : ""}>включена</option><option value="false" ${s.sign_agents === false ? "selected" : ""}>выключена</option></select>
          <span class="hint">Агент выполняет команду, только если она подписана секретом кластера. Подмена тела запроса и повтор перехваченной команды отбиваются.</span></div>
          <div class="field"><label>Секрет кластера</label><span class="badge ${s.agent_secret_set ? "ok" : "err"}">${s.agent_secret_set ? "задан" : "не задан"}</span></div></div>
        <div class="row wrap" style="margin-top:8px"><button class="btn" onclick="Security.checkAgents()">🔍 Проверить каналы к узлам</button><button class="btn danger" onclick="Security.rotateSecret()">♻ Сменить секрет кластера</button></div>
        <div id="secAgents" style="margin-top:8px"></div>
      </div></div>

      <div class="card" style="margin-top:12px"><div class="card-h">🚫 Забаненные участники<span class="grow"></span><button class="btn sm" onclick="Security.loadBans()">↻</button></div><div class="card-b" id="secBans" style="padding:0"></div>
        <div class="card-b muted small">Бан ставится в чате: «Участники» → «Забанить». Забаненный не проходит дальше входа и теряет активные сессии.</div></div>
      <div class="card" style="margin-top:12px"><div class="card-h">👤 Активные сессии<span class="grow"></span><button class="btn sm" onclick="Security.loadSessions()">↻</button><button class="btn sm danger" onclick="Security.revokeAll()">Отозвать все, кроме моей</button></div><div class="card-b" id="secSessions" style="padding:0"></div></div>

      <div class="card" style="margin-top:12px"><div class="card-h">📜 Журнал безопасности<span class="grow"></span><button class="btn sm" onclick="Security.loadAudit()">↻</button></div><div class="card-b" id="secAudit" style="padding:0"></div></div>

      <div class="row" style="margin-top:12px"><button class="btn primary" onclick="Security.save()">💾 Сохранить настройки безопасности</button><button class="btn" onclick="Auth.logout()">Выйти из системы</button></div>`;
    Halt.renderCard(); Stepup.render();
    this.loadSessions(); this.loadBans(); this.loadAudit(); this.loadShield();
  },
  // Внутренний контур (docs/SHIELD.md): свой ЦС + mTLS 1.3 внутри WireGuard —
  // содержимое трафика не зависит от доверия к серверам Tailscale
  async loadShield(refresh) {
    const box = $("secShield"); if (!box) return;
    let r;
    try { r = await api("/api/security/shield", { action: "status", refresh: !!refresh }); }
    catch (e) { box.innerHTML = `<div class="muted small">${esc(e.message)}</div>`; return; }
    const s = r.shield || {}, ts = r.tailscale || {};
    const nodes = (s.nodes || []).filter(n => !n.local);
    const tsItems = (ts.checks || []).map(c => `<div class="sec-item ${c.ok === true ? "good" : c.ok === false ? "bad" : ""}"><span>${c.ok === true ? "✅" : c.ok === false ? "⚠️" : "❔"}</span><b>${esc(c.title)}</b><span class="small muted">${c.ok === true ? "" : esc(c.hint)}</span></div>`).join("");
    box.innerHTML = `
      <div class="row wrap"><span class="badge ${s.active && s.running ? "ok" : s.enabled ? "err" : "warn"}">${s.active && s.running ? "работает" : s.enabled ? "включён, но не запущен" : "выключен"}</span>
        ${s.active ? `<span class="badge ${s.strict ? "ok" : "warn"}">${s.strict ? "строгий режим" : "смешанный режим"}</span><span class="small muted">порт хаба ${s.port}, порт узлов ${s.node_port}</span>` : ""}
        <span class="grow"></span>
        ${s.enabled ? `<button class="btn sm" onclick="Security.shieldStrict(${!s.strict})">${s.strict ? "Выключить строгий режим" : "Строгий режим"}</button><button class="btn sm danger" onclick="Security.shieldDisable()">Выключить</button>`
                    : `<button class="btn sm primary" onclick="Security.shieldEnable()" ${s.openssl ? "" : "disabled"}>Включить контур</button>`}</div>
      ${s.error ? `<div class="tel-hint">❌ ${esc(s.error)}</div>` : ""}
      ${s.pin ? `<div class="field" style="margin-top:8px"><label>Отпечаток ЦС кластера (SHA-256) — сверять вне Tailscale</label><div class="mono small" style="word-break:break-all">${esc(s.pin_pretty)}</div><span class="hint">Коротко: <b class="mono">${esc(s.pin_short)}</b>. Он же в QR-коде спаривания. <a href="/shield/ca.crt" download="blackfox-cluster-ca.crt">⬇ Сертификат ЦС</a> — для браузеров на порту ${s.port} (ЦС ограничен адресами тейлнета/LAN и зоной .blackfox.internal: чужие сайты он «подтвердить» не может).</span></div>` : ""}
      ${s.active ? `<div style="margin-top:8px">${nodes.map(n => this.shieldNodeRow(n)).join("") || '<div class="muted small">удалённых узлов нет</div>'}</div>` : ""}
      <div class="small muted" style="margin-top:8px">Трафик хаб ↔ узлы и приложение → хаб шифруется второй раз TLS 1.3 ключами, которые знает только кластер. Подменённый Tailscale ключ WireGuard, выпущенный на имя хаба сертификат *.ts.net или перенаправленный адрес дают злоумышленнику только шифротекст. Строгий режим закрывает открытый порт для API извне и запрещает хабу открытый http к узлам.</div>
      ${ts.available ? `<div class="field" style="margin-top:10px"><label>Что клиент Tailscale на этом ПК может сам ${ts.version ? `(версия ${esc(ts.version)})` : ""}</label>${tsItems}</div>` : ""}
      ${s.enabled ? `<div class="row" style="margin-top:8px"><button class="btn ghost sm danger" onclick="Security.shieldReset()">♻ Перевыпустить ЦС кластера</button></div>` : ""}`;
  },
  // строка узла в карточке контура: узел без контура переводится командой хаба (Э6, /api/nodes/migrate) — без поездки к узлу
  shieldNodeRow(n) {
    const name = n.name || n.key;
    const migrating = n.v2 === "migrating";
    const note = n.shielded ? "mTLS · " + esc(n.identity) + (migrating ? " · перевод не завершён: узел ещё принимает общий секрет" : "")
      : "открытый http внутри WireGuard — переведите узел на контур кнопкой справа (узел должен быть в сети) или спарьте заново через 🔗 Подключение";
    const lan = n.route === "lan";
    const path = !n.shielded ? "" : lan ? ` · 🏠 домашняя сеть (${esc(n.host)})` : " · Tailscale";
    const move = !n.shielded || migrating || !n.v2 ? "" : lan
      ? `<button class="btn ghost sm" onclick="Security.nodeTailscale(${jsArg(n.key)}, ${jsArg(name)})">Вернуть на Tailscale</button>`
      : `<button class="btn ghost sm" onclick="Security.nodeLan(${jsArg(n.key)}, ${jsArg(name)})">В домашнюю сеть</button>`;
    const btns = move + (n.shielded
      ? (migrating ? `<button class="btn sm primary" onclick="Security.shieldFinalize(${jsArg(n.key)}, ${jsArg(name)})">Завершить перевод</button>` : "")
        + `<button class="btn ghost sm danger" onclick="Security.shieldRevoke(${jsArg(n.identity)})">Отозвать</button>`
      : `<button class="btn sm primary" onclick="Security.shieldMigrate(${jsArg(n.key)}, ${jsArg(name)})">Перевести на контур</button>`);
    return `<div class="sec-item ${n.shielded && !migrating ? "good" : "bad"}"><span>${n.shielded ? "🔐" : "⚠️"}</span><b>${esc(name)}</b><span class="small muted">${note}${path}</span>${btns}</div>`;
  },
  // путь к узлу: домашняя сеть этого ПК или Tailscale (action node_route); при неудаче хаб сам возвращает прежний
  async nodeRoute(node, via, ip) {
    UI.toast("Переключаю сеть узла — до минуты…", "ok", 8000);
    try {
      await api("/api/security/shield", { action: "node_route", node, via, ip });
      UI.toast(via === "lan" ? "Узел работает по домашней сети" : "Узел работает через Tailscale", "ok", 6000);
    } catch (e) { UI.toast("Сеть узла не изменена: " + esc(e.message), "err", 10000); }
    this.loadShield();
  },
  nodeLan(node, name) {
    UI.prompt(`Адрес «${name}» в домашней сети (закрепите его в роутере)`, "192.168.", ip => { this.nodeRoute(node, "lan", ip); });
  },
  nodeTailscale(node, name) {
    UI.confirm("Вернуть на Tailscale", `Хаб снова будет ходить к «${esc(name)}» через Tailscale, вход для узла из домашней сети закроется.`, () => { this.nodeRoute(node, "tailscale"); }, "Вернуть");
  },
  shieldMigrate(node, name) {
    UI.confirm("Перевести узел на контур", `Хаб выпустит для «${esc(name)}» одноразовый код и пошлёт узлу команду, подписанную общим секретом. Узел сам пройдёт зачисление по контуру (сверив отпечаток ЦС), получит свои ключи и сертификат и перезапустит агент — на минуту-две он пропадёт из сети. Общий секрет узел принимает до «Завершить перевод», так что при сбое хаб его по-прежнему видит. Одновременно переводится только один узел.`, async () => {
      try {
        const r = await api("/api/nodes/migrate", { node, action: "start" });
        UI.toast(esc(r.message || "Узел переводится на контур"), "ok", 8000);
      } catch (e) { UI.toast("Перевод не начат: " + esc(e.message), "err", 9000); }
      this.loadShield(); setTimeout(() => this.loadShield(), 30000);
    }, "Перевести");
  },
  shieldFinalize(node, name) {
    UI.confirm("Завершить перевод", `«${esc(name)}» перестанет принимать общий секрет кластера и будет слушаться только подписи своим ключом. Сначала убедитесь, что узел в сети и отвечает (телеметрия, модели). Вернуть старую схему — только переустановкой узла по коду.`, async () => {
      try {
        const r = await api("/api/nodes/migrate", { node, action: "finalize" });
        UI.toast(esc(r.message || "Перевод завершён"), "ok", 6000);
      } catch (e) { UI.toast("Не завершено: " + esc(e.message), "err", 9000); }
      this.loadShield();
    }, "Завершить");
  },
  async shieldEnable() {
    try { const r = await api("/api/security/shield", { action: "enable" }); UI.toast(r.note || "Контур включён", "ok", 6000); }
    catch (e) { UI.toast("Ошибка: " + esc(e.message), "err", 6000); }
    this.loadShield();
  },
  shieldDisable() {
    UI.confirm("Выключить контур", "Узлы с сертификатом контура держат открытый агент только на 127.0.0.1 — пока контур выключен, хаб до них не достучится. Выключить?", async () => {
      await api("/api/security/shield", { action: "disable" }); UI.toast("Контур выключен", "warn"); this.loadShield();
    }, "Выключить");
  },
  async shieldStrict(on) {
    const go = async () => { try { await api("/api/security/shield", { action: "strict", on }); UI.toast(on ? "Строгий режим включён" : "Строгий режим выключен", "ok"); } catch (e) { UI.toast("Ошибка: " + esc(e.message), "err"); } this.loadShield(); };
    if (!on) return go();
    UI.confirm("Строгий режим", "API хаба извне будет доступно только по порту контура: браузерам — после установки сертификата ЦС, приложению — после спаривания с отпечатком. С самой машины хаба доступ остаётся. Узлы без контура перестанут отвечать. Включить?", go, "Включить");
  },
  shieldRevoke(identity) {
    UI.confirm("Отозвать сертификат", `Узел ${esc(identity)} сразу потеряет доступ к хабу по контуру. Вернуть — только повторным спариванием.`, async () => {
      await api("/api/security/shield", { action: "revoke", identity }); UI.toast("Сертификат отозван", "ok"); this.loadShield();
    }, "Отозвать");
  },
  shieldReset() {
    UI.confirm("Перевыпустить ЦС", "Новый ЦС и новый отпечаток: ВСЕ узлы и приложения придётся спарить заново, а браузерам — поставить новый сертификат. Делайте это, если есть подозрение, что ключ ЦС скомпрометирован.", async () => {
      await api("/api/security/shield", { action: "reset_ca", confirm: "RESET" }); UI.toast("ЦС перевыпущен", "warn", 6000); this.loadShield();
    }, "Перевыпустить");
  },
  statusHtml(s, st) {
    const items = [
      [s.enabled, "Вход по паролю", s.enabled ? "включён" : "переходный срок: без входа — только чаты, вход включится сам " + fmtDate(((s.web || {}).login_enforce_at) || "")],
      [s.restrict_network !== false, "Сетевой фильтр", s.restrict_network !== false ? "только приватные сети" : "принимаются любые адреса"],
      [!!s.agent_secret_set && s.sign_agents !== false, "Подпись команд узлам", s.agent_secret_set ? (s.sign_agents !== false ? "включена" : "секрет есть, подпись выключена") : "секрет не задан"],
      [!!(s.tls && s.tls.enabled), "TLS браузер ↔ хаб", s.tls && s.tls.enabled ? "включён" : "выключен (в Tailscale трафик всё равно шифруется)"],
      [!!(s.shield && s.shield.enabled), "Внутренний контур", s.shield && s.shield.enabled ? (s.shield.strict ? "mTLS, строгий режим" : "mTLS, смешанный режим") : "выключен — содержимое трафика зависит только от WireGuard/Tailscale"],
      [s.bind !== "0.0.0.0" && !!s.bind, "Привязка порта", s.bind === "tailscale" ? "только Tailscale" : s.bind === "127.0.0.1" ? "только localhost" : "все интерфейсы"],
    ];
    return items.map(([good, name, detail]) => `<div class="sec-item ${good ? "good" : "bad"}"><span>${good ? "✅" : "⚠️"}</span><b>${esc(name)}</b><span class="muted small">${esc(detail)}</span></div>`).join("");
  },
  async save() {
    const body = {
      web: { session_idle_h: +$("secIdle").value || 12, session_max_h: +$("secMaxH").value || 168 },
      lockout_fails: +$("secFails").value || 8, lockout_minutes: +$("secLockMin").value || 15,
      restrict_network: $("secRestrict").value === "true", allow_cidrs: $("secCidrs").value,
      bind: $("secBind").value, sign_agents: $("secSign").value === "true",
    };
    try {
      const r = await api("/api/security/update", body);
      State.settings = r.settings; UI.toast("Настройки безопасности сохранены" + (r.restart_required ? " — привязка порта применится после перезапуска хаба" : ""), "ok", 5000);
      this.render();
    } catch (e) { UI.toast("Ошибка: " + esc(e.message), "err"); }
  },
  onPwWhichChange() {
    const which = $("secPwWhich").value;
    const inp = $("secPwNew"); if (inp) inp.placeholder = which === "user" ? "пусто = убрать пароль пользователя" : "новый пароль, от 8 символов";
    const hint = $("secPwHint"); if (!hint) return;
    hint.textContent = which === "dev_admin" ? "DevAdmin: полный доступ без повторного пароля и подтверждений инструментов. Задайте отдельный пароль; пустое значение отключит эту роль и отзовёт её сессии." : which === "super_admin"
      ? "Пароль супер-админа (владельца): исполнение команд, узлы, ключи, безопасность. Убрать нельзя, только сменить (сброс — bf-hub.exe --reset-auth на машине хаба). Смена закрывает сессии администраторов."
      : which === "admin"
        ? "Пароль администратора нельзя убрать (пусто — не сохранится)."
        : "Пусто — убрать пароль пользователя (вход останется только у администратора/супер-админа).";
  },
  async changePassword() {
    const which = $("secPwWhich").value, np = $("secPwNew").value, cur = $("secPwCur").value;
    if (!cur && State.you?.role !== "dev_admin") return UI.toast("Введите текущий пароль супер-админа", "warn");
    try {
      await api("/api/auth/password", { which, new_password: np, current_password: cur });
      $("secPwNew").value = ""; $("secPwCur").value = "";
      const label = { admin: "администратора", user: "пользователя", super_admin: "супер-админа", dev_admin: "DevAdmin" }[which] || which;
      UI.toast(`Пароль ${label} ${np ? "изменён" : "убран"}`, "ok");
      await Auth.refreshStatus(); this.render();
    } catch (e) { UI.toast("Ошибка: " + esc(e.message), "err", 5000); }
  },
  async loadSessions() {
    try {
      const r = await api("/api/auth/sessions", {});
      $("secSessions").innerHTML = `<table class="tbl"><thead><tr><th>Роль</th><th>Имя</th><th>IP</th><th>Устройство</th><th>Вход</th><th>Активность</th><th>Истекает</th><th></th></tr></thead><tbody>${
        (r.sessions || []).map(s => `<tr><td><span class="badge ${["admin", "super_admin", "dev_admin"].includes(s.role) ? "admin-badge" : ""}">${s.role}</span>${s.id === r.current ? ' <span class="small muted">(вы)</span>' : ""}</td><td>${esc(s.name || "—")}</td><td class="mono small">${esc(s.ip)}</td><td class="small ua">${esc(s.ua || "")}</td><td class="small">${fmtDate(s.created)}</td><td class="small">${fmtDate(s.last)}</td><td class="small">${s.expires_in_h} ч</td>
          <td>${s.id !== r.current ? `<button class="btn ghost sm danger" onclick="Security.revoke(${jsArg(s.id)})">Отозвать</button>` : ""}</td></tr>`).join("") || '<tr><td colspan="8" class="muted small">нет активных сессий</td></tr>'}</tbody></table>`;
    } catch (e) { $("secSessions").innerHTML = `<div class="muted small" style="padding:10px">${esc(e.message)}</div>`; }
  },
  async revoke(id) { await api("/api/auth/revoke", { id }); UI.toast("Сессия отозвана", "ok"); this.loadSessions(); },
  // Баны: мера модерации супер-админа — участник теряет доступ к API хаба
  async loadBans() {
    const box = $("secBans"); if (!box) return;
    try {
      const r = await api("/api/admin/bans", {});
      box.innerHTML = `<table class="tbl"><thead><tr><th>Участник</th><th>Причина</th><th>Когда</th><th></th></tr></thead><tbody>${
        (r.bans || []).map(b => `<tr><td>${esc(b.name || "—")}<div class="mono small muted">${esc(b.id)}</div></td><td>${esc(b.reason || "—")}</td><td class="small">${fmtDate(b.at)}</td>
          <td><button class="btn ghost sm" onclick="Security.unban(${jsArg(b.id)})">Разбанить</button></td></tr>`).join("") || '<tr><td colspan="4" class="muted small">забаненных нет</td></tr>'}</tbody></table>`;
    } catch (e) { box.innerHTML = `<div class="muted small" style="padding:10px">${esc(e.message)}</div>`; }
  },
  async unban(id) { await api("/api/admin/unban", { client_id: id }); UI.toast("Бан снят", "ok"); this.loadBans(); },
  revokeAll() { UI.confirm("Отозвать сессии", "Завершить все сессии, кроме текущей? Всем придётся войти заново.", async () => { await api("/api/auth/revoke", { all: true, keep_me: true }); UI.toast("Сессии отозваны", "ok"); this.loadSessions(); }, "Отозвать"); },
  async loadAudit() {
    try {
      const r = await api("/api/security/audit", { limit: 120 });
      const label = { login_ok: ["вход", "ok"], login_failed: ["неудачный вход", "err"], setup_complete: ["защита включена", "ok"], setup_denied: ["попытка настройки извне", "err"],
        logout: ["выход", ""], denied_admin_route: ["отказ: не администратор", "warn"], blocked_network: ["заблокирована сеть", "err"], session_revoked: ["сессия отозвана", ""],
        sessions_revoked_all: ["все сессии отозваны", ""], password_changed: ["смена пароля", "ok"], agent_secret_rotated: ["смена секрета кластера", "warn"],
        security_settings: ["изменены настройки", ""], tls_cert_issued: ["выпущен TLS-сертификат", "ok"], tls_settings: ["настройки TLS", ""], hub_start: ["запуск хаба", ""],
        user_banned: ["участник забанен", "warn"], user_unbanned: ["бан снят", "ok"], banned_request: ["запрос от забаненного", "warn"], login_banned: ["вход забаненного отклонён", "warn"], thread_supervised: ["супер-админ открыл чужой личный чат", "warn"], installer_served: ["выдан установщик агента", ""], installer_denied: ["отказ в установщике", "warn"], auth_reset_cli: ["сброс паролей из консоли", "warn"],
        shield_enabled: ["контур включён", "ok"], shield_disabled: ["контур выключен", "warn"], shield_start: ["контур запущен", ""], shield_strict: ["строгий режим контура", ""],
        shield_issued: ["выдан сертификат контура", "ok"], shield_issue_failed: ["сбой выпуска сертификата", "err"], shield_revoked: ["сертификат контура отозван", "warn"],
        shield_ca_reset: ["ЦС контура перевыпущен", "warn"], shield_strict_block: ["строгий режим: отказ по открытому порту", "warn"],
        killswitch_on: ["kill-switch включён", "err"], killswitch_off: ["kill-switch снят", "ok"], killswitch_task_stopped: ["задача остановлена kill-switch", "warn"],
        danger_exec: ["опасное исполнение", "warn"], node_disabled_quick: ["узел выключен из тоста", "warn"] };
      $("secAudit").innerHTML = `<table class="tbl"><thead><tr><th>Время</th><th>Событие</th><th>IP</th><th>Роль</th><th>Детали</th></tr></thead><tbody>${
        (r.events || []).map(e => { const [txt, cls] = label[e.event] || [e.event, ""]; return `<tr><td class="mono small">${fmtDate(e.ts)}</td><td><span class="badge ${cls}">${esc(txt)}</span></td><td class="mono small">${esc(e.ip || "—")}</td><td class="small">${esc(e.role || "")}</td><td class="small muted">${esc((e.detail || "").slice(0, 90))}</td></tr>`; }).join("") || '<tr><td colspan="5" class="muted small">пусто</td></tr>'}</tbody></table>`;
    } catch (e) { $("secAudit").innerHTML = `<div class="muted small" style="padding:10px">${esc(e.message)}</div>`; }
  },
  async checkAgents() {
    $("secAgents").innerHTML = '<div class="active-banner"><div class="spinner"></div>Проверяю каналы управления…</div>';
    try {
      const r = await api("/api/security/agent_check", {});
      $("secAgents").innerHTML = Object.entries(r.nodes || {}).map(([k, v]) => {
        const n = State.nodes[k] || {};
        const bad = v.unsigned_accepted === true;
        return `<div class="sec-item ${v.ok && !bad ? "good" : bad ? "bad" : ""}"><span>${v.ok && !bad ? "✅" : bad ? "🚨" : "⚠️"}</span><b>${n.avatar || ""} ${esc(n.name || k)}</b><span class="small muted">${esc(v.detail)}</span></div>`;
      }).join("") + (r.secret_set ? "" : '<div class="tel-hint">Секрет кластера не задан — команды узлам не подписываются.</div>');
    } catch (e) { $("secAgents").innerHTML = `<div class="tel-hint">${esc(e.message)}</div>`; }
  },
  rotateSecret() {
    UI.confirm("Сменить секрет кластера", "Будет создан новый секрет. Агенты со старым секретом перестанут принимать команды, пока их не переустановят. Продолжить?", async () => {
      const r = await api("/api/security/agent_secret", {});
      UI.info("Новый секрет кластера", `<div class="small">Секрет показан один раз и уже сохранён на хабе. Переустановите агент на каждом удалённом узле — команда сама подставит новый секрет:</div>
        <div class="agent-cmds"><div class="agent-cmd"><span class="os">Windows</span><code id="rsw">${esc(r.install_win)}</code><button class="btn sm" onclick="Agent.copy('rsw',this)">📋</button></div>
        <div class="agent-cmd"><span class="os">macOS / Linux</span><code id="rsu">${esc(r.install_unix)}</code><button class="btn sm" onclick="Agent.copy('rsu',this)">📋</button></div></div>
        <div class="field" style="margin-top:8px"><label>Секрет (если ставите агент вручную: <code>--secret &lt;секрет&gt;</code>)</label><div class="agent-cmd"><code id="rss">${esc(r.secret)}</code><button class="btn sm" onclick="Agent.copy('rss',this)">📋</button></div></div>`, true);
      this.render();
    }, "Сменить");
  },
  async tlsCert() {
    UI.info("TLS", '<div class="active-banner"><div class="spinner"></div>Запрашиваю сертификат у Tailscale…</div>');
    try {
      const r = await api("/api/security/tls", { action: "tailscale_cert" });
      $("modalBody").innerHTML = `<div class="small">✅ Сертификат получен для <b class="mono">${esc(r.dns_name)}</b>.<br>Файл: <span class="mono">${esc(r.cert)}</span><br><br>Перезапустите хаб, после чего интерфейс будет доступен по адресу:<br><b class="mono">${esc(r.url)}</b></div>`;
      const st = await api("/api/settings"); State.settings = st.settings; this.render();
    } catch (e) {
      $("modalBody").innerHTML = `<div class="tel-hint">❌ ${esc(e.message)}<br><br>
        <b>Что сделать:</b> откройте <a href="https://login.tailscale.com/admin/dns" target="_blank" rel="noopener">login.tailscale.com/admin/dns</a> →
        раздел <b>HTTPS Certificates</b> → <b>Enable HTTPS</b>. Затем вернитесь и нажмите кнопку ① ещё раз — сертификат будет настоящим, без предупреждений браузера.<br><br>
        Не хотите включать — нажмите ② «Самоподписанный»: канал зашифруется сразу.</div>
        <div class="row" style="margin-top:8px"><button class="btn" onclick="Security.tlsSelfSigned()">② Создать самоподписанный</button></div>`;
    }
  },
  async tlsSelfSigned() {
    UI.info("TLS", '<div class="active-banner"><div class="spinner"></div>Создаю самоподписанный сертификат…</div>');
    try {
      const r = await api("/api/security/tls", { action: "self_signed" });
      const i = r.info || {};
      $("modalBody").innerHTML = `<div class="small">✅ Сертификат создан и включён. <b>Перезапустите хаб</b>, после чего интерфейс будет доступен по https:</div>
        <div class="agent-cmds">${(r.urls || []).map((u, n) => `<div class="agent-cmd"><span class="os">адрес ${n + 1}</span><code id="tu${n}">${esc(u)}</code><button class="btn sm" onclick="Agent.copy('tu${n}',this)">📋</button></div>`).join("")}</div>
        <div class="small muted" style="margin-top:8px">Сертификат выписан на: <span class="mono">${esc((i.dns || []).join(", "))}</span><br>и адреса: <span class="mono">${esc((i.ips || []).join(", "))}</span><br>Отпечаток SHA-256: <span class="mono" style="word-break:break-all">${esc(i.fingerprint || "")}</span></div>
        <div class="tel-hint" style="margin-top:10px"><b>Браузер всё равно предупредит</b> — сертификат подписан вами, а не публичным центром. Два способа убрать предупреждение:<br>
          • <b>Надёжно:</b> включить HTTPS Certificates в <a href="https://login.tailscale.com/admin/dns" target="_blank" rel="noopener">админке Tailscale</a> и нажать кнопку ① — сертификат станет настоящим.<br>
          • <b>Быстро:</b> скачать сертификат кнопкой ниже и добавить его в доверенные на каждом устройстве:<br>
          &nbsp;&nbsp;— Windows: двойной клик → «Установить сертификат» → «Локальный компьютер» → «Доверенные корневые центры сертификации»<br>
          &nbsp;&nbsp;— macOS: двойной клик → Связка ключей → найти сертификат → «Всегда доверять»<br>
          &nbsp;&nbsp;— Android/iOS: открыть файл и подтвердить установку профиля</div>
        <div class="row" style="margin-top:8px"><button class="btn" onclick="Security.downloadCert()">⬇ Скачать сертификат</button></div>`;
      const st = await api("/api/settings"); State.settings = st.settings; this.render();
    } catch (e) { $("modalBody").innerHTML = `<div class="tel-hint">❌ ${esc(e.message)}</div>`; }
  },
  async downloadCert() {
    try {
      const r = await api("/api/security/tls", { action: "download_cert" });
      const blob = new Blob([r.pem], { type: "application/x-pem-file" });
      const a = document.createElement("a"); a.href = URL.createObjectURL(blob); a.download = r.filename || "blackfox-hub.crt"; a.click();
      UI.toast("Сертификат скачан — установите его в доверенные на устройстве", "ok", 5000);
    } catch (e) { UI.toast("Ошибка: " + esc(e.message), "err"); }
  },
  async tlsOff() { await api("/api/security/tls", { action: "set", enabled: false, cert: "", key: "" }); UI.toast("TLS выключен — перезапустите хаб", "warn"); const st = await api("/api/settings"); State.settings = st.settings; this.render(); },
};
