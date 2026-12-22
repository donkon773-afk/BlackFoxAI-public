/* BlackFox — лента запросов к моделям (F5, B65): кто, канал, узел, модель, токены, время до первого слова, ошибка.
   Данные — GET /api/requests (администратор). Монтируется под карточками «Терминал → Статистика»; обновляется вместе с ней. */
"use strict";

const ReqFeed = {
  el: null, rows: [], summary: null, err: "", f: { node: "", who: "", errors: false }, sig: "",
  LIMIT: 200,

  mount(el) {
    if (!el) return;
    this.el = el;
    el.innerHTML = `<details class="us-card us-req"><summary class="us-req-sum"><b>🧾 Лента запросов</b>
        <span class="small muted" id="rqSum"></span></summary>
      <div class="us-bar us-req-bar">
        <select class="sm" id="rqNode" aria-label="Узел"><option value="">все узлы</option></select>
        <input class="sm" id="rqWho" placeholder="кто (имя или роль)" maxlength="80" aria-label="Кто">
        <label class="small"><input type="checkbox" id="rqErr"> только ошибки</label>
        <span class="grow"></span><button type="button" class="btn sm ghost" id="rqReload" title="Обновить сейчас">⟳</button>
      </div>
      <div id="rqBody"></div></details>`;
    $("rqNode").addEventListener("change", (e) => { this.f.node = e.target.value; this.load(); });
    $("rqWho").addEventListener("change", (e) => { this.f.who = e.target.value.trim(); this.load(); });
    $("rqErr").addEventListener("change", (e) => { this.f.errors = e.target.checked; this.load(); });
    $("rqReload").addEventListener("click", () => this.load());
    el.querySelector("details").addEventListener("toggle", (e) => { if (e.target.open) this.load(); });
  },

  open() { return !!(this.el && this.el.querySelector("details") && this.el.querySelector("details").open); },

  async load() {
    if (!this.el || this.loading) return;
    this.loading = true;
    try {
      const q = new URLSearchParams({ limit: String(this.LIMIT) });
      if (this.f.node) q.set("node", this.f.node);
      if (this.f.who) q.set("who", this.f.who);
      if (this.f.errors) q.set("errors", "1");
      const r = await api("/api/requests?" + q.toString());
      this.rows = r.requests || []; this.summary = r.summary || null; this.err = "";
    } catch (e) {
      this.err = (e && e.message) || "лента не загрузилась";
    } finally { this.loading = false; }
    this.render();
  },

  ms(v) { return typeof v === "number" ? (v >= 10000 ? (v / 1000).toFixed(0) + " с" : v >= 1000 ? (v / 1000).toFixed(1) + " с" : v + " мс") : "—"; },

  render() {
    if (!this.el) return;
    const s = this.summary;
    const sum = $("rqSum");
    if (sum) sum.textContent = this.err ? "" : s ? ` · ${s.requests} запр., ошибок ${s.errors}, токены ${s.tokens_in}/${s.tokens_out}` +
      (s.ttft_ms_median != null ? `, первое слово ≈ ${this.ms(s.ttft_ms_median)}` : "") : "";
    const sel = $("rqNode");
    if (sel) {
      const nodes = [...new Set([...(typeof State !== "undefined" ? Object.keys(State.nodes || {}) : []), ...this.rows.map(r => r.node).filter(Boolean)])].sort();
      const want = `<option value="">все узлы</option>` + nodes.map(n => `<option value="${esc(n)}"${n === this.f.node ? " selected" : ""}>${esc(n)}</option>`).join("");
      if (sel.innerHTML !== want) sel.innerHTML = want;
    }
    const body = $("rqBody");
    if (!body) return;
    const sig = JSON.stringify([this.rows, this.err]);
    if (sig === this.sig && body.childElementCount) return;
    this.sig = sig;
    if (this.err) { body.innerHTML = `<div class="con-errline">⚠ ${esc(this.err)}</div>`; return; }
    if (!this.rows.length) { body.innerHTML = `<div class="small muted us-empty">Запросов нет.</div>`; return; }
    body.innerHTML = `<div class="us-req-wrap"><table class="tbl us-req-tbl"><thead><tr><th>Время</th><th>Кто</th><th>Канал</th><th>Узел</th>
      <th>Модель</th><th title="Токены запроса / ответа">Токены</th><th title="Время до первого слова">1-е слово</th><th>Всего</th><th>Итог</th></tr></thead><tbody>` +
      this.rows.map(r => `<tr class="${r.ok ? "" : "us-req-bad"}"><td class="mono small">${esc(String(r.ts || "").replace("T", " ").slice(5, 19))}</td>
        <td>${esc(r.who || "—")}${r.role ? `<div class="small muted">${esc(r.role)}</div>` : ""}</td><td class="small">${esc(r.channel || "—")}</td>
        <td>${esc(r.node || "—")}</td><td class="small mono">${esc(r.model || "—")}</td>
        <td class="mono small">${r.tokens_in ?? "—"} / ${r.tokens_out ?? "—"}</td><td class="mono small">${this.ms(r.ttft_ms)}</td>
        <td class="mono small">${this.ms(r.latency_ms)}</td><td>${r.ok ? "✓" : `<span title="${esc(r.error || "")}">✗ ${esc(String(r.error || "ошибка").slice(0, 80))}</span>`}</td></tr>`).join("") +
      `</tbody></table></div>`;
  },
};
