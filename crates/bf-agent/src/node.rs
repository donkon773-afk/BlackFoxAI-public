use crate::{actions::*, metrics::*, screen, store::*, wire::*};
use anyhow::{Context, Result, bail, ensure};
use std::{
    collections::{HashMap, VecDeque},
    fs::{File, OpenOptions},
    io::Write,
    net::{TcpListener, UdpSocket},
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant, SystemTime},
};
pub fn admin() -> bool {
    unsafe { windows_sys::Win32::UI::Shell::IsUserAnAdmin() != 0 }
}
#[derive(Clone, Copy, PartialEq, Eq, Debug, serde::Serialize, serde::Deserialize)]
pub enum Access {
    Monitor,
    Full,
    /// Собственный ПК владельца: полный доступ, экран и управление без запросов на каждое
    /// действие. Нужен узлу без монитора, где подтверждать некому. Выдаёт только
    /// локальный администратор этого ПК.
    Owner,
}
impl Access {
    pub fn full(self) -> bool {
        matches!(self, Access::Full | Access::Owner)
    }
    pub fn label(self) -> &'static str {
        match self {
            Access::Monitor => "мониторинг",
            Access::Full => "полный доступ",
            Access::Owner => "владелец",
        }
    }
}
/// Кто подтверждает входящие запросы, которым нужен ответ человека.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Confirm {
    /// Окно OnePC: запрос встаёт в очередь `prompts`, человек отвечает в окне.
    Window,
    /// Фоновый узел без окна: подтверждать некому. Выполняется только то, что уже
    /// разрешено грантами профиля (владельцу — всё, полному доступу — без вопросов
    /// только чтение), новое сопряжение и любое действие с вопросом отклоняются
    /// с записью в audit.log.
    Deny,
    /// Консоль `bf-agent --pair`: в очередь `prompts` попадают только запросы сопряжения,
    /// на них отвечает человек у консоли; всё остальное, что требует подтверждения,
    /// отклоняется, как без окна.
    Console,
}
/// Ответ узла тому, кто ещё не сопряжён: клиенты узнают по нему «нужно сопряжение».
pub const NEED_PAIRING: &str = "Сначала сопряжение";
pub struct Prompt {
    pub key: Key,
    pub source: String,
    pub request: String,
    pub pairing: bool,
    pub answer: mpsc::Sender<Option<Access>>,
    pub since: Instant,
}
pub struct Node {
    pub id: Identity,
    pub stats: Mutex<Stats>,
    pub grants: Mutex<HashMap<Key, (Access, String)>>,
    pub prompts: Mutex<VecDeque<Prompt>>,
    log: Mutex<File>,
    pub events: Mutex<VecDeque<String>>,
    active: AtomicUsize,
    profile: std::path::PathBuf,
    pub tool: Mutex<Option<(String, Vec<String>)>>,
    /// Постоянный профиль: ключ, разрешения, сохранённые ПК, настройки.
    pub state: Mutex<State>,
    /// Сколько сейчас идёт трансляций экрана и сеансов управления этим ПК.
    pub streams: AtomicUsize,
    pub confirm: Confirm,
    /// Действия машины (бывший агент BlackFox Link): rpc-server, питание, брандмауэр…
    pub machine: crate::machine::Agent,
}
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Peer {
    pub addr: Addr,
    pub key: Key,
}
impl Node {
    /// Узел с окном: запросы на подтверждение показывает OnePC.
    pub fn start(addr: Addr, profile: &Path) -> Result<Arc<Self>> {
        Self::start_with(addr, profile, Confirm::Window)
    }
    pub fn start_with(addr: Addr, profile: &Path, confirm: Confirm) -> Result<Arc<Self>> {
        Self::start_host(addr, profile, confirm, Arc::new(crate::machine::RealHost))
    }
    /// Узел с прослойкой `host` для действий машины: в тестах — `machine::Fake`, которая
    /// ничего в Windows не меняет.
    pub fn start_host(
        addr: Addr,
        profile: &Path,
        confirm: Confirm,
        host: Arc<dyn crate::machine::Host>,
    ) -> Result<Arc<Self>> {
        let prefix = interfaces()
            .into_iter()
            .find(|(ip, _)| ip == addr.ip())
            .context("Выберите свой частный IPv4")?
            .1;
        ensure!(
            addr.ip().is_loopback() || admin(),
            "LAN требует локального запуска администратором"
        );
        let mut state = State::load(profile)?;
        let secret = match state.secret.clone() {
            Some(s) => s,
            None => {
                let s = generate()?;
                state.secret = Some(s.clone());
                state.save(profile)?;
                s
            }
        };
        let grants = state
            .trusted
            .iter()
            .filter_map(|t| Some((decode(&t.key).ok()?, (t.access, t.source.clone()))))
            .collect();
        let tcp = TcpListener::bind(addr)?;
        let std::net::SocketAddr::V4(addr) = tcp.local_addr()? else {
            bail!("IPv4")
        };
        let udp = UdpSocket::bind(addr)?;
        tcp.set_nonblocking(true)?;
        udp.set_read_timeout(Some(Duration::from_millis(250)))?;
        std::fs::create_dir_all(profile)?;
        let log = OpenOptions::new()
            .create(true)
            .append(true)
            .open(profile.join("audit.log"))?;
        let node = Arc::new(Self {
            id: Identity::with_secret(addr, prefix, secret)?,
            stats: Mutex::default(),
            grants: Mutex::new(grants),
            prompts: Mutex::default(),
            log: Mutex::new(log),
            events: Mutex::default(),
            active: AtomicUsize::new(0),
            profile: profile.to_owned(),
            tool: Mutex::default(),
            state: Mutex::new(state),
            streams: AtomicUsize::new(0),
            confirm,
            machine: crate::machine::Agent::new(profile, host),
        });
        node.audit(&match confirm {
            Confirm::Window => format!("Старт {addr}"),
            Confirm::Deny => format!("Старт {addr} без окна"),
            Confirm::Console => format!("Старт {addr} для сопряжения в консоли"),
        })?;
        let weak = Arc::downgrade(&node);
        thread::spawn(move || {
            let mut meter = Meter::new();
            while let Some(n) = weak.upgrade() {
                *n.stats.lock().unwrap() = meter.sample();
                drop(n);
                thread::sleep(Duration::from_secs(1));
            }
        });
        let weak = Arc::downgrade(&node);
        thread::spawn(move || {
            let mut buf = [0; 256];
            loop {
                let packet = udp.recv_from(&mut buf);
                let Some(n) = weak.upgrade() else { break };
                if let Ok((len, std::net::SocketAddr::V4(from))) = packet
                    && n.id.allows(*from.ip())
                    && let Ok(reply) = n.id.answer(&buf[..len])
                {
                    let _ = udp.send_to(&reply, from);
                }
            }
        });
        let weak = Arc::downgrade(&node);
        thread::spawn(move || {
            loop {
                let Some(n) = weak.upgrade() else { break };
                match tcp.accept() {
                    Ok((s, std::net::SocketAddr::V4(a)))
                        if n.id.allows(*a.ip()) && n.active.load(Ordering::Relaxed) < 24 =>
                    {
                        n.active.fetch_add(1, Ordering::Relaxed);
                        thread::spawn(move || {
                            if let Err(e) =
                                n.id.handshake(s, None).and_then(|mut c| n.serve(&mut c, a))
                            {
                                let _ = n.audit(&format!("{a} ошибка {e}"));
                            }
                            n.active.fetch_sub(1, Ordering::Relaxed);
                        });
                    }
                    _ => {
                        drop(n);
                        thread::sleep(Duration::from_millis(2));
                    }
                }
            }
        });
        Ok(node)
    }
    pub fn audit(&self, msg: &str) -> Result<()> {
        let line = format!(
            "{} {}",
            SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)?
                .as_secs(),
            msg.replace(['\r', '\n'], " ")
        );
        writeln!(self.log.lock().unwrap(), "{line}")?;
        let mut events = self.events.lock().unwrap();
        events.push_front(line);
        events.truncate(150);
        Ok(())
    }
    pub fn revoke(&self, key: Key) {
        self.grants.lock().unwrap().remove(&key);
        let k = code(&key);
        let _ = self.remember(|s| s.trusted.retain(|t| t.key != k));
        let _ = self.audit(&format!("Отзыв {k}"));
    }
    /// Изменить постоянный профиль и сразу записать его на диск.
    pub fn remember(&self, change: impl FnOnce(&mut State)) -> Result<()> {
        let mut s = self.state.lock().unwrap();
        change(&mut s);
        s.save(&self.profile)
    }
    /// Открыть долгий поток (экран или ввод): после Ready канал остаётся за вызывающим.
    pub fn open(&self, p: Peer, r: Request) -> Result<Channel> {
        self.audit(&format!("→ {} {} {r:?}", p.addr, code(&p.key)))?;
        let mut c = self.id.connect(p.addr, p.key)?;
        c.put(&r)?;
        match c.get(65536)? {
            Reply::Ready => Ok(c),
            Reply::Error(e) => bail!("{e}"),
            _ => bail!("Неожиданный ответ"),
        }
    }
    fn describe(r: &Request) -> String {
        match r {
            Request::Run(exe, args) => format!("Run({exe:?}, {} арг.)", args.len()),
            Request::Shell(s) => format!("Shell({}, {} знаков)", s.shell, s.cmd.chars().count()),
            _ => format!("{r:?}"),
        }
    }
    fn ask(&self, key: Key, source: String, r: &Request) -> Result<Access> {
        let console_other = self.confirm == Confirm::Console && !matches!(r, Request::Pair);
        if self.confirm == Confirm::Deny || console_other {
            let what = if matches!(r, Request::Pair) {
                "сопряжение".to_string()
            } else {
                Self::describe(r)
            };
            self.audit(&format!(
                "{source} {} отказ без окна: {what} требует подтверждения",
                code(&key)
            ))?;
            bail!("Узел работает без окна: подтверждать некому");
        }
        let (answer, rx) = mpsc::channel();
        self.prompts.lock().unwrap().push_back(Prompt {
            key,
            source,
            request: format!("{r:?}"),
            pairing: matches!(r, Request::Pair),
            answer,
            since: Instant::now(),
        });
        rx.recv_timeout(Duration::from_secs(75))?
            .context("Отклонено владельцем")
    }
    fn serve(&self, c: &mut Channel, addr: Addr) -> Result<()> {
        let key = c.peer;
        let r: Request = c.get(65536)?;
        let label = format!("{} {}", addr.ip(), code(&key));
        let polling = matches!(r, Request::Monitor);
        // опрос состояния (раз в секунды) журнал не засоряет
        let quiet = polling || crate::machine::quiet(&r);
        let stream = matches!(r, Request::Screen(_) | Request::Input);
        if !quiet {
            self.audit(&format!("{label} {}", Self::describe(&r)))?;
        }
        let result = (|| -> Result<Reply> {
            let access = || self.grants.lock().unwrap().get(&key).map(|g| g.0);
            if matches!(r, Request::Pair) {
                let a = if let Some(a) = access() {
                    a
                } else {
                    let a = self.ask(key, addr.to_string(), &r)?;
                    ensure!(
                        !a.full() || admin() || (cfg!(test) && addr.ip().is_loopback()),
                        "Требуются права администратора"
                    );
                    let source = addr.ip().to_string();
                    self.grants.lock().unwrap().insert(key, (a, source.clone()));
                    self.remember(|s| {
                        s.trusted.retain(|t| t.key != code(&key));
                        s.trusted.push(Trusted {
                            key: code(&key),
                            access: a,
                            source,
                        });
                    })?;
                    a
                };
                return Ok(Reply::Ok(format!("{a:?}")));
            }
            ensure!(access().is_some(), "{NEED_PAIRING}");
            if polling {
                return Ok(Reply::Stats(self.stats.lock().unwrap().clone()));
            }
            let check = || {
                ensure!(
                    access().is_some_and(Access::full),
                    "Полный доступ не разрешён"
                );
                Ok(())
            };
            // Владельцу не задаются вопросы на каждое действие: на ПК без монитора их
            // некому подтвердить. Журнал по-прежнему пишется.
            let owner = || access() == Some(Access::Owner);
            if let Some(need) = crate::machine::need(&r) {
                use crate::machine::Need;
                match need {
                    Need::Read => {}
                    Need::Act => {
                        check()?;
                        if !owner() {
                            self.ask(key, addr.to_string(), &r)?;
                            check()?;
                        }
                    }
                    Need::Owner => {
                        ensure!(owner(), "Командная строка доступна только владельцу")
                    }
                }
                let read = need == Need::Read;
                let still = || {
                    ensure!(access().is_some(), "{NEED_PAIRING}");
                    if !read {
                        check()?;
                    }
                    Ok(())
                };
                return crate::machine::ops::execute(&self.machine, c, r, *addr.ip(), still);
            }
            check()?;
            if matches!(r, Request::Screen(_) | Request::Input) {
                let only_owner = || {
                    ensure!(owner(), "Экран и управление доступны только владельцу");
                    Ok(())
                };
                only_owner()?;
                c.put(&Reply::Ready)?;
                self.streams.fetch_add(1, Ordering::Relaxed);
                let result = match r {
                    Request::Screen(o) => screen::serve_screen(c, o, only_owner),
                    _ => screen::serve_input(c, only_owner),
                };
                self.streams.fetch_sub(1, Ordering::Relaxed);
                result?;
                return Ok(Reply::Ok("Сеанс завершён".into()));
            }
            if let Request::Compute(Job::External, size) = r {
                let (exe, args) = self
                    .tool
                    .lock()
                    .unwrap()
                    .clone()
                    .context("Внешняя команда не настроена")?;
                let path = checked(&exe)?;
                ensure!(
                    path.is_file()
                        && path
                            .extension()
                            .is_some_and(|x| x.eq_ignore_ascii_case("exe"))
                );
                ensure!(
                    size <= 1024 * 1024 * 1024,
                    "Вход внешней команды больше 1 ГиБ"
                );
                let run = Request::Run(exe, args.clone());
                self.audit(&format!("{label} {} + input.bin", Self::describe(&run)))?;
                if !owner() {
                    self.ask(
                        key,
                        format!("{addr} · файл {size} байт последним аргументом"),
                        &run,
                    )?;
                }
                check()?;
                let dir = tempfile::tempdir_in(&self.profile)?;
                let input = dir.path().join("input.bin");
                let mut file = File::create_new(&input)?;
                c.put(&Reply::Ready)?;
                receive(c, size, |b| Ok(file.write_all(b)?), check)?;
                drop(file);
                check()?;
                let mut child = std::process::Command::new(path)
                    .args(args)
                    .arg(&input)
                    .spawn()?;
                let start = Instant::now();
                loop {
                    if let Some(status) = child.try_wait()? {
                        return Ok(Reply::Ok(status.to_string()));
                    }
                    if start.elapsed().as_secs() >= 60 || check().is_err() {
                        child.kill()?;
                        child.wait()?;
                        bail!("Время истекло или доступ отозван");
                    }
                    thread::sleep(Duration::from_millis(40));
                }
            }
            if !owner()
                && matches!(
                    r,
                    Request::MakeDir(_)
                        | Request::Delete(_)
                        | Request::Run(..)
                        | Request::Stop(_)
                        | Request::Write(..)
                )
            {
                self.ask(key, addr.to_string(), &r)?;
            }
            execute(c, r, check)
        })();
        let reply = result.unwrap_or_else(|e| Reply::Error(e.to_string()));
        if !quiet {
            let status = match &reply {
                Reply::Error(e) => format!("отказ {e}"),
                Reply::Ok(s) => s.clone(),
                _ => "OK".into(),
            };
            self.audit(&format!("{label} {status}"))?;
        }
        if stream {
            // Клиент закрыл окно экрана: ответ отправлять уже некому.
            let _ = c.put(&reply);
            return Ok(());
        }
        c.put(&reply)
    }
    pub fn call(&self, p: Peer, r: Request, local: &str) -> Result<Reply> {
        if !matches!(r, Request::Monitor) {
            self.audit(&format!(
                "→ {} {} {}",
                p.addr,
                code(&p.key),
                Self::describe(&r)
            ))?;
        }
        let mut c = self.id.connect(p.addr, p.key)?;
        c.put(&r)?;
        let get = |c: &mut Channel| -> Result<Reply> {
            match c.get(32 * 1024 * 1024)? {
                Reply::Error(e) => bail!("{e}"),
                v => Ok(v),
            }
        };
        match (r, get(&mut c)?) {
            (Request::Read(_), Reply::Size(size)) => {
                save(&mut c, local, size, || Ok(()))?;
                get(&mut c)
            }
            (Request::Write(_, size) | Request::Compute(_, size), Reply::Ready) => {
                let mut f = File::open(checked(local)?)?;
                send_file(&mut c, &mut f, size, || Ok(()))?;
                get(&mut c)
            }
            (_, other) => Ok(other),
        }
    }
}
