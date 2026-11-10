/* Студия: полная настройка режима работы моделей. Ветки не соприкасаются, у каждой свои круги.
   Окно правит ту же схему, что и карта: каждое изменение сразу уходит через saveGraph и видно на нейронах.
   Проверки здесь только для подсказок, последнее слово всегда за clean_flow на сервере. */
const StudioMode = {
  MAX_RUNS: 40, MAX_ROUNDS: 10,
  get ui() { return StudioUI; },
  get chat() { return StudioUI.chat; },
  newId() { return "b" + Math.random().toString(36).slice(2, 10).replace(/[^a-z0-9]/g, "x"); },
  blank(name) { return { id: this.newId(), name, rounds: 1, carry: "all", stop: "", note: "" }; },
  // Схема без своих настроек получает первую ветку только при первой правке: просмотр окна чат не меняет.
  ensure() {
    const c = this.chat;
    if (c.branches?.length) return;
    const first = this.blank("Основная");
    c.branches = [first];
    c.participants.forEach(s => { s.branch = first.id; });
  },
  commit() { const c = this.chat; this.ui.saveGraph(c.participants, c.links); this.refresh(); },
  runs(branches = this.chat.branches || [], seats = this.chat.participants) {
    return branches.length ? branches.reduce((sum, b) => sum + b.rounds * seats.filter(s => s.branch === b.id).length, 0) : seats.length;
  },
  // Уровни ветки: кто работает одновременно.
  layers(seats, links) {
    const done = new Set(), out = [];
    let rest = seats;
    while (rest.length) {
      const ready = rest.filter(s => links.every(l => l[1] !== s.id || !seats.some(x => x.id === l[0]) || done.has(l[0])));
      if (!ready.length) break;
      out.push(ready);
      ready.forEach(s => done.add(s.id));
      rest = rest.filter(s => !ready.includes(s));
    }
    return out;
  },
  plan(b) {
    const c = this.chat, seats = c.branches?.length ? c.participants.filter(s => s.branch === b.id) : c.participants;
    if (!seats.length) return "Пусто: перенесите сюда модель.";
    const mark = { first: " (только первый круг)", later: " (со второго круга)", last: " (итог)" };
    const step = this.layers(seats, c.links).map(layer => layer.map(s => s.name + (mark[s.when] || "")).join(" + ")).join(" → ");
    const name = id => c.participants.find(s => s.id === id)?.name || id;
    const back = (c.loops || []).filter(l => seats.some(s => s.id === l[0])).map(l => name(l[0]) + " ↺ " + name(l[1]));
    return [step, b.rounds > 1 ? `кругов: ${b.rounds}` : "", back.length ? "на следующий круг: " + back.join(", ") : "", b.stop ? `стоп по слову «${b.stop}»` : ""].filter(Boolean).join(" · ");
  },
  seatRow(s, branches) {
    const G = StudioGraph, pick = (f, rows, value) => `<select data-seat="${esc(s.id)}" data-sf="${f}" aria-label="${esc(s.name)}: ${f === "branch" ? "ветка" : f === "when" ? "когда работает" : "что получает"}">${rows.map(([k, v]) => `<option value="${esc(k)}" ${k === value ? "selected" : ""}>${esc(v)}</option>`).join("")}</select>`;
    return `<div class="st-mode-seat"><b>${esc(s.name)}</b>${pick("when", Object.entries(G.WHEN), s.when || "every")}${pick("sees", Object.entries(G.SEES), s.sees || "all")}${branches.length > 1 ? pick("branch", branches.map(b => [b.id, b.name]), s.branch) : ""}</div>`;
  },
  card(b, branches) {
    const seats = this.chat.branches?.length ? this.chat.participants.filter(s => s.branch === b.id) : this.chat.participants;
    return `<section class="st-mode-branch" data-branch="${esc(b.id)}">
      <div class="st-form"><label>Название<input data-bf="name" maxlength="60" value="${esc(b.name)}"></label>
        <label>Кругов<input data-bf="rounds" type="number" min="1" max="${this.MAX_ROUNDS}" value="${Number(b.rounds)}"></label>
        <label>Что видят на следующем круге<select data-bf="carry"><option value="all" ${b.carry === "all" ? "selected" : ""}>Ответы всех участников ветки</option><option value="links" ${b.carry === "links" ? "selected" : ""}>Только по обратным связям</option></select></label>
        <label>Остановиться раньше, если в ответе есть слово<input data-bf="stop" maxlength="80" value="${esc(b.stop)}" placeholder="Например: ГОТОВО"></label>
        <label class="wide">Инструкция для следующих кругов<textarea data-bf="note" rows="2" maxlength="1000" placeholder="Например: найди слабые места в ответах других и исправь свой">${esc(b.note)}</textarea></label></div>
      ${seats.map(s => this.seatRow(s, branches)).join("") || '<div class="small muted">В ветке нет моделей.</div>'}
      <div class="st-mode-plan small muted" data-plan="${esc(b.id)}">${esc(this.plan(b))}</div>
      ${branches.length > 1 ? `<button class="btn sm ghost" data-do="del-branch" data-id="${esc(b.id)}">Удалить ветку</button>` : ""}</section>`;
  },
  html() {
    const c = this.chat, saved = this.ui.data.settings?.flows || [], branches = c.branches?.length ? c.branches : [Object.assign(this.blank("Основная"), { id: "" })];
    return `<p class="small muted">Ветки не соприкасаются: модели одной ветки не видят ответов другой ни сейчас, ни в следующих сообщениях. Связи между моделями проводятся на схеме, связь назад передаёт ответ на следующий круг.</p>
      ${branches.map(b => this.card(b, branches)).join("")}
      <div class="st-row"><button class="btn sm ghost" data-do="add-branch">+ Ветка</button><button class="btn sm ghost" data-do="arrange">Разложить на схеме</button><span class="grow small muted" id="mdRuns"></span></div>
      <div class="st-form"><label class="wide">Порядок веток<select id="mdRun"><option value="together" ${c.run !== "queue" ? "selected" : ""}>Вместе: идут одновременно, файлы не меняют</option><option value="queue" ${c.run === "queue" ? "selected" : ""}>По очереди: модели могут писать файлы, следующая ветка увидит изменения</option></select></label></div>
      <h4>Мои режимы</h4>
      ${saved.map(f => `<div class="st-item"><div><b>${esc(f.name)}</b><p>моделей: ${f.participants.length}, веток: ${(f.branches || []).length || 1}</p></div><button class="btn sm ghost" data-do="load" data-id="${esc(f.id)}">Применить</button><button class="btn sm ghost" data-do="drop" data-id="${esc(f.id)}" aria-label="Удалить режим ${esc(f.name)}">✕</button></div>`).join("") || '<p class="small muted">Сохранённых режимов пока нет.</p>'}
      <div class="st-row"><input id="mdName" maxlength="60" placeholder="Название режима" aria-label="Название режима"><button class="btn sm" data-do="save">Сохранить режим</button></div>`;
  },
  open() {
    this.active = this.chat.id;
    const body = StudioDialogs.shell("Свой режим работы", "", this.html());
    body.onchange = e => this.ui.try(() => this.change(e.target));
    body.onclick = e => { const b = e.target.closest("[data-do]"); if (b) this.ui.try(() => this.action(b)); };
    this.refresh();
  },
  // Схема изменилась вне окна: откат сервера, другое устройство, другой чат. Окно не должно показывать устаревшее.
  sync() {
    const dlg = $("stDialog");
    if (!dlg?.open || !$("mdRuns")) return;
    if (this.chat?.id !== this.active) return dlg.close();
    this.open();
  },
  // Сводка обновляется без перестройки окна: иначе терялись бы фокус и прокрутка.
  refresh() {
    const dlg = $("stDialog");
    if (!dlg?.open || !$("mdRuns")) return;
    const c = this.chat, runs = this.runs();
    $("mdRuns").textContent = `До ${runs} запусков моделей на сообщение из ${this.MAX_RUNS}`;
    dlg.querySelectorAll("[data-plan]").forEach(n => { const b = (c.branches || []).find(x => x.id === n.dataset.plan) || { rounds: 1, stop: "" }; n.textContent = this.plan(b); });
  },
  change(el) {
    const c = this.chat;
    if (c?.id !== this.active) return this.sync();
    if (el.id === "mdRun") { c.run = el.value; return this.commit(); }
    if (el.dataset.sf) return this.seatField(el);
    if (!el.dataset.bf) return;
    const had = !!c.branches?.length;
    this.ensure();
    const id = el.closest("[data-branch]").dataset.branch, b = had ? c.branches.find(x => x.id === id) : c.branches[0], f = el.dataset.bf;
    if (!b) return this.open();             // ветку убрали с другого устройства: первую молча не меняем
    if (f === "rounds") {
      const n = Math.min(this.MAX_ROUNDS, Math.max(1, Math.round(Number(el.value)) || 1)), sum = this.runs(c.branches.map(x => x === b ? { ...x, rounds: n } : x));
      if (sum > this.MAX_RUNS) { el.value = b.rounds; return UI.toast(`Получится ${sum} запусков моделей, можно до ${this.MAX_RUNS}`, "err"); }
      b.rounds = n; el.value = n;
    } else b[f] = f === "name" ? el.value.trim() || b.name : el.value;
    if (f === "name") el.value = b.name;
    this.commit();
    if (!had) this.open();                  // первая правка создала ветку: карточка получает её настоящий id
  },
  seatField(el) {
    const c = this.chat, seat = c.participants.find(s => s.id === el.dataset.seat), f = el.dataset.sf;
    if (!seat) return;
    if (f === "branch") { StudioGraph.moveSeat(seat.id, el.value); return this.open(); }
    const had = !!c.branches?.length;
    this.ensure();
    if (el.value === "every" || el.value === "all") delete seat[f]; else seat[f] = el.value;
    this.commit();
    if (!had) this.open();
  },
  async action(b) {
    const ui = this.ui, c = this.chat;
    if (c?.id !== this.active) return this.sync();
    switch (b.dataset.do) {
      case "add-branch":
        this.ensure();
        if (c.branches.length >= 8) return UI.toast("В схеме до 8 веток", "err");
        c.branches.push(this.blank("Ветка " + (c.branches.length + 1)));
        this.commit();
        return this.open();
      case "del-branch": {
        const rest = c.branches.filter(x => x.id !== b.dataset.id), to = rest[0];
        const sum = this.runs(rest, c.participants.map(s => s.branch === b.dataset.id ? { ...s, branch: to.id } : s));
        if (sum > this.MAX_RUNS) return UI.toast(`Получится ${sum} запусков моделей, можно до ${this.MAX_RUNS}: уменьшите число кругов`, "err");
        c.participants.forEach(s => { if (s.branch === b.dataset.id) s.branch = to.id; });
        c.branches = rest;
        this.commit();
        return this.open();
      }
      case "arrange": this.arrange(); return this.commit();
      case "save": {
        const name = $("mdName").value.trim();
        if (!name) return UI.toast("Назовите режим", "err");
        ui.data.settings = (await ui.act("flow_save", { name, ...ui.graphOf(c) })).settings;
        UI.toast("Режим «" + esc(name) + "» сохранён");
        return this.open();
      }
      case "load": {
        const f = ui.data.settings.flows.find(x => x.id === b.dataset.id);
        if (!f) return;
        if (ui.running) return UI.toast("Дождитесь конца работы или остановите её", "err");
        ui.selected = "";
        ui.saveGraph(JSON.parse(JSON.stringify(f.participants)), JSON.parse(JSON.stringify(f.links)), JSON.parse(JSON.stringify({ loops: f.loops || [], branches: f.branches || [], run: f.run || "together" })));
        UI.toast("Режим «" + esc(f.name) + "» применён");
        return this.open();
      }
      case "drop":
        if (!confirm("Удалить сохранённый режим?")) return;
        ui.data.settings = (await ui.act("flow_delete", { id: b.dataset.id })).settings;
        return this.open();
    }
  },
  // Дорожка на ветку: слева направо по уровням, внутри уровня сверху вниз.
  arrange() {
    const c = this.chat, plans = c.branches?.length ? c.branches : [{ id: "" }];
    plans.forEach((b, i) => {
      const seats = c.branches?.length ? c.participants.filter(s => s.branch === b.id) : c.participants;
      const layers = this.layers(seats, c.links), lane = 1 / plans.length;
      layers.forEach((layer, depth) => layer.forEach((s, j) => {
        s.x = layers.length > 1 ? .12 + .76 * depth / (layers.length - 1) : .5;
        s.y = Math.max(0, Math.min(1, lane * (i + .5) + (j - (layer.length - 1) / 2) * lane * .8 / Math.max(layer.length, 1)));
      }));
    });
  },
};
StudioUI.graphChanged = () => StudioMode.sync();
