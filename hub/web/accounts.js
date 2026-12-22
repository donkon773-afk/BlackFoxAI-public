"use strict";

const Accounts = {
  ROLE: { user: "Пользователь", admin: "Администратор", super_admin: "Супер-админ", dev_admin: "DevAdmin" },
  data: null,
  page: "users",
  revision: 0,

  open() { this.show(this.page); },
  leave() {
    ++this.revision;
    this.data = null;
    $("accountsWrap").replaceChildren();
    if ($("accLogPassword") || $("accLogMessage") || $("accInviteLink")) {
      UI.closeModal();
      $("modalBody").replaceChildren();
    }
  },
  show(page) {
    this.page = page;
    if ($("accLogMessage")) { UI.closeModal(); $("modalBody").replaceChildren(); }
    $("accountsWrap").innerHTML = `<div class="accounts-frame">
      <h1 class="accounts-heading">Учётные записи</h1>
      <div class="row wrap accounts-nav">
        <button class="btn sm ${page === "users" ? "primary" : ""}" onclick="Accounts.show('users')">Учётные записи</button>
        <button class="btn sm ${page === "logs" ? "primary" : ""}" onclick="Accounts.show('logs')">Логи пользователей</button>
      </div><div id="secUsers" class="accounts-body" aria-live="polite"></div></div>`;
    if (page === "logs") this.logs(); else this.load();
  },
  api(action, fields = {}) { return api("/api/users", { action, ...fields }); },
  error(e) { UI.toast(esc(e.message), "err", 5000); },
  roleOptions(current) {
    return Object.entries(this.ROLE).filter(([r]) => r !== "dev_admin" || this.data?.role === r)
      .map(([r, text]) => `<option value="${r}" ${r === current ? "selected" : ""}>${text}</option>`).join("");
  },
  date(value) {
    return value ? new Date(typeof value === "number" ? value * 1000 : value).toLocaleString("ru") : "—";
  },
  card(title, html, action = "") {
    return `<div class="card"><div class="card-h">${title}<span class="grow"></span>${action}</div>${html}</div>`;
  },
  table(columns, rows, empty) {
    if (!rows) return `<div class="muted accounts-inset">${empty}</div>`;
    return `<div class="accounts-table"><table class="tbl"><thead><tr>${columns.map(c => `<th>${c}</th>`).join("")}</tr></thead><tbody>${rows}</tbody></table></div>`;
  },
  async load() {
    const box = $("secUsers"); if (!box || this.page !== "users") return;
    const rev = ++this.revision;
    try {
      const r = await this.api("list");
      if (rev !== this.revision || !box.isConnected) return;
      this.data = r;
      const rows = r.users.map(u => {
        const id = jsArg(u.id);
        const own = u.role !== "dev_admin" || r.role === "dev_admin";
        const state = u.pending ? "Ждёт подтверждения" : u.disabled ? "Заблокирована" : "Действует";
        const tools = u.pending ? `<button class="btn sm primary" onclick="Accounts.act('approve',${id})">Подтвердить</button>` : "";
        const controls = !own ? "" : `<button class="btn sm" onclick="Accounts.role(${id})">Роль</button>
          ${!u.pending && r.role === "dev_admin" ? `<button class="btn sm" onclick="Accounts.grants(${id})">Права</button>` : ""}
          ${!u.pending ? `<button class="btn sm" onclick="Accounts.act(${jsArg(u.disabled ? "enable" : "disable")},${id})">${u.disabled ? "Разблокировать" : "Заблокировать"}</button>
          <button class="btn sm" onclick="Accounts.reset(${id})">Сбросить пароль</button>` : ""}
          <button class="btn sm danger" onclick="Accounts.remove(${id})">${u.pending ? "Отклонить" : "Удалить"}</button>`;
        const gender = { female: "женский", male: "мужской", other: "другой", undisclosed: "не указан" }[u.gender];
        const profile = [u.age ? u.age + " лет" : "", gender, u.phone_ip].filter(Boolean).join(" · ");
        const grants = Object.entries(u.grants || {}).map(([k, until]) =>
          `${r.features[k] || k} (${until ? "до " + this.date(until) : "постоянно"})`).join(", ");
        return `<tr><td><b>${esc(u.alias || u.name)}</b><div class="muted small">Логин: ${esc(u.name)}</div>
          ${profile ? `<div class="muted small">${esc(profile)}</div>` : ""}</td>
          <td>${esc(this.ROLE[u.role] || u.role)}${grants ? `<div class="small muted">${esc(grants)}</div>` : ""}</td>
          <td>${state}</td><td class="small muted">${esc(this.date(u.last_login))}</td>
          <td><div class="row wrap accounts-actions">${tools}${controls}</div></td></tr>`;
      }).join("");
      const invites = r.invites.map(i => `<tr><td>${esc(i.name)}</td><td>${i.reset ? "Сброс пароля" : esc(this.ROLE[i.role] || i.role)}</td>
        <td>${esc(this.date(i.expires))}</td><td><div class="row accounts-actions"><button class="btn sm" onclick="Accounts.act('revoke_invite',${jsArg(i.id)})">Отозвать</button></div></td></tr>`).join("");
      box.innerHTML = this.card("Пользователи", this.table(["Кодовое имя", "Роль и права", "Состояние", "Последний вход", "Действия"], rows, "Пока нет учётных записей."),
          '<button class="btn sm primary" onclick="Accounts.inviteForm()">Создать приглашение</button>') +
        this.card("Действующие ссылки", this.table(["Кодовое имя", "Назначение", "Действует до", "Действия"], invites, "Действующих ссылок нет.")) +
        this.card("Вход", `<div class="accounts-inset"><label><input type="checkbox" ${r.legacy_login_setting ? "checked" : ""} onchange="Accounts.legacy(this.checked)"> Разрешить вход общим паролем роли</label>
          ${r.can_claim ? ' <button class="btn sm" onclick="Accounts.claimForm()">Перенести текущий вход в личную учётную запись</button>' : ""}</div>`);
    } catch (e) { if (rev === this.revision) box.textContent = e.message; }
  },
  inviteForm() {
    UI.modal("Создать приглашение", `<div class="accounts-form">
      <div class="field"><label for="accName">Кодовое имя</label><input id="accName" type="text" maxlength="40"></div>
      <div class="field"><label for="accRole">Роль после подтверждения</label><select id="accRole">${this.roleOptions("user")}</select></div>
      <div class="field"><label for="accTTL">Срок действия в часах</label><input id="accTTL" type="number" min="1" max="720" value="72"></div>
      <div class="field"><label for="accPin">Код активации (можно сгенерировать)</label><input id="accPin" maxlength="32" placeholder="От 6 до 32 букв, цифр или дефисов"></div></div>`,
      async () => {
        try {
          const r = await this.api("invite", { name: $("accName").value, role: $("accRole").value, ttl_h: Number($("accTTL").value), activation_code: $("accPin").value });
          this.showLink("Приглашение для " + r.invite.name, r);
          this.load();
        } catch (e) { this.error(e); }
        return true;
      }, "Создать");
  },
  showLink(title, r) {
    UI.info(title, `<p class="small muted">Ссылка доступна до ${esc(this.date(r.invite.expires))}. Скопируйте её сейчас.${r.activation_code ? " Передайте код активации отдельно." : ""}</p>
      <div class="field"><label for="accInviteLink">Ссылка</label><textarea id="accInviteLink" class="mono" readonly rows="3" style="width:100%">${esc(r.link)}</textarea>
        <button class="btn sm" onclick="Connect.copy($('accInviteLink').value,this)">Скопировать ссылку</button></div>
      ${r.activation_code ? `<div class="field"><label for="accInviteCode">Код активации</label><input id="accInviteCode" readonly value="${esc(r.activation_code)}">
        <button class="btn sm" onclick="Connect.copy($('accInviteCode').value,this)">Скопировать код</button></div>` : ""}`);
  },
  async act(action, id, fields = {}) {
    try { await this.api(action, { id, ...fields }); this.load(); return true; }
    catch (e) { this.error(e); return false; }
  },
  role(id) {
    const u = this.data?.users.find(x => x.id === id); if (!u) return;
    UI.modal("Изменить роль", `<label for="accRole">${esc(u.alias)}</label><select id="accRole">${this.roleOptions(u.role)}</select>`,
      async () => !(await this.act("set_role", id, { role: $("accRole").value })), "Сохранить");
  },
  grants(id) {
    const u = this.data?.users.find(x => x.id === id); if (!u) return;
    const opts = Object.entries(this.data.features).map(([k, v]) => `<option value="${esc(k)}">${esc(v)}</option>`).join("");
    UI.modal("Права для " + u.alias, `<div class="accounts-form">
      <div class="field"><label for="accFeature">Функция</label><select id="accFeature">${opts}</select></div>
      <div class="field"><label for="accGrantTTL">Срок в часах (0 — постоянно)</label><input id="accGrantTTL" type="number" min="0" max="8760" value="0"></div>
      <button class="btn sm" onclick="Accounts.revokeGrant(${jsArg(id)})">Отозвать выбранное право</button></div>`,
      async () => !(await this.act("grant", id, { feature: $("accFeature").value, ttl_h: Number($("accGrantTTL").value) })), "Выдать право");
  },
  async revokeGrant(id) {
    if (await this.act("revoke_grant", id, { feature: $("accFeature").value })) UI.closeModal();
  },
  async reset(id) {
    try { this.showLink("Ссылка для нового пароля", await this.api("reset", { id })); this.load(); }
    catch (e) { this.error(e); }
  },
  remove(id) {
    const u = this.data?.users.find(x => x.id === id); if (!u) return;
    UI.modal(u.pending ? "Отклонить заявку" : "Удалить учётную запись", `<p>Учётная запись «${esc(u.alias)}» будет удалена, её сессии закроются.</p>`,
      async () => !(await this.act("delete", id)), u.pending ? "Отклонить" : "Удалить");
  },
  eventLabel(event) {
    if (event.channel) {
      const file = { read_file: "Чтение файла", list_dir: "Просмотр папки", write_file: "Запись файла", edit_file: "Правка файла" };
      return `${event.channel} · ${file[event.action] || event.action}`;
    }
    const names = {
      "POST /api/auth/login": "Вход в хаб", "POST /api/auth/logout": "Выход из хаба",
      "POST /api/messages/send": "Отправка сообщения", "POST /api/threads/create": "Создание чата",
      "POST /api/execute": "Запуск модели", "GET /api/state": "Обновление состояния хаба",
      "GET /api/node/models": "Получение списка моделей узла", "POST /api/users · list": "Просмотр учётных записей",
      "POST /api/users · invite": "Создание приглашения", "POST /api/users · logs": "Просмотр журнала",
      "POST /api/users · log_text": "Чтение сообщения в журнале", "POST /api/agents · list": "Просмотр каталога агентов",
    };
    const [op, id] = (event.action.split(" · ")[1] || "").split(" ");
    const accountOps = { approve: "Подтверждение учётной записи", set_role: "Смена роли", grant: "Выдача права",
      revoke_grant: "Отзыв права", delete: "Удаление учётной записи", disable: "Блокировка", enable: "Разблокировка" };
    if (event.action.startsWith("POST /api/users · ") && accountOps[op]) {
      const select = $("accountLogUser");
      const user = [...select.options].find(o => o.value === id);
      return accountOps[op] + (user ? " · " + user.label : id ? " · " + id : "");
    }
    return names[event.action] || event.action;
  },
  logs(account = "", device = "", before = null, kind = "") {
    const box = $("secUsers"); if (!box || this.page !== "logs") return;
    if (!$("accountLogRows")) {
      box.innerHTML = `<div class="card"><div class="card-b"><form class="row wrap accounts-log-filter" id="accountLogFilter">
        <label>Учётная запись<select id="accountLogUser"><option value="">Все учётные записи</option></select></label>
        <label>Идентификатор устройства<input id="accountLogDevice" type="text" maxlength="80"></label>
        <label>Тип события<select id="accountLogKind"><option value="">Все действия</option><option value="chat">Сообщения</option>
          <option value="request">Действия в хабе</option><option value="file">Файловые операции</option></select></label>
        <button class="btn sm" type="submit">Обновить</button>
      </form></div><div id="accountLogRows"></div></div>`;
      $("accountLogFilter").addEventListener("submit", e => {
        e.preventDefault(); this.logs($("accountLogUser").value, $("accountLogDevice").value.trim(), null, $("accountLogKind").value);
      });
      const select = $("accountLogUser");
      this.api("list").then(r => {
        if (!select.isConnected) return;
        for (const u of r.users) if (![...select.options].some(o => o.value === u.id)) select.append(new Option(u.alias || u.name, u.id));
      }).catch(e => this.error(e));
    }
    const el = $("accountLogRows"), rev = ++this.revision;
    this.api("logs", { account, device, before, kind }).then(r => {
      if (rev !== this.revision || !el.isConnected) return;
      const rows = r.events.map(e => `<tr>
        <td class="small">${esc(this.date(e.ts))}</td><td>${esc(e.alias)}<div class="small muted">${esc(this.ROLE[e.role] || e.role)}</div></td>
        <td><button class="btn sm" onclick="Accounts.filterDevice(${jsArg(e.account)},${jsArg(e.device)},${jsArg(e.alias)})">${esc(e.device)}</button><div class="small muted">${esc(e.ip)}${e.phone ? " · телефон" : ""}</div></td>
        <td>${esc(this.eventLabel(e))}${e.status ? `<span class="small muted"> · ${Number(e.status)}</span>` : ""}</td>
        <td>${e.has_text ? `<button class="btn sm" onclick="Accounts.openText(${Number(e.id)})">Открыть текст</button>` : ""}</td></tr>`).join("");
      el.innerHTML = this.table(["Время", "Учётная запись", "Устройство", "Действие", "Сообщение"], rows, "Событий по этому фильтру нет.") +
        `<div class="row accounts-inset accounts-pager">${before ? `<button class="btn sm" onclick="Accounts.logs(${jsArg(account)},${jsArg(device)},null,${jsArg(kind)})">К последним</button>` : ""}
        ${r.before ? `<button class="btn sm" onclick="Accounts.logs(${jsArg(account)},${jsArg(device)},${Number(r.before)},${jsArg(kind)})">Более ранние</button>` : ""}</div>`;
    }).catch(e => { if (rev === this.revision && el.isConnected) el.textContent = e.message; });
  },
  filterDevice(account, device, label) {
    const select = $("accountLogUser");
    if (![...select.options].some(o => o.value === account)) select.append(new Option(label, account));
    select.value = account;
    $("accountLogDevice").value = device;
    this.logs(account, device, null, $("accountLogKind").value);
  },
  openText(event) {
    UI.modal("Открыть сообщение", '<div class="field"><label for="accLogPassword">Пароль вашей учётной записи</label><input id="accLogPassword" type="password" autocomplete="current-password"></div>',
      async () => {
        const password = $("accLogPassword"), value = password.value;
        password.value = "";
        try {
          const r = await this.api("log_text", { event, password: value });
          if (UI.tab === "accounts" && this.page === "logs" && $("accLogPassword") === password && $("modal").classList.contains("open"))
            UI.info("Сообщение", `<pre id="accLogMessage" class="accounts-log">${esc(r.text)}</pre>`, true);
        } catch (e) { this.error(e); }
        return true;
      }, "Показать сообщение");
    $("accLogPassword").focus();
    $("accLogPassword").addEventListener("keydown", e => { if (e.key === "Enter") $("modalOk").click(); });
  },
  async features() {
    const box = $("accountAccessWrap"), f = State.you?.features || [];
    box.innerHTML = '<div class="accounts-frame"><h1 class="accounts-heading">Доступные функции</h1><div class="accounts-body" id="accountFeatureRows"></div></div>';
    const el = $("accountFeatureRows"), cards = [];
    for (const [key, label, path, metrics] of [
      ["usage", "Использование моделей за неделю", "/api/usage?period=week", ["calls", "tokens_in", "tokens_out"]],
      ["requests", "Запросы к моделям", "/api/requests", ["requests", "errors", "tokens_in", "tokens_out"]],
    ]) {
      if (!f.includes(key)) continue;
      try {
        const data = await api(path);
        const values = data.period_grand || data.summary || {};
        const names = { calls: "Запросы", requests: "Запросы", errors: "Ошибки", tokens_in: "Токены ввода", tokens_out: "Токены вывода" };
        cards.push(this.card(label, `<div class="accounts-inset">${metrics.map(m => `${names[m]}: ${Number(values[m] || 0).toLocaleString("ru")}`).join(" · ")}</div>`));
      } catch (e) { cards.push(this.card(label, `<div class="accounts-inset">${esc(e.message)}</div>`)); }
    }
    if (el.isConnected) el.innerHTML = cards.join("") || "<p>Дополнительных функций нет.</p>";
  },

  claimForm() {
    UI.modal("Своя учётная запись", `<div class="field"><label>Имя для входа</label><input id="accName" style="width:100%" maxlength="40" value="${esc(Client.name || "")}"></div>
      <div class="field"><label>Свой пароль (не общий пароль роли)</label><input id="accPw" type="password" autocomplete="new-password" style="width:100%"></div>
      <div class="small muted" style="line-height:1.5">Роль останется прежней. Дальше входите по этому имени и паролю с любого устройства — чаты будут те же.</div>`,
      async () => {
        try {
          const r = await api("/api/users/claim", { name: $("accName").value, password: $("accPw").value });
          UI.toast("Учётная запись «" + esc(r.user.name) + "» создана", "ok", 4000);
          this.load();
        } catch (e) { UI.toast("Ошибка: " + esc(e.message), "err", 5000); return true; }
      });
  },

  async legacy(on) {
    try { await api("/api/settings", { security: { accounts: { legacy_login: !!on } } }); UI.toast(on ? "Вход общим паролем разрешён" : "Вход общим паролем выключен", "ok"); }
    catch (e) { UI.toast("Ошибка: " + esc(e.message), "err", 6000); }
    this.load();
  },
};
