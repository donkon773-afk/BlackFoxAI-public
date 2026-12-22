"use strict";
// Все результаты программ — недоверенный текст. Вывод только через textContent.
const NetView = {
  ports(text) {
    const values = text.split(",").map(v => Number(v.trim()));
    if (!values.length || values.length > 1024 || values.some(v => !Number.isInteger(v) || v < 1 || v > 65535))
      throw new Error("Введите от 1 до 1024 портов через запятую: например 22,80,443");
    return [...new Set(values)];
  },
  range(text) {
    const m = /^(\d+)\.(\d+)\.(\d+)\.(\d+)(?:\/(\d+))?$/.exec(text.trim());
    if (!m || m.slice(1,5).some(v => Number(v) > 255) || Number(m[5] ?? 32) > 32)
      throw new Error("Введите IPv4-сеть, например 192.168.1.0/24");
    const prefix = Number(m[5] ?? 32);
    if (prefix < 24) throw new Error("Разрешено не больше 256 адресов: сеть /24 или уже");
    const n = m.slice(1,5).reduce((v, p) => (v * 256 + Number(p)) >>> 0, 0);
    const mask = prefix === 0 ? 0 : (0xffffffff << (32-prefix)) >>> 0;
    const base = (n & mask) >>> 0;
    return [24,16,8,0].map(s => (base >>> s) & 255).join(".") + "/" + prefix;
  },
  table(root, title, columns, rows) {
    const heading = document.createElement("h3");heading.textContent = title;root.appendChild(heading);
    const table = document.createElement("table"), head = document.createElement("tr");
    for (const [, title] of columns) { const th = document.createElement("th");th.textContent = title;head.appendChild(th); }
    const thead = document.createElement("thead");thead.appendChild(head);table.appendChild(thead);
    const tbody = document.createElement("tbody");
    for (const row of rows || []) {
      const tr = document.createElement("tr");
      for (const [key] of columns) { const td = document.createElement("td");td.textContent = row[key] ?? "нет данных";tr.appendChild(td); }
      tbody.appendChild(tr);
    }
    table.appendChild(tbody);const scroll = document.createElement("div");scroll.className = "net-scroll";scroll.appendChild(table);root.appendChild(scroll);
    if (!rows?.length) { const p = document.createElement("p");p.textContent = "Записей нет";root.appendChild(p); }
  },
  result(root, result) {
    root.replaceChildren();
    const text = value => { const p = document.createElement("p");p.textContent = value;root.appendChild(p); };
    if (result.job) {
      if (result.job.result) return this.result(root, result.job.result);
      text(result.job.error || "Задание ещё выполняется. Нажмите «Показать» позже.");return;
    }
    if (result.trace) { const box=document.createElement("section");root.appendChild(box);this.result(box,result.trace); }
    if (result.speed) { const box=document.createElement("section");root.appendChild(box);this.result(box,result.speed); }
    if (result.summary) { const box=document.createElement("section");root.appendChild(box);this.result(box,result.summary); }
    if (result.summaries) for (const summary of result.summaries) { const box=document.createElement("section");root.appendChild(box);this.result(box,summary); }
    if (result.explanation) for (const value of result.explanation) text(value);
    if (result.errors) for (const [name,error] of Object.entries(result.errors)) text(({trace:"Маршрут",speed:"Скорость",summary:"Сводка пакетов"}[name]||"Диагностика")+": "+error);
    if (result.hops) {
      text("Маршрут до " + result.target + " · " + result.method);
      this.table(root,"Переходы маршрута",[["hop","Хоп"],["address","Адрес"],["loss_pct","Потери, %"],["rtt_ms","Задержка, мс"],["jitter_ms","Джиттер, мс"]],result.hops);
      if(result.ping) text("Ответ цели: " + (result.ping.rtt_ms ?? "нет ответа") + " мс; потери " + result.ping.loss_pct + "%");
    }
    if (result.up_mbps !== undefined) text(`Хаб → узел: ${result.up_mbps} Мбит/с · узел → хаб: ${result.down_mbps} Мбит/с · RTT: ${result.rtt_ms} мс`);
    if (result.protocols) {
      text(`Пакетов: ${result.packets}; байт: ${result.bytes}${result.limited ? " · достигнут предел разбора" : ""}`);
      for(const [key,title] of [["protocols","Протоколы"],["peers","Кто с кем общается"],["dns","Запросы DNS"],["tcp_errors","Замечания TCP"]])
        this.table(root,title,[["name","Название"],["packets","Пакетов"]],result[key]);
    }
    if (result.open) { this.table(root,"Открытые TCP-порты",[["address","Адрес"],["port","Порт"]],result.open);text(`Проверено ${result.checked} из ${result.total}${result.partial ? "; обзор неполный" : ""}`); }
    if (result.id) text("Номер результата: " + result.id);
    if (result.note) text(result.note);
  }
};
if(typeof module!=="undefined")module.exports=NetView;

