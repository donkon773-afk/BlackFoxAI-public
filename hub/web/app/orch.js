"use strict";
// ---------------------------------------------------------------------------
// «Чат ИИ» → ◆ Оркестратор (17.11.2026): шаблоны многомодельной работы, свои шаблоны, правка готовых без удаления,
// рекомендации по моделям из официальных бенчмарков. Сервер: orch_catalog / orch_apply / orch_template_* (studio_core.py).
// Готовый шаблон после правки помечен «изменён» и возвращается к исходному одной кнопкой; удалить можно только свой.
// Все тексты — через esc(), идентификаторы — в data-*.
// ---------------------------------------------------------------------------
const Orch = {
  cat: null, tab: "templates", edit: null,
  NEED: { code: "Код", reason: "Рассуждения", review: "Проверка", research: "Поиск", write: "Тексты", fast: "Скорость", longctx: "Длинный контекст" },
  DUTY: { lead: "Ведущая", worker: "Исполнитель", heavy: "Тяжёлая", auditor: "Аудитор" },
  DUTY_HINT: { lead: "Отвечает первой; в кооперации делит запрос и собирает итог", worker: "Выполняет простые части (кооперация)",
    heavy: "Получает задачу, когда ведущей или исполнителю она не по силам", auditor: "Проверяет итог; при «исправлении» автор правит ответ" },
  EFFORTS: ["", "low", "medium", "high", "xhigh", "max"],

  // page — отдельная страница /app/orch.html (вкладка «Оркестратор» хаба); иначе окно внутри «Чата ИИ»
  page: !!document.getElementById("orPage"),
  root() { return $(this.page ? "orPage" : "clDrawerBody"); },
  async open(tab) {
    this.tab = tab || this.tab;
    if (!this.page) { $("clDrawerTitle").textContent = "◆ Оркестратор"; $("clDrawer").hidden = false; }
    this.root().innerHTML = '<div class="cl-muted">Загрузка…</div>';
    try { this.cat = await CL.act("orch_catalog"); } catch (e) { this.root().innerHTML = `<div class="cl-err">${esc(e.message)}</div>`; return; }
    this.render();
  },
  render() {
    const tabs = [["templates", "Шаблоны"], ["recs", "Рекомендации"], ["help", "Как это работает"]].concat(this.edit ? [["editor", this.edit.id ? "Изменение" : "Новый шаблон"]] : []);
    const body = this.root();
    body.innerHTML = `<div class="or-tabs">${tabs.map(([k, v]) => `<button type="button" data-otab="${k}" class="${this.tab === k ? "on" : ""}">${esc(v)}</button>`).join("")}</div><div id="orBody"></div>`;
    body.onclick = e => { const t = e.target.closest("[data-otab]"); if (t) { this.tab = t.dataset.otab; this.render(); } };
    ({ templates: () => this.templates(), recs: () => this.recs(), help: () => this.help(), editor: () => this.editor() })[this.tab]();
  },
  modelName(engine, model) { const m = (this.cat.models || []).find(x => x.engine === engine && x.model === (model || "")); return m ? m.name : engine + (model ? " · " + model : ""); },

  // ---- список шаблонов ----
  templates() {
    const rows = this.cat.templates || [], box = $("orBody");
    box.innerHTML = `<p class="cl-muted">Шаблон расставляет подключённые модели по ролям по их силе в официальных бенчмарках (данные на ${esc(this.cat.as_of)}). После применения роли видны над полем ввода; выбор модели вручную выключает режим.</p>`
      + rows.map(t => `<div class="or-card" data-tid="${esc(t.id)}">
        <div class="or-head"><span class="or-ico">${esc(t.icon)}</span><div><b>${esc(t.name)}</b>${t.edited ? ' <span class="or-tag">изменён</span>' : ""}${t.builtin ? "" : ' <span class="or-tag">свой</span>'}
          <p>${esc(t.task)}</p></div></div>
        <p class="or-about">${esc(t.about)}</p>
        <div class="or-slots">${t.orch.mode === "coop" ? "Кооперация" : "Оркестратор"}${t.orch.audit ? " · аудит" + (t.orch.revise ? " и исправление" : "") : ""}${t.orch.mode === "coop" ? " · до " + Number(t.orch.parts) + " частей" : ""}:
          ${t.slots.map(s => `<span>${esc(this.DUTY[s.duty])} «${esc(s.title)}» — ${s.engine ? esc(this.modelName(s.engine, s.model)) : "авто: " + esc(this.NEED[s.need])}</span>`).join("")}</div>
        <div class="cl-row"><button type="button" class="cl-btn primary" data-apply="${esc(t.id)}">Применить</button><button type="button" class="cl-btn" data-edit="${esc(t.id)}">Изменить</button>
          <button type="button" class="cl-btn" data-copy="${esc(t.id)}">Копия</button>${t.edited ? `<button type="button" class="cl-btn" data-reset="${esc(t.id)}">Вернуть исходный</button>` : ""}${t.builtin ? "" : `<button type="button" class="cl-btn" data-del="${esc(t.id)}">Удалить</button>`}</div></div>`).join("")
      + `<div class="cl-row"><button type="button" class="cl-btn primary" data-new="1">＋ Свой шаблон</button></div>`;
    box.onclick = e => {
      const q = s => e.target.closest(s), find = id => rows.find(t => t.id === id);
      const ap = q("[data-apply]"), ed = q("[data-edit]"), cp = q("[data-copy]"), rs = q("[data-reset]"), dl = q("[data-del]");
      if (ap) return CL.try(() => this.apply(ap.dataset.apply, find(ap.dataset.apply)));
      if (ed) return this.startEdit(JSON.parse(JSON.stringify(find(ed.dataset.edit))));
      if (cp) { const t = JSON.parse(JSON.stringify(find(cp.dataset.copy))); t.id = ""; t.name = (t.name + " (копия)").slice(0, 80); return this.startEdit(t); }
      if (rs) return CL.try(async () => { this.cat.templates = (await CL.act("orch_template_reset", { id: rs.dataset.reset })).templates; this.render(); });
      if (dl) return UI.confirm("Удалить шаблон?", "Свой шаблон будет удалён.", () => CL.try(async () => { this.cat.templates = (await CL.act("orch_template_delete", { id: dl.dataset.del })).templates; this.render(); }), "Удалить");
      if (q("[data-new]")) return this.startEdit({ id: "", icon: "◆", name: "Мой шаблон", task: "", about: "", orch: { mode: "solo", audit: true, revise: true, parts: 4 },
        slots: [{ duty: "lead", title: "Ведущая", need: "reason", effort: "medium", role: "", engine: "", model: "", prefer: "" }, { duty: "heavy", title: "Тяжёлая", need: "reason", effort: "high", role: "", engine: "", model: "", prefer: "" },
          { duty: "auditor", title: "Аудитор", need: "review", effort: "medium", role: "", engine: "", model: "", prefer: "" }] });
    };
  },
  async apply(id, tpl) {
    if (this.page) {
      // вкладка «Оркестратор» хаба: шаблон применяет «Чат ИИ» — хаб переключает вкладку и передаёт ему id шаблона
      if (window.parent !== window) window.parent.postMessage({ type: "bf-orch-apply", id }, location.origin);
      else location.href = "/app/?template=" + encodeURIComponent(id);
      return;
    }
    const r = await CL.act("orch_apply", { id });
    CL.orch = r.orch; CL.orchName = r.template.name;
    CL.pick = r.participants.map(s => ({ engine: s.engine, model: s.model || "", name: s.name, effort: s.effort || "", role: s.role || "", duty: s.duty }));
    if (CL.chat) CL.store("bf.app.orch." + CL.chat.id, CL.orchName);
    await CL.applyPick();
    (r.notes || []).forEach(n => CL.toast(n, ""));
    $("clDrawer").hidden = true;
    CL.toast("Шаблон «" + (tpl ? tpl.name : r.template.name) + "» применён", "ok");
  },

  // ---- редактор ----
  startEdit(t) { this.edit = t; this.tab = "editor"; this.render(); },
  editor() {
    const t = this.edit, box = $("orBody"), models = (this.cat.models || []).filter(m => m.ready);
    const opt = (v, cur, label) => `<option value="${esc(v)}"${v === cur ? " selected" : ""}>${esc(label)}</option>`;
    const modelSel = s => `<select data-f="model">${opt("", s.engine ? "x" : "", "авто — лучшая по способности")}${models.map(m => opt(m.engine + "|" + m.model, s.engine + "|" + (s.model || ""), m.name)).join("")}</select>`;
    box.innerHTML = `${t.builtin ? '<p class="cl-muted">Это готовый шаблон: изменения сохранятся поверх него, исходный всегда можно вернуть.</p>' : ""}
      <div class="or-form"><label>Значок <input data-t="icon" maxlength="8" value="${esc(t.icon)}"></label><label class="grow">Название <input data-t="name" maxlength="80" value="${esc(t.name)}"></label></div>
      <label class="or-block">Для каких задач <input data-t="task" maxlength="300" value="${esc(t.task)}"></label>
      <label class="or-block">Как работает (заметка) <textarea data-t="about" rows="2" maxlength="1500">${esc(t.about)}</textarea></label>
      <div class="or-form"><label>Режим <select data-o="mode">${opt("solo", t.orch.mode, "Оркестратор: одна модель, передача сильнее")}${opt("coop", t.orch.mode, "Кооперация: деление на части")}</select></label>
        <label>Частей <input type="number" data-o="parts" min="2" max="6" value="${Number(t.orch.parts) || 4}"></label>
        <label><input type="checkbox" data-o="audit" ${t.orch.audit ? "checked" : ""}> аудит</label><label><input type="checkbox" data-o="revise" ${t.orch.revise ? "checked" : ""}> исправление по аудиту</label></div>
      <h4>Роли</h4>
      ${t.slots.map((s, i) => `<div class="or-slot" data-i="${i}">
        <div class="or-form"><label class="grow">Название <input data-f="title" maxlength="60" value="${esc(s.title)}"></label>
          <label>Обязанность <select data-f="duty">${Object.entries(this.DUTY).map(([k, v]) => opt(k, s.duty, v)).join("")}</select></label>
          <label>Способность <select data-f="need">${Object.entries(this.NEED).map(([k, v]) => opt(k, s.need, v)).join("")}</select></label>
          <label>Усилие <select data-f="effort">${this.EFFORTS.map(k => opt(k, s.effort, CL.EFFORT[k] || k)).join("")}</select></label></div>
        <div class="or-form"><label class="grow">Модель ${modelSel(s)}</label><label>Где <select data-f="prefer">${opt("", s.prefer, "любая")}${opt("local", s.prefer, "кластер")}${opt("cloud", s.prefer, "облако")}</select></label>
          <button type="button" class="cl-btn" data-rm="${i}" title="Убрать роль">✕</button></div>
        <label class="or-block">Указания роли <textarea data-f="role" rows="2" maxlength="2000">${esc(s.role)}</textarea></label>
        <p class="cl-muted">${esc(this.DUTY_HINT[s.duty] || "")}</p></div>`).join("")}
      <div class="cl-row"><button type="button" class="cl-btn" data-add="1">＋ Роль</button><span class="cl-grow"></span>
        <button type="button" class="cl-btn" data-cancel="1">Отмена</button><button type="button" class="cl-btn primary" data-save="1">Сохранить</button></div>`;
    box.oninput = box.onchange = e => {
      const el = e.target, slot = el.closest("[data-i]");
      if (el.dataset.t) t[el.dataset.t] = el.value;
      if (el.dataset.o) t.orch[el.dataset.o] = el.type === "checkbox" ? el.checked : el.type === "number" ? Number(el.value) : el.value;
      if (slot && el.dataset.f) {
        const s = t.slots[Number(slot.dataset.i)];
        if (el.dataset.f === "model") { const [engine, model] = el.value ? el.value.split("|") : ["", ""]; s.engine = engine; s.model = model || ""; }
        else s[el.dataset.f] = el.value;
        if (el.dataset.f === "duty" && e.type === "change") this.editor();
      }
    };
    box.onclick = e => {
      const q = s => e.target.closest(s);
      if (q("[data-add]")) { if (t.slots.length < 8) t.slots.push({ duty: "worker", title: "Исполнитель", need: "code", effort: "medium", role: "", engine: "", model: "", prefer: "" }); return this.editor(); }
      const rm = q("[data-rm]"); if (rm) { t.slots.splice(Number(rm.dataset.rm), 1); return this.editor(); }
      if (q("[data-cancel]")) { this.edit = null; this.tab = "templates"; return this.render(); }
      if (q("[data-save]")) return CL.try(async () => {
        const r = await CL.act("orch_template_save", { template: t });
        this.cat.templates = r.templates; this.edit = null; this.tab = "templates"; this.render();
        CL.toast("Шаблон «" + r.template.name + "» сохранён", "ok");
      });
    };
  },

  // ---- рекомендации ----
  recs() {
    const r = this.cat.recommendations || {}, box = $("orBody");
    box.innerHTML = `<p class="cl-muted">Лучшие из подключённых к хабу моделей по направлениям. Оценки выведены из официальных бенчмарков компаний и модельных карточек (скорость и цены — Artificial Analysis) на ${esc(this.cat.as_of)}. Это ориентир, а не замер на ваших задачах.</p>`
      + (r.by_need || []).map(n => `<section class="cl-sec"><h4>${esc(n.title)}</h4>${n.models.map((m, i) => `<div class="cl-item"><div><b>${i + 1}. ${esc(m.name)}</b> <span class="or-tag">${Number(m.score)}/10</span><p>${esc(m.summary)}</p></div></div>`).join("") || '<p class="cl-muted">Нет моделей с данными.</p>'}</section>`).join("")
      + ((r.warnings || []).length ? `<section class="cl-sec"><h4>⚠ Обратите внимание</h4>${r.warnings.map(w => `<p class="or-warn">${esc(w)}</p>`).join("")}</section>` : "")
      + ((r.unknown || []).length ? `<p class="cl-muted">Без данных бенчмарков (подбираются в последнюю очередь): ${esc(r.unknown.join(", "))}</p>` : "")
      + `<section class="cl-sec"><h4>Все модели</h4>${(this.cat.models || []).filter(m => m.summary).map(m => `<div class="cl-item"><div><b>${esc(m.name)}</b><p>${esc(m.summary)}</p><p>Лучше всего: ${esc((m.best_for || []).join(", "))}</p><p class="or-scores">${Object.entries(m.scores).map(([k, v]) => `${esc(this.NEED[k])} ${Number(v)}`).join(" · ")}</p></div></div>`).join("")}</section>`;
  },
  help() {
    $("orBody").innerHTML = `<section class="cl-sec"><h4>Оркестратор</h4><p>Запрос получает ведущая модель. Если задача ей не по силам, она не решает её, а пишет «⤴ ПЕРЕДАЮ: …» — хаб отдаёт задачу тяжёлой модели вместе с этой запиской. Простое ведущая решает сама, поэтому дорогая модель работает только когда нужна.</p></section>
      <section class="cl-sec"><h4>Кооперация</h4><p>Координатор делит запрос на части. Простые части параллельно выполняют исполнители, сложные (помеченные ⚡) — тяжёлая модель; исполнитель, которому часть не по силам, тоже передаёт её тяжёлой. Затем координатор собирает один ответ. Простой запрос он решает сам, без деления.</p></section>
      <section class="cl-sec"><h4>Аудит</h4><p>Отдельная модель (лучше — другой компании) проверяет итог и пишет вердикт. С «исправлением» автор один раз правит ответ по замечаниям.</p></section>
      <section class="cl-sec"><h4>Шаблоны</h4><p>Готовые можно менять — изменения хранятся поверх, «Вернуть исходный» снимает их. «Копия» делает свой шаблон на основе готового. В роли можно закрепить конкретную модель или оставить «авто»: тогда хаб подберёт лучшую из подключённых по нужной способности.</p></section>`;
  },
};
