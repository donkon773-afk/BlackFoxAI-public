/* Saved model reasoning is shown only in this thread's on-demand panel. */
"use strict";

const ReasoningHistory = {
  threadId: null,
  entries: new Map(),
  listening: false,

  records(thread) {
    const records = [];
    for (const message of thread?.messages || []) {
      if (typeof message.reasoning === "string" && message.reasoning.trim()) {
        records.push({ ...message, key: String(message.id) });
      }
      for (const [index, part] of (message.discussion || []).entries()) {
        if (typeof part.reasoning === "string" && part.reasoning.trim()) {
          records.push({ ...part, key: String(message.id) + ":discussion:" + index,
            model: part.model || message.model, time: part.time || message.time });
        }
      }
    }
    return records.reverse();
  },

  reset() {
    this.close(false);
    this.threadId = null;
    this.entries.clear();
    $("reasoningHistoryList")?.replaceChildren();
    if ($("reasoningHistoryCount")) $("reasoningHistoryCount").textContent = "0";
    if ($("reasoningHistoryStatus")) $("reasoningHistoryStatus").textContent = "";
    $("btnReasoningHistory")?.classList.remove("is-thinking");
  },

  update(thread) {
    // A delayed poll for another chat must never populate this panel.
    if (!thread || thread.id !== State.currentThreadId) return;
    if (this.threadId !== thread.id) { this.reset(); this.threadId = thread.id; }
    const records = this.records(thread);
    const streaming = records.filter(record => record.status === "streaming").length;
    $("reasoningHistoryCount").textContent = String(records.length);
    $("btnReasoningHistory").classList.toggle("is-thinking", streaming > 0);
    $("btnReasoningHistory").setAttribute("aria-label", "История размышлений: " + records.length + (streaming ? ", обновляется" : ""));
    $("reasoningHistoryStatus").textContent = streaming ? "Модель размышляет · обновляется автоматически" : "Записей: " + records.length;
    // Closed panels defer text updates; opening reads the current state.
    if ($("reasoningHistory").hidden) return;
    const list = $("reasoningHistoryList"), keep = new Set();
    list.querySelector(".reasoning-history-empty")?.remove();
    let previous = null;
    for (const record of records) {
      keep.add(record.key);
      let entry = this.entries.get(record.key);
      if (!entry) {
        const item = document.createElement("details"), summary = document.createElement("summary");
        const title = document.createElement("span"), meta = document.createElement("span");
        const text = document.createElement("div");
        item.className = "reasoning-history-entry";
        title.className = "reasoning-history-model";
        meta.className = "reasoning-history-meta";
        text.className = "reasoning-history-text";
        item.open = !!State.ui.reasoning || previous === null;
        summary.append(title, meta); item.append(summary, text);
        entry = { item, title, meta, text }; this.entries.set(record.key, entry);
      }
      if (entry.item.previousElementSibling !== previous || entry.item.parentElement !== list) {
        list.insertBefore(entry.item, previous ? previous.nextElementSibling : list.firstElementChild);
      }
      entry.title.textContent = [record.node_name || record.agent_name || "Модель", record.model].filter(Boolean).join(" · ");
      entry.meta.textContent = [record.time || "", record.step_label || "",
        record.status === "streaming" ? "Размышляет…" : record.status === "cancelled" ? "Остановлено" : record.status === "error" ? "Ошибка" : "Сохранено"].filter(Boolean).join(" · ");
      // Model text must never become markup or inline event handlers.
      if (entry.text.textContent !== record.reasoning) entry.text.textContent = record.reasoning;
      previous = entry.item;
    }
    for (const [key, entry] of this.entries) {
      if (!keep.has(key)) { entry.item.remove(); this.entries.delete(key); }
    }
    if (!records.length) {
      const empty = document.createElement("p"); empty.className = "reasoning-history-empty";
      empty.textContent = "В этом чате пока нет сохранённых размышлений. Они появятся здесь, если модель их передаёт.";
      list.append(empty);
    }
  },

  toggle() {
    const panel = $("reasoningHistory");
    if (!panel.hidden) { this.close(); return; }
    if (!State.thread || State.thread.id !== State.currentThreadId) { this.reset(); return; }
    this.update(State.thread);
    panel.hidden = false;
    $("btnReasoningHistory").setAttribute("aria-expanded", "true");
    this.update(State.thread);
    $("reasoningHistoryClose").focus();
    if (!this.listening) {
      this.listening = true;
      document.addEventListener("pointerdown", event => {
        if (!panel.hidden && !panel.contains(event.target) && !$("btnReasoningHistory").contains(event.target)) this.close(false);
      });
      document.addEventListener("keydown", event => {
        if (event.key === "Escape" && !panel.hidden) { event.preventDefault(); this.close(); }
      });
      document.addEventListener("focusin", event => {
        if (!panel.hidden && !panel.contains(event.target) && !$("btnReasoningHistory").contains(event.target)) this.close(false);
      });
    }
  },

  close(restoreFocus = true) {
    const panel = $("reasoningHistory"), button = $("btnReasoningHistory");
    if (!panel) return;
    const wasOpen = !panel.hidden;
    panel.hidden = true;
    button?.setAttribute("aria-expanded", "false");
    if (wasOpen && restoreFocus) button?.focus();
  },
};
