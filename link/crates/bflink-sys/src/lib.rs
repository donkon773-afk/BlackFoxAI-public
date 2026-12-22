//! Сведения об этом компьютере: ОЗУ, процессор, видеокарты NVIDIA, свой сетевой адрес.
//! Только чтение: настройки Windows этот крейт не меняет.

use std::net::{IpAddr, Ipv4Addr, ToSocketAddrs, UdpSocket};
use std::process::Command;

use bflink_core::{Gpu, Ram, Snapshot};

#[cfg(windows)]
mod win;
#[cfg(windows)]
use win as os;

#[cfg(not(windows))]
mod os {
    use bflink_core::Ram;
    pub fn ram() -> Ram {
        Ram::default()
    }
    pub fn cpu_name() -> String {
        String::new()
    }
    pub fn physical_cores() -> Option<u32> {
        None
    }
    pub fn cpu_times() -> Option<(u64, u64)> {
        None
    }
    pub fn disk_free_gb(_: &std::path::Path) -> Option<f64> {
        None
    }
    pub fn process_running(_: u32, _: &str) -> bool {
        false
    }
    pub fn stop_process(_: u32, _: &str) -> std::io::Result<bool> {
        Ok(false)
    }
}

/// Команда без мелькающего окна консоли.
pub fn command(program: &str) -> Command {
    let mut c = Command::new(program);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    #[cfg(not(windows))]
    let _ = &mut c;
    c
}

/// Жив ли процесс `pid`, запущенный из файла с именем `image`.
pub fn process_running(pid: u32, image: &str) -> bool {
    os::process_running(pid, image)
}

/// Завершает процесс `pid`, только если это всё ещё `image`. `Ok(false)` — его уже нет.
pub fn stop_process(pid: u32, image: &str) -> std::io::Result<bool> {
    os::stop_process(pid, image)
}

/// Свободен ли порт: никто не отвечает на 127.0.0.1 и адрес можно занять.
pub fn port_free(host: &str, port: u16) -> bool {
    let local = std::net::SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    if std::net::TcpStream::connect_timeout(&local, std::time::Duration::from_millis(300)).is_ok() {
        return false;
    }
    std::net::TcpListener::bind((host, port)).is_ok()
}

/// Разбор вывода `nvidia-smi --format=csv,noheader,nounits`.
pub fn parse_nvidia_smi(out: &str) -> Vec<Gpu> {
    out.lines()
        .filter_map(|line| {
            let p: Vec<&str> = line.split(',').map(str::trim).collect();
            if p.len() < 6 {
                return None;
            }
            let n = |i: usize| p.get(i).and_then(|s| s.parse::<f64>().ok());
            Some(Gpu {
                name: p[0].to_string(),
                mem_total_mb: n(1),
                mem_used_mb: n(2),
                mem_free_mb: n(3),
                temp_c: n(4),
                util: n(5),
                power_w: n(6),
            })
        })
        .collect()
}

pub fn gpus() -> Vec<Gpu> {
    let out = command("nvidia-smi")
        .args([
            "--query-gpu=name,memory.total,memory.used,memory.free,temperature.gpu,utilization.gpu,power.draw",
            "--format=csv,noheader,nounits",
        ])
        .output();
    match out {
        Ok(o) if o.status.success() => parse_nvidia_smi(&String::from_utf8_lossy(&o.stdout)),
        _ => Vec::new(),
    }
}

/// Загрузка процессора считается между двумя вызовами, поэтому состояние хранится здесь.
#[derive(Debug, Default)]
pub struct Sampler {
    prev: Option<(u64, u64)>,
}

impl Sampler {
    fn cpu_load(&mut self) -> f64 {
        let now = os::cpu_times();
        let prev = std::mem::replace(&mut self.prev, now);
        match (prev, now) {
            (Some((idle0, total0)), Some((idle1, total1))) if total1 > total0 => {
                let busy = 1.0 - idle1.saturating_sub(idle0) as f64 / (total1 - total0) as f64;
                (busy * 100.0).clamp(0.0, 100.0)
            }
            _ => 0.0,
        }
    }

    pub fn snapshot(&mut self) -> Snapshot {
        Snapshot {
            host: std::env::var("COMPUTERNAME").unwrap_or_default(),
            cpu_name: os::cpu_name(),
            cpu_load: self.cpu_load(),
            ram: os::ram(),
            gpus: gpus(),
        }
    }
}

/// Физических ядер процессора; `None` — система не сказала (тогда считают по потокам).
/// Ответ запоминается: число ядер за время работы не меняется.
pub fn physical_cores() -> Option<u32> {
    static CORES: std::sync::OnceLock<Option<u32>> = std::sync::OnceLock::new();
    *CORES.get_or_init(os::physical_cores)
}

pub fn ram() -> Ram {
    os::ram()
}

/// Свободное место на диске папки, ГБ.
pub fn disk_free_gb(path: &std::path::Path) -> Option<f64> {
    os::disk_free_gb(path)
}

/// Адрес этого компьютера в сети, из которой достижим `peer` (пакеты не отправляются).
pub fn primary_ip(peer: Ipv4Addr) -> Option<Ipv4Addr> {
    let s = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).ok()?;
    s.connect((peer, 9)).ok()?;
    match s.local_addr().ok()?.ip() {
        IpAddr::V4(ip) if !ip.is_unspecified() => Some(ip),
        _ => None,
    }
}

/// `true`, если `host` — адрес этого же компьютера: на чужой адрес `bind` не удаётся.
pub fn is_this_computer(host: &str) -> bool {
    let host = host.trim();
    if host.is_empty() {
        return false; // Windows разрешает пустое имя в адрес этого же компьютера
    }
    let Ok(addrs) = (host, 0u16).to_socket_addrs() else {
        return false;
    };
    addrs
        .filter(|a| a.is_ipv4())
        .any(|a| a.ip().is_loopback() || UdpSocket::bind((a.ip(), 0)).is_ok())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_nvidia_smi_and_tolerates_na() {
        let g = parse_nvidia_smi(
            "NVIDIA GeForce RTX 3060, 12288, 1024, 11264, 45, 3, 18.5\n\
             NVIDIA GeForce GTX 1650 Ti, 4096, 0, 4096, [N/A], [N/A], [N/A]\n\
             мусор\n",
        );
        assert_eq!(g.len(), 2);
        assert_eq!(g[0].mem_free_mb, Some(11264.0));
        assert_eq!(g[1].temp_c, None);
    }

    #[test]
    fn knows_its_own_addresses() {
        assert!(is_this_computer("127.0.0.1"));
        assert!(!is_this_computer("203.0.113.7"));
        assert!(!is_this_computer(""));
    }

    #[cfg(windows)]
    #[test]
    fn reads_memory_and_cpu_of_this_pc() {
        let s = Sampler::default().snapshot();
        assert!(s.ram.total_gb > 1.0 && s.ram.free_gb <= s.ram.total_gb);
        assert!(!s.cpu_name.is_empty());
    }
}