const BlackFoxNet = {
  active:false, root:null, timer:0, inflight:false, job:"", owner:"", generation:0,
  super(){return typeof Live!=="undefined" ? Live.isSuperAdmin() : typeof Auth!=="undefined" && ["super_admin","dev_admin"].includes(Auth.role);},
  async call(action, body={}) {
    const payload={action,...body};let r;
    try {r=await api("/api/net",payload,{noStepup:true});}
    catch(e) {
      if(e?.error!=="stepup_required"&&e?.message!=="stepup_required")throw e;
      if(typeof Auth==="undefined"||!Auth.stepup)throw e;
      await Auth.stepup("Повторите пароль владельца для сетевой диагностики");r=await api("/api/net",payload,{noStepup:true});
    }
    if(r?.error==="stepup_required"&&typeof Auth!=="undefined"&&Auth.stepup){await Auth.stepup("Повторите пароль владельца для сетевой диагностики");r=await api("/api/net",payload,{noStepup:true});}
    if(!r||r.ok===false||r.error)throw new Error(r?.message||r?.error||"Сеть не ответила");
    if(r.owner&&this.owner!==r.owner){this.owner=r.owner;this.job="";this.root?.querySelector(".net-result")?.replaceChildren();}
    return r;
  },
  message(text){const box=this.root?.querySelector(".net-status");if(box)box.textContent=text;},
  render(){
    this.root.innerHTML=`<h2>🌐 Диагностика сети</h2><p>Узнайте, где задерживаются данные. Задержка — время ответа; джиттер — насколько оно меняется; потери — доля проб без ответа.</p>
      <p class="net-status" role="status" aria-live="polite">Сохранённые результаты доступны только их владельцу.</p>
      ${this.super()?`<section><h3>Маршрут и скорость</h3>
      <label>Хост или ключ узла<input data-net-target placeholder="192.168.1.1 или example.org" maxlength="253"></label>
      <button data-net="trace">Проверить маршрут</button>
      <label>Узел кластера<select data-net-node></select></label>
      <button data-net="speed">Измерить скорость</button><button data-net="explain">Объяснить тормоза</button>
      <p>Для скорости нужен обновлённый агент и доступный порт потока на узле: до 15 секунд, до 16 МиБ в каждую сторону. Trippy требует прав администратора Windows; без них работает tracert/ping.</p></section>
      <section><h3>Пакеты своей сети</h3><button data-net="interfaces">Показать интерфейсы</button>
      <label>Локальный интерфейс<select data-net-interface></select></label>
      <label>Время захвата, с<input data-net-seconds type="number" value="10" min="1" max="60"></label>
      <button data-net="capture">Начать захват</button><p>До 60 секунд и 50 МиБ, два файла по кругу. Первые 256 байт пакета. Требуется Npcap. Не выбирайте чужую сеть.</p>
      <label>Свой pcap/pcapng, до 24 МиБ<input data-net-file type="file" accept=".pcap,.pcapng,.cap"></label>
      <button data-net="upload">Загрузить и разобрать</button>
      <label>Номер своего файла<input data-net-pcap maxlength="32" placeholder="Появится после загрузки"></label>
      <button data-net="analyze">Повторить разбор файла</button><p>Разбор ограничен 10 000 пакетов. Файлы и сводки удаляются через 7 дней. Содержимое пакетов в журнал не пишется.</p></section>
      <section><h3>Порты своей частной сети</h3><label>Диапазон IPv4<input data-net-range value="192.168.1.0/24"></label>
      <label>TCP-порты через запятую<input data-net-ports value="22,80,443,445,3389,8766"></label>
      <button data-net="scan">Проверить порты</button><p>Только 10/8, 172.16/12, 192.168/16 и 100.64/10 Tailscale. До 256 адресов и 1024 портов, до 50 соединений/с. Через 120 секунд обзор прекращается; сузьте диапазон для полного результата.</p></section>
      <button data-net="stop">Остановить своё задание</button>`:"<p>Запуск диагностики и загрузка файлов доступны владельцу с повторным паролем. Здесь можно читать свои сохранённые результаты.</p>"}
      <section><h3>Свои результаты</h3><button data-net="refresh">Обновить список</button><label>Задание или сводка<select data-net-result></select></label>
      <button data-net="show">Показать</button><div class="net-result" aria-live="polite"></div></section>
      <small>Trippy 0.13.0 — Apache-2.0 · Wireshark/tshark/dumpcap — GPL-2.0-or-later · TCP-измеритель и обзор портов — стандартная библиотека Python. nmap и сторонние сборки iperf3 не используются.</small>`;
    this.root.onclick=e=>{const b=e.target.closest("[data-net]");if(b)this.action(b);};
  },
  value(name){return this.root.querySelector("[data-net-"+name+"]")?.value||"";},
  options(name,rows){
    const select=this.root.querySelector("[data-net-"+name+"]");if(!select)return;
    const previous=select.value;select.replaceChildren();
    for(const row of rows){const option=document.createElement("option");option.value=row.id;option.textContent=row.title||row.id;select.appendChild(option);}
    if(rows.some(r=>r.id===previous))select.value=previous;
  },
  async action(button){
    button.disabled=true;const action=button.dataset.net, generation=this.generation;
    try{
      if(action==="refresh"){await this.poll();return;}
      if(action==="show"){const r=await this.call("capture_summary",{id:this.value("result")});if(this.active&&generation===this.generation)NetView.result(this.root.querySelector(".net-result"),r);return;}
      if(action==="interfaces"){const r=await this.call("interfaces");if(!this.active||generation!==this.generation)return;this.options("interface",r.interfaces);this.message(r.interfaces.length?"Выберите интерфейс для захвата":"Локальные интерфейсы не найдены. Проверьте Npcap.");return;}
      let body={};
      if(action==="scan"){
        const range=NetView.range(this.value("range")),ports=NetView.ports(this.value("ports"));
        if(!window.confirm(`Проверить свою сеть ${range}? Порты: ${ports.join(", ")}. До 50 соединений/с, до 120 секунд.`))return;
        body={range,ports,confirm:range};
      }else if(action==="trace")body={target:this.value("target").trim()};
      else if(action==="speed"||action==="explain")body={node:this.value("node"),...(action==="explain"&&this.value("pcap")?{pcap_id:this.value("pcap")}: {})};
      else if(action==="analyze")body={pcap_id:this.value("pcap")};
      else if(action==="capture"){
        body={interface:this.value("interface"),seconds:Number(this.value("seconds"))};
        if(!Number.isInteger(body.seconds)||body.seconds<1||body.seconds>60)throw new Error("Время захвата: от 1 до 60 секунд");
        if(!window.confirm(`Захватить пакеты на ${body.interface} в течение ${body.seconds} с? До 50 МиБ; пакеты могут содержать личные данные.`))return;
      }else if(action==="upload"){
        const file=this.root.querySelector("[data-net-file]").files[0];
        if(!file||file.size>24*1024*1024)throw new Error("Выберите свой pcap/pcapng до 24 МиБ");
        const data=new Uint8Array(await file.arrayBuffer());let raw="";
        if(generation!==this.generation||!this.active)return;
        for(let i=0;i<data.length;i+=32768)raw+=String.fromCharCode(...data.subarray(i,i+32768));
        const uploaded=await this.call("upload",{b64:btoa(raw)});
        if(generation!==this.generation||!this.active)return;
        this.root.querySelector("[data-net-pcap]").value=uploaded.pcap_id;
        const r=await this.call("analyze",{pcap_id:uploaded.pcap_id});this.job=r.id;this.message("Файл загружен. Разбираю пакеты…");await this.poll();return;
      }
      const result=await this.call(action,body);
      if(generation!==this.generation||!this.active)return;
      this.job=result.id||"";this.message(action==="stop"?"Запрошена остановка своего задания":"Задание выполняется. Результат появится ниже.");await this.poll();
    }catch(e){if(this.active)this.message(e.message||"Не удалось выполнить действие");}
    finally{button.disabled=false;}
  },
  async poll(){
    clearTimeout(this.timer);if(!this.active||this.inflight||document.hidden)return;this.inflight=true;
    const generation=this.generation;
    try{
      const r=await this.call("status");if(!this.active||generation!==this.generation)return;
      this.options("node",r.nodes);
      const labels={running:"Выполняется",done:"Готово",error:"Ошибка"};
      const rows=r.jobs.map(j=>({id:j.id,title:(labels[j.state]||j.state)+" · "+j.id}));
      for(const id of r.summaries)if(!rows.some(r=>r.id===id))rows.push({id,title:"Сводка · "+id});
      this.options("result",rows);
      if(this.job){
        const j=await this.call("result",{id:this.job});if(!this.active||generation!==this.generation)return;
        if(j.job.state!=="running"){
          if(j.job.result){NetView.result(this.root.querySelector(".net-result"),j.job.result);this.message("Результат готов");if(j.job.result.id&&this.root.querySelector("[data-net-pcap]"))this.root.querySelector("[data-net-pcap]").value=j.job.result.id;}
          else this.message(j.job.error||"Задание остановлено");
          this.job="";
        }
      }
    }catch(e){if(this.active)this.message(e.message);}
    finally{this.inflight=false;if(this.active)this.timer=setTimeout(()=>this.poll(),1500);}
  },
  async open(){this.generation++;this.active=true;this.root=document.getElementById("netRoot");if(!this.root)return;this.render();await this.poll();},
  leave(){this.active=false;this.generation++;clearTimeout(this.timer);this.job="";this.root?.replaceChildren();}
};
globalThis.BlackFoxNet=BlackFoxNet;
function installNetTab(){
  if(typeof UI==="undefined"||!UI.showTab)return;
  const anchor=document.querySelector('.tab[data-tab="live"]'),view=document.getElementById("view-live");
  if(!anchor||!view||document.getElementById("view-net"))return;
  const button=document.createElement("button");button.type="button";button.className="tab";button.dataset.tab="net";button.textContent="🌐 Диагностика сети";button.addEventListener("click",()=>UI.showTab("net"));anchor.after(button);
  const section=document.createElement("section");section.id="view-net";section.className="view";section.innerHTML='<div class="net-page" id="netRoot"></div>';view.after(section);
  if(typeof Shell!=="undefined"&&Shell.TITLES)Shell.TITLES.net=["Диагностика сети","маршрут · скорость · пакеты · свои порты"];
  const previous=UI.showTab.bind(UI);UI.showTab=function(name,silent){if(this.tab==="net"&&name!=="net")BlackFoxNet.leave();const r=previous(name,silent);if(name==="net")BlackFoxNet.open();return r;};
  document.addEventListener("visibilitychange",()=>{if(document.hidden)clearTimeout(BlackFoxNet.timer);else if(BlackFoxNet.active)BlackFoxNet.poll();});
  if(location.hash==="#net")UI.showTab("net",true);
}
if(typeof document!=="undefined"){if(document.readyState==="loading")document.addEventListener("DOMContentLoaded",installNetTab);else installNetTab();}
