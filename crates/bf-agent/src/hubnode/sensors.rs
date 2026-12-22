//! Глубокие датчики узла для `/sensors` и `/telemetry` (`Sensors`, `PsWorker`, `PdhQuery`, `CpuPerf`, `DiskIO`,
//! `nvidia_gpus_detailed_smi`, node_agent.py стр. ~516–1435): температуры, частоты, обороты, мощность, модули ОЗУ,
//! батарея, нагрузка дисков. Ключи и единицы ответа — те же, их читает `hub/web/sensors_view.js`.
//!
//! Источники Windows: счётчики производительности (PDH, в процессе) — эффективная частота ядер и диски; WMI через
//! PowerShell — LibreHardwareMonitor или OpenHardwareMonitor, ACPI, процессор, модули ОЗУ, батарея; `nvidia-smi` —
//! видеокарты. Чего железо не отдаёт, то null; посчитанное, а не измеренное, помечено (`estimated`,
//! `power_measured: false`). Опрос идёт в своём потоке, запросы получают последний снимок.
//!
//! Python держит один долгоживущий PowerShell, здесь каждый запрос WMI — отдельный процесс (`NodeHost::run`) ценой
//! около 3 с процессорного времени. Поэтому меняющиеся показания WMI читаются раз в [`LIVE_INTERVAL`], а не каждый
//! опрос, а без зрителей и без датчиков WMI вообще — раз в [`SLOW_IDLE_INTERVAL`].

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Map, Value, json};

use super::info::r1;
use super::sys::{NodeHost, Output};
use super::{HubNode, truthy};

/// Опрос, пока датчики кто-то читает, и без зрителей (меньше 30 с: старше — `web/power.js` считает устаревшим).
const INTERVAL: Duration = Duration::from_secs(5);
const IDLE_INTERVAL: Duration = Duration::from_secs(15);
/// Столько после последнего обращения зритель считается присутствующим.
const VIEW: Duration = Duration::from_secs(30);
/// Полный запрос WMI: модель CPU, модули ОЗУ, батарея, появился ли LibreHardwareMonitor.
const SLOW_INTERVAL: Duration = Duration::from_secs(60);
const SLOW_IDLE_INTERVAL: Duration = Duration::from_secs(600);
/// Датчики LibreHardwareMonitor и ACPI между полными запросами, пока на них смотрят.
const LIVE_INTERVAL: Duration = Duration::from_secs(30);
/// Предел паузы после повторных сбоев WMI.
const RETRY_MAX: Duration = Duration::from_secs(600);
/// Видеокарты обновляет поток телеметрии раз в 1,5 с; запрос сам зовёт `nvidia-smi`, только если тот не работает.
const GPU_MAX_AGE: Duration = Duration::from_secs(10);

/// Плата, накопители, вентиляторы, USB — только для оценки общей мощности.
const PLATFORM_IDLE_W: f64 = 35.0;
const DIMM_IDLE_W: f64 = 1.6;
const DIMM_LOAD_W: f64 = 3.2;
const MAX_CORES: usize = 32;

/// `PS_WORKER` дословно: команда в stdin (full — всё, live — только меняющееся), ответ — строка JSON, конец stdin
/// завершает процесс.
const PS_SCRIPT: &str = r"
$ErrorActionPreference = 'SilentlyContinue'
try { [Console]::OutputEncoding = New-Object Text.UTF8Encoding $false } catch {}
while ($null -ne ($cmd = [Console]::In.ReadLine())) {
  $out = @{}
  foreach ($ns in @('root\LibreHardwareMonitor','root\OpenHardwareMonitor')) {
    $s = Get-CimInstance -Namespace $ns -ClassName Sensor
    if ($s) {
      $out.lhm_ns = $ns
      $out.lhm = @($s | Where-Object { $_.SensorType -in @('Temperature','Clock','Fan','Power','Load','Voltage','Control') } |
        Select-Object @{n='n';e={$_.Name}}, @{n='t';e={$_.SensorType}}, @{n='v';e={[math]::Round([double]$_.Value,1)}}, @{n='p';e={$_.Parent}}, @{n='i';e={$_.Identifier}})
      break
    }
  }
  $tz = Get-CimInstance -Namespace root/WMI -ClassName MSAcpi_ThermalZoneTemperature
  if ($tz) { $out.acpi_temps = @($tz | ForEach-Object { [math]::Round(($_.CurrentTemperature/10)-273.15,1) }) }
  if ($cmd -eq 'full') {
    $cpu = Get-CimInstance Win32_Processor -Property Name,MaxClockSpeed,CurrentClockSpeed,NumberOfCores,NumberOfLogicalProcessors | Select-Object -First 1
    if ($cpu) { $out.cpu_name = $cpu.Name; $out.cpu_base_mhz = $cpu.MaxClockSpeed; $out.cpu_wmi_mhz = $cpu.CurrentClockSpeed; $out.cpu_cores = $cpu.NumberOfCores; $out.cpu_threads = $cpu.NumberOfLogicalProcessors }
    $mem = Get-CimInstance Win32_PhysicalMemory
    if ($mem) { $out.ram = @($mem | ForEach-Object { @{ gb = [math]::Round($_.Capacity/1GB,1); speed = $_.Speed; configured = $_.ConfiguredClockSpeed; part = $_.PartNumber } }) }
    $fan = Get-CimInstance Win32_Fan
    if ($fan) { $out.wmi_fans = @($fan | ForEach-Object { @{ name = $_.Name; rpm = $_.DesiredSpeed } }) }
    $bat = Get-CimInstance Win32_Battery
    if ($bat) { $out.battery = @($bat | ForEach-Object { @{ charge = $_.EstimatedChargeRemaining; status = $_.BatteryStatus } }) }
  }
  [Console]::Out.WriteLine(($out | ConvertTo-Json -Depth 5 -Compress))
  [Console]::Out.Flush()
}
";
const PS_LIVE_KEYS: [&str; 3] = ["lhm_ns", "lhm", "acpi_temps"];

// ---- счётчики производительности --------------------------------------------------------------------------------

/// Постоянный запрос счётчиков: скорости считаются между двумя соседними `collect`, поэтому сразу после открытия
/// (в нём первый сбор) значений ещё нет.
trait Counters {
    fn collect(&mut self) -> Result<(), String>;
    /// (имя экземпляра, значение) счётчика номер `index`.
    fn values(&self, index: usize) -> Result<Vec<(String, f64)>, String>;
}

type Open = fn(&[&str]) -> Option<Box<dyn Counters>>;

#[cfg(windows)]
mod pdh {
    use std::ptr::{null, null_mut};

    use windows_sys::Win32::System::Performance::{
        PDH_CSTATUS_NEW_DATA, PDH_FMT_COUNTERVALUE_ITEM_W, PDH_FMT_DOUBLE, PDH_HCOUNTER, PDH_HQUERY, PDH_MORE_DATA,
        PdhAddEnglishCounterW, PdhCloseQuery, PdhCollectQueryData, PdhGetFormattedCounterArrayW, PdhOpenQueryW,
    };

    /// PDH_FMT_NOCAP100: в бусте частота больше 100 %.
    const FORMAT: u32 = PDH_FMT_DOUBLE | 0x8000;

    struct Query {
        query: PDH_HQUERY,
        counters: Vec<PDH_HCOUNTER>,
    }

