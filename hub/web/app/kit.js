"use strict";
// «Чат ИИ» → 🧰 Набор моделей (18.11.2026): у каждой выбранной модели свои скиллы, коннекторы (MCP) и внешние агенты —
// другие модели хаба, которых она спрашивает инструментом ask_model. Пустой выбор скиллов и коннекторов — «все доступные».
// Хранится в нейроне чата (kit), проверяет сервер (studio_core.clean_kit). Скиллы и коннекторы — у админов хаба.
const Kit = {
  open() {
    if (!CL.pick.length) return CL.toast("Сначала выберите модель", "err");
    const d = CL.data, reg = d.registry || {}, skills = (reg.skills || []).filter(s => s.enabled), conns = (d.settings.connectors || []).filter(c => c.enabled);
    const models = CL.models().filter(m => m.ready);
    const box = (p, i) => {
      const kit = p.kit || {}, sk = kit.skills, cn = kit.connectors, ag = (kit.agents || []).map(a => a.engine + "|" + (a.model || ""));
      const check = (list, name, attr) => `<label class="kit-opt"><input type="checkbox" data-${attr}="${i}" value="${esc(name)}" ${list === undefined || list === null || list.includes(name) ? "checked" : ""}> ${esc(name)}</label>`;
      return `<section class="cl-sec kit-model"><h4>${esc(p.name)}</h4>
        ${d.restricted ? "" : `<p class="cl-muted">Скиллы${sk ? "" : " — все включённые"}</p><div class="kit-grid">${skills.map(s => check(sk, s.name, "sk")).join("") || '<span class="cl-muted">Скиллов нет</span>'}</div>
        <p class="cl-muted">Коннекторы MCP${cn ? "" : " — все включённые"} <span>(работают в режимах с инструментами)</span></p><div class="kit-grid">${conns.map(c => check(cn, c.name, "cn")).join("") || '<span class="cl-muted">Коннекторов нет</span>'}</div>`}
        <p class="cl-muted">Внешние агенты — кого эта модель может спросить (до 4)</p>
        <div class="kit-grid">${models.filter(m => !(m.engine === p.engine && (m.model || "") === (p.model || ""))).map(m => `<label class="kit-opt"><input type="checkbox" data-ag="${i}" value="${esc(m.engine + "|" + (m.model || ""))}" data-name="${esc(m.name)}" ${ag.includes(m.engine + "|" + (m.model || "")) ? "checked" : ""}> ${esc(m.name)}</label>`).join("")}</div></section>`;
    };
    $("clDrawerTitle").textContent = "🧰 Набор моделей";
    $("clDrawerBody").innerHTML = `<p class="cl-muted">Своё у каждой модели этого чата. Внешний агент отвечает на вопрос модели одним ответом, без инструментов; облачный — тратит его ключ и лимит.</p>`
      + CL.pick.map(box).join("") + `<div class="cl-row"><span class="cl-grow"></span><button type="button" class="cl-btn primary" id="kitSave">Сохранить</button></div>`;
    $("clDrawer").hidden = false;
    $("kitSave").onclick = () => CL.try(async () => {
      const root = $("clDrawerBody");
      CL.pick = CL.pick.map((p, i) => {
        const pick = attr => [...root.querySelectorAll(`[data-${attr}="${i}"]`)];
        const kit = {};
        if (!d.restricted) {
          const s = pick("sk"), c = pick("cn");
          if (s.length && s.some(x => !x.checked)) kit.skills = s.filter(x => x.checked).map(x => x.value);
          if (c.length && c.some(x => !x.checked)) kit.connectors = c.filter(x => x.checked).map(x => x.value);
        }
        const agents = pick("ag").filter(x => x.checked).slice(0, 4).map(x => { const [engine, model] = x.value.split("|"); return { engine, model: model || "", name: x.dataset.name }; });
        if (agents.length) kit.agents = agents;
        const out = { ...p }; delete out.kit;
        return Object.keys(kit).length ? { ...out, kit } : out;
      });
      await CL.applyPick();
      $("clDrawer").hidden = true;
      CL.toast("Набор сохранён", "ok");
    });
  },
};
