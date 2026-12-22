/* BlackFox AI Workstation — схемы для справки (часть 1): примитивы SVG и общие рисунки.
   Всё рисуется кодом и красится токенами темы (см. help.css), поэтому схемы одинаково читаются
   в тёмной, светлой и цветных темах. Размеры — в единицах viewBox. */
"use strict";

const HelpFig = {
  /* ---------- примитивы ---------- */
  e(s) { return String(s).replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;"); },

  /** Текст. cls — классы из help.css (t-s, t-b, t-c ...). */
  T(x, y, s, cls = "") { return `<text x="${x}" y="${y}"${cls ? ` class="${cls}"` : ""}>${this.e(s)}</text>`; },

  /** Блок. kind: hub | node | user | cloud | bad | mute | glass. t — заголовок, s — подпись (строка или массив строк). */
  box(x, y, w, h, o = {}) {
    const lines = o.s ? [].concat(o.s) : [];
    const n = lines.length + 1, lh = 15, top = y + h / 2 - (n * lh) / 2 + 11;
    const txt = this.T(x + w / 2, top, o.t, "t-c t-b") + lines.map((l, i) => this.T(x + w / 2, top + (i + 1) * lh, l, "t-c t-s")).join("");
    const at = (o.go ? ` data-go="${o.go}"` : "") + (o.step ? ` data-s="${o.step}"` : "") + (o.m ? ` data-m="${o.m}"` : "");
    return `<g class="nd ${o.kind || ""}${o.step ? " hf-s" : ""}"${at}${o.tip ? `><title>${this.e(o.tip)}</title>` : ">"}<rect class="bx" x="${x}" y="${y}" width="${w}" height="${h}" rx="${o.r || 11}"/>${txt}</g>`;
  },

  /** Стрелка по точкам. o: cls (acc|sig|ok|warn|err), dash, flow, step, both, label{x,y,t}. */
  arrow(pts, o = {}) {
    const d = pts.map((p, i) => (i ? "L" : "M") + p[0] + " " + p[1]).join(" ");
    const head = (a, b) => {
      const ang = Math.atan2(b[1] - a[1], b[0] - a[0]), s = 9, w = 4.6;
      const bx = b[0] - Math.cos(ang) * s, by = b[1] - Math.sin(ang) * s;
      const px = -Math.sin(ang) * w, py = Math.cos(ang) * w;
      return `<polygon class="ah ${o.cls || ""}" points="${b[0]},${b[1]} ${(bx + px).toFixed(1)},${(by + py).toFixed(1)} ${(bx - px).toFixed(1)},${(by - py).toFixed(1)}"/>`;
    };
    const n = pts.length;
    let h = head(pts[n - 2], pts[n - 1]);
    if (o.both) h += head(pts[1], pts[0]);
    const lab = o.label ? this.T(o.label.x, o.label.y, o.label.t, `t-xs${o.label.c === false ? "" : " t-c"}`) : "";
    return `<g${o.step ? ` class="hf-s" data-s="${o.step}"` : ""}><path class="ln ${o.cls || ""}${o.dash ? " dash" : ""}${o.flow ? " flow" : ""}" d="${d}"/>${h}${lab}</g>`;
  },

  pill(x, y, w, t, cls = "", step) {
    return `<g class="pill ${cls}${step ? " hf-s" : ""}"${step ? ` data-s="${step}"` : ""}><rect x="${x}" y="${y}" width="${w}" height="20" rx="10"/>${this.T(x + w / 2, y + 14, t, "t-c t-s")}</g>`;
  },

  zone(x, y, w, h, label, cls = "") {
    return `<rect class="zone ${cls}" x="${x}" y="${y}" width="${w}" height="${h}" rx="16"/>${label ? this.T(x + 14, y + 18, label, "t-xs t-b") : ""}`;
  },

  /** Номерной маркер для схем-«анатомий». */
  mk(x, y, m) { return `<g class="mk" data-m="${m}"><circle cx="${x}" cy="${y}" r="10"/>${this.T(x, y + 0.5, m)}</g>`; },

  /** Область схемы-«анатомии»: подсвечивается вместе со строкой пояснения. */
  reg(x, y, w, h, m, inner = "") { return `<g class="reg" data-m="${m}"><rect class="rr" x="${x}" y="${y}" width="${w}" height="${h}" rx="8"/>${inner}</g>`; },

  svg(w, h, inner, label, mw) {
    return `<svg class="hf-svg" viewBox="0 0 ${w} ${h}"${mw ? ` style="max-width:${mw}px;min-width:0"` : ""} role="img" aria-label="${this.e(label || "Схема")}"><title>${this.e(label || "Схема")}</title>${inner}</svg>`;
  },

  /** Обёртка-рисунок. o: steps[] (HTML), legend[[kind, text]], caption, play (по умолчанию true при steps), m (steps — это подписи меток). */
  fig(title, w, h, inner, o = {}) {
    const steps = o.steps || [];
    const play = steps.length && !o.m && o.play !== false;
    const lg = (o.legend || []).map(([k, t]) => `<span><i class="lg-${k}"></i>${t}</span>`).join("");
    return `<figure class="hf">
      <div class="hf-head"><span>${title}</span><span class="grow"></span>${play ? `<button class="btn sm hf-play" type="button">▶ Показать по шагам</button>` : ""}</div>
      <div class="hf-view">${this.svg(w, h, inner, o.label || title, o.maxw)}</div>
      ${lg ? `<div class="hf-legend">${lg}</div>` : ""}
      ${steps.length ? `<ol class="hf-steps">${steps.map((s, i) => o.m ? `<li data-m="${o.m[i]}">${s}</li>` : `<li data-s="${i + 1}">${s}</li>`).join("")}</ol>` : ""}
      ${o.caption ? `<figcaption>${o.caption}</figcaption>` : ""}
    </figure>`;
  },

  /** Рисунок со вкладками. panes: [{id, label, w, h, inner, note}] */
  tabs(title, panes, o = {}) {
    return `<figure class="hf" data-first-tab="1">
      <div class="hf-head"><span>${title}</span></div>
      <div class="hf-tabs">${panes.map(p => `<button type="button" data-pane="${p.id}">${p.label}</button>`).join("")}</div>
      ${panes.map(p => `<div class="hf-pane" data-pane="${p.id}"><div class="hf-view">${this.svg(p.w, p.h, p.inner, p.label)}</div>${p.note ? `<div class="hf-note">${p.note}</div>` : ""}</div>`).join("")}
      ${o.caption ? `<figcaption>${o.caption}</figcaption>` : ""}
    </figure>`;
  },

  /* ---------- главная карта справки ---------- */
  overview() {
    const B = (...a) => this.box(...a), A = (...a) => this.arrow(...a);
    const inner =
      this.zone(8, 92, 744, 300, "Частная сеть Tailscale — всё, что внутри, недоступно из интернета", "ok") +
      B(300, 8, 180, 56, { kind: "cloud", t: "☁ Sky", s: "облачные агенты", go: "clouds/sky", tip: "Глава 8: Sky" }) +
      B(24, 170, 150, 84, { kind: "user", t: "Вы", s: ["браузер, телефон", "чат, узлы, админка"], go: "ui", tip: "Глава 3: интерфейс" }) +
      B(290, 150, 200, 124, { kind: "hub", t: "Хаб", s: ["чаты и ветки, роли,", "очередь задач, вход,", "учёт и журнал"], go: "arch", tip: "Глава 2: как устроен кластер" }) +
      B(590, 106, 150, 62, { kind: "node", t: "Узел: ПК", s: "LM Studio · RTX 3060", go: "nodes" }) +
      B(590, 190, 150, 62, { kind: "node", t: "Узел: ноутбук", s: "llama.cpp · RTX 3070", go: "nodes" }) +
      B(590, 274, 150, 62, { kind: "node", t: "Узел: MacBook", s: "Ollama / MLX", go: "nodes" }) +
      B(60, 318, 200, 56, { kind: "glass", t: "🔌 MCP-шлюз", s: "внешние агенты по токену", go: "terminal", tip: "Глава 9: Терминал и MCP" }) +
      B(300, 318, 190, 56, { kind: "bad", t: "🛡 Bastion", s: "вход · пароль · kill-switch", go: "security", tip: "Глава 10: безопасность" }) +
      A([[174, 212], [290, 212]], { cls: "acc", both: true, flow: true }) +
      A([[490, 192], [540, 192], [540, 137], [590, 137]], { cls: "sig", both: true, flow: true }) +
      A([[490, 212], [590, 221]], { cls: "sig", both: true, flow: true }) +
      A([[490, 232], [540, 232], [540, 305], [590, 305]], { cls: "sig", both: true, flow: true }) +
      A([[390, 64], [390, 150]], { cls: "warn", dash: true, both: true }) +
      A([[260, 346], [330, 346], [330, 274]], { cls: "acc", dash: true }) +
      A([[395, 318], [395, 274]], { cls: "err", dash: true }) +
      this.T(404, 80, "запросы к облаку проходят фильтр секретов", "t-xs");
    return this.fig("🗺 Карта кластера: нажмите на любой блок — откроется нужная глава", 760, 400, inner, {
      label: "Схема: вы, хаб, узлы, облако Sky, MCP-шлюз и защита Bastion",
      caption: "Вы работаете через хаб. Он сам находит подходящий узел, передаёт ему вопрос и возвращает ответ. Облако и внешние агенты подключаются только осознанно и по тому же входу.",
    });
  },

  /* ---------- как проходит запрос ---------- */
  request() {
    const B = (...a) => this.box(...a), A = (...a) => this.arrow(...a);
    const inner =
      B(14, 78, 140, 84, { kind: "user", t: "Вы", s: ["ветка, режим,", "skill, файлы"], step: 1 }) +
      this.zone(190, 14, 400, 218, "Хаб собирает запрос", "acc") +
      this.pill(210, 36, 170, "вход и роль пользователя", "ok", 2) +
      this.pill(398, 36, 172, "правило языка ответа", "acc", 2) +
      this.pill(210, 70, 170, "история ветки (последние обмены)", "acc", 2) +
      this.pill(398, 70, 172, "роль узла + skill", "acc", 2) +
      this.pill(210, 104, 170, "текст из файлов", "sig", 3) +
      this.pill(398, 104, 172, "поиск в интернете", "sig", 3) +
      B(238, 150, 304, 62, { kind: "hub", t: "Хаб: очередь и выбор узла", s: "режим решает, кому и в каком порядке", step: 4 }) +
      B(624, 70, 126, 100, { kind: "node", t: "Узел", s: ["модель +", "/v1/chat/", "completions"], step: 5 }) +
      A([[154, 120], [190, 120]], { cls: "acc", step: 1 }) +
      A([[542, 181], [590, 181], [590, 120], [624, 120]], { cls: "sig", step: 4, flow: true }) +
      A([[624, 150], [600, 150], [600, 258], [150, 258], [150, 176]], { cls: "ok", step: 6, flow: true, dash: true }) +
      this.T(380, 252, "ответ идёт потоком: вы видите текст по мере генерации", "t-xs t-c");
    return this.fig("Путь одного сообщения", 770, 280, inner, {
      label: "Схема: сообщение проходит через хаб к узлу и возвращается потоком",
      steps: [
        "<b>Вы пишете задачу.</b> Выбираете режим, узел, skill, прикладываете файлы.",
        "<b>Хаб проверяет вход</b> и собирает запрос: историю ветки, роль узла, skill и правило языка.",
        "<b>Дополнения.</b> Текст из файлов и, если нужно, найденные страницы из интернета.",
        "<b>Хаб ставит задачу в очередь</b> и отправляет её выбранным узлам.",
        "<b>Узел генерирует ответ</b> своей моделью. Хаб сам модель не запускает.",
        "<b>Ответ возвращается потоком</b> в браузер и сохраняется в ветке.",
      ],
    });
  },

  /* ---------- режимы выполнения ---------- */
  modes() {
    const B = (...a) => this.box(...a), A = (...a) => this.arrow(...a);
    const you = B(12, 70, 90, 50, { kind: "user", t: "Вы" });
    const nd = (x, y, t, s) => B(x, y, 112, 46, { kind: "node", t, s });
    const W = 700, H = 200;
    return this.tabs("Режимы выполнения: как задача распределяется между узлами", [
      { id: "single", label: "🎯 Один узел", w: W, h: H,
        inner: you + B(280, 62, 130, 66, { kind: "hub", t: "Хаб", s: "история ветки" }) + nd(560, 72, "Узел", "выбранный") +
          A([[102, 95], [280, 95]], { cls: "acc", flow: true }) + A([[410, 95], [560, 95]], { cls: "sig", flow: true }) +
          A([[560, 118], [520, 150], [150, 150], [90, 122]], { cls: "ok", dash: true }),
        note: "Запрос уходит одному узлу вместе с историей ветки. Самый частый случай. Для администратора рядом есть выбор модели на узле." },
      { id: "all", label: "⚡ Все узлы", w: W, h: H,
        inner: you + B(250, 62, 110, 66, { kind: "hub", t: "Хаб" }) + nd(520, 12, "Узел A") + nd(520, 76, "Узел B") + nd(520, 140, "Узел C") +
          A([[102, 95], [250, 95]], { cls: "acc", flow: true }) + A([[360, 85], [440, 85], [440, 35], [520, 35]], { cls: "sig", flow: true }) +
          A([[360, 95], [520, 99]], { cls: "sig", flow: true }) + A([[360, 105], [440, 105], [440, 163], [520, 163]], { cls: "sig", flow: true }) +
          this.T(640, 100, "три ответа", "t-xs") + this.T(640, 114, "рядом друг с другом", "t-xs"),
        note: "Один вопрос параллельно уходит на все включённые узлы. Ответы показываются отдельно: удобно сравнить модели или роли." },
      { id: "pipeline", label: "🔄 Конвейер", w: W, h: H,
        inner: you + nd(150, 72, "Этап 1", "черновик") + nd(300, 72, "Этап 2", "проверка") + nd(450, 72, "Этап 3", "оформление") + B(600, 70, 90, 50, { kind: "user", t: "Итог" }) +
          A([[102, 95], [150, 95]], { cls: "acc" }) + A([[262, 95], [300, 95]], { cls: "sig", flow: true }) + A([[412, 95], [450, 95]], { cls: "sig", flow: true }) + A([[562, 95], [600, 95]], { cls: "ok", flow: true }) +
          this.T(350, 160, "результат этапа попадает в следующий (по умолчанию до 1500–3000 символов)", "t-xs t-c"),
        note: "Этапы идут по очереди. Кнопка «🔄 Этапы» меняет план только в этой ветке. Достаточно двух этапов. Обмен между этапами можно вести кадрами AML или обычным текстом." },
      { id: "hybrid", label: "🧩 Гибрид", w: W, h: H,
        inner: you + nd(150, 20, "Этап 1", "узел A") + nd(150, 82, "Этап 1", "узел B") + nd(330, 50, "Этап 2", "сводка") + nd(500, 50, "Этап 3", "проверка") + B(630, 56, 62, 34, { kind: "user", t: "Итог" }) +
          A([[102, 95], [126, 95], [126, 43], [150, 43]], { cls: "acc" }) + A([[126, 95], [126, 105], [150, 105]], { cls: "acc" }) +
          A([[262, 43], [296, 43], [296, 73], [330, 73]], { cls: "sig", flow: true }) + A([[262, 105], [296, 105], [296, 80], [330, 80]], { cls: "sig", flow: true }) +
          A([[442, 73], [500, 73]], { cls: "sig", flow: true }) + A([[612, 73], [630, 73]], { cls: "ok" }) +
          this.T(350, 175, "у этапа свой «контекст»: все этапы · только предыдущий · без контекста", "t-xs t-c"),
        note: "Своя схема: на этапе могут работать несколько узлов параллельно. История ветки передаётся только первому этапу. Заготовки «Взять конвейер» и «Все узлы» избавляют от ручной сборки." },
      { id: "council", label: "🤝 Консилиум", w: W, h: 210,
        inner: you + B(130, 18, 110, 38, { kind: "node", t: "Участник 1" }) + B(130, 66, 110, 38, { kind: "node", t: "Участник 2" }) + B(130, 114, 110, 38, { kind: "node", t: "Участник 3" }) +
          this.zone(270, 8, 150, 152, "Обсуждение", "acc") +
          this.pill(290, 36, 110, "замечания", "warn") + this.pill(290, 66, 110, "замечания", "warn") + this.pill(290, 96, 110, "замечания", "warn") +
          B(470, 54, 120, 64, { kind: "hub", t: "Модератор", s: "один ответ" }) + B(618, 62, 72, 48, { kind: "user", t: "Итог" }) +
          A([[102, 95], [116, 95], [116, 37], [130, 37]], { cls: "acc" }) + A([[116, 95], [116, 133], [130, 133]], { cls: "acc" }) + A([[102, 95], [130, 85]], { cls: "acc" }) +
          A([[240, 37], [270, 60]], { cls: "sig" }) + A([[240, 85], [270, 85]], { cls: "sig" }) + A([[240, 133], [270, 110]], { cls: "sig" }) +
          A([[420, 86], [470, 86]], { cls: "sig", flow: true }) + A([[590, 86], [618, 86]], { cls: "ok" }) +
          this.T(270, 182, "1 · черновики   2 · раунды замечаний   3 · общий ответ", "t-xs"),
        note: "В чате вы видите одно сообщение, обсуждение свёрнуто внутри. Рекомендация: 3–4 участника, 1 раунд, модератор — самый сильный узел. Времени уходит примерно на три обычных ответа." },
    ], { caption: "Переключайте вкладки над схемой. Для обычных задач хватает режима «Один узел»: остальные нужны, когда важно сравнить, проверить или собрать цепочку." });
  },

  /* ---------- анатомия экрана ---------- */
  anatomy() {
    const R = (...a) => this.reg(...a), M = (...a) => this.mk(...a);
    const rows = (x, y, n, w) => Array.from({ length: n }, (_, i) => `<rect x="${x}" y="${y + i * 17}" width="${w}" height="9" rx="4.5" fill="var(--bg-3)"/>`).join("");
    const inner =
      `<rect x="0.5" y="0.5" width="759" height="439" rx="14" fill="var(--bg)" stroke="var(--line-2)"/>` +
      R(6, 6, 118, 428, 1, rows(18, 44, 8, 94) + this.T(48, 22, "меню", "t-xs")) +
      R(130, 6, 116, 428, 2, rows(142, 50, 7, 92) + this.T(172, 22, "ветки", "t-xs") + `<rect x="142" y="30" width="92" height="14" rx="5" fill="var(--accent-soft)"/>`) +
      R(252, 6, 502, 34, 3, `<rect x="262" y="14" width="150" height="18" rx="9" fill="var(--bg-3)"/>` + this.T(272, 27, "Перейти… Ctrl K", "t-xs") + `<circle cx="640" cy="23" r="6" fill="var(--err)"/><rect x="654" y="16" width="44" height="14" rx="7" fill="var(--bg-3)"/><rect x="704" y="16" width="40" height="14" rx="7" fill="var(--bg-3)"/>`) +
      R(252, 44, 502, 40, 4, `<circle cx="300" cy="64" r="11" fill="color-mix(in srgb, var(--signal) 30%, transparent)" stroke="var(--signal)"/><circle cx="350" cy="64" r="11" fill="color-mix(in srgb, var(--signal) 30%, transparent)" stroke="var(--signal)"/><circle cx="400" cy="64" r="11" fill="none" stroke="var(--text-3)" stroke-dasharray="3 3"/>` + this.T(430, 68, "узлы: имя · модель · пинг · ON/OFF", "t-xs")) +
      R(252, 88, 502, 28, 5, this.T(264, 106, "Название ветки", "t-s t-b") + `<rect x="560" y="95" width="56" height="14" rx="7" fill="var(--bg-3)"/><rect x="622" y="95" width="62" height="14" rx="7" fill="var(--bg-3)"/><rect x="690" y="95" width="56" height="14" rx="7" fill="var(--bg-3)"/>`) +
      R(252, 120, 502, 190, 6, `<rect x="264" y="132" width="250" height="40" rx="9" fill="var(--bg-2)"/><rect x="480" y="182" width="262" height="52" rx="9" fill="var(--accent-soft)"/><rect x="264" y="244" width="300" height="56" rx="9" fill="var(--bg-2)"/>`) +
      R(252, 314, 502, 28, 7, `<rect x="262" y="320" width="230" height="16" rx="8" fill="var(--bg-3)"/><rect x="498" y="320" width="76" height="16" rx="8" fill="var(--bg-3)"/><rect x="580" y="320" width="76" height="16" rx="8" fill="var(--bg-3)"/>` + this.T(266, 332, "🎯 Один · ⚡ Все · 🔄 · 🧩 · 🤝", "t-xs")) +
      R(252, 346, 502, 30, 8, `<rect x="262" y="353" width="90" height="16" rx="8" fill="var(--bg-3)"/>` + this.T(360, 365, "☐ без ролей  ☐ не читать чат  ☐ Агент ПК  ☐ GUI  🎛", "t-xs")) +
      R(252, 380, 502, 54, 9, `<rect x="262" y="388" width="380" height="38" rx="9" fill="var(--bg-input)" stroke="var(--line-2)"/>` + this.T(272, 411, "Опишите задачу…   (Ctrl+Enter — отправить)", "t-xs") + `<rect x="652" y="388" width="92" height="38" rx="9" fill="var(--accent)"/>` + this.T(698, 411, "🚀 Запустить", "t-c t-s") ) +
      M(30, 30, 1) + M(138, 26, 2) + M(740, 12, 3) + M(738, 64, 4) + M(540, 102, 5) + M(742, 150, 6) + M(740, 318, 7) + M(740, 358, 8) + M(250, 410, 9);
    return this.fig("Экран «Чат»: нажмите на цифру или на строку пояснения", 760, 440, inner, {
      m: [1, 2, 3, 4, 5, 6, 7, 8, 9],
      label: "Схема экрана чата с номерами областей",
      steps: [
        "<b>Боковое меню.</b> Разделы по группам: Работа, Кластер, Лаборатория, Знания, Система. Сворачивается в иконки.",
        "<b>Ветки.</b> Личные чаты и комнаты, поиск, фильтры «Мои / Комнаты / Все», закрепление.",
        "<b>Верхняя строка.</b> Палитра <span class='kbd'>Ctrl K</span>, kill-switch и «Подтвердить пароль» (супер-админ), число узлов в сети, адрес Tailscale, масштаб, тема.",
        "<b>Полоса узлов.</b> Мини-карта и карточки узлов: пинг, переключатель, модель.",
        "<b>Шапка ветки.</b> Название, метки «Личная / Общая», участники, экспорт, очистка.",
        "<b>Сообщения.</b> Ответы узлов, размышления, источники, карточки действий.",
        "<b>Режим и узел.</b> Как задача расходится по узлам и кто её выполняет.",
        "<b>Skill и галочки.</b> Режим ответа, «без ролей», «не читать чат», «Агент ПК», Sky, GUI, параметры 🎛.",
        "<b>Поле ввода.</b> 📎 файлы, «🚀 Запустить», «✎ Вмешаться», «■ Стоп».",
      ],
      caption: "Это упрощённый макет. Наличие некоторых элементов зависит от вашей роли и от того, что включено в настройках.",
    });
  },

  /* ---------- как читать карту кластера ---------- */
  mapLegend() {
    const n = (x, cls, attrs, t, s) => `<g>${`<circle cx="${x}" cy="46" r="19" ${attrs}/>`}${this.T(x, 94, t, "t-c t-b")}${this.T(x, 109, s, "t-c t-s")}</g>`;
    const inner =
      n(70, "", `fill="color-mix(in srgb, var(--signal) 28%, transparent)" stroke="var(--signal)" stroke-width="2" class="pulse"`, "в сети", "узел отвечает") +
      n(210, "", `fill="color-mix(in srgb, var(--accent) 35%, transparent)" stroke="var(--accent)" stroke-width="3" class="pulse"`, "работает", "быстрый пульс") +
      n(350, "", `fill="none" stroke="var(--text-3)" stroke-width="2" stroke-dasharray="4 4"`, "не в сети", "пунктирный контур") +
      n(490, "", `fill="color-mix(in srgb, var(--signal) 28%, transparent)" stroke="var(--signal)" stroke-width="2" opacity=".35"`, "отключён", "полупрозрачный") +
      n(630, "", `fill="color-mix(in srgb, var(--signal) 28%, transparent)" stroke="var(--signal)" stroke-width="2"`, "цвет узла", "как в ролях");
    return this.fig("Как читать карту кластера", 700, 126, inner, {
      label: "Условные обозначения карты кластера",
      caption: "Пульс означает: узел сейчас генерирует ответ. В режиме «Один узел» это только целевой узел, в остальных режимах — все включённые узлы в сети. Клик по узлу открывает меню (администратор) или вкладку «Узлы».",
    });
  },

  /* ---------- установка агента ---------- */
  install() {
    const B = (...a) => this.box(...a), A = (...a) => this.arrow(...a);
    const inner =
      B(14, 50, 140, 72, { kind: "user", t: "Администратор", s: "карточка узла", step: 1 }) +
      B(210, 50, 140, 72, { kind: "hub", t: "Хаб", s: "ключ на 30 минут", step: 2 }) +
      B(410, 50, 150, 72, { kind: "node", t: "Машина узла", s: "вставляете команду", step: 3 }) +
      B(610, 14, 140, 52, { kind: "node", t: "Агент", s: "автозапуск", step: 4 }) +
      B(610, 100, 140, 52, { kind: "glass", t: "LLM-сервер", s: "LM Studio, Ollama…", step: 5 }) +
      A([[154, 86], [210, 86]], { cls: "acc", step: 1 }) +
      A([[350, 80], [410, 80]], { cls: "warn", step: 2, dash: true }) +
      A([[560, 70], [610, 42]], { cls: "sig", step: 3, flow: true }) +
      A([[680, 66], [680, 100]], { cls: "sig", step: 4 }) +
      A([[680, 14], [680, 6], [280, 6], [280, 50]], { cls: "ok", step: 5, dash: true, flow: true }) +
      this.T(400, 24, "телеметрия и команды", "t-xs t-c");
    return this.fig("Установка агента на новый узел", 770, 170, inner, {
      label: "Схема установки агента",
      steps: [
        "Нажмите <b>«📡 Установить агент»</b> в карточке узла или «📡 Агент» во вкладке «Админ».",
        "Хаб выпустит <b>одноразовый ключ на 30 минут</b> и покажет готовую команду.",
        "Выполните команду <b>на самой машине узла</b>. Из документации её копировать нельзя: секрет кластера внутри.",
        "Установщик скачает агента, включит <b>автозапуск</b> и сразу запустит. Ключ погаснет.",
        "Агент начнёт отдавать хабу <b>телеметрию</b> и примет подписанные команды. LLM-сервер работает отдельно.",
      ],
    });
  },
};