    /// `PdhQuery.open`: счётчики добавлены по английским именам и сделан первый сбор.
    pub fn open(paths: &[&str]) -> Option<Box<dyn super::Counters>> {
        let mut query = null_mut();
        // SAFETY: указатели действительны на время вызова; запрос закрывает Drop.
        if unsafe { PdhOpenQueryW(null(), 0, &mut query) } != 0 {
            return None;
        }
        let mut q = Query { query, counters: vec![] };
        for p in paths {
            let wide: Vec<u16> = p.encode_utf16().chain([0]).collect();
            let mut counter = null_mut();
            // SAFETY: строка с нулём в конце, запрос открыт.
            if unsafe { PdhAddEnglishCounterW(q.query, wide.as_ptr(), 0, &mut counter) } != 0 {
                return None;
            }
            q.counters.push(counter);
        }
        super::Counters::collect(&mut q).ok()?;
        Some(Box::new(q))
    }

    impl super::Counters for Query {
        fn collect(&mut self) -> Result<(), String> {
            // SAFETY: запрос открыт до Drop.
            match unsafe { PdhCollectQueryData(self.query) } {
                0 => Ok(()),
                rc => Err(format!("PdhCollectQueryData {rc:#x}")),
            }
        }

        fn values(&self, index: usize) -> Result<Vec<(String, f64)>, String> {
            let counter = *self.counters.get(index).ok_or("нет такого счётчика")?;
            let fail = |rc: u32| format!("PdhGetFormattedCounterArrayW {rc:#x}");
            let (mut size, mut count) = (0u32, 0u32);
            // SAFETY: без буфера функция только сообщает нужный размер.
            let rc = unsafe { PdhGetFormattedCounterArrayW(counter, FORMAT, &mut size, &mut count, null_mut()) };
            if rc != PDH_MORE_DATA {
                return Err(fail(rc));
            }
            // имена экземпляров PDH кладёт в тот же буфер после массива, поэтому размер — в байтах
            let len = (size as usize).div_ceil(size_of::<PDH_FMT_COUNTERVALUE_ITEM_W>());
            let mut buf: Vec<PDH_FMT_COUNTERVALUE_ITEM_W> = Vec::with_capacity(len);
            // SAFETY: в буфере не меньше size байт, выравнивание — как у элемента массива.
            let rc = unsafe { PdhGetFormattedCounterArrayW(counter, FORMAT, &mut size, &mut count, buf.as_mut_ptr()) };
            if rc != 0 {
                return Err(fail(rc));
            }
            let mut out = Vec::with_capacity(count as usize);
            for i in 0..count as usize {
                // SAFETY: PDH заполнил count элементов; имя — строка с нулём в том же буфере; формат — double.
                unsafe {
                    let it = &*buf.as_ptr().add(i);
                    if it.FmtValue.CStatus > PDH_CSTATUS_NEW_DATA {
                        continue;
                    }
                    let n = (0..).take_while(|&k| *it.szName.add(k) != 0).count();
                    let name = String::from_utf16_lossy(std::slice::from_raw_parts(it.szName, n));
                    out.push((name, it.FmtValue.Anonymous.doubleValue));
                }
            }
            Ok(out)
        }
    }

    impl Drop for Query {
        fn drop(&mut self) {
            // SAFETY: запрос открыт в open и закрывается один раз.
            unsafe { PdhCloseQuery(self.query) };
        }
    }
}

#[cfg(not(windows))]
mod pdh {
    pub fn open(_: &[&str]) -> Option<Box<dyn super::Counters>> {
        None
    }
}

/// `CpuPerf`: «% Processor Performance» по ядрам — то же, по чему частоту считает диспетчер задач. Значение —
/// среднее с прошлого чтения.
struct CpuPerf {
    open: Open,
    query: Option<Box<dyn Counters>>,
    at: Instant,
    min_gap: Duration,
}

impl CpuPerf {
    fn new(open: Open) -> Self {
        Self { open, query: None, at: Instant::now(), min_gap: Duration::from_secs(1) }
    }

    /// `{"cpu_perf_pct": …, "cores": [{"id": "0,0", "perf": …}]}`; пусто — счётчика нет.
    fn read(&mut self) -> Map<String, Value> {
        if self.query.is_none() {
            self.query = (self.open)(&[r"\Processor Information(*)\% Processor Performance"]);
            self.at = Instant::now();
        }
        let Some(q) = self.query.as_mut() else {
            return Map::new();
        };
        std::thread::sleep(self.min_gap.saturating_sub(self.at.elapsed()));
        let Ok(values) = q.collect().and_then(|()| q.values(0)) else {
            self.query = None; // счётчики сломаны или перезапущены — открываем заново в следующий раз
            return Map::new();
        };
        self.at = Instant::now();
        let mut out = Map::new();
        let mut cores = vec![];
        let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
        for (name, v) in values {
            if name == "_Total" {
                out.insert("cpu_perf_pct".into(), json!(r1(v)));
            } else if name.split_once(',').is_some_and(|(a, b)| digits(a) && digits(b)) {
                cores.push(json!({"id": name, "perf": r1(v)}));
            }
        }
        if !cores.is_empty() {
            out.insert("cores".into(), Value::Array(cores));
        }
        out
    }
}

/// `DiskIO`: чтение и запись всех физических дисков машины, МБ/с, и занятость самого загруженного диска. Именно всей
/// машины: подкачку весов через mmap в счётчиках процесса сервера модели не видно.
pub struct DiskIo {
    open: Open,
    query: Option<Box<dyn Counters>>,
}

impl Default for DiskIo {
    fn default() -> Self {
        Self { open: pdh::open, query: None }
    }
}

impl DiskIo {
    /// null, пока мерить не с чем сравнивать или система счётчиков не даёт.
    pub fn sample(&mut self) -> Value {
        let Some(q) = self.query.as_mut() else {
            self.query = (self.open)(&[
                r"\PhysicalDisk(*)\Disk Read Bytes/sec",
                r"\PhysicalDisk(*)\Disk Write Bytes/sec",
                r"\PhysicalDisk(*)\% Idle Time",
            ]);
            return Value::Null;
        };
        let read = |q: &mut Box<dyn Counters>| -> Result<Value, String> {
            q.collect()?;
            Ok(disk_rates(&q.values(0)?, &q.values(1)?, &q.values(2)?))
        };
        read(q).unwrap_or_else(|_| {
            self.query = None;
            Value::Null
        })
    }
}

fn disk_rates(read: &[(String, f64)], write: &[(String, f64)], idle: &[(String, f64)]) -> Value {
    let mb_s = |v: &[(String, f64)]| {
        let total = v.iter().find(|(n, _)| n == "_Total").map_or(0.0, |(_, v)| *v);
        r1(total.max(0.0) / 1024f64.powi(2))
    };
    let least_idle = idle.iter().filter(|(n, _)| n != "_Total").map(|(_, v)| *v).reduce(f64::min);
    json!({"read_mb_s": mb_s(read), "write_mb_s": mb_s(write),
           "busy_percent": least_idle.map(|i| r1((100.0 - i).clamp(0.0, 100.0)))})
}

/// `battery_percent`: заряд батареи в процентах или None.
#[cfg(windows)]
fn battery_percent() -> Option<i64> {
    use windows_sys::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};
    let mut st = SYSTEM_POWER_STATUS::default();
    // SAFETY: структура действительна на время вызова.
    let ok = unsafe { GetSystemPowerStatus(&mut st) } != 0;
    (ok && st.BatteryLifePercent <= 100).then_some(st.BatteryLifePercent as i64)
}

#[cfg(not(windows))]
fn battery_percent() -> Option<i64> {
    None
}

// ---- WMI и nvidia-smi -------------------------------------------------------------------------------------------

/// `PsWorker.ask`: один запрос WMI. `command` — full или live.
fn ask_wmi(host: &dyn NodeHost, command: &str, timeout: Duration) -> Result<Map<String, Value>, String> {
    let argv = ["powershell", "-NoProfile", "-NonInteractive", "-Command", PS_SCRIPT].map(String::from);
    let o = host.run(&argv, timeout, None, None, Some(format!("{command}\n").as_bytes()));
    parse_wmi(&o, timeout)
}

