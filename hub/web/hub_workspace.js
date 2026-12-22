"use strict";

// Shared workspace controls for browser and PWA. All remote content is escaped or textContent.
const HubWorkspace = {
  page: "studio",
  dev: null,
  async attempt(el, fn) {
    try { await fn(); } catch (e) {
      const status = el?.querySelector("[data-status]");
      if (status) { status.textContent = e.message; status.classList.add("error"); }
      else UI.toast(esc(e.message || "Ошибка запроса"), "err");
    }
  },
  button(text, attr = "") { return `<button type="button" class="btn sm" ${attr}>${text}</button>`; },
  mountDev(dev) {
    this.dev = dev;
    const el = dev.el;
    el.classList.add("hub-workspace");
    const cards = el.querySelectorAll(".dev-grid > .dev-card");
    cards[0].dataset.workView = "tree";
    cards[1].dataset.workView = "code";
    el.insertAdjacentHTML("afterbegin", `<header class="work-hero"><div><span class="work-eyebrow">BLACKFOX / DEVELOPMENT</span>
      <h1>Рабочее пространство</h1><p>Задача, команда моделей и код в одном месте.</p></div>
      <div class="work-badges"><span class="badge" id="workRole"></span><button class="work-context-pill" data-work-page="context">Контекст хаба ↗</button></div></header>
      <nav class="work-tabs" aria-label="Разделы разработки">${[["studio","Студия"],["tree","Схема команды"],["code","Код и сессии"],["memory","Память"],["tasks","Задачи и запуски"],["context","Контекст среды"]].map(([k,v]) =>
        `<button type="button" data-work-page="${k}">${v}</button>`).join("")}</nav>`);
    el.insertAdjacentHTML("beforeend", `<section data-work-view="studio" id="workStudio"></section><section class="work-panel" data-work-view="memory" id="workMemory"></section>
      <section class="work-panel" data-work-view="context"><div class="work-heading"><h2>Что модель знает до первого ответа</h2>
        ${this.button("Обновить", 'data-work-context')}</div><p class="muted">Контекст добавляется сервером при каждом вызове. Личная память принадлежит вам и доступна выбранным моделям.</p>
        <pre id="workContext" class="work-context"></pre><div id="workResources"></div><p data-status role="status"></p></section>
      <section class="work-panel" data-work-view="tasks"><button class="btn" onclick="UI.showTab('tasks')">Открыть задачи хаба</button></section>`);
    el.addEventListener("click", e => {
      const tab = e.target.closest("[data-work-page]");
      if (tab) this.show(tab.dataset.workPage);
      if (e.target.closest("[data-work-context]")) this.context();
    });
    this.mountCode(cards[1]);
    if (typeof StudioUI !== "undefined") StudioUI.mount($("workStudio"));
    this.show(this.page);
    Term.on("sub", sub => { if (sub === "dev") this.show(this.page); else { NeuroLab.leave(); this.leaveStudio(); } });
    Term.on("leave", () => { NeuroLab.leave(); this.leaveStudio(); });
    Term.on("data", () => { if ($("workRole")) $("workRole").textContent = State.you?.role === "dev_admin" ? "DevAdmin · без подтверждений" : "Подтверждения по политике хаба"; });
  },
  leaveStudio() { if (typeof StudioUI !== "undefined") StudioUI.leave(); },
  show(page) {
    if (page === "tasks") { UI.showTab("tasks"); return; }
    if (!this.dev || !["studio","tree","code","memory","tasks","context"].includes(page)) return;
    this.page = page;
    if (page !== "studio") this.leaveStudio();
    this.dev.el.querySelectorAll("[data-work-view]").forEach(e => e.hidden = e.dataset.workView !== page);
    this.dev.el.querySelectorAll(".work-tabs [data-work-page]").forEach(e => {
      e.classList.toggle("active", e.dataset.workPage === page);
      e.setAttribute("aria-current", e.dataset.workPage === page ? "page" : "false");
    });
    $("workRole").textContent = State.you?.role === "dev_admin" ? "DevAdmin · без подтверждений" : "Подтверждения по политике хаба";
    this.dev.el.classList.toggle("studio-page", page === "studio");
    if (page === "studio" && typeof StudioUI !== "undefined") StudioUI.show();
    if (page === "memory") this.memory($("workMemory"));
    if (page === "context") this.context();
    if (page === "code") this.codeRefresh();
    if (page === "tree") requestAnimationFrame(() => this.dev.renderGraph());
    NeuroLab.leave();
  },
  async context() {
    return this.attempt(this.dev.el.querySelector('[data-work-view="context"]'), async () => {
      $("workContext").textContent = "Загрузка контекста…";
      const r = await api("/api/hub/context", {});
      $("workContext").textContent = r.context || "Автоматический контекст выключен в настройках.";
      await HubResources.show($("workResources"));
    });
  },
  mountCode(el) {
    el.insertAdjacentHTML("beforeend", `<div class="work-code-extra"><details><summary>Добавить репозиторий</summary><div class="work-inline">
      <input data-repo-path placeholder="Полный путь к git-репозиторию" aria-label="Путь к репозиторию">
      ${this.button("Добавить", 'data-code="workspace_add"')}</div></details>
      <div class="work-code-layout"><aside><div class="work-heading"><b>Файлы</b>${this.button("В корень", 'data-code="tree"')}</div><div data-tree class="work-tree"></div></aside>
      <div><div class="work-heading"><b data-file-title>Выберите файл</b>${this.button("Сохранить файл", 'data-code="save_file"')}</div><textarea data-file class="work-file" spellcheck="false" aria-label="Редактор файла"></textarea></div></div>
      <div class="work-inline"><input data-code-search placeholder="Поиск по исходникам" aria-label="Поиск по исходникам">${this.button("Найти", 'data-code="search"')}${this.button("Изменения Git", 'data-code="diff"')}</div><div data-code-search-results></div>
      <details><summary>Проверка и выпуск</summary><p class="muted">Проверка выполняет команду в рабочей копии. Пакет можно подготовить после успешного завершения, пока исходники не изменились.</p>
      <div class="work-inline"><input data-verify-command value="python -m pytest -q" aria-label="Команда проверки">${this.button("Проверить", 'data-code="verify"')}${this.button("Подготовить пакет", 'data-code="release"')}${this.button("Скачать пакет", 'data-code="release_download" hidden')}</div><p data-release-info class="work-hash"></p></details>
      <div class="work-heading"><h3>Агент в рабочей сессии</h3><select data-code-node aria-label="Модель для разработки"></select></div>
      <textarea data-code-prompt rows="3" placeholder="Опишите изменение и способ проверки" aria-label="Задача агента"></textarea>
      <div class="work-inline">${this.button("Запустить агента", 'data-code="agent"')}${this.button("Остановить", 'data-code="stop"')}
      <input data-commit-message placeholder="Сообщение коммита" aria-label="Сообщение коммита">${this.button("Коммит", 'data-code="commit"')}${this.button("Влить сессию", 'data-code="merge"')}</div>
      <p data-status role="status"></p><div data-code-events class="work-events"></div></div>`);
    el.addEventListener("click", e => {
      const b = e.target.closest("[data-code]");
      if (b) this.codeAction(b.dataset.code, b.dataset.path || "");
    });
    $("devSession").addEventListener("change", e => {
      if(this.editor && el.querySelector('[data-file]').value!==this.editor.baseText && !confirm('В файле есть несохранённые изменения. Перейти к другой сессии?')) {
        $('devSession').value=this.editor.id;e.stopImmediatePropagation();return;
      }
      this.editor=null;el.querySelector('[data-file]').value='';el.querySelector('[data-code="release_download"]').hidden=true;this.codeAction("tree");
    },true);
  },
  async codeRefresh() {
    const el = this.dev.el.querySelector('[data-work-view="code"]');
    return this.attempt(el, async () => {
      const r = await api("/api/code", {action:"state"});
      el.querySelector("[data-code-node]").innerHTML = (r.nodes || []).map(n => `<option value="${esc(n.key)}">${esc(n.name)}</option>`).join("");
      el.querySelectorAll('[data-code="workspace_add"], [data-code="agent"], [data-code="commit"], [data-code="merge"], [data-code="save_file"], [data-code="verify"], [data-code="release"], [data-code="release_download"]').forEach(b => b.disabled = !State.isSuperAdmin);
      if ($("devSession").value) await this.codeAction("tree");
      clearInterval(this.codeTimer);
      this.codeTimer=setInterval(()=>{if(this.page==='code'&&UI.tab==='terminal'&&Term.sub==='dev'&&$("devSession").value)this.codeEvents();},2000);
    });
  },
  async codeAction(action, path = "") {
    const el = this.dev.el.querySelector('[data-work-view="code"]');
    return this.attempt(el, async () => {
      const id = $("devSession").value;
      if(action==='read'&&this.editor&&el.querySelector('[data-file]').value!==this.editor.baseText&&!confirm('В файле есть несохранённые изменения. Открыть другой файл?'))return;
      if (action !== "workspace_add" && !id) throw new Error("Создайте или выберите рабочую сессию.");
      if (action === "merge" && State.you?.role !== "dev_admin" && !confirm("Влить изменения сессии в репозиторий?")) return;
      const body = {action:action==='read'?'open':action, id, path};
      if(action==='save_file') {
        if(!this.editor || this.editor.id!==id) throw new Error('Откройте файл перед сохранением.');
        Object.assign(body,{path:this.editor.path,sha256:this.editor.sha256,content:el.querySelector('[data-file]').value});
        if(body.content===this.editor.baseText)body.content=this.editor.originalText;
        else if(this.editor.mixedNewlines&&!confirm('В файле смешанные окончания строк. Сохранить изменения с окончаниями LF?'))return;
        else if(this.editor.crlf)body.content=body.content.replace(/\r?\n/g,'\r\n');
      }
      if(action==='search')body.pattern=el.querySelector('[data-code-search]').value;
      if(action==='verify') {
        body.command=el.querySelector('[data-verify-command]').value;
        if(State.you?.role!=='dev_admin'&&!confirm('Выполнить команду проверки с правами пользователя узла?\n'+body.command))return;
        body.confirmed=true;
      }
      if(action==='release_download')body.release_id=el.dataset.releaseId;
      if (action === "workspace_add") body.path = el.querySelector("[data-repo-path]").value;
      if (action === "agent") Object.assign(body, {node_key:el.querySelector("[data-code-node]").value, prompt:el.querySelector("[data-code-prompt]").value});
      if (action === "commit" || action === "merge") body.message = el.querySelector("[data-commit-message]").value;
      const r = await api("/api/code", body);
      el.querySelector("[data-status]").textContent = action === "agent" ? "Агент запущен. Ход работы — в Логах терминала." : "";
      if (action === "tree") {
        el.querySelector("[data-tree]").innerHTML = (path ? `<button type="button" data-code="tree" data-path="${esc(path.split('/').slice(0,-1).join('/'))}">↰ ..</button>` : "") +
          (r.entries || []).map(f => `<button type="button" data-code="${f.type === 'dir' ? 'tree' : 'read'}" data-path="${esc([path,f.name].filter(Boolean).join('/'))}">${f.type === 'dir' ? '▸' : '·'} ${esc(f.name)}</button>`).join("");
      } else if (action === "read") {
        el.querySelector("[data-file-title]").textContent = r.path + (r.truncated ? " · показан фрагмент" : "");
        el.querySelector("[data-file]").value = r.text;
        this.editor={id,path:r.path,sha256:r.sha256,crlf:r.crlf,mixedNewlines:r.mixed_newlines,originalText:r.text,baseText:el.querySelector('[data-file]').value};
      } else if(action==='save_file') {
        if(body.content!==this.editor.originalText)this.editor.mixedNewlines=false;
        this.editor.sha256=r.sha256;this.editor.originalText=body.content;this.editor.baseText=el.querySelector('[data-file]').value;el.querySelector('[data-status]').textContent='Файл сохранён. Перед выпуском выполните проверку.';
      } else if(action==='search') {
        el.querySelector('[data-code-search-results]').innerHTML=(r.hits||[]).map(x=>`<button class="btn sm" data-code="read" data-path="${esc(x.path)}">${esc(x.path)}:${x.line} — ${esc(x.text)}</button>`).join('')||'<p>Совпадений нет.</p>';
      } else if(action==='diff') {
        this.codeEventSignature=null;
        el.querySelector('[data-code-events]').innerHTML=`<pre class="work-context">${esc(r.diff||'Изменений нет.')}</pre>`;
      } else if(action==='release') {
        el.dataset.releaseId=r.release.id;el.querySelector('[data-code="release_download"]').hidden=false;
        el.querySelector('[data-release-info]').textContent=`Пакет готов: ${r.release.file_count} файлов · Команда проверки: ${r.release.verification.command} · SHA-256 ${r.release.sha256}`;
      } else if(action==='release_download') {
        const bytes=Uint8Array.from(atob(r.base64),c=>c.charCodeAt(0));const url=URL.createObjectURL(new Blob([bytes],{type:'application/zip'}));
        const a=document.createElement('a');a.href=url;a.download=r.filename;a.click();setTimeout(()=>URL.revokeObjectURL(url),10000);
      } else {
        el.querySelector("[data-status]").textContent ||= "Готово";
        if (action === "workspace_add") await this.dev.codeAction("refresh");
      }
    });
  },
  async codeEvents() {
    const el=this.dev.el.querySelector('[data-work-view="code"]'), id=$("devSession").value;
    try {
      const r=await api('/api/code',{action:'events',id});
      if($("devSession").value!==id)return;
      el.querySelector('[data-status]').textContent=r.manual_running?'Выполняется проверка…':r.verification?(r.verification.passed?'Проверка пройдена. Можно подготовить пакет.':'Проверка не пройдена; результаты ниже.'):el.querySelector('[data-status]').textContent;
      const ev=r.events.filter(x=>x.tool==='verification').slice(-3);
      const signature=id+JSON.stringify(ev);
      if(this.codeEventSignature===null)this.codeEventSignature=signature;
      else if(ev.length&&this.codeEventSignature!==signature){el.querySelector('[data-code-events]').innerHTML=ev.map(x=>`<pre class="work-context">${esc(x.status)}\n${esc(x.text||'')}</pre>`).join('');this.codeEventSignature=signature;}
    } catch(e) { el.querySelector('[data-status]').textContent=e.message; }
  },
  async memory(el) {
    if (!el) return;
    let editing = null, protocol = false;
    el.innerHTML = `<div class="work-heading"><div><h2>Память моделей</h2><p class="muted" data-memory-intro>Исходники сохраняются. Сжатие объединяет точные повторы, сохраняя условия, порядок и число повторений.</p></div></div>
      <div class="work-inline"><input data-query placeholder="Поиск в памяти" aria-label="Поиск в памяти"><input data-project-filter placeholder="Проект: все" aria-label="Фильтр проекта"><select data-tier-filter aria-label="Тип памяти"><option value="">Вся память</option><option value="short">Кратковременная</option><option value="long">Долговременная</option></select>${this.button("Найти", 'data-memory="list"')}${this.button("Что увидит модель", 'data-memory="preview"')}${this.button("Обновить сжатие", 'data-memory="compact"')}</div>
      <div class="work-memory-editor"><textarea data-memory-text rows="4" maxlength="12000" placeholder="Что модели должны помнить?" aria-label="Запись памяти"></textarea>
      <div class="work-inline"><input data-project maxlength="120" placeholder="Проект (необязательно)" aria-label="Проект записи"><select data-kind aria-label="Вид записи"><option value="note">Заметка</option><option value="decision">Решение</option><option value="constraint">Условие</option><option value="hypothesis">Гипотеза</option><option value="question">Открытый вопрос</option></select><select data-tier aria-label="Срок хранения"><option value="long">Долговременная</option><option value="short">Кратковременная</option></select>
      <label><input type="checkbox" data-pinned> Важная, включать целиком</label><label><input type="checkbox" data-shared ${State.isSuperAdmin ? "" : "disabled"}> Опубликовать для всего хаба</label>${this.button("Сохранить запись", 'data-memory="save"')}${this.button("Отменить исправление", 'data-memory="cancel" hidden style="display:none"')}</div></div>
      <p data-status role="status"></p><pre data-memory-details class="work-context" hidden></pre><div data-memory-list class="work-memory-list"></div>
      <section class="mc-section" data-memory-control hidden></section>`;
    const reset = () => {
      editing = null;
      el.querySelector('[data-memory-text]').value = '';
      el.querySelector('[data-memory="save"]').textContent = 'Сохранить запись';
      el.querySelector('[data-memory="cancel"]').hidden = true;
      el.querySelector('[data-memory="cancel"]').style.display = 'none';
      el.querySelectorAll('[data-project], [data-kind], [data-tier]').forEach(x => x.disabled = false);
      el.querySelector('[data-shared]').disabled = !State.isSuperAdmin;
    };
    const filter = () => ({query:el.querySelector('[data-query]').value, tier:el.querySelector('[data-tier-filter]').value,
      project:el.querySelector('[data-project-filter]').value.trim() || null});
    const detail = text => {const p=el.querySelector('[data-memory-details]');p.hidden=false;p.textContent=text;};
    const refresh = async () => {
      const r = await api('/api/memory', {action:'list', ...filter()});
      protocol = !!r.compaction?.version;
      el.querySelectorAll('[data-project-filter], [data-project], [data-kind], [data-memory="preview"], [data-memory="compact"]').forEach(x => {x.style.display=protocol?'':'none';});
      el.querySelector('[data-pinned]').parentElement.style.display=protocol?'':'none';
      el.querySelector('[data-memory-intro]').textContent=protocol?'Исходники сохраняются. Сжатие объединяет точные повторы, сохраняя условия, порядок и число повторений.':'Кратковременная память хранит рабочий контекст. Долговременная — выбранные вами факты и решения. Новое сжатие станет доступно после обновления сервера.';
      el.querySelector('[data-status]').textContent = !protocol ? `${r.items.length} записей · сервер использует прежнюю версию памяти` : `${r.items.length} записей · сжатие ${r.settings.auto_compact ? 'автоматическое' : 'по запросу'} · готово ${r.compaction?.jobs?.done || 0}, ожидают ${r.compaction?.jobs?.pending || 0}, ошибки ${r.compaction?.jobs?.failed || 0} · облако ${r.settings.share_with_cloud ? 'разрешено политикой' : 'выключено по умолчанию'}`;
      el.querySelector('[data-memory-list]').innerHTML = r.items.length ? r.items.map(m => `<article class="work-memory-item"><div class="work-heading"><span class="badge">${m.tier === 'long' ? 'Долговременная' : 'Кратковременная'} · ${m.shared ? 'Хаб' : 'Личная'}${m.archived ? ' · архив' : ''}${m.pinned ? ' · важная' : ''}${m.status === 'disputed' ? ' · противоречие' : ''}</span><span class="muted small">${esc(new Date(m.updated*1000).toLocaleString())}${protocol ? ' · версия '+Number(m.rev) : ''}</span></div><p>${esc(m.text)}</p><div class="work-inline"><span class="muted small">${protocol ? esc(m.project)+' · ' : ''}${esc(m.source)} · ${m.evidence === 'assistant_claim' ? 'содержит ответ модели, не проверено' : 'сохранено пользователем'}</span>${protocol ? this.button('Источник', `data-memory="expand" data-id="${esc(m.id)}" data-rev="${Number(m.rev)}"`) : ''}${protocol && (!m.shared || State.isSuperAdmin) ? this.button('Исправить', `data-memory="edit" data-id="${esc(m.id)}"`) : ''}${m.tier === 'short' && (!m.shared || State.isSuperAdmin) ? this.button('Сохранить надолго', `data-memory="promote" data-id="${esc(m.id)}"`) : ''}${!m.shared || State.isSuperAdmin ? this.button('Удалить', `data-memory="delete" data-id="${esc(m.id)}" data-rev="${Number(m.rev)}"`) : ''}</div></article>`).join('') : '<div class="work-empty">Подходящих записей нет.</div>';
    };
    el.onclick = e => {
      const b=e.target.closest('[data-memory]');if(!b)return;
      this.attempt(el, async () => {
        const action=b.dataset.memory;
        if(action==='cancel'){reset();return;}
        if(action==='preview'){
          const r=await api('/api/memory',{action,...filter()});
          detail(`${r.blocked ? 'Важная запись не помещается: запрос модели будет остановлен.' : r.complete ? 'Все выбранные записи помещаются.' : 'Часть записей пропущена: '+r.reason}\nВ запросе: ${r.tokens.value} токенов (${r.tokens.quality==='measured'?'измерено':'оценка'}); до сжатия выбранных записей: ${r.before_tokens?.value ?? '—'}.\nПропущено: ${r.omitted.length}\n\n${r.text}`);return;
        }
        if(action==='expand' || action==='edit'){
          const r=await api('/api/memory',{action:'expand',id:b.dataset.id,...(action==='expand'?{rev:Number(b.dataset.rev)}:{})});
          if(action==='expand'){detail(`Источник ${r.id}@${r.rev} · ${r.status}\n${r.source}\n\n${r.text}`);return;}
          editing={id:r.id,rev:r.rev};el.querySelector('[data-memory-text]').value=r.text;
          el.querySelector('[data-pinned]').checked=!!r.metadata.pinned;
          el.querySelector('[data-memory="save"]').textContent='Сохранить исправление';el.querySelector('[data-memory="cancel"]').hidden=false;el.querySelector('[data-memory="cancel"]').style.display='';
          el.querySelectorAll('[data-project], [data-kind], [data-tier], [data-shared]').forEach(x=>x.disabled=true);return;
        }
        if(action==='save'){
          const body={text:el.querySelector('[data-memory-text]').value,pinned:el.querySelector('[data-pinned]').checked};
          Object.assign(body,editing?{action:'correction',id:editing.id,expected_rev:editing.rev}:{action:'save',project:el.querySelector('[data-project]').value.trim()||'legacy',kind:el.querySelector('[data-kind]').value,tier:el.querySelector('[data-tier]').value,shared:el.querySelector('[data-shared]').checked});
          await api('/api/memory',body);reset();
        }else if(action!=='list'){
          await api('/api/memory',{action,id:b.dataset.id,...(b.dataset.rev?{expected_rev:Number(b.dataset.rev)}:{})});
        }
        await refresh();
      });
    };
    // BFCTL/1: профили памяти, умолчание узла, отчёты сжатия и сверка (web/memory_control.js); без /api/control раздел скрыт
    if (typeof MemoryControl !== "undefined") MemoryControl.workspace(el.querySelector('[data-memory-control]')).catch(() => {});
    return this.attempt(el,refresh);
  },
  settings() {
    this.memory($("hubMemorySettings"));
    const el = $("hubEnvironmentSettings");
    if (!el || !State.isSuperAdmin) { if (el) el.textContent = "Настройки среды меняет владелец или DevAdmin."; return; }
    const c = State.settings.hub_context || {}, m = State.settings.memory || {}, t = State.settings.tools || {};
    const number = (key,label,v,min,max) => `<label>${label}<input type="number" data-setting="${key}" value="${Number(v)}" min="${min}" max="${max}"></label>`;
    el.innerHTML = `<h2>Контекст, память и выполнение</h2><p class="muted">Эти настройки действуют для всех моделей. Права определяются ролью вошедшего пользователя.</p>
      <div class="work-settings-grid"><label><input type="checkbox" data-setting="context.enabled" ${c.enabled !== false ? 'checked' : ''}> Контекст хаба при каждом вызове</label>
      <label>Название среды<input data-setting="context.name" maxlength="120" value="${esc(c.name || 'BlackFox AI Workstation')}"></label>
      <label class="wide">Описание<textarea data-setting="context.description" maxlength="4000">${esc(c.description || '')}</textarea></label>
      <label class="wide">Общие инструкции моделей<textarea data-setting="context.instructions" maxlength="4000">${esc(c.instructions || '')}</textarea></label>
      <label><input type="checkbox" data-setting="memory.enabled" ${m.enabled !== false ? 'checked' : ''}> Память включена</label>
      <label><input type="checkbox" data-setting="memory.capture_short" ${m.capture_short !== false ? 'checked' : ''}> Запоминать завершённые ответы</label>
      <label class="wide"><input type="checkbox" data-setting="memory.share_with_cloud" ${m.share_with_cloud ? 'checked' : ''}> Передавать выбранные записи памяти облачным агентам</label>
      ${number('memory.short_hours','Кратковременная память, часов',m.short_hours ?? 24,1,720)}${number('memory.context_chars','Память в запросе, символов',m.context_chars ?? 4000,0,16000)}
      ${number('memory.short_limit','Кратковременных записей на пользователя',m.short_limit ?? 100,1,1000)}${number('memory.long_limit','Долгих записей в горячем наборе; остальные в архиве',m.long_limit ?? 500,1,5000)}
      <label><input type="checkbox" data-setting="memory.auto_compact" ${m.auto_compact !== false ? 'checked' : ''}> Автоматически сжимать точные повторы</label>
      <label>Режим сжатия<select data-setting="memory.compression_mode">${[['read','Использовать сжатую память'],['shadow','Проверять сжатие, читать исходники'],['off','Выключено']].map(([k,v])=>`<option value="${k}" ${(m.compression_mode||'read')===k?'selected':''}>${v}</option>`).join('')}</select></label>
      ${number('memory.memory_tokens','Бюджет памяти, токенов',m.memory_tokens ?? 768,0,8192)}${number('memory.long_quota','Квота долгих записей, включая архив',m.long_quota ?? 10000,1,50000)}
      <label><input type="checkbox" data-setting="memory.strict_tokens" ${m.strict_tokens ? 'checked' : ''}> Передавать память только при точном подсчёте токенов</label>
      <label>Команды обычных ролей<select data-setting="tools.approve"><option value="confirm" ${t.approve !== 'auto'?'selected':''}>Подтверждать</option><option value="auto" ${t.approve === 'auto'?'selected':''}>Автоматически</option></select></label>
      <label>GUI обычных ролей<select data-setting="tools.gui_approve"><option value="confirm" ${t.gui_approve === 'confirm'?'selected':''}>Подтверждать</option><option value="auto" ${t.gui_approve !== 'confirm'?'selected':''}>Автоматически</option></select></label>
      ${number('tools.max_steps','Шагов агента',t.max_steps ?? 8,1,100)}${number('tools.timeout_s','Таймаут команды, с',t.timeout_s ?? 120,1,600)}</div>
      <p class="muted">DevAdmin выполняет разрешённые действия без диалогов подтверждения. Аварийная остановка и журнал действуют для всех ролей. Пароль DevAdmin задаётся в «Безопасности».</p>
      ${this.button("Сохранить настройки", 'data-save-environment')}<p data-status role="status"></p>`;
    // Static assets can update before the running Python process. Keep the
    // same screen usable with the previous API until the controlled restart.
    if (m.auto_compact === undefined) {
      ['auto_compact','compression_mode','memory_tokens','strict_tokens','long_quota'].forEach(key => {
        el.querySelector(`[data-setting="memory.${key}"]`)?.closest('label')?.remove();
      });
    }
    el.querySelector("[data-save-environment]").onclick = () => this.attempt(el, async () => {
      const body = {hub_context:{}, memory:{}, tools:{}};
      el.querySelectorAll("[data-setting]").forEach(i => {
        let [section,key] = i.dataset.setting.split('.'); if (section === 'context') section = 'hub_context';
        body[section][key] = i.type === 'checkbox' ? i.checked : i.type === 'number' ? Number(i.value) : i.value;
      });
      const r = await api("/api/settings", body); State.settings = r.settings;
      el.querySelector("[data-status]").textContent = "Настройки сохранены";
    });
  },
  runtime(el, nodeKey) {
    if (!el || !State.isAdmin) return;
    const n = nodeKey || State.nodeList()[0]?.key;
    if (!n) { el.textContent = "Добавьте вычислительный узел."; return; }
    el.innerHTML = `<div class="work-heading"><div><span class="work-eyebrow">BLACKFOX MODEL LOADER</span><h2>GPU + ОЗУ + диск</h2></div><span class="badge">GGUF / llama.cpp</span></div>
      <p class="muted">Загрузчик хаба размещает слои на GPU и CPU, читает веса с диска через mmap и управляет жизненным циклом модели.</p>
      <div class="work-inline"><select data-runtime-node aria-label="Узел">${State.nodeList().map(x=>`<option value="${esc(x.key)}" ${n === x.key?'selected':''}>${esc(x.name)}</option>`).join('')}</select>
        <select data-profile aria-label="Профиль"><option value="">Новый профиль</option></select>${this.button("Обновить состояние", 'data-runtime="status"')}</div>
      <div class="work-settings-grid"><label class="wide">Файл GGUF на узле<input data-r="model_path" placeholder="Путь к GGUF или первому шарду"></label>
      <label class="wide">llama-server<input data-r="exe" placeholder="Автоопределение или полный путь к llama-server"></label>
      ${[['gpu_gib','Бюджет GPU, GiB',8,0,4096],['ram_gib','Целевой бюджет ОЗУ, GiB',16,0,4096],['context','Контекст, токенов',4096,512,262144],['gpu_layers','Слоёв GPU (-1 = расчёт)',-1,-1,1024],['moe_cache_mib','Кеш экспертов GPU, MiB',0,0,1048576],['threads','Потоков CPU',4,1,256],['port','Порт модели',1237,1024,65535]].map(([key,label,value,min,max])=>`<label>${label}<input type="number" data-r="${key}" value="${value}" min="${min}" max="${max}" step="${key.endsWith('gib')?'.5':'1'}"></label>`).join('')}
      <label><input type="checkbox" data-r="disk_offload" checked> Дисковый режим (mmap)</label><label><input type="checkbox" data-r="cpu_experts"> Эксперты MoE на CPU</label>
      <label>Имя модели в API<input data-r="alias" value="blackfox-local" maxlength="80"></label><label>Имя профиля<input data-profile-name value="Основной" maxlength="60"></label></div>
      <div class="work-inline">${this.button('Рассчитать размещение','data-runtime="plan"')}${this.button('Сохранить профиль','data-runtime="save"')}${this.button('Загрузить модель','data-runtime="start"')}</div>
      <p data-status role="status"></p><div data-placement></div><div data-runs></div>`;
    let profiles = {};
    const profile = () => Object.fromEntries([...el.querySelectorAll('[data-r]')].map(i => [i.dataset.r, i.type === 'checkbox' ? i.checked : i.type === 'number' ? Number(i.value) : i.value]));
    const loadProfiles = async () => {
      const r = await api('/api/models/runtime',{action:'profiles',node_key:n}); profiles = r.profiles;
      el.querySelector('[data-profile]').innerHTML = '<option value="">Новый профиль</option>' + Object.keys(profiles).map(k=>`<option>${esc(k)}</option>`).join('');
    };
    const refresh = async () => {
      const r = await api('/api/models/runtime',{action:'status',node_key:n});
      el.querySelector('[data-runs]').innerHTML = (r.runs || []).map(run=>`<article class="work-runtime-run"><div><b>${esc(run.model)}</b><span class="badge ${run.state === 'ready'?'ok':''}">${esc({loading:'Загрузка',ready:'Готова',stopped:'Выгружена',error:'Ошибка'}[run.state] || run.state)}</span><span class="muted">порт ${Number(run.port)}</span></div><p>${esc(run.error || '')}</p><div class="work-inline">${run.state==='ready'?this.button('Использовать на узле',`data-runtime="activate" data-port="${Number(run.port)}"`):''}${['ready','loading'].includes(run.state)?this.button('Выгрузить',`data-runtime="stop" data-port="${Number(run.port)}"`):''}</div></article>`).join('') || '<p class="muted">Через хаб пока не запущено моделей.</p>';
      if (!r.engine_found) el.querySelector('[data-status]').textContent = 'llama-server не найден автоматически. Укажите путь к своей сборке.';
      clearTimeout(el.runtimeTimer);
      if ((r.runs || []).some(x=>x.state==='loading') && el.isConnected) el.runtimeTimer = setTimeout(()=>this.attempt(el,refresh),2500);
    };
    el.querySelector('[data-runtime-node]').onchange = e => { clearTimeout(el.runtimeTimer); this.runtime(el,e.target.value); };
    el.querySelector('[data-profile]').onchange = e => {
      const p=profiles[e.target.value]; if (!p) return;
      el.querySelector('[data-profile-name]').value=e.target.value;
      el.querySelectorAll('[data-r]').forEach(i=>{ if(p[i.dataset.r]!==undefined) { if(i.type==='checkbox') i.checked=p[i.dataset.r]; else i.value=p[i.dataset.r]; } });
    };
    el.onclick = e => {
      const b=e.target.closest('[data-runtime]'); if(!b) return;
      this.attempt(el,async()=>{
        b.disabled=true;
        try {
          const action=b.dataset.runtime;
          el.querySelector('[data-status]').textContent='Выполняется…';
          if(action==='status') {await refresh();el.querySelector('[data-status]').textContent='Состояние обновлено';return;}
          const r=await api('/api/models/runtime',{action,node_key:n,profile:profile(),name:el.querySelector('[data-profile-name]').value,port:Number(b.dataset.port)||profile().port});
          if(action==='plan') {
            const parts=Object.entries(r.placement),total=parts.reduce((v,[,n])=>v+n,0)||1;
            el.querySelector('[data-placement]').innerHTML=`<div class="work-placement">${parts.map(([k,v])=>`<span class="${k}" style="flex:${Math.max(v,.2)}">${{gpu_gib:'GPU',ram_gib:'ОЗУ',disk_gib:'Диск'}[k]} · ${v} GiB</span>`).join('')}</div><p class="small">${esc(r.architecture)} · слоёв GPU ${r.gpu_layers}/${r.layers} · оценка KV ${r.kv_estimate?.value == null ? "нет данных" : (r.kv_estimate.value/1073741824).toFixed(3)+" GiB (F16)"}</p>${r.warnings.map(x=>`<p class="muted small">${esc(x)}</p>`).join('')}`;
          }
          if(action==='save') await loadProfiles();
          el.querySelector('[data-status]').textContent=action==='start'?'Загрузка началась. Готовность проверяется по ответу движка.':action==='activate'?'Модель выбрана для узла.':'Готово';
          await refresh();
        } finally {b.disabled=false;}
      });
    };
    if(!State.isSuperAdmin) el.querySelectorAll('[data-runtime="plan"],[data-runtime="save"],[data-runtime="start"]').forEach(b=>b.disabled=true);
    this.attempt(el,async()=>{await loadProfiles();await refresh();});
  },
};
