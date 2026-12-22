"use strict";

const EvidenceUI = {
  chat: "", turn: "", generation: 0, timer: 0,
  status: { running: "Выполняется", passed: "Пройдена", failed: "Ошибка", changed: "Проверка изменила исходники",
    interrupted: "Прервана перезапуском", timeout: "Истекло время", cancelled: "Остановлена" },
  link(item) {
    return '<button title="Открыть изменения файлов, проверки и замечания для этого завершённого хода чата" type="button" class="cl-btn" data-evidence-turn="' + esc(item.turn) + '">Результат хода · ' +
      esc(String(item.version || "").slice(0, 12)) + '</button>';
  },

  async openFork(result) {
    if (!CL.data.chats.some(chat => chat.id === result.chat.id)) CL.data.chats.unshift(result.chat);
    CL.renderChats();
    await CL.open(result.chat.id);
  },
  snapshotUnavailable(message) {
    UI.info("Снимок недоступен", `<p>${esc(message || "Для этой папки снимок недоступен")}.</p><p>Снимки создаются только для завершённых ходов в изолированной Git-ветке проекта. Обычная папка автоматически не копируется.</p>`);
  },
  async restoreItem(cid, itemId) {
    const found = await CL.act("evidence", { op: "for_item", chat_id: cid, item_id: itemId });
    if (!found.available) { this.snapshotUnavailable(found.message); return false; }
    const request = (op, more) => CL.act("evidence", { op, chat_id: cid, turn: found.turn, version: found.version, ...more });
    const preview = await request("preview_restore");
    const changed = Number(preview.total_changed) || 0;
    UI.confirm("Вернуть код и разговор в новую копию?", "Исходный чат, его ветка и текущая папка останутся без изменений. Новая копия получит код и разговор до выбранного сообщения."
      + (changed ? ` С текущей копией расходятся файлов: ${changed}.` : " Расхождений с текущей копией нет."), () => CL.try(async () => {
        const result = await request("restore", { current: preview.current });
        await this.openFork(result);
        CL.toast("Создана новая копия с кодом и разговором до выбранного сообщения", "ok");
      }), "Создать новую копию");
    return true;
  },

  el(tag, text, cls) {
    const node = document.createElement(tag);
    if (text !== undefined) node.textContent = text;
    if (cls) node.className = cls;
    return node;
  },
  button(target, label, handler) {
    const node = this.el("button", label, "cl-btn");
    node.title = ({
      "Ответвить разговор": "Создать отдельный чат от выбранного хода разговора",
      "Обновить": "Заново загрузить изменения, проверки и замечания",
      "Остановить проверку": "Остановить выполняющуюся проверку этого снимка файлов",
      "Запустить в отдельной копии": "Выполнить введённую команду проверки в отдельной копии файлов",
      "Передать исполнителю": "Вставить замечание в поле сообщения, чтобы вы могли отправить его исполнителю",
      "Закрыть": "Отметить это замечание как закрытое",
      "Исправлено в этой версии": "Связать исправление замечания из прошлого хода с текущей версией файлов",
      "Добавить замечание": "Сохранить замечание к выбранному файлу и строке текущей версии",
      "Принять проверенную ветку": "Отметить эту проверенную версию ветки как принятую владельцем",
      "Коммит": "Записать принятую версию файлов в Git — историю изменений проекта",
      "Проверить слияние": "Проверить возможность переноса ветки в основную и запросить подтверждение слияния",
      "Предпросмотр восстановления": "Показать расхождения перед созданием копии до выбранного хода",
      "Создать восстановленную копию": "Создать новую ветку и чат с состоянием до выбранного хода"
    })[label] || "Открыть результат работы: " + label;
    node.type = "button";
    node.onclick = () => CL.try(handler);
    target.append(node);
    return node;
  },
  field(target, caption, node) {
    node.title = ({
      "Ход": "Выберите завершённый ход чата, чтобы посмотреть его изменения и проверки",
      "Команда": "Введите команду проверки, например python -m pytest -q; до 4000 символов",
      "Файл": "Выберите изменённый файл, к которому относится замечание",
      "Строка (0 — весь файл)": "Укажите номер строки от 0; значение 0 относит замечание ко всему файлу",
      "Замечание": "Опишите, что нужно исправить в выбранном файле; до 4000 символов"
    })[caption] || caption;
    const label = this.el("label", caption + " ");
    label.append(node);
    target.append(label);
    return node;
  },
  detail(target, name, text) {
    const box = this.el("details", undefined, "wk-patch");
    box.append(this.el("summary", name), this.el("pre", text));
    target.append(box);
  },
  async render(body) {
    clearTimeout(this.timer);
    const gen = ++this.generation, cid = CL.chat?.id;
    body.onclick = null;
    if (!cid) { body.replaceChildren(this.el("p", "Выберите чат")); return; }
    if (cid !== this.chat) { this.turn = ""; this.chat = cid; }
    const active = () => this.generation === gen && CL.chat?.id === cid && CL.tab === "evidence" && CL.paneOpen;
    const call = (op, more) => CL.act("evidence", { op, chat_id: cid, ...more });
    const list = await call("list");
    if (!active()) return;
    const turns = [...new Set([...list.turns, ...list.revisions.map(r => r.turn)])];
    if (!turns.length) { body.replaceChildren(this.el("p", "Здесь появятся завершённые ходы чата")); return; }
    if (!turns.includes(this.turn)) this.turn = turns[0];
    const turn = this.turn;
    const ask = (op, extra) => call(op, { turn, ...extra });
    const top = this.el("section", undefined, "cl-sec");
    const select = this.el("select");
    const titles = new Map();
    for (const item of CL.items.values()) if (item.kind === "user") titles.set(item.turn, item.text);
    for (const id of turns) {
      const option = this.el("option", (titles.get(id) || "Задание").slice(0, 54) + " · " + id);
      option.value = id; select.append(option);
    }
    select.value = turn;
    select.onchange = () => { this.turn = select.value; CL.try(() => this.render(body)); };
    this.field(top, "Ход", select);
    const openFork = async result => { if (active()) await this.openFork(result); };
    if (list.turns.includes(turn)) this.button(top, "Ответвить разговор", async () => openFork(await ask("fork")));
    this.button(top, "Обновить", () => this.render(body));
    body.replaceChildren(top);
    if (!list.revisions.some(r => r.turn === turn)) {
      top.append(this.el("p", "Файловый снимок появляется для хода в изолированной ветке проекта.", "cl-muted"));
      return;
    }
    const rev = await ask("get");
    if (!active()) return;
    const canWrite = rev.owner && ["super_admin","dev_admin"].includes(CL.data.role);
    const request = (op, extra) => ask(op, { version: rev.version, ...extra });
    const refresh = () => active() && this.render(body);
    const section = title => {
      const block = this.el("section", undefined, "cl-sec");
      block.append(this.el("h4", title));
      body.append(block);
      return block;
    };
    const summary = section("Ревизия " + rev.version.slice(0, 12));
    const label = { current: "Рабочая копия соответствует снимку", stale: "Рабочая копия изменилась · ревью устарело",
      busy: "В рабочей копии идёт работа", unavailable: "Рабочая копия недоступна" };
    summary.append(this.el("p", label[rev.state] || rev.state), this.el("p", "База Git " + rev.base.slice(0, 12) + " · дерево " +
      rev.before.slice(0, 12) + " → " + rev.after.slice(0, 12) + " · " + rev.files.length + " изм.", "cl-muted"));
    this.detail(summary, "Изменения этого хода", rev.diff || rev.limitation || "Изменений нет");
    this.detail(summary, "Полный diff ветки для выпуска", rev.release_diff || rev.release_limitation || "Изменений нет");
    if (rev.limitation || rev.release_limitation) summary.append(this.el("p", rev.limitation || rev.release_limitation));
    if (rev.artifacts?.length) {
      const artifacts = section("Артефакты хода");
      for (const a of rev.artifacts) {
        this.button(artifacts, a.title + " · v" + a.version, async () => {
          if (!a.saved) return CL.openArtifact(a.id, a.version);
          const result = await request("artifact", { artifact: a.id, v: a.version });
          if (active()) this.detail(artifacts, a.title + " · SHA-256 " + result.sha, result.content);
        });
      }
    }
    const tests = section("Проверки снимка");
    if (!rev.checks.length) tests.append(this.el("p", "Проверок пока нет", "cl-muted"));
    for (const c of rev.checks) {
      this.detail(tests, (this.status[c.status] || c.status) + " · " + c.command,
        (c.code == null ? "" : "Код завершения " + c.code + "\n") + (c.output || ""));
      if (canWrite && c.status === "running") this.button(tests, "Остановить проверку", async () => { await request("cancel_check", { id: c.id }); await refresh(); });
    }
    if (canWrite && !(rev.limitation || rev.release_limitation)) {
      const input = this.field(tests, "Команда", this.el("input")); input.placeholder = "python -m pytest -q"; input.maxLength = 4000;
      this.button(tests, "Запустить в отдельной копии", async () => {
        if (!input.value.trim()) { input.focus(); return; }
        const key = Array.from(crypto.getRandomValues(new Uint32Array(4)), n => n.toString(16).padStart(8, "0")).join("");
        await request("check", { command: input.value, request_id: key });
        await refresh();
      });
    }
    if (rev.checks.some(c => c.status === "running")) {
      const poll = () => {
        if (!active()) return;
        if (body.contains(document.activeElement) && ["INPUT","TEXTAREA","SELECT"].includes(document.activeElement.tagName)) {
          this.timer = setTimeout(poll, 2500);
        } else CL.try(refresh);
      };
      this.timer = setTimeout(poll, 2500);
    }
    const notes = section("Замечания к ревизии");
    for (const n of rev.notes) {
      const row = this.el("article");
      row.append(this.el("b", n.path + (n.line ? " · строка " + n.line : "")), this.el("p", n.text));
      if (n.resolved) row.append(this.el("span", n.fixed_version ? "Исправлено в " + n.fixed_version.slice(0, 12) : "Закрыто", "cl-muted"));
      else {
        this.button(row, "Передать исполнителю", () => {
          const editor = $("clText");
          editor.value += (editor.value ? "\n\n" : "") + "Исправь замечание к " + rev.version.slice(0, 12) + ", " + n.path + ":" + n.line + ".\n" + n.text;
          editor.dispatchEvent(new Event("input", { bubbles: true })); editor.focus();
        });
        if (canWrite && rev.state === "current") this.button(row, "Закрыть", async () => { await request("resolve", { id: n.id }); await refresh(); });
      }
      notes.append(row);
    }
    for (const n of rev.prior_notes || []) {
      const row = this.el("article");
      row.append(this.el("b", n.path + (n.line ? ":" + n.line : "") + " · из " + n.version.slice(0,12)), this.el("p", n.text));
      if (canWrite && rev.state === "current") this.button(row, "Исправлено в этой версии", async () => {
        await call("resolve", { turn: n.turn, version: n.version, id: n.id, fixed_version: rev.version });
        await refresh();
      });
      notes.append(row);
    }
    const files = [...new Set([...rev.files, ...rev.release_files].map(f => f.path))];
    if (files.length && rev.state === "current" && ["super_admin", "dev_admin"].includes(CL.data.role)) {
      const path = this.field(notes, "Файл", this.el("select"));
      for (const f of files) path.append(this.el("option", f));
      const line = this.field(notes, "Строка (0 — весь файл)", this.el("input")); line.type = "number"; line.min = "0"; line.value = "0";
      const comment = this.field(notes, "Замечание", this.el("textarea")); comment.maxLength = 4000;
      this.button(notes, "Добавить замечание", async () => {
        await request("note", { path: path.value, line: Number(line.value), text: comment.value }); await refresh();
      });
    }
    if (!canWrite) return;
    const actions = section("Приёмка и восстановление");
    const allowed = rev.state === "current" && !rev.limitation && !rev.release_limitation &&
      rev.checks.length && rev.checks[rev.checks.length - 1].status === "passed" && !rev.notes.some(n => !n.resolved) && !rev.prior_notes.length;
    if (allowed && !rev.accepted) this.button(actions, "Принять проверенную ветку", async () => { await request("accept"); await refresh(); });
    if (allowed && rev.accepted) {
      actions.append(this.el("p", "Владелец принял эту версию"));
      this.button(actions, "Коммит", async () => { const out = await request("commit"); CL.toast("Коммит " + out.commit, "ok"); await refresh(); });
      this.button(actions, "Проверить слияние", async () => {
        const p = await request("preview_merge");
        if (active()) UI.confirm("Влить проверенную ветку?", "Ветка " + p.target + " · файлов " + p.files + " · база " + p.head.slice(0, 12),
          () => CL.try(async () => {
            if (!active()) return; const out = await request("merge", { head: p.head, result: p.result });
            CL.toast("Слияние " + out.commit, "ok"); await refresh();
          }), "Влить");
      });
    }
    if (!rev.limitation && !rev.release_limitation && ["current", "stale"].includes(rev.state)) {
      this.button(actions, "Предпросмотр восстановления", async () => {
        const p = await request("preview_restore");
        if (!active()) return;
        const box = section("Копия до выбранного хода");
        box.append(this.el("p", "Будет создана новая ветка и чат. Исходный чат сохраняет все правки."));
        if (p.changed.length) this.detail(box, "Расхождения с текущей копией · " + p.total_changed, p.changed.join("\n"));
        if (p.unattributed?.length) this.detail(box, "Возможные параллельные правки во время хода", p.unattributed.join("\n"));
        this.detail(box, "Файлы хода", p.files.join("\n") || "Изменений нет");
        this.button(box, "Создать восстановленную копию", async () => openFork(await request("restore", { current: p.current })));
      });
    }
  }
};

document.addEventListener("click", event => {
  const button = event.target.closest?.("#clLog [data-evidence-turn]");
  if (!button || !CL.chat) return;
  EvidenceUI.chat = CL.chat.id;
  EvidenceUI.turn = button.dataset.evidenceTurn;
  CL.togglePane(true, "evidence");
});
