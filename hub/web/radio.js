"use strict";
const RadioPlot={
  escape(value){return String(value??"").replace(/[&<>"']/g,c=>({"&":"&amp;","<":"&lt;",">":"&gt;",'"':"&quot;","'":"&#39;"}[c]));},
  range(start,stop,step,seconds){
    const r={start_hz:Number(start)*1e6,stop_hz:Number(stop)*1e6,step_hz:Number(step)*1000,seconds:Number(seconds)};
    if(Object.values(r).some(v=>!Number.isFinite(v))||r.start_hz<24e6||r.stop_hz>1766e6||r.stop_hz<=r.start_hz||
      r.stop_hz-r.start_hz>100e6||r.step_hz<1000||r.step_hz>1e6||Math.ceil((r.stop_hz-r.start_hz)/r.step_hz)>4096||r.seconds<1||r.seconds>600)
      throw new Error("Обзор: 24–1766 МГц, ширина до 100 МГц, шаг 1–1000 кГц, до 4096 отсчётов и 1–600 секунд");
    return r;
  },
  spectrum(canvas,result){
    const ctx=canvas.getContext("2d"),w=canvas.width,h=canvas.height,values=result.spectrum_db||[];
    ctx.clearRect(0,0,w,h);if(!values.length)return;
    const low=Math.min(...values)-5,high=Math.max(...values)+5;
    ctx.strokeStyle="#61d9c8";ctx.lineWidth=2;ctx.beginPath();
    values.forEach((v,i)=>{const x=40+i*(w-50)/Math.max(1,values.length-1),y=15+(high-v)/(high-low)*(h-45);i?ctx.lineTo(x,y):ctx.moveTo(x,y);});ctx.stroke();
    ctx.fillStyle="#fff";ctx.font="14px sans-serif";ctx.fillText(`${low.toFixed(0)}…${high.toFixed(0)} дБ`,5,15);
    const f=result.frequencies_hz||[];ctx.fillText(`${((f[0]||0)/1e6).toFixed(3)} — ${((f.at(-1)||0)/1e6).toFixed(3)} МГц`,40,h-8);
  },
  waterfall(canvas,result){
    const ctx=canvas.getContext("2d"),rows=result.waterfall||[],w=canvas.width,h=canvas.height;
    ctx.clearRect(0,0,w,h);if(!rows.length)return;
    const noise=result.noise_db||-80;
    rows.forEach((row,y)=>(row.db||[]).forEach((v,x)=>{if(v===null)return;const n=Math.max(0,Math.min(1,(v-noise+10)/40));ctx.fillStyle=`rgb(${Math.round(n*255)},${Math.round(n*180)},${Math.round((1-n)*180)})`;ctx.fillRect(x*w/row.db.length,y*h/rows.length,Math.ceil(w/row.db.length),Math.ceil(h/rows.length));}));
  }
};
if(typeof module!=="undefined")module.exports=RadioPlot;

const BlackFoxRadio={
  root:null,active:false,timer:0,mapTimer:0,inflight:false,scanId:"",plotted:"",owner:"",signature:"",jobs:[],opened:false,
  super(){return typeof Live!=="undefined"?Live.isSuperAdmin():typeof Auth!=="undefined"&&(Auth.role==="super_admin"||Auth.role==="dev_admin");},
  async call(action,body={}){
    const result=await api("/api/radio",{action,...body});
    if(result.ok===false||result.error)throw new Error(result.message||result.error||"Радио не ответило");
    if(result.owner&&this.owner!==result.owner){
      this.owner=result.owner;this.scanId="";this.plotted="";this.jobs=[];
      globalThis.BlackFoxMaps?.map?.getSource("radio")?.setData({type:"FeatureCollection",features:[]});
    }return result;
  },
  message(text){const el=this.root?.querySelector(".radio-status");if(el)el.textContent=text;},
  render(){
    const controls=this.super();this.root.innerHTML=`<h2>📻 Радио</h2>
      <p>SDR — USB-приёмник, который показывает и обрабатывает радиосигналы на компьютере. Здесь используется только приём.</p>
      <p class="radio-status" role="status">Ищу приёмники…</p>
      <section><h3>Приёмники</h3><button data-radio="refresh">Обновить приёмники</button><div class="radio-receivers"></div>
        <label>Выбранный приёмник<select data-receiver aria-label="Приёмник"></select></label>
        <small>Один приёмник обслуживает одну программу. Старый агент без поля SDR показывает «неизвестно».</small></section>
      ${controls?`<section><h3>Обзор диапазона</h3>
        <label>Начало, МГц<input data-start type="number" min="24" max="1766" value="88"></label>
        <label>Конец, МГц<input data-stop type="number" min="24" max="1766" value="108"></label>
        <label>Шаг, кГц<input data-step type="number" min="1" max="1000" value="100"></label>
        <label>Время, с<input data-seconds type="number" min="1" max="600" value="10"></label>
        <button data-radio="scan">Начать обзор</button><button data-radio="match">Сопоставить с РадиоПульсом</button>
        <p>Спектр показывает мощность по частотам. Водопад добавляет время: каждая строка — новый проход обзора. Яркое пятно означает сильный сигнал.</p>
        <canvas class="radio-spectrum" width="1000" height="240" aria-label="Спектр диапазона"></canvas>
        <canvas class="radio-waterfall" width="1000" height="240" aria-label="Водопад обзора"></canvas><p class="radio-peaks"></p></section>
        <section><h3>Датчики и движение</h3><p>rtl_433 переводит сообщения совместимых погодных станций и датчиков 433 МГц в понятные записи.</p>
        <button data-radio="start" data-program="rtl_433">Принимать датчики 433 МГц</button>
        <button data-radio="start" data-program="readsb">Принимать самолёты</button>
        <button data-radio="start" data-program="ais-catcher">Принимать суда</button><div class="radio-jobs"></div></section>`:""}
      <section><h3>Последние события датчиков</h3><pre class="radio-events">Событий пока нет</pre>
        <button data-radio="map">Самолёты и суда на карте</button><small>Позиции ваших потоков обновляются на карте раз в 5 секунд и исчезают при остановке или устаревании.</small></section>
      ${controls?`<section><h3>OpenWebRX+ — водопад и звук</h3><p>Веб-приёмник работает в Мастерской. Для RTL-SDR хоста хаб запускает rtl_tcp, для узла нужен его приёмный поток в Tailscale.</p>
        <label>Поток узла (для хоста не нужен)<input data-endpoint placeholder="tcp://100.x.x.x:1234"></label>
        <button data-radio="openwebrx_install">Установить радио в Мастерской</button><button data-radio="openwebrx_start">Открыть OpenWebRX+</button>
        <button data-radio="openwebrx_stop">Остановить OpenWebRX+</button><div class="radio-web"></div>
        <small>OpenWebRX+: AGPL-3.0-only. Ключ репозитория проверяется до установки. HackRF через общий SoapyRemote здесь отключён, потому что этот сервер допускает передачу.</small></section>
        <section><h3>Программы радио</h3><div class="radio-programs"></div><p>Программы ставятся в отдельные папки без изменения PATH. Пустая SHA256 означает, что куратор ещё не проверил релиз: установка будет запрещена.</p></section>`:""}`;
    this.root.addEventListener("click",e=>{const button=e.target.closest("[data-radio]");if(button)this.action(button);});
  },
  async action(button){
    const action=button.dataset.radio;button.disabled=true;
    try{
      if(action==="refresh")return await this.poll();
      if(action==="map")return typeof UI!=="undefined"&&UI.showTab("maps");
      const receiver=this.root.querySelector("[data-receiver]").value;
      if(action==="scan"){
        const range=RadioPlot.range(...["start","stop","step","seconds"].map(k=>this.root.querySelector(`[data-${k}]`).value));
        const r=await this.call("scan",{receiver,range});this.scanId=r.scan.id;this.plotted="";this.message("Обзор начался. Дождитесь окончания выбранного времени.");
      }else if(action==="match"){
        if(!this.scanId)throw new Error("Сначала выполните обзор диапазона");
        const r=await this.call("match_radiopulse",{scan_id:this.scanId});this.message(`${r.note}. Совпадений: ${r.matches.length}; записей: ${r.records}`);
      }else if(action==="start"){
        await this.call("start",{receiver,program:button.dataset.program});this.message("Приём запущен на 10 минут. Его можно остановить раньше.");
      }else if(action==="stop")await this.call("stop",{id:button.dataset.id});
      else if(action==="install"){
        await this.call("install",{program:button.dataset.program});this.message("Началась проверяемая установка программы");
      }else if(action.startsWith("openwebrx_")){
        const r=await this.call(action,{receiver,endpoint:this.root.querySelector("[data-endpoint]").value});
        this.opened=action==="openwebrx_start";this.message(action==="openwebrx_install"?"Набор радио устанавливается отдельно от базовой Мастерской":"Запрос веб-приёмнику выполнен");
        if(!this.opened)this.root.querySelector(".radio-web").replaceChildren();
      }
      await this.poll();
    }catch(e){this.message(e.message);}finally{button.disabled=false;}
  },
  async poll(){
    clearTimeout(this.timer);if(!this.active||this.inflight||document.hidden)return;this.inflight=true;
    try{
      const [r,status,events]=await Promise.all([this.call("receivers"),this.call("status"),this.call("events_433",{limit:50})]);
      if(!this.active)return;
      const esc=RadioPlot.escape,rows=r.sources.flatMap(s=>s.receivers),sig=JSON.stringify(r.sources);
      if(sig!==this.signature){
        const select=this.root.querySelector("[data-receiver]"),previous=select.value;
        this.root.querySelector(".radio-receivers").innerHTML=r.sources.map(s=>`<p><b>${esc(s.source==="host"?"Хост хаба":s.source.replace("node:","Узел "))}</b>: ${esc(s.note)} ${s.receivers.map(v=>`${esc(v.family)} · ${v.busy?"занят: "+esc(v.program):"свободен"}`).join("; ")}</p>`).join("");
        select.innerHTML=rows.map(v=>`<option value="${esc(v.id)}">${esc(v.family)} · ${esc(v.source==="host"?"Хост хаба":v.source.replace("node:","Узел "))} · ${v.busy?"занят":"свободен"}</option>`).join("");
        if(rows.some(v=>v.id===previous))select.value=previous;
        this.signature=sig;if(!rows.length)this.message("SDR-приёмник не подключён. Обзор станет доступен после подключения и установки драйвера.");
      }
      this.jobs=status.jobs;
      const jobs=this.root.querySelector(".radio-jobs");if(jobs)jobs.innerHTML=status.jobs.map(j=>`<p>${esc(j.program)}: ${esc({ready:"Приём идёт",done:"Завершено",error:"Ошибка",stopped:"Остановлено"}[j.state]||j.state)} ${esc(j.error)} ${j.state==="ready"?`<button data-radio="stop" data-id="${esc(j.id)}">Остановить</button>`:""}</p>`).join("");
      this.root.querySelector(".radio-events").textContent=events.events.length?events.events.map(v=>JSON.stringify(v,null,2)).join("\n"):"Событий пока нет";
      const scan=status.jobs.find(j=>j.id===this.scanId);
      if(scan?.state==="done"&&this.plotted!==scan.id){const result=await this.call("active",{scan_id:scan.id});RadioPlot.spectrum(this.root.querySelector(".radio-spectrum"),result);RadioPlot.waterfall(this.root.querySelector(".radio-waterfall"),result);this.root.querySelector(".radio-peaks").textContent="Активные частоты: "+(result.active.map(v=>(v.hz/1e6).toFixed(4)+" МГц").join(", ")||"выше порога не найдены");this.plotted=scan.id;}
      if(this.super()){
        const catalog=await this.call("catalog");
        this.root.querySelector(".radio-programs").innerHTML=catalog.programs.map(p=>`<p><b>${esc(p.title)}</b> · ${esc(p.license)} · ${p.installed?"установлена":"не установлена"}<br>${esc(p.about)} <button data-radio="install" data-program="${esc(p.id)}">Установить</button> ${esc(p.installation.error||"")}</p>`).join("");
        if(this.opened){const web=await this.call("openwebrx_status");const box=this.root.querySelector(".radio-web");if(web.app.state==="ready"&&!box.querySelector("iframe")){const frame=document.createElement("iframe");frame.title="OpenWebRX+ — приём радио";frame.src="/x/openwebrx/";frame.sandbox="allow-scripts allow-same-origin allow-forms";frame.referrerPolicy="no-referrer";box.replaceChildren(frame);}else if(web.app.state!=="ready"){box.textContent=web.app.error||"Приёмник запускается…";}}
      }
    }catch(e){this.message(e.message);}finally{this.inflight=false;if(this.active)this.timer=setTimeout(()=>this.poll(),3000);}
  },
  async open(){this.active=true;this.root=document.getElementById("radioRoot");if(!this.root)return;const role=String(this.super());if(!this.root.dataset.bound||this.root.dataset.role!==role){this.render();this.root.dataset.bound="1";this.root.dataset.role=role;this.signature="";}await this.poll();},
  leave(){this.active=false;clearTimeout(this.timer);this.root?.querySelector(".radio-web")?.replaceChildren();this.opened=false;},
  async mapPoll(){
    clearTimeout(this.mapTimer);const maps=globalThis.BlackFoxMaps;
    if(typeof UI==="undefined"||UI.tab!=="maps"||document.hidden)return;
    try{if(maps?.map?.isStyleLoaded()){
      const r=await this.call("traffic",{kind:"all"}),map=maps.map;
      if(!maps.owner||maps.owner===r.owner){
        if(!map.getSource("radio")){map.addSource("radio",{type:"geojson",data:r.geojson});map.addLayer({id:"radio-positions",type:"circle",source:"radio",paint:{"circle-radius":6,"circle-color":["match",["get","kind"],"aircraft","#61d9c8","#f6a24b"],"circle-stroke-width":1,"circle-stroke-color":"#111"}});}
        else map.getSource("radio").setData(r.geojson);
      }else map.getSource("radio")?.setData({type:"FeatureCollection",features:[]});
    }}catch(e){maps?.map?.getSource("radio")?.setData({type:"FeatureCollection",features:[]});}
    if(UI.tab==="maps")this.mapTimer=setTimeout(()=>this.mapPoll(),5000);
  }
};
globalThis.BlackFoxRadio=BlackFoxRadio;
function installRadioTab(){
  if(typeof UI==="undefined"||!UI.showTab)return;
  const anchor=document.querySelector('.tab[data-tab="live"]'),view=document.getElementById("view-live");if(!anchor||!view||document.getElementById("view-radio"))return;
  const button=document.createElement("button");button.type="button";button.className="tab";button.dataset.tab="radio";button.textContent="📻 Радио";button.addEventListener("click",()=>UI.showTab("radio"));anchor.after(button);
  const section=document.createElement("section");section.id="view-radio";section.className="view";section.innerHTML='<div class="radio-page" id="radioRoot"></div>';view.after(section);
  if(typeof Shell!=="undefined"&&Shell.TITLES)Shell.TITLES.radio=["Радио","приёмники · обзор · датчики · самолёты и суда"];
  const previous=UI.showTab.bind(UI);UI.showTab=function(name,silent){if(this.tab==="radio"&&name!=="radio")BlackFoxRadio.leave();clearTimeout(BlackFoxRadio.mapTimer);const result=previous(name,silent);if(name==="radio")BlackFoxRadio.open();if(name==="maps")BlackFoxRadio.mapPoll();return result;};
  document.addEventListener("visibilitychange",()=>{if(document.hidden){clearTimeout(BlackFoxRadio.timer);clearTimeout(BlackFoxRadio.mapTimer);}else{if(BlackFoxRadio.active)BlackFoxRadio.poll();BlackFoxRadio.mapPoll();}});
  if(location.hash==="#radio")UI.showTab("radio",true);
}
if(typeof document!=="undefined"){if(document.readyState==="loading")document.addEventListener("DOMContentLoaded",installRadioTab);else installRadioTab();}
