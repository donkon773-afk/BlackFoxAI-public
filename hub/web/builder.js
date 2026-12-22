"use strict";

const Builder = {
  root:null, epoch:0, busy:false, dirty:false,
  types:{text:"Текст",multiline:"Многострочный текст",number:"Число",boolean:"Флажок"},
  async open() {
    this.leave();
    this.root=$("builderRoot"); this.root.textContent="Загрузка функций…";
    const epoch=this.epoch;
    this.busy=true; this.apps=[]; this.ops=[]; this.canEdit=false; this.app=null; this.pageId=""; this.graphId=""; this.stepId=""; this.editing=false;
    try {
      const boot=await api("/api/builder");
      if(epoch!==this.epoch)return;
      this.apps=boot.apps; this.ops=boot.operations || []; this.canEdit=!!boot.can_edit;
      this.bind();
      if(this.apps.length) await this.load(this.apps[0].id, this.canEdit && !this.apps[0].published_revision);
    } catch(e) { if(epoch===this.epoch)this.message=e.message; }
    finally { if(epoch===this.epoch){this.busy=false;this.render();} }
  },
  leave() {
    this.epoch++; this.busy=false; this.message=""; this.app=null; this.dirty=false; this.run=null;
    this.form=Object.create(null); this.keys=new Map();
    if(this.root){this.root.onclick=this.root.oninput=this.root.onchange=this.root.onsubmit=null;this.root.replaceChildren();this.root=null;}
  },
  bind() {
    this.root.onclick=e=>{const b=e.target.closest("button[data-a]"); if(b)this.action(b);};
    this.root.onchange=e=>this.change(e.target);
    this.root.oninput=e=>this.input(e.target);
    this.root.onsubmit=e=>e.preventDefault();
  },
  async load(id,draft) {
    const epoch=this.epoch;
    const {app}=await api("/api/builder?id="+encodeURIComponent(id)+(draft?"&draft=1":""));
    if(epoch!==this.epoch)return;
    this.adopt(app); this.slug=id; this.editing=draft && !!app.editable; this.view="form";this.form=Object.create(null);
  },
  adopt(app) {
    this.app=app; this.spec=app.spec; this.dirty=false; this.run=null; this.keys.clear();
    this.spec.pages??=[]; this.spec.graphs??=[];
    for(const p of this.spec.pages){p.fields??=[];p.buttons??=[];}
    for(const g of this.spec.graphs){g.nodes??=[];for(const n of g.nodes)n.args??={};}
    this.pageId=this.spec.pages.some(p=>p.id===this.pageId)?this.pageId:this.spec.pages[0]?.id;
    this.graphId=this.spec.graphs.some(g=>g.id===this.graphId)?this.graphId:this.spec.graphs[0]?.id;
    this.stepId=this.graph()?.nodes.some(n=>n.id===this.stepId)?this.stepId:this.graph()?.nodes[0]?.id;
  },
  fresh(template) {
    const field=(id,label,type="text")=>({id,label,type,required:true});
    let title="Новая функция", op="join", args={first:{value:"Привет, "},second:{field:"name"},separator:{value:""}};
    let fields=[field("name","Имя")], button="Поприветствовать";
    if(template==="aggregate"){
      title="Итоги таблицы";op="aggregate";fields=[field("rows","Таблица CSV","multiline"),field("column","Числовой столбец")];
      args={data:{field:"rows"},column:{field:"column"},metric:{value:"sum"},format:{value:"csv"}};button="Посчитать сумму";
    } else if(template==="work_task"){
      title="Задача для узла";op="work_task";fields=[field("title","Название задачи"),field("prompt","Задание","multiline"),field("node","Ключ узла")];
      args={title:{field:"title"},prompt:{field:"prompt"},node:{field:"node"}};button="Создать задачу";
    }
    const graph={id:"main_graph",title:button,nodes:[{id:"first",op,args}],output:"first"};
    const page={id:"main",title:"Основная форма",fields,buttons:[{label:button,graph:graph.id}]};
    if(template==="empty"){page.fields=[];page.buttons=[];graph.nodes=[];graph.output="";graph.title="Новый граф";}
    this.adopt({id:"",title,revision:0,published_revision:0,editable:true,history:[],spec:{title,pages:[page],graphs:[graph]}});
    this.slug=""; this.view="graph"; this.editing=true; this.form=Object.create(null); this.dirty=true;
  },
  page(){return this.spec?.pages.find(p=>p.id===this.pageId);},
  graph(){return this.spec?.graphs.find(g=>g.id===this.graphId);},
  step(){return this.graph()?.nodes.find(n=>n.id===this.stepId);},
  operation(id){return this.ops.find(o=>o.id===id);},
  next(rows,prefix){let n=1;while(rows.some(r=>r.id===prefix+n))n++;return prefix+n;},
  button(a,label,attrs=""){return '<button class="btn sm" type="button" data-a="'+a+'" '+attrs+'>'+esc(label)+'</button>';},
  options(rows,current){return rows.map(([id,label])=>'<option value="'+esc(id)+'" '+(id===current?"selected":"")+'>'+esc(label)+'</option>').join("");},
  select(attr,rows,current){return '<select '+attr+'>'+this.options(rows,current)+'</select>';},
  label(label,control){ return '<label class="bf-label"><span>'+esc(label)+'</span>'+control+'</label>'; },
  inputText(attr,value,max=160){return '<input type="text" '+attr+' maxlength="'+max+'" value="'+esc(value || "")+'">';},
  flag(){this.dirty=true; this.keys.clear(); const s=$("bfSaveState");if(s)s.textContent="Есть изменения";},
  pageFields(){return this.page()?.fields||[];},
  render() {
    if(!this.root)return;
    const app=this.app, selected=app?.id || "", btn=this.button.bind(this);
    const nav=this.apps.map(a=>'<button type="button" data-a="load" data-id="'+esc(a.id)+'" class="bf-app" aria-current="'+(a.id===selected?'page':'false')+'">'+esc(a.title)+(a.published_revision?'':' <small>Черновик</small>')+'</button>').join("");
    let body='<p class="muted">Нет опубликованных функций.</p>';
    if(app) {
      const tabs=this.spec.pages.map(p=>'<button type="button" data-a="page" data-id="'+esc(p.id)+'" aria-pressed="'+(p.id===this.pageId)+'">'+esc(p.title)+'</button>').join("");
      const header='<div class="bf-head"><div><h2>'+esc(this.spec.title)+'</h2><small class="muted">'+
        (this.editing?'Черновик · версия '+app.revision:'Опубликованная версия '+(app.published_revision || app.revision))+'</small></div>'+
        (app.editable && !this.editing?btn("edit","Редактировать"):"")+'</div>';
      const switches=this.editing?'<div class="bf-toolbar bf-editbar">'+["graph","pages","form"].map((id,i)=>
        btn("view",["Граф","Страницы и формы","Предпросмотр"][i],'data-id="'+id+'" aria-pressed="'+(this.view===id)+'"')).join("")+'</div>':"";
      body=header+switches+(this.editing?this.settings():"")+
        (this.editing && this.view==="graph"?this.graphEditor():
          '<nav class="bf-tabs" aria-label="Страницы функции">'+tabs+'</nav>'+(this.editing&&this.view==="pages"?this.pageEditor():this.formView()));
    }
    this.root.innerHTML='<div class="bf-builder"><aside><h2>Функции</h2><nav aria-label="Функции хаба">'+nav+'</nav>'+
      (this.canEdit?this.label("Основа функции",this.select('id="bfTemplate"',
        [["aggregate","Итоги таблицы CSV"],["work_task","Задача для узла"],["join","Приветствие"],["empty","Пустая функция"]].filter(([id])=>id==="empty"||this.operation(id)),this.template))+
        btn("new","Создать функцию"):"")+'</aside><main>'+body+
      '<p id="bfMessage" role="status">'+esc(this.message||"")+'</p></main></div>';
  },
  settings() {
    const a=this.app, btn=this.button.bind(this), history=(a.history||[]).filter(v=>v!==a.published_revision);
    return '<section class="bf-settings"><div class="bf-grid">'+this.label("Название функции",this.inputText('data-text="title"',this.spec.title))+
      this.label("Идентификатор функции",this.inputText('data-text="slug" placeholder="my-function" '+(a.id?"readonly":""),this.slug,64))+'</div>'+
      '<div class="bf-toolbar">'+btn("save","Сохранить черновик")+btn("publish","Опубликовать")+
      '<small id="bfSaveState" class="muted">'+(this.dirty?"Есть изменения":"Сохранено")+'</small></div>'+
      (history.length?'<div class="bf-toolbar">'+this.label("Предыдущая публикация",this.select('id="bfHistory"',history.map(v=>[String(v),"Версия "+v]),String(history[0])))+btn("rollback","Вернуть версию")+'</div>':"")+'</section>';
  },
  pageEditor() {
    const p=this.page(), btn=this.button.bind(this);
    if(!p)return btn("add-page","Добавить страницу");
    const fields=p.fields.map((f,i)=>'<div class="bf-item" data-field-index="'+i+'">'+
      this.label("Подпись поля",this.inputText('data-text="field-label"',f.label))+
      this.label("Тип поля",this.select('data-select="field-type"',Object.entries(this.types),f.type))+
      '<label><input type="checkbox" data-select="required" '+(f.required?"checked":"")+'> Обязательное</label>'+
      '<small>'+esc(f.id)+'</small>'+this.order("field",i,p.fields.length)+'</div>').join("");
    const buttons=p.buttons.map((b,i)=>'<div class="bf-item" data-button-index="'+i+'">'+this.label("Текст кнопки",this.inputText('data-text="button-label"',b.label))+
      this.label("Запускает граф",this.select('data-select="button-graph"',this.spec.graphs.map(g=>[g.id,g.title]),b.graph))+this.order("button",i,p.buttons.length)+'</div>').join("");
    return '<section class="bf-panel"><div class="bf-toolbar">'+this.label("Название страницы",this.inputText('data-text="page-title"',p.title))+
      btn("add-page","Добавить страницу")+this.order("page",this.spec.pages.indexOf(p),this.spec.pages.length)+'</div>'+
      '<div class="bf-section"><h3>Поля формы</h3>'+fields+btn("add-field","Добавить поле")+'</div><div class="bf-section"><h3>Кнопки</h3>'+buttons+
      btn("add-button","Добавить кнопку",this.spec.graphs.length?"":"disabled")+'</div></section>';
  },
  order(kind,i,length) {
    const a='data-kind="'+kind+'" data-index="'+i+'" ';
    return '<div class="bf-order">'+this.button("move","↑",a+'data-dir="-1" aria-label="Раньше" '+(!i?"disabled":""))+
      this.button("move","↓",a+'data-dir="1" aria-label="Позже" '+(i+1===length?"disabled":""))+
      this.button("remove","Удалить",a)+ '</div>';
  },
  graphEditor() {
    const g=this.graph(),btn=this.button.bind(this);
    const picker=this.label("Граф",this.select('data-select="graph"',this.spec.graphs.map(g=>[g.id,g.title]),g?.id));
    if(!g)return '<section class="bf-panel">'+btn("add-graph","Добавить граф")+'</section>';
    return '<section class="bf-panel"><div class="bf-toolbar">'+picker+btn("add-graph","Добавить граф")+
      btn("remove","Удалить граф",'data-kind="graph" data-index="'+this.spec.graphs.indexOf(g)+'"')+'</div>'+
      this.label("Название графа",this.inputText('data-text="graph-title"',g.title))+
      this.diagram(g)+'<div class="bf-toolbar">'+this.label("Новая операция",this.select('id="bfNewOp"',this.ops.map(o=>[o.id,o.label]),this.ops[0]?.id))+
      btn("add-step","Добавить шаг",this.ops.length?"":"disabled")+this.label("Результат графа",this.select('data-select="output"',g.nodes.map(n=>[n.id,n.id+" · "+(this.operation(n.op)?.label||n.op)]),g.output))+
      '</div>'+this.inspector()+'</section>';
  },
  diagram(g) {
    const pos=new Map(), lanes=new Map(), links=[], depths=new Map();
    const ids=new Set(g.nodes.map(n=>n.id));
    const parents=new Map(g.nodes.map(n=>[n.id,[...new Set(Object.values(n.args).map(a=>a.node).filter(id=>ids.has(id)))]]));
    const level=(id,trail)=>{
      if(depths.has(id))return depths.get(id);
      if(trail.has(id))return 0;
      trail.add(id);
      const depth=Math.max(0,...parents.get(id).map(parent=>1+level(parent,trail)));
      trail.delete(id);depths.set(id,depth);return depth;
    };
    for(const n of g.nodes) {
      const deps=parents.get(n.id),depth=level(n.id,new Set());
      const lane=lanes.get(depth)||0; lanes.set(depth,lane+1);
      pos.set(n.id,{depth,x:12+depth*185,y:10+lane*68});
      deps.forEach(id=>links.push([id,n.id]));
    }
    if(!pos.size)return '<p class="muted bf-empty">Добавьте первую операцию.</p>';
    const w=Math.max(...[...pos.values()].map(v=>v.x))+150,h=Math.max(...[...pos.values()].map(v=>v.y))+58;
    const paths=links.map(([src,dst])=>{const a=pos.get(src),b=pos.get(dst);const x=a.x+138,y=a.y+23,end=b.y+23;
      return '<path d="M '+x+' '+y+' C '+(x+28)+' '+y+', '+(b.x-28)+' '+end+', '+b.x+' '+end+'"/>';}).join("");
    const cards=g.nodes.map(n=>{const p=pos.get(n.id);return '<button type="button" class="bf-node" data-a="step" data-id="'+esc(n.id)+
      '" aria-pressed="'+(this.stepId===n.id)+'" style="left:'+p.x+'px;top:'+p.y+'px"><strong>'+esc(this.operation(n.op)?.label||n.op)+'</strong><small>'+esc(n.id)+'</small></button>';}).join("");
    return '<div class="bf-canvas" aria-label="Связи операций"><div style="width:'+w+'px;height:'+h+'px"><svg width="'+w+'" height="'+h+'" aria-hidden="true">'+paths+'</svg>'+cards+'</div></div>';
  },
  inspector() {
    const n=this.step(),g=this.graph(); if(!n)return "";
    const index=g.nodes.indexOf(n),op=this.operation(n.op);
    const fields=this.spec.pages.flatMap(p=>p.fields.map(f=>["field:"+f.id,p.title+" · "+f.label]));
    const prior=g.nodes.slice(0,index).map(s=>["node:"+s.id,s.id+" · "+(this.operation(s.op)?.label||s.op)]);
    const args=(op?.params||[]).map(p=>{
      const a=n.args[p.key]||{}, source=a.field?"field:"+a.field:a.node?"node:"+a.node:Object.hasOwn(a,"value")?"literal":"";
      const choices=[["","Выбрать"],["literal","Постоянное значение"],...fields,...prior];
      if(source&&!choices.some(o=>o[0]===source))choices.push([source,source+" · проверьте связь"]);
      let extra="";
      if(source==="literal") {
        const kind=typeof a.value==="number"?"number":typeof a.value==="boolean"?"boolean":"string";
        extra=this.select('data-select="literal-kind" aria-label="Тип значения"',[["string","Текст"],["number","Число"],["boolean","Логическое"]],kind)+
          (kind==="boolean"?this.select('data-select="bool" aria-label="Значение"',[["true","Да"],["false","Нет"]],String(a.value)) :
           '<input data-text="literal" aria-label="Значение" type="'+(kind==="number"?"number":"text")+'" value="'+esc(a.value)+'">');
      } else if(a.node)extra=this.label("Поле результата",'<input data-text="path" list="bfPaths" placeholder="Весь результат" value="'+esc((a.path||[]).join("."))+'">');
      return '<div class="bf-bind" data-param="'+esc(p.key)+'">'+this.label(p.label+(p.required?" *":""),this.select('data-select="binding"',choices,source))+extra+'</div>';
    }).join("");
    return '<div class="bf-inspect"><div class="bf-head">'+this.label("Операция шага "+n.id,this.select('data-select="op"',this.ops.map(o=>[o.id,o.label]),n.op))+this.order("step",index,g.nodes.length)+'</div>'+
      args+'<datalist id="bfPaths">'+["id","revision","task.id","task.revision","run.id","hits","groups","count","value"].map(k=>'<option value="'+k+'">').join("")+'</datalist></div>';
  },
  formView() {
    const p=this.page(); if(!p)return '<p class="muted">В функции пока нет страниц.</p>';
    const values=this.form[p.id]||{};
    const nodeFields=new Set(this.spec.graphs.filter(g=>p.buttons.some(b=>b.graph===g.id)).flatMap(g=>
      g.nodes.filter(n=>n.op==="work_task").map(n=>n.args.node?.field).filter(Boolean)));
    const fields=p.fields.map(f=>{
      const a='data-input="'+esc(f.id)+'" '+(f.required?'required':'');
      if(f.type==="boolean")return '<label class="bf-checkbox"><input type="checkbox" '+a+' '+(values[f.id]?"checked":"")+'>'+esc(f.label)+'</label>';
      return this.label(f.label+(f.required?" *":""),f.type==="multiline"?'<textarea rows="3" '+a+'>'+esc(values[f.id]??"")+'</textarea>':
        '<input type="'+(f.type==="number"?"number":"text")+'" '+(f.type==="number"?'step="any" ':"")+(nodeFields.has(f.id)?'list="bfKnownNodes" ':"")+a+' value="'+esc(values[f.id]??"")+'">');
    }).join("");
    const buttons=p.buttons.map((b,i)=>{
      const graph=this.spec.graphs.find(g=>g.id===b.graph);
      const restricted=!State.isSuperAdmin && graph?.nodes.some(n=>n.id===graph.output && ["node_add","enroll_node"].includes(n.op));
      return this.button("run",b.label,'data-index="'+i+'" '+(restricted?'disabled title="Только для супер-администратора"':""))+
        (restricted?'<small class="muted">Только для супер-администратора</small>':"");
    }).join("");
    let result="";
    if(this.run){const r=this.run;const val=r.result; result='<section class="bf-result"><h3>Результат</h3>'+
      '<p>'+esc([r.status,r.id].filter(Boolean).join(" · "))+'</p>'+
      (r.error?'<p>'+esc(r.error)+'</p>':'')+(val!=null?'<pre>'+esc(typeof val==="string"?val:JSON.stringify(val,null,2))+'</pre>':'')+
      (r.steps||[]).map(s=>'<details><summary>'+esc(s.id+" · "+(this.operation(s.op)?.label||s.op)+" · "+s.status)+'</summary><pre>'+esc(s.error||JSON.stringify(s.result,null,2)||"")+'</pre></details>').join("")+
      (r.status==="running"?this.button("refresh-run","Обновить запуск"):"")+'</section>';}
    const sideEffects=this.editing && p.buttons.some(b=>this.spec.graphs.find(g=>g.id===b.graph)?.nodes.some(n=>["work_task","work_run","node_add","enroll_node"].includes(n.op)));
    const note=sideEffects?'<p class="small muted">Кнопки предпросмотра вызывают действующие операции хаба с вашими правами.</p>':"";
    const nodes=nodeFields.size?'<datalist id="bfKnownNodes">'+Object.entries(State.nodes||{}).filter(([,n])=>n.enabled!==false)
      .map(([id,n])=>'<option value="'+esc(id)+'">'+esc(n.name||id)+'</option>').join("")+'</datalist>':"";
    return '<form class="bf-panel" id="bfForm"><h3>'+esc(p.title)+'</h3>'+fields+nodes+note+'<div class="bf-toolbar">'+buttons+'</div></form>'+result;
  },
  input(el) {
    if(el.hasAttribute("data-input")){
      const p=this.page(),values=this.form[p.id]||(this.form[p.id]=Object.create(null));
      values[el.dataset.input]=el.type==="checkbox"?el.checked:el.type==="number"&&el.value!==""?el.valueAsNumber:el.value;
      this.keys.clear();return;
    }
    const key=el.dataset.text;if(!key||!this.editing)return;
    const p=this.page(),g=this.graph(),n=this.step();
    const fi=el.closest("[data-field-index]")?.dataset.fieldIndex,bi=el.closest("[data-button-index]")?.dataset.buttonIndex;
    if(key==="title")this.spec.title=el.value;
    if(key==="slug")this.slug=el.value;
    if(key==="page-title")p.title=el.value;
    if(key==="graph-title")g.title=el.value;
    if(key==="field-label")p.fields[fi].label=el.value;
    if(key==="button-label")p.buttons[bi].label=el.value;
    if(key==="literal"||key==="path"){
      const a=n.args[el.closest("[data-param]").dataset.param];
      if(key==="path")a.path=el.value.split(".").filter(Boolean);
      else a.value=el.type==="number" && el.value!==""?el.valueAsNumber:el.value;
    }
    this.flag();
  },
  change(el) {
    const k=el.dataset.select;if(!k||!this.editing)return;
    const p=this.page(),g=this.graph(),n=this.step(),v=el.value;
    if(k==="graph"){this.graphId=v;this.stepId=this.graph()?.nodes[0]?.id;this.render();return;}
    if(k==="field-type"||k==="required"){
      const f=p.fields[el.closest("[data-field-index]").dataset.fieldIndex];
      if(k==="field-type")f.type=v;else f.required=el.checked;
    }
    if(k==="output")g.output=v;
    if(k==="op"){
      n.op=v; const allowed=new Set((this.operation(v)?.params||[]).map(p=>p.key));
      n.args=Object.fromEntries(Object.entries(n.args).filter(([key])=>allowed.has(key)));
    }
    if(k==="button-graph")p.buttons[el.closest("[data-button-index]").dataset.buttonIndex].graph=v;
    if(["binding","literal-kind","bool"].includes(k)){
      const name=el.closest("[data-param]").dataset.param;
      if(k==="binding"){
        if(!v)delete n.args[name];
        else if(v==="literal")n.args[name]={value:""};
        else if(v.startsWith("field:"))n.args[name]={field:v.slice(6)};
        else n.args[name]={node:v.slice(5),path:[]};
      } else n.args[name]={value:k==="bool"?v==="true":v==="number"?0:v==="boolean"?false:""};
    }
    this.flag();this.render();
  },
  list(kind){
    switch(kind){
      case "page":return this.spec.pages;
      case "graph":return this.spec.graphs;
      case "field":return this.page().fields;
      case "button":return this.page().buttons;
      case "step":return this.graph().nodes;
    }
  },
  updateCatalog(app) {
    const summary={id:app.id,title:app.title||app.spec.title,revision:app.revision,published_revision:app.published_revision};
    this.apps=[summary,...this.apps.filter(item=>item.id!==app.id)];
  },
  async save(epoch) {
    const id=this.slug.trim();
    const body={action:"save",id,base_revision:this.app.revision,spec:this.spec};
    const {app}=await api("/api/builder/edit",body);
    if(epoch!==this.epoch)return false;
    this.adopt(app);this.slug=app.id;this.updateCatalog(app);return true;
  },
  async execute(i,epoch) {
    const p=this.page(),form=$("bfForm"); if(!form.reportValidity())return;
    if(this.editing && this.dirty && !(await this.save(epoch)))return;
    const inputs=Object.create(null);const values=this.form[p.id]||{};
    for(const f of p.fields){
      if(f.type==="boolean")inputs[f.id]=values[f.id]??false;
      else if(Object.hasOwn(values,f.id) && values[f.id]!=="")inputs[f.id]=values[f.id];
    }
    const graph=p.buttons[i].graph;
    const definition=this.spec.graphs.find(g=>g.id===graph);
    if(definition?.nodes.some(n=>n.id===definition.output && ["node_add","enroll_node"].includes(n.op)) && !Stepup.remaining()){
      await Stepup.confirm("Подтвердите открытие мастера узла.");
      if(epoch!==this.epoch)return;
    }
    const body={id:this.app.id,revision:this.app.revision,page:p.id,graph,inputs,draft:this.editing};
    const fingerprint=JSON.stringify(body);
    if(!this.keys.has(fingerprint)){
      const bytes=crypto.getRandomValues(new Uint8Array(16));
      this.keys.set(fingerprint,Array.from(bytes,b=>b.toString(16).padStart(2,"0")).join(""));
    }
    body.request_key=this.keys.get(fingerprint);
    const {run}=await api("/api/builder/run",body);
    if(epoch!==this.epoch)return;
    this.run=run;
    // Network failure leaves the key for retry; a fresh click after a confirmed result is a new run.
    this.keys.delete(fingerprint);
    const effect=run.result?.ui_action;
    const wizard=run.steps?.some(s=>s.op===effect && s.result?.ui_action===effect && s.status==="done");
    if(State.isSuperAdmin && run.status==="done" && wizard){
      if(effect==="node_add")Settings.openAddNode();
      if(effect==="enroll_node")await Connect.addNode();
    }
  },
  async action(b) {
    if(this.busy||b.disabled)return;
    const a=b.dataset.a,id=b.dataset.id,i=Number(b.dataset.index),epoch=this.epoch;
    const editorOnly=["edit","new","save","publish","rollback","add-page","add-graph","add-step","add-field","add-button","move","remove","view","step"];
    if(editorOnly.includes(a)&&!this.canEdit)return;
    this.message="";
    const discard=()=>!this.dirty || window.confirm("Перейти без сохранения изменений?");
    const p=this.page(),g=this.graph();
    if(a==="new"){if(discard()){this.template=$("bfTemplate").value;this.fresh(this.template);this.render();}return;}
    if(a==="view"){this.view=id;this.run=null;this.render();return;}
    if(a==="page"){this.pageId=id;this.run=null;this.render();return;}
    if(a==="step"){this.stepId=id;this.render();return;}
    if(["add-page","add-graph","add-field","add-button","add-step","move","remove"].includes(a)){
      if(!this.editing)return;
      if(a==="add-page"){
        const key=this.next(this.spec.pages,"page");this.spec.pages.push({id:key,title:"Новая страница",fields:[],buttons:[]});this.pageId=key;
      } else if(a==="add-graph"){
        const key=this.next(this.spec.graphs,"graph");this.spec.graphs.push({id:key,title:"Новый граф",nodes:[],output:""});this.graphId=key;this.stepId="";
      } else if(a==="add-field"){
        const key=this.next(this.spec.pages.flatMap(x=>x.fields),"field");p.fields.push({id:key,label:"Новое поле",type:"text",required:false});
      } else if(a==="add-button"){
        p.buttons.push({label:"Выполнить",graph:this.graph()?.id||this.spec.graphs[0]?.id});
      } else if(a==="add-step"){
        const op=$("bfNewOp").value,key=this.next(g.nodes,"step");
        g.nodes.push({id:key,op,args:{}});if(!g.output)g.output=key;this.stepId=key;
      } else {
        const kind=b.dataset.kind,list=this.list(kind);
        if(a==="move"){const j=i+Number(b.dataset.dir);if(j<0||j>=list.length)return;[list[i],list[j]]=[list[j],list[i]];}
        else {
          const removed=list.splice(i,1)[0];
          if(kind==="page")this.pageId=this.spec.pages[0]?.id;
          if(kind==="graph"){this.graphId=this.spec.graphs[0]?.id;this.stepId=this.graph()?.nodes[0]?.id;}
          if(kind==="step"){this.stepId=g.nodes[0]?.id;if(g.output===removed.id)g.output=g.nodes.at(-1)?.id||"";}
        }
      }
      this.flag();this.render();return;
    }
    if(a==="load"&&!discard())return;
    if(a==="rollback"&& !window.confirm(this.dirty?"Заменить текущие правки выбранной прежней версией и опубликовать её?":"Опубликовать выбранную прежнюю версию?"))return;
    if(a==="run" && !$("bfForm").reportValidity())return;
    this.busy=true;
    const pane=this.root.querySelector(".bf-builder");
    if(pane){pane.inert=true;pane.setAttribute("aria-busy","true");}
    try {
      if(a==="load"){
        const app=this.apps.find(x=>x.id===id);await this.load(id,!app.published_revision&&this.canEdit);
      } else if(a==="edit")await this.load(this.app.id,true);
      else if(a==="save"){if(await this.save(epoch))this.message="Черновик сохранён.";}
      else if(a==="publish"||a==="rollback"){
        if(a==="publish"&&this.dirty && !(await this.save(epoch)))return;
        const body={action:a,id:this.app.id,base_revision:this.app.revision};
        if(a==="rollback")body.target_revision=Number($("bfHistory").value);
        const {app}=await api("/api/builder/edit",body);if(epoch!==this.epoch)return;
        this.adopt(app);this.updateCatalog(app);this.message="Опубликована версия "+app.published_revision+".";
      } else if(a==="run")await this.execute(i,epoch);
      else if(a==="refresh-run"){
        const {run}=await api("/api/builder?run_id="+encodeURIComponent(this.run.id));
        if(epoch===this.epoch)this.run=run;
      }
    } catch(e){if(epoch===this.epoch)this.message=e.message;}
    finally{if(epoch===this.epoch){this.busy=false;this.render();}}
  }
};
