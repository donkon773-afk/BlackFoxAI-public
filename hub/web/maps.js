"use strict";
// Координаты GeoJSON и всех инструментов: [долгота, широта].
const MapGeometry = {
  radius:6371008.8,
  point(p) {
    if (!Array.isArray(p)||p.length<2||p.length>3||p.some(x=>typeof x!=="number"||!Number.isFinite(x))||Math.abs(p[0])>180||Math.abs(p[1])>90) throw new Error("Неверные координаты [долгота, широта]");
    return p.slice();
  },
  measure(points) {
    if (!Array.isArray(points)||points.length<2||points.length>20000) throw new Error("Нужно от 2 до 20000 точек");
    const ps=points.map(p=>this.point(p)),rad=x=>x*Math.PI/180;
    let distance=0,area=0;
    for(let i=1;i<ps.length;i++) {
      const a=ps[i-1],b=ps[i],h=Math.sin(rad(b[1]-a[1])/2)**2+Math.cos(rad(a[1]))*Math.cos(rad(b[1]))*Math.sin(rad(b[0]-a[0])/2)**2;
      distance+=2*this.radius*Math.asin(Math.sqrt(Math.min(1,h)));
    }
    if(ps.length>=3) for(let i=0;i<ps.length;i++) {
      const a=ps[i],b=ps[(i+1)%ps.length],delta=((rad(b[0]-a[0])+Math.PI)%(2*Math.PI)+2*Math.PI)%(2*Math.PI)-Math.PI;
      area+=delta*(2+Math.sin(rad(a[1]))+Math.sin(rad(b[1])));
    }
    area=Math.abs(area)*this.radius**2/2; area=Math.min(area,4*Math.PI*this.radius**2-area);
    return {distance_m:distance,area_m2:area};
  },
  feature(type,coordinates,name="") { return {type:"Feature",properties:{name:String(name).slice(0,160)},geometry:{type,coordinates}}; },
  collection(features=[]) { return {type:"FeatureCollection",features}; },
  validate(value) {
    if (!value||typeof value!=="object") throw new Error("Ожидается GeoJSON");
    const features=value.type==="FeatureCollection"?value.features:[value];let count=0;
    if(!Array.isArray(features)||features.length>2000) throw new Error("Не больше 2000 объектов");
    const depths={Point:0,MultiPoint:1,LineString:1,MultiLineString:2,Polygon:2,MultiPolygon:3};
    const walk=(v,d)=>{if(d===0){if(++count>20000)throw new Error("Не больше 20000 точек");return this.point(v);}
      if(!Array.isArray(v)||!v.length)throw new Error("Пустая геометрия");return v.map(x=>walk(x,d-1));};
    return this.collection(features.map(f=>{
      const g=f.type==="Feature"?f.geometry:f;if(!g||!(g.type in depths))throw new Error("Поддерживаются точки, линии и многоугольники");
      const cs=walk(g.coordinates,depths[g.type]);
      for(const line of g.type==="LineString"?[cs]:g.type==="MultiLineString"?cs:[])if(line.length<2)throw new Error("Линия содержит менее двух точек");
      for(const polygon of g.type==="Polygon"?[cs]:g.type==="MultiPolygon"?cs:[]) for(const ring of polygon)
        if(ring.length<4||JSON.stringify(ring[0])!==JSON.stringify(ring[ring.length-1]))throw new Error("Многоугольник должен быть замкнут");
      return this.feature(g.type,cs,f.properties?.name||"");
    }));
  },
  parse(text,format,Parser=globalThis.DOMParser) {
    if(text.length>2*1024*1024)throw new Error("Файл больше 2 МБ");
    if(format==="geojson"||format==="json")return this.validate(JSON.parse(text));
    if(!["gpx","kml"].includes(format)||!Parser)throw new Error("Выберите GPX, KML или GeoJSON");
    if(/<!DOCTYPE|<!ENTITY/i.test(text))throw new Error("Определения сущностей в файле запрещены");
    const doc=new Parser().parseFromString(text,"application/xml");
    if(doc.getElementsByTagName("parsererror").length)throw new Error("Файл XML повреждён");
    const all=(el,name)=>Array.from(el.getElementsByTagNameNS("*",name));
    const features=[];
    if(format==="gpx") {
      const p=el=>{const lon=el.getAttribute("lon"),lat=el.getAttribute("lat");if(lon===null||lat===null||!lon.trim()||!lat.trim())throw new Error("У точки нет координат");return this.point([Number(lon),Number(lat)]);};
      for(const el of all(doc,"wpt")) features.push(this.feature("Point",p(el),all(el,"name")[0]?.textContent||"Точка"));
      for(const el of [...all(doc,"trkseg"),...all(doc,"rte")]) {
        const ps=[...all(el,"trkpt"),...all(el,"rtept")].map(p);
        if(ps.length>1)features.push(this.feature("LineString",ps,all(el.parentNode,"name")[0]?.textContent||"Линия"));
      }
    } else {
      const cs=el=>el.textContent.trim().split(/\s+/).filter(Boolean).map(s=>{const parts=s.split(",");if(parts.some(v=>!v.trim()))throw new Error("Пустая координата KML");return this.point(parts.map(Number));});
      for(const el of all(doc,"Placemark")) {
        const name=all(el,"name")[0]?.textContent||"";
        for(const g of all(el,"Point")) {const p=all(g,"coordinates")[0];if(p)features.push(this.feature("Point",cs(p)[0],name));}
        for(const g of all(el,"LineString")) {const p=all(g,"coordinates")[0];if(p)features.push(this.feature("LineString",cs(p),name));}
        for(const g of all(el,"Polygon")) features.push(this.feature("Polygon",all(g,"LinearRing").map(r=>cs(all(r,"coordinates")[0])),name));
      }
    }
    if(!features.length)throw new Error("В файле нет точек, линий или многоугольников");
    return this.validate(this.collection(features));
  },
  export(value,format) {
    const fc=this.validate(value),xml=s=>String(s).replace(/[<>&"']/g,c=>({"<":"&lt;",">":"&gt;","&":"&amp;",'"':"&quot;","'":"&apos;"}[c]));
    if(format==="geojson")return JSON.stringify(fc,null,2);
    if(!["gpx","kml"].includes(format))throw new Error("Неизвестный формат экспорта");
    const parts=[];
    const line=ps=>ps.map(p=>p.join(",")).join(" ");
    const emit=(g,name)=>{
      if(g.type.startsWith("Multi")){const kind=g.type.slice(5);for(const cs of g.coordinates)emit({type:kind,coordinates:cs},name);return;}
      if(format==="gpx") {
        const p=(v,tag)=>`<${tag} lat="${v[1]}" lon="${v[0]}">${v.length===3?`<ele>${v[2]}</ele>`:""}</${tag}>`;
        if(g.type==="Point")parts.push(`<wpt lat="${g.coordinates[1]}" lon="${g.coordinates[0]}"><name>${xml(name)}</name></wpt>`);
        else if(g.type==="LineString")parts.push(`<trk><name>${xml(name)}</name><trkseg>${g.coordinates.map(v=>p(v,"trkpt")).join("")}</trkseg></trk>`);
        else throw new Error("GPX не хранит площадь и отверстия многоугольника. Для этого слоя выберите KML или GeoJSON");
      } else {
        const geom=g.type==="Polygon"?`<Polygon>${g.coordinates.map((r,i)=>`<${i?"inner":"outer"}BoundaryIs><LinearRing><coordinates>${line(r)}</coordinates></LinearRing></${i?"inner":"outer"}BoundaryIs>`).join("")}</Polygon>`
          :`<${g.type}><coordinates>${g.type==="Point"?g.coordinates.join(","):line(g.coordinates)}</coordinates></${g.type}>`;
        parts.push(`<Placemark><name>${xml(name)}</name>${geom}</Placemark>`);
      }
    };
    fc.features.forEach(f=>emit(f.geometry,f.properties.name));
    return '<?xml version="1.0" encoding="UTF-8"?>'+(format==="gpx"?`<gpx version="1.1" creator="BlackFox" xmlns="http://www.topografix.com/GPX/1/1">${parts.join("")}</gpx>`:`<kml xmlns="http://www.opengis.net/kml/2.2"><Document>${parts.join("")}</Document></kml>`);
  }
};
globalThis.MapGeometry=MapGeometry;
if(typeof module!=="undefined")module.exports=MapGeometry;

const BlackFoxMaps={
  big:(()=>{try{return localStorage.getItem("bf-map-big")==="1";}catch(e){return false;}})(),
  view:(()=>{try{const v=localStorage.getItem("bf-map-view");return ["sat","hybrid"].includes(v)?v:"map";}catch(e){return "map";}})(),routeData:null,
  year:(()=>{try{return localStorage.getItem("bf-map-year")==="2017"?"2017":"2025";}catch(e){return "2025";}})(),
  map:null,root:null,active:false,timer:0,region:"ukraine",mode:"pan",points:[],features:[],dirty:false,revision:"",libs:null,saving:false,
  async call(action,body={}) {
    const result=await api("/api/maps",{action,...body});if(result.ok===false)throw new Error(result.message||result.error);
    if(result.owner&&this.owner!==result.owner){
      if(this.owner){this.features=[];this.points=[];this.dirty=false;this.revision="";
        for(const id of ["personal","draft","route"])this.map?.getSource(id)?.setData(MapGeometry.collection());}
      this.owner=result.owner;
    }
    return result;
  },
  message(text){const el=this.root?.querySelector(".maps-status");if(el)el.textContent=text;},
  async libraries() {
    if(!this.libs)this.libs=(async()=>{
      const script=src=>new Promise((resolve,reject)=>{const s=document.createElement("script");s.src=src;s.onload=resolve;s.onerror=()=>reject(new Error("Не удалось открыть локальную библиотеку карты"));document.head.append(s);});
      await script("/maps/vendor/pmtiles.js"); await script("/maps/style.js?v=5");
      const ml=await import("/maps/vendor/maplibre-gl.js");
      ml.setWorkerUrl(location.origin+"/maps/vendor/maplibre-gl-worker.mjs");
      const protocol=new pmtiles.Protocol();ml.addProtocol("pmtiles",protocol.tile);
      this.protocol=protocol;this.ml=ml;
    })().catch(e=>{this.libs=null;throw e;});
    return this.libs;
  },
  dark(){return document.documentElement.dataset.theme!=="light"&&!document.body.classList.contains("light")&&document.documentElement.getAttribute("data-theme")!=="light";},
  async open(){
    this.active=true;this.root=document.getElementById("mapsRoot");if(!this.root)return;
    if(!this.root.dataset.bound){this.render();this.root.dataset.bound="1";this.bind();this.root.classList.toggle("maps-big",this.big);}
    try {
      await this.libraries();
      const status=await this.call("status");this.renderStatus(status);
      const layers=await this.call("layers");if(!this.dirty)this.setLayers(layers.geojson);
      const ready=status.regions.find(r=>r.id===this.region&&r.ready);
      if(ready&&!this.map)await this.createMap();
      else if(this.map)this.map.resize();
      else this.message("Карта ещё не собрана. Супер-админ может запустить сборку в разделе «Регионы и обновления».");
      if(this.view!=="map")this.satStatus().catch(()=>{});
      this.poll();
    } catch(e){this.message(e.message);}
  },
  leave(){this.active=false;clearTimeout(this.timer);},
  async createMap(){
    if(this.map)this.map.remove();
    // Переходный вход хаба также использует X-BF-Auth; ключ не попадает в URL тайлов.
    const source=new pmtiles.FetchSource(location.origin+"/maps/data/"+this.region+".pmtiles",typeof Auth!=="undefined"?Auth.headers():{});
    this.protocol.add(new pmtiles.PMTiles(source));
    this.map=new this.ml.Map({container:this.root.querySelector(".maps-canvas"),style:blackfoxMapStyle(this.region,this.dark(),this.view,this.year),
      // Тайлы спутника идут через хаб: тот же заголовок входа, что и у остальных запросов.
      transformRequest:url=>url.startsWith(location.origin+"/api/maps/sat/")?{url,headers:typeof Auth!=="undefined"?Auth.headers():{}}:{url},center:[31.2,48.7],zoom:5.3,
      locale:{"NavigationControl.ZoomIn":"Приблизить","NavigationControl.ZoomOut":"Отдалить","NavigationControl.ResetBearing":"Повернуть на север","AttributionControl.ToggleAttribution":"Источники данных"}});
    this.map.addControl(new this.ml.NavigationControl(),"top-right");
    // Размер карты меняется (большой режим, полный экран, поворот планшета) — полотно подстраивается само.
    this.sizeObserver?.disconnect();
    if(typeof ResizeObserver!=="undefined"){this.sizeObserver=new ResizeObserver(()=>this.map?.resize());this.sizeObserver.observe(this.root.querySelector(".maps-stage"));}
    this.map.on("load",()=>{this.installLayers();this.message("Карта готова. Поиск работает по подписям видимых тайлов.");});
    this.map.on("style.load",()=>this.installLayers());
    this.map.on("click",e=>this.mapClick([e.lngLat.lng,e.lngLat.lat]));
    // Карта дорисовала снимки — обновить счётчик сохранённого (не чаще раза в 3 с).
    this.map.on("idle",()=>{if(this.view!=="map"&&this.active&&Date.now()-(this.satAsked||0)>3000)this.satStatus().catch(()=>{});});
    this.map.on("error",e=>{
      // Снимки: сообщаем причину (хаб помнит, что ответил источник), а не общую фразу про карту.
      if(e&&e.sourceId==="sat"){if(this.view!=="map")this.satStatus().catch(()=>{});return;}
      this.message("Не удалось прочитать карту. Проверьте, собран ли регион, и войдите в хаб заново.");
    });
    this.themeObserver?.disconnect();this.themeObserver=new MutationObserver(()=>{
      if(this.map&&this.lastDark!==this.dark()){this.lastDark=this.dark();this.restyle();}
    });this.lastDark=this.dark();this.themeObserver.observe(document.documentElement,{attributes:true,attributeFilter:["data-theme","class"]});
    this.themeObserver.observe(document.body,{attributes:true,attributeFilter:["class","data-theme"]});
  },
  // Полная замена стиля: иначе MapLibre правит его частично, «style.load» не приходит и пропадают слои человека.
  restyle(){this.map?.setStyle(blackfoxMapStyle(this.region,this.dark(),this.view,this.year),{diff:false});},
  setYear(year){this.year=year==="2017"?"2017":"2025";try{localStorage.setItem("bf-map-year",this.year);}catch(e){}this.restyle();this.message("Снимки Sentinel-2 за "+this.year+" год.");},
  setBig(on){
    this.big=!!on;try{localStorage.setItem("bf-map-big",this.big?"1":"0");}catch(e){}
    this.root.classList.toggle("maps-big",this.big);
    for(const b of this.root.querySelectorAll('[data-do="big"]'))b.setAttribute("aria-pressed",String(this.big));
    this.map?.resize();
    if(this.big)this.root.querySelector(".maps-stage")?.scrollIntoView({block:"start",behavior:"smooth"});
  },
  async fullscreen(){
    const stage=this.root.querySelector(".maps-stage");
    if(document.fullscreenElement){await document.exitFullscreen();return;}
    if(!stage||!stage.requestFullscreen)throw new Error("Этот браузер не умеет открывать карту на весь экран. Используйте «Большая карта»");
    await stage.requestFullscreen();
  },
  setView(view){
    this.view=view;try{localStorage.setItem("bf-map-view",view);}catch(e){}
    for(const b of this.root.querySelectorAll("[data-view]"))b.setAttribute("aria-pressed",String(b.dataset.view===view));
    this.root.querySelector(".maps-sat").hidden=view==="map";this.restyle();
    this.message(view==="map"?"Схема: работает без интернета.":"Снимки Sentinel-2 за "+this.year+" год, детали от 10 м. Просмотренные места остаются в хабе и открываются без интернета.");
    if(view!=="map")this.satStatus().catch(e=>this.message(e.message));
  },
  async satStatus(){
    clearTimeout(this.satTimer);this.satAsked=Date.now();
    const s=await this.call("sat_status"),box=this.root.querySelector("[data-sat-info]");
    this.root.querySelector("[data-sat-admin]").hidden=!(typeof Live!=="undefined"&&Live.isSuperAdmin());
    if(s.tiles===undefined)return void(box.textContent=s.last_error?"⚠ Снимки не пришли: "+s.last_error:"");
    const job=s.job&&s.job.state?` · загрузка участка: ${s.job.done} из ${s.job.total}${s.job.state==="running"?"":" ("+({done:"готово",stopped:"остановлена",full:"место под снимки кончилось",error:"сервер снимков не отвечает"}[s.job.state]||s.job.state)+")"}`:"";
    const problem=s.last_error?` · ⚠ Снимки не пришли: ${s.last_error}`:"";
    box.textContent=`Сохранено снимков: ${s.tiles} (${(s.bytes/1048576).toFixed(1)} МБ)${job}${s.online?"":" · загрузка из интернета выключена"}${problem}`;
    this.root.querySelector("[data-sat-online]").checked=s.online;
    if(s.job&&s.job.state==="running")this.satTimer=setTimeout(()=>{if(this.active&&this.view!=="map")this.satStatus().catch(()=>{});},2000);
  },
  installLayers(){
    if(!this.map||this.map.getSource("personal"))return;
    for(const id of ["personal","draft","route"]){
      this.map.addSource(id,{type:"geojson",data:MapGeometry.collection(id==="personal"?this.features:[])});
      const color=id==="personal"?"#de774d":id==="route"?"#358fe5":"#a957dc";
      this.map.addLayer({id:id+"-fill",type:"fill",source:id,filter:["==",["geometry-type"],"Polygon"],paint:{"fill-color":color,"fill-opacity":.22}});
      this.map.addLayer({id:id+"-line",type:"line",source:id,filter:["!=",["geometry-type"],"Point"],paint:{"line-color":color,"line-width":4}});
      this.map.addLayer({id:id+"-point",type:"circle",source:id,filter:["==",["geometry-type"],"Point"],paint:{"circle-color":color,"circle-radius":7,"circle-stroke-color":"#fff","circle-stroke-width":2}});
    }
    if(this.routeData)this.map.getSource("route").setData(this.routeData);this.updateDraft();this.applyVisibility();
  },
  render(){
    this.root.innerHTML=`<div class="maps-toolbar"><label>Регион <select data-region aria-label="Регион"><option value="ukraine">Украина</option></select></label><input type="search" data-search placeholder="Найти название на видимой карте" aria-label="Поиск по видимым данным"><button data-do="search">Найти</button></div>
      <p class="maps-note">Поиск по подписям загруженных видимых тайлов. Приблизьте или переместите карту, чтобы искать в другом месте.</p><div class="maps-results"></div>
      <div class="maps-toolbar" role="toolbar" aria-label="Инструменты карты">${[["pan","✋ Обзор"],["measure","📏 Линейка"],["area","▱ Площадь"],["point","📍 Точка"],["line","〰 Линия"],["route","↝ Маршрут"]].map(([m,t])=>`<button data-mode="${m}" aria-pressed="${m==="pan"}">${t}</button>`).join("")}
      <select data-profile aria-label="Способ движения"><option value="car">Авто</option><option value="foot">Пешком</option><option value="bike">Велосипед</option></select>
      <button data-do="finish">Завершить</button><button data-do="undo">Убрать последнюю точку</button><button data-do="reset">Сбросить измерение</button></div>
      <div class="maps-sat"${this.view==="map"?" hidden":""}><div class="maps-toolbar"><label>Снимки за <select data-sat-year aria-label="Год снимков"><option value="2025"${this.year==="2025"?" selected":""}>2025 — свежие (только некоммерчески)</option><option value="2017"${this.year==="2017"?" selected":""}>2017 — открытая лицензия</option></select></label></div><p class="maps-note" data-sat-info></p><div class="maps-toolbar" data-sat-admin hidden><button data-do="sat_download" title="Загрузить снимки видимого участка, чтобы они открывались без интернета">⬇ Сохранить этот участок</button><button data-do="sat_cancel">Остановить загрузку</button><label><input type="checkbox" data-sat-online checked> Брать новые снимки из интернета</label></div></div>
      <div class="maps-status" role="status" aria-live="polite"></div><div class="maps-stage"><div class="maps-canvas" aria-label="Карта"></div>
        <div class="maps-overlay" role="group" aria-label="Вид и размер карты">${[["map","🗺 Схема"],["sat","🛰 Спутник"],["hybrid","🛰 Спутник с дорогами"]].map(([v,t])=>`<button type="button" data-view="${v}" aria-pressed="${v===this.view}">${t}</button>`).join("")}
        <button type="button" data-do="big" aria-pressed="${this.big}" title="Сделать карту выше, страница прокручивается">⤢ Большая карта</button><button type="button" data-do="full" title="Карта на весь экран (Esc — выйти)">⛶ На весь экран</button></div></div>
      <div class="maps-layers">${[["personal","Мои слои"],["draft","Измерение"],["route","Маршрут"]].map(([id,t])=>`<label><input type="checkbox" data-layer="${id}" checked>${t}</label>`).join("")}</div>
      <div class="maps-toolbar"><label>Импорт <input type="file" data-import accept=".gpx,.kml,.geojson,.json"></label><select data-format aria-label="Формат экспорта"><option value="geojson">GeoJSON</option><option value="kml">KML</option><option value="gpx">GPX</option></select><button data-do="export">Экспорт моих слоёв</button><button data-do="save">Сохранить слои</button><button data-do="remove">Удалить последний объект</button><button data-do="clear">Очистить мои слои</button></div>
      <details data-admin hidden><summary>Регионы и обновления</summary><p class="maps-note">Сборка требует до 8 ГБ свободной памяти сверх запаса хаба. В режиме «Игра» запрещена. Обновления по расписанию выключены до разрешения владельца.</p>
      <div class="maps-toolbar"><select data-add-region aria-label="Добавить регион"></select><button data-do="add">Добавить регион</button><button data-do="build">Собрать локальную выгрузку</button><button data-do="update">Обновить и собрать</button><button data-do="cancel">Остановить сборку</button><button data-do="routing_start">Запустить маршруты</button></div>
      <div class="maps-toolbar"><label><input type="checkbox" data-auto> Автообновление</label><label>Каждые <input type="number" min="1" max="90" value="7" data-days> дней</label><button data-do="schedule">Применить расписание</button></div><pre class="maps-log"></pre></details>`;
  },
  renderStatus(status){
    const select=this.root.querySelector("[data-region]"),previous=select.value||this.region;
    select.replaceChildren(...status.regions.map(r=>{const o=document.createElement("option");o.value=r.id;o.textContent=r.title+(r.ready?" · "+r.date:" · не собрана");return o;}));select.value=previous;
    const admin=typeof Live!=="undefined"&&Live.isSuperAdmin();this.root.querySelector("[data-admin]").hidden=!admin;
    const available=this.root.querySelector("[data-add-region]");if(!available.options.length)for(const r of status.available){const o=document.createElement("option");o.value=r.id;o.textContent=r.title;available.append(o);}
    if(!this.scheduleEdited){this.root.querySelector("[data-auto]").checked=status.schedule.enabled;this.root.querySelector("[data-days]").value=status.schedule.days;}
    this.root.querySelector(".maps-log").textContent=(status.job.stage||"")+(status.job.progress?" · "+status.job.progress+"%":"")+"\n"+(status.job.log||[]).join("\n");
    this.readyRegions=status.regions.filter(r=>r.ready).map(r=>r.id);
  },
  async poll(){
    clearTimeout(this.timer);if(!this.active||document.hidden)return;
    try{const status=await this.call("status");this.renderStatus(status);if(!this.map&&this.readyRegions.includes(this.region))await this.createMap();
      if(!this.dirty&&!this.saving){const r=await this.call("layers");if(!this.dirty&&!this.saving&&JSON.stringify(r.geojson)!==this.revision)this.setLayers(r.geojson);}
    }catch(e){this.message(e.message);}
    if(this.active)this.timer=setTimeout(()=>this.poll(),5000);
  },
  setLayers(fc){const value=MapGeometry.validate(fc);this.features=value.features;this.revision=JSON.stringify(value);this.map?.getSource("personal")?.setData(value);},
  async save(){this.saving=true;try{const snapshot=JSON.stringify(MapGeometry.collection(this.features));const r=await this.call("save",{geojson:JSON.parse(snapshot)});
    if(JSON.stringify(MapGeometry.collection(this.features))===snapshot){this.setLayers(r.geojson);this.dirty=false;}this.message("Личные слои сохранены в хабе");}finally{this.saving=false;}},
  changed(){this.dirty=true;this.map?.getSource("personal")?.setData(MapGeometry.collection(this.features));this.message("Есть несохранённые изменения слоёв");},
  updateDraft(){let fs=this.points.map(p=>MapGeometry.feature("Point",p));if(this.points.length>1)fs.push(MapGeometry.feature("LineString",this.points));
    if(this.mode==="area"&&this.points.length>2)fs.push(MapGeometry.feature("Polygon",[[...this.points,this.points[0]]]));this.map?.getSource("draft")?.setData(MapGeometry.collection(fs));},
  async mapClick(p){
    if(this.mode==="pan")return;if(this.points.length>=20000)return this.message("Достигнут предел: 20000 точек");
    if(this.mode==="point"){this.features.push(MapGeometry.feature("Point",p,"Точка"));this.changed();return;}
    this.points.push(p);this.updateDraft();
    if(this.points.length>1){const m=MapGeometry.measure(this.points);this.message(this.mode==="area"?`Площадь: ${(m.area_m2/1e6).toFixed(3)} км² · периметр: ${((m.distance_m+MapGeometry.measure([this.points.at(-1),this.points[0]]).distance_m)/1000).toFixed(3)} км`:`Длина: ${(m.distance_m/1000).toFixed(3)} км`);}
    if(this.mode==="route"&&this.points.length===2)try {
      const result=await this.call("route",{from:this.points[0],to:this.points[1],profile:this.root.querySelector("[data-profile]").value});
      this.routeData=result.geojson;this.map.getSource("route").setData(result.geojson);this.message(`Маршрут: ${(result.distance_m/1000).toFixed(2)} км · ${Math.ceil(result.time_ms/60000)} мин`);this.points=[];this.updateDraft();
    }catch(e){this.points=[];this.updateDraft();this.message(e.message);}
  },
  visibleSearch(){
    const q=this.root.querySelector("[data-search]").value.trim().toLocaleLowerCase();const box=this.root.querySelector(".maps-results");box.replaceChildren();if(!q||!this.map)return;
    const found=new Set();for(const f of this.map.queryRenderedFeatures({layers:["places","street-names","poi"]})) {
      const name=String(f.properties["name:uk"]||f.properties["name:ru"]||f.properties.name||"");if(!name.toLocaleLowerCase().includes(q)||found.has(name))continue;found.add(name);
      const g=f.geometry,p=g.type==="Point"?g.coordinates:g.type==="LineString"?g.coordinates[Math.floor(g.coordinates.length/2)]:null;if(!p)continue;
      const button=document.createElement("button");button.textContent=name;button.onclick=()=>this.map.flyTo({center:p,zoom:Math.max(14,this.map.getZoom())});box.append(button);if(found.size>=30)break;
    }if(!box.children.length)this.message("В видимых подписях совпадений нет. Переместите или приблизьте карту.");
  },
  applyVisibility(){for(const el of this.root.querySelectorAll("[data-layer]"))for(const suffix of ["fill","line","point"]){const id=el.dataset.layer+"-"+suffix;if(this.map?.getLayer(id))this.map.setLayoutProperty(id,"visibility",el.checked?"visible":"none");}},
  bind(){
    this.root.addEventListener("click",async e=>{
      const button=e.target.closest("button");if(!button)return;
      try {
        if(button.dataset.view)return this.setView(button.dataset.view);
        if(button.dataset.mode){this.mode=button.dataset.mode;this.points=[];this.updateDraft();for(const b of this.root.querySelectorAll("[data-mode]"))b.setAttribute("aria-pressed",String(b===button));this.message(this.mode==="route"?"Укажите начало и конец маршрута. Если сервис выключен, супер-админ запускает его в разделе ниже.":"Нажимайте на карту. Кнопка «Завершить» сохраняет линию или площадь в мои слои.");return;}
        const action=button.dataset.do;if(!action)return;
        if(action==="search")this.visibleSearch();
        else if(action==="big")this.setBig(!this.big);
        else if(action==="full")await this.fullscreen();
        else if(action==="sat_download"){
          if(!this.map)throw new Error("Карта ещё не открыта");
          const b=this.map.getBounds(),zoom=Math.min(14,Math.max(7,Math.floor(this.map.getZoom())+3));
          await this.call(action,{bounds:[b.getWest(),b.getSouth(),b.getEast(),b.getNorth()],zoom,year:this.year});await this.satStatus();
        }else if(action==="sat_cancel"){await this.call(action);await this.satStatus();}
        else if(action==="save")await this.save();
        else if(action==="reset"){this.points=[];this.updateDraft();this.message("Измерение сброшено");}
        else if(action==="undo"){this.points.pop();this.updateDraft();}
        else if(action==="finish"){
          if(this.mode==="line"||this.mode==="measure"){if(this.points.length<2)throw new Error("Отметьте хотя бы две точки");this.features.push(MapGeometry.feature("LineString",this.points.slice(),"Линия"));}
          else if(this.mode==="area"){if(this.points.length<3)throw new Error("Отметьте хотя бы три точки");this.features.push(MapGeometry.feature("Polygon",[[...this.points,this.points[0]]],"Площадь"));}
          else return;this.points=[];this.updateDraft();this.changed();
        }else if(action==="remove"){this.features.pop();this.changed();}
        else if(action==="clear"){if(!window.confirm("Очистить все ваши объекты? Изменение сохранится после кнопки «Сохранить слои»."))return;this.features=[];this.changed();}
        else if(action==="export"){
          const format=this.root.querySelector("[data-format]").value,text=MapGeometry.export(MapGeometry.collection(this.features),format);
          const url=URL.createObjectURL(new Blob([text],{type:format==="geojson"?"application/geo+json":"application/xml"}));const a=document.createElement("a");a.href=url;a.download="мои-слои."+format;a.click();setTimeout(()=>URL.revokeObjectURL(url),1000);
        }else{
          const body=action==="schedule"?{enabled:this.root.querySelector("[data-auto]").checked,days:Number(this.root.querySelector("[data-days]").value)}:{id:action==="add"?this.root.querySelector("[data-add-region]").value:this.region};
          if(action==="update"&&!window.confirm("Скачать свежую выгрузку Geofabrik и пересобрать карту? Это большой файл и длительная работа."))return;
          await this.call(action,body);this.scheduleEdited=false;this.message(action==="routing_start"?"Маршруты запускаются. При первом запуске строится граф; ход доступен во вкладке «Программы и приложения».":"Задание принято");await this.poll();
        }
      }catch(err){this.message(err.message);}
    });
    this.root.addEventListener("change",async e=>{
      try{
        if(e.target.matches("[data-region]")){this.region=e.target.value;if(!this.readyRegions.includes(this.region)){this.map?.remove();this.map=null;this.message("Карта выбранного региона ещё не собрана");}else await this.createMap();}
        if(e.target.matches("[data-auto],[data-days]"))this.scheduleEdited=true;
        if(e.target.matches("[data-layer]"))this.applyVisibility();
        if(e.target.matches("[data-sat-year]"))this.setYear(e.target.value);
        if(e.target.matches("[data-sat-online]")){await this.call("sat_online",{online:e.target.checked});await this.satStatus();}
        if(e.target.matches("[data-import]")){const file=e.target.files[0];if(!file)return;if(file.size>2*1024*1024)throw new Error("Файл больше 2 МБ");const fc=MapGeometry.parse(await file.text(),file.name.split(".").pop().toLowerCase());this.features=MapGeometry.validate(MapGeometry.collection([...this.features,...fc.features])).features;this.changed();e.target.value="";}
      }catch(err){this.message(err.message);}
    });
    this.root.querySelector("[data-search]").addEventListener("keydown",e=>{if(e.key==="Enter")this.visibleSearch();});
  }
};
globalThis.BlackFoxMaps=BlackFoxMaps;

function installMapsTab(){
  if(typeof UI==="undefined"||!UI.showTab)return;
  const anchor=document.querySelector('.tab[data-tab="live"]'),view=document.getElementById("view-live");if(!anchor||!view||document.getElementById("view-maps"))return;
  const button=document.createElement("button");button.type="button";button.className="tab";button.dataset.tab="maps";button.textContent="🗺 Карты";button.addEventListener("click",()=>UI.showTab("maps"));anchor.after(button);
  const section=document.createElement("section");section.id="view-maps";section.className="view";section.innerHTML='<div class="maps-page" id="mapsRoot"></div>';view.after(section);
  if(typeof Shell!=="undefined"&&Shell.TITLES)Shell.TITLES.maps=["Карты","офлайн · мои слои · измерения · маршруты"];
  const previous=UI.showTab.bind(UI);UI.showTab=function(name,silent){if(this.tab==="maps"&&name!=="maps")BlackFoxMaps.leave();const result=previous(name,silent);if(name==="maps")BlackFoxMaps.open();return result;};
  document.addEventListener("visibilitychange",()=>{if(document.hidden)clearTimeout(BlackFoxMaps.timer);else if(BlackFoxMaps.active)BlackFoxMaps.poll();});
  if(location.hash==="#maps")UI.showTab("maps",true);
}
if(typeof document!=="undefined"){
  if(document.readyState==="loading")document.addEventListener("DOMContentLoaded",installMapsTab);else installMapsTab();
}
