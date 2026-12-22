"use strict";
// ---------------------------------------------------------------------------
// «Чат ИИ» → рабочая среда (25.11.2026): то, что делает чат местом для работы и кода, а не только перепиской.
// Команды «/», агенты и файлы «@» в поле ввода, очередь сообщений во время хода, правка и повтор своего сообщения (rewind),
// план работы модели (инструмент todo → chat.todo), карточки правок как diff и команд как терминал, вкладка «Изменения»
// (ветка чата: diff, коммит, влить), строка режима под полем ввода, клавиши, черновики, переименование и экспорт чата.
// Права и исполнение по-прежнему решает хаб: здесь только показ и вызовы /api/app. Все тексты — через esc().
// ---------------------------------------------------------------------------
const Work = {
  queue: [], held: false, pal: null, palIdx: 0, recall: -1, recallText: "", dirCache: new Map(), changed: null, changedFor: "",
  TOOL_ICON: { run_command: "⌨", edit_file: "✎", write_file: "✚", delete_file: "🗑", read_file: "📄", list_dir: "📁", search: "🔎", find_files: "🔎", git_diff: "±",
    todo: "📋", browser: "🌐", connector: "🔌", computer: "🖥", ask_model: "🤝", attachment: "📎", use_skill: "🧩", skill_file: "🧩", skill_copy: "🧩" },
  MODE_SHORT: { chat: "Разговор", plan: "Чтение", default: "Спрашивать", acceptEdits: "Правки сам", bypass: "Без подтверждений", parallelFiles: "Параллельно" },

  // ---- команды ----
  commands() {
    const pane = (name, tab, about) => ({ name, about, run: () => CL.togglePane(true, tab) });
    const list = [
      { name: "new", about: "новый чат", run: () => $("clNew").click() },
      { name: "model", about: "выбрать модель", run: () => CL.toggleMenu(true) },
      { name: "mode", hint: "chat | plan | ask | edits", about: "режим: разговор, только чтение, спрашивать, принимать правки", run: a => this.setMode({ ask: "default", edits: "acceptEdits", read: "plan" }[a] || a) },
      { name: "stop", about: "остановить работу модели", run: () => CL.running && $("clStop").click() },
      { name: "retry", about: "повторить последний запрос заново", run: () => this.rewindLast(true) },
      { name: "edit", about: "вернуться к последнему сообщению и исправить его", run: () => this.rewindLast(false) },
      pane("diff", "changes", "изменения в ветке чата: diff, коммит, влить"),
      pane("files", "files", "файлы чата и рабочей папки"),
      pane("term", "term", "команды, которые выполняла модель"),
      pane("context", "context", "окно контекста и расход токенов"),
      pane("browser", "browser", "встроенный браузер"),
      pane("artifacts", "artifacts", "артефакты чата"),
      { name: "compact", about: "сжать контекст: ранняя часть разговора заменяется сводкой", run: () => this.compact(false) },
      { name: "sh", hint: "команда", about: "выполнить команду в рабочей папке чата (то же — «!команда»)", run: a => a ? this.shell(a) : CL.togglePane(true, "term") },
      { name: "rename", hint: "название", about: "переименовать чат", run: a => this.rename(CL.chat && CL.chat.id, a) },
      { name: "export", about: "скачать чат в Markdown", run: () => this.exportChat() },
      { name: "memory", about: "память хаба о вас", run: () => $("clMem").click() },
      { name: "tools", about: "инструменты без ИИ: текст, расчёты, таблицы, файлы, цепочки", run: a => typeof Toolbox !== "undefined" ? Toolbox.openInChat(a) : CL.togglePane(true, "toolbox") },
      { name: "plugins", about: "браузер, коннекторы, скиллы, плагины", run: () => $("clTools").click() },
      { name: "help", about: "команды и клавиши", run: () => this.help() },
    ];
    const reg = (CL.data && CL.data.registry) || {}, seen = new Set(list.map(c => c.name));
    const ext = [];
    for (const c of reg.commands || []) if (c.name && c.enabled !== false && c.user_invocable !== false && !seen.has(c.name)) { seen.add(c.name); ext.push({ name: c.name, hint: c.argument_hint || "", about: c.description || "команда", send: true }); }
    for (const s of reg.skills || []) if (s.name && s.enabled !== false && s.user_invocable !== false && !seen.has(s.name)) { seen.add(s.name); ext.push({ name: s.name, hint: s.argument_hint || "", about: (s.pin ? "агент · " : s.addon ? "дополнение · " : "скилл · ") + (s.description || ""), send: true }); }
    return list.concat(ext);
  },
  // Набранная строка «/имя аргументы»: своя команда исполняется здесь и на хаб не уходит. -> true, если обработана
  runSlash(text) {
    if (/^![^\s!]/.test(text.trim()) && this.canShell()) { this.shell(text.trim().slice(1)); return true; }     // «!команда» — в терминал, как в Claude Code
    const m = /^\/([\w:а-яё.-]+)(?:\s+([\s\S]*))?$/i.exec(text.trim()); if (!m) return false;
    const c = this.commands().find(x => x.name === m[1].toLowerCase() && !x.send); if (!c) return false;
    CL.try(() => c.run((m[2] || "").trim()));
    return true;
  },
  setMode(id) {
    const sel = $("clMode"), ok = [...sel.options].some(o => o.value === id);
    if (sel.hidden || !ok) return CL.toast(id ? "Этот режим вам недоступен" : "Режимы: chat, plan, ask, edits", "err");
    sel.value = id; sel.dispatchEvent(new Event("change"));
    this.renderBar();
  },
  cycleMode() {
    const ids = [...$("clMode").options].map(o => o.value).filter(v => v !== "parallelFiles" && v !== "bypass");
    if ($("clMode").hidden || ids.length < 2) return;
    this.setMode(ids[(ids.indexOf($("clMode").value) + 1) % ids.length]);
  },

  // ---- палитра над полем ввода: «/» — команды, «@» — агенты и дополнения (супер-админ), затем файлы рабочей папки ----
  token() {
    const ta = $("clText"), head = ta.value.slice(0, ta.selectionStart);
    const slash = /^\/([\w:а-яё.-]*)$/i.exec(head);
    if (slash) return { kind: "cmd", q: slash[1].toLowerCase(), start: 0 };
    const at = /(^|\s)@([^\s@]*)$/.exec(head);
    if (at && CL.data && !CL.data.restricted) return { kind: "at", q: at[2], start: head.length - at[2].length - 1 };
    return null;
  },
  // исполнители для «@»: те же агенты и дополнения, что в меню 🤖 (agents.js), с русским названием и пояснением
  executors(q) {
    if (typeof Agents === "undefined" || !Agents.allowed()) return [];
    const hit = s => !q || s.name.toLowerCase().includes(q) || (s.title || "").toLowerCase().includes(q);
    const rows = [];
    for (const s of Agents.list().filter(hit)) rows.push({ label: Agents.label(s), about: "агент · " + (s.description || "закрепится за чатом и будет действовать в каждом ответе"), agent: s.name });
    for (const s of Agents.addons().filter(hit)) rows.push({ label: Agents.label(s), about: "дополнение · " + (s.description || "подключится к чату рядом с агентом"), addon: s.name });
    return rows.slice(0, 20);
  },
  async refreshPalette() {
    const tk = this.token(), box = $("clPalette");
    if (!tk) { this.pal = null; box.hidden = true; return; }
    let rows = [];
    if (tk.kind === "cmd") {
      rows = this.commands().filter(c => c.name.toLowerCase().startsWith(tk.q) || (tk.q.length > 1 && c.name.toLowerCase().includes(tk.q)))
        .slice(0, 40).map(c => ({ label: "/" + c.name, hint: c.hint || "", about: c.about, cmd: c }));
    } else {
      rows = this.executors(tk.q.toLowerCase());
      if (CL.chat) {
        const cut = tk.q.lastIndexOf("/"), dir = cut < 0 ? "" : tk.q.slice(0, cut), name = tk.q.slice(cut + 1).toLowerCase();
        const list = await this.dir(dir);
        if (this.token()?.q !== tk.q) return;         // пока шёл запрос, набрали дальше
        rows = rows.concat(list.filter(e => e.name.toLowerCase().includes(name)).sort((a, b) => (b.type === "dir") - (a.type === "dir") || a.name.toLowerCase().indexOf(name) - b.name.toLowerCase().indexOf(name))
          .slice(0, 40).map(e => ({ label: (e.type === "dir" ? "📁 " : "📄 ") + e.name, about: e.type === "dir" ? "папка" : "", path: (dir ? dir + "/" : "") + e.name, isDir: e.type === "dir" })));
      }
    }
    this.pal = { tk, rows }; this.palIdx = Math.min(this.palIdx, Math.max(0, rows.length - 1));
    box.hidden = false;
    box.innerHTML = rows.map((r, i) => `<button title="${esc(r.cmd ? "Выбрать команду: " + (r.about || r.label) : r.agent ? "Выбрать агента для чата: " + r.label : r.addon ? "Подключить дополнение к чату: " + r.label : r.isDir ? "Открыть список файлов в папке: " + r.path : "Вставить ссылку на файл в сообщение: " + r.path)}" type="button" class="wk-opt${i === this.palIdx ? " on" : ""}" data-pi="${i}"><b>${esc(r.label)}</b>${r.hint ? `<i>${esc(r.hint)}</i>` : ""}<span>${esc(r.about || "")}</span></button>`).join("")
      || `<div class="wk-none">${tk.kind === "cmd" ? "Такой команды нет — сообщение уйдёт модели как есть." : this.executors("").length ? "Ничего не найдено: ни агентов, ни дополнений, ни файлов." : "В рабочей папке ничего не найдено."}</div>`;
    box.querySelector(".on")?.scrollIntoView({ block: "nearest" });
  },
  async dir(path) {
    const key = CL.chat.id + "|" + path, hit = this.dirCache.get(key);
    if (hit && Date.now() - hit.at < 15000) return hit.rows;
    let rows = [];
    try { rows = (await CL.act("files_tree", { chat_id: CL.chat.id, path })).entries || []; } catch (e) {}
    this.dirCache.set(key, { at: Date.now(), rows });
    return rows;
  },
  pickPalette(i) {
    const p = this.pal, r = p && p.rows[i]; if (!r) return;
    const ta = $("clText"), tail = ta.value.slice(ta.selectionStart);
    if (r.agent || r.addon) {
      // выбор исполнителя убирает «@…» из текста и закрепляет его так же, как меню 🤖 (функции agents.js)
      ta.value = ta.value.slice(0, p.tk.start) + tail;
      ta.setSelectionRange(p.tk.start, p.tk.start);
      this.palIdx = 0; this.closePalette(); this.saveDraft();
      CL.try(() => r.agent ? Agents.pick(r.agent) : Agents.toggleAddon(r.addon, true));
      return;
    }
    if (r.cmd) {
      if (!r.cmd.send && !r.cmd.hint) { ta.value = ""; this.closePalette(); this.saveDraft(); return CL.try(() => r.cmd.run("")); }
      ta.value = "/" + r.cmd.name + " "; ta.setSelectionRange(ta.value.length, ta.value.length);
    } else {
      const ins = "@" + r.path + (r.isDir ? "/" : " ");
      ta.value = ta.value.slice(0, p.tk.start) + ins + tail;
      const at = p.tk.start + ins.length; ta.setSelectionRange(at, at);
    }
    ta.focus(); this.palIdx = 0; this.refreshPalette();
  },
  closePalette() { this.pal = null; $("clPalette").hidden = true; },

  // Клавиши поля ввода. -> true: событие обработано, обычная отправка по Enter не нужна
  key(e) {
    const ta = $("clText");
    if (this.pal && this.pal.rows.length) {
      if (e.key === "ArrowDown" || e.key === "ArrowUp") { e.preventDefault(); const n = this.pal.rows.length; this.palIdx = (this.palIdx + (e.key === "ArrowDown" ? 1 : n - 1)) % n; this.refreshPalette(); return true; }
      if ((e.key === "Enter" && !e.shiftKey && !e.isComposing) || e.key === "Tab") {
        const r = this.pal.rows[this.palIdx];
        // точное имя уже набрано — Enter исполняет или отправляет, а не подставляет то же самое ещё раз
        if (!(e.key === "Enter" && r.cmd && ta.value.trim() === "/" + r.cmd.name && (r.cmd.send || r.cmd.hint))) { e.preventDefault(); this.pickPalette(this.palIdx); return true; }
      }
    }
    if (e.key === "Escape") {
      if (this.pal) { e.preventDefault(); e.stopPropagation(); this.closePalette(); return true; }
      if (CL.running && !$("clStop").hidden) { e.preventDefault(); this.held = this.queue.length > 0; $("clStop").click(); this.renderQueue(); return true; }
    }
    if (e.key === "Tab" && e.shiftKey) { e.preventDefault(); this.cycleMode(); return true; }
    if ((e.key === "ArrowUp" || e.key === "ArrowDown") && (!ta.value || (this.recall >= 0 && ta.value === this.recallText)) && !e.shiftKey) {
      const mine = [...CL.items.values()].filter(it => it.kind === "user" && it.text).sort((a, b) => b.seq - a.seq);
      if (!mine.length) return false;
      this.recall = Math.max(-1, Math.min(mine.length - 1, this.recall + (e.key === "ArrowUp" ? 1 : -1)));
      e.preventDefault(); ta.value = this.recallText = this.recall < 0 ? "" : mine[this.recall].text; ta.dispatchEvent(new Event("input"));
      return true;
    }
    return false;
  },

  // ---- очередь: сообщение, набранное во время хода, уйдёт сразу после него ----
  enqueue(text) {
    if (this.queue.length >= 10) return CL.toast("В очереди уже 10 сообщений", "err");
    this.queue.push({ text, files: CL.files.filter(f => f.id && !f.busy), command_actor: HubQueue.actor() });
    CL.files = CL.files.filter(f => f.busy); CL.renderFiles();
    const ta = $("clText"); ta.value = ""; ta.style.height = "auto"; this.saveDraft();
    this.renderQueue();
  },
  renderQueue() { this.keepBottom(() => this.drawQueue()); },
  drawQueue() {
    if (HubQueue.active()) return HubQueue.draw();
    const box = $("clQueue"); box.hidden = !this.queue.length;
    box.innerHTML = this.queue.length ? `<span class="wk-qhead">${this.held ? "⏸ Очередь на паузе" : "⏳ В очереди"}:</span>` + this.queue.map((q, i) => `<span class="wk-q" title="${esc(q.text)}">${esc(q.text.slice(0, 70))}${q.text.length > 70 ? "…" : ""}${q.files.length ? " 📎" + q.files.length : ""}
      <button type="button" data-qedit="${i}" title="Вернуть в поле ввода">✎</button><button type="button" data-qdrop="${i}" title="Убрать из очереди">✕</button></span>`).join("")
      + (this.held && !CL.running ? '<button title="Продолжить отправку сообщений из очереди по порядку" type="button" class="cl-btn" data-qgo="1">Отправить очередь</button>' : "") : "";
  },
  queueClick(e) {
    if (HubQueue.active()) return HubQueue.click(e);
    const b = e.target.closest("button"); if (!b) return;
    if (b.dataset.qgo) { this.held = false; return this.pump(); }
    const i = Number(b.dataset.qedit ?? b.dataset.qdrop), q = this.queue[i]; if (!q) return;
    this.queue.splice(i, 1);
    if (b.dataset.qedit !== undefined) { const ta = $("clText"); ta.value = q.text; ta.dispatchEvent(new Event("input")); ta.focus(); CL.files = CL.files.concat(q.files); CL.renderFiles(); }
    if (!this.queue.length) this.held = false;
    this.renderQueue();
  },
  pump() {
    if (HubQueue.active()) return HubQueue.migrate();
    if (CL.running || CL.sending || this.held || !this.queue.length || !CL.chat) return;
    if ([...CL.items.values()].some(it => it.kind === "approval" && it.status === "pending")) return;
    const q = this.queue.shift();
    CL.files = q.files.concat(CL.files);
    this.renderQueue();
    CL.send(q.text);
  },

  // ---- правка и повтор своего сообщения ----
  rewindLast(resend) {
    const mine = [...CL.items.values()].filter(it => it.kind === "user").sort((a, b) => b.seq - a.seq)[0];
    if (!mine) return CL.toast("В этом чате ещё нет ваших сообщений", "");
    this.rewind(mine.id, resend);
  },
  rewind(id, resend) {
    if (!CL.chat) return;
    if (CL.running) return CL.toast("Сначала остановите работу модели", "err");
    const it = CL.items.get(id), later = [...CL.items.values()].filter(x => it && x.seq > it.seq && (x.kind === "user" || x.kind === "text")).length;
    const go = () => CL.try(async () => {
      const cid = CL.chat.id;
      let r;
      try { r = await CL.act("rewind", { chat_id: cid, item_id: id }); }
      catch (e) { throw /неизвестное действие/.test(e.message) ? new Error("Правка и повтор сообщения заработают после перезапуска хаба: его сервер ещё прежней версии") : e; }
      await CL.open(cid);
      CL.files = (r.files || []).map(f => ({ ...f, pin: false, busy: false })); CL.renderFiles();
      if (resend) return CL.send(r.text);
      const ta = $("clText"); ta.value = r.text; ta.dispatchEvent(new Event("input")); ta.focus();
    });
    const tools = [...CL.items.values()].some(x => it && x.seq > it.seq && x.kind === "tool" && /^(edit_file|write_file|delete_file|run_command|skill_copy)$/.test(x.name));
    if (!later && !tools) return go();
    UI.confirm(resend ? "Повторить запрос заново?" : "Вернуться к этому сообщению?", "Сообщение и всё, что было после него, исчезнет из чата."
      + (tools ? " Файлы и команды, которые модель уже выполнила, не откатываются — смотрите вкладку «Изменения»." : ""), go, resend ? "Повторить" : "Вернуться");
  },

  restoreCode(id) {
    if (!CL.chat) return;
    if (CL.running) return CL.toast("Сначала остановите работу модели", "err");
    if (typeof EvidenceUI === "undefined") return CL.toast("Панель снимков ещё не загрузилась", "err");
    const cid = CL.chat.id;
    return CL.try(() => EvidenceUI.restoreItem(cid, id));
  },

  // ---- лента: действия у сообщений и карточки инструментов ----
  userActs(it) {
    const canRestore = CL.data && !CL.data.restricted && ["super_admin", "dev_admin"].includes(CL.data.role);
    const restore = canRestore ? `<button type="button" data-wrestore="${esc(it.id)}" title="Вернуть код и разговор в новую копию" aria-label="Вернуть код и разговор в новую копию">⤺</button>` : "";
    return `<div class="wk-acts"><button type="button" data-wcopy="${esc(it.id)}" title="Скопировать">⧉</button><button type="button" data-wedit="${esc(it.id)}" title="Изменить разговор и отправить сообщение заново: файлы сохранятся">✎</button><button type="button" data-wretry="${esc(it.id)}" title="Повторить запрос заново: файлы сохранятся">↻</button>${restore}</div>`;
  },
  textActs(it) { return `<button type="button" class="cl-say" data-wcopy="${esc(it.id)}" title="Скопировать ответ">⧉</button>`; },
  logClick(e) {
    const q = s => e.target.closest(s);
    const c = q("[data-wcopy]"), ed = q("[data-wedit]"), rt = q("[data-wretry]"), rs = q("[data-wrestore]");
    if (c) { const it = CL.items.get(c.dataset.wcopy); if (it) this.copy(it.text); return true; }
    if (ed) { this.rewind(ed.dataset.wedit, false); return true; }
    if (rt) { this.rewind(rt.dataset.wretry, true); return true; }
    if (rs) { this.restoreCode(rs.dataset.wrestore); return true; }
    return false;
  },
  copy(text) { (navigator.clipboard ? navigator.clipboard.writeText(String(text || "")) : Promise.reject()).then(() => CL.toast("Скопировано", "ok"), () => CL.toast("Браузер не дал доступ к буферу обмена", "err")); },

  // Карточка хаба: «ключ: значение» и «ключ:\nтекст». Это только показ: исполняется то, что разобрал хаб.
  parseEdit(input) {
    const m = /^path: (.*)\n(?:replace_all: .*\n)?old(?: \([^)\n]*\))?:\n([\s\S]*?)\nnew(?: \([^)\n]*\))?:\n([\s\S]*)$/.exec(input || "");
    return m && { path: m[1], old: m[2], neu: m[3] };
  },
  parseWrite(input) {
    const m = /^path: (.*)\ncontent(?: \([^)\n]*\))?:\n([\s\S]*)$/.exec(input || "");
    return m && { path: m[1], content: m[2] };
  },
  // Построчное сравнение (LCS) для небольших правок; большие показываются как «убрано / добавлено» целиком
  diffLines(a, b) {
    const A = a.split("\n"), B = b.split("\n"), out = [];
    if (A.length * B.length > 250000) return A.map(l => ["-", l]).concat(B.map(l => ["+", l]));
    const n = A.length, m = B.length, T = Array.from({ length: n + 1 }, () => new Uint16Array(m + 1));
    for (let i = n - 1; i >= 0; i--) for (let j = m - 1; j >= 0; j--) T[i][j] = A[i] === B[j] ? T[i + 1][j + 1] + 1 : Math.max(T[i + 1][j], T[i][j + 1]);
    let i = 0, j = 0;
    while (i < n && j < m) {
      if (A[i] === B[j]) { out.push([" ", A[i]]); i++; j++; }
      else if (T[i + 1][j] >= T[i][j + 1]) out.push(["-", A[i++]]);
      else out.push(["+", B[j++]]);
    }
    while (i < n) out.push(["-", A[i++]]);
    while (j < m) out.push(["+", B[j++]]);
    return out;
  },
  diffHtml(rows, limit) {
    const cut = rows.slice(0, limit || 400);
    return `<pre class="wk-diff">${cut.map(([s, l]) => `<span class="${s === "+" ? "add" : s === "-" ? "del" : s === "@" ? "hunk" : s === "h" ? "head" : ""}">${s === "h" || s === "@" ? "" : esc(s)}${esc(l)}</span>`).join("")}${rows.length > cut.length ? `<span class="hunk">… ещё строк: ${rows.length - cut.length}</span>` : ""}</pre>`;
  },
  toolHtml(it) {
    const cls = { ok: "ok", error: "err", running: "run" }[it.status] || "", mark = { ok: "✓", error: "✕", running: "…", interrupted: "⏸" }[it.status] || "";
    const icon = this.TOOL_ICON[it.name] || "🛠", who = it.author_name && CL.pick.length > 1 ? `<em>${esc(it.author_name)}</em>` : "";
    const head = (title, extra) => `<summary><i class="${cls}">${mark}</i>${icon} <b>${title}</b><span>${extra || ""}</span>${who}</summary>`;
    const result = it.result ? `<pre class="wk-out">${esc(it.result)}</pre>` : "";
    if (it.name === "run_command") {
      const cmd = it.input || it.summary || "";
      return `<details class="cl-tool wk-tool wk-term"${it.status === "error" || it.status === "running" ? " open" : ""}>${head("$ " + esc(cmd.split("\n")[0].slice(0, 160)), cmd.includes("\n") ? "· строк: " + cmd.split("\n").length : "")}${cmd.includes("\n") || cmd.length > 160 ? `<pre>${esc(cmd)}</pre>` : ""}${result || (it.status === "running" ? `<pre class="wk-out">${[...CL.items.values()].some(x => x.kind === "approval" && x.status === "pending") ? "ждёт вашего решения — карточка ниже" : "выполняется…"}</pre>` : "")}</details>`;
    }
    if (it.name === "edit_file") {
      const p = this.parseEdit(it.input);
      if (p) {
        const rows = this.diffLines(p.old, p.neu), add = rows.filter(r => r[0] === "+").length, del = rows.filter(r => r[0] === "-").length;
        return `<details class="cl-tool wk-tool"${it.status === "error" ? " open" : ""}>${head(esc(p.path), `<u class="add">+${add}</u> <u class="del">−${del}</u>`)}${this.diffHtml(rows)}${it.status === "error" ? result : ""}</details>`;
      }
    }
    if (it.name === "write_file") {
      const p = this.parseWrite(it.input);
      if (p) return `<details class="cl-tool wk-tool"${it.status === "error" ? " open" : ""}>${head(esc(p.path), `<u class="add">файл целиком · строк: ${p.content.split("\n").length}</u>`)}${this.diffHtml(p.content.split("\n").map(l => ["+", l]), 200)}${it.status === "error" ? result : ""}</details>`;
    }
    if (it.name === "todo") return `<div class="cl-tool wk-tool wk-flat"><summary><i class="${cls}">${mark}</i>${icon} <b>план работы</b><span>${esc(it.result || "обновляется…")}</span>${who}</summary></div>`;
    return `<details class="cl-tool wk-tool">${head(esc(it.name), esc(it.summary || ""))}${it.input ? `<pre>${esc(it.input)}</pre>` : ""}${result}</details>`;
  },

  // ---- план работы модели ----
  // План и очередь меняют высоту ленты: если она была прокручена до конца, конец остаётся на экране
  keepBottom(fn) {
    const log = $("clLog"), pinned = log.scrollHeight - log.scrollTop - log.clientHeight < 120;
    fn();
    if (pinned) log.scrollTop = log.scrollHeight;
  },
  renderTodo() { this.keepBottom(() => this.drawTodo()); },
  drawTodo() {
    const box = $("clTodo"), rows = (CL.chat && Array.isArray(CL.chat.todo) && CL.chat.todo) || [];
    box.hidden = !rows.length;
    if (!rows.length) return;
    const done = rows.filter(r => r.status === "done").length, now = rows.find(r => r.status === "in_progress");
    const open = box.querySelector("details")?.open ?? (this.load("bf.app.todo") !== "0");
    box.innerHTML = `<details${open ? " open" : ""}><summary>📋 План: ${done} из ${rows.length}${now ? ` · <span>${esc(now.text)}</span>` : done === rows.length ? " · готово" : ""}</summary>
      <ol>${rows.map(r => `<li class="${esc(r.status)}"><i>${r.status === "done" ? "✓" : r.status === "in_progress" ? "▸" : "○"}</i>${esc(r.text)}</li>`).join("")}</ol></details>`;
    box.querySelector("details").ontoggle = e => CL.store("bf.app.todo", e.target.open ? "1" : "0");
  },
  load(k) { return CL.load(k); },
  plural(n, one, few, many) { const a = n % 10, b = n % 100; return a === 1 && b !== 11 ? one : a >= 2 && a <= 4 && (b < 12 || b > 14) ? few : many; },

  // ---- строка под полем ввода: папка, режим, изменения ----
  renderBar() {
    const box = $("clWork"); if (!box || !CL.data) return;
    const sel = $("clMode"), modes = sel.hidden ? [] : [...sel.options].map(o => ({ id: o.value, name: this.MODE_SHORT[o.value] || o.textContent, hint: o.title }));
    const proj = CL.chat ? (CL.data.projects || []).find(p => p.id === CL.chat.project_id) : (CL.data.projects || []).find(p => p.id === CL.newProject);
    const tooled = !sel.hidden && sel.value !== "chat";
    const place = proj ? "📁 " + proj.name + (proj.path ? "" : " · без папки") : tooled ? "📁 черновая папка чата" : "";
    const ch = this.changedFor === (CL.chat && CL.chat.id) ? this.changed : null;
    box.innerHTML = (place ? `<span class="wk-place" title="${esc(proj && proj.path ? proj.path : "Рабочая папка задаётся проектом: значок ⚙ у проекта в списке слева")}">${esc(place)}</span>` : "")
      + (modes.length > 1 ? `<span class="wk-modes" role="radiogroup" aria-label="Режим">${modes.map(m => `<button type="button" role="radio" aria-checked="${m.id === sel.value}" class="${m.id === sel.value ? "on" : ""}" data-wmode="${esc(m.id)}" title="${esc(m.hint || "Выбрать режим работы: " + m.name)}">${esc(m.name)}</button>`).join("")}</span>` : "")
      + (ch && ch.n ? `<button type="button" class="wk-chg" data-wchg="1" title="Открыть вкладку «Изменения»">± ${ch.n} ${this.plural(ch.n, "файл", "файла", "файлов")} · ${esc(ch.branch || "")}</button>` : "")
      + `<span class="cl-grow"></span><button type="button" class="wk-help" data-whelp="1" title="Команды и клавиши">/ команды · @ агенты и файлы · ?</button>`;
  },
  async refreshChanges() {
    const chat = CL.chat;
    if (!chat || !CL.data || CL.data.restricted || !chat.session_id) { this.changed = null; this.changedFor = ""; return this.renderBar(); }
    try {
      const r = await CL.act("changes", { chat_id: chat.id });
      if (CL.chat !== chat && CL.chat?.id !== chat.id) return;
      this.changed = r.available ? { n: (r.files || []).length, branch: r.branch } : null; this.changedFor = chat.id;
    } catch (e) { this.changed = null; }
    this.renderBar();
    if (CL.paneOpen && CL.tab === "changes") this.changes($("clPaneBody"));
  },

  // ---- вкладка «Изменения» ----
  async changes(body) {
    if (!CL.chat) { body.innerHTML = '<div class="cl-muted">Изменения появятся, когда модель начнёт править файлы проекта.</div>'; return; }
    if (CL.data.restricted) { body.innerHTML = '<div class="cl-muted">Работа с файлами и ветками доступна администраторам хаба.</div>'; return; }
    const cid = CL.chat.id, r = await CL.act("changes", { chat_id: cid });
    if (!CL.chat || CL.chat.id !== cid || CL.tab !== "changes") return;
    if (!r.available) { body.innerHTML = '<div class="cl-muted">Изменения видны в проектах с репозиторием: там у каждого чата своя ветка, и правки модели не трогают основную, пока вы их не влили. Создайте проект с рабочей папкой (＋ у «Проекты» слева) и выберите режим «Спрашивать» или «Правки сам».</div>'; return; }
    const files = r.files || [], st = { A: "новый", M: "изменён", D: "удалён", R: "переименован" };
    const parts = String(r.diff || "").split(/^(?=diff --git )/m).filter(Boolean);
    const draft = $("wkCommitMsg")?.value || "";
    body.innerHTML = `<div class="cl-row"><b style="flex:1;overflow:hidden;text-overflow:ellipsis">⎇ ${esc(r.branch || "")}</b><button type="button" class="cl-btn" data-wref="1" title="Обновить">⟳</button></div>
      <div class="cl-row"><input title="Кратко опишите изменения для записи в Git — историю версий файлов; до 300 символов" id="wkCommitMsg" placeholder="Сообщение коммита" aria-label="Сообщение коммита" maxlength="300"><button title="Сохранить изменения рабочей ветки в Git — истории версий файлов" type="button" class="cl-btn" data-wcode="commit">Коммит</button><button type="button" class="cl-btn primary" data-wcode="merge" title="Влить ветку чата в основную ветку проекта">Влить</button></div>
      ${(r.hidden || []).length ? `<div class="cl-muted">Скрыто закрытых файлов: ${r.hidden.length}</div>` : ""}
      ${files.length ? `<div class="wk-files">${files.map(f => `<span class="wk-file st-${esc(String(f.status || "M")[0])}" title="${esc(st[String(f.status || "M")[0]] || f.status || "")}">${esc(String(f.status || "M")[0])} ${esc(f.path || "")}</span>`).join("")}</div>` : ""}
      ${parts.length ? parts.map(p => { const name = (/^diff --git a\/(.*?) b\//.exec(p) || [])[1] || "файл";
        const rows = p.split("\n").slice(1).filter(l => !/^(index |--- |\+\+\+ |new file|deleted file|similarity|rename )/.test(l)).map(l => l.startsWith("@@") ? ["@", l] : l[0] === "+" ? ["+", l.slice(1)] : l[0] === "-" ? ["-", l.slice(1)] : [" ", l.slice(1)]);
        return `<details class="wk-patch" open><summary>${esc(name)} <u class="add">+${rows.filter(x => x[0] === "+").length}</u> <u class="del">−${rows.filter(x => x[0] === "-").length}</u></summary>${this.diffHtml(rows, 1500)}</details>`; }).join("")
        : '<div class="cl-muted">Изменений относительно начала ветки нет.</div>'}`;
    $("wkCommitMsg").value = draft;
    body.onclick = e => {
      const b = e.target.closest("[data-wcode],[data-wref]"); if (!b) return;
      if (b.dataset.wref) return CL.try(() => this.changes(body));
      const action = b.dataset.wcode, run = () => CL.try(async () => {
        await api("/api/code", { action, id: r.session_id, message: $("wkCommitMsg")?.value || "" });
        CL.toast(action === "merge" ? "Ветка влита" : "Коммит создан", "ok");
        if ($("wkCommitMsg")) $("wkCommitMsg").value = "";
        await this.refreshChanges();
      });
      action === "merge" ? UI.confirm("Влить ветку чата?", "Правки модели попадут в основную ветку проекта. Хаб заранее проверит, что слияние пройдёт без конфликтов.", run, "Влить") : run();
    };
  },

  // ---- чат: переименование, экспорт, черновики ----
  rename(id, title) {
    const row = id && CL.data.chats.find(c => c.id === id); if (!row) return CL.toast("Сначала откройте чат", "");
    const save = t => CL.try(async () => { const r = await CL.act("chat_update", { id, title: t.slice(0, 200) }); row.title = r.chat.title; if (CL.chat && CL.chat.id === id) CL.chat = r.chat; CL.renderChats(); });
    if (title) return save(title);
    UI.modal("Название чата", `<input title="Введите новое название чата, до 200 символов; пустое поле не меняет название" type="text" id="wkTitle" maxlength="200" style="width:100%" value="${esc(row.title || "")}">`, () => { const t = $("wkTitle").value.trim(); if (!t) return true; save(t); }, "Сохранить");
    setTimeout(() => { const el = $("wkTitle"); if (el) { el.focus(); el.select(); } }, 30);
  },
  exportChat() {
    if (!CL.chat) return CL.toast("Сначала откройте чат", "");
    const out = ["# " + (CL.chat.title || "Чат"), ""];
    for (const it of [...CL.items.values()].sort((a, b) => a.seq - b.seq)) {
      if (it.kind === "user") out.push("## Вы", "", it.text || "", ...(it.files || []).map(f => "> 📎 " + f.name), "");
      else if (it.kind === "text" && it.text && it.status !== "hidden") out.push("## " + (it.author_name || "Модель"), "", String(it.text).replace(/⟦a:[0-9a-f]+:\d+:([^⟧]{0,200})⟧/g, "$1"), "");
      else if (it.kind === "tool") out.push("> 🛠 " + it.name + (it.summary ? ": " + String(it.summary).split("\n")[0].slice(0, 200) : "") + " — " + (it.status || ""), "");
      else if (it.kind === "error") out.push("> ⚠ " + it.text, "");
    }
    const a = document.createElement("a");
    a.href = URL.createObjectURL(new Blob([out.join("\n")], { type: "text/markdown" }));
    a.download = (CL.chat.title || "chat").replace(/[\\/:*?"<>|]+/g, "_").slice(0, 60) + ".md"; a.click();
    setTimeout(() => URL.revokeObjectURL(a.href), 5000);
  },
  draftKey(cid = CL.chat?.id || "new") {
    const actor = HubQueue.actor();
    return "bf.app.draft." + (actor ? actor + "." : "") + cid;
  },
  saveDraft() {
    try {
      const v = $("clText").value;
      v ? sessionStorage.setItem(this.draftKey(), v.slice(0, 20000)) : sessionStorage.removeItem(this.draftKey());
      return true;
    } catch (_) { return false; }
  },
  moveNewDraft(cid) {
    try {
      const key = this.draftKey("new"), value = sessionStorage.getItem(key);
      if (value !== null) {
        sessionStorage.setItem(this.draftKey(cid), value);
        sessionStorage.removeItem(key);
      }
    } catch (_) {}
  },
  restoreDraft() {
    const ta = $("clText"), cid = CL.chat?.id, key = this.draftKey();
    let v = "";
    try {
      const scoped = sessionStorage.getItem(key);
      v = scoped || "";
      // Old drafts have no author. Adopt one only for a personal chat whose owner the hub confirmed.
      if (scoped === null && cid && CL.data?.queue_private_drafts && HubQueue.actor() && CL.data.chats.some(chat => chat.id === cid)) {
        const oldKey = "bf.app.draft." + cid, old = sessionStorage.getItem(oldKey);
        if (old !== null) {
          sessionStorage.setItem(key, old); sessionStorage.removeItem(oldKey); v = old;
        }
      }
    } catch (_) {}
    ta.value = v; ta.style.height = "auto"; if (v) ta.style.height = Math.min(ta.scrollHeight, innerHeight * .4) + "px";
  },

  help() {
    const k = (a, b) => `<tr><td><kbd>${a}</kbd></td><td>${b}</td></tr>`;
    $("clDrawerTitle").textContent = "Команды и клавиши";
    $("clDrawerBody").innerHTML = `<section class="cl-sec"><h4>Как работать с кодом</h4><p class="cl-muted">1. Создайте проект с рабочей папкой (＋ у «Проекты»). 2. Выберите режим под полем ввода: «Чтение» — модель изучает и планирует, «Спрашивать» — каждая правка и команда ждёт вашего решения, «Правки сам» — файлы правит без вопросов, команды подтверждаете вы. 3. Опишите задачу. Модель ведёт план над полем ввода, правки видны в ленте как diff и целиком — во вкладке «Изменения», где их можно закоммитить и влить. Длинный разговор хаб сжимает сам: ранняя часть заменяется сводкой (вкладка «Контекст», команда /compact).</p></section>
      <section class="cl-sec"><h4>Клавиши</h4><table class="pn-table wk-keys">${k("Enter", "отправить; во время работы модели — поставить в очередь")}${k("Shift+Enter", "новая строка")}${k("/", "команды и скиллы")}${k("@", "агент, дополнение или файл рабочей папки; агенты и дополнения — супер-админу")}${k("!команда", "выполнить команду в рабочей папке (супер-админ)")}${k("Shift+Tab", "следующий режим")}${k("Esc", "остановить модель")}${k("↑ / ↓", "прошлые сообщения в пустом поле")}${k("Ctrl+K", "палитра команд")}${k("Alt+N", "новый чат")}</table></section>
      <section class="cl-sec"><h4>Команды</h4><table class="pn-table wk-keys">${this.commands().map(c => `<tr><td><code>/${esc(c.name)}${c.hint ? " " + esc(c.hint) : ""}</code></td><td>${esc(c.about)}</td></tr>`).join("")}</table></section>`;
    $("clDrawerBody").onchange = null;
    $("clDrawer").hidden = false;
  },

  // ---- связь с клиентом ----
  onChat() {              // открыт другой чат или пустой экран
    if (HubQueue.chat !== (CL.chat?.id || "")) HubQueue.startChat();
    this.queue = []; this.held = false; this.recall = -1; this.dirCache.clear(); this.changed = null; this.changedFor = "";
    this.renderQueue(); this.renderTodo(); this.renderBar(); this.restoreDraft(); this.closePalette();
    this.refreshChanges();
  },
  afterPoll(wasRunning, fresh) {
    if (HubQueue.active() && this.queue.length) HubQueue.migrate();
    this.renderTodo();
    if (fresh && fresh.some(it => it.kind === "tool" && it.status !== "running")) this.dirCache.clear();
    if (wasRunning && !CL.running) { this.refreshChanges(); this.pump(); }
    else if (!wasRunning && CL.running) this.renderBar();
    if (this.queue.length) this.renderQueue();
  },
  init() {
    const ta = $("clText");
    ta.addEventListener("input", () => { this.palIdx = 0; if (ta.value !== this.recallText) this.recall = -1; this.refreshPalette(); this.saveDraft(); });
    ta.addEventListener("click", () => this.refreshPalette());
    ta.addEventListener("blur", () => setTimeout(() => { if (!$("clPalette").matches(":hover")) this.closePalette(); }, 150));
    $("clPalette").addEventListener("mousedown", e => { const b = e.target.closest("[data-pi]"); if (b) { e.preventDefault(); this.pickPalette(Number(b.dataset.pi)); } });
    $("clQueue").onclick = e => this.queueClick(e);
    $("clWork").onclick = e => {
      const m = e.target.closest("[data-wmode]");
      if (m) return this.setMode(m.dataset.wmode);
      if (e.target.closest("[data-wchg]")) return CL.togglePane(true, "changes");
      if (e.target.closest("[data-whelp]")) return this.help();
    };
    $("clMode").addEventListener("change", () => setTimeout(() => this.renderBar(), 0));
    $("clStop").addEventListener("click", () => { if (this.queue.length) { this.held = true; this.renderQueue(); } });
    $("clChats").addEventListener("dblclick", e => { const c = e.target.closest("[data-chat]"); if (c && !e.target.closest("[data-del]")) this.rename(c.dataset.chat); });
    document.addEventListener("keydown", e => {
      if ((e.ctrlKey || e.metaKey) && !e.shiftKey && !e.altKey && e.key.toLowerCase() === "k") { e.preventDefault(); ta.focus(); if (!ta.value) { ta.value = "/"; ta.dispatchEvent(new Event("input")); } }
      if (e.altKey && !e.ctrlKey && !e.metaKey && e.key.toLowerCase() === "n") { e.preventDefault(); $("clNew").click(); }
    });
  },
};

// ---------------------------------------------------------------------------
// Сжатие контекста, терминал человека, подсветка кода (26.11.2026). Сжатие считает хаб (studio_compact.py): здесь команда
// /compact, показ сводки в ленте и блок во вкладке «Контекст». Лента при сжатии не меняется — меняется запрос к модели.
// ---------------------------------------------------------------------------
Object.assign(Work, {
  termDraft: "", termBusy: false,
  stale(e) { return /неизвестное действие/.test(e.message || "") ? new Error("Это заработает после перезапуска хаба: его сервер ещё прежней версии") : e; },

  // ---- сжатие ----
  compact(off) {
    if (!CL.chat) return CL.toast("Сначала откройте чат", "");
    if (CL.running) return CL.toast("Дождитесь конца работы модели или остановите её", "err");
    return CL.try(async () => {
      let r;
      try { r = await CL.act("compact", { chat_id: CL.chat.id, ...(off ? { off: true } : {}) }); } catch (e) { throw this.stale(e); }
      if (off) { CL.chat = r.chat; CL.toast("Сжатие отменено: модель снова получит историю в пределах своего окна", "ok"); }
      else { CL.running = true; CL.syncRun(); $("clStatus").textContent = "сжимает контекст…"; }
      await CL.poll();
      if (CL.paneOpen && CL.tab === "context") CL.renderPane();
    });
  },
  compactHtml(it) {
    const by = it.by === "хаб" ? "выжимку собрал хаб без модели" : "сводку написала " + esc(it.by || "модель");
    return `<details class="wk-compact"><summary>🗜 Контекст сжат${it.auto ? " автоматически" : ""}: ~${esc(Panes.fmt(it.before))} → ~${esc(Panes.fmt(it.after))} токенов · реплик заменено сводкой: ${Number(it.replaced) || 0}, осталось дословно: ${Number(it.kept) || 0} · ${by}</summary>
      ${it.error ? `<div class="cl-muted">Модель сводку не написала (${esc(it.error)}), поэтому взята выжимка хаба.</div>` : ""}
      <div class="md">${md(String(it.summary || ""))}</div>${it.log ? `<pre class="wk-out">${esc(it.log)}</pre>` : ""}
      <div class="cl-muted">Сообщения выше остались в чате, но модель теперь получает вместо них эту сводку. Отменить — вкладка «Контекст».</div></details>`;
  },
  contextExtra(body) {
    if (!CL.chat) return;
    const c = CL.chat.compact, auto = !CL.data.settings || CL.data.settings.compact_auto !== false;
    const box = document.createElement("section"); box.className = "cl-sec";
    box.innerHTML = `<h4>Сжатие контекста</h4>
      <p class="cl-muted">${c ? `Ранняя часть разговора заменена сводкой: ~${esc(Panes.fmt(c.before))} → ~${esc(Panes.fmt(c.after))} токенов, сжатий: ${Number(c.n) || 1}, ${c.by === "хаб" ? "выжимка хаба" : "сводка модели " + esc(c.by || "")}.`
        : "Разговор пока идёт модели дословно. Когда история перерастёт окно модели, хаб заменит её раннюю часть сводкой, а свежие реплики оставит как есть."}</p>
      <div class="cl-row"><button title="Заменить раннюю часть разговора сводкой в запросах к модели; сообщения в ленте сохранятся" type="button" class="cl-btn primary" data-wcompact="1">Сжать сейчас</button>${c ? '<button title="Убрать текущую сводку и снова передавать историю без этого сжатия" type="button" class="cl-btn" data-wcompact="off">Отменить сжатие</button>' : ""}
        <label class="cl-muted" style="margin-left:auto"><input title="Когда история приблизится к отведённому ей объёму, хаб заменит ранние сообщения сводкой, а свежие сохранит дословно. Флажок включает это для вашей учётной записи; сообщения в ленте сохраняются" type="checkbox" data-wauto="1" ${auto ? "checked" : ""}> сжимать автоматически</label></div>
      ${c ? `<details class="wk-compact"><summary>Текущая сводка</summary><div class="md">${md(String(c.summary || ""))}</div>${c.log ? `<pre class="wk-out">${esc(c.log)}</pre>` : ""}</details>` : ""}`;
    body.append(box);
    box.onclick = e => { const b = e.target.closest("[data-wcompact]"); if (b) this.compact(b.dataset.wcompact === "off"); };
    box.onchange = e => { if (e.target.dataset.wauto) CL.try(async () => { CL.data.settings = (await CL.act("settings_save", { compact_auto: e.target.checked })).settings; }); };
  },

  // ---- терминал человека: команда в рабочей папке чата (супер-админ, хаб спросит пароль ещё раз) ----
  canShell() { return CL.data && !CL.data.restricted && (CL.data.role === "super_admin" || CL.data.role === "dev_admin"); },
  shell(command) {
    command = String(command || "").trim();
    if (!command) return;
    if (!this.canShell()) return CL.toast("Команды в рабочей папке выполняет супер-админ", "err");
    if (CL.running) return CL.toast("В чате работает модель: дождитесь конца хода", "err");
    if (this.termBusy) return;
    return CL.try(async () => {
      this.termBusy = true;
      try {
        const { id } = await CL.ensureChat();
        if (!CL.paneOpen || CL.tab !== "term") CL.togglePane(true, "term");
        const p = CL.act("shell", { chat_id: id, command });
        setTimeout(() => CL.poll(), 250);
        try { await p; } catch (e) { throw this.stale(e); }
      } finally { this.termBusy = false; this.dirCache.clear(); await CL.poll(); this.refreshChanges(); if (CL.paneOpen && CL.tab === "term") CL.renderPane(); }
    });
  },
  termInput(body) {
    if (!this.canShell()) return;
    const had = document.activeElement && document.activeElement.id === "wkCmd";
    const form = document.createElement("form"); form.className = "cl-row wk-cmd"; form.autocomplete = "off";
    form.innerHTML = `<span class="wk-prompt">$</span><input title="Введите команду для запуска в рабочей папке чата, например python -m pytest -q; до 4000 символов" id="wkCmd" placeholder="${CL.chat ? "Команда в рабочей папке чата" : "Команда: чат будет создан"}" aria-label="Команда" maxlength="4000" ${this.termBusy ? "disabled" : ""}><button title="Выполнить введённую команду в рабочей папке чата; если чата нет, он будет создан" class="cl-btn primary" ${this.termBusy ? "disabled" : ""}>${this.termBusy ? "…" : "Выполнить"}</button>`;
    body.append(form);
    const input = form.querySelector("input"); input.value = this.termDraft;
    input.oninput = () => { this.termDraft = input.value; };
    form.onsubmit = e => { e.preventDefault(); const c = input.value; this.termDraft = ""; input.value = ""; this.shell(c); };
    if (had) input.focus();
  },

  // ---- подсветка кода: один проход по тексту блока, только для известных языков ----
  HL: (() => {
    const hash = "py python sh bash shell zsh yaml yml toml rb ruby ps1 powershell dockerfile makefile r perl ini conf".split(" ");
    const slash = "js javascript ts typescript jsx tsx java c cpp h hpp cs csharp go rust rs php swift kotlin kt scala dart css scss sqf json".split(" ");
    const dash = "sql lua haskell".split(" ");
    const kw = "and as assert async await break case catch class const continue def default del do elif else enum except export extends false finally fn for from func function global if impl import in interface is lambda let match mut new nil none not null or package pass private protected pub public raise return self static struct super switch this throw true try type typeof use var void while with yield None True False".split(" ");
    const str = "\"(?:[^\"\\\\\\n]|\\\\.)*\"|'(?:[^'\\\\\\n]|\\\\.)*'|`(?:[^`\\\\]|\\\\.)*`", tail = "|(" + str + ")|(\\b\\d[\\w.]*\\b)|(\\b[A-Za-z_]\\w*\\b)";
    const re = c => new RegExp("(" + c + ")" + tail, "g");
    return { kw: new Set(kw), of: Object.fromEntries([...hash.map(l => [l, re("#[^\\n]*")]), ...slash.map(l => [l, re("\\/\\/[^\\n]*|\\/\\*[\\s\\S]*?\\*\\/")]), ...dash.map(l => [l, re("--[^\\n]*")])]) };
  })(),
  highlight(code, lang) {
    const re = this.HL.of[String(lang || "").toLowerCase()], text = code.textContent;
    if (!re || text.length > 60000 || code.dataset.hl) return;
    let out = "", at = 0, m;
    re.lastIndex = 0;
    while ((m = re.exec(text))) {
      if (!m[0]) { re.lastIndex++; continue; }
      const cls = m[1] ? "tk-c" : m[2] ? "tk-s" : m[3] ? "tk-n" : this.HL.kw.has(m[4]) ? "tk-k" : "";
      if (!cls) continue;
      out += esc(text.slice(at, m.index)) + `<span class="${cls}">${esc(m[0])}</span>`; at = m.index + m[0].length;
    }
    code.innerHTML = out + esc(text.slice(at)); code.dataset.hl = "1";
  },
  decorate(node, it) {
    if (it.kind !== "text" || it.status === "running") return;
    node.querySelectorAll(".md pre").forEach(pre => {
      const code = pre.querySelector("code"), lang = pre.querySelector(".lang");
      if (code) { try { this.highlight(code, lang ? lang.textContent.trim() : ""); } catch (e) {} }
    });
  },
});
