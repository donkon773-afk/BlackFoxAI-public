//! Состояние части «машина»: настройки `agent.json`, управляемый rpc-server, замер загрузки.
//! Перенесено из агента BlackFox Link; режим «только замер скорости» не перенесён — им
//! пользовался только Python-терминал.

use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Instant;

use super::config::{self, Cfg};
use super::llama::{self, RPC_IMAGES};
use super::procs::Managed;
use super::winops::{self, Host};

pub struct Agent {
    /// Папка профиля узла: `agent.json`, `shell.log`, `logs\rpc-server.log`.
    pub home: PathBuf,
    pub host: Arc<dyn Host>,
    pub cfg: Mutex<Cfg>,
    pub rpc: Mutex<Managed>,
    /// Последовательность «изменить настройки → запустить/остановить».
    pub op: Mutex<()>,
    pub shell: Mutex<()>,
    sampler: Mutex<Option<bflink_sys::Sampler>>,
    pub started: Instant,
    /// rpc-server должен работать: true после запуска, false после остановки вручную.
    /// Сторож из `ops::keep_rpc` поднимает его только при `rpc_autostart` в agent.json.
    pub rpc_wanted: AtomicBool,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    // упавший обработчик не должен навсегда ломать агента
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Agent {
    pub fn new(home: &Path, host: Arc<dyn Host>) -> Self {
        let cfg = config::load(&config::agent_path(home), &config::agent_defaults());
        let wanted = config::truthy(cfg.get("rpc_autostart"));
        Self {
            home: home.to_path_buf(),
            cfg: Mutex::new(cfg),
            rpc: Mutex::new(Managed::new(home, "rpc-server", &RPC_IMAGES, host.clone())),
            host,
            op: Mutex::new(()),
            shell: Mutex::new(()),
            sampler: Mutex::new(None),
            started: Instant::now(),
            rpc_wanted: AtomicBool::new(wanted),
        }
    }

    pub fn cfg(&self) -> MutexGuard<'_, Cfg> {
        lock(&self.cfg)
    }

    pub fn rpc(&self) -> MutexGuard<'_, Managed> {
        lock(&self.rpc)
    }

    pub fn op(&self) -> MutexGuard<'_, ()> {
        lock(&self.op)
    }

    /// Снимок загрузки; замерщик создаётся при первом запросе состояния.
    pub fn snapshot(&self) -> bflink_core::Snapshot {
        lock(&self.sampler)
            .get_or_insert_with(bflink_sys::Sampler::default)
            .snapshot()
    }

    /// Читается из файла при каждом обращении: переключатель на машине действует сразу.
    pub fn shell_enabled(&self) -> bool {
        let c = config::load(&config::agent_path(&self.home), &config::agent_defaults());
        config::truthy(c.get("shell_enabled"))
    }

    pub fn save(&self) -> std::io::Result<()> {
        let mut out = self.cfg().clone();
        // shell_enabled меняется только вручную на машине: не затираем его значением из памяти
        out.insert("shell_enabled".into(), self.shell_enabled().into());
        config::save(&config::agent_path(&self.home), &out)
    }

    pub fn bin_dir(&self) -> String {
        let d = config::get_str(&self.cfg(), "bin_dir");
        if !d.is_empty() && Path::new(&d).is_dir() {
            return d;
        }
        if let Some(first) = llama::find_bin_dirs(&[]).into_iter().next() {
            return first;
        }
        // rpc-server уже запущен кем-то: берём его папку
        for img in RPC_IMAGES {
            for pid in winops::find_by_name(&*self.host, img) {
                let exe = winops::exe_path_of(&*self.host, pid);
                if let Some(parent) = Path::new(&exe).parent().filter(|p| p.is_dir())
                    && !exe.is_empty()
                {
                    return parent.to_string_lossy().into_owned();
                }
            }
        }
        d
    }
}
