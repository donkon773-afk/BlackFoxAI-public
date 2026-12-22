"use strict";
/* Вкладка «Задачи» → «Задачи NeuroLaB в хабе» (F4): задачи доски NeuroLaB и кнопки «Взять в сессию кода» / «Взять в чат Студии».
   Хаб ходит на доску сам (/api/lab/tasks), исполняет задачу от имени вошедшего супер-админа и, когда ход закончился, пишет итог
   комментарием в задачу и переводит её в review. Подтверждения команд — как обычно, во вкладке «Код» или в Студии.
   Обработчики — через addEventListener, текст с доски — только через esc(). */

const LabBridge = {
  el: null, timer: null, data: null, branch: "", status: "",
  states: {starting: "создаётся", running: "идёт работа", finished: "итог готов, отправляется на доску", reported: "итог на доске",
           lost: "задачу удалили с доски", failed: "не началось"},
  taskStates: {backlog: "запланирована", in_progress: "в работе", review: "ревью", testing: "проверка", done: "готово", closed: "закрыта"},

  mount(el) {
    if (!el) return;
    this.el = el;
    el.hidden = !State.isSuperAdmin;
    if (!State.isSuperAdmin || el.dataset.ready) return;
    el.dataset.ready = "1";
    el.innerHTML = `<summary>Задачи NeuroLaB в хабе: сессия кода или чат Студии</summary>
      <p class="muted">Возьмите задачу доски в работу хаба. Задание — заголовок и описание задачи. Команды и правки подтверждаете вы во вкладке «Код» или в Студии.
      Когда ход закончится, хаб напишет итог комментарием в задачу и переведёт её в review. Взять задачу можно после повторного пароля.</p>
      <div class="work-inline">
        <label>Ветка <select data-lb-branch aria-label="Ветка NeuroLaB"><option value="">Все ветки</option></select></label>
        <label>Статус <select data-lb-status aria-label="Статус задач NeuroLaB"><option value="">Любой</option></select></label>
        <button type="button" class="btn sm" data-lb-refresh>Обновить</button>
      </div>
      <div class="work-inline">
        <label>Папка для кода <select data-lb-ws aria-label="Рабочая папка сессии кода"></select></label>
        <label>Узел <select data-lb-node aria-label="Узел агента кода"></select></label>
      </div>
      <div class="work-inline">
        <label>Проект Студии <select data-lb-project aria-label="Проект Студии"><option value="">Без проекта</option></select></label>
        <label>Режим <select data-lb-mode aria-label="Режим чата Студии">
          <option value="default">Спрашивать</option><option value="acceptEdits">Принимать правки</option><option value="plan">Только чтение</option><option value="chat">Разговор</option></select></label>
      </div>
      <p data-lb-msg role="status" aria-live="polite"></p>
      <div data-lb-list></div>`;
    el.addEventListener("toggle", () => { if (el.open) this.start(); else this.stop(); });
    el.querySelector("[data-lb-refresh]").addEventListener("click", () => this.attempt(() => this.load()));
    el.querySelector("[data-lb-branch]").addEventListener("change", e => { this.branch = e.target.value; this.attempt(() => this.load()); });
    el.querySelector("[data-lb-status]").addEventListener("change", e => { this.status = e.target.value; this.attempt(() => this.load()); });
    el.querySelector("[data-lb-list]").addEventListener("click", e => {
      const b = e.target.closest("button[data-lb-take]");
      if (b) this.attempt(() => this.take(b.dataset.lbId, b.dataset.lbTake, b));
    });
  },
  start() { this.attempt(() => this.load()); clearInterval(this.timer); this.timer = setInterval(() => { if (this.el?.isConnected && this.el.open && UI.tab === "tasks") this.attempt(() => this.load(true)); }, 8000); },
  stop() { clearInterval(this.timer); this.timer = null; },
  msg(text) { const m = this.el?.querySelector("[data-lb-msg]"); if (m) m.textContent = text || ""; },
  async attempt(fn) { try { await fn(); } catch (e) { this.msg(e.message || "Ошибка запроса"); } },
  fill(sel, rows, keep, first) {
    const value = sel.value || keep || "";
    sel.innerHTML = (first || "") + rows.map(([v, t]) => `<option value="${esc(v)}">${esc(t)}</option>`).join("");
    if ([...sel.options].some(o => o.value === value)) sel.value = value;
  },
  async load(quiet) {
    const r = await api("/api/lab/tasks", {action: "list", branch_id: this.branch, status: this.status});
    this.data = r;
    const q = s => this.el.querySelector(s);
    this.fill(q("[data-lb-branch]"), r.branches.map(b => [b.id, b.title || b.id]), this.branch, '<option value="">Все ветки</option>');
    this.fill(q("[data-lb-status]"), r.statuses.map(s => [s, this.taskStates[s] || s]), this.status, '<option value="">Любой</option>');
    this.fill(q("[data-lb-ws]"), r.workspaces.map(w => [w.id, w.name]));
    this.fill(q("[data-lb-node]"), r.nodes.map(n => [n.key, n.name]));
    this.fill(q("[data-lb-project]"), r.projects.map(p => [p.id, p.name]), "", '<option value="">Без проекта</option>');
    if (!quiet) this.msg(r.workspaces.length ? "" : "Для сессии кода нет рабочих папок: добавьте папку во вкладке «Терминал → Разработка → Код».");
    this.render();
  },
  linkText(l) {
    if (!l) return "";
    const where = (l.kind === "code" ? "сессия кода" : "чат Студии") + (l.target_title ? " «" + l.target_title + "»" : "");
    return `${where} · ${this.states[l.state] || l.state}${l.error ? " · " + l.error : ""}${l.last_error ? " · доска: " + l.last_error : ""}`;
  },
  render() {
    const list = this.el.querySelector("[data-lb-list]"), rows = this.data?.tasks || [];
    if (!rows.length) { list.innerHTML = '<p class="work-empty">На доске нет задач с таким фильтром.</p>'; return; }
    list.innerHTML = rows.map(t => {
      const l = t.link, busy = l && ["starting", "running", "finished"].includes(l.state), closed = ["done", "closed"].includes(t.status);
      const off = busy || closed ? "disabled" : "";
      return `<article class="work-memory-item"><b>${esc(t.id)} · ${esc(t.title)}</b>
        <p class="muted">${esc(this.taskStates[t.status] || t.status || "")} · исполнитель ${esc(t.assignee || "—")} · ветка ${esc(t.branch_id || "—")}</p>
        ${l ? `<p>${esc(this.linkText(l))}</p>` : ""}
        <div class="work-inline"><button type="button" class="btn sm" data-lb-take="code" data-lb-id="${esc(t.id)}" ${off}>Взять в сессию кода</button>
        <button type="button" class="btn sm" data-lb-take="studio" data-lb-id="${esc(t.id)}" ${off}>Взять в чат Студии</button></div></article>`;
    }).join("");
  },
  async take(id, kind, button) {
    const q = s => this.el.querySelector(s), body = {action: "take", lab_id: id, kind};
    if (kind === "code") {
      body.ws_id = q("[data-lb-ws]").value; body.node_key = q("[data-lb-node]").value;
      if (!body.ws_id || !body.node_key) throw new Error("Выберите папку для кода и узел.");
    } else {
      body.project_id = q("[data-lb-project]").value; body.mode = q("[data-lb-mode]").value;
    }
    button.disabled = true;
    try {
      const r = await api("/api/lab/tasks", body);
      this.msg(`Задача ${id} взята: ${this.linkText(r.link)}. Подтверждения команд — во вкладке ${kind === "code" ? "«Терминал → Разработка → Код»" : "«Терминал → Разработка → Студия»"}.`);
      await this.load(true);
    } finally { button.disabled = false; }
  }
};
