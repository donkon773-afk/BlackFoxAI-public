"use strict";
// Вкладка существующих машин. Ввод и любые изменения — с повторным паролем.
const Machines = {
  root: null, rows: [], selected: "", snapshots: [], viewer: null, timer: 0,
  active: false, busy: false, error: "", frameError: "",
  isAllowed() { return Live.isSuperAdmin(); },
  async call(action, body = {}) {
    const res = await Live.call(action, body, "Подтвердите управление машиной паролем супер-админа");
    if (!res || res.ok === false || res.error) throw new Error(res && (res.message || res.error) || "Машина не ответила");
    return res;
  },
  async open() {
    if (this.viewer) this.viewer.pause();
    this.viewer = null; this.selected = "";
    this.active = true;
    this.root = document.getElementById("machinesRoot");
    if (!this.root) return;
    if (!this.root.dataset.vmBound) {
      this.root.dataset.vmBound = "1";
      this.root.addEventListener("click", e => this.click(e));
    }
    this.render();
    if (!this.isAllowed()) return;
    await this.refresh();
    this.resume();
  },
  leave() {
    this.active = false;
    clearTimeout(this.timer); this.timer = 0;
    if (this.viewer) this.viewer.pause();
  },
  resume() {
    clearTimeout(this.timer); this.timer = 0;
    if (!this.active || document.hidden || !this.isAllowed()) return;
    const row = this.rows.find(r => r.id === this.selected);
    if (this.viewer && row && ["running", "paused"].includes(row.state)) this.viewer.resume();
    this.timer = setTimeout(async () => { await this.refresh(); this.resume(); }, 5000);
  },
  async refresh() {
    try {
      const res = await this.call("vm_list");
      this.rows = res.machines || [];
      this.error = "";
      if (this.root) {
        const cards = this.root.querySelector("[data-vm-cards]");
        if (cards) cards.innerHTML = this.cards();
        this.showError();
      }
      const row = this.rows.find(r => r.id === this.selected);
      if (this.viewer && (!row || !["running", "paused"].includes(row.state))) this.viewer.pause();
    } catch (err) { this.error = err.message; this.showError(); }
  },
  showError() {
    const box = this.root && this.root.querySelector("[data-vm-error]");
    if (box) box.textContent = this.error;
  },
  cards() {
    const E = lvEsc;
    if (!this.rows.length) return "<p>Машин пока нет. Создайте машину на хабе, затем обновите список.</p>";
    return this.rows.map(row => {
      const buttons = [];
      const add = (act, text) => buttons.push(`<button type="button" data-vm-act="${act}" data-id="${E(row.id)}" ${this.busy ? "disabled" : ""}>${text}</button>`);
      if (!row.protected && row.state !== "inaccessible") {
        if (["poweroff", "saved", "aborted"].includes(row.state)) add("vm_start", "Запустить");
        if (row.state === "running") add("vm_pause", "Пауза");
        if (row.state === "paused") add("vm_resume", "Продолжить");
        if (["running", "paused"].includes(row.state)) {
          add("screen", "Экран"); add("vm_save", "Сохранить состояние");
          if (row.state === "running") add("vm_poweroff", "Выключить штатно");
          add("force", "Выключить принудительно");
        }
        add("snapshots", "Снимки"); add("vm_snapshot_take", "Создать снимок");
        if (!row.tablet && ["poweroff", "aborted"].includes(row.state)) add("vm_mouse_tablet", "Включить точную мышь");
      }
      return `<article class="vm-card"><h3>${E(row.name)}</h3>
        <p>${E(row.state_title)} · ОЗУ: ${E(row.ram_mb)} МБ · Ядра: ${E(row.cpus)}</p>
        ${(row.warnings || []).map(w => `<p class="vm-warning">${E(w)}</p>`).join("")}
        ${row.protected ? "<p>Песочница Dev AI управляется отдельно, после проверки изоляции.</p>" : ""}
        <div class="vm-buttons">${buttons.join("")}</div></article>`;
    }).join("");
  },
  render() {
    if (!this.root) return;
    if (!this.isAllowed()) {
      this.root.innerHTML = "<p>Машины доступны только вошедшему супер-админу.</p>"; return;
    }
    this.root.innerHTML = `<div class="vm-heading"><h2>🖧 Машины</h2><button type="button" data-vm-act="refresh">Обновить список</button></div>
      <p>Изменения требуют повторного пароля. Выключатель безопасности и режим «Игра» сохраняют состояние запущенных машин.</p>
      <p class="vm-error" role="alert" data-vm-error></p><div class="vm-cards" data-vm-cards>${this.cards()}</div>
      <section data-vm-detail></section><details><summary>О машинах</summary>
      <p>виртуализация: VirtualBox 7.2, GPL-3.0</p>
      <p>Экран передаётся кадрами, мышь и клавиатура работают прямо на нём; звук не передаётся.
      «Точная мышь» (USB-планшет) включается у выключенной машины; без неё курсор управляется смещениями.
      Команды в госте требуют работающих гостевых дополнений (Guest Additions).</p></details>`;
    this.showError();
  },
  async select(id, screen) {
    if (this.viewer) { this.viewer.pause(); if (this.viewer.input) this.viewer.input.unbind(); }
    this.viewer = null; this.selected = id; this.frameError = "";
    const detail = this.root.querySelector("[data-vm-detail]");
    if (!detail) return;
    const row = this.rows.find(r => r.id === id);
    if (!row) return;
    if (!screen) {
      const res = await this.call("vm_snapshots", {id});
      this.snapshots = res.snapshots || [];
      detail.innerHTML = `<h3>Снимки: ${lvEsc(row.name)}</h3>` + (this.snapshots.length ? this.snapshots.map(s =>
        `<p>${lvEsc(s.name)}${s.current ? " · текущий" : ""}
        <button type="button" data-vm-act="vm_snapshot_restore" data-id="${lvEsc(id)}" data-snapshot="${lvEsc(s.id)}">Откатить</button>
        <button type="button" data-vm-act="vm_snapshot_delete" data-id="${lvEsc(id)}" data-snapshot="${lvEsc(s.id)}">Удалить снимок</button></p>`).join("") : "<p>Снимков нет.</p>");
      return;
    }
    const tabletHint = row.tablet ? "" : `<p class="vm-warning">У машины обычная (не «точная») мышь: курсор в ней может не совпадать с вашим. Выключите машину полностью и нажмите «Включить точную мышь» в её карточке.</p>`;
    detail.innerHTML = `<h3>Экран: ${lvEsc(row.name)}</h3>${tabletHint}<p data-vm-frame-error role="alert"></p>
      <p class="vm-note">Щёлкните по экрану и печатайте: клавиши идут прямо в машину, раскладку выбирает она сама. На телефоне: касание — щелчок, долгое касание — правая кнопка.</p>
      <div class="vm-screen" data-vm-screen tabindex="0" aria-label="Прямой экран машины"><img class="vm-screen-img" data-vm-img alt="Экран машины" draggable="false"></div>
      <p class="vm-note" data-vm-status></p>
      <div class="vm-buttons">
      <button type="button" data-vm-act="fullscreen">⛶ На весь экран</button>
      <label>Ввод с экранной клавиатуры <input data-vm-text maxlength="200" autocomplete="off" autocapitalize="off" spellcheck="false"></label>
      ${[["Enter","Ввод"],["Tab","Табуляция"],["Escape","Esc"],["Backspace","Стереть"],["MetaLeft","⊞ Пуск"],["F2","F2"],["F8","F8"],["F12","F12"]].map(([k,t]) =>
        `<button type="button" data-vm-act="key" data-key="${k}">${t}</button>`).join("")}
      <button type="button" data-vm-act="cad">Ctrl + Alt + Del</button></div>
      <details><summary>Команда в госте</summary><p>Нужны гостевые дополнения. Путь и аргументы относятся к гостю.</p>
      <label>Программа <input data-vm-exe placeholder="/bin/ls" autocomplete="off"></label>
      <label>Аргументы, по одному на строку <textarea data-vm-args></textarea></label>
      <label>Пользователь гостя <input data-vm-user autocomplete="off"></label>
      <label>Пароль гостя <input data-vm-password type="password" autocomplete="off"></label>
      <label><input data-vm-share type="checkbox">Разрешить командам модели использовать эти данные 5 минут в этой сессии</label>
      <p>Для работы модели с гостем выполните здесь команду с этим разрешением. Пароль остаётся в хабе, каждое действие модели подтверждается.</p>
      <button type="button" data-vm-act="exec">Выполнить в госте</button><pre data-vm-output></pre></details>`;
    this.viewer = this.createViewer(id, detail);
    if (this.active && !document.hidden) this.viewer.resume();
  },

  // Непрерывный поток кадров: следующий запрашивается, как только пришёл предыдущий; без изменений — реже.
  createViewer(id, detail) {
    const img = detail.querySelector("[data-vm-img]"), view = detail.querySelector("[data-vm-screen]");
    const status = detail.querySelector("[data-vm-status]"), box = detail.querySelector("[data-vm-frame-error]");
    const keyboard = detail.querySelector("[data-vm-text]");
    const v = { paused: true, timer: 0, since: "", delay: 40, w: 800, h: 600, absolute: false, busy: false, closed: false };
    const say = (node, text) => { if (node && node.textContent !== text) node.textContent = text; };
    v.tick = async () => {
      clearTimeout(v.timer); v.timer = 0;
      if (v.paused || v.busy || v.closed) return;
      v.busy = true;
      try {
        const res = await this.call("vm_console", { id, since: v.since });
        v.w = res.w; v.h = res.h; v.absolute = res.absolute;
        if (res.changed && res.png_b64) { v.since = res.seq; if (img) img.src = "data:image/png;base64," + res.png_b64; }
        v.delay = res.changed ? 40 : Math.min(500, Math.round(v.delay * 1.5));
        say(box, "");
        say(status, `${res.w}×${res.h} · ${res.absolute ? "точная мышь" : "мышь смещениями (щёлкните по экрану, Esc отпускает курсор)"}`);
      } catch (err) { say(box, err.message); v.delay = 2000; }
      v.busy = false;
      if (!v.paused && !v.closed) v.timer = setTimeout(v.tick, v.delay);
    };
    v.pause = () => { v.paused = true; clearTimeout(v.timer); v.timer = 0; };
    v.resume = () => { if (v.closed || !v.paused) return; v.paused = false; v.since = ""; v.tick(); };
    v.send = async events => {
      const body = this.vmEvents(events, v.absolute);
      if (!body.length) return;
      await this.call("vm_console_input", { id, events: body });
      v.delay = 40; if (!v.busy) v.tick();
    };
    if (typeof ScreenInput !== "undefined" && view && view.addEventListener) {
      v.input = ScreenInput.create({
        surface: e => (e.target && e.target.closest && e.target.closest("[data-vm-screen]") ? img : null),
        keyboard: e => e.target === view,
        size: () => ({ w: v.w, h: v.h }),
        hover: () => v.absolute,
        relative: () => !v.absolute,
        emit: v.send,
        onError: err => say(box, err.message),
      }).bind(view);
    }
    if (keyboard && keyboard.addEventListener) {
      keyboard.addEventListener("input", () => {
        const text = keyboard.value; keyboard.value = "";
        if (text && v.input) v.input.queue.push({ t: "text", text });
      });
      keyboard.addEventListener("keydown", e => {
        if (!["Enter", "Backspace", "Tab"].includes(e.key) || !v.input) return;
        e.preventDefault();
        v.input.queue.push({ t: "key", code: e.key, down: true }, { t: "key", code: e.key, down: false });
      });
    }
    return v;
  },

  // Нейтральные события экрана → события консоли машины.
  vmEvents(events, absolute) {
    const out = [];
    for (const e of events) {
      if (["down", "up", "move", "wheel"].includes(e.t)) {
        const wheel = e.t === "wheel" ? e.dir : 0;
        if (absolute) out.push({ type: "mouse", x: e.x, y: e.y, buttons: e.buttons, wheel });
        else out.push({ type: "relative", dx: e.dx || 0, dy: e.dy || 0, buttons: e.buttons, wheel });
      } else if (e.t === "key" && e.code) {
        out.push({ type: "key", code: e.code, down: e.down });
      } else if (e.t === "text") {
        out.push({ type: "text", text: e.text });
      } else if (e.t === "release") {
        out.push({ type: "release" });
      }
    }
    return out;
  },

  async press(codes) {
    if (!this.viewer || !this.viewer.input) return;
    await this.viewer.input.queue.push(...codes.map(code => ({ t: "key", code, down: true })),
      ...codes.slice().reverse().map(code => ({ t: "key", code, down: false })));
  },

  async click(event) {
    const button = event.target.closest("[data-vm-act]");
    if (!button || this.busy) return;
    let action = button.dataset.vmAct;
    const id = button.dataset.id || this.selected;
    const body = {id};
    this.busy = true; this.error = "";
    try {
      if (action === "refresh") return await this.refresh();
      if (action === "screen" || action === "snapshots") return await this.select(id, action === "screen");
      if (action === "vm_snapshot_take") {
        const name = window.prompt("Имя нового снимка"); if (!name) return; body.name = name;
      }
      if (["vm_snapshot_restore", "vm_snapshot_delete"].includes(action)) {
        if (!window.confirm(action === "vm_snapshot_restore" ? "Откатить машину? Изменения после снимка будут потеряны. Машина должна быть выключена или сохранена." : "Удалить этот снимок?")) return;
        body.snapshot = button.dataset.snapshot;
      }
      if (action === "force") {
        if (!window.confirm("Выключить принудительно? Несохранённые данные могут быть потеряны.")) return;
        action = "vm_poweroff"; body.force = true;
      }
      if (action === "key") return await this.press([button.dataset.key]);
      if (action === "cad") return await this.press(["ControlLeft", "AltLeft", "Delete"]);
      if (action === "fullscreen") {
        const view = this.root.querySelector("[data-vm-screen]");
        if (view && view.requestFullscreen) { await view.requestFullscreen(); view.focus(); }
        return;
      }
      const value = selector => this.root.querySelector(selector).value;
      if (action === "exec") {
        action = "vm_exec"; body.exe = value("[data-vm-exe]"); body.username = value("[data-vm-user]");
        body.guest_password = value("[data-vm-password]");
        body.share_credentials = this.root.querySelector("[data-vm-share]").checked;
        body.args = value("[data-vm-args]").split("\n"); if (body.args.length === 1 && !body.args[0]) body.args = [];
        this.root.querySelector("[data-vm-password]").value = "";
      }
      const res = await this.call(action, body);
      if (res.output !== undefined) this.root.querySelector("[data-vm-output]").textContent = res.output;
      await this.refresh();
      if (res.note) this.error = res.note;
      if (["vm_snapshot_restore", "vm_snapshot_delete", "vm_snapshot_take"].includes(action)) await this.select(id, false);
    } catch (err) { this.error = err.message; }
    finally { this.busy = false; this.showError(); }
  },
};
globalThis.Machines = Machines;

