"use strict";
// Одна вкладка для браузера и PWA. Данные результата — только textContent.
const BlackFoxCode = {
  root:null,active:false,timer:0,opened:"",inflight:false,settingsLoaded:false,
  super(){return typeof Live!=="undefined"&&Live.isSuperAdmin();},
  async call(action,body={}){
    const payload={...body,action};let r;
    try{r=await api("/api/code",payload);}catch(e){
      if(e?.error!=="stepup_required"&&e?.message!=="stepup_required")throw e;
      if(typeof Auth==="undefined"||!Auth.stepup)throw e;
      await Auth.stepup("Повторите пароль владельца для кода и знаний");r=await api("/api/code",payload,{noStepup:true});
    }
    if(r?.error==="stepup_required"&&typeof Auth!=="undefined"&&Auth.stepup){await Auth.stepup("Повторите пароль владельца для кода и знаний");r=await api("/api/code",payload,{noStepup:true});}
    if(!r||r.error||r.ok===false)throw new Error(r?.message||r?.error||"Хаб не ответил");return r;
  },
  message(text){const e=this.root?.querySelector("[data-message]");if(e)e.textContent=text;},
  async open(){
    this.root=document.getElementById("codeRoot");if(!this.root)return;this.active=true;
    this.settingsLoaded=false;this.render();if(this.super())await this.poll();
  },
  leave(){this.active=false;clearTimeout(this.timer);this.opened="";this.root?.querySelector("[data-frame]")?.replaceChildren();},
  render(){
    this.root.innerHTML=`<h2>💻 Код и знания</h2><p>Ищите ответы в документации, храните версии проектов и открывайте редактор в Мастерской. Программы работают на хабе.</p>
      <p role="status" data-message>Введите слова, которые хотите найти.</p>
      <section><h3>Поиск по знаниям</h3><p>Хаб покажет подходящие отрывки и путь к файлу. Поиск по словам работает без нейросети; поиск по смыслу включается после подготовки эмбеддингов.</p>
      <label>Что найти <input data-query type="search" maxlength="500" placeholder="Например: как подключить узел"></label>
      ${this.super()?'<label><input data-code-search type="checkbox"> Искать также в коде и разрешённых папках владельца</label>':""}
      <button data-do="search">Найти в знаниях</button><div data-results aria-live="polite"></div></section>
      ${this.super()?`<section><h3>Программы для работы</h3><p>Gitea хранит проекты, задачи и предложения изменений. Редактор открывает файлы внутри Мастерской. JupyterLab подходит для расчётов и блокнотов.</p>
      <div data-apps></div><button data-do="refresh">Обновить состояние</button><button data-do="close">Закрыть просмотр программы</button><div data-frame></div></section>
      <section><h3>Подготовка знаний</h3><p data-index>Читаю состояние индекса…</p>
      <button data-do="knowledge_reindex">Обновить индекс документов</button><button data-do="embeddings_start">Запустить поиск по смыслу</button><button data-do="embeddings_stop">Остановить эмбеддинги</button>
      <p>Эмбеддинги — числовое представление смысла текста. Нужен локальный llama-server.exe; модель nomic уже скачана. Без него остаётся поиск по словам.</p>
      <details><summary>Разрешённые папки и локальная модель</summary><p>По умолчанию индексируется документация и исходники хаба. Секретные и двоичные файлы исключаются. После изменения списка обновите индекс.</p>
      <label>Папки: полный путь, каждая с новой строки<textarea data-folders placeholder="Оставьте пустым для исходников и docs хаба"></textarea></label>
      <label>Полный путь к llama-server.exe<input data-llama type="text" placeholder="Без программы — только поиск по словам"></label>
      <button data-do="knowledge_config">Сохранить настройки знаний</button></details></section>`:""}`;
    this.root.addEventListener("click",this.clickHandler||(this.clickHandler=e=>this.click(e)));
    this.root.querySelector("[data-query]").onkeydown=e=>{if(e.key==="Enter")this.search();};
  },
  async search(){
    try{
      const query=this.root.querySelector("[data-query]").value.trim(),docs_only=!this.root.querySelector("[data-code-search]")?.checked;
      const r=await this.call("knowledge_search",{query,k:8,docs_only});this.results(r);
    }catch(e){this.message(e.message);}
  },
  results(r){
    const box=this.root.querySelector("[data-results]");box.replaceChildren();
    for(const hit of r.results){const article=document.createElement("article");article.className="code-result";
      const path=document.createElement("p");path.className="code-path";path.textContent=hit.path+" · с символа "+hit.start;
      const pre=document.createElement("pre");pre.textContent=hit.text;article.append(path,pre);box.append(article);}
    this.message(`Найдено отрывков: ${r.results.length}. ${r.mode==="hybrid"?"Поиск по словам и смыслу":"Поиск по словам (FTS5)"}.`);
  },
  async click(e){
    const b=e.target.closest("button[data-do]");if(!b||b.disabled)return;const action=b.dataset.do;
    if(action==="search")return this.search();if(action==="close"){this.opened="";this.root.querySelector("[data-frame]").replaceChildren();return;}
    b.disabled=true;
    try{
      if(action==="refresh")return await this.poll();
      if(action==="code_install"&&!window.confirm("Передать проверенный пакет редактора (около 271 МБ) в Мастерскую и установить? Редактор будет доступен только через вход хаба."))return;
      if(action==="knowledge_reindex"&&!window.confirm("Прочитать разрешённые папки и обновить локальный индекс?"))return;
      if(action==="jupyterlab"){
        const r=await Live.call("webapp_start",{id:"jupyterlab"});if(r?.error)throw new Error(r.message||r.error);this.opened="jupyterlab";
      }else{
        let body={};if(action==="knowledge_config"){
          body={llama_server:this.root.querySelector("[data-llama]").value.trim(),folders:this.root.querySelector("[data-folders]").value.split(/\r?\n/).map(v=>v.trim()).filter(Boolean)};
        }
        await this.call(action,body);if(action==="gitea_start")this.opened="gitea";if(action==="code_start")this.opened="code";
        this.message(action==="code_install"?"Пакет передан. Дождитесь установки в госте.":"Запрос выполнен. Состояние обновляется.");
      }
      await this.poll();
    }catch(err){this.message(err.message);}finally{b.disabled=false;}
  },
  async poll(){
    clearTimeout(this.timer);if(!this.active||this.inflight||document.hidden||!this.super())return;this.inflight=true;
    try{
      const r=await this.call("code_status");if(!this.active)return;
      if(!this.settingsLoaded){this.root.querySelector("[data-folders]").value=(r.settings?.folders||[]).join("\n");this.root.querySelector("[data-llama]").value=r.settings?.llama_server||"";this.settingsLoaded=true;}
      const states={stopped:"Остановлено",ready:"Готово",starting:"Запускается",error:"Ошибка",installing:"Устанавливается"};
      const box=this.root.querySelector("[data-apps]");box.replaceChildren();
      for(const [id,title] of [["gitea","Gitea — проекты и задачи"],["code","Редактор Мастерской"],["jupyterlab","JupyterLab — блокноты"]]){
        const row=r.apps.find(a=>a.id===id)||{};const p=document.createElement("p");p.textContent=title+": "+(states[row.state]||"Не готово")+(row.error?" · "+row.error:"");box.append(p);
        const b=document.createElement("button");b.textContent="Открыть "+title;b.dataset.do=id==="jupyterlab"?id:id+"_start";b.disabled=(id==="code"&&!r.workshop_created)||(id==="jupyterlab"&&!row.installed);box.append(b);
        if(id!=="jupyterlab"){const stop=document.createElement("button");stop.textContent="Остановить "+title;stop.dataset.do=id+"_stop";box.append(stop);}
        if(id==="code"&&r.workshop_created){const install=document.createElement("button");install.textContent="Установить редактор в Мастерской";install.dataset.do="code_install";install.disabled=!!row.installing;box.append(install);}
      }
      if(!r.workshop_created){const p=document.createElement("p");p.textContent="Для редактора сначала создайте Мастерскую в разделе «Программы и приложения».";box.append(p);}
      const k=r.knowledge,embedding=r.apps.find(a=>a.id==="knowledge-embeddings");this.root.querySelector("[data-index]").textContent=`Файлов: ${k.files}; отрывков: ${k.chunks}; векторов: ${k.vectors}. Сервис эмбеддингов: ${states[embedding?.state]||"Не установлен"}. ${k.indexing?"Индексация выполняется. ":""}${k.note}`;
      const app=r.apps.find(a=>a.id===this.opened),frameBox=this.root.querySelector("[data-frame]");
      if(this.opened&&app?.state==="ready"){
        if(frameBox.firstChild?.dataset.app!==this.opened){const f=document.createElement("iframe");f.dataset.app=this.opened;f.title="Рабочая программа";f.src="/x/"+this.opened+"/";f.sandbox="allow-scripts allow-same-origin allow-forms allow-downloads";f.referrerPolicy="no-referrer";frameBox.replaceChildren(f);}
      }else frameBox.replaceChildren();
    }catch(e){this.message(e.message);}finally{this.inflight=false;if(this.active)this.timer=setTimeout(()=>this.poll(),5000);}
  }
};
globalThis.BlackFoxCode=BlackFoxCode;
function installCodeTab(){
  if(typeof UI==="undefined"||!UI.showTab)return;
  const anchor=document.querySelector('.tab[data-tab="live"]'),view=document.getElementById("view-live");if(!anchor||!view||document.getElementById("view-code"))return;
  const button=document.createElement("button");button.type="button";button.className="tab";button.dataset.tab="code";button.textContent="💻 Код";button.addEventListener("click",()=>UI.showTab("code"));anchor.after(button);
  const section=document.createElement("section");section.id="view-code";section.className="view";section.innerHTML='<div class="code-page" id="codeRoot"></div>';view.after(section);
  if(typeof Shell!=="undefined"&&Shell.TITLES)Shell.TITLES.code=["Код и знания","документация · проекты · редактор"];
  const previous=UI.showTab.bind(UI);UI.showTab=function(name,silent){if(this.tab==="code"&&name!=="code")BlackFoxCode.leave();const r=previous(name,silent);if(name==="code")BlackFoxCode.open();return r;};
  document.addEventListener("visibilitychange",()=>{if(document.hidden)clearTimeout(BlackFoxCode.timer);else if(BlackFoxCode.active)BlackFoxCode.poll();});
  if(location.hash==="#code")UI.showTab("code",true);
}
if(typeof document!=="undefined"){if(document.readyState==="loading")document.addEventListener("DOMContentLoaded",installCodeTab);else installCodeTab();}
