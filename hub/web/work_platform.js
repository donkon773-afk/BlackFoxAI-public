"use strict";

const WorkTasks = {
  el: null, timer: null, rows: [], selected: null, branch: "", offset: 0, runId: null, pending: new Map(),
  labels: {backlog:"Запланировано",in_progress:"В работе",testing:"Проверка",review:"Ревью",done:"Готово",closed:"Закрыто",queued:"В очереди",running:"Выполняется",cancelling:"Останавливается",cancelled:"Остановлено",interrupted:"Прервано",completed:"Завершено",failed:"Ошибка"},
  key(name) { if (!this.pending.has(name)) this.pending.set(name, crypto.randomUUID()); return this.pending.get(name); },
  reset() {
    clearInterval(this.timer);this.rows=[];this.runs=[];this.selected=null;this.branch='';this.offset=0;this.runId=null;this.pending.clear();this.importPayload=null;
    if(this.el){this.el.innerHTML='';delete this.el.dataset.ready;}
    document.getElementById('hubRegistry')?.remove();
    const metrics=document.getElementById('workResources');if(metrics)metrics.innerHTML='';
    const chatMetrics=document.getElementById('chatResources');if(chatMetrics)chatMetrics.innerHTML='';
  },
  async call(body, keyName) {
    const session = Auth.token;
    if (keyName) body.request_key = this.key(keyName);
    const r = await api('/api/work', body);
    if (Auth.token !== session) throw new Error('Сессия входа изменилась; обновите задачи.');
    if (keyName) this.pending.delete(keyName);
    return r;
  },
  open(el) {
    this.el = el;
    if (!el.dataset.ready) {
      el.dataset.ready = "1";
      el.innerHTML = `<div class="work-heading"><div><h2>Задачи хаба</h2><p class="muted">Очередь, история и результаты сохраняются в BlackFox.</p></div><button class="btn sm" data-work-refresh>Обновить</button></div>
        <div class="work-inline"><label>Проект <select data-work-branch aria-label="Проект задач"><option value="">Все проекты</option></select></label><span data-work-count class="muted"></span></div>
        <details data-work-create><summary>Создать задачу</summary><form data-work-form class="work-task-form">
          <label>Название<input name="title" maxlength="200" required></label><label>Модель<select name="node" required></select></label>
          <label class="wide">Задание<textarea name="prompt" rows="4" maxlength="20000" required></textarea></label>
          <button type="submit" class="btn primary">Сохранить задачу</button></form></details>
        <p data-work-status role="status" aria-live="polite"></p>
        <div class="work-inline"><button class="btn sm" data-work-prev>Предыдущие задачи</button><button class="btn sm" data-work-next>Следующие задачи</button></div>
        <div class="work-task-layout"><div data-work-list class="work-task-list"></div><section data-work-detail aria-label="Задача и история"><p class="muted">Выберите задачу.</p></section></div>
        <details class="work-import"><summary>Перенос проектов NeuroLaB</summary><p>Загрузите экспорт всех веток. Сначала будет показан состав переноса. Исходная площадка сохраняется.</p>
          <input type="file" accept=".json,application/json" data-work-import aria-label="Экспорт NeuroLaB"><pre data-work-import-report class="work-context"></pre><button class="btn sm" data-work-import-apply hidden>Перенести указанные записи</button></details>`;
      el.querySelector('[data-work-form]').onsubmit = e => {
        e.preventDefault();
        this.attempt(async () => {
          const form = e.target, b = form.querySelector('button'); b.disabled = true;
          try {
            const values = Object.fromEntries(new FormData(form));
            if (this.branch) values.branch_id = this.branch;
            const r = await this.call({action:'create', ...values}, 'create:' + JSON.stringify(values));
            form.reset(); this.selected = r.task.id; await this.refresh(); await this.detail(r.task.id);
          } finally { b.disabled = false; }
        });
      };
      el.querySelector('[data-work-branch]').onchange = e => { this.branch = e.target.value; this.offset=0; this.attempt(() => this.refresh()); };
      el.querySelector('[data-work-prev]').onclick=()=>{this.offset=Math.max(0,this.offset-200);this.attempt(()=>this.refresh());};
      el.querySelector('[data-work-next]').onclick=()=>{this.offset+=200;this.attempt(()=>this.refresh());};
      el.querySelector('[data-work-refresh]').onclick = () => this.attempt(() => this.refresh());
      el.querySelector('[data-work-list]').onclick = e => { const b=e.target.closest('[data-task]'); if(b) this.attempt(() => this.detail(b.dataset.task)); };
      el.querySelector('[data-work-import]').onchange = e => this.attempt(async () => {
        const f = e.target.files[0]; if (!f) return;
        if (f.size > 8*1024*1024) throw new Error('Файл больше 8 MiB. Используйте локальный инструмент переноса.');
        this.importPayload = JSON.parse(await f.text());
        const r = await this.call({action:'import_preview',payload:this.importPayload});
        el.querySelector('[data-work-import-report]').textContent=`Проектов: ${r.branches}\nЗадач: ${r.tasks}\nЗапусков: ${r.runs}\nНовых записей: ${r.new_records??0}\nВладелец копии: ваша учётная запись. Исполнители и критики сохраняются в истории.\nПовторный перенос дополняет историю и сохраняет ваши изменения.\nАвтоматических запусков: 0\nКонтрольная сумма: ${r.sha256}`;
        el.querySelector('[data-work-import-apply]').hidden=!!r.already_imported;
      });
      el.querySelector('[data-work-import-apply]').onclick=()=>this.attempt(async()=>{
        await this.call({action:'import_apply',payload:this.importPayload});
        el.querySelector('[data-work-import-apply]').hidden=true;
        this.importPayload=null; await this.refresh();
        this.status('Перенос завершён. Импортированные задачи ожидают выбора модели перед запуском.');
      });
    }
    const options=Object.entries(State.nodes||{}).filter(([,n])=>n.enabled!==false).map(([id,n])=>`<option value="${esc(id)}">${esc(n.name||id)}</option>`).join('');
    el.querySelector('[name=node]').innerHTML=options;
    el.querySelector('.work-import').hidden=!State.isSuperAdmin;
    this.attempt(()=>this.refresh());
    clearInterval(this.timer);
    this.timer=setInterval(()=>{if(this.el?.isConnected && UI.tab==='tasks') this.attempt(()=>this.refresh(false));},3000);
  },
  status(message) { const el=this.el?.querySelector('[data-work-status]');if(el)el.textContent=message; },
  async attempt(fn) { try{ await fn(); }catch(e){this.status(e.message||'Ошибка запроса');} },
  async refresh(full=true) {
    const branch=this.branch,offset=this.offset;
    const r=await this.call({action:'list',branch_id:branch,offset});
    if(branch!==this.branch||offset!==this.offset)return;
    this.rows=r.tasks; this.runs=r.runs;
    const select=this.el.querySelector('[data-work-branch]');
    const signature=JSON.stringify(r.branches.map(b=>[b.id,b.title]));
    if(select.dataset.signature!==signature){
      select.innerHTML='<option value="">Все проекты</option><option value="personal">Личные задачи</option>'+r.branches.map(b=>`<option value="${esc(b.id)}">${esc(b.title||b.id)}</option>`).join('');
      select.value=this.branch;select.dataset.signature=signature;
    }
    this.el.querySelector('[data-work-count]').textContent=`Всего задач: ${r.total} · на странице: ${r.tasks.length}`;
    this.el.querySelector('[data-work-prev]').disabled=!this.offset;
    this.el.querySelector('[data-work-next]').disabled=!r.has_more;
    const list=this.el.querySelector('[data-work-list]');
    const listSignature=JSON.stringify([r.tasks.map(t=>[t.id,t.title,t.source_id,t.status]),r.runs.map(x=>[x.id,x.task_id,x.state]),this.selected]);
    if(list.dataset.signature!==listSignature){list.innerHTML=r.tasks.length?r.tasks.map(t=>{
      const run=r.runs.find(x=>x.task_id===t.id), state=run?.state||t.status;
      return `<button type="button" data-task="${esc(t.id)}" class="work-task-item ${t.id===this.selected?'active':''}"><strong>${esc(t.title)}</strong><span>${esc(t.source_id||'')} · ${esc(this.labels[state]||state)}</span></button>`;
    }).join(''):'<p class="work-empty">Пока нет задач. Создайте первую или перенесите проекты NeuroLaB.</p>';
      list.dataset.signature=listSignature;
    }
    if(this.selected && !full) {
      if(this.runId) await this.runDetail(this.runId);
    }
  },
  async detail(id) {
    this.selected=id;this.runId=null;
    const r=await this.call({action:'task_detail',id}), t=r.task, el=this.el.querySelector('[data-work-detail]');
    if(this.selected!==id)return;
    el.innerHTML=`<h3>${esc(t.title)}</h3><label>Модель<select data-task-node aria-label="Модель задачи">${Object.entries(State.nodes||{}).map(([key,n])=>`<option value="${esc(key)}" ${t.node===key?'selected':''}>${esc(n.name||key)}</option>`).join('')}</select></label>
      <label>Задание<textarea data-task-prompt rows="5" maxlength="20000">${esc(t.prompt||'')}</textarea></label>
      <div class="work-inline"><button class="btn sm" data-task-save>Сохранить</button><button class="btn primary" data-task-run>Запустить сохранённую задачу</button></div>
      <div data-run-list class="work-inline"></div><div data-run-detail></div>${t.legacy?`<details><summary>История исходной задачи ${esc(t.source_id)}</summary><p>Исполнитель: ${esc(t.legacy.assignee||'—')} · Критик: ${esc(t.legacy.critic||'—')}</p><pre class="work-context">${esc(typeof t.legacy.notes==='string'?t.legacy.notes:JSON.stringify(t.legacy.notes||t.legacy.description||'',null,2))}</pre>${r.runs.map(x=>`<details><summary>${esc(x.id)} · ${esc(x.status||'')}</summary><pre class="work-context">${esc(x.summary||x.error||'')}</pre></details>`).join('')}</details>`:''}`;
    el.querySelector('[data-task-save]').onclick=()=>this.attempt(async()=>{
      await this.call({action:'update',id,revision:t.revision,patch:{node:el.querySelector('[data-task-node]').value,prompt:el.querySelector('[data-task-prompt]').value}});
      await this.detail(id);await this.refresh();this.status('Изменения сохранены.');
    });
    el.querySelector('[data-task-run]').onclick=()=>this.attempt(async()=>{
      const b=el.querySelector('[data-task-run]');b.disabled=true;
      try{
        if(el.querySelector('[data-task-prompt]').value!==(t.prompt||'') || el.querySelector('[data-task-node]').value!==t.node) throw new Error('Сохраните выбранную модель и текст перед запуском.');
        const result=await this.call({action:'run',id,revision:t.revision},'run:'+id+':'+t.revision);
        this.runId=result.run.id;await this.history(id);await this.runDetail(result.run.id);await this.refresh();
      }finally{b.disabled=false;}
    });
    if(t.legacy){const note=document.createElement('p');note.className='muted';note.textContent=`Архивный снимок, импортирован ${new Date(t.created*1000).toLocaleString()}. Статусы исходных запусков не обновляются автоматически; актуальное состояние — на исходной площадке NeuroLaB.`;el.prepend(note);}
    if(r.source_versions?.length){const history=document.createElement('details');history.innerHTML='<summary>Версии источника NeuroLaB</summary>'+r.source_versions.map(v=>`<details><summary>${esc(new Date(v.imported_at*1000).toLocaleString())}</summary><pre class="work-context">${esc(JSON.stringify(v.data,null,2))}</pre></details>`).join('');el.append(history);}
    this.renderHistory(r);const run=r.native_runs?.[0];if(run){this.runId=run.id;await this.runDetail(run.id);}
  },
  renderHistory(r,append=false) {
    const el=this.el.querySelector('[data-run-list]');if(!el||r.task.id!==this.selected)return;
    if(!append)el.innerHTML='';else el.querySelector('[data-run-more]')?.remove();
    el.insertAdjacentHTML('beforeend',(r.native_runs||[]).map(x=>`<button class="btn sm" data-run-id="${esc(x.id)}">${esc(new Date(x.created*1000).toLocaleString())} · ${esc(this.labels[x.state]||x.state)}</button>`).join('')+(r.next_run_cursor?`<button class="btn sm" data-run-more="${esc(r.next_run_cursor)}">Ранние запуски</button>`:''));
    el.onclick=e=>{const b=e.target.closest('button');if(!b)return;if(b.dataset.runId){this.runId=b.dataset.runId;this.attempt(()=>this.runDetail(this.runId));}else if(b.dataset.runMore)this.attempt(()=>this.history(this.selected,b.dataset.runMore));};
  },
  async history(id,before) {
    const r=await this.call({action:'task_detail',id,before});this.renderHistory(r,!!before);
  },
  async runDetail(id) {
    const r=await this.call({action:'run_detail',run_id:id}), el=this.el.querySelector('[data-run-detail]');if(!el)return;
    if(r.run.task_id!==this.selected||r.run.id!==this.runId)return;
    const historyButton=this.el.querySelector(`[data-run-id="${r.run.id}"]`);
    if(historyButton)historyButton.textContent=`${new Date(r.run.created*1000).toLocaleString()} · ${this.labels[r.run.state]||r.run.state}`;
    el.innerHTML=`<h4>${esc(this.labels[r.run.state]||r.run.state)}</h4><p class="muted">Попыток: ${r.attempts.length} · ${esc(new Date(r.run.created*1000).toLocaleString())}</p>
      ${['queued','running','cancelling'].includes(r.run.state)?'<button class="btn sm" data-cancel-run>Остановить запуск</button>':''}
      ${r.run.state==='interrupted'?'<p>Хаб перезапустился во время выполнения. Автоматического повтора не было; можно создать новый запуск.</p>':''}
      ${r.run.cancel_requested&&r.run.state==='completed'?'<p>Получен готовый результат. Запрос отмены не подтвердил остановку этого вызова.</p>':''}
      ${r.run.result?.error?`<p role="alert">${esc(r.run.result.error)}</p>`:''}
      ${r.artifacts.map(a=>`<article><b>${esc(a.name)}</b><pre class="work-context">${esc(a.content)}</pre><small class="work-hash">SHA-256 ${esc(a.sha256)}</small></article>`).join('')}
      <details><summary>События запуска</summary><ol>${r.events.map(e=>`<li>${esc(this.labels[e.kind]||e.kind)} · ${esc(new Date(e.at*1000).toLocaleTimeString())}</li>`).join('')}</ol></details>`;
    const cancel=el.querySelector('[data-cancel-run]');if(cancel)cancel.onclick=()=>this.attempt(async()=>{await this.call({action:'cancel',run_id:id});this.status('Остановка запрошена. Ожидаем завершения исполнителя хаба.');await this.runDetail(id);});
  }
};

