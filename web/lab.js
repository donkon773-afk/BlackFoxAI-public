"use strict";
// test-lab — тестовая среда: тот же чат, но узлы обмениваются замечаниями кадрами AML/2.
// Ветки test-lab (t.lab) живут только в этой вкладке; сервер — TaskRunner._lab_worker и aml_lab.py.

const Lab = {
  on: false,          // открыта вкладка test-lab (чат показывает ветки lab)
  draft: null,        // настройки AML текущей ветки
  DEFAULTS: { format: "res_sum", sum_chars: 400, frame_max_tokens: 200, retries: 1, fallback: "prose", moderator_input: "frames", ttl_ms: 60000, reasoning: "none", fixed_drafts: null, draft_chars: 8000, critique_chars: 3000 },
  REASONS: { FACT: "фактическая ошибка", UNSAFE: "опасный совет", MISS: "упущено важное", OTHER: "другой существенный изъян" },   // B40; прежние LOGIC/OFFTOPIC хаб сводит к OTHER

  isLabMode(m) { return m === "aml" || m === "aml_ab"; },
  kindOk(t) { return !!(t && t.lab) === this.on; },

  enter(lab) {
    const changed = this.on !== lab;
    this.on = lab;
    document.body.classList.toggle("lab", lab);
    if (!changed || Poll.firstLoad) return;         // до первой загрузки ветку выберет Poll
    Threads.render();
    const cur = State.threads.find(t => t.id === State.currentThreadId);
    if (cur && this.kindOk(cur)) return;
    const first = State.threads.find(t => this.kindOk(t) && t.is_owner) || State.threads.find(t => this.kindOk(t));
    if (first) Threads.select(first.id);
    else if (lab) this.showEmpty();
    else Threads.create();
  },

  // Во вкладке нет ни одной тестовой ветки: пустой экран с инструкцией, ветка создастся при запуске.
  showEmpty() {
    State.currentThreadId = null; State.thread = null; Chat.msgEls = {};
    $("messages").querySelectorAll(".msg,.active-banner").forEach(e => e.remove());
    $("chatEmpty").style.display = ""; $("chatTitle").value = ""; $("chatMeta").textContent = ""; $("chatBadges").innerHTML = "";
    Chat.mode = "aml";
    document.querySelectorAll("#modeSeg button").forEach(b => b.classList.toggle("active", b.dataset.mode === "aml"));
    this.draft = null; Chat.councilDraft = null;
    Chat.refreshModeUi();
    $("btnSend").style.display = ""; $("btnStop").style.display = "none";
  },

  // Значения по умолчанию — только в памяти: в ветку пишется то, что изменил пользователь (changed)
  // и что ушло с запуском. Иначе панель, открытая до загрузки ветки, затирала бы её настройки.
  ensureDrafts() {
    if (!Chat.councilDraft) {
      const live = State.nodeList().filter(n => n.enabled && n.status !== "offline").map(n => n.key);
      const mod = live.includes($("targetNode").value) ? $("targetNode").value : (live[0] || "");
      const participants = live.filter(k => k !== mod);
      Chat.councilDraft = { nodes: participants, moderator: mod, rounds: 1 };
    } else {
      const mod = Chat.councilDraft.moderator;
      const selected = new Set(Chat.councilDraft.nodes || []);
      if (mod) selected.delete(mod);
      Chat.councilDraft.nodes = State.nodeList()
        .filter(n => n.enabled && n.status !== "offline" && n.key !== mod && selected.has(n.key))
        .map(n => n.key);
    }
    if (!this.draft) this.draft = { ...this.DEFAULTS };
  },

  summary() {
    const c = Chat.councilDraft, d = this.draft || this.DEFAULTS;
    if (!c) return "участники: все включённые узлы";
    const parts = (c.nodes || []).map(k => State.nodes[k]?.avatar || "?").join("");
    const hasFixed = Boolean(d.fixed_drafts && Object.values(d.fixed_drafts).some(v => v && v.trim()));
    return `${parts ? parts + " · " : ""}модератор ${State.nodes[c.moderator]?.avatar || "?"} · ${d.format === "res" ? "только вердикты" : "вердикты + сводка"}${(c.rounds ?? 1) ? "" : " · без замечаний"}${hasFixed ? " · 📝 фикс. черновики" : ""}`;
  },

  changed() {
    clearTimeout(this._t);
    this._t = setTimeout(() => Chat.saveMeta({ aml: this.draft, council: Chat.councilDraft }), 300);
    $("planSummary").textContent = this.summary();
    this.renderPanel();
  },
  toggleNode(key) {
    const c = Chat.councilDraft;
    if (key === c.moderator) return;
    const selected = new Set(c.nodes || []);
    if (selected.has(key)) selected.delete(key);
    else selected.add(key);
    c.nodes = State.nodeList()
      .filter(n => n.enabled && n.status !== "offline" && n.key !== c.moderator && selected.has(n.key))
      .map(n => n.key);
    this.syncFixedDrafts();
    this.changed();
  },
  setModerator(key) {
    const c = Chat.councilDraft;
    const oldMod = c.moderator;
    c.moderator = key;
    const selected = new Set(c.nodes || []);
    selected.delete(key);
    if (oldMod && oldMod !== key) {
      const oldNode = State.nodes[oldMod];
      const isOk = oldNode ? (oldNode.enabled !== false && oldNode.status !== "offline") : true;
      if (isOk) {
        selected.add(oldMod);
      }
    }
    c.nodes = State.nodeList()
      .filter(n => n.enabled && n.status !== "offline" && n.key !== key && selected.has(n.key))
      .map(n => n.key);
    this.syncFixedDrafts();
    this.changed();
  },
  set(k, v) { this.draft[k] = v; this.changed(); },

  setFixedDraft(nodeKey, text) {
    if (!this.draft) this.draft = { ...this.DEFAULTS };
    if (!this.draft.fixed_drafts) this.draft.fixed_drafts = {};
    const trimmed = (text || "").trim();
    if (trimmed) {
      this.draft.fixed_drafts[nodeKey] = trimmed;
    } else {
      delete this.draft.fixed_drafts[nodeKey];
    }
    this.syncFixedDrafts();
    this.changed();
  },
  clearFixedDrafts() {
    if (this.draft) this.draft.fixed_drafts = null;
    this.changed();
  },
  syncFixedDrafts() {
    if (!this.draft || !this.draft.fixed_drafts) return;
    const c = Chat.councilDraft;
    const nodes = c ? (c.nodes || []) : [];
    const fixed = this.draft.fixed_drafts;

    // Delete existing alias keys
    for (const k of Object.keys(fixed)) {
      if (/^D\d+$/.test(k)) {
        delete fixed[k];
      }
    }

    let hasAny = false;
    nodes.forEach((k, idx) => {
      const text = fixed[k];
      if (text && typeof text === "string" && text.trim()) {
        fixed[k] = text.trim();
        fixed[`D${idx + 1}`] = text.trim();
        hasAny = true;
      }
    });

    for (const [k, v] of Object.entries(fixed)) {
      if (!/^D\d+$/.test(k) && v && typeof v === "string" && v.trim()) {
        hasAny = true;
      }
    }

    if (!hasAny) {
      this.draft.fixed_drafts = null;
    }
  },

  renderPanel() {
    this.ensureDrafts();
    const c = Chat.councilDraft, d = this.draft, nodes = State.nodeList();
    const opt = (k, pairs) => pairs.map(([v, l]) => `<option value="${v}" ${String(d[k]) === String(v) ? "selected" : ""}>${l}</option>`).join("");
    const fixed = d.fixed_drafts || {};
    const hasFixed = Boolean(d.fixed_drafts && Object.values(d.fixed_drafts).some(v => v && v.trim()));
    const parts = c.nodes || [];
    const draftSlots = parts.map((k, idx) => ({ id: `D${idx + 1}`, key: k, node: State.nodes[k] || { name: k, avatar: "🖥️" } }));
    $("panel-lab").innerHTML = `<div class="row wrap"><b>🧪 Настройки test-lab</b><span class="muted small">как узлы обмениваются замечаниями через AML</span><span class="grow"></span>
        <button class="btn sm" onclick="Lab.showGuide()">ℹ Инструкция</button><button class="btn ghost sm" onclick="Chat.togglePanel(null)">✕</button></div>
      <div class="row wrap" style="margin-top:6px"><span class="small muted">Участники:</span>${nodes.map(n => {
        const isMod = c.moderator === n.key;
        if (isMod) {
          return `<button class="chip off" style="--nc:${n.color};opacity:0.65;cursor:default" title="Модератор (выбирается в поле «Модератор» ниже, не участвует в оценке)" disabled>${n.avatar} ${esc(n.name)} <small style="opacity:0.8">(модератор)</small></button>`;
        }
        return `<button class="chip ${(c.nodes || []).includes(n.key) ? "on" : ""} ${n.enabled ? "" : "off"}" style="--nc:${n.color}" onclick="Lab.toggleNode('${n.key}')">${n.avatar} ${esc(n.name)}</button>`;
      }).join("")}</div>
      <div class="lab-grid">
        <label>Модератор<select class="sm" onchange="Lab.setModerator(this.value)">${nodes.map(n => `<option value="${n.key}" ${c.moderator === n.key ? "selected" : ""}>${n.avatar} ${esc(n.name)}</option>`).join("")}</select></label>
        <label>Замечания<select class="sm" onchange="Chat.councilDraft.rounds=+this.value;Lab.changed()"><option value="1" ${(c.rounds ?? 1) ? "selected" : ""}>да — один раунд</option><option value="0" ${(c.rounds ?? 1) ? "" : "selected"}>нет — сразу итог</option></select></label>
        <label>Формат кадров<select class="sm" onchange="Lab.set('format',this.value)">${opt("format", [["res_sum", "вердикты + SUM/NXT"], ["res", "только вердикты"]])}</select></label>
        <label>Длина SUM/NXT, симв.<input type="number" class="sm" min="60" max="1000" step="20" value="${d.sum_chars ?? 400}" onchange="Lab.set('sum_chars',+this.value)"></label>
        <label title="Длиннее — участникам и модератору уходит начало с пометкой «обрезано»">Черновик до, симв.<input type="number" class="sm" min="500" max="20000" step="500" value="${d.draft_chars ?? 8000}" onchange="Lab.set('draft_chars',+this.value)"></label>
        <label title="Предел замечания прозой для модератора; длиннее — с пометкой «обрезано»">Замечание до, симв.<input type="number" class="sm" min="100" max="8000" step="100" value="${d.critique_chars ?? 3000}" onchange="Lab.set('critique_chars',+this.value)"></label>
        <label>max_tokens кадра<input type="number" class="sm" min="48" max="800" step="16" value="${d.frame_max_tokens}" onchange="Lab.set('frame_max_tokens',+this.value)"></label>
        <label>Повторов при ошибке<select class="sm" onchange="Lab.set('retries',+this.value)">${opt("retries", [[0, "0"], [1, "1"], [2, "2"]])}</select></label>
        <label>Если кадр не принят<select class="sm" onchange="Lab.set('fallback',this.value)">${opt("fallback", [["prose", "замечания прозой"], ["skip", "пропустить участника"]])}</select></label>
        <label>Модератор читает<select class="sm" onchange="Lab.set('moderator_input',this.value)">${opt("moderator_input", [["frames", "сами кадры + легенда"], ["decoded", "расшифровку кадров"]])}</select></label>
        <label title="Модели вроде qwen3.5 перед ответом «думают» и тратят на это тысячи токенов — разница AML и прозы тонет в этом шуме">Размышления моделей<select class="sm" onchange="Lab.set('reasoning',this.value)">${opt("reasoning", [["none", "выключить (рекомендуется)"], ["inherit", "как в 🎛 / skill"]])}</select></label>
      </div>
      <details class="lab-fixed-wrap" style="margin-top:10px;border:1px dashed var(--line-2);border-radius:6px;padding:8px 10px;" ${hasFixed ? "open" : ""}>
        <summary style="cursor:pointer;font-size:12px;display:flex;align-items:center;gap:6px"><b>📝 Фиксированные черновики (D1/D2 вручную)</b>${hasFixed ? ' <span class="badge ok" style="font-size:11px">активны</span>' : ' <span class="muted small">— для контролируемых прогонов</span>'}</summary>
        <div class="small muted" style="margin:4px 0 6px">Если поле заполнено, модель не генерирует черновик заново, а протокол сразу оценивает введённый текст. Позволяет точно воспроизвести ошибку FACT/MISS или проверить кворум.</div>
        <div style="display:flex;flex-direction:column;gap:6px">
          ${draftSlots.length ? draftSlots.map(s => `<div class="lab-fixed-item">
            <div class="row" style="margin-bottom:2px">
              <span class="small"><b>${s.id}</b> ${s.node ? `${s.node.avatar || ""} ${esc(s.node.name)}` : '<span class="muted">(участник ' + s.id + ')</span>'}</span>
              <span class="grow"></span>
              ${(fixed[s.key] || fixed[s.id]) ? `<button class="btn ghost sm" style="padding:1px 6px;font-size:11px" onclick="Lab.setFixedDraft('${s.key}', '')">✕ стереть</button>` : ""}
            </div>
            <textarea class="sm" rows="3" style="width:100%;font-family:monospace;font-size:12px;resize:vertical;box-sizing:border-box"
              placeholder="Текст черновика ${s.id} (${esc(s.node.name)}) вручную (если пусто — модель отвечает сама)..."
              onchange="Lab.setFixedDraft('${s.key}', this.value)">${esc(fixed[s.key] || fixed[s.id] || "")}</textarea>
          </div>`).join("") : '<div class="muted small">Выберите минимум два узла-участника</div>'}
        </div>
        <div class="row" style="margin-top:6px">
          ${hasFixed ? '<button class="btn sm ghost" onclick="Lab.clearFixedDrafts()">Сбросить все черновики</button>' : ''}
          <span class="muted small" style="margin-left:auto">Сохраняются в текущей ветке</span>
        </div>
      </details>
      <div class="muted small" style="margin-top:6px">Нужно минимум два участника. Модератор выбирается отдельно и не оценивает черновики. В режиме «⚖ A/B» замечания делаются двумя способами на одних и тех же черновиках.</div>`;
  },

  // ---- сообщение test-lab: обсуждение, кадры, метрики
  status(e) {
    if (e.kind !== "aml") return "";
    if (e.status === "streaming") return '<span class="badge">⏳</span>';
    if (e.valid) return `<span class="badge ok" title="Кадр собран и прочитан кодеком AML">✓ кадр принят${e.retries ? " после " + e.retries + " повт." : ""}${e.strict ? "" : " (с мусором вокруг)"}</span>`;
    if (e.fallback) return '<span class="badge warn" title="Модель так и не выдала верный кадр — её замечания взяты прозой">✗ кадр не принят → проза</span>';
    return '<span class="badge err">✗ кадр не принят</span>';
  },
  entryHtml(e) {
    const label = e.kind === "draft" ? `черновик ${e.draft}` : e.kind === "aml" ? "замечания · AML" : "замечания · проза";
    const meta = [e.latency_ms ? fmtMs(e.latency_ms) : "", e.tokens ? e.tokens + " tok" : ""].filter(Boolean).join(" · ");
    const err = e.status === "error" ? ` · <span style="color:var(--err)">ошибка: ${esc(e.error || "")}</span>` : "";
    let body;
    if (e.kind === "aml" && e.valid) body = `<pre class="aml-wire">${esc(e.content)}</pre>`;
    else if (e.kind === "aml" && e.status !== "streaming") {
      body = (e.fallback ? `<div class="md">${md(e.content)}</div>` : "") +
        `<details class="aml-raw"><summary>Ответ модели и причины отказа</summary><pre class="aml-wire">${esc(e.raw || "")}</pre>${(e.errors || []).length ? `<ul class="small">${e.errors.map(x => `<li>${esc(x)}</li>`).join("")}</ul>` : ""}</details>`;
    } else body = e.kind === "aml" ? `<pre class="aml-wire">${esc(e.content)}</pre>` : `<div class="md">${md(e.content)}</div>`;
    const notes = (e.notes || []).length ? `<div class="muted small">${e.notes.map(esc).join("; ")}</div>` : "";
    return `<div class="disc ${e.kind === "draft" ? "draft" : "critique"}" style="--nc:${e.color || "var(--line-2)"}"><div class="disc-h">${e.avatar || ""} <b>${esc(e.node_name)}</b> · ${label}${meta ? " · " + meta : ""}${err} ${this.status(e)}</div>${body}${notes}</div>`;
  },
  discussionHtml(m, streaming) {
    const disc = m.discussion || [];
    const phase = { drafts: "черновики и замечания", synthesis: "итоговый ответ", done: "" }[m.phase] || "";
    const who = (m.participants || []).map(p => `<span title="${esc(p.name)}">${p.avatar}${p.draft ? "<sub>" + p.draft + "</sub>" : ""}</span>`).join(" ");
    const open = streaming ? "open" : "";
    return `<details class="council lab-disc" data-k="c" ${open}><summary>🗣 Обсуждение узлов (${disc.length}${phase && streaming ? " · " + phase + "…" : ""}) — ${who}</summary>
      <div class="council-body">${disc.map(e => this.entryHtml(e)).join("") || '<div class="muted small">ещё нет</div>'}</div></details>${this.metricsHtml(m)}${this.abHtml(m)}`;
  },
  sec(ms) { return ms == null ? "—" : (ms / 1000).toFixed(1) + " с"; },
  metricsHtml(m) {
    const x = m.lab_metrics || {};
    if (!x.drafts_ms) return "";
    const items = [["черновики", this.sec(x.drafts_ms)]];
    if (x.drafts_truncated) items.push(["⚠ черновики обрезаны", `${x.drafts_truncated} · предел ${x.draft_chars_limit} симв.`]);
    if (x.critique_skipped) items.push(["⚠", x.critique_skipped]);
    if (x.critique_calls) {
      items.push(["замечания", `${this.sec(x.critique_ms)} · ${x.critique_tokens} tok`]);
      if (m.lab === "aml") items.push(["кадры приняты", `${x.frames_valid}/${x.critique_calls}${x.retries ? " · повторов " + x.retries : ""}${x.fallbacks ? " · в прозу " + x.fallbacks : ""}`]);
    }
    if (x.moderator_input_chars != null) items.push(["замечания для модератора", x.moderator_input_chars + " симв."
      + (x.critique_chars_full != null ? ` · до обрезки ${x.critique_chars_full}` : "") + (x.critiques_truncated ? ` · обрезано ${x.critiques_truncated}` : "")]);
    if (x.synthesis_ms != null) items.push(["итог", `${this.sec(x.synthesis_ms)} · ${x.synthesis_tokens} tok`]);
    if (x.execution_ms != null) items.push(["исполнение", `${this.sec(x.execution_ms)} · ${x.execution_tokens} tok${x.gui_node ? " · " + (State.nodes[x.gui_node]?.name || x.gui_node) : ""}`]);
    if (x.total_ms != null) items.push(["всего", this.sec(x.total_ms)]);
    return `<div class="lab-metrics">${items.map(([k, v]) => `<span><i>${k}</i> ${esc(v)}</span>`).join("")}</div>`;
  },
  abHtml(m) {
    if (!m.ab) return "";
    // черновики общие, поэтому сравниваем только то, что после них: замечания + итог
    const rest = x => ({ ...x, _rest: x.synthesis_ms == null ? null : (x.critique_ms || 0) + x.synthesis_ms });
    const p = rest(m.ab.prose || {}), a = rest(m.ab.aml || {});
    const row = (label, k, fmt, lowerBetter = true) => {
      const pv = p[k], av = a[k];
      if (pv == null || av == null) return "";
      const d = pv ? Math.round((av - pv) / pv * 100) : 0;
      const good = lowerBetter ? d < 0 : d > 0;
      return `<tr><td>${label}</td><td>${fmt(pv)}</td><td>${fmt(av)}</td><td class="${d === 0 ? "" : good ? "ok" : "bad"}">${d > 0 ? "+" : ""}${d}%</td></tr>`;
    };
    const s = v => this.sec(v), n = v => String(v);
    return `<div class="lab-ab"><b>⚖ Сравнение на одних и тех же черновиках</b>
      <table><thead><tr><th></th><th>проза</th><th>AML</th><th>разница</th></tr></thead><tbody>
      ${row("замечания: токены", "critique_tokens", n)}${row("замечания: время", "critique_ms", s)}${row("вход модератора, симв.", "moderator_input_chars", n)}${row("замечания до обрезки, симв.", "critique_chars_full", n)}
      ${row("итог: токены", "synthesis_tokens", n)}${row("итог: время", "synthesis_ms", s)}${row("всего без черновиков", "_rest", s)}
      </tbody></table><div class="muted small">Зелёным — где AML выгоднее. Качество сравните сами: ответ «проза» выше, «AML» — здесь. Одно измерение — не вывод: повторите на нескольких задачах.</div></div>`;
  },

  showGuide() { UI.info("🧪 test-lab — тестовая среда AML", this.GUIDE_HTML, true); },

  GUIDE_HTML: `
<p><b>test-lab</b> — тестовая среда. Это тот же чат, что во вкладке «Чат», но узлы кластера передают друг другу замечания не обычным текстом, а <b>кадрами AML/2</b> — компактным машинным языком для общения моделей. Вам ответ по-прежнему приходит обычным текстом.</p>
<p><b>Зачем:</b> проверить на ваших собственных задачах, экономит ли AML время и токены и не страдает ли от этого качество ответа.</p>
<h4>Как проходит запрос</h4>
<ol>
  <li><b>Черновики.</b> Каждый выбранный узел отвечает на вопрос; черновики получают метки D1, D2, … Также черновики можно задать вручную (блок «Фиксированные черновики») для детерминированного тестирования протокола.</li>
  <li><b>Замечания.</b> Каждый узел оценивает чужие черновики строками AML: <code>*ACC:#D2</code> — годится как основа, <code>*REJ:#D3|rs:FACT</code> — есть изъян (код причины: FACT, UNSAFE, MISS, OTHER; замечание только об изложении (STYLE) черновик не отклоняет), <code>SUM:"…"</code> — главные замечания, <code>NXT:"…"</code> — что взять в итог. Хаб сам ставит конверт кадра (кто, кому, когда) и проверяет каждый кадр кодеком AML. Неверный кадр — повтор; если и он не принят — замечания берутся прозой.</li>
  <li><b>Итог.</b> Модератор собирает один ответ из черновиков и замечаний. Модератор выбирается отдельным узлом и не участвует в числе критиков.</li>
</ol>
<h4>Режимы</h4>
<ul>
  <li><b>🧪 AML-консилиум</b> — только вариант с AML: быстрее, для обычной работы в тестовой среде.</li>
  <li><b>⚖ A/B: проза ↔ AML</b> — одни и те же черновики, замечания двумя способами. Получите два итоговых ответа и таблицу сравнения. Идёт примерно вдвое дольше, зато сравнение честное.</li>
</ul>
<h4>Как читать результат</h4>
<ul>
  <li>Под ответом — <b>метрики</b>: время этапов, токены на замечания, сколько кадров принято с первого раза.</li>
  <li>«🗣 Обсуждение узлов» раскрывает черновики и сами кадры; у каждого кадра — отметка «принят / не принят».</li>
  <li>В A/B сравните два ответа по смыслу. Если ответ AML не хуже, а замечания короче и быстрее — на вашей задаче AML работает.</li>
</ul>
<h4>Настройки (кнопка «🧪 Настройки AML»)</h4>
<ul>
  <li><b>Участники и модератор</b> — участники пишут и оценивают черновики; модератор выбирается отдельным узлом (не из участников консилиума).</li>
  <li><b>Формат кадров</b> — «вердикты + SUM/NXT» (по умолчанию) или «только вердикты» (короче всего, но модератор узнаёт меньше).</li>
  <li><b>Длина SUM/NXT</b> (по умолчанию 400 симв.) и <b>max_tokens кадра</b> — пределы размера замечаний.</li>
  <li><b>Фиксированные черновики (D1/D2)</b> — ручной ввод черновиков для воспроизводимых и контролируемых прогонов протокола.</li>
  <li><b>Повторов при ошибке</b> и <b>если кадр не принят</b> — что делать, когда модель пишет неверный кадр.</li>
  <li><b>Модератор читает</b> — сами кадры с легендой языка или их расшифровку обычным текстом.</li>
</ul>
<h4>Важно</h4>
<ul>
  <li>Ветки test-lab видны только в этой вкладке и не смешиваются с обычными чатами.</li>
  <li>Время зависит от загрузки узлов: сравнивайте в режиме A/B, а не двумя отдельными запросами.</li>
  <li>Небольшие модели иногда пишут неверные кадры — это нормально, среда как раз это и измеряет.</li>
  <li><b>Размышления моделей.</b> Модели вроде qwen3.5 перед ответом «думают» и тратят на это тысячи токенов — разница между AML и прозой тонет в этом шуме. Поэтому test-lab по умолчанию <b>выключает размышления</b> на всех этапах, независимо от 🎛 и skill (настройка «Размышления моделей»). Некоторые модели (например, qwen3.5-4b-abliterated) думают всё равно — им хаб при повторе поднимает лимит кадра. Если черновиков с ответом меньше двух, замечаний не будет и AML не проверится — вкладка об этом предупредит.</li>
  <li>Одно измерение — не вывод: прогоните несколько разных задач.</li>
</ul>`,
};
