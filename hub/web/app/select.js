"use strict";
// ---------------------------------------------------------------------------
// «Чат ИИ» → выбор нескольких чатов (26.11.2026): отметить ненужные в списке и удалить разом.
// Сервер не менялся: удаление идёт тем же действием chat_delete по одному (права и владельца проверяет хаб).
// В режиме выбора у строки data-pick вместо data-chat — открытие, перетаскивание и переименование не срабатывают.
// ---------------------------------------------------------------------------
const ChatPick = {
  on: false, ids: new Set(), last: "", busy: false, progress: "",

  init() {
    $("clSelBar").onclick = e => { const b = e.target.closest("[data-sel]"); if (b && !b.disabled) this[b.dataset.sel](); };
    $("clChats").addEventListener("keydown", e => {
      const row = this.on && e.target.closest("[data-pick]");
      if (row && (e.key === " " || e.key === "Enter")) { e.preventDefault(); this.toggle(row.dataset.pick, e.shiftKey); }
    });
    document.addEventListener("keydown", e => { if (e.key === "Escape" && this.on && !this.busy && !$("modal").classList.contains("open")) this.stop(); });
    this.renderBar();
  },
  start() { this.on = true; this.ids.clear(); this.last = ""; CL.renderChats(); },
  stop() { this.on = false; this.ids.clear(); this.last = ""; CL.renderChats(); },

  // щелчок по списку в режиме выбора; true — обработан здесь
  click(e) {
    if (!this.on) return false;
    const row = e.target.closest("[data-pick]");
    if (!row) return false;                     // папку проекта по-прежнему можно раскрыть
    this.toggle(row.dataset.pick, e.shiftKey);
    return true;
  },
  rows() { return [...$("clChats").querySelectorAll("[data-pick]")]; },
  free() { return this.rows().filter(r => r.getAttribute("aria-disabled") !== "true").map(r => r.dataset.pick); },
  toggle(id, range) {
    const free = this.free();
    if (this.busy || !free.includes(id)) return;
    const add = !this.ids.has(id), from = free.indexOf(this.last), to = free.indexOf(id);
    // Shift — всё от прошлой отмеченной строки до этой
    const span = range && from >= 0 ? free.slice(Math.min(from, to), Math.max(from, to) + 1) : [id];
    for (const x of span) add ? this.ids.add(x) : this.ids.delete(x);
    this.last = id;
    this.mark();
  },
  all() { for (const id of this.free()) this.ids.add(id); this.mark(); },
  none() { this.ids.clear(); this.mark(); },

  mark() {
    for (const row of this.rows()) {
      const sel = this.ids.has(row.dataset.pick);
      row.classList.toggle("picked", sel);
      row.setAttribute("aria-checked", String(sel));
    }
    this.renderBar();
  },
  // вызывается после каждой отрисовки списка (CL.renderChats)
  decorate() {
    if (this.on) {
      const run = (CL.data && CL.data.running) || {};
      for (const row of $("clChats").querySelectorAll("[data-chat]")) {
        const id = row.dataset.chat;
        row.removeAttribute("data-chat"); row.removeAttribute("draggable");
        row.dataset.pick = id;
        row.setAttribute("role", "checkbox");
        if (id in run) { row.setAttribute("aria-disabled", "true"); row.title = "Модель ещё работает: сначала остановите чат"; this.ids.delete(id); }
        const del = row.querySelector(".del"); if (del) del.remove();
        row.insertAdjacentHTML("afterbegin", '<span class="cl-check" aria-hidden="true"></span>');
      }
      this.mark();
    } else this.renderBar();
  },
  renderBar() {
    const bar = $("clSelBar"), n = this.ids.size, off = this.busy ? " disabled" : "";
    const has = !!(CL.data && CL.data.chats && CL.data.chats.length);
    const html = !this.on ? (has ? '<button type="button" class="cl-selbtn" data-sel="start">☑ Выбрать несколько</button>' : "")
      : `<span class="cl-selcount" aria-live="polite">${this.busy ? esc(this.progress) : "Отмечено: " + n}</span>
        <button type="button" class="cl-selbtn" data-sel="all"${off} title="Отметить всё, что сейчас видно в списке">Все</button>
        <button type="button" class="cl-selbtn" data-sel="none"${n && !this.busy ? "" : " disabled"}>Снять</button>
        <button type="button" class="cl-selbtn danger" data-sel="remove"${n && !this.busy ? "" : " disabled"}>Удалить</button>
        <button type="button" class="cl-selbtn" data-sel="stop"${off}>Готово</button>`;
    // список перерисовывается при каждом опросе: кнопки не пересоздаём без нужды, чтобы щелчок не пропадал
    if (html !== this.barHtml) { bar.innerHTML = html; this.barHtml = html; }
  },

  title(id) {
    const row = CL.data.chats.find(c => c.id === id) || (CL.found || []).find(r => r.chat_id === id);
    return (row && row.title) || "Новый чат";
  },
  remove() {
    const ids = [...this.ids];
    if (!ids.length || this.busy) return;
    const shown = ids.slice(0, 10).map(id => `<li>${esc(this.title(id).slice(0, 80))}</li>`).join("");
    const more = ids.length > 10 ? `<p class="small">и ещё ${ids.length - 10}</p>` : "";
    UI.confirm("Удалить чаты: " + ids.length + "?", `<p>Чаты и их артефакты будут удалены без возможности восстановления.</p><ul class="cl-sellist">${shown}</ul>${more}`,
      () => { CL.try(() => this.run(ids)); }, "Удалить");
  },
  async run(ids) {
    if (this.busy) return;
    this.busy = true;
    // открытый чат — последним и без опроса: иначе опрос успеет получить 404 посреди удаления
    const open = CL.chat && CL.chat.id, hasOpen = ids.includes(open);
    if (hasOpen) { ids = [...ids.filter(id => id !== open), open]; CL.stopPoll(); }
    const gone = new Set(), failed = [];
    try {
      for (let i = 0; i < ids.length; i++) {
        this.progress = `Удаляю ${i + 1} из ${ids.length}…`; this.renderBar();
        try { await CL.act("chat_delete", { id: ids[i] }); gone.add(ids[i]); }
        catch (e) {
          if (e.status === 404) gone.add(ids[i]);               // уже удалён в другой вкладке или с другого устройства
          else failed.push(e.message || String(e));
        }
      }
    } finally { this.busy = false; }
    for (const id of gone) this.ids.delete(id);
    CL.data.chats = CL.data.chats.filter(c => !gone.has(c.id));
    if (CL.found) CL.found = CL.found.filter(r => !gone.has(r.chat_id));
    // хаб отдаёт 300 свежих чатов: после чистки в список поднимаются более старые
    try { const fresh = await CL.act("bootstrap"); CL.data.chats = fresh.chats; CL.data.running = fresh.running; } catch (e) {}
    if (!failed.length) { this.on = false; this.ids.clear(); }
    if (CL.chat && gone.has(CL.chat.id)) CL.blank();
    else { CL.renderChats(); if (hasOpen && CL.chat) CL.poll(); }
    if (failed.length) CL.toast(`Удалено ${gone.size}, не удалось ${failed.length}: ${failed[0]}`, "err");
    else CL.toast("Удалено чатов: " + gone.size, "ok");
  },
};