const HubResources = {
  async show(el) {
    const session=Auth.token;
    const r=await api('/api/hub/context',{action:'resources'});
    if(Auth.token!==session)return;
    const format=m=>m?.value==null?'Нет данных':`${m.unit==='bytes'?(m.value/1073741824).toFixed(3)+' GiB':m.value.toLocaleString()} · ${{measured:'измерено',estimated:'оценка',unavailable:'нет данных'}[m.quality]}`;
    // Скорость и кеш префикса сообщает сам движок (llama.cpp timings, usage): это его числа, а не замер хаба.
    const reported=(m,stale)=>{
      if(stale||m?.value==null)return 'нет данных';
      const label=m.quality==='estimated'?'оценка':m.quality!=='measured'?'нет данных':String(m.source||'').startsWith('runtime.')?'сообщает сервер':'измерено';
      return `${Number(m.value).toLocaleString(undefined,{maximumFractionDigits:1})}${{'tokens/s':' ток/с',ms:' мс',tokens:' ток.'}[m.unit]||''} · ${label}`;
    };
    el.innerHTML=`<h3>Контекст и ресурсы последних запросов</h3><p class="muted">История диалога, переданный модели контекст и кешированный префикс учитываются отдельно.</p>${r.records.length?r.records.map(x=>{const t=x.throughput||{};return `<article class="work-memory-item"><b>${esc(x.node)} · ${esc(x.model)}</b><p class="muted">${esc(new Date(x.observed_at*1000).toLocaleString())}${x.stale?' · данные устарели':''}</p><dl class="work-metrics">${[['Входной контекст',x.context.prompt],['Ответ',x.context.completion],['Резерв ответа',x.context.response_reserve],['Лимит контекста',x.context.limit],['Кешированный префикс',x.context.cached_prefix,reported],['Скорость prefill',t.prefill_tokens_per_s,reported],['Скорость генерации',t.decode_tokens_per_s,reported],['Время prefill',t.prefill_ms,reported],['Пересчитано токенов промпта',t.evaluated_prompt_tokens,reported],['KV занят',x.kv.used],['KV зарезервирован',x.kv.reserved],['KV ёмкость',x.kv.capacity],['KV пик',x.kv.peak]].map(([name,m,show=format])=>`<dt>${name}</dt><dd title="${esc(m?.source||'Runtime не сообщает показатель')}">${esc(show(m,x.stale))}</dd>`).join('')}</dl></article>`;}).join(''):'<p>Показатели появятся после вашего запроса модели. Неподдержанные метрики остаются неизвестными.</p>'}`;
  }
};

