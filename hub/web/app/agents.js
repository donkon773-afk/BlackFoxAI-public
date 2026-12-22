"use strict";
// «Чат ИИ» → 🤖 Агенты (19.11.2026): встроенные агенты хаба — скиллы studio_skills/ с `pin-to-chat: true`.
// Агент не привязан к модели: его инструкция и справочники работают с любой моделью чата.
// Выбор вставляет `/имя ` в поле ввода; первый ход с ним закрепляет агента за чатом (studio_core.Studio.pin_agent).
// Если чат уже открыт, агент закрепляется сразу правкой чата (agent_skill). Значок над полем ввода: ✕ — открепить.
// Агенты доступны супер-админу: обычному админу `/имя` не раскрывается (studio_core.Studio.prepare).
// Дополнения (29.11.2026): скиллы с `addon: true` — подключаются к чату рядом с агентом (поле addons, до 4),
// например «РадиоПульс» к радиоинженеру: коннектор приложения ПК и его инструкция. Значок — у каждого свой ✕.
const MAX_ADDONS = 4;
const Agents = {
  allowed() { const r = CL.data && CL.data.role; return r === "super_admin" || r === "dev_admin"; },
  list() {
    const reg = (CL.data && CL.data.registry) || {};
    return (reg.skills || []).filter(s => s.pin && s.enabled).sort((a, b) => (a.title || a.name).localeCompare(b.title || b.name, "ru"));
  },
  addons() {
    const reg = (CL.data && CL.data.registry) || {};
    return (reg.skills || []).filter(s => s.addon && !s.pin && s.enabled).sort((a, b) => (a.title || a.name).localeCompare(b.title || b.name, "ru"));
  },
  chatAddons() { return (CL.chat && Array.isArray(CL.chat.addons)) ? CL.chat.addons : []; },
  // иллюстрация и цвет агента — web/agent_art.js (те же, что в «Агентных системах»)
  art(name) { const a = typeof AgentArt !== "undefined" && AgentArt[name]; return a ? `<span class="ag-pic ag-art" aria-hidden="true">${a.svg}</span>` : ""; },
  accent(name) { const a = typeof AgentArt !== "undefined" && AgentArt[name]; return a && /^#[0-9a-f]{3,8}$/i.test(a.accent) ? ` style="--ac:${a.accent}"` : ""; },
  label(s) { return (s.icon ? s.icon + " " : "🤖 ") + (s.title || s.name); },
  init() {
    const btn = $("clAgents");
    btn.hidden = !this.allowed() || !(this.list().length || this.addons().length);
    btn.title = "Открыть список агентов — наборов инструкций для разных задач — и дополнений к чату";
    btn.onclick = () => this.open();
    $("clAgent").onclick = e => {
      const off = e.target.closest("[data-addon-off]");
      if (off) return CL.try(() => this.toggleAddon(off.dataset.addonOff, false));
      if (e.target.closest("[data-agent-off]")) CL.try(() => this.unpin());
    };
    this.badge();
  },
  open() {
    const rows = this.list(), now = CL.chat && CL.chat.agent_skill, adds = this.addons(), on = this.chatAddons();
    $("clDrawerTitle").textContent = "🤖 Агенты";
    $("clDrawerBody").innerHTML = `<p class="cl-muted">Агент — набор инструкций и справочников под свой вид работ. Работает с любой выбранной моделью.
      Выберите агента и напишите задачу: с первым сообщением он закрепится за чатом и будет действовать в каждом ответе. Новый чат начинается без агента.</p>
      <div class="ag-list">${rows.map(s => `<button title="Выбрать этого агента для чата; если чат ещё не создан или идёт ответ, выбор вставится командой в поле сообщения" type="button" class="ag-card${s.name === now ? " on" : ""}" data-agent="${esc(s.name)}"${this.accent(s.name)}>
        ${this.art(s.name)}<b>${esc(this.label(s))}</b><code>/${esc(s.name)}</code><span>${esc(s.description || "")}</span>${s.argument_hint ? `<i>${esc(s.argument_hint)}</i>` : ""}</button>`).join("")
        || '<p class="cl-muted">Агентов нет или все выключены в настройках скиллов.</p>'}</div>
      ${adds.length ? `<h4 class="ag-head">Дополнения</h4>
      <p class="cl-muted">Дополнение подключается рядом с агентом: даёт ему доступ к приложению на ПК хаба (состояние, журналы, разбор данных).
        Каждое обращение к приложению вы подтверждаете карточкой. До ${MAX_ADDONS} дополнений на чат.</p>
      <div class="ag-list">${adds.map(s => `<button title="${on.includes(s.name) ? "Отключить это дополнение от чата" : "Подключить дополнение к чату; если чата нет или идёт ответ, команда вставится в поле сообщения"}" type="button" class="ag-card ag-addon${on.includes(s.name) ? " on" : ""}" data-addon="${esc(s.name)}" aria-pressed="${on.includes(s.name)}">
        <b>${esc(this.label(s))}</b><code>/${esc(s.name)}</code><span>${esc(s.description || "")}</span>${s.app ? `<i>приложение: ${esc(s.app)}</i>` : ""}</button>`).join("")}</div>` : ""}`;
    $("clDrawer").hidden = false;
    $("clDrawerBody").onclick = e => {
      const a = e.target.closest("[data-addon]");
      if (a) return CL.try(() => this.toggleAddon(a.dataset.addon, !this.chatAddons().includes(a.dataset.addon)));
      const b = e.target.closest("[data-agent]"); if (b) CL.try(() => this.pick(b.dataset.agent));
    };
  },
  async pick(name) {
    $("clDrawer").hidden = true;
    if (CL.chat && !CL.running) {
      CL.chat = (await CL.act("chat_update", { id: CL.chat.id, agent_skill: name })).chat;
      this.badge();
      CL.toast("Агент закреплён за чатом", "ok");
    } else {
      const ta = $("clText");
      ta.value = "/" + name + " " + ta.value.replace(/^\/[\w.:\-]+\s*/, "");
      CL.toast("Напишите задачу: агент закрепится с первым сообщением", "");
    }
    $("clText").focus();
  },
  async toggleAddon(name, on) {
    if (!CL.chat || CL.running) {
      // чата ещё нет или идёт ход: дополнение подключится первым сообщением `/имя`
      if (!on) return;
      $("clDrawer").hidden = true;
      const ta = $("clText");
      ta.value = "/" + name + " " + ta.value.replace(/^\/[\w.:\-]+\s*/, "");
      CL.toast("Напишите задачу: дополнение подключится с первым сообщением", "");
      return;
    }
    const now = this.chatAddons().filter(x => x !== name);
    if (on && now.length >= MAX_ADDONS) { CL.toast(`К чату можно подключить до ${MAX_ADDONS} дополнений`, "err"); return; }
    CL.chat = (await CL.act("chat_update", { id: CL.chat.id, addons: on ? now.concat(name) : now })).chat;
    this.badge();
    if (!$("clDrawer").hidden) this.open();
    CL.toast(on ? "Дополнение подключено к чату" : "Дополнение отключено", on ? "ok" : "");
  },
  async unpin() {
    if (!CL.chat) return;
    CL.chat = (await CL.act("chat_update", { id: CL.chat.id, agent_skill: "" })).chat;
    this.badge();
    CL.toast("Агент откреплён", "");
  },
  badge() {
    const el = $("clAgent"), name = CL.chat && CL.chat.agent_skill, adds = this.chatAddons();
    if (!name && !adds.length) { el.hidden = true; el.textContent = ""; delete el.dataset.key; return; }
    const s = name && this.list().find(x => x.name === name);
    const known = this.addons();
    const key = name + "|" + (s ? s.title : "") + "|" + adds.join(",");
    el.hidden = false;
    if (el.dataset.key === key) return;            // опрос идёт часто: не пересобирать то же самое
    el.dataset.key = key;
    const agent = name ? `<span>${esc(s ? this.label(s) : "🤖 " + name)}</span><small>агент чата</small><button type="button" data-agent-off title="Открепить агента: дальше чат без его инструкции" aria-label="Открепить агента">✕</button>` : "";
    const chips = adds.map(n => { const a = known.find(x => x.name === n);
      return `<span class="ag-chip">${esc(a ? this.label(a) : "🔌 " + n)}<button type="button" data-addon-off="${esc(n)}" title="Отключить дополнение" aria-label="Отключить дополнение">✕</button></span>`; }).join("");
    el.innerHTML = agent + (chips ? `<small>${name ? "+ " : ""}дополнения</small>${chips}` : "");
  },
};
