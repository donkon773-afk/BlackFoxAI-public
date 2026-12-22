use serde::{Deserialize, Serialize};
use std::{
    net::{IpAddr, Ipv4Addr},
    time::Instant,
};
use sysinfo::{Disks, Gpus, Networks, ProcessesToUpdate, System};

#[derive(Clone, Default, Serialize, Deserialize, Debug)]
pub struct Stats {
    pub host: String,
    pub cpu: String,
    pub cores: Vec<f32>,
    pub load: f32,
    pub ram: (u64, u64),
    pub disks: Vec<(String, u64, u64)>,
    pub gpu: Vec<GpuReading>,
    pub net: Vec<(String, f32, f32)>,
}
type GpuReading = (String, Option<f32>, Option<u64>, Option<u64>);
pub struct Meter {
    system: System,
    nets: Networks,
    drives: Disks,
    gpus: Option<Gpus>,
    last: Instant,
}
impl Meter {
    pub fn new() -> Self {
        let mut system = System::new().unwrap();
        system.refresh_cpu_all();
        Self {
            system,
            nets: Networks::new().unwrap(),
            drives: Disks::new().unwrap(),
            gpus: Gpus::new().ok(),
            last: Instant::now(),
        }
    }
    pub fn sample(&mut self) -> Stats {
        let s = &mut self.system;
        s.refresh_memory();
        s.refresh_cpu_usage();
        self.nets.refresh(true);
        self.drives.refresh(true);
        let dt = self.last.elapsed().as_secs_f32().max(0.01);
        self.last = Instant::now();
        if let Some(g) = &mut self.gpus {
            g.refresh(true);
        }
        Stats {
            host: System::host_name().unwrap_or_default(),
            cpu: s
                .cpus()
                .first()
                .map(|c| c.brand().to_string())
                .unwrap_or_default(),
            cores: s.cpus().iter().map(|c| c.usage()).collect(),
            load: s.global_cpu_usage(),
            ram: (s.used_memory(), s.total_memory()),
            disks: self
                .drives
                .iter()
                .map(|d| {
                    (
                        d.mount_point().display().to_string(),
                        d.total_space().saturating_sub(d.available_space()),
                        d.total_space(),
                    )
                })
                .collect(),
            gpu: self
                .gpus
                .iter()
                .flat_map(|g| g.iter())
                .map(|g| {
                    (
                        g.model().unwrap_or("GPU").into(),
                        g.usage(),
                        g.used_memory(),
                        g.total_memory(),
                    )
                })
                .collect(),
            net: self
                .nets
                .iter()
                .map(|(name, n)| {
                    (
                        name.to_string_lossy().into_owned(),
                        n.received() as f32 / dt,
                        n.transmitted() as f32 / dt,
                    )
                })
                .collect(),
        }
    }
}
pub fn interfaces() -> Vec<(Ipv4Addr, u8)> {
    let mut list = vec![(Ipv4Addr::LOCALHOST, 32)];
    if let Ok(nets) = Networks::new_with_refreshed_list() {
        for (_, n) in &nets {
            for ip in n.ip_networks() {
                if let IpAddr::V4(addr) = ip.addr
                    && addr.is_private()
                    && (1..=32).contains(&ip.prefix)
                {
                    list.push((addr, ip.prefix));
                }
            }
        }
    }
    list
}

pub type Process = (u32, u64, String);
pub fn processes() -> anyhow::Result<Vec<Process>> {
    let mut s = System::new()?;
    s.refresh_processes(ProcessesToUpdate::All, true);
    let mut rows: Vec<_> = s
        .processes()
        .iter()
        .map(|(pid, p)| {
            (
                pid.as_u32(),
                p.start_time(),
                p.name().to_string_lossy().into_owned(),
            )
        })
        .collect();
    rows.sort_by_key(|r| r.0);
    Ok(rows)
}
