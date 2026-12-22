// The server owns accepted messages. Until it acknowledges a command, keep its exact id and content on this device.
const HubQueue = {
  state: null, chat: "", cursor: 0, inflight: new Map(), lastReplay: 0, edits: 0,
  active() { return Number(CL.data?.queue_version || 0) >= 1; },
  id() { return Array.from(crypto.getRandomValues(new Uint8Array(16)), n => n.toString(16).padStart(2, "0")).join(""); },
  actor() { return String(CL.data?.queue_actor || ""); },
  prefix(cid) { return "bf.app.outgoing." + this.actor() + "." + cid + "."; },
  draftKey(cid) { return "bf.app.submitted." + this.actor() + "." + cid; },
  payloadString(value) {
    if (Array.isArray(value)) return "[" + value.map(v => this.payloadString(v)).join(",") + "]";
    if (value && typeof value === "object") return "{" + Object.keys(value).filter(k => value[k] !== undefined).sort()
      .map(k => JSON.stringify(k) + ":" + this.payloadString(value[k])).join(",") + "}";
    return JSON.stringify(value);
  },
  edited() {
    this.edits++;
    if (CL.chat?.id) {
      try { sessionStorage.removeItem(this.draftKey(CL.chat.id)); } catch (_) {}
    }
  },
  local(cid) {
    if (!cid || !this.actor()) return [];
    const prefix = this.prefix(cid), rows = [];
    try {
      for (const key of Object.keys(localStorage)) {
        if (!key.startsWith(prefix)) continue;
        try {
          const data = JSON.parse(localStorage.getItem(key));
          if (data?.chat_id === cid && data.expected_actor === this.actor() && key === prefix + data.command_id) rows.push({ key, data });
        } catch (_) {}
      }
    } catch (_) {}
    return rows;
  },
  async dispatch(key, data) {
    if (!this.actor() || data.expected_actor !== this.actor() || key !== this.prefix(data.chat_id) + data.command_id)
      throw new Error("Вход изменился. Откройте поручения своей учётной записи.");
    if (this.inflight.has(key)) return this.inflight.get(key);
    const promise = this.deliver(key, data);
    this.inflight.set(key, promise);
    try { return await promise; } finally { this.inflight.delete(key); }
  },
  async deliver(key, data) {
    const {_error, ...wire} = data;
    try {
      const r = await CL.act("send", wire);
      if (!r?.job_id || r.command_id !== wire.command_id || r.chat_id !== wire.chat_id)
        throw new Error("Хаб ещё не подтвердил приём именно этого поручения");
      localStorage.removeItem(key);
      return r;
    } catch (err) {
      if ([400,403,404,409,413,429].includes(err.status)) {
        try {
          const current = JSON.parse(localStorage.getItem(key) || "null");
          if (current) { current._error = err.message; localStorage.setItem(key, JSON.stringify(current)); }
        } catch (_) {} // A full store still retains the exact original message and its id.
      }
      throw err;
    }
  },
  async send(body, previousKey, saved, draftEdit) {
    const actor = this.actor(), cid = body.chat_id;
    if (!actor) throw new Error("Обновите вход в хаб, чтобы подтвердить автора поручения");
    let id = previousKey || this.id();
    const wire = { ...body, expected_actor: actor };
    // Only the submitting tab can reclaim this draft after a crash between the two storage writes.
    // A normal input event detaches the next draft, even when the user types identical text.
    if (!previousKey && saved && draftEdit === this.edits) {
      const stamp = crypto.subtle
        ? Array.from(new Uint8Array(await crypto.subtle.digest("SHA-256", new TextEncoder().encode(this.payloadString(wire)))),
          n => n.toString(16).padStart(2,"0")).join("") : "";
      if (draftEdit === this.edits && actor === this.actor()) {
        let hasSavedDraft = false;
        try {
          hasSavedDraft = sessionStorage.getItem(Work.draftKey(cid)) !== null;
          const name = this.draftKey(cid), prior = JSON.parse(sessionStorage.getItem(name) || "null");
          if (prior?.id) {
            if (stamp && prior.stamp) {
              if (prior.stamp === stamp) id = prior.id;
            } else {
              // WebCrypto digests are unavailable on plain LAN HTTP. The outbox already contains the exact wire.
              const pending = JSON.parse(localStorage.getItem(this.prefix(cid) + prior.id) || "null");
              if (pending) {
                const {command_id, _error, ...original} = pending;
                if (command_id === prior.id && this.payloadString(original) === this.payloadString(wire)) id = prior.id;
              } else {
                // First write failed, or a second tab already got the receipt. Reuse the ticket for the unedited draft.
                id = prior.id;
              }
            }
          }
          if (prior?.id !== id || (prior?.stamp || "") !== stamp) {
            sessionStorage.setItem(name, JSON.stringify(stamp ? {id, stamp} : {id}));
          }
        } catch (_) {
          if (hasSavedDraft) throw new Error("Не удалось сохранить ключ черновика. Освободите место и отправьте снова.");
        }
      }
    }
    if (actor !== this.actor()) throw new Error("Вход изменился во время отправки");
    const data = { ...wire, command_id: id }, key = this.prefix(cid) + id;
    let existing;
    try {
      existing = JSON.parse(localStorage.getItem(key) || "null");
      if (!existing) localStorage.setItem(key, JSON.stringify(data));
    } catch (_) {
      throw new Error("Устройство не сохранило черновик отправки. Освободите место и отправьте снова.");
    }
    if (existing) {
      const {_error, ...original} = existing;
      if (this.payloadString(original) !== this.payloadString(data)) throw new Error("Этот ключ уже связан с другим поручением.");
    }
    if (saved && saved() === true) {
      try {
        const name = this.draftKey(cid), marker = JSON.parse(sessionStorage.getItem(name) || "null");
        if (marker?.id === id) sessionStorage.removeItem(name);
      } catch (_) {}
    }
    return this.dispatch(key, existing || data);
  },
  observe(cid, state) {
    if (!state) return;
    if (this.chat !== cid) { this.chat = cid; this.cursor = 0; }
    if (state.cursor < this.cursor && !state.reset) return;
    this.state = state; this.cursor = state.cursor;
    const previous = (CL.data.queue_notifications || []).filter(n => n.chat !== cid);
    const alert = state.jobs.some(j => ["changed","reauth","unknown","awaiting_plan","interrupted"].includes(j.state)) ||
      [...CL.items.values()].some(it => it.kind === "approval" && it.status === "pending");
    CL.data.queue_notifications = alert ? [...previous,{chat:cid}] : previous;
    CL.store("bf.app.cursor."+cid,String(this.cursor));
    for (const event of state.events || []) {
      const message = {clarification_accepted:"Уточнение ждёт следующего запроса модели",clarification_delivered:"Уточнение передано модели",
        clarification_undelivered:"Ход завершился до доставки уточнения. Его можно отправить отдельно."}[event.type];
      if (message) CL.toast(message,event.type === "clarification_undelivered" ? "err" : "ok");
    }
    this.draw();
    if (Date.now() - this.lastReplay < 8000) return;
    this.lastReplay = Date.now();
    for (const { key, data } of this.local(cid)) {
      if (data._error || this.inflight.has(key)) continue;
      this.dispatch(key, data).then(receipt => {
        if (receipt && CL.chat?.id === cid) {
          CL.poll();
        }
      }).catch(() => {});
    }
  },
  startChat() { this.chat = CL.chat?.id || ""; this.cursor = Number(CL.load("bf.app.cursor."+this.chat) || 0); this.state = null; this.lastReplay = 0; },
  current() { return this.state?.jobs.find(j => ["starting","running","stopping"].includes(j.state)); },
  async stop() {
    const job = this.current();
    if (job) return this.control("stop", job);
    // A legacy turn has no receipt. The hub rejects an unaddressed stop for a durable turn.
    return CL.act("stop", { chat_id: CL.chat.id });
  },
  async control(operation, job, fields={}) {
    if (this.chat !== CL.chat?.id || !job) return;
    const body = {chat_id: this.chat, job_id: job.job_id, attempt_id: job.attempt_id,
      operation, command_id: this.id(), expected_cursor: this.cursor, ...fields};
    await CL.act("queue_control", body);
    if (CL.chat?.id === body.chat_id) await CL.poll();
  },
  approval(it, allow, always) {
    const data = {chat_id: CL.chat.id, request_id: it.request_id, allow, always};
    if (it.job_id) Object.assign(data, {command_id:this.id(), job_id:it.job_id, attempt_id:it.turn, version:it.version});
    return CL.act("approve",data);
  },
  draw() {
    const box = $("clQueue"), s = this.state, cid = CL.chat?.id || "", chunks = [];
    const names = {queued:"В очереди",starting:"Запускается",running:"Выполняется",stopping:"Останавливается",
      unknown:"Нужно сверить внешний результат",changed:"Изменился состав или настройки",reauth:"Требуется подтверждение прав",
      awaiting_plan:"План ждёт решения",interrupted:"Ход прерван",stopped:"Остановлено",failed:"Не выполнено",reconciled:"Сверено",completed:"Выполнено"};
    const button = (op,j,label) => '<button type="button" class="cl-btn" data-job-act="'+op+'" data-job="'+esc(j.job_id)+'">'+label+'</button>';
    for (const {data} of this.local(cid)) {
      chunks.push('<span class="wk-q">'+esc(data._error || "Приём не подтверждён")+' · '+esc(data.text.slice(0,70))+
        '<button type="button" data-lretry="'+esc(data.command_id)+'">Повторить доставку</button>'+
        '<button type="button" data-ldrop="'+esc(data.command_id)+'">Убрать с устройства</button></span>');
    }
    if (s) {
      for (const j of s.jobs) {
        if (["completed","reconciled","stopped"].includes(j.state)) continue;
        if (["failed","interrupted"].includes(j.state) && j !== s.jobs.at(-1)) continue;
        let controls = "";
        if (j.state === "queued") controls = button("stop",j,"Снять");
        if (["changed","reauth"].includes(j.state)) controls = button("confirm",j,"Подтвердить")+button("stop",j,"Снять");
        if (j.state === "running") controls = button("clarify",j,"Уточнить");
        if (j.state === "unknown") controls = button("reconcile",j,"Зафиксировать сверку");
        if (["failed","interrupted"].includes(j.state)) controls = button("retry",j,"Повторить после проверки");
        if (j.state==="awaiting_plan" && j.plan) controls=button("approve_plan",j,"Принять план")+button("reject_plan",j,"Отклонить план");
        chunks.push('<span class="wk-q" title="'+esc(j.note || j.text)+'">'+esc(names[j.state] || j.state)+' · '+esc(j.text.slice(0,70))+' '+controls+'</span>');
      }
      if (s.paused) {
        const last = [...s.jobs].reverse().find(j => ["stopped","interrupted","failed","completed","reconciled"].includes(j.state));
        chunks.push('<span class="wk-qhead">Очередь на паузе</span>'+
          (last && !this.current() && !s.jobs.some(j => ["reauth","unknown","changed","awaiting_plan"].includes(j.state)) ? button("resume",last,"Продолжить очередь") : ""));
      }
    }
    const markup=chunks.join("");
    if (box.dataset.turnMarkup !== markup) { box.innerHTML=markup; box.dataset.turnMarkup=markup; }
    box.hidden=!chunks.length;
  },
  click(e) {
    const b=e.target.closest("button"); if (!b || !CL.chat) return;
    const cid=CL.chat.id;
    if (b.dataset.lretry || b.dataset.ldrop) {
      const id=b.dataset.lretry || b.dataset.ldrop, row=this.local(cid).find(r=>r.data.command_id===id);
      if (!row || this.inflight.has(row.key)) return;
      if (b.dataset.ldrop) { localStorage.removeItem(row.key); this.edited(); this.draw(); return; }
      delete row.data._error;
      return CL.try(async()=>{ await this.dispatch(row.key,row.data); await CL.poll(); });
    }
    const op=b.dataset.jobAct, j=this.state?.jobs.find(v=>v.job_id===b.dataset.job);
    if (!j || !op) return;
    const fields={};
    if (op==="approve_plan" || op==="reject_plan") { if (!j.plan) return; fields.version=j.plan.version; fields.item_id=j.plan.item; }
    if (op==="clarify") { const text=prompt("Уточнение будет передано перед следующим запросом к модели. Введите текст."); if (!text?.trim()) return; fields.text=text.trim(); }
    if (op==="reconcile") { const text=prompt("Проверьте результат у исполнителя и запишите, что произошло. Сверка продолжает очередь."); if (!text?.trim()) return; fields.resolution=text.trim(); }
    return CL.try(()=>this.control(op,j,fields));
  },
  async migrate() {
    // A live tab may still have its previous in-memory queue. Remove each entry only after a receipt.
    if (!this.active() || this.migrating || !Work.queue.length || !CL.chat) return;
    this.migrating=true;
    const cid=CL.chat.id, actor=this.actor(), prior=Work.queue;
    try {
      while (actor && this.actor()===actor && prior.length && CL.chat?.id===cid) {
        const q=prior[0];
        if (q.command_actor && q.command_actor!==actor) break;
        if (!q.command_actor && !CL.data?.queue_private_drafts) break;
        q.command_actor=actor;
        q.command_id ||= this.id();
        await this.send({chat_id:cid,text:q.text,files:q.files.map(f=>f.id)},q.command_id);
        prior.shift();
      }
    } catch (e) { CL.toast(e.message,"err"); }
    finally { this.migrating=false; }
  },
};