fn parse_wmi(o: &Output, timeout: Duration) -> Result<Map<String, Value>, String> {
    if o.timed_out {
        return Err(format!("powershell не ответил за {} с", timeout.as_secs()));
    }
    let text = o.out();
    let Some(line) = text.lines().map(|l| l.trim().trim_start_matches('\u{feff}')).find(|l| !l.is_empty()) else {
        let why = o.err().trim().chars().take(150).collect::<String>();
        return Err(format!("powershell: {}", if why.is_empty() { "процесс завершился без ответа" } else { &why }));
    };
    match serde_json::from_str(line) {
        Ok(Value::Object(m)) => Ok(m),
        Ok(_) => Err("разбор ответа powershell: ответ не объект".into()),
        Err(e) => Err(format!("разбор ответа powershell: {e}")),
    }
}

/// `nvidia_gpus_detailed_smi`: полный набор датчиков каждой видеокарты NVIDIA.
fn gpus_detailed(host: &dyn NodeHost) -> Vec<Value> {
    const FIELDS: &str = "index,name,temperature.gpu,temperature.memory,clocks.sm,clocks.gr,clocks.mem,clocks.video,\
        power.draw,power.limit,fan.speed,utilization.gpu,utilization.memory,memory.used,memory.total,pstate";
    let argv = ["nvidia-smi".to_string(), format!("--query-gpu={FIELDS}"), "--format=csv,noheader,nounits".into()];
    let o = host.run(&argv, Duration::from_secs(4), None, None, None);
    if o.code != 0 {
        return vec![];
    }
    let mut out = vec![];
    for line in o.out().trim().lines() {
        let p: Vec<&str> = line.split(',').map(str::trim).collect();
        if p.len() < 16 {
            continue;
        }
        // [N/A] и [Not Supported] — null
        let n = |i: usize| num(&json!(p[i]));
        let (sm, graphics, used, total) = (n(4), n(5), n(13), n(14));
        let percent = match (used, total) {
            (Some(u), Some(t)) if u > 0.0 && t > 0.0 => Some(r1(u / t.max(1.0) * 100.0)),
            _ => None,
        };
        out.push(json!({"index": n(0).unwrap_or(0.0) as i64, "name": p[1], "temp_c": n(2), "mem_temp_c": n(3),
            "core_clock_mhz": graphics.filter(|v| *v != 0.0).or(sm), "sm_clock_mhz": sm, "mem_clock_mhz": n(6),
            "video_clock_mhz": n(7), "power_w": n(8), "power_limit_w": n(9), "fan_percent": n(10),
            "util_percent": n(11), "mem_util_percent": n(12), "mem_used_mb": used, "mem_total_mb": total,
            "mem_percent": percent, "pstate": p[15]}));
    }
    out
}

// ---- разбор -----------------------------------------------------------------------------------------------------

/// `_num`: число (или строка с числом), округлённое до десятых.
fn num(v: &Value) -> Option<f64> {
    let f = match v {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    };
    f.filter(|f| f.is_finite()).map(r1)
}

/// `_num(x)`, где ноль — тоже «нет значения» (проверки `if x` в Python).
fn nonzero(v: &Value) -> Option<f64> {
    num(v).filter(|v| *v != 0.0)
}

fn text(v: &Value) -> String {
    v.as_str().unwrap_or("").to_string()
}

fn list<'a>(raw: &'a Map<String, Value>, key: &str) -> &'a [Value] {
    raw.get(key).and_then(Value::as_array).map_or(&[], Vec::as_slice)
}

/// Датчик LibreHardwareMonitor.
struct Sensor {
    name: String,
    value: Option<f64>,
    parent: String,
    id: String,
}

impl Sensor {
    fn named(&self, part: &str) -> bool {
        self.name.to_lowercase().contains(part)
    }
    fn is_cpu(&self) -> bool {
        let i = self.id.to_lowercase();
        ["/amdcpu/", "/intelcpu/", "/cpu/"].iter().any(|p| i.contains(p))
    }
    fn is_gpu(&self) -> bool {
        let i = self.id.to_lowercase();
        ["/gpu", "nvidia", "amdgpu", "intelgpu"].iter().any(|p| i.contains(p))
    }
}

/// `parse_lhm`: датчики одного вида (`temperature`, `clock`, `fan`, `power`).
fn lhm_group(items: &[Value], kind: &str) -> Vec<Sensor> {
    items
        .iter()
        .filter(|i| i["t"].as_str().is_some_and(|t| t.eq_ignore_ascii_case(kind)))
        .map(|i| Sensor { name: text(&i["n"]), value: num(&i["v"]), parent: text(&i["p"]), id: text(&i["i"]) })
        .collect()
}

/// `pick`: первый датчик со значением, чьё имя содержит образец; образцы — по убыванию важности.
fn pick<'a>(sensors: &[&'a Sensor], patterns: &[&str]) -> Option<&'a Sensor> {
    patterns.iter().find_map(|p| sensors.iter().find(|s| s.value.is_some() && s.named(p)).copied())
}

/// `cpu_tdp_guess`: примерный TDP, только когда датчика мощности нет.
fn cpu_tdp_guess(name: &str) -> f64 {
    #[rustfmt::skip]
    const TABLE: [(&str, f64); 37] = [
        ("5600x", 65.0), ("5600", 65.0), ("5700x", 65.0), ("5800x3d", 105.0), ("5800", 105.0), ("5900", 105.0),
        ("5950", 105.0), ("7600", 65.0), ("7700", 65.0), ("7800x3d", 120.0), ("7900", 170.0), ("7950", 170.0),
        ("9600", 65.0), ("9700", 65.0), ("9800x3d", 120.0), ("3600", 65.0), ("3700", 65.0), ("3900", 105.0),
        ("2600", 65.0), ("i3", 60.0), ("i5", 65.0), ("i7", 125.0), ("i9", 125.0), ("ultra 9", 125.0),
        ("ultra 7", 65.0), ("m1 max", 30.0), ("m1 pro", 30.0), ("m1", 20.0), ("m2 max", 35.0), ("m2 pro", 32.0),
        ("m2", 22.0), ("m3 max", 40.0), ("m3 pro", 35.0), ("m3", 24.0), ("m4 max", 45.0), ("m4 pro", 38.0),
        ("m4", 26.0),
    ];
    let n = name.to_lowercase();
    TABLE.iter().find(|(key, _)| n.contains(key)).map_or(65.0, |(_, w)| *w)
}

/// Температура зоны ACPI похожа на настоящую: платы часто отдают постоянные 16,9 °C.
fn acpi_temp(raw: &Map<String, Value>) -> Option<f64> {
    list(raw, "acpi_temps").iter().filter_map(Value::as_f64).find(|t| (20.0..=110.0).contains(t))
}

