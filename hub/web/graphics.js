"use strict";
// Схемы и рендеры — свои; данные не вставляются как HTML. draw.io — только доверенный offline iframe.
const BlackFoxGraphics = {
  root:null,active:false,timer:0,inflight:false,owner:"",selected:"",diagram:null,frame:null,urls:[],
  super(){return typeof Live!=="undefined"&&Live.isSuperAdmin();},
  async call(action,body={}){
    const payload={...body,action};let r;
    try{r=await api("/api/graphics",payload);}catch(e){
      if(e?.error!=="stepup_required"&&e?.message!=="stepup_required")throw e;
      if(typeof Auth==="undefined"||!Auth.stepup)throw e;
      await Auth.stepup("Повторите пароль владельца для графики");r=await api("/api/graphics",payload,{noStepup:true});
    }
    if(r?.error==="stepup_required"&&typeof Auth!=="undefined"&&Auth.stepup){await Auth.stepup("Повторите пароль владельца для графики");r=await api("/api/graphics",payload,{noStepup:true});}
    if(!r||r.error||r.ok===false)throw new Error(r?.message||r?.error||"Хаб не ответил");return r;
  },
  message(text){const e=this.root?.querySelector("[data-message]");if(e)e.textContent=text;},
  example(){return {objects:[{type:"cube",name:"Синий куб",color:[0.1,0.4,0.8,1]}],lights:[{type:"AREA",location:[4,-4,6],energy:1000}],camera:{location:[6,-8,6],target:[0,0,0]},width:1280,height:720,engine:"Cycles",device:"CPU",samples:32,seconds:120,save_blend:true};},
  render(){
    this.root.innerHTML=`<h2>🎨 Графика</h2><p>Создавайте схемы и рендеры на хабе. Фото, вектор, макеты, CAD и ручное 3D доступны в ArtCraft; GIMP и Inkscape — в Мастерской.</p>
      <p role="status" data-message>Читаю ваши результаты…</p>
      <section><h3>Ваши схемы</h3><p>Выберите схему для просмотра. Модель может создать её через @apps → graphics → diagram и показать через show.</p><div data-list></div><div data-preview></div>
      <button data-do="export-drawio">Скачать .drawio</button><button data-do="export-svg">Скачать .svg</button><button data-do="export-png">Скачать .png</button>
      ${this.super()?`<label>Название схемы <input data-title maxlength="200" value="Моя схема"></label><label>Узлы и стрелки или XML<textarea data-text placeholder="A[Начало] --> B[Результат]"></textarea></label>
      <p>Каждая строка — узел или стрелка. Например: A[Хаб] → B[Узел], но вводите стрелку как --&gt;.</p>
      <button data-do="new">Создать из текста</button><button data-do="save">Сохранить изменения из текста</button><button data-do="editor">Открыть редактор draw.io</button><button data-do="close">Закрыть редактор</button>
      <label>Импорт .drawio, .svg, .png <input data-import type="file" accept=".drawio,.xml,.svg,.png"></label><p>SVG и PNG должны содержать встроенную схему draw.io. Ссылки, HTML и внешние картинки не импортируются.</p><button data-do="import">Импортировать схему</button><button data-do="delete">Удалить выбранную схему</button><div data-editor></div>`:""}</section>
      <section><h3>Blender без окна</h3><p>Хаб собирает сцену только из примитивов, цветов, света и камеры. Максимум 10 минут, 3840×2160, 256 сэмплов. Видеопамять общая с нейросетью. Для начала подходит Cycles на CPU.</p>
      ${this.super()?`<label>Описание сцены JSON<textarea data-scene spellcheck="false"></textarea></label><button data-do="render">Создать PNG</button>`:""}<div data-jobs></div><div data-render-preview></div></section>
      ${this.super()?`<section><h3>Подготовка программ</h3><p>Нужные архивы уже скачаны. Кнопки проверят SHA256 и распакуют их в папку хаба, без сети. Для Blender оставьте около 1,3 ГБ места, для draw.io — около 150 МБ.</p><div data-packages></div><button data-do="install-blender">Подготовить Blender</button><button data-do="install-drawio">Подготовить draw.io</button></section>`:""}
      <small>Blender: GPL-3.0-or-later · draw.io: Apache-2.0. ComfyUI и Excalidraw в этот этап не входят.</small>`;
    const scene=this.root.querySelector("[data-scene]");if(scene)scene.value=JSON.stringify(this.example(),null,2);
    this.root.onclick=e=>{const b=e.target.closest("button[data-do]");if(b)this.click(b.dataset.do,b);};
  },
  async open(){
    this.root=document.getElementById("graphicsRoot");if(!this.root)return;
    this.active=true;this.owner="";this.selected="";this.lastShown="";this.diagram=null;this.render();await this.poll();
  },
  leave(){this.active=false;clearTimeout(this.timer);this.closeEditor();this.clearUrls();this.diagram=null;this.selected="";this.owner="";this.root?.querySelector("[data-preview]")?.replaceChildren();this.root?.querySelector("[data-render-preview]")?.replaceChildren();},
  clearUrls(){for(const url of this.urls)URL.revokeObjectURL(url);this.urls=[];},
  url(blob){const url=URL.createObjectURL(blob);this.urls.push(url);return url;},
  closeEditor(){this.root?.querySelector("[data-editor]")?.replaceChildren();this.frame=null;},
  async select(id,editor=false){
    const r=await this.call("get",{diagram_id:id});if(!this.active)return;
    this.selected=id;this.diagram=r;this.closeEditor();
    const input=this.root.querySelector("[data-text]"),title=this.root.querySelector("[data-title]");if(input)input.value=r.xml;if(title)title.value=r.title;
    this.clearUrls();const image=document.createElement("img");image.alt="Превью схемы: "+r.title;image.src=this.url(new Blob([r.svg],{type:"image/svg+xml"}));this.root.querySelector("[data-preview]").replaceChildren(image);
    if(editor)this.editor();
  },
  editor(){
    if(!this.diagram)throw new Error("Сначала создайте или выберите схему");
    this.closeEditor();const frame=document.createElement("iframe");frame.title="draw.io — редактор схем без сети";
    frame.src="/x/drawio/?embed=1&proto=json&offline=1&lang=ru&plugins=0&local=1&gapi=0&db=0&od=0&gh=0&gl=0&tr=0";
    frame.sandbox="allow-scripts allow-same-origin allow-downloads";frame.referrerPolicy="no-referrer";
    this.frame=frame;this.root.querySelector("[data-editor]").replaceChildren(frame);
  },
  async receive(event){
    if(!this.active||event.origin!==location.origin||!this.frame||event.source!==this.frame.contentWindow)return;
    try{
      if(typeof event.data!=="string"||event.data.length>3*1024*1024)return;
      const data=JSON.parse(event.data);
      if(data.event==="init")this.frame.contentWindow.postMessage(JSON.stringify({action:"load",xml:this.diagram.xml,title:this.diagram.title,autosave:0}),location.origin);
      else if(data.event==="save"){
        const r=await this.call("diagram",{diagram_id:this.selected,text:data.xml,title:this.root.querySelector("[data-title]").value});
        // Не заменяем редактор после сохранения: сохраняются масштаб и выделение.
        this.diagram=await this.call("get",{diagram_id:r.id});this.root.querySelector("[data-text]").value=this.diagram.xml;
        this.frame?.contentWindow.postMessage(JSON.stringify({action:"status",message:"Схема сохранена в хабе",modified:false}),location.origin);
        this.message("Схема сохранена в вашей папке");
      }else if(data.event==="exit")this.closeEditor();
    }catch(e){this.message(e.message||"Не удалось сохранить схему");}
  },
  download(blob,name){const a=document.createElement("a");const url=URL.createObjectURL(blob);a.href=url;a.download=name;a.click();setTimeout(()=>URL.revokeObjectURL(url),1000);},
  async png(svg,xml){
    const image=new Image(),url=URL.createObjectURL(new Blob([svg],{type:"image/svg+xml"}));
    try{await new Promise((resolve,reject)=>{image.onload=resolve;image.onerror=()=>reject(new Error("Не удалось подготовить PNG"));image.src=url;});
      const canvas=document.createElement("canvas");const ratio=Math.min(1,3840/(image.naturalWidth||1280),2160/(image.naturalHeight||720));
      canvas.width=Math.max(1,Math.round((image.naturalWidth||1280)*ratio));canvas.height=Math.max(1,Math.round((image.naturalHeight||720)*ratio));
      const ctx=canvas.getContext("2d");ctx.fillStyle="white";ctx.fillRect(0,0,canvas.width,canvas.height);ctx.drawImage(image,0,0,canvas.width,canvas.height);
      const blob=await new Promise(resolve=>canvas.toBlob(resolve,"image/png"));if(!blob)throw new Error("PNG не создан");
      return this.embedPng(new Uint8Array(await blob.arrayBuffer()),xml);
    }finally{URL.revokeObjectURL(url);}
  },
  embedPng(png,xml){
    const payload=new TextEncoder().encode("mxfile\0"+encodeURIComponent(xml)),type=new TextEncoder().encode("tEXt");
    const chunk=new Uint8Array(payload.length+12),view=new DataView(chunk.buffer);view.setUint32(0,payload.length);chunk.set(type,4);chunk.set(payload,8);
    let crc=0xffffffff;for(const byte of chunk.slice(4,-4)){crc^=byte;for(let n=0;n<8;n++)crc=(crc>>>1)^((crc&1)?0xedb88320:0);}view.setUint32(chunk.length-4,(crc^0xffffffff)>>>0);
    return new Blob([png.slice(0,-12),chunk,png.slice(-12)],{type:"image/png"});
  },
  async click(action,button){
    button.disabled=true;
    try{
      if(action==="close"){this.closeEditor();return;}
      if(action==="editor"){this.editor();return;}
      if(action==="select"){await this.select(button.dataset.id);return;}
      if(action.startsWith("export-")){
        if(!this.selected)throw new Error("Сначала выберите схему");const format=action.slice(7);
        const r=await this.call("export",{diagram_id:this.selected,format:format==="png"?"svg":format});
        if(format==="png")this.download(await this.png(r.content,this.diagram.xml),"схема.png");
        else this.download(new Blob([r.content],{type:format==="svg"?"image/svg+xml":"application/xml"}),"схема."+format);return;
      }
      if(action==="new"||action==="save"){
        if(action==="save"&&!this.selected)throw new Error("Сначала выберите схему");
        const r=await this.call("diagram",{text:this.root.querySelector("[data-text]").value,title:this.root.querySelector("[data-title]").value,...(action==="save"?{diagram_id:this.selected}:{})});await this.select(r.id);
      }else if(action==="import"){
        const file=this.root.querySelector("[data-import]").files[0];if(!file)throw new Error("Выберите файл");if(file.size>24*1024*1024)throw new Error("Файл больше 24 МБ");
        const ext=file.name.split(".").pop().toLowerCase();let content;
        if(ext==="png"){const raw=new Uint8Array(await file.arrayBuffer());let s="";for(let n=0;n<raw.length;n+=8192)s+=String.fromCharCode(...raw.slice(n,n+8192));content=btoa(s);}else content=await file.text();
        const r=await this.call("import",{format:ext==="xml"?"drawio":ext,content,title:file.name.slice(0,200)});await this.select(r.id);
      }else if(action==="delete"){
        if(!this.selected)throw new Error("Выберите схему");if(!confirm("Удалить выбранную схему?"))return;
        await this.call("delete",{id:this.selected});this.selected="";this.diagram=null;this.closeEditor();this.clearUrls();this.root.querySelector("[data-preview]").replaceChildren();
      }else if(action==="render"){
        let scene;try{scene=JSON.parse(this.root.querySelector("[data-scene]").value);}catch(e){throw new Error("Проверьте JSON сцены: нужны кавычки и запятые");}
        await this.call("render",{scene_json:scene});this.message("Рендер запущен. Результат появится ниже");
      }else if(action.startsWith("install-"))await this.call("install",{program:action.slice(8)});
      else if(action==="stop")await this.call("stop",{id:button.dataset.id});
      else if(action==="delete-render")await this.call("delete",{id:button.dataset.id,kind:"renders"});
      else if(action==="result"||action==="blend"){
        const r=await this.call("result",{id:button.dataset.id,format:action==="blend"?"blend":"png"}),raw=Uint8Array.from(atob(r.content),c=>c.charCodeAt(0));
        const blob=new Blob([raw],{type:action==="blend"?"application/octet-stream":"image/png"});
        if(action==="blend")this.download(blob,"сцена.blend");else{const image=document.createElement("img");image.alt="Результат рендера Blender";image.src=this.url(blob);this.root.querySelector("[data-render-preview]").replaceChildren(image);this.download(blob,"рендер.png");}
      }
      await this.poll();
    }catch(e){this.message(e.message||"Действие не выполнено");}finally{button.disabled=false;}
  },
  async poll(){
    clearTimeout(this.timer);if(!this.active||this.inflight||document.hidden)return;this.inflight=true;
    try{
      const r=await this.call("status");if(!this.active)return;
      if(this.owner&&this.owner!==r.owner){this.closeEditor();this.clearUrls();this.selected="";this.lastShown="";this.diagram=null;this.render();}
      if(r.halted)this.closeEditor();
      this.owner=r.owner;
      const list=this.root.querySelector("[data-list]");list.replaceChildren();
      for(const d of r.diagrams){const b=document.createElement("button");b.textContent=d.title;b.dataset.do="select";b.dataset.id=d.id;list.append(b);}
      const states={ready:"Рендер идёт…",done:"Готово",error:"Ошибка",stopped:"Остановлено",installing:"Распаковывается…"};
      const jobs=this.root.querySelector("[data-jobs]");jobs.replaceChildren();
      for(const job of r.jobs){const a=document.createElement("article"),p=document.createElement("p");p.textContent=(states[job.state]||job.state)+(job.error?": "+job.error:"");a.append(p);
        for(const [action,title] of (job.state==="ready"&&this.super()?[["stop","Остановить"]]:job.state==="done"?[["result","Посмотреть и скачать PNG"],["blend","Скачать .blend"]]:[])){
          const b=document.createElement("button");b.textContent=title;b.dataset.do=action;b.dataset.id=job.id;a.append(b);}
        if(this.super()&&job.state!=="ready"){const b=document.createElement("button");b.textContent="Удалить результат";b.dataset.do="delete-render";b.dataset.id=job.id;a.append(b);}jobs.append(a);}
      const packages=this.root.querySelector("[data-packages]");if(packages)packages.textContent=Object.entries(r.packages).map(([name,p])=>`${name==="blender"?"Blender":"draw.io"}: ${p.installed?"готов":states[p.state]||"ещё не подготовлен"}${p.state==="installing"?" "+p.progress+"%":""}${p.error?" — "+p.error:""}`).join(" · ");
      if(r.selected&&(r.selection_seq||r.selected)!==this.lastShown&&r.diagrams.some(d=>d.id===r.selected)){this.lastShown=r.selection_seq||r.selected;await this.select(r.selected);}
      if(this.root.querySelector("[data-message]").textContent==="Читаю ваши результаты…")this.message("Выберите схему или создайте новую. Результаты хранятся в вашей папке");
    }catch(e){this.closeEditor();this.clearUrls();this.selected="";this.diagram=null;for(const key of ["text","title","scene"]){const input=this.root.querySelector("[data-"+key+"]");if(input)input.value="";}this.root.querySelector("[data-preview]").replaceChildren();this.root.querySelector("[data-render-preview]").replaceChildren();this.message(e.message);}
    finally{this.inflight=false;if(this.active)this.timer=setTimeout(()=>this.poll(),2500);}
  }
};
globalThis.BlackFoxGraphics=BlackFoxGraphics;
function installGraphicsTab(){
  if(typeof UI==="undefined"||!UI.showTab)return;
  const anchor=document.querySelector('.tab[data-tab="live"]'),view=document.getElementById("view-live");if(!anchor||!view||document.getElementById("view-graphics"))return;
  const button=document.createElement("button");button.type="button";button.className="tab";button.dataset.tab="graphics";button.textContent="🎨 Графика";button.onclick=()=>UI.showTab("graphics");anchor.after(button);
  const section=document.createElement("section");section.id="view-graphics";section.className="view";section.innerHTML='<div class="graphics-page" id="graphicsRoot"></div>';view.after(section);
  if(typeof Shell!=="undefined"&&Shell.TITLES)Shell.TITLES.graphics=["Графика","схемы без сети · рендеры Blender"];
  const previous=UI.showTab.bind(UI);UI.showTab=function(name,silent){if(this.tab==="graphics"&&name!=="graphics")BlackFoxGraphics.leave();const r=previous(name,silent);if(name==="graphics")BlackFoxGraphics.open();return r;};
  window.addEventListener("message",e=>BlackFoxGraphics.receive(e));
  document.addEventListener("visibilitychange",()=>{if(document.hidden)clearTimeout(BlackFoxGraphics.timer);else if(BlackFoxGraphics.active)BlackFoxGraphics.poll();});
  if(location.hash==="#graphics")UI.showTab("graphics",true);
}
if(typeof document!=="undefined"){if(document.readyState==="loading")document.addEventListener("DOMContentLoaded",installGraphicsTab);else installGraphicsTab();}
