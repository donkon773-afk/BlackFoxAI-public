"use strict";

const TeamPanel = {
  make(tag, text, cls) {
    const el = document.createElement(tag);
    if (text !== undefined) el.textContent = text;
    if (cls) el.className = cls;
    return el;
  },
  button(text, action) {
    const b = this.make("button", text, "cl-btn");
    b.type = "button";
    b.onclick = async () => {
      b.disabled = true;
      try { await action(); } catch (err) { CL.toast(err.message || String(err), "err"); }
      finally { b.disabled = false; }
    };
    return b;
  },
  section(parent, heading) {
    const section = this.make("section", undefined, "cl-sec");
    section.append(this.make("h4", heading));
    parent.append(section);
    return section;
  },
  select(rows, value) {
    const select = this.make("select");
    for (const [id, title] of rows) {
      const option = this.make("option", title);
      option.value = String(id);
      select.append(option);
    }
    if (value !== undefined && [...select.options].some(o => o.value === String(value))) select.value = value;
    return select;
  },
  label(parent, name, input) {
    const label = this.make("label", name + " ");
    label.append(input);
    parent.append(label);
    return input;
  },
  field(type, value) {
    const input = this.make("input");
    input.type = type;
    input.value = value || "";
    return input;
  },
  active(view) {
    return this.view === view && view.shell.isConnected && CL.tab === "team" && (CL.chat?.id || "") === view.cid;
  },
  async render(body) {
    const cid = CL.chat?.id || "";
    const members = CL.chat?.participants || [];
    const key = JSON.stringify([cid, CL.data?.role, CL.data?.queue_actor, members.map(m => [m.id, m.engine, m.model]), CL.chat?.project_id]);
    if (!this.view || this.view.key !== key || !this.view.shell.isConnected) {
      const shell = this.make("div", undefined, "cl-team-panel");
      body.replaceChildren(shell);
      body.onclick = null;
      const view = this.view = {shell, cid, key, members, stamp: 0, busy: false};
      const owner = ["super_admin", "dev_admin"].includes(CL.data?.role);
      if (owner && cid) {
        this.assignment(view);
        view.jobs = this.section(shell, "Ход заданий");
        if (CL.chat.project_id) this.checks(view);
      }
      view.models = this.section(shell, "Подключения моделей");
      if (owner) this.advanced(view);
      if (CL.data?.role === "dev_admin" && cid) ManagedPanel.open(view);
      await this.loadModels(view);
    }
    const v = this.view;
    if (this.active(v) && v.jobs && !v.busy && Date.now() - v.stamp > 2000) await this.update(v);
  },
  assignment(v) {
    const box = this.section(v.shell, "Назначить работу моделям");
    if (!v.members.length) { box.append(this.make("p","Добавьте модель в чат.")); return; }
    const text = this.make("textarea");
    text.rows = 3; text.maxLength = 16000;
    this.label(box, "Общая задача", text);
    const form = this.make("div");
    box.append(form);
    const fields = [];
    const add = () => {
      if (fields.length >= 12) return;
      const n = fields.length;
      const line = this.make("fieldset");
      line.append(this.make("legend", "Шаг " + (n+1)));
      const role = this.label(line,"Роль",this.select([["plan","План"],["edit","Исполнение"],["review","Ревью"]],["plan","edit","review"][n] || "edit"));
      const seat = this.label(line,"Модель",this.select(v.members.map(m=>[m.id,m.name || m.engine]),v.members[n % v.members.length].id));
      const task = this.label(line,"Поручение",this.field("text"));
      task.maxLength=4000;
      const needs=[];
      for (let i=0; i<n; i++) {
        const check = this.field("checkbox");
        check.checked = i === n-1;
        this.label(line,"После шага "+(i+1),check);
        needs.push(check);
      }
      fields.push({role,seat,task,needs,line});
      form.append(line);
    };
    for (let i=0; i<Math.min(3,v.members.length); i++) add();
    box.append(this.button("Добавить шаг",add), this.button("Убрать шаг",()=>{
      if (fields.length>1) fields.pop().line.remove();
    }));
    const budget=this.label(box,"Лимит запросов моделей",this.field("number","12"));
    budget.min=1; budget.max=48;
    if (!CL.chat.project_id) box.append(this.make("p","У чата нет проекта. Модели обмениваются текстом и вложениями.","cl-muted"));
    box.append(this.button("Начать",async()=>{
      if (!this.active(v)) return;
      const steps=fields.map(f=>({role:f.role.value,seat:f.seat.value,task:f.task.value,needs:f.needs.flatMap((c,i)=>c.checked?[i]:[])}));
      const payload={chat_id:v.cid,text:text.value.trim(),budget:Number(budget.value),steps,
        files:CL.files.filter(f=>f.id && !f.busy).map(f=>f.id)};
      const mark=JSON.stringify(payload);
      if (v.lastPayload!==mark || !v.sendKey) { v.sendKey=HubQueue.id(); v.lastPayload=mark; }
      await CL.act("team_start",{...payload,command_id:v.sendKey});
      v.sendKey=null;
      text.value="";
      await this.update(v);
      CL.toast("Команда получила задание","ok");
    }));
  },
  async update(v) {
    if (!this.active(v) || v.busy) return;
    v.busy=true; v.stamp=Date.now();
    try {
      const {runs,requires_decision}=await CL.act("team_status",{chat_id:v.cid});
      if (!this.active(v)) return;
      const alerts=CL.data.team_notifications || [];
      if (Boolean(requires_decision)!==alerts.includes(v.cid)) {
        CL.data.team_notifications=requires_decision ? [...alerts,v.cid] : alerts.filter(cid=>cid!==v.cid);
        CL.renderChats();
      }
      const states={running:"В работе",waiting:"В очереди",failed:"Нужен исполнитель",interrupted:"Прервано",unknown:"Исход неизвестен",awaiting_check:"Ожидает проверки файлов",needs_check:"Нужно запустить проверку",stopped:"Остановлено",done:"Готово"};
      const frag=document.createDocumentFragment();
      frag.append(this.make("h4","Ход заданий"));
      if (!runs.length) frag.append(this.make("p","Командных заданий пока нет.","cl-muted"));
      for (const run of runs) {
        const block=this.make("section",undefined,"cl-sec");
        block.append(this.make("b",(states[run.state] || run.state)+" · запросы "+run.usage.calls+"/"+run.budget));
        for (const s of run.steps) {
          const label=v.members.find(m=>m.id===s.seat)?.name || "Участник удалён";
          const details=this.make("details");
          details.append(this.make("summary",(s.n+1)+". "+label+" · "+(states[s.state] || s.state)),this.make("p",s.task),this.make("pre",s.result || ""));
          if (s.proof?.version) details.append(this.button("Проверить изменение "+s.proof.version.slice(0,12),()=>{
            EvidenceUI.chat=v.cid; EvidenceUI.turn=s.attempt;
            CL.togglePane(true,"evidence");
          }));
          block.append(details);
        }
        const step=run.steps.find(s=>s.state!=="done");
        if (step && !["running","done"].includes(run.state) && v.members.length) {
          const seat=this.select(v.members.map(m=>[m.id,m.name || m.engine]),step.seat);
          this.label(block,"Продолжить с моделью",seat);
          const limit=this.label(block,"Лимит запросов",this.field("number",String(run.budget)));
          limit.min=run.budget; limit.max=48;
          block.append(this.button("Продолжить шаг",async()=>{
            if (!this.active(v)) return;
            const confirmRepeat = ["unknown","failed","stopped"].includes(step.state);
            if (confirmRepeat && !window.confirm("Проверьте файлы и результат прежнего запроса. Разрешаете новую попытку, которая может повторить эффект и расход?")) return;
            await CL.act("team_resume",{chat_id:v.cid,id:run.id,version:run.version,seat:seat.value,budget:Number(limit.value),confirm_repeat:confirmRepeat});
            await this.update(v);
          }));
        }
        frag.append(block);
      }
      const signature=JSON.stringify(runs.map(r=>[r.id,r.version,r.usage.calls,r.state]));
      if (signature!==v.signature) { v.jobs.replaceChildren(frag); v.signature=signature; }
    } finally { v.busy=false; }
  },
  async loadModels(v) {
    const {models}=await CL.act("agent_capabilities",{});
    if (!this.active(v)) return;
    const list=this.make("details");
    list.append(this.make("summary","Доступные подключения · "+models.length));
    for (const m of models) {
      list.append(this.make("p",[m.name,m.transport,m.ready?"готово":m.detail || "недоступно",
        m.images?"текст и изображения":"текст вложений","чтение байтов",m.tools?"инструменты проекта":"диалог"].join(" · ")));
    }
    v.models.append(list);
  },
  advanced(v) {
    const box=this.section(v.shell,"Диагностика клиентов");
    const output=this.make("p");
    for (const cli of ["codex","claude"]) box.append(this.button(cli==="codex"?"Проверить Codex App Server":"Проверить Claude Code",async()=>{
      const r=await CL.act("cli_diagnostics",{cli});
      output.textContent=[r.transport,r.version?.trim(),r.operations?.join(" → "),r.models?.length ? "моделей: "+r.models.length:"",r.detail].filter(Boolean).join(" · ");
    }));
    box.append(output);
    const skills=CL.data?.registry?.skills || [];
    if (!skills.length) return;
    const section=this.section(v.shell,"Версии инструкций скиллов");
    const which=this.select(skills.map(s=>[s.name,s.name]));
    const versions=this.make("div");
    const refresh=async()=>{
      const r=await CL.act("skill_versions",{name:which.value});
      versions.replaceChildren();
      for (const ver of r.versions) {
        const row=this.make("p",new Date(ver.at*1000).toLocaleString()+" · "+ver.revision.slice(0,12));
        if (ver.revision===r.current) row.append(" · используется");
        else if (r.editable) row.append(this.button("Восстановить",async()=>{
          await CL.act("skill_versions",{name:which.value,restore:ver.revision,expected:r.current}); await refresh();
        }));
        versions.append(row);
      }
    };
    section.append(which,this.button("История",refresh),versions);
  },
  checks(v) {
    const box=this.section(v.shell,"Проверки проекта");
    const title=this.label(box,"Имя",this.field("text"));
    const path=this.label(box,"Файл в рабочей копии",this.field("text"));
    const digest=this.label(box,"SHA-256 (необязательно)",this.field("text"));
    const phase=this.label(box,"Когда",this.select([["after","После хода"],["before","До хода"]]));
    const results=this.make("div");
    const update=async(op="list",data={})=>{
      const r=await CL.act("project_check",{chat_id:v.cid,op,...data});
      if (!this.active(v)) return;
      results.replaceChildren();
      for (const c of r.checks) {
        const p=this.make("p",c.name+" · "+c.path);
        p.append(this.button("Убрать",()=>update("remove",{id:c.id}))); results.append(p);
      }
      for (const c of r.results) {
        const p=this.make("p",c.name+" · "+c.message);
        if (c.state==="failed") p.append(this.button("Проверить снова",()=>update("retry",{id:c.id})));
        results.append(p);
      }
    };
    box.append(this.button("Сохранить проверку",()=>update("add",{name:title.value,path:path.value,digest:digest.value,phase:phase.value})),
      this.button("Показать результаты",()=>update()),results);
  },
};