/// Показания LibreHardwareMonitor: процессор — в `cpu`, вентиляторы и плата — в `res`.
fn read_lhm(items: &[Value], cpu: &mut Map<String, Value>, res: &mut Map<String, Value>) {
    let groups = ["temperature", "clock", "fan", "power"].map(|k| lhm_group(items, k));
    let [temps, clocks, fans, powers] = &groups;
    fn of_cpu(v: &[Sensor]) -> Vec<&Sensor> {
        v.iter().filter(|s| s.is_cpu()).collect()
    }
    let per_core = |v: &[&Sensor], unit: &str| -> Vec<Value> {
        v.iter().filter(|s| s.named("core #")).take(MAX_CORES).map(|s| json!({"name": s.name, unit: s.value})).collect()
    };
    let cpu_temps = of_cpu(temps);
    let best = pick(&cpu_temps, &["package", "tctl", "tdie", "cpu total", "core (tctl", "core #1"]);
    if let Some(t) = best.or(cpu_temps.first().copied()) {
        cpu.insert("temp_c".into(), json!(t.value));
        cpu.insert("temp_label".into(), json!(t.name));
    }
    cpu.insert("core_temps".into(), json!(per_core(&cpu_temps, "c")));
    let cpu_clocks = of_cpu(clocks);
    if let Some(bus) = pick(&cpu_clocks, &["bus speed"]) {
        cpu.insert("bus_mhz".into(), json!(bus.value));
    }
    let core_clocks = per_core(&cpu_clocks, "mhz");
    let mhz: Vec<f64> = core_clocks.iter().filter_map(|c| nonzero(&c["mhz"])).collect();
    if let Some(max) = mhz.iter().copied().reduce(f64::max) {
        cpu.insert("clock_mhz".into(), json!(max.round() as i64));
        cpu.insert("clock_avg_mhz".into(), json!((mhz.iter().sum::<f64>() / mhz.len() as f64).round() as i64));
    }
    cpu.insert("core_clocks".into(), json!(core_clocks));
    if let Some(p) = pick(&of_cpu(powers), &["package", "cpu total", "cores"]) {
        cpu.insert("power_w".into(), json!(p.value));
        cpu.insert("power_measured".into(), json!(true));
    }
    let spinning = fans.iter().filter(|s| s.value.is_some_and(|v| v != 0.0));
    let fans: Vec<Value> = spinning.map(|s| json!({"name": s.name, "rpm": s.value, "parent": s.parent})).collect();
    res.insert("fans".into(), json!(fans));
    let board: Vec<&Sensor> = temps.iter().filter(|s| !s.is_cpu() && !s.is_gpu()).collect();
    if let Some(t) = pick(&board, &["motherboard", "system", "temperature"]) {
        res.insert("motherboard_temp_c".into(), json!(t.value));
    }
}

fn gpu_watts(gpus: &[Value]) -> f64 {
    gpus.iter().filter_map(|g| g["power_w"].as_f64()).sum()
}

/// `Sensors.sample` для Windows: сырые показания -> ответ `/sensors`. `load` — загрузка процессора в процентах,
/// `brand` — его имя, если WMI молчит.
fn snapshot(raw: &Map<String, Value>, gpus: &[Value], load: f64, brand: &str, error: &str) -> Value {
    let get = |k: &str| raw.get(k).unwrap_or(&Value::Null);
    let lhm = list(raw, "lhm");
    let source = match lhm.is_empty() {
        true => "windows",
        false if text(get("lhm_ns")).to_lowercase().contains("libre") => "LibreHardwareMonitor",
        false => "OpenHardwareMonitor",
    };
    let base = num(get("cpu_base_mhz"));
    let perf = nonzero(get("cpu_perf_pct"));
    let effective = base.filter(|b| *b != 0.0).zip(perf).map(|(b, p)| (b * p / 100.0).round() as i64);
    let name = Some(text(get("cpu_name"))).filter(|n| !n.is_empty()).unwrap_or_else(|| brand.to_string());
    let mut cpu = Map::new();
    cpu.insert("name".into(), json!(name));
    cpu.insert("cores".into(), get("cpu_cores").clone());
    cpu.insert("threads".into(), get("cpu_threads").clone());
    cpu.insert("base_mhz".into(), json!(base));
    cpu.insert("load_percent".into(), json!(load));
    cpu.insert("effective_mhz".into(), json!(effective));
    cpu.insert("effective_source".into(), json!(perf.map(|_| "счётчик % Processor Performance")));

    let mut res = Map::new();
    let mut notes = vec![];
    if lhm.is_empty() {
        let acpi = acpi_temp(raw);
        cpu.insert("temp_c".into(), json!(acpi));
        if acpi.is_some() {
            cpu.insert("temp_label".into(), json!("ACPI thermal zone"));
        } else {
            notes.push(
                "Температура и мощность CPU, обороты кулеров: нужен LibreHardwareMonitor \
                 (запустите его с опцией Remote/WMI — агент подхватит данные автоматически)",
            );
        }
        let fans = list(raw, "wmi_fans").iter().filter(|f| truthy(&f["rpm"]));
        res.insert("fans".into(), fans.map(|f| json!({"name": f["name"], "rpm": f["rpm"]})).collect());
    } else {
        read_lhm(lhm, &mut cpu, &mut res);
    }
    if !cpu.contains_key("clock_mhz")
        && let Some(mhz) = effective
    {
        cpu.insert("clock_mhz".into(), json!(mhz));
    }
    if let Some(base) = base.filter(|b| *b != 0.0)
        && !cpu.get("core_clocks").is_some_and(truthy)
        && !list(raw, "cores").is_empty()
    {
        let clocks = list(raw, "cores").iter().filter_map(|c| {
            let mhz = (base * num(&c["perf"])? / 100.0).round() as i64;
            Some(json!({"name": format!("Core {}", text(&c["id"])), "mhz": mhz}))
        });
        cpu.insert("core_clocks".into(), clocks.take(MAX_CORES).collect());
    }
    if cpu.get("power_w").is_none_or(Value::is_null) {
        // датчика мощности нет — оценка по TDP и загрузке
        let tdp = cpu_tdp_guess(&name);
        let share = (load / 100.0).clamp(0.0, 1.0);
        cpu.insert("power_w".into(), json!(r1(tdp * (0.22 + 0.78 * share.powf(1.25)))));
        cpu.insert("power_measured".into(), json!(false));
        cpu.insert("tdp_w".into(), json!(tdp as i64));
    }

    let modules = list(raw, "ram");
    let first = modules.first().unwrap_or(&Value::Null);
    let total_gb = r1(modules.iter().filter_map(|m| num(&m["gb"])).sum());
    let dimms = if modules.is_empty() { 1 } else { modules.len() };
    let ram_w = r1(dimms as f64 * (DIMM_IDLE_W + (DIMM_LOAD_W - DIMM_IDLE_W) * (load / 100.0).min(1.0)));
    let cpu_w = cpu["power_w"].as_f64().unwrap_or(0.0);
    let measured = cpu.get("power_measured").is_some_and(truthy);
    let gpu_w = gpu_watts(gpus);
    let gpu_known = gpus.iter().any(|g| g["power_w"].is_number());
    let available = ["temp_c", "clock_mhz", "power_measured"].iter().any(|k| cpu.get(*k).is_some_and(truthy));
    let battery = list(raw, "battery").first();
    let mut out = json!({
        "source": source, "available": available || !gpus.is_empty(), "ts": bf_proto::unix_now(), "notes": notes,
        "cpu": cpu,
        "ram": {"modules": modules.len(), "total_gb": (total_gb != 0.0).then_some(total_gb),
                "speed_mhz": nonzero(&first["configured"]).or(num(&first["speed"])), "rated_mhz": num(&first["speed"]),
                "part": text(&first["part"]).trim(), "power_w_est": ram_w},
        "gpus": gpus, "fans": [],
        "power": {"cpu_w": cpu_w, "cpu_measured": measured,
                  "gpu_w": gpu_known.then_some((gpu_w * 1000.0).round() / 1000.0), "ram_w_est": ram_w,
                  "platform_w_est": PLATFORM_IDLE_W, "total_w_est": r1(cpu_w + gpu_w + ram_w + PLATFORM_IDLE_W),
                  "estimated": !measured},
        "battery": battery.map(|b| json!({"percent": b["charge"], "status": b["status"]})),
        "error": error,
    });
    for (k, v) in res {
        out[k] = v;
    }
    out
}