const HubRegistry = {
  async mount() {
    let el=document.getElementById('hubRegistry');
    if(!el){el=document.createElement('section');el.id='hubRegistry';el.className='card';document.getElementById('adminWrap').prepend(el);}
    el.innerHTML='<div class="card-b"><h2>Общие настройки хаба</h2><p class="muted">Изменения действуют для всех пользователей. Пароли и специальные политики открываются в своих разделах.</p><button class="btn sm" onclick="Settings.show(\'llm\')">Настройки хаба</button> <button class="btn sm" data-registry-open>Открыть реестр настроек</button><div data-registry-body></div></div>';
    el.querySelector('[data-registry-open]').onclick=async()=>{
      const target=el.querySelector('[data-registry-body]');
      try{await this.render(target);}catch(e){target.textContent=e.message;}
    };
  },
  async render(el) {
    const r=await api('/api/settings/registry',{}), editable=r.fields.filter(x=>x.editable);
    el.innerHTML=`<p>Развитие Bastion приостановлено. Действующая защита сохраняется.</p><form class="work-registry"><div class="work-settings-grid">${editable.map(f=>`<label>${esc(f.path)}${f.type==='boolean'?`<input type="checkbox" data-field="${esc(f.path)}" ${f.value?'checked':''}>`:f.enum?`<select data-field="${esc(f.path)}">${f.enum.map(v=>`<option ${v===f.value?'selected':''}>${esc(v)}</option>`).join('')}</select>`:`<input data-field="${esc(f.path)}" type="${['integer','number'].includes(f.type)?'number':'text'}" ${f.type==='number'?'step="any"':''} ${f.minimum!=null?`min="${f.minimum}" max="${f.maximum}"`:''} value="${esc(f.type==='json'?JSON.stringify(f.value):String(f.value??''))}">`}<small>Область: хаб · ${f.role==='super_admin'?'Владелец / DevAdmin':'Администратор'} · ${{next_request:'следующий запрос',next_poll:'следующий опрос',restart_required:'после перезапуска',dedicated_workflow:'отдельный раздел'}[f.apply]}</small></label>`).join('')}</div><button class="btn primary">Сохранить изменённые поля</button><p data-registry-status role="status"></p></form>`;
    el.querySelector('form').onsubmit=async e=>{
      e.preventDefault();const status=el.querySelector('[data-registry-status]'),patch={};
      try{
        el.querySelectorAll('[data-field]').forEach(i=>{const f=editable.find(x=>x.path===i.dataset.field);if(['integer','number'].includes(f.type)&&!i.value.trim())throw new Error(f.path+': введите число');const value=f.type==='boolean'?i.checked:['integer','number'].includes(f.type)?Number(i.value):f.type==='json'?JSON.parse(i.value):i.value;if(JSON.stringify(value)!==JSON.stringify(f.value))patch[f.path]=value;});
        if(!Object.keys(patch).length){status.textContent='Нет изменений.';return;}
        await api('/api/settings/registry',{action:'patch',revision:r.revision,patch});await this.render(el);el.querySelector('[data-registry-status]').textContent='Настройки сохранены.';
      }catch(err){status.textContent=err.message;}
    };
  }
};