function installMachinesTab() {
  if (typeof UI === "undefined" || !UI.showTab || !document.querySelector) return;
  const anchor = document.querySelector('.tab[data-tab="live"]');
  const liveView = document.getElementById("view-live");
  if (!anchor || !liveView || document.getElementById("view-machines")) return;
  const button = document.createElement("button");
  button.className = "tab"; button.dataset.tab = "machines"; button.type = "button";
  button.textContent = "🖧 Машины"; button.title = "Состояние, экран и снимки машин хаба";
  button.addEventListener("click", () => UI.showTab("machines")); anchor.after(button);
  const section = document.createElement("section"); section.className = "view"; section.id = "view-machines";
  section.setAttribute("aria-label", "Машины"); section.innerHTML = '<div class="scroll vm-page" id="machinesRoot"></div>';
  liveView.after(section);
  if (typeof Shell !== "undefined" && Shell.TITLES) Shell.TITLES.machines = ["Машины", "экран · состояние · снимки"];
  const previous = UI.showTab.bind(UI);
  UI.showTab = function(name, silent) {
    if (this.tab === "machines" && name !== "machines") Machines.leave();
    const result = previous(name, silent);
    if (name === "machines") Machines.open();
    return result;
  };
  document.addEventListener("visibilitychange", () => {
    if (document.hidden) { clearTimeout(Machines.timer); if (Machines.viewer) Machines.viewer.pause(); }
    else Machines.resume();
  });
  if (location.hash === "#machines") UI.showTab("machines", true);
}
if (typeof document !== "undefined") {
  if (document.readyState === "loading") document.addEventListener("DOMContentLoaded", installMachinesTab);
  else installMachinesTab();
}
