"use strict";

class ParallelWork {
  constructor(el, act, report, ensureChat) {
    this.el = el;
    this.act = act;
    this.report = report;
    this.ensureChat = ensureChat;
    this.codes = new Map();
    this.cards = new Map();
    this.signature = "";
  }

  render(active, chat, rows, role, running, states = {}) {
    this.el.hidden = !active;
    if (!active) return;
    const id = chat?.id || "";
    const signature = JSON.stringify([id, role, rows.map(row => [row.id, row.engine, row.model, row.name])]);
    if (signature !== this.signature) {
      const previous = this.chat === id ? this.cards : new Map();
      this.cards = new Map();
      this.chat = id;
      this.signature = signature;
      const bar = document.createElement("div");
      bar.className = "pw-bar";
      this.pair = this.button("Связать Claude Code", () => this.connect());
      this.load = this.button("Получить задания Claude", () => this.inbox());
      this.code = document.createElement("output");
      this.code.title = "Код связи. Передайте его только нужной сессии Claude Code.";
      this.code.setAttribute("aria-label", "Код связи Claude Code");
      bar.append(this.pair, this.code, this.load);
      const grid = document.createElement("div");
      grid.className = "pw-grid";
      for (const row of rows) {
        const engine = row.engine + "|" + (row.model || "");
        const old = previous.get(row.id);
        const card = old?.engine === engine ? old : this.card(row, role, engine);
        this.cards.set(row.id, card);
        grid.append(card.el);
      }
      this.el.replaceChildren(grid, bar);
    }
    this.running = running;
    const labels = { wait: "В очереди", think: "Работает", tool: "Инструмент", approval: "Ждёт подтверждения", done: "Готово", error: "Ошибка", offline: "Нет связи" };
    for (const [id, card] of this.cards) {
      card.state.textContent = labels[states[id]] || "";
      card.task.disabled = card.path.disabled = card.full.disabled = running;
    }
    const code = this.codes.get(id) || "";
    this.code.textContent = code;
    this.code.hidden = !code;
    this.load.hidden = !code;
    this.load.disabled = running;
    this.pair.disabled = (!id && !this.ensureChat) || running || !rows.length;
    this.pair.title = this.pair.disabled && !id ? "Сначала создайте чат" : "Выпустить код связи на 24 часа";
  }

  button(text, action) {
    const button = document.createElement("button");
    button.type = "button";
    button.textContent = text;
    button.onclick = async () => {
      button.disabled = true;
      try { await action(); } catch (error) { this.report(error.message, "err"); }
      finally { button.disabled = this.running; }
    };
    return button;
  }

  card(row, role, engine) {
    const el = document.createElement("section");
    el.className = "pw-card";
    const header = document.createElement("header");
    const name = document.createElement("strong");
    name.textContent = row.name || row.engine;
    const state = document.createElement("span");
    state.className = "pw-state";
    state.setAttribute("aria-live", "polite");
    header.append(name, state);
    const task = document.createElement("textarea");
    task.rows = 2;
    task.maxLength = 16000;
    task.placeholder = "Задание для этой модели";
    task.setAttribute("aria-label", "Задание для " + name.textContent);
    const path = document.createElement("input");
    path.type = "text";
    path.placeholder = "Абсолютный путь на хабе, если нужен";
    path.setAttribute("aria-label", "Файл или папка на ПК хаба для " + name.textContent);
    path.spellcheck = false;
    path.autocomplete = "off";
    const full = document.createElement("input");
    full.type = "checkbox";
    const grant = document.createElement("label");
    grant.append(full, " Полный файловый доступ в этом пути");
    grant.hidden = role !== "dev_admin";
    const source = document.createElement("small");
    source.hidden = true;
    el.append(header, task, path, grant, source);
    return { el, engine, task, path, state, full, source };
  }

  async connect() {
    let chat = this.chat;
    if (!chat && this.ensureChat) { chat = (await this.ensureChat()).id; this.chat = chat; }
    if (!chat) return;
    const { code } = await this.act("parallel_pair", { chat_id: chat });
    this.codes.set(chat, code);
    if (this.chat !== chat) return;
    this.code.textContent = code;
    this.code.hidden = this.load.hidden = false;
    this.report("Код связи готов. Передайте его нужной сессии Claude Code.");
  }

  async inbox() {
    const chat = this.chat, code = this.codes.get(chat);
    if (!code) return;
    const { tasks } = await this.act("parallel_inbox", { chat_id: chat, code });
    if (this.chat !== chat) return;
    let count = 0;
    for (const [id, request] of Object.entries(tasks)) {
      const card = this.cards.get(id);
      if (!card) continue;
      card.task.value = request.task;
      card.path.value = request.path || "";
      card.full.checked = false;
      card.source.hidden = false;
      card.source.textContent = request.full_access ? "Claude запросил полный доступ. Право выдаёт владелец." : "Задание из Claude Code";
      count++;
    }
    this.report(count ? "Загружено заданий: " + count : "Новых заданий нет.");
  }

  payload() {
    const file_jobs = {};
    if (!this.cards.size) throw new Error("Сначала выберите модели");
    for (const [id, { task, path, full }] of this.cards) {
      if (!task.value.trim()) continue;
      if (full.checked && !path.value.trim()) { path.focus(); throw new Error("Для полного доступа укажите путь"); }
      file_jobs[id] = { task: task.value.trim(), path: path.value.trim(), full_access: full.checked };
    }
    if (!Object.keys(file_jobs).length) throw new Error("Заполните хотя бы одно задание");
    const code = this.codes.get(this.chat);
    return { mode: "parallelFiles", file_jobs, ...(code ? { claude_code: code } : {}) };
  }

  clearJobs(ids) {
    for (const id of ids) {
      const card = this.cards.get(id);
      if (!card) continue;
      card.task.value = "";
      card.path.value = "";
      card.full.checked = false;
      card.source.hidden = true;
    }
  }
}