/// `_refresh_gpus`: в снимке видеокарты заменяются свежими, мощность пересчитывается.
fn with_gpus(mut d: Value, gpus: &[Value], gpu_ts: f64, polling: bool) -> Value {
    if gpus.is_empty() {
        return d;
    }
    if !truthy(&d["ts"]) {
        // первый медленный опрос ещё идёт — видеокарты показываем сразу, остальное подтянется
        let note = match polling {
            true => "Датчики процессора и платы ещё собираются…",
            false => "Опрос датчиков процессора и платы на этом узле выключен",
        };
        d = json!({"source": "nvml", "available": true, "ts": gpu_ts, "cpu": {}, "ram": {}, "fans": [], "power": {},
                   "battery": null, "notes": [note]});
    }
    d["gpus"] = json!(gpus);
    d["gpu_ts"] = json!(gpu_ts);
    if truthy(&d["power"]) {
        let w = r1(gpu_watts(gpus));
        let p = &mut d["power"];
        let rest: f64 = ["cpu_w", "ram_w_est", "platform_w_est"].iter().filter_map(|k| p[*k].as_f64()).sum();
        p["gpu_w"] = json!((w != 0.0).then_some(w));
        p["total_w_est"] = json!(r1(rest + w));
    }
    d
}

// ---- опрос ------------------------------------------------------------------------------------------------------

/// Состояние опроса: живёт в потоке датчиков.
struct Sampler {
    /// Ответ последнего полного запроса WMI с более свежими датчиками поверх.
    slow: Map<String, Value>,
    full_at: Option<Instant>,
    wmi_at: Option<Instant>,
    /// В WMI есть меняющиеся датчики (LibreHardwareMonitor или правдоподобная зона ACPI).
    live: bool,
    fails: u32,
    error: String,
    perf: CpuPerf,
    battery: fn() -> Option<i64>,
}

impl Sampler {
    fn new(open: Open, battery: fn() -> Option<i64>) -> Self {
        Self {
            slow: Map::new(),
            full_at: None,
            wmi_at: None,
            live: false,
            fails: 0,
            error: String::new(),
            perf: CpuPerf::new(open),
            battery,
        }
    }

    /// `_read_wmi`: какой запрос пора сделать, если пора.
    fn due(&self, now: Instant, watched: bool) -> Option<(&'static str, Duration)> {
        let wait = match self.fails {
            0 if watched || self.live => SLOW_INTERVAL,
            0 => SLOW_IDLE_INTERVAL,
            n => RETRY_MAX.min(SLOW_INTERVAL * 2u32.pow((n - 1).min(8))),
        };
        let passed = |at: Option<Instant>, wait: Duration| at.is_none_or(|t| now.saturating_duration_since(t) >= wait);
        if passed(self.full_at, wait) {
            Some(("full", Duration::from_secs(25)))
        } else if self.live && watched && passed(self.wmi_at, LIVE_INTERVAL) {
            Some(("live", Duration::from_secs(15)))
        } else {
            None
        }
    }

    fn read_wmi(&mut self, host: &dyn NodeHost, now: Instant, watched: bool) {
        let Some((command, timeout)) = self.due(now, watched) else {
            return;
        };
        let answer = ask_wmi(host, command, timeout);
        self.wmi_at = Some(now);
        // прежние показания за свежие не выдаём
        self.slow.retain(|k, _| !PS_LIVE_KEYS.contains(&k.as_str()));
        match answer {
            Ok(data) => {
                self.error.clear();
                self.fails = 0;
                if command == "full" {
                    self.slow.clear();
                    self.full_at = Some(now);
                }
                self.slow.extend(data);
                self.live = !list(&self.slow, "lhm").is_empty() || acpi_temp(&self.slow).is_some();
            }
            Err(e) => {
                self.error = e.chars().take(200).collect();
                self.fails += 1;
                self.live = false;
                self.full_at = Some(now);
            }
        }
    }

    /// `_windows_raw`.
    fn raw(&mut self, host: &dyn NodeHost, now: Instant, watched: bool) -> Map<String, Value> {
        self.read_wmi(host, now, watched);
        let mut raw = self.slow.clone();
        if let Some(b) = raw.get_mut("battery").and_then(|b| b.get_mut(0)).filter(|b| b.is_object())
            && let Some(p) = (self.battery)()
        {
            b["charge"] = json!(p);
        }
        raw.extend(self.perf.read());
        raw
    }
}

#[derive(Default)]
struct Wake {
    stop: bool,
    now: bool,
}

/// `Sensors`: последний снимок и видеокарты; опрос — в потоке `hub-sensors`.
pub struct Sensors {
    data: Mutex<Value>,
    gpus: Mutex<Option<(Instant, f64, Vec<Value>)>>,
    viewed_at: Mutex<Option<Instant>>,
    wake: (Mutex<Wake>, Condvar),
    polling: AtomicBool,
}

impl Default for Sensors {
    fn default() -> Self {
        Self {
            data: Mutex::new(json!({"source": "none", "available": false, "ts": 0})),
            gpus: Mutex::default(),
            viewed_at: Mutex::default(),
            wake: Default::default(),
            polling: AtomicBool::new(false),
        }
    }
}

impl Sensors {
    /// Датчики кто-то читает (интерфейс, хаб): опрос чаще, а после простоя — сразу.
    pub fn viewed(&self) {
        let idle = !self.watched();
        *self.viewed_at.lock().unwrap() = Some(Instant::now());
        if idle {
            self.wake.0.lock().unwrap().now = true;
            self.wake.1.notify_all();
        }
    }

    fn watched(&self) -> bool {
        self.viewed_at.lock().unwrap().is_some_and(|t| t.elapsed() <= VIEW)
    }

    /// Завершить поток опроса.
    pub fn stop(&self) {
        self.wake.0.lock().unwrap().stop = true;
        self.wake.1.notify_all();
    }

    /// Пауза до следующего опроса; false — узел остановлен.
    fn pause(&self, d: Duration) -> bool {
        let g = self.wake.0.lock().unwrap();
        let (mut g, _) = self.wake.1.wait_timeout_while(g, d, |w| !w.stop && !w.now).unwrap();
        g.now = false;
        !g.stop
    }

    /// `gpus_detailed_fresh`: видеокарты не старше `max_age`. На время `nvidia-smi` замок отпущен: другие запросы
    /// получают прежний замер.
    pub fn gpus(&self, host: &dyn NodeHost, max_age: Duration) -> (f64, Vec<Value>) {
        if let Some((at, ts, g)) = &*self.gpus.lock().unwrap()
            && at.elapsed() < max_age
        {
            return (*ts, g.clone());
        }
        let g = gpus_detailed(host);
        let ts = bf_proto::unix_now();
        *self.gpus.lock().unwrap() = Some((Instant::now(), ts, g.clone()));
        (ts, g)
    }

    /// `Sensors.get`: последний снимок.
    pub fn get(&self, host: &dyn NodeHost) -> Value {
        let d = self.data.lock().unwrap().clone();
        let (ts, gpus) = self.gpus(host, GPU_MAX_AGE);
        with_gpus(d, &gpus, ts, self.polling.load(Ordering::SeqCst))
    }
}

/// Запустить опрос датчиков узла. false — уже идёт, выключен (`Config::sensors`) или система не Windows.
pub fn start(node: &Arc<HubNode>) -> bool {
    let s = node.sensors.clone();
    if !cfg!(windows) || !node.cfg.sensors || s.polling.swap(true, Ordering::SeqCst) {
        return false;
    }
    let w = Arc::downgrade(node);
    std::thread::Builder::new()
        .name("hub-sensors".into())
        .spawn(move || {
            let mut sampler = Sampler::new(pdh::open, battery_percent);
            loop {
                // узел на время опроса не удерживаем: WMI отвечает секунды
                let Some(host) = w.upgrade().filter(|n| !n.stopped()).map(|n| n.host.clone()) else { return };
                let (started, watched) = (Instant::now(), s.watched());
                let raw = sampler.raw(&*host, started, watched);
                let (_, gpus) = s.gpus(&*host, GPU_MAX_AGE);
                // загрузка — после опроса: к первому снимку телеметрия уже сделала свой замер
                let Some(cpu) = w.upgrade().map(|n| n.telemetry.lock().unwrap()["cpu"].clone()) else { return };
                let load = cpu["percent"].as_f64().unwrap_or(0.0);
                let d = snapshot(&raw, &gpus, load, cpu["name"].as_str().unwrap_or(""), &sampler.error);
                *s.data.lock().unwrap() = d;
                let interval = if s.watched() { INTERVAL } else { IDLE_INTERVAL };
                if !s.pause(interval.saturating_sub(started.elapsed()).max(Duration::from_secs(1))) {
                    return;
                }
            }
        })
        .expect("поток датчиков");
    true
}

