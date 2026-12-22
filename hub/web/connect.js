/* BlackFox AI Workstation — «Подключение к платформе» (вкладка Админ).

   Две задачи администратора в одном месте:
     * по какому адресу людям открывать платформу (QR для телефона, требования);
     * как подключить новый рабочий узел: найти устройства тейлнета, выдать
       команду установки агента, добавить найденный LLM-сервер как узел.      */
"use strict";

const Connect = {
  info: null, devices: null, busy: false,

  async load(force) {
    const box = $("adminConnect"); if (!box) return;
    if (!this.info || force) {
      try { this.info = await api("/api/admin/connect", {}); } catch (e) { box.innerHTML = `<div class="tel-hint">${esc(e.message)}</div>`; return; }
    }
    this.render();
  },

  copy(text, btn) {
    navigator.clipboard?.writeText(text);
    if (btn) { const t = btn.textContent; btn.textContent = "✅"; setTimeout(() => btn.textContent = t, 1400); }
    UI.toast("Скопировано: " + esc(text), "ok", 1800);
  },

  qr(url, size) { try { return QR.svg(url, size || 168, "#0b1220", "#ffffff"); } catch (e) { return `<div class="muted small">${esc(e.message)}</div>`; } },

  showQr(url) {
    UI.info("Адрес платформы", `<div style="text-align:center"><div style="display:inline-block;padding:10px;background:#fff;border-radius:12px">${this.qr(url, 300)}</div>
      <div class="mono" style="margin-top:12px;word-break:break-all">${esc(url)}</div>
      <div class="small muted" style="margin-top:8px">Наведите камеру телефона. Устройство должно быть в той же сети Tailscale.</div></div>`);
  },

  render() {
    const i = this.info, p = i.primary;
    const others = i.addresses.filter(a => a.url !== p.url);
    const addrRows = others.map(a => `<div class="row" style="gap:8px;align-items:flex-start"><span class="mono small" style="flex:1;word-break:break-all">${esc(a.url)}</span>
        <span class="small muted" style="flex:1.2">${a.kind === "lan" ? "локальная сеть" : a.kind === "tailscale_ip" ? "Tailscale IP" : ""}${a.note ? " — " + esc(a.note) : ""}</span>
        <button class="btn sm ghost" onclick="Connect.copy(${jsArg(a.url)},this)">📋</button></div>`).join("");

    const reqs = [
      { ok: i.tailscale_ok, t: i.tailscale_ok ? `Tailscale на хабе работает, сеть <b>${esc(i.tailnet)}</b>` : "Tailscale на хабе недоступен — адрес по имени работать не будет" },
      { ok: i.tls && !i.self_signed, t: !i.tls ? "TLS выключен — соединение не шифруется" : i.self_signed ? "Сертификат самоподписанный: браузеры предупредят, пока сертификат не добавлен в доверенные" : "Сертификат Let's Encrypt через Tailscale — замок чистый на всех устройствах" },
      { ok: i.auth_enabled, t: i.auth_enabled ? `Вход по паролю включён${i.user_password_set ? "; есть отдельный пароль пользователя" : "; пароль пользователя не задан — все входят как администратор"}` : "Вход по паролю выключен — любой в сети получит доступ" },
    ];

    $("adminConnect").innerHTML = `
      <div class="grid-2" style="gap:14px;align-items:start">
        <div>
          <div class="small muted" style="margin-bottom:6px">📱 АДРЕС ДЛЯ ЛЮДЕЙ И УСТРОЙСТВ</div>
          <div class="row" style="gap:14px;align-items:flex-start">
            <div style="padding:8px;background:#fff;border-radius:10px;cursor:zoom-in;flex:0 0 auto" title="Увеличить" onclick="Connect.showQr(${jsArg(p.url)})">${this.qr(p.url, 148)}</div>
            <div style="min-width:0;flex:1">
              <div class="mono" style="font-size:15px;font-weight:700;word-break:break-all;color:var(--info)">${esc(p.url)}</div>
              <div class="small muted" style="margin:4px 0 8px">${esc(p.note || "")}</div>
              <div class="row wrap"><button class="btn sm primary" onclick="Connect.copy(${jsArg(p.url)},this)">📋 Скопировать</button>
                <button class="btn sm" onclick="Connect.showQr(${jsArg(p.url)})">🔍 QR крупно</button>
                <button class="btn sm" onclick="Connect.shareText()">📤 Инструкция для нового пользователя</button></div>
            </div>
          </div>
          ${addrRows ? `<div class="small muted" style="margin:12px 0 4px">Другие адреса</div><div style="display:flex;flex-direction:column;gap:5px">${addrRows}</div>` : ""}
          <div class="small muted" style="margin:12px 0 4px">Условия подключения</div>
          <div style="display:flex;flex-direction:column;gap:4px">${reqs.map(r => `<div class="sec-item ${r.ok ? "good" : "bad"}"><span>${r.ok ? "✅" : "⚠️"}</span><span>${r.t}</span></div>`).join("")}</div>
          <div class="small muted" style="margin-top:10px;line-height:1.5">Чтобы устройство увидело платформу: на нём установлен Tailscale и выполнен вход в эту же сеть (ваша учётная запись — или чужое устройство добавлено через <b>Share</b> в <a href="https://login.tailscale.com/admin/machines" target="_blank" rel="noopener">админке Tailscale</a>). Пароли задаются в Админ → Настройки хаба → 🔒 Безопасность.</div>
        </div>

        <div>
          <div class="row" style="margin-bottom:6px"><span class="small muted">🖥 ПОДКЛЮЧИТЬ РАБОЧИЙ УЗЕЛ</span><span class="grow"></span>
            <button class="btn sm primary" onclick="Connect.discover()" ${this.busy ? "disabled" : ""}>${this.busy ? "⏳ Ищу…" : "🔎 Найти устройства"}</button>
            <button class="btn sm primary" onclick="Connect.addNode()" title="Одна команда на новой машине: агент, ключи и защищённый контур ставятся сами">➕ Добавить узел</button>
            <button class="btn sm" onclick="Connect.enrollCodes()" title="Выпущенные коды установки и их отзыв">🎟 Коды</button>
            <button class="btn sm" onclick="Connect.pairCode()" title="Код для приложения BlackFox на новой машине">🔑 Парный код</button>
            <button class="btn sm" onclick="Settings.openAddNode()">➕ По адресу вручную</button></div>
          <div class="small muted" style="line-height:1.5;margin-bottom:8px">Узел = машина в тейлнете, на которой запущен OpenAI-совместимый сервер (LM Studio, llama.cpp, Ollama) и агент <code>node_agent.py</code> (порт ${i.agent_port}). Порядок: <b>1</b> поставить агент командой с одноразовым ключом → <b>2</b> запустить LLM-сервер → <b>3</b> «Добавить как узел».</div>
          <div id="connectDevices">${this.devices ? this.devicesHtml() : '<div class="muted small">Нажмите «Найти устройства» — хаб опросит все машины тейлнета: агент, открытые порты LLM-серверов, уже добавленные узлы.</div>'}</div>
        </div>
      </div>`;
  },

  /** Парный код для приложения: новая машина вводит его в мастере и получает секрет кластера. */
  async pairCode() {
    let r;
    try { r = await api("/api/security/pair_code", { minutes: 10 }); }
    catch (e) { UI.toast("Не удалось выпустить код: " + esc(e.message), "err"); return; }
    UI.info("Парный код для приложения BlackFox", `
      <div style="text-align:center">
        <div class="mono" style="font-size:34px;font-weight:800;letter-spacing:4px;color:var(--info);margin:6px 0 10px">${esc(r.code)}</div>
        <div style="display:inline-block;padding:10px;background:#fff;border-radius:12px">${this.qr(r.link, 200)}</div>
        <div class="small muted" style="margin-top:10px;line-height:1.5">На новой машине: установить приложение BlackFox → мастер первого запуска → «Рабочая станция» → выбрать этот хаб (<span class="mono">${esc(r.hub)}</span>) → ввести код.<br>Код действует <b>${r.expires_in_min} мин</b> и гаснет после использования. Узел появится в Настройки → Узлы выключенным — укажите LLM-сервер и включите.</div>
        ${r.shield ? `<div class="tel-hint" style="margin-top:10px;text-align:left">🧬 <b>Отпечаток ЦС контура</b> — сообщите его вместе с кодом <b>не через Tailscale</b> (голосом, лично, другим мессенджером). Приложение сверит его и не подключится к подменённому хабу:<div class="mono" style="font-size:16px;font-weight:700;margin-top:4px">${esc(r.shield.pin_short)}</div><span class="small muted">полный отпечаток уже внутри QR-кода и ссылки</span></div>` : ""}
        <div class="row" style="justify-content:center;margin-top:10px"><button class="btn sm" onclick="Connect.copy(${jsArg(r.code)},this)">📋 Код</button><button class="btn sm" onclick="Connect.copy(${jsArg(r.link)},this)">📋 Ссылка blackfox://</button></div>
      </div>`);
  },

  /** Bastion Э3: установка узла одной командой. Код показывается один раз и на хабе не хранится; команда несёт хэш
   *  скрипта установки и отпечаток ЦС хаба, поэтому подмена по пути остановит установку. */
  async addNode(trust) {
    let r;
    try { r = await api("/api/nodes/enroll_code", { trust: trust === "owner" ? "owner" : "friend", ttl_min: 30 }); }
    catch (e) { UI.toast("Не удалось выпустить код: " + esc(e.message), "err"); return; }
    if (!r.commands) { UI.toast("Хаб не смог собрать команду установки: нет файлов агента", "err"); return; }
    this.enroll = r;
    this.enrollOs = /Mac|Linux|X11|iPhone|iPad|Android/.test(navigator.platform || "") ? "unix" : "windows";
    this.showEnroll();
  },

  showEnroll() {
    const r = this.enroll; if (!r) return;
    const os = this.enrollOs === "unix" ? "unix" : "windows", cmd = r.commands[os];
    const tab = (id, label) => `<button class="btn sm ${os === id ? "primary" : ""}" onclick="Connect.setEnrollOs(${jsArg(id)})">${label}</button>`;
    UI.info("Добавить узел", `
      <div class="small muted" style="line-height:1.5;margin-bottom:8px">На новой машине уже должен быть Tailscale со входом в вашу сеть.
        Передайте команду человеку у этой машины — он вставит её в ${os === "windows" ? "окно PowerShell (Win+X → «Терминал»)" : "Терминал"} и нажмёт Enter.
        Агент, ключи и защищённый контур установятся сами; на хабе ничего настраивать не нужно.</div>
      <div class="row" style="gap:6px;margin-bottom:8px">${tab("windows", "Windows")}${tab("unix", "macOS и Linux")}
        <span class="grow"></span>
        <span class="small muted">код <b class="mono">…${esc(r.hint || "")}</b> · до ${esc(String(r.expires_at || "").replace("T", " ").slice(5, 16))}</span></div>
      <textarea class="mono" readonly rows="6" style="width:100%;font-size:12px;line-height:1.4" onclick="this.select()">${esc(cmd)}</textarea>
      <div class="row wrap" style="gap:6px;margin-top:8px">
        <button class="btn sm primary" onclick="Connect.copy(${jsArg(cmd)},this)">📋 Скопировать</button>
        <button class="btn sm" onclick="Connect.shareEnroll()">📤 Поделиться</button>
        <span class="grow"></span>
        <button class="btn sm ${r.trust === "owner" ? "primary" : ""}" onclick="Connect.addNode(${jsArg(r.trust === "owner" ? "friend" : "owner")})"
          title="Меняет только пометку доверия; права узла от неё не зависят">${r.trust === "owner" ? "🏠 Мой ПК" : "👤 Узел знакомого"}</button></div>
      <div class="tel-hint" style="margin-top:10px;text-align:left;line-height:1.5">🔒 Код одноразовый и действует 30 минут. В команде зашиты
        отпечаток ЦС хаба <span class="mono">${esc(String(r.ca_pin || "").slice(0, 16))}…</span> и хэш скрипта: если по пути что-то подменят, установка
        остановится. Передавайте команду целиком и не публикуйте её.</div>`);
  },

  setEnrollOs(os) { this.enrollOs = os === "unix" ? "unix" : "windows"; this.showEnroll(); },

  async shareEnroll() {
    const r = this.enroll; if (!r) return;
    const cmd = r.commands[this.enrollOs === "unix" ? "unix" : "windows"];
    if (navigator.share) {
      try { await navigator.share({ title: "BlackFox: команда установки узла", text: cmd }); return; } catch (e) { if (e && e.name === "AbortError") return; }
    }
    this.copy(cmd);
    UI.toast("Команда скопирована — вставьте её в сообщение", "", 2500);
  },

  /** Выпущенные коды: состояние и отзыв. Самих кодов хаб не хранит — показываются последние четыре знака. */
  async enrollCodes() {
    let r;
    try { r = await api("/api/nodes/enroll_codes", {}); }
    catch (e) { UI.toast("Не удалось получить коды: " + esc(e.message), "err"); return; }
    const names = { issued: "ждёт установки", fetched: "скрипт скачан", claimed: "идёт установка", consumed: "использован", expired: "истёк", revoked: "отозван" };
    const rows = (r.codes || []).map(c => `<div class="sec-item ${c.state === "consumed" ? "good" : (c.state === "expired" || c.state === "revoked") ? "" : "warn"}">
        <span class="mono">…${esc(c.hint || "")}</span>
        <span class="grow">${esc(names[c.state] || c.state)}${c.node_id ? " → <b>" + esc(c.node_id) + "</b>" : ""}${c.note ? " · " + esc(c.note) : ""}
          <span class="muted small"> · ${esc(c.trust === "owner" ? "мой ПК" : "узел знакомого")} · до ${esc(String(c.expires_at || "").replace("T", " ").slice(5, 16))}</span></span>
        ${["issued", "fetched", "claimed"].includes(c.state) ? `<button class="btn sm ghost" onclick="Connect.revokeEnroll(${jsArg(c.code_id)})">Отозвать</button>` : ""}</div>`).join("");
    UI.info("Коды установки узлов", rows ? `<div style="display:flex;flex-direction:column;gap:5px">${rows}</div>`
      : '<div class="muted small">Кодов нет. «Добавить узел» выпустит код и покажет команду установки.</div>');
  },

  async revokeEnroll(codeId) {
    try { await api("/api/nodes/enroll_code/revoke", { code_id: codeId }); }
    catch (e) { UI.toast("Не удалось отозвать: " + esc(e.message), "err"); return; }
    UI.toast("Код отозван", "", 2000);
    this.enrollCodes();
  },

  async discover() {
    this.busy = true; this.render();
    try { this.devices = await api("/api/admin/discover", {}); }
    catch (e) { UI.toast("Поиск не удался: " + esc(e.message), "err"); }
    this.busy = false; this.render();
  },

  devicesHtml() {
    const d = this.devices; if (!d) return "";
    if (!d.devices.length) return '<div class="tel-hint">В тейлнете нет других устройств. Установите Tailscale на новую машину и войдите в ту же сеть.</div>';
    const rows = d.devices.map(x => {
      const st = x.is_hub ? '<span class="badge">хаб</span>' : x.online ? '<span class="dot online"></span> online' : `<span class="dot offline"></span> ${x.last_seen ? "был " + fmtDate(x.last_seen) : "offline"}`;
      const ag = x.agent ? (x.agent.ok ? `✅ агент v${esc(String(x.agent.version || ""))}<div class="muted" style="font-size:10px">${esc([x.agent.cpu, x.agent.ram_gb ? x.agent.ram_gb + " ГБ" : "", ...(x.agent.gpus || []).map(g => `${g.name} ${g.vram_gb} ГБ`)].filter(Boolean).join(" · "))}</div>` : `⚠️ порт открыт, но: ${esc(x.agent.error || "")}`) : (x.online ? '<span class="muted">нет</span>' : "—");
      const llm = x.llm_ports.length ? x.llm_ports.map(pt => `<div><b>:${pt.port}</b> ${esc(pt.label)}${pt.kind ? " · " + esc(pt.kind) : ""}${pt.error ? ` <span class="muted">(${esc(pt.error)})</span>` : ` · моделей: ${pt.models.length}`}</div>`).join("") : (x.online ? '<span class="muted">не найдено</span>' : "—");
      const nodes = x.nodes.length ? x.nodes.map(k => `<span class="chip on">${State.nodes[k] ? State.nodes[k].avatar + " " + esc(State.nodes[k].name) : esc(k)}</span>`).join(" ") : '<span class="muted">—</span>';
      const mobile = /android|ios/i.test(x.os || "");
      const actions = x.is_hub || mobile ? (mobile ? '<span class="muted small">телефон/планшет — только клиент</span>' : "") : `
        ${!x.agent || !x.agent.ok ? `<button class="btn sm" title="Одноразовый ключ и команда установки агента для этой машины" onclick='Agent.install(${JSON.stringify({ name: x.hostname, agent_url: "http://" + x.ip + ":" + d.agent_port })})'>📡 Агент</button>` : ""}
        ${x.llm_ports.map(pt => `<button class="btn sm primary" onclick='Settings.openAddNode(${JSON.stringify({ endpoint: pt.endpoint, agent_url: "http://" + x.ip + ":" + d.agent_port, name: x.hostname })})'>➕ Узел :${pt.port}</button>`).join(" ")}
        ${x.online && !x.llm_ports.length ? `<button class="btn sm ghost" onclick='Settings.openAddNode(${JSON.stringify({ endpoint: "http://" + x.ip + ":1234", agent_url: "http://" + x.ip + ":" + d.agent_port, name: x.hostname })})'>➕ Узел (адрес вручную)</button>` : ""}`;
      return `<tr><td><b>${esc(x.hostname || "?")}</b><div class="muted" style="font-size:10px">${esc(x.os || "")} · <span class="mono">${esc(x.ip || "")}</span></div></td><td class="small">${st}</td><td class="small">${ag}</td><td class="small">${llm}</td><td class="small">${nodes}</td><td class="small" style="white-space:nowrap">${actions}</td></tr>`;
    }).join("");
    return `<div style="overflow-x:auto"><table class="tbl"><thead><tr><th>Устройство</th><th>Статус</th><th>Агент</th><th>LLM-сервер</th><th>Узлы</th><th></th></tr></thead><tbody>${rows}</tbody></table></div>
      <div class="small muted" style="margin-top:6px">Обновлено ${esc(d.ts || "")}. Порты проверяются: 1234/1235 LM Studio, 8080 llama-server, 11434 Ollama, 8000 vLLM. Если сервер запущен, но не найден — в его настройках должно быть включено «Serve on local network» (LM Studio) или привязка к 0.0.0.0.</div>`;
  },

  shareText() {
    const i = this.info, p = i.primary;
    const text = `Платформа BlackFox AI Workstation
Адрес: ${p.url}

1. Установите Tailscale (tailscale.com/download) и войдите в сеть ${i.tailnet || "администратора"} — приглашение пришлёт администратор.
2. Откройте адрес выше в браузере. На телефоне можно добавить на домашний экран: Android — меню браузера → «Установить приложение», iPhone — «Поделиться» → «На экран Домой».
3. Пароль для входа спросите у администратора.`;
    UI.info("Инструкция для нового пользователя", `<textarea class="mono" style="width:100%;min-height:190px" readonly>${esc(text)}</textarea>
      <div class="row" style="margin-top:8px"><button class="btn primary" onclick="Connect.copy(${JSON.stringify(text).replace(/'/g, "&#39;")},this)">📋 Скопировать текст</button>${navigator.share ? `<button class="btn" onclick='navigator.share({title:"BlackFox AI Workstation",text:${JSON.stringify(text)}})'>📤 Поделиться</button>` : ""}</div>`);
  },
};
