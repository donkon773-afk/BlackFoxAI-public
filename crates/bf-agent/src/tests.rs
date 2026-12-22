//! Тесты узла (перенесены из OnePC). Тесты окна остались в `onepc/src/tests.rs`.
use crate::{actions::*, jobs, node::*, screen, store::*, wire::*};
use anyhow::{Result, bail};
use std::{fs, net::Ipv4Addr, path::Path, sync::Arc, thread, time::Duration};

fn approve(
    a: &Arc<Node>,
    b: &Arc<Node>,
    p: Peer,
    r: Request,
    file: &str,
    allow: Option<Access>,
) -> Result<Reply> {
    thread::scope(|s| {
        let h = s.spawn(|| a.call(p, r, file));
        for _ in 0..500 {
            if let Some(q) = b.prompts.lock().unwrap().pop_front() {
                assert_eq!(q.key, a.id.key());
                q.answer.send(allow).unwrap();
                break;
            }
            if h.is_finished() {
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        h.join().unwrap()
    })
}
#[test]
#[ignore = "helper process only"]
fn sleeper() {
    thread::sleep(Duration::from_secs(40));
}

#[test]
fn loopback() -> Result<()> {
    let root = tempfile::Builder::new()
        .prefix("onepc-")
        .tempdir_in(test_root()?)?;
    let dir = root.path();
    let start = |name: &str| Node::start(Addr::new(Ipv4Addr::LOCALHOST, 0), &dir.join(name));
    let (a, b, c) = (start("A")?, start("B")?, start("C")?);
    let peer = |n: &Node| Peer {
        addr: n.id.addr,
        key: n.id.key(),
    };
    let (pb, pc) = (peer(&b), peer(&c));
    println!("A {} B {} C {}", a.id.addr, pb.addr, pc.addr);
    assert_eq!(decode(&code(&pb.key))?, pb.key);
    assert!(decode("bad").is_err());
    assert!(checked(&format!("{}\\NUL.txt", dir.display())).is_err());
    assert_eq!(a.id.discover(pb.key, pb.addr.port())?, pb.addr);
    assert!(!a.id.allows(Ipv4Addr::new(10, 0, 0, 1)));
    assert!(
        a.call(
            Peer {
                addr: pb.addr,
                key: pc.key
            },
            Request::Pair,
            ""
        )
        .is_err()
    );
    assert!(a.call(pb, Request::Monitor, "").is_err());
    assert!(approve(&a, &b, pb, Request::Pair, "", None).is_err());
    approve(&a, &b, pb, Request::Pair, "", Some(Access::Monitor))?;
    assert!(a.call(pb, Request::Processes, "").is_err());
    b.revoke(a.id.key());
    for n in [&b, &c] {
        approve(&a, n, peer(n), Request::Pair, "", Some(Access::Full))?;
    }
    let path = |f: &str| dir.join(f).display().to_string().replace('/', "\\");
    let src = path("A/исходник.bin");
    let dst = path("B/test.bin");
    let copy = path("A/copy.bin");
    let bytes = vec![87; BLOCK * 4 + 27];
    fs::write(&src, &bytes)?;
    let write = Request::Write(dst.clone(), bytes.len() as u64);
    approve(&a, &b, pb, write.clone(), &src, Some(Access::Full))?;
    assert!(approve(&a, &b, pb, write, &src, Some(Access::Full)).is_err());
    a.call(pb, Request::Read(dst.clone()), &copy)?;
    assert_eq!(fs::read(copy)?, bytes);
    let Reply::Entries(rows) = a.call(pb, Request::List(path("B")), "")? else {
        bail!("list")
    };
    assert!(rows.iter().any(|(p, _)| p.ends_with("test.bin")));
    assert!(checked(r"C:\..\bad").is_err() && checked(r"\\server\share").is_err());
    fs::create_dir_all(path("A/input/sub"))?;
    fs::write(path("A/input/sub/test.bin"), &bytes)?;
    thread::scope(|scope| -> Result<()> {
        let handle =
            scope.spawn(|| crate::tree::copy(&a, pb, path("A/input"), path("B/output"), true));
        while !handle.is_finished() {
            if let Some(q) = b.prompts.lock().unwrap().pop_front() {
                q.answer.send(Some(Access::Full)).unwrap();
            }
            thread::sleep(Duration::from_millis(5));
        }
        handle.join().unwrap()?;
        Ok(())
    })?;
    crate::tree::copy(&a, pb, path("A/result"), path("B/output"), false)?;
    assert_eq!(fs::read(path("A/result/sub/test.bin"))?, bytes);
    let empty = path("B/empty");
    fs::write(&empty, [])?;
    a.call(pb, Request::Read(empty), &path("A/empty"))?;
    assert_eq!(fs::metadata(path("A/empty"))?.len(), 0);
    let delete = Request::Delete(dst.clone());
    assert!(approve(&a, &b, pb, delete.clone(), "", None).is_err());
    assert!(Path::new(&dst).exists());
    approve(&a, &b, pb, delete, "", Some(Access::Full))?;
    assert!(!Path::new(&dst).exists());
    let helper = std::env::current_exe()?
        .display()
        .to_string()
        .replace('/', "\\");
    *b.tool.lock().unwrap() = Some((helper, vec!["--list".into()]));
    let Reply::Ok(status) = approve(
        &a,
        &b,
        pb,
        Request::Compute(Job::External, bytes.len() as u64),
        &src,
        Some(Access::Full),
    )?
    else {
        bail!("tool")
    };
    assert!(status.ends_with('0'), "{status}");
    let run = Request::Run(
        std::env::current_exe()?
            .display()
            .to_string()
            .replace('/', "\\"),
        vec![
            "--ignored".into(),
            "--exact".into(),
            "tests::sleeper".into(),
        ],
    );
    let Reply::Ok(pid) = approve(&a, &b, pb, run, "", Some(Access::Full))? else {
        bail!("run")
    };
    let id: u32 = pid.strip_prefix("PID ").unwrap().parse()?;
    thread::sleep(Duration::from_millis(250));
    let Reply::Processes(rows) = a.call(pb, Request::Processes, "")? else {
        bail!("processes")
    };
    let proc = rows.into_iter().find(|r| r.0 == id).unwrap();
    approve(&a, &b, pb, Request::Stop(proc), "", Some(Access::Full))?;
    thread::sleep(Duration::from_millis(250));
    assert!(!crate::metrics::processes()?.iter().any(|r| r.0 == id));
    for _ in 0..50 {
        if !b.stats.lock().unwrap().cores.is_empty() {
            break;
        }
        thread::sleep(Duration::from_millis(100));
    }
    thread::sleep(Duration::from_millis(1800));
    let Reply::Stats(s) = a.call(pb, Request::Monitor, "")? else {
        bail!("stats")
    };
    println!(
        "CPU {} RAM {} GPU {:?} disks {} nets {}",
        s.cores.len(),
        s.ram.1,
        s.gpu,
        s.disks.len(),
        s.net.len()
    );
    assert!(s.ram.1 > 0 && !s.cores.is_empty());
    let mut files = vec![];
    for i in 0..if cfg!(debug_assertions) { 4 } else { 120 } {
        let name = path(&format!("A/{i}.bin"));
        fs::write(&name, vec![i; 65536])?;
        files.push(name);
    }
    let report = jobs::batch(a.clone(), vec![pb, pc], Job::Stress, files, true)?;
    println!("{}", report.lines().take(4).collect::<Vec<_>>().join("\n"));
    b.revoke(a.id.key());
    assert!(a.call(pb, Request::Monitor, "").is_err());
    assert!(a.call(pc, Request::Monitor, "").is_ok());
    assert!(fs::read_to_string(path("B/audit.log"))?.contains("Отзыв"));
    Ok(())
}

// ───────────────────────────── OnePC Plus ─────────────────────────────

fn frame(w: usize, h: usize, seed: u8) -> Vec<u8> {
    (0..w * h)
        .flat_map(|i| {
            let (x, y) = ((i % w) as u8, (i / w) as u8);
            [x ^ seed, y.wrapping_mul(3), x.wrapping_add(y), 0]
        })
        .collect()
}
type Rgb = [u8; 3];
fn unpack(msg: &[u8]) -> Result<screen::Frame<Rgb>> {
    screen::decode(msg, |r, g, b| [r, g, b])
}
fn paint(fb: &mut [Rgb], w: usize, f: screen::Frame<Rgb>) {
    for (x, y, tw, th, px) in f.tiles {
        for row in 0..th {
            let at = (y + row) * w + x;
            fb[at..at + tw].copy_from_slice(&px[row * tw..(row + 1) * tw]);
        }
    }
}
#[test]
fn codec() -> Result<()> {
    // Размер не кратен плитке: краевые плитки неполные.
    let (w, h) = (200, 130);
    let first = frame(w, h, 0);
    let mut enc = screen::Encoder::new(false);
    let msg = enc.encode(&first, w, h).expect("первый кадр целиком");
    let f = unpack(&msg)?;
    assert_eq!((f.w, f.h, f.tiles.len()), (w, h, 4 * 3));
    let mut fb = vec![[0; 3]; w * h];
    paint(&mut fb, w, f);
    let expect = |px: &[u8]| -> Vec<Rgb> {
        px.as_chunks::<4>()
            .0
            .iter()
            .map(|p| [p[2], p[1], p[0]])
            .collect()
    };
    assert_eq!(fb, expect(&first));
    assert!(
        enc.encode(&first, w, h).is_none(),
        "кадр без изменений не передаётся"
    );
    let mut second = first.clone();
    for y in 70..75 {
        for x in 130..140 {
            second[(y * w + x) * 4..(y * w + x) * 4 + 3].copy_from_slice(&[1, 2, 3]);
        }
    }
    let f = unpack(&enc.encode(&second, w, h).unwrap())?;
    assert_eq!(f.tiles.len(), 1, "изменилась одна плитка");
    paint(&mut fb, w, f);
    assert_eq!(fb, expect(&second));
    // Быстрый режим: каждый канал отличается не больше чем на 7.
    let mut lossy = screen::Encoder::new(true);
    let f = unpack(&lossy.encode(&first, w, h).unwrap())?;
    let mut approx = vec![[0; 3]; w * h];
    paint(&mut approx, w, f);
    for (a, b) in approx.iter().zip(expect(&first)) {
        for c in 0..3 {
            assert!(a[c].abs_diff(b[c]) <= 7, "{a:?} {b:?}");
        }
    }
    assert!(unpack(b"OPF1\0\x10\0\x10\0\xff\xff\0\0").is_err());
    assert!(unpack(&msg[..msg.len() - 3]).is_err());
    Ok(())
}
#[test]
fn profile_and_task() -> Result<()> {
    let dir = tempfile::tempdir_in(test_root()?)?;
    let mut s = State::default();
    assert_eq!(State::load(dir.path())?, s);
    s.secret = Some(generate()?);
    s.trusted.push(Trusted {
        key: code(&[7; 32]),
        access: Access::Owner,
        source: "192.168.1.10".into(),
    });
    s.auto_screen = true;
    s.save(dir.path())?;
    let raw = fs::read(dir.path().join("state.bin"))?;
    assert!(
        !String::from_utf8_lossy(&raw).contains("192.168"),
        "профиль зашифрован"
    );
    assert_eq!(State::load(dir.path())?, s);
    let xml = crate::autostart::task_xml(
        Path::new(r"D:\Мои & программы\onepc.exe"),
        "default",
        r"PC2\user",
    );
    for part in [
        "<ExecutionTimeLimit>PT0S</ExecutionTimeLimit>",
        "<RunLevel>HighestAvailable</RunLevel>",
        r"<Command>D:\Мои &amp; программы\onepc.exe</Command>",
        "<Arguments>--auto --profile default</Arguments>",
        r"<UserId>PC2\user</UserId>",
    ] {
        assert!(xml.contains(part), "{part}");
    }
    Ok(())
}
#[test]
fn plus() -> Result<()> {
    let root = tempfile::Builder::new()
        .prefix("onepc-plus-")
        .tempdir_in(test_root()?)?;
    let dir = root.path();
    let start = |name: &str| Node::start(Addr::new(Ipv4Addr::LOCALHOST, 0), &dir.join(name));
    let (a, b, c) = (start("A")?, start("B")?, start("C")?);
    let peer = |n: &Node| Peer {
        addr: n.id.addr,
        key: n.id.key(),
    };
    let (pb, pc) = (peer(&b), peer(&c));
    approve(&a, &b, pb, Request::Pair, "", Some(Access::Owner))?;
    approve(&a, &c, pc, Request::Pair, "", Some(Access::Full))?;
    // Полному доступу без права владельца экран не положен.
    let o = screen::ScreenOpts {
        fps: 30,
        lossy: false,
    };
    assert!(a.open(pc, Request::Screen(o)).is_err());
    assert!(a.open(pc, Request::Input).is_err());
    // Владельцу действия выполняются без вопросов: очередь подтверждений пуста.
    let made = dir
        .join("B")
        .join("owner-dir")
        .display()
        .to_string()
        .replace('/', "\\");
    let Reply::Ok(_) = a.call(pb, Request::MakeDir(made.clone()), "")? else {
        bail!("mkdir")
    };
    assert!(Path::new(&made).is_dir() && b.prompts.lock().unwrap().is_empty());
    // Экран: первый кадр целиком, затем не позже чем через секунду пустой кадр-пульс.
    let mut s = a.open(pb, Request::Screen(o))?;
    let first = unpack(&s.get_bytes(256 << 20)?)?;
    println!(
        "Экран {}×{} плиток {} заблокирован {}",
        first.w,
        first.h,
        first.tiles.len(),
        first.blocked
    );
    if !first.blocked {
        assert!(first.w > 0 && first.h > 0 && !first.tiles.is_empty());
    }
    s.send(b"k")?;
    let started = std::time::Instant::now();
    unpack(&s.get_bytes(256 << 20)?)?;
    assert!(started.elapsed() < Duration::from_secs(3));
    assert_eq!(b.streams.load(std::sync::atomic::Ordering::Relaxed), 1);
    drop(s);
    // Ввод: только пинг и отпускание, без движения настоящей мыши.
    let mut i = a.open(pb, Request::Input)?;
    i.put(&vec![screen::InputEvent::Ping])?;
    i.put(&vec![screen::InputEvent::ReleaseAll])?;
    drop(i);
    for _ in 0..100 {
        if b.streams.load(std::sync::atomic::Ordering::Relaxed) == 0 {
            break;
        }
        thread::sleep(Duration::from_millis(50));
    }
    assert_eq!(b.streams.load(std::sync::atomic::Ordering::Relaxed), 0);
    // Перезапуск B с тем же профилем: код тот же, право владельца сохранилось.
    let key = b.id.key();
    drop(b);
    thread::sleep(Duration::from_millis(100));
    let b2 = start("B")?;
    assert_eq!(b2.id.key(), key, "код устройства постоянный");
    assert_eq!(
        b2.grants.lock().unwrap().get(&a.id.key()).map(|g| g.0),
        Some(Access::Owner)
    );
    let Reply::Ok(access) = a.call(peer(&b2), Request::Pair, "")? else {
        bail!("pair")
    };
    assert_eq!(access, "Owner");
    // Поиск по коду находит B на новом порту.
    assert_eq!(a.id.discover(key, b2.id.addr.port())?, b2.id.addr);
    b2.revoke(a.id.key());
    assert!(
        State::load(&dir.join("B"))?.trusted.is_empty(),
        "отзыв сохранён"
    );
    assert!(a.open(peer(&b2), Request::Screen(o)).is_err());
    drop(c);
    Ok(())
}
/// Узел без окна (bf-agent): новое сопряжение отклоняется сразу, без очереди
/// подтверждений, и записывается в audit.log. Права, выданные в окне и сохранённые
/// в профиле, действуют; действия, которые окно подтверждает вопросом, отклоняются.
#[test]
fn headless() -> Result<()> {
    let root = tempfile::Builder::new()
        .prefix("onepc-headless-")
        .tempdir_in(test_root()?)?;
    let dir = root.path();
    let local = Addr::new(Ipv4Addr::LOCALHOST, 0);
    let window = |name: &str| Node::start(local, &dir.join(name));
    let background = |name: &str| Node::start_with(local, &dir.join(name), Confirm::Deny);
    let peer = |n: &Node| Peer {
        addr: n.id.addr,
        key: n.id.key(),
    };
    let (a, c) = (window("A")?, window("C")?);
    let b = background("B")?;
    assert_eq!(b.confirm, Confirm::Deny);
    let started = std::time::Instant::now();
    let refused = a.call(peer(&b), Request::Pair, "").unwrap_err();
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "отказ сразу, а не по истечении 75 с ожидания ответа"
    );
    assert!(refused.to_string().contains("без окна"), "{refused}");
    assert!(b.prompts.lock().unwrap().is_empty() && b.grants.lock().unwrap().is_empty());
    assert!(State::load(&dir.join("B"))?.trusted.is_empty());
    assert!(a.call(peer(&b), Request::Monitor, "").is_err());
    let log = fs::read_to_string(dir.join("B").join("audit.log"))?;
    assert!(log.contains("без окна"), "{log}");
    assert!(log.contains("отказ без окна: сопряжение"), "{log}");
    // Разрешения выдаются в окне OnePC с тем же профилем.
    drop(b);
    thread::sleep(Duration::from_millis(100));
    let b = window("B")?;
    approve(&a, &b, peer(&b), Request::Pair, "", Some(Access::Owner))?;
    approve(&c, &b, peer(&b), Request::Pair, "", Some(Access::Full))?;
    drop(b);
    thread::sleep(Duration::from_millis(100));
    let b = background("B")?;
    let pb = peer(&b);
    let Reply::Ok(access) = a.call(pb, Request::Pair, "")? else {
        bail!("pair")
    };
    assert_eq!(access, "Owner");
    let path = |f: &str| dir.join(f).display().to_string().replace('/', "\\");
    // Владелец: действие без вопросов выполняется.
    let Reply::Ok(_) = a.call(pb, Request::MakeDir(path("B/owner-dir")), "")? else {
        bail!("mkdir")
    };
    assert!(Path::new(&path("B/owner-dir")).is_dir());
    // Полный доступ: чтение без вопросов работает, действие с вопросом отклоняется.
    let Reply::Entries(rows) = c.call(pb, Request::List(path("B")), "")? else {
        bail!("list")
    };
    assert!(rows.iter().any(|(p, _)| p.ends_with("owner-dir")));
    let refused = c
        .call(pb, Request::MakeDir(path("B/full-dir")), "")
        .unwrap_err();
    assert!(refused.to_string().contains("без окна"), "{refused}");
    assert!(!Path::new(&path("B/full-dir")).exists());
    assert!(b.prompts.lock().unwrap().is_empty());
    // Экран по-прежнему только владельцу.
    let o = screen::ScreenOpts {
        fps: 5,
        lossy: true,
    };
    assert!(c.open(pb, Request::Screen(o)).is_err());
    let log = fs::read_to_string(dir.join("B").join("audit.log"))?;
    assert!(log.contains("отказ без окна: MakeDir"), "{log}");
    Ok(())
}
#[test]
#[ignore = "замер на настоящем экране: cargo test --release -- --ignored bench_screen --nocapture"]
fn bench_screen() -> Result<()> {
    use std::time::Instant;
    let mut g = screen::Grabber::new()?;
    let (w, h) = g.size();
    for lossy in [false, true] {
        let t = Instant::now();
        for _ in 0..10 {
            g.grab()?;
        }
        let grab = t.elapsed() / 10;
        let px = g.grab()?.to_vec();
        let mut enc = screen::Encoder::new(lossy);
        let t = Instant::now();
        let msg = enc.encode(&px, w, h).unwrap();
        let full = t.elapsed();
        let t = Instant::now();
        let f = unpack(&msg)?;
        let dec = t.elapsed();
        let t = Instant::now();
        let same = enc.encode(&px, w, h);
        let idle = t.elapsed();
        println!(
            "{w}×{h} {} · захват {grab:?} · полный кадр {:.2} МБ ({:.1}% от сырого) за {full:?} · разбор {dec:?} · плиток {} · без изменений {idle:?} ({})",
            if lossy {
                "быстрый"
            } else {
                "точный"
            },
            msg.len() as f64 / 1e6,
            msg.len() as f64 * 100. / (w * h * 4) as f64,
            f.tiles.len(),
            if same.is_none() {
                "не передаётся"
            } else {
                "передан"
            },
        );
    }
    Ok(())
}

/// Временные папки тестов — в общем target монорепозитория (тот же диск, что и проект).
fn test_root() -> anyhow::Result<std::path::PathBuf> {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/onepc-tests");
    std::fs::create_dir_all(&dir)?;
    // путь без `..`: проверка путей OnePC справедливо отклоняет такие компоненты
    let dir = dir.canonicalize()?;
    let plain = dir
        .to_string_lossy()
        .strip_prefix(r"\\?\")
        .map(std::path::PathBuf::from);
    Ok(plain.unwrap_or(dir))
}

// ───────────────────────────── Машина (бывший агент Link) ─────────────────────────────

fn json(r: Result<Reply>) -> Result<serde_json::Value> {
    match r? {
        Reply::Json(v) => Ok(v),
        other => bail!("ожидался JSON: {other:?}"),
    }
}
fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}
/// Права на действия машины. Прослойка `Fake`: схема питания, брандмауэр и rpc-server
/// не трогаются, проверяются команды, которые были бы выполнены.
#[test]
fn machine_rights() -> Result<()> {
    use crate::machine::Fake;
    let root = tempfile::Builder::new()
        .prefix("onepc-machine-")
        .tempdir_in(test_root()?)?;
    let dir = root.path();
    let local = Addr::new(Ipv4Addr::LOCALHOST, 0);
    let fake = Arc::new(Fake::new(true));
    let b = Node::start_host(local, &dir.join("B"), Confirm::Window, fake.clone())?;
    let pb = Peer {
        addr: b.id.addr,
        key: b.id.key(),
    };
    let (mon, full, owner) = (
        Node::start(local, &dir.join("M"))?,
        Node::start(local, &dir.join("F"))?,
        Node::start(local, &dir.join("O"))?,
    );
    // без сопряжения — отказ даже на чтение
    let e = mon.call(pb, Request::MachineStatus, "").unwrap_err();
    assert!(e.to_string().contains(NEED_PAIRING), "{e}");
    approve(&mon, &b, pb, Request::Pair, "", Some(Access::Monitor))?;
    approve(&full, &b, pb, Request::Pair, "", Some(Access::Full))?;
    approve(&owner, &b, pb, Request::Pair, "", Some(Access::Owner))?;

    // мониторинг: чтение есть, действий нет
    let s = json(mon.call(pb, Request::MachineStatus, ""))?;
    assert_eq!(s["agent"]["impl"], "bf-agent");
    assert_eq!(s["agent"]["shell_enabled"], false);
    assert_eq!(s["rpc"]["running"], false);
    assert!(s["ram"]["total_gb"].as_f64().unwrap() > 0.0);
    let cfg = json(mon.call(pb, Request::GetConfig, ""))?;
    assert_eq!(cfg["config"]["rpc_port"], 50052);
    for r in [
        Request::Power("high".into()),
        Request::RpcStop,
        Request::Firewall {
            open: true,
            port: None,
        },
    ] {
        let e = mon.call(pb, r, "").unwrap_err();
        assert!(e.to_string().contains("Полный доступ не разрешён"), "{e}");
    }
    assert!(fake.find("/setactive").is_empty() && fake.find(" add ").is_empty());
    assert!(b.prompts.lock().unwrap().is_empty());

    // полный доступ: действие — только с подтверждением в окне
    assert!(approve(&full, &b, pb, Request::Power("saver".into()), "", None).is_err());
    assert!(fake.find("/setactive").is_empty());
    let v = json(approve(
        &full,
        &b,
        pb,
        Request::Power("saver".into()),
        "",
        Some(Access::Full),
    ))?;
    assert_eq!(v["power"]["name"], "Экономия энергии");
    assert_eq!(
        fake.find("/setactive"),
        ["powercfg /setactive a1841308-3541-4fab-bc81-f71556f20b4a"]
    );
    let shell = ShellRun {
        cmd: "echo hi".into(),
        shell: "cmd".into(),
        timeout: 5,
        cwd: String::new(),
    };
    let e = full.call(pb, Request::Shell(shell.clone()), "").unwrap_err();
    assert!(e.to_string().contains("только владельцу"), "{e}");

    // владелец: без вопросов; правило брандмауэра — только для адреса того, кто просит
    let v = json(owner.call(
        pb,
        Request::Firewall {
            open: true,
            port: Some(50123),
        },
        "",
    ))?;
    assert_eq!(v["rule"], true);
    let add = fake.find(" add rule");
    assert_eq!(add.len(), 1);
    assert!(
        add[0].contains("localport=50123") && add[0].ends_with("remoteip=127.0.0.1"),
        "{add:?}"
    );
    assert!(b.prompts.lock().unwrap().is_empty());
    let e = owner.call(pb, Request::Power("turbo".into()), "").unwrap_err();
    assert!(e.to_string().contains("неизвестная схема"), "{e}");
    // настройки: белый список и проверки значений
    let mut bad = serde_json::Map::new();
    bad.insert("shell_enabled".into(), true.into());
    let e = owner.call(pb, Request::SetConfig(bad), "").unwrap_err();
    assert!(e.to_string().starts_with("Неверный запрос"), "{e}");
    assert!(!b.machine.shell_enabled());
    // rpc-server без llama.cpp: понятная ошибка, а не падение
    let empty = dir.join("empty");
    fs::create_dir_all(&empty)?;
    let mut set = serde_json::Map::new();
    set.insert("bin_dir".into(), empty.display().to_string().into());
    json(owner.call(pb, Request::SetConfig(set), ""))?;
    let port = free_port();
    let mut start = serde_json::Map::new();
    start.insert("rpc_port".into(), port.into());
    start.insert("rpc_threads".into(), 5.into());
    let e = owner
        .call(pb, Request::RpcStart(start.clone()), "")
        .unwrap_err();
    assert!(e.to_string().contains("Укажите папку"), "{e}");
    assert!(fake.find("spawn").is_empty());
    // с «rpc-server.exe» в папке: команда собрана, но запускает её прослойка
    fs::write(empty.join("rpc-server.exe"), b"")?;
    let v = json(owner.call(pb, Request::RpcStart(start), ""))?;
    assert_eq!(v["running"], true, "{v}");
    let spawned = fake.find("spawn");
    assert_eq!(spawned.len(), 1);
    assert!(
        spawned[0].ends_with(&format!("rpc-server.exe -H 0.0.0.0 -p {port} -t 5")),
        "{spawned:?}"
    );
    let v = json(owner.call(pb, Request::RpcStop, ""))?;
    assert_eq!(v["running"], false, "{v}");
    assert_eq!(fake.find("taskkill").len(), 1);
    // командная строка выключена, пока её не включат на самой машине
    let e = owner.call(pb, Request::Shell(shell.clone()), "").unwrap_err();
    assert!(e.to_string().contains("выключена"), "{e}");
    let path = crate::machine::config::agent_path(&dir.join("B"));
    let mut cfg = crate::machine::config::load(&path, &crate::machine::config::agent_defaults());
    cfg.insert("shell_enabled".into(), true.into());
    crate::machine::config::save(&path, &cfg)?;
    let v = json(owner.call(pb, Request::Shell(shell), ""))?;
    assert_eq!(v["out"], "fake: echo hi");
    assert_eq!(fake.find("cmd /d /c echo hi").len(), 1);
    assert!(fs::read_to_string(dir.join("B").join("shell.log"))?.contains("echo hi"));
    // опрос состояния журнал не засоряет, действия — пишутся
    let log = fs::read_to_string(dir.join("B").join("audit.log"))?;
    assert!(!log.contains("MachineStatus"), "{log}");
    assert!(log.contains("Firewall") && log.contains("Shell(cmd, 7 знаков)"), "{log}");
    Ok(())
}
/// Без окна «полный доступ» не может менять машину: подтверждать некому.
#[test]
fn machine_headless() -> Result<()> {
    use crate::machine::Fake;
    let root = tempfile::Builder::new()
        .prefix("onepc-machine-headless-")
        .tempdir_in(test_root()?)?;
    let dir = root.path();
    let local = Addr::new(Ipv4Addr::LOCALHOST, 0);
    let c = Node::start(local, &dir.join("C"))?;
    // разрешение выдано раньше (в окне) и лежит в профиле
    let mut s = State::default();
    s.trusted.push(Trusted {
        key: code(&c.id.key()),
        access: Access::Full,
        source: "127.0.0.1".into(),
    });
    s.save(&dir.join("B"))?;
    let fake = Arc::new(Fake::new(true));
    let b = Node::start_host(local, &dir.join("B"), Confirm::Deny, fake.clone())?;
    let pb = Peer {
        addr: b.id.addr,
        key: b.id.key(),
    };
    json(c.call(pb, Request::RpcStatus, ""))?;
    let e = c.call(pb, Request::Power("high".into()), "").unwrap_err();
    assert!(e.to_string().contains("без окна"), "{e}");
    assert!(fake.find("/setactive").is_empty());
    let log = fs::read_to_string(dir.join("B").join("audit.log"))?;
    assert!(log.contains("отказ без окна: Power"), "{log}");
    Ok(())
}
/// `bf-agent --pair`: код инициатора, выбор права в консоли, сохранение в профиль.
#[test]
fn console_pairing() -> Result<()> {
    let root = tempfile::Builder::new()
        .prefix("onepc-pair-")
        .tempdir_in(test_root()?)?;
    let dir = root.path();
    let local = Addr::new(Ipv4Addr::LOCALHOST, 0);
    let a = Node::start(local, &dir.join("A"))?;
    let b = Node::start_with(local, &dir.join("B"), Confirm::Console)?;
    let pb = Peer {
        addr: b.id.addr,
        key: b.id.key(),
    };
    // не администратор: «владелец» не выдаётся, потом отказ
    let (got, text) = thread::scope(|s| {
        let h = s.spawn(|| a.call(pb, Request::Pair, ""));
        let mut out = vec![];
        let r = crate::pair::console(
            &b,
            &mut "3\n0\n".as_bytes(),
            &mut out,
            false,
            Duration::from_secs(20),
        );
        assert!(h.join().unwrap().is_err());
        (r, String::from_utf8(out).unwrap())
    });
    assert_eq!(got?, None);
    assert!(text.contains(&code(&a.id.key())), "{text}");
    assert!(text.contains("только при запуске от имени администратора"), "{text}");
    assert!(b.grants.lock().unwrap().is_empty());
    // администратор: «владелец», сохраняется в профиле
    let (got, reply) = thread::scope(|s| {
        let h = s.spawn(|| a.call(pb, Request::Pair, ""));
        let r = crate::pair::console(
            &b,
            &mut "x\n3\n".as_bytes(),
            &mut vec![],
            true,
            Duration::from_secs(20),
        );
        (r, h.join().unwrap())
    });
    assert_eq!(got?, Some((code(&a.id.key()), Access::Owner)));
    let Reply::Ok(access) = reply? else {
        bail!("pair")
    };
    assert_eq!(access, "Owner");
    assert_eq!(State::load(&dir.join("B"))?.trusted[0].access, Access::Owner);
    // в режиме сопряжения другие вопросы не задаются: отказ сразу
    let c = Node::start(local, &dir.join("C"))?;
    let mut s = State::load(&dir.join("B"))?;
    s.trusted.push(Trusted {
        key: code(&c.id.key()),
        access: Access::Full,
        source: "127.0.0.1".into(),
    });
    drop(b);
    thread::sleep(Duration::from_millis(100));
    s.save(&dir.join("B"))?;
    let b = Node::start_with(local, &dir.join("B"), Confirm::Console)?;
    let pb = Peer {
        addr: b.id.addr,
        key: b.id.key(),
    };
    let e = c
        .call(pb, Request::MakeDir(dir.join("B").join("x").display().to_string()), "")
        .unwrap_err();
    assert!(e.to_string().contains("без окна"), "{e}");
    assert!(b.prompts.lock().unwrap().is_empty());
    // никто не пришёл — ошибка по истечении ожидания
    assert!(crate::pair::console(&b, &mut "".as_bytes(), &mut vec![], true, Duration::from_millis(300)).is_err());
    Ok(())
}
