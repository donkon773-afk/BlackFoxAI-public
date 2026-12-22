"use strict";

// Preserve typed text locally; reconnect refreshes history and never sends a task.
const ChatDrafts = {
  sending:false,
  key(thread=State.currentThreadId) {return State.you?.id&&(!State.you.auth_enabled||Auth.token)?`bf.draft.v1:${State.you.id}:${State.you.role}:${thread||'new'}`:null;},
  save() {const key=this.key();if(!key)return;try{const text=$('taskInput').value; text?localStorage.setItem(key,text):localStorage.removeItem(key);}catch(e){}},
  restore() {const key=this.key();if(!key)return;try{$('taskInput').value=localStorage.getItem(key)||'';}catch(e){}},
  requestKey(body) {
    const storageKey=this.key(body.thread_id)+':request';
    const payload=JSON.stringify(body);
    try{const saved=JSON.parse(sessionStorage.getItem(storageKey)||'null');if(saved?.payload===payload)return saved.key;
      const record={payload,key:crypto.randomUUID()};sessionStorage.setItem(storageKey,JSON.stringify(record));return record.key;
    }catch(e){return crypto.randomUUID();}
  },
  clearRequest(thread) {try{sessionStorage.removeItem(this.key(thread)+':request');}catch(e){}},
  sent(thread, text) {
    const key=this.key(thread);if(!key)return;
    try{if(localStorage.getItem(key)===text)localStorage.removeItem(key);}catch(e){}
    this.clearRequest(thread);
  },
  reset() {const el=$('taskInput');if(el){this.save();el.value='';}const retry=$('chatRetry');if(retry)retry.hidden=true;this.note('');},
  note(text) {const el=$('chatDraftStatus');if(el)el.textContent=text;},
  failed() {this.note('Отправка не подтверждена. Проверьте историю перед повтором.');const b=$('chatRetry');if(b)b.hidden=false;},
  outputLimitNotice(message) {
    const m=message.resources?.memory;
    if(!m?.output_budget_capped || !Number.isSafeInteger(m.requested_max_tokens) || !Number.isSafeInteger(m.effective_max_tokens))return '';
    return `<div class="small muted work-chat-resources">Лимит генерации с учётом размышлений: ${esc(m.effective_max_tokens)} токенов вместо запрошенных ${esc(m.requested_max_tokens)} — ограничен контекстом модели.</div>`;
  },
  init() {
    const input=$('taskInput');if(!input)return;
    const note=document.createElement('small');note.id='chatDraftStatus';note.className='muted';note.setAttribute('role','status');input.parentElement.append(note);
    const retry=document.createElement('button');retry.type='button';retry.id='chatRetry';retry.className='btn sm';retry.textContent='Отправить заново';retry.hidden=true;input.parentElement.append(retry);
    retry.onclick=()=>{if(confirm('Проверьте историю: предыдущая отправка могла выполниться. Отправить этот текст новым запросом?')){this.clearRequest(State.currentThreadId);retry.hidden=true;Chat.submit();}};
    input.addEventListener('input',()=>{this.save();this.note(input.value?'Черновик сохранён на этом устройстве.':'');});
    const select=Threads.select;
    Threads.select=function(id){if(id!==State.currentThreadId){ChatDrafts.save();retry.hidden=true;}const result=select.call(this,id);ChatDrafts.restore();return result;};
    const submit=Chat.submit;
    Chat.submit=async function(){
      if(ChatDrafts.sending)return;
      ChatDrafts.sending=true;ChatDrafts.save();
      try{await submit.call(this);if(!input.value){ChatDrafts.save();ChatDrafts.note('');}}
      finally{ChatDrafts.sending=false;}
    };
    const html=Chat.assistantHtml;
    Chat.assistantHtml=function(message){
      let result=html.call(this,message);
      const c=message.resources?.context;
      if(c){const value=m=>m?.value==null?'нет данных':`${m.value} ${m.quality==='measured'?'измерено':'оценка'}`;
        result+=`<div class="small muted work-chat-resources">Контекст последнего вызова: ${esc(value(c.prompt))} · Резерв ответа: ${esc(value(c.response_reserve))} · Кешированный префикс: ${esc(value(c.cached_prefix))}</div>`;}
      result+=ChatDrafts.outputLimitNotice(message);
      return result;
    };
    window.addEventListener('beforeunload',()=>this.save());
    window.addEventListener('offline',()=>{this.save();this.note('Связь прервана. Черновик сохранён; отправка не повторяется автоматически.');});
    window.addEventListener('online',()=>{this.note('Связь восстановлена. Обновляем историю.');if(State.currentThreadId)Chat.loadThread();});
  }
};
window.addEventListener('DOMContentLoaded',()=>ChatDrafts.init());