#[cfg(test)]
mod tests {
    use super::super::FakeNodeHost;
    use super::*;

    const SEC: Duration = Duration::from_secs(1);

    fn obj(v: Value) -> Map<String, Value> {
        v.as_object().unwrap().clone()
    }

    /// Постоянная часть ответа WMI (`STATIC` из test_windows_sensors.py).
    fn fixed() -> Value {
        let dimm = json!({"gb": 16, "speed": 3600, "configured": 3600, "part": "F4-3600C16 "});
        json!({"cpu_name": "AMD Ryzen 5 5600X", "cpu_base_mhz": 3701, "cpu_wmi_mhz": 3701, "cpu_cores": 6, "cpu_threads": 12,
               "ram": [dimm, dimm], "battery": [{"charge": 10, "status": 2}]})
    }

    fn lhm(temp: f64) -> Value {
        json!({"lhm_ns": r"root\LibreHardwareMonitor", "lhm": [
            {"n": "Core (Tctl/Tdie)", "t": "Temperature", "v": temp, "p": "/amdcpu/0", "i": "/amdcpu/0/temperature/2"},
            {"n": "Package", "t": "Power", "v": 45.2, "p": "/amdcpu/0", "i": "/amdcpu/0/power/0"},
            {"n": "CPU Fan", "t": "Fan", "v": 1200, "p": "/lpc/0", "i": "/lpc/0/fan/0"}]})
    }

    fn merged(a: Value, b: Value) -> Value {
        let mut m = obj(a);
        m.extend(obj(b));
        Value::Object(m)
    }

    /// Подставные счётчики: первый `collect` — в `open`, значения есть только после второго.
    struct FakeCounters {
        collected: u32,
        broken: bool,
        values: Vec<Vec<(String, f64)>>,
    }

    impl Counters for FakeCounters {
        fn collect(&mut self) -> Result<(), String> {
            self.collected += 1;
            if self.broken { Err("PdhCollectQueryData".into()) } else { Ok(()) }
        }
        fn values(&self, index: usize) -> Result<Vec<(String, f64)>, String> {
            if self.collected < 2 { Err("один сбор".into()) } else { Ok(self.values[index].clone()) }
        }
    }

    fn named(v: &[(&str, f64)]) -> Vec<(String, f64)> {
        v.iter().map(|(n, x)| (n.to_string(), *x)).collect()
    }

    fn fake(broken: bool, values: Vec<Vec<(String, f64)>>) -> Option<Box<dyn Counters>> {
        Some(Box::new(FakeCounters { collected: 1, broken, values }))
    }

    fn cpu_counters(_: &[&str]) -> Option<Box<dyn Counters>> {
        fake(false, vec![named(&[("0,0", 121.0), ("0,1", 119.04), ("0,_Total", 120.0), ("_Total", 120.0)])])
    }

    const MIB: f64 = 1048576.0;

    fn disk_counters(paths: &[&str]) -> Option<Box<dyn Counters>> {
        assert_eq!(paths.len(), 3);
        fake(
            false,
            vec![
                named(&[("0 C:", 10.0 * MIB), ("1 D:", 2.5 * MIB), ("_Total", 12.5 * MIB)]),
                named(&[("0 C:", 0.0), ("_Total", -1.0)]),
                named(&[("0 C:", 71.24), ("1 D:", 99.0), ("_Total", 5.0)]),
            ],
        )
    }

    fn sampler() -> Sampler {
        let mut s = Sampler::new(cpu_counters, || Some(77));
        s.perf.min_gap = Duration::ZERO;
        s
    }

    /// Опрос на время `now` после ответа WMI `reply` (None — powershell не ответил).
    struct Poll {
        s: Sampler,
        host: FakeNodeHost,
        t0: Instant,
    }

    impl Poll {
        fn new() -> Self {
            Self { s: sampler(), host: FakeNodeHost::new(), t0: Instant::now() }
        }
        fn at(&mut self, secs: u64, watched: bool, reply: Option<Value>) -> Value {
            self.host.replies.lock().unwrap().clear();
            match reply {
                Some(v) => self.host.reply("powershell", 0, &format!("\u{feff}\r\n{v}\r\n")),
                None => self.host.replies.lock().unwrap().push((
                    "powershell".into(),
                    Output { code: 124, timed_out: true, ..Default::default() },
                )),
            }
            let raw = self.s.raw(&self.host, self.t0 + SEC * secs as u32, watched);
            snapshot(&raw, &[], 50.0, "запасное имя", &self.s.error)
        }
        fn asked(&self) -> usize {
            self.host.ran().len()
        }
    }

    #[test]
    fn powershell_reply_is_parsed() {
        let out = |code: i32, stdout: &str, stderr: &str| Output {
            code,
            stdout: stdout.as_bytes().to_vec(),
            stderr: stderr.as_bytes().to_vec(),
            timed_out: code == 124,
        };
        let p = |o: Output| parse_wmi(&o, 25 * SEC);
        assert_eq!(p(out(0, "\u{feff}\r\n{\"cpu_name\":\"Процессор\",\"cpu_cores\":6}\r\n", "")).unwrap()["cpu_name"], "Процессор");
        assert!(p(out(0, "{}\r\n", "")).unwrap().is_empty());
        assert_eq!(p(out(124, "", "")).unwrap_err(), "powershell не ответил за 25 с");
        assert_eq!(p(out(1, "", "")).unwrap_err(), "powershell: процесс завершился без ответа");
        assert_eq!(p(out(127, "", "not found: powershell")).unwrap_err(), "powershell: not found: powershell");
        assert_eq!(p(out(0, "[1]", "")).unwrap_err(), "разбор ответа powershell: ответ не объект");
        assert!(p(out(0, "{\"a\":", "")).unwrap_err().starts_with("разбор ответа powershell: "));
    }

    #[test]
    fn answer_keeps_python_fields() {
        let res = Poll::new().at(0, true, Some(fixed()));
        let cpu = &res["cpu"];
        for k in ["name", "cores", "threads", "base_mhz", "load_percent", "effective_mhz", "effective_source", "clock_mhz",
                  "core_clocks", "temp_c", "power_w", "power_measured", "tdp_w"] {
            assert!(cpu.get(k).is_some(), "{k}");
        }
        assert_eq!((&cpu["name"], &cpu["cores"], &cpu["threads"]), (&json!("AMD Ryzen 5 5600X"), &json!(6), &json!(12)));
        assert_eq!(cpu["base_mhz"], 3701.0);
        assert_eq!(cpu["effective_mhz"], 4441, "буст выше 100 % не обрезан");
        assert_eq!(cpu["clock_mhz"], 4441);
        assert_eq!(cpu["core_clocks"], json!([{"name": "Core 0,0", "mhz": 4478}, {"name": "Core 0,1", "mhz": 4404}]));
        assert_eq!(cpu["temp_c"], Value::Null);
        assert_eq!((&cpu["power_measured"], &cpu["tdp_w"]), (&json!(false), &json!(65)));
        // 65 · (0,22 + 0,78 · 0,5^1,25)
        assert_eq!(cpu["power_w"], 35.6);
        assert_eq!(res["ram"], json!({"modules": 2, "total_gb": 32.0, "speed_mhz": 3600.0, "rated_mhz": 3600.0,
                                      "part": "F4-3600C16", "power_w_est": 4.8}));
        assert_eq!(res["battery"], json!({"percent": 77, "status": 2}), "процент — свежий, не из ответа WMI");
        assert_eq!(res["power"], json!({"cpu_w": 35.6, "cpu_measured": false, "gpu_w": null, "ram_w_est": 4.8,
                                        "platform_w_est": 35.0, "total_w_est": 75.4, "estimated": true}));
        assert_eq!((&res["source"], &res["available"], &res["error"]), (&json!("windows"), &json!(true), &json!("")));
        assert!(res["notes"][0].as_str().unwrap().contains("нужен LibreHardwareMonitor (запустите"), "{res}");
        assert_eq!((&res["gpus"], &res["fans"]), (&json!([]), &json!([])));
        assert!(res["ts"].as_f64().unwrap() > 1.7e9);
    }