const WorkNavigation = {
  init() {
    const config=$('view-config');
    const navigation=config.querySelector('.settings-nav'), body=config.querySelector('.settings-body');
    document.querySelectorAll('#view-settings .settings-nav button[data-s]').forEach(button=>{
      if(!['ui','memory'].includes(button.dataset.s)) {
        navigation.append(button);
        const section=$('s-'+button.dataset.s);if(section)body.append(section);
      }
    });
    $('workLegacyLab').addEventListener('toggle',()=>{
      if($('workLegacyLab').open&&NeuroLab.available())NeuroLab.open();else NeuroLab.leave();
    });
    const details=document.createElement('details');details.id='chatResourcePanel';details.className='work-chat-resource-panel';
    details.innerHTML='<summary>Контекст и ресурсы моих запросов</summary><div id="chatResources"></div>';
    $('view-chat').append(details);
    details.addEventListener('toggle',()=>{if(details.open)HubResources.show($('chatResources')).catch(e=>{$('chatResources').textContent=e.message;});});
  },
  openTasks() {
    WorkTasks.open($('workNativeTasks'));
    if(typeof LabBridge!=='undefined')LabBridge.mount($('workLabBridge'));   // F4: задачи NeuroLaB → код или Студия
    const on=NeuroLab.available();$('workLegacyLab').hidden=!State.isAdmin;
    $('workLabStatus').textContent=on?'':'Площадка не подключена. Её можно включить в Админ → Настройки хаба → Безопасность → Синапс.';
    $('neurolabFrame').hidden=!on;if(on&&$('workLegacyLab').open)NeuroLab.open();
  },
  openConfig() {
    if(!State.isAdmin){UI.showTab('settings');return;}
    Settings.render();
    Settings.show(['ui','memory'].includes(Settings.section)?'llm':Settings.section);
  },
  openPersonal() {
    Settings.render();
    Settings.show(['ui','memory'].includes(Settings.section)?Settings.section:'ui');
  }
};
window.addEventListener('DOMContentLoaded',()=>WorkNavigation.init());
