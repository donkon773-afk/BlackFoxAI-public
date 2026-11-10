// ---------------------------------------------------------------------------
// Справочник команд режима «$ Shell» консоли «Терминала» (расширение объекта Con из term_console.js).
// Хаб выполняет на узле с «Агентом ПК» любую команду, кроме установки агента BlackFox (tool_block_reason
// в hub_server.py), поэтому справочник — подборка полезных команд с пояснениями, а не белый список.
// Команда из справочника только вставляется в строку ввода — запускает её пользователь (Enter).
// Уровни: read — только смотрит; change — меняет состояние узла; danger — может оборвать связь
// с хабом или потерять данные.
// ---------------------------------------------------------------------------
Object.assign(Con, {
  refQ: "",
  refCat: "",
  REF_LEVEL: { read: ["ok", "только смотрит"], change: ["warn", "меняет систему"], danger: ["err", "опасно"] },
  REF_CATS: [["sys", "🖥 Система"], ["cpu", "🧮 Процессор и память"], ["gpu", "🎮 Видеокарта и модели"], ["disk", "💾 Диски и файлы"],
    ["proc", "⚙ Процессы и службы"], ["net", "🌐 Сеть"], ["ts", "🔒 Tailscale"], ["py", "🐍 Python и пакеты"], ["power", "⏻ Питание"]],
  // ps — PowerShell, cmd — cmd.exe, bash — Linux/macOS; отсутствующая оболочка — команды для неё нет
  SHELL_REF: [
    { c: "sys", t: "Сведения о системе", d: "Версия ОС, процессор, объём памяти.", l: "read",
      ps: "Get-ComputerInfo | Select-Object OsName, OsVersion, CsProcessors, CsTotalPhysicalMemory", cmd: "systeminfo", bash: "uname -a; cat /etc/os-release 2>/dev/null || sw_vers" },
    { c: "sys", t: "Имя машины и пользователь", d: "От чьего имени агент выполняет команды.", l: "read",
      ps: "hostname; whoami", cmd: "hostname & whoami", bash: "hostname; whoami" },
    { c: "sys", t: "Время работы без перезагрузки", d: "Сколько узел работает с последнего включения.", l: "read",
      ps: "(Get-Date) - (Get-CimInstance Win32_OperatingSystem).LastBootUpTime", cmd: "systeminfo | find \"Boot Time\"", bash: "uptime" },
    { c: "sys", t: "Текущая папка", d: "Каждая команда запускается заново из рабочей папки агента — переход cd не сохраняется между командами.", l: "read",
      ps: "Get-Location", cmd: "cd", bash: "pwd" },
    { c: "sys", t: "Переменные окружения", d: "Все переменные среды процесса агента. Осторожно: среди них бывают ключи.", l: "read",
      ps: "Get-ChildItem Env: | Sort-Object Name", cmd: "set", bash: "env | sort" },
    { c: "cpu", t: "Процессор и его загрузка", d: "Модель процессора, число ядер и загрузка в процентах.", l: "read",
      ps: "Get-CimInstance Win32_Processor | Select-Object Name, NumberOfCores, LoadPercentage", cmd: "wmic cpu get Name,NumberOfCores,LoadPercentage",
      bash: "top -bn1 2>/dev/null | head -15 || top -l 1 | head -15" },
    { c: "cpu", t: "Свободная память", d: "Сколько оперативной памяти занято и свободно.", l: "read",
      ps: "Get-CimInstance Win32_OperatingSystem | Select-Object @{n='ВсегоГБ';e={[math]::Round($_.TotalVisibleMemorySize/1MB,1)}}, @{n='СвободноГБ';e={[math]::Round($_.FreePhysicalMemory/1MB,1)}}",
      cmd: "systeminfo | findstr /C:\"Memory\"", bash: "free -h 2>/dev/null || vm_stat" },
    { c: "gpu", t: "Состояние видеокарты", d: "Полный отчёт NVIDIA: загрузка, память, температура, процессы.", l: "read",
      ps: "nvidia-smi", cmd: "nvidia-smi", bash: "nvidia-smi" },
    { c: "gpu", t: "Видеокарта коротко", d: "Одна строка на карту: имя, температура, загрузка, занятая и общая память.", l: "read",
      ps: "nvidia-smi --query-gpu=name,temperature.gpu,utilization.gpu,memory.used,memory.total --format=csv",
      cmd: "nvidia-smi --query-gpu=name,temperature.gpu,utilization.gpu,memory.used,memory.total --format=csv",
      bash: "nvidia-smi --query-gpu=name,temperature.gpu,utilization.gpu,memory.used,memory.total --format=csv" },
    { c: "gpu", t: "Кто занял видеопамять", d: "Процессы на видеокарте и сколько памяти каждый держит.", l: "read",
      ps: "nvidia-smi --query-compute-apps=pid,process_name,used_memory --format=csv", cmd: "nvidia-smi --query-compute-apps=pid,process_name,used_memory --format=csv",
      bash: "nvidia-smi --query-compute-apps=pid,process_name,used_memory --format=csv" },
    { c: "gpu", t: "LM Studio: загруженные модели", d: "Какие модели сейчас в памяти LM Studio.", l: "read", ps: "lms ps", cmd: "lms ps", bash: "lms ps" },
    { c: "gpu", t: "LM Studio: скачанные модели", d: "Все модели на диске узла.", l: "read", ps: "lms ls", cmd: "lms ls", bash: "lms ls" },
    { c: "gpu", t: "LM Studio: сервер", d: "Запущен ли сервер LM Studio и на каком порту.", l: "read", ps: "lms server status", cmd: "lms server status", bash: "lms server status" },
    { c: "gpu", t: "LM Studio: выгрузить все модели", d: "Освобождает видеопамять. Узел перестанет отвечать, пока модель не загрузят снова.", l: "change",
      ps: "lms unload --all", cmd: "lms unload --all", bash: "lms unload --all" },
    { c: "gpu", t: "Модели, которые видит API", d: "Список моделей OpenAI-совместимого сервера на узле (LM Studio — порт 1234).", l: "read",
      ps: "Invoke-RestMethod http://127.0.0.1:1234/v1/models | ConvertTo-Json -Depth 4", cmd: "curl -s http://127.0.0.1:1234/v1/models", bash: "curl -s http://127.0.0.1:1234/v1/models" },
    { c: "gpu", t: "Ollama: модели", d: "Скачанные (list) и загруженные в память (ps) модели Ollama.", l: "read",
      ps: "ollama list; ollama ps", cmd: "ollama list & ollama ps", bash: "ollama list; ollama ps" },
    { c: "disk", t: "Свободное место на дисках", d: "Размер и свободное место каждого диска.", l: "read",
      ps: "Get-PSDrive -PSProvider FileSystem | Select-Object Name, @{n='ЗанятоГБ';e={[math]::Round($_.Used/1GB,1)}}, @{n='СвободноГБ';e={[math]::Round($_.Free/1GB,1)}}",
      cmd: "wmic logicaldisk get Caption,FreeSpace,Size", bash: "df -h" },
    { c: "disk", t: "Содержимое папки", d: "Файлы и папки, включая скрытые. Замените путь на нужный.", l: "read",
      ps: "Get-ChildItem -Force C:\\", cmd: "dir /a C:\\", bash: "ls -la ~" },
    { c: "disk", t: "Размер папки", d: "Сколько гигабайт занимает папка со всеми вложенными. На больших папках работает долго.", l: "read",
      ps: "[math]::Round((Get-ChildItem -Recurse -File -ErrorAction SilentlyContinue $HOME\\Downloads | Measure-Object Length -Sum).Sum / 1GB, 2)",
      bash: "du -sh ~/Downloads" },
    { c: "disk", t: "Найти файлы моделей", d: "Ищет файлы .gguf в домашней папке пользователя.", l: "read",
      ps: "Get-ChildItem $HOME -Recurse -Filter *.gguf -ErrorAction SilentlyContinue | Select-Object FullName, @{n='ГБ';e={[math]::Round($_.Length/1GB,2)}}",
      cmd: "dir /s /b %USERPROFILE%\\*.gguf", bash: "find ~ -name '*.gguf' 2>/dev/null" },
    { c: "disk", t: "Последние строки файла", d: "Хвост лога: последние 50 строк. Замените путь.", l: "read",
      ps: "Get-Content .\\file.log -Tail 50", bash: "tail -n 50 file.log" },
    { c: "proc", t: "Самые тяжёлые процессы", d: "15 процессов, которые занимают больше всего памяти.", l: "read",
      ps: "Get-Process | Sort-Object WS -Descending | Select-Object -First 15 Name, Id, @{n='МБ';e={[int]($_.WS/1MB)}}",
      cmd: "tasklist /fi \"memusage gt 200000\"", bash: "ps aux --sort=-%mem 2>/dev/null | head -15 || ps aux -m | head -15" },
    { c: "proc", t: "Найти процесс по имени", d: "Запущен ли, например, python, и с каким номером (PID).", l: "read",
      ps: "Get-Process -Name python* | Select-Object Name, Id, StartTime", cmd: "tasklist | findstr /i python", bash: "pgrep -fl python" },
    { c: "proc", t: "Завершить процесс", d: "Останавливает процесс по номеру PID. Если это агент BlackFox или LM Studio — узел пропадёт из кластера.", l: "danger",
      ps: "Stop-Process -Id 1234", cmd: "taskkill /PID 1234", bash: "kill 1234" },
    { c: "proc", t: "Работающие службы", d: "Службы, которые сейчас запущены.", l: "read",
      ps: "Get-Service | Where-Object Status -eq Running | Select-Object Name, DisplayName", cmd: "net start",
      bash: "systemctl list-units --type=service --state=running 2>/dev/null || launchctl list | head -40" },
    { c: "proc", t: "Программы в автозагрузке", d: "Что стартует вместе с Windows.", l: "read",
      ps: "Get-CimInstance Win32_StartupCommand | Select-Object Name, Command, Location" },
    { c: "net", t: "IP-адреса узла", d: "Адреса всех сетевых интерфейсов.", l: "read",
      ps: "Get-NetIPAddress -AddressFamily IPv4 | Select-Object InterfaceAlias, IPAddress", cmd: "ipconfig", bash: "ip -4 addr 2>/dev/null || ifconfig" },
    { c: "net", t: "Пинг адреса", d: "Доходят ли пакеты и с какой задержкой.", l: "read",
      ps: "Test-Connection 8.8.8.8 -Count 4", cmd: "ping -n 4 8.8.8.8", bash: "ping -c 4 8.8.8.8" },
    { c: "net", t: "Открыт ли порт", d: "Проверка соединения с портом, например с хабом (8765).", l: "read",
      ps: "Test-NetConnection 127.0.0.1 -Port 8765 | Select-Object ComputerName, RemotePort, TcpTestSucceeded", bash: "nc -zv 127.0.0.1 8765" },
    { c: "net", t: "Кто слушает порты", d: "Открытые на узле порты и номера процессов, которые их держат.", l: "read",
      ps: "Get-NetTCPConnection -State Listen | Sort-Object LocalPort | Select-Object LocalAddress, LocalPort, OwningProcess",
      cmd: "netstat -ano | findstr LISTENING", bash: "ss -tlnp 2>/dev/null || lsof -iTCP -sTCP:LISTEN -n -P" },
    { c: "net", t: "Адрес по имени (DNS)", d: "Какой IP соответствует имени сайта или узла.", l: "read",
      ps: "Resolve-DnsName example.com", cmd: "nslookup example.com", bash: "nslookup example.com" },
    { c: "net", t: "Маршрут до адреса", d: "Через какие узлы сети идут пакеты. Работает до минуты.", l: "read",
      ps: "Test-NetConnection 8.8.8.8 -TraceRoute", cmd: "tracert -d 8.8.8.8", bash: "traceroute -n 8.8.8.8" },
    { c: "ts", t: "Tailscale: устройства сети", d: "Все машины в сети Tailscale и их состояние.", l: "read", ps: "tailscale status", cmd: "tailscale status", bash: "tailscale status" },
    { c: "ts", t: "Tailscale: адрес узла", d: "IPv4-адрес этой машины в сети Tailscale.", l: "read", ps: "tailscale ip -4", cmd: "tailscale ip -4", bash: "tailscale ip -4" },
    { c: "ts", t: "Tailscale: пинг машины", d: "Прямая проверка связи до другой машины сети по её имени.", l: "read",
      ps: "tailscale ping desktop-cp6qk7u", cmd: "tailscale ping desktop-cp6qk7u", bash: "tailscale ping desktop-cp6qk7u" },
    { c: "ts", t: "Tailscale: качество сети", d: "Задержки до серверов Tailscale и тип соединения.", l: "read", ps: "tailscale netcheck", cmd: "tailscale netcheck", bash: "tailscale netcheck" },
    { c: "ts", t: "Tailscale: отключить", d: "Узел выпадет из сети Tailscale — хаб потеряет с ним связь, вернуть можно только на самой машине.", l: "danger",
      ps: "tailscale down", cmd: "tailscale down", bash: "tailscale down" },
    { c: "py", t: "Версия Python", d: "Какой Python доступен агенту.", l: "read", ps: "python --version", cmd: "python --version", bash: "python3 --version" },
    { c: "py", t: "Установленные пакеты Python", d: "Список пакетов pip с версиями.", l: "read", ps: "python -m pip list", cmd: "python -m pip list", bash: "python3 -m pip list" },
    { c: "py", t: "Доступные обновления программ", d: "Какие программы winget может обновить (только показывает).", l: "read", ps: "winget upgrade", cmd: "winget upgrade" },
    { c: "power", t: "Перезагрузка через минуту", d: "Машина перезагрузится; хаб потеряет узел, пока агент не стартует снова.", l: "danger",
      ps: "shutdown /r /t 60", cmd: "shutdown /r /t 60", bash: "sudo shutdown -r +1" },
    { c: "power", t: "Отменить перезагрузку", d: "Отменяет запланированное выключение или перезагрузку.", l: "change",
      ps: "shutdown /a", cmd: "shutdown /a", bash: "sudo shutdown -c" },
  ],
  REF_SH: { powershell: "ps", cmd: "cmd", bash: "bash" },

  // Отбор по оболочке, разделу и строке поиска (без учёта регистра, по названию, описанию и команде).
  refFind(shell, cat, q) {
    const k = this.REF_SH[shell] || "ps", words = String(q || "").toLowerCase().split(/\s+/).filter(Boolean);
    return this.SHELL_REF.map((e, i) => ({ e, i })).filter(({ e }) => {
      if (cat && e.c !== cat) return false;
      const hay = (e.t + " " + e.d + " " + (e[k] || "") + " " + (e.ps || "") + " " + (e.cmd || "") + " " + (e.bash || "")).toLowerCase();
      return words.every(w => hay.includes(w));
    });
  },

  refListHtml() {
    const k = this.REF_SH[this.shell] || "ps", found = this.refFind(this.shell, this.refCat, this.refQ);
    if (!found.length) return `<div class="small muted">Ничего не нашлось. Попробуйте другое слово или раздел «все».</div>`;
    let last = "", h = "";
    for (const { e, i } of found) {
      if (e.c !== last) { last = e.c; h += `<div class="crf-cat">${esc((this.REF_CATS.find(c => c[0] === e.c) || [0, e.c])[1])}</div>`; }
      const lv = this.REF_LEVEL[e.l] || this.REF_LEVEL.read, cmd = e[k];
      const other = cmd ? "" : ["ps", "cmd", "bash"].filter(s => e[s]).map(s => ({ ps: "powershell", cmd: "cmd", bash: "bash" })[s]).join(", ");
      h += `<div class="crf-it"><div class="crf-h"><b>${esc(e.t)}</b><span class="badge ${lv[0]}">${esc(lv[1])}</span></div>` +
        `<div class="small muted">${esc(e.d)}</div>` +
        (cmd ? `<div class="crf-cmd"><code class="mono">${esc(cmd)}</code><button type="button" class="btn sm" data-ref="ins" data-i="${i}" title="Вставить в строку ввода — выполнится только по Enter">↧ В строку</button></div>`
          : `<div class="small muted">Для ${esc(this.shell)} команды нет — есть для: ${esc(other)}.</div>`) + `</div>`;
    }
    return h;
  },

  refHtml() {
    const cats = [["", "все"]].concat(this.REF_CATS);
    return `<div class="crf"><div class="cfe-head"><b>❓ Справка терминала</b><span class="grow"></span>` +
      `<button type="button" class="btn sm ghost" data-ref="close" aria-label="Закрыть справку" title="Закрыть">×</button></div>` +
      this.guideHtml() +
      `<details class="crf-sec" open><summary><b>📖 Команды Shell · ${esc(this.shell)}</b> <span class="small muted">(${this.SHELL_REF.length})</span></summary>` +
      `<div class="seg mini crf-sh">` + Object.keys(this.SHELLS).map(s => `<button type="button" data-shell="${s}" class="${this.shell === s ? "active" : ""}">${s}</button>`).join("") + `</div>` +
      `<div class="small muted crf-note">Хаб выполняет на узле с «Агентом ПК» любую команду, кроме установки агента BlackFox. Команды идут без окна и без ввода с клавиатуры, ` +
      `с ограничением по времени; интерактивные программы (редакторы, запросы пароля) зависнут до таймаута. Кнопка «↧ В строку» только вставляет команду — запускаете вы.</div>` +
      `<input type="search" data-rq="" placeholder="Поиск: диск, порт, gpu, модель…" value="${esc(this.refQ)}" aria-label="Поиск по справочнику">` +
      `<div class="crf-cats">` + cats.map(([c, l]) => `<button type="button" class="chip${this.refCat === c ? " on" : ""}" data-ref="cat" data-c="${c}">${esc(l)}</button>`).join("") + `</div>` +
      `<div class="crf-list" id="conRefList">${this.refListHtml()}</div></details></div>`;
  },

  // Разворачиваемые разделы о самой консоли: режимы (MODES + HINTS) и клавиши ввода.
  KEYS_REF: [["Enter", "отправить вопрос или выполнить команду"], ["Shift+Enter", "новая строка в поле ввода"],
    ["↑ / ↓", "предыдущие и следующие запросы; в режиме Shell — своя история команд. В набранном тексте стрелки двигают курсор"],
    ["🧹", "убрать с экрана завершённые обмены"], ["❓ Справка", "открыть и закрыть эту панель"]],
  guideHtml() {
    const modes = this.MODES.map(([m, label, tip]) =>
      `<div class="crf-it"><div class="crf-h"><b>${esc(label)}</b>${this.mode === m ? '<span class="badge ok">сейчас</span>' : ""}</div>` +
      `<div class="small">${esc(tip)}</div><div class="small muted">${esc(this.HINTS[m] || "")}</div></div>`).join("");
    const keys = this.KEYS_REF.map(([k, d]) => `<div class="crf-it"><code class="mono">${esc(k)}</code> <span class="small">— ${esc(d)}</span></div>`).join("");
    return `<details class="crf-sec"><summary><b>🧭 Режимы консоли</b></summary>${modes}</details>` +
      `<details class="crf-sec"><summary><b>⌨ Клавиши</b></summary>${keys}</details>`;
  },

  refQuery(v) {
    this.refQ = String(v || "").slice(0, 80);
    const box = this.dom("conRefList");
    if (box) box.innerHTML = this.refListHtml();         // только список: поле поиска не теряет фокус
  },

  refAct(a, el) {
    if (a === "toggle") { this.side = this.side === "ref" ? "" : "ref"; this.renderSide(); this.render(); return; }
    if (a === "close") { this.side = ""; this.renderSide(); this.render(); return; }
    if (a === "cat") { this.refCat = el.dataset.c || ""; this.renderSide(); return; }
    if (a === "ins") {
      const e = this.SHELL_REF[Number(el.dataset.i)], cmd = e && e[this.REF_SH[this.shell] || "ps"];
      if (!cmd) return;
      if (this.mode !== "shell") this.setMode("shell");     // команда из справки имеет смысл только в Shell
      const ta = this.dom("conIn");
      if (!ta) return;
      ta.value = cmd;
      this.autosize();
      ta.focus();
      this.toast("Команда вставлена — проверьте её и нажмите Enter", "", 1600);
    }
  },
});