    #[test]
    fn nothing_known_is_null_not_zero() {
        let res = snapshot(&Map::new(), &[], 0.0, "Процессор", "powershell: нет");
        assert_eq!(res["available"], false);
        assert_eq!(res["error"], "powershell: нет");
        assert_eq!(res["cpu"]["name"], "Процессор");
        for k in ["cores", "threads", "base_mhz", "effective_mhz", "effective_source", "temp_c"] {
            assert_eq!(res["cpu"][k], Value::Null, "{k}");
        }
        assert_eq!(res["ram"], json!({"modules": 0, "total_gb": null, "speed_mhz": null, "rated_mhz": null, "part": "", "power_w_est": 1.6}));
        assert_eq!(res["battery"], Value::Null);
    }

    #[test]
    fn lhm_sensors_are_grouped() {
        let items = [
            json!({"n": "CPU Core #1", "t": "Temperature", "v": 55.04, "p": "/intelcpu/0", "i": "/intelcpu/0/temperature/0"}),
            json!({"n": "CPU Core #2", "t": "Temperature", "v": 57, "p": "/intelcpu/0", "i": "/intelcpu/0/temperature/1"}),
            json!({"n": "CPU Package", "t": "Temperature", "v": 61.5, "p": "/intelcpu/0", "i": "/intelcpu/0/temperature/9"}),
            json!({"n": "GPU Core", "t": "Temperature", "v": 80, "p": "/gpu-nvidia/0", "i": "/gpu-nvidia/0/temperature/0"}),
            json!({"n": "Temperature #1", "t": "Temperature", "v": 38, "p": "/lpc/0", "i": "/lpc/nct6798d/temperature/0"}),
            json!({"n": "Bus Speed", "t": "Clock", "v": 100.1, "p": "/intelcpu/0", "i": "/intelcpu/0/clock/0"}),
            json!({"n": "CPU Core #1", "t": "Clock", "v": 4500, "p": "/intelcpu/0", "i": "/intelcpu/0/clock/1"}),
            json!({"n": "CPU Core #2", "t": "Clock", "v": 4300, "p": "/intelcpu/0", "i": "/intelcpu/0/clock/2"}),
            json!({"n": "GPU Core", "t": "Clock", "v": 1900, "p": "/gpu-nvidia/0", "i": "/gpu-nvidia/0/clock/0"}),
            json!({"n": "CPU Cores", "t": "Power", "v": 50, "p": "/intelcpu/0", "i": "/intelcpu/0/power/1"}),
            json!({"n": "CPU Package", "t": "Power", "v": 65.3, "p": "/intelcpu/0", "i": "/intelcpu/0/power/0"}),
            json!({"n": "Fan #1", "t": "Fan", "v": 900, "p": "/lpc/0", "i": "/lpc/nct6798d/fan/0"}),
            json!({"n": "Fan #2", "t": "Fan", "v": 0, "p": "/lpc/0", "i": "/lpc/nct6798d/fan/1"}),
            json!({"n": "Vcore", "t": "Voltage", "v": 1.2, "p": "/lpc/0", "i": "/lpc/nct6798d/voltage/0"}),
        ];
        assert_eq!(["temperature", "clock", "power", "fan", "load"].map(|k| lhm_group(&items, k).len()), [5, 4, 2, 2, 0]);
        let raw = obj(json!({"lhm_ns": r"root\OpenHardwareMonitor", "lhm": items, "cpu_base_mhz": 3600, "cpu_perf_pct": 110}));
        let res = snapshot(&raw, &[], 10.0, "Intel Core i7-7700K", "");
        assert_eq!(res["source"], "OpenHardwareMonitor");
        assert_eq!(res["notes"], json!([]));
        let cpu = &res["cpu"];
        assert_eq!((&cpu["temp_c"], &cpu["temp_label"]), (&json!(61.5), &json!("CPU Package")));
        assert_eq!(cpu["core_temps"], json!([{"name": "CPU Core #1", "c": 55.0}, {"name": "CPU Core #2", "c": 57.0}]));
        assert_eq!(cpu["core_clocks"], json!([{"name": "CPU Core #1", "mhz": 4500.0}, {"name": "CPU Core #2", "mhz": 4300.0}]));
        assert_eq!((&cpu["clock_mhz"], &cpu["clock_avg_mhz"], &cpu["bus_mhz"]), (&json!(4500), &json!(4400), &json!(100.1)));
        assert_eq!((&cpu["power_w"], &cpu["power_measured"], cpu.get("tdp_w")), (&json!(65.3), &json!(true), None));
        assert_eq!(res["fans"], json!([{"name": "Fan #1", "rpm": 900.0, "parent": "/lpc/0"}]));
        assert_eq!(res["motherboard_temp_c"], 38.0);
        assert_eq!((&res["power"]["cpu_measured"], &res["power"]["estimated"]), (&json!(true), &json!(false)));
    }

    #[test]
    fn cpu_temperature_is_chosen_by_name_then_first() {
        let temp = |sensors: &[(&str, Option<f64>, &str)]| {
            let items: Vec<Value> = sensors.iter().map(|(n, v, id)| json!({"n": n, "t": "Temperature", "v": v, "i": id})).collect();
            let res = snapshot(&obj(json!({"lhm_ns": "root/LibreHardwareMonitor", "lhm": items})), &[], 0.0, "", "");
            res["cpu"].get("temp_c").cloned()
        };
        let amd = "/amdcpu/0/temperature/0";
        // образцы важнее порядка датчиков; у датчика без значения место занимает следующий
        assert_eq!(temp(&[("CCD1 (Tdie)", Some(50.0), amd), ("Core (Tctl/Tdie)", Some(61.5), amd)]), Some(json!(61.5)));
        assert_eq!(temp(&[("CPU Package", None, amd), ("Core (Tctl/Tdie)", Some(61.5), amd)]), Some(json!(61.5)));
        assert_eq!(temp(&[("Датчик", Some(44.0), amd)]), Some(json!(44.0)));
        // температура видеокарты за температуру процессора не выдаётся
        assert_eq!(temp(&[("GPU Package", Some(80.0), "/gpu-nvidia/0/temperature/0")]), None);
    }

    #[test]
    fn acpi_zone_only_when_plausible() {
        let temp = |t: Value| snapshot(&obj(json!({"acpi_temps": t})), &[], 0.0, "", "")["cpu"].clone();
        assert_eq!(temp(json!([16.9, 45.0]))["temp_c"], 45.0);
        assert_eq!(temp(json!([45.0]))["temp_label"], "ACPI thermal zone");
        assert_eq!(temp(json!([16.9, 16.9, null]))["temp_c"], Value::Null);
    }

