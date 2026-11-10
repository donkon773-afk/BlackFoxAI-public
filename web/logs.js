// ---------------------------------------------------------------------------
// Вкладка «Логи»: живая лента действий хаба и узлов. Показывает только события,
// случившиеся ПОСЛЕ открытия вкладки (старый журнал не импортируется). Рядом с
// каждым событием — короткое пояснение понятным языком. Без чатов и ролей.
// ---------------------------------------------------------------------------
const Logs = {
  cursor: null,       // номер строки журнала, до которого уже прочитано (null = не инициализирован)
  timer: null,
  busy: false,
  rows: [],           // накопленные события (новые сверху)
  MAX: 600,

  async open() {
    this.render();
    await this.poll();
  },

  leave() { if (this.timer) { clearTimeout(this.timer); this.timer = null; } },

  schedule() {
    this.leave();
    if ($("logsAuto") && $("logsAuto").checked && UI.tab === "logs")
      this.timer = setTimeout(() => this.poll(), 3000);
  },

  autoChanged() {
    this.leave();
    if ($("logsAuto").checked) return this.poll();
  },

  async poll(force) {
    if (UI.tab !== "logs") { this.leave(); return; }     // не опрашиваем, если вкладка закрыта
    if (this.busy) return;                              // ручное обновление не дублирует текущий запрос
    this.leave();
    this.busy = true;
    try {
      const r = await api("/api/logs", { after: this.cursor });
      this.cursor = r.cursor;
      if (r.events && r.events.length) {
        for (const e of r.events) this.rows.unshift(e);  // новые — сверху
        if (this.rows.length > this.MAX) this.rows.length = this.MAX;
        this.render();
      } else if (force) {
        UI.toast("Новых событий нет", "", 1500);
      }
      $("logsStat").textContent = this.rows.length ? `${this.rows.length} событий с момента открытия` : "ожидание новых событий…";
    } catch (e) {
      $("logsStat").textContent = "ошибка опроса: " + (e.message || "");
    } finally {
      this.busy = false;
      this.schedule();                                 // повторяем и после первого отказа / восстановления входа
    }
  },

  clear() { this.rows = []; this.render(); $("logsStat").textContent = "ожидание новых событий…"; },

  async test() {
    try {
      if (this.cursor === null) {
        await this.poll();
        if (this.cursor === null) throw new Error("Журнал недоступен: сначала восстановите вход или связь с хабом");
      }
      await api("/api/logs/test", {});
      await this.poll(false);
      UI.toast("Тестовые события записаны", "ok");
    } catch (e) { UI.toast("Тест не прошёл: " + esc(e.message), "err"); }
  },

  rowHtml(e) {
    const c = e.comment || { label: e.event, sev: "" };
    const meta = [e.role, e.ip].filter(Boolean).join(" · ");
    const det = e.detail || "";
    return `<div class="log-row ${c.sev || ""}">
      <span class="log-time mono small">${esc(fmtDate(e.ts))}</span>
      <span class="log-dot ${c.sev || ""}"></span>
      <div class="log-main">
        <div class="log-label">${esc(c.label)}</div>
        ${det ? `<div class="log-det small muted mono">${esc(det)}</div>` : ""}
      </div>
      ${meta ? `<span class="log-meta small muted">${esc(meta)}</span>` : ""}
    </div>`;
  },

  render() {
    const msg = this.rows.filter(e => (e.comment && e.comment.cat) !== "sys");
    const sys = this.rows.filter(e => (e.comment && e.comment.cat) === "sys");
    const fill = (id, rows, empty) => {
      const box = $(id); if (!box) return;
      box.innerHTML = rows.length ? rows.map(e => this.rowHtml(e)).join("")
        : `<div class="muted small" style="padding:14px">${empty}</div>`;
    };
    fill("logsListMsg", msg, "Пока тихо. Запросы к моделям, команды и вмешательства появятся здесь.");
    fill("logsListSys", sys, "Пока тихо. Вход, контур, сертификаты и узлы появятся здесь.");
    if ($("logsCntMsg")) $("logsCntMsg").textContent = msg.length;
    if ($("logsCntSys")) $("logsCntSys").textContent = sys.length;
  },
};
