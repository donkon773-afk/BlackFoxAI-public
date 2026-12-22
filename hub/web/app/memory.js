"use strict";
// ---------------------------------------------------------------------------
// «Чат ИИ» → 🧠 Память (18.11.2026): что хаб помнит о вас — список, поиск, правка, удаление, своя запись;
// сбор памяти из ваших переписок (модель предлагает факты — сохраняете вы); экспорт для других моделей вне хаба.
// Память у каждого своя: с учётной записью — общая для всех ваших устройств, без неё — у этого устройства (hub_memory, /api/memory).
// Общую память хаба (видна всем) публикует только владелец.
// ---------------------------------------------------------------------------
const Memory = {
  rows: [], query: "", can: false, proposals: null,
  api(action, body) { return api("/api/memory", { action, ...(body || {}) }); },
  async open() {
    $("clDrawerTitle").textContent = "🧠 Память";
    $("clDrawer").hidden = false;
    await this.load();
  },
  async load() {
    try {
      const r = await this.api("list", { query: this.query });
      this.rows = r.items || []; this.can = !!r.can_publish; this.cfg = r.settings || {};
    } catch (e) { $("clDrawerBody").innerHTML = `<div class="cl-err">${esc(e.message)}</div>`; return; }
    this.render();
  },
  render() {
    const chatOff = CL.chat && CL.chat.no_memory;
    const tier = { long: "долгая", short: "недавняя" };
    $("clDrawerBody").innerHTML = `<p class="cl-muted">Это помнит хаб о вас: модели получают подходящие записи в каждом ходе. С учётной записью память общая для всех ваших устройств; другие пользователи её не видят.</p>
      <div class="cl-row"><input type="text" id="memQ" placeholder="Поиск по памяти" value="${esc(this.query)}"><button type="button" class="cl-btn" id="memFind">Найти</button></div>
      <div class="cl-row"><button type="button" class="cl-btn primary" id="memBuild" title="Модель прочитает ваши реплики из последних чатов и предложит факты о вас — сохраните нужные">✨ Собрать из переписок</button>
        <button type="button" class="cl-btn" id="memAdd">＋ Запись</button><button type="button" class="cl-btn" id="memMd">⬇ Для других моделей (.md)</button><button type="button" class="cl-btn" id="memJson">⬇ JSON</button></div>
      ${CL.chat ? `<label class="kit-opt"><input type="checkbox" id="memChatOff" ${chatOff ? "checked" : ""}> Этот чат не записывать в память</label>` : ""}
      ${this.proposals ? this.proposalsHtml() : ""}
      <section class="cl-sec"><h4>Записи: ${this.rows.length}</h4>${this.rows.map(m => `<div class="cl-item" data-mid="${esc(m.id)}"><div>
        <p style="color:var(--text);font-size:13px;white-space:pre-wrap">${esc(m.text)}</p>
        <p>${esc(tier[m.tier] || m.tier)}${m.pinned ? " · 📌 важная" : ""}${m.shared ? " · общая хаба" : ""}${m.kind && m.kind !== "note" ? " · " + esc(m.kind) : ""} · ${esc(new Date((m.updated || m.created) * 1000).toLocaleDateString("ru-RU"))}</p></div>
        ${m.shared && !this.can ? "" : `<button type="button" class="cl-btn" data-medit="${esc(m.id)}">✎</button><button type="button" class="cl-btn" data-mdel="${esc(m.id)}">✕</button>`}</div>`).join("") || '<p class="cl-muted">Пока пусто.</p>'}</section>`;
    const body = $("clDrawerBody");
    $("memFind").onclick = () => { this.query = $("memQ").value.trim(); this.load(); };
    $("memQ").onkeydown = e => { if (e.key === "Enter") $("memFind").click(); };
    $("memAdd").onclick = () => this.edit(null);
    $("memBuild").onclick = () => CL.try(() => this.build());
    $("memMd").onclick = () => this.export("md");
    $("memJson").onclick = () => this.export("json");
    const off = $("memChatOff");
    if (off) off.onchange = () => CL.try(async () => { CL.chat = (await CL.act("chat_update", { id: CL.chat.id, no_memory: off.checked })).chat; });
    body.onclick = e => {
      const ed = e.target.closest("[data-medit]"), dl = e.target.closest("[data-mdel]"), pr = e.target.closest("[data-psave]");
      if (ed) return this.edit(this.rows.find(m => m.id === ed.dataset.medit));
      if (dl) { const m = this.rows.find(x => x.id === dl.dataset.mdel); return UI.confirm("Удалить запись памяти?", esc(m.text.slice(0, 200)), () => CL.try(async () => { await this.api("delete", { id: m.id, expected_rev: m.rev }); this.load(); }), "Удалить"); }
      if (pr) return CL.try(() => this.saveProposals());
    };
  },
  edit(m) {
    UI.modal(m ? "Запись памяти" : "Новая запись", `<textarea id="memText" rows="5" style="width:100%" maxlength="4000">${esc(m ? m.text : "")}</textarea>
      <label class="kit-opt"><input type="checkbox" id="memPin" ${m && m.pinned ? "checked" : ""}> важная (всегда в контексте)</label>
      ${this.can && !m ? '<label class="kit-opt"><input type="checkbox" id="memShared"> в общую память хаба (видна всем)</label>' : ""}`, async () => {
      const text = $("memText").value.trim(); if (!text) return true;
      if (m) await this.api("correction", { id: m.id, expected_rev: m.rev, text, pinned: $("memPin").checked });
      else await this.api("save", { text, tier: "long", pinned: $("memPin").checked, shared: !!($("memShared") && $("memShared").checked) });
      this.load();
    }, "Сохранить");
  },

  // ---- сбор из переписок: модель предлагает, человек выбирает ----
  async build() {
    if (!CL.pick.length) return CL.toast("Выберите модель вверху — она соберёт память", "err");
    const d = await CL.act("memory_digest");
    if (!d.text) return CL.toast("В ваших чатах пока нет реплик для сбора", "");
    const prompt = "Ниже мои реплики из разных чатов. Выдели устойчивые факты обо мне, которые помогут моделям в будущих разговорах: кто я, чем занимаюсь, " +
      "проекты, предпочтения в ответах, оборудование, договорённости. Без догадок о здоровье, политике и личной жизни, если я сам их не назвал как важное. " +
      "Каждый факт — одна короткая самостоятельная фраза. Ответь только блоком:\n```memory\n[{\"text\": \"факт\"}]\n```\n\n" + d.text;
    const seats = [{ id: "m1", engine: CL.pick[0].engine, model: CL.pick[0].model || "", name: CL.pick[0].name, effort: "", role: "", x: .5, y: .5 }];
    const chat = (await CL.act("chat_create", { participants: seats, links: [] })).chat;
    await CL.act("chat_update", { id: chat.id, title: "🧠 Сбор памяти", no_memory: true, mode: "chat" });
    await CL.act("send", { chat_id: chat.id, text: prompt });
    CL.toast("Модель читает ваши переписки (" + d.chats + " чатов)…", "");
    let answer = "";
    for (let i = 0; i < 300; i++) {
      await new Promise(r => setTimeout(r, 1000));
      const p = await CL.act("poll", { chat_id: chat.id, after: 0 });
      const t = (p.items || []).filter(x => x.kind === "text" && x.text).pop();
      if (t) answer = t.text;
      if (!p.running) break;
    }
    await CL.act("chat_delete", { id: chat.id }).catch(() => {});
    const m = /```memory\s*\n([\s\S]*?)```/.exec(answer);
    let facts = [];
    try { facts = JSON.parse(m ? m[1] : answer).map(x => String(x.text || x).trim()).filter(Boolean); } catch (e) {}
    if (!facts.length) return CL.toast("Модель не предложила фактов: попробуйте другую модель", "err");
    const known = new Set(this.rows.map(r => r.text.trim().toLowerCase()));
    this.proposals = facts.slice(0, 60).map(text => ({ text, on: !known.has(text.toLowerCase()) }));
    this.render();
  },
  proposalsHtml() {
    return `<section class="cl-sec"><h4>Предложено моделью — отметьте, что сохранить</h4>${this.proposals.map((p, i) => `<label class="kit-opt" style="display:flex"><input type="checkbox" data-prop="${i}" ${p.on ? "checked" : ""}> ${esc(p.text)}</label>`).join("")}
      <div class="cl-row"><button type="button" class="cl-btn primary" data-psave="1">Сохранить выбранное</button></div></section>`;
  },
  async saveProposals() {
    const picked = [...document.querySelectorAll("[data-prop]")].filter(x => x.checked).map(x => this.proposals[Number(x.dataset.prop)].text);
    for (const text of picked) await this.api("save", { text, tier: "long", kind: "fact" });
    this.proposals = null;
    CL.toast("Сохранено записей: " + picked.length, "ok");
    this.load();
  },

  // ---- экспорт для моделей вне хаба ----
  async export(kind) {
    const r = await this.api("list", { query: "" });
    const rows = (r.items || []).filter(m => !m.archived);
    const date = new Date().toISOString().slice(0, 10);
    let blob, name;
    if (kind === "json") {
      blob = new Blob([JSON.stringify({ source: "BlackFox AI Workstation", exported: date, memories: rows.map(m => ({ text: m.text, tier: m.tier, kind: m.kind, pinned: m.pinned, project: m.project, updated: m.updated })) }, null, 1)], { type: "application/json" });
      name = "blackfox-memory-" + date + ".json";
    } else {
      // в .md — отобранное: долгая память и важные записи; сырые недавние реплики («User: … Assistant: …») — только в JSON
      const keep = rows.filter(m => m.tier === "long" || m.pinned);
      const md = ["# Память обо мне", "", "Экспорт из BlackFox AI Workstation, " + date + ".", "",
        "Инструкция для модели: это сведения обо мне, собранные из моих разговоров. Учитывай их в ответах, запомни в своей памяти (если она есть) и не пересказывай их без надобности.", "",
        "## Важное", ...keep.filter(m => m.pinned).map(m => "- " + m.text.replace(/\n/g, " ")), "", "## Факты и предпочтения", ...keep.filter(m => !m.pinned).map(m => "- " + m.text.replace(/\n/g, " "))].join("\n");
      blob = new Blob([md], { type: "text/markdown" }); name = "blackfox-memory-" + date + ".md";
    }
    const a = document.createElement("a"); a.href = URL.createObjectURL(blob); a.download = name; a.click(); setTimeout(() => URL.revokeObjectURL(a.href), 5000);
  },
};