    #[test]
    fn wmi_is_asked_once_a_minute() {
        let mut p = Poll::new();
        for i in 0..60 {
            p.at(i * 5, true, Some(merged(fixed(), json!({"acpi_temps": [16.9]}))));
        }
        assert_eq!(p.asked(), 5, "без датчиков в WMI — один процесс PowerShell в минуту, а не на каждый опрос");
        let mut p = Poll::new();
        for i in 0..40 {
            p.at(i * 15, false, Some(fixed()));
        }
        assert_eq!(p.asked(), 1, "никто не смотрит — раз в 10 минут");
        assert_eq!(p.at(600, true, Some(fixed()))["cpu"]["cores"], 6);
        assert_eq!(p.asked(), 2);
    }

    #[test]
    fn monitor_is_read_twice_a_minute_and_disappears() {
        let mut p = Poll::new();
        let res = p.at(0, true, Some(merged(fixed(), lhm(61.5))));
        assert_eq!((&res["source"], &res["cpu"]["temp_c"]), (&json!("LibreHardwareMonitor"), &json!(61.5)));
        assert_eq!(res["fans"][0]["rpm"], 1200.0);
        p.at(25, true, Some(lhm(99.0)));
        assert_eq!(p.asked(), 1);
        let res = p.at(30, true, Some(lhm(70.0)));
        assert_eq!((&res["cpu"]["temp_c"], &res["cpu"]["cores"]), (&json!(70.0), &json!(6)));
        // LibreHardwareMonitor закрыли — старые показания не висят, постоянные поля остаются
        let res = p.at(60, true, Some(fixed()));
        assert_eq!((&res["source"], &res["cpu"]["temp_c"]), (&json!("windows"), &Value::Null));
        p.at(95, true, Some(json!({})));
        assert_eq!(p.asked(), 3);
        // вернулся — подхвачен в течение минуты
        assert_eq!(p.at(120, true, Some(merged(fixed(), lhm(50.0))))["source"], "LibreHardwareMonitor");
    }

    #[test]
    fn wmi_failure_keeps_static_and_retries_rarely() {
        let mut p = Poll::new();
        p.at(0, true, Some(merged(fixed(), lhm(61.5))));
        let res = p.at(30, true, None);
        assert_eq!((&res["cpu"]["name"], &res["source"]), (&json!("AMD Ryzen 5 5600X"), &json!("windows")));
        assert_eq!(res["error"], "powershell не ответил за 15 с");
        p.at(85, true, None);
        assert_eq!(p.asked(), 2);
        let res = p.at(90, true, Some(merged(fixed(), lhm(61.5))));
        assert_eq!((&res["source"], &res["error"]), (&json!("LibreHardwareMonitor"), &json!("")));

        // PowerShell не работает совсем: паузы растут до 10 минут, частоты ядер остаются
        let mut p = Poll::new();
        for i in 0..720 {
            let res = p.at(i * 5, true, None);
            assert!(res["error"].as_str().unwrap().contains("не ответил"));
        }
        assert!(p.asked() <= 11, "{}", p.asked());
        assert_eq!(p.s.perf.read()["cpu_perf_pct"], 120.0);
    }

    #[test]
    fn disk_rates_need_two_snapshots() {
        let mut d = DiskIo { open: disk_counters, query: None };
        assert_eq!(d.sample(), Value::Null, "сравнивать ещё не с чем");
        assert_eq!(d.sample(), json!({"read_mb_s": 12.5, "write_mb_s": 0.0, "busy_percent": 28.8}));
        // счётчики сломались — null и новое открытие, а не прежние числа
        d.query = fake(true, vec![]);
        assert_eq!(d.sample(), Value::Null);
        assert!(d.query.is_none());
        assert_eq!(d.sample(), Value::Null);
        assert_eq!(d.sample()["read_mb_s"], 12.5);
        let mut none = DiskIo { open: |_| None, query: None };
        assert_eq!((none.sample(), none.sample()), (Value::Null, Value::Null));
        assert_eq!(disk_rates(&[], &[], &[]), json!({"read_mb_s": 0.0, "write_mb_s": 0.0, "busy_percent": null}));
    }

    #[test]
    fn nvidia_smi_is_parsed_and_power_recounted() {
        let host = FakeNodeHost::new();
        host.reply("nvidia-smi", 0, "0, NVIDIA GeForce RTX 3060, 47, [N/A], 1807, 1822, 7300, 1620, 88.44, 170.00, 41, 63, 22, 6144, 12288, P2\nмусор\n");
        let s = Sensors::default();
        let (ts, g) = s.gpus(&host, SEC);
        assert_eq!(json!(g), json!([{"index": 0, "name": "NVIDIA GeForce RTX 3060", "temp_c": 47.0, "mem_temp_c": null,
            "core_clock_mhz": 1822.0, "sm_clock_mhz": 1807.0, "mem_clock_mhz": 7300.0, "video_clock_mhz": 1620.0,
            "power_w": 88.4, "power_limit_w": 170.0, "fan_percent": 41.0, "util_percent": 63.0, "mem_util_percent": 22.0,
            "mem_used_mb": 6144.0, "mem_total_mb": 12288.0, "mem_percent": 50.0, "pstate": "P2"}]));
        // до первого снимка видеокарты видны сразу
        let first = s.get(&host);
        assert_eq!((&first["source"], &first["available"], &first["gpu_ts"]), (&json!("nvml"), &json!(true), &json!(ts)));
        assert_eq!(host.ran().len(), 1, "замер моложе GPU_MAX_AGE повторно не снимается");
        *s.data.lock().unwrap() = snapshot(&obj(fixed()), &[], 0.0, "", "");
        let p = s.get(&host)["power"].clone();
        assert_eq!((&p["gpu_w"], &p["total_w_est"]), (&json!(88.4), &json!(r1(14.3 + 88.4 + 3.2 + 35.0))));
        // карт NVIDIA нет — снимок как есть
        let none = Sensors::default();
        assert_eq!(none.get(&FakeNodeHost::new()), json!({"source": "none", "available": false, "ts": 0}));
    }

    #[test]
    fn viewer_wakes_an_idle_poll_and_stop_ends_it() {
        let s = Sensors::default();
        assert!(!s.watched());
        s.viewed();
        assert!(s.watched());
        let t = Instant::now();
        assert!(s.pause(20 * SEC) && t.elapsed() < 5 * SEC, "после простоя опрос сразу");
        s.viewed();
        assert!(!s.wake.0.lock().unwrap().now, "частые обращения опрос не ускоряют");
        s.stop();
        assert!(!s.pause(20 * SEC) && t.elapsed() < 5 * SEC);
    }

    /// Живые счётчики этого ПК, только чтение.
    #[cfg(windows)]
    #[test]
    fn live_pdh_counters() {
        let mut perf = CpuPerf::new(pdh::open);
        let d = perf.read();
        let total = d["cpu_perf_pct"].as_f64().unwrap();
        assert!(total > 1.0 && total < 400.0, "{total}");
        let cores = d["cores"].as_array().unwrap();
        assert_eq!(cores.len(), std::thread::available_parallelism().unwrap().get());
        assert!(cores.iter().all(|c| c["perf"].as_f64().unwrap() > 0.0));

        let mut disk = DiskIo::default();
        assert_eq!(disk.sample(), Value::Null);
        std::thread::sleep(Duration::from_millis(300));
        let v = disk.sample();
        assert!(v["read_mb_s"].as_f64().unwrap() >= 0.0 && v["write_mb_s"].as_f64().unwrap() >= 0.0, "{v}");
        assert!((0.0..=100.0).contains(&v["busy_percent"].as_f64().unwrap()), "{v}");
        assert!(pdh::open(&[r"\Нет такого(*)\счётчика"]).is_none());
    }
}
