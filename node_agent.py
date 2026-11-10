"""
BlackFox node agent v2 — telemetry, system info, model downloads and a
whitelisted set of management actions for one cluster node.

Run on every remote node (MacBook, laptop, …) next to LM Studio / llama.cpp:

    python3 node_agent.py                 # 0.0.0.0:8766
    python3 node_agent.py 9000            # custom port
    python3 node_agent.py 8766 --secret S # signed (HMAC) control from the hub; also BLACKFOX_SECRET

Without a cluster secret the agent is fail-closed (ADR Bastion, Э0a): every POST answers
403 {"error":"not_enrolled"}; read-only GETs work from private networks as before.
BLACKFOX_INSECURE_TEST=1 restores the old unsigned behaviour, only when bound to 127.0.0.1.

Endpoints (all JSON):
    GET  /telemetry, /health     CPU / RAM / GPU sample; liveness
    GET  /sysinfo                hostname, OS, network interfaces, Wi-Fi, Tailscale, public IP,
                                 LM Studio models (lms ls/ps), disks, llama-server processes   [signed]
    GET  /speedtest?bytes=N      N random bytes (download throughput measurement)              [signed]
    POST /upload                 discards the body (upload throughput; signed with empty body) [signed]
    POST /exec {action, args}    whitelisted management action (see ACTIONS)                   [signed]
    GET  /downloads, /actions    download jobs; action list and build (/actions: loopback free)[signed]
    POST /download {source}      start a download ("lms:<model>" or "url:https://…")          [signed]
    POST /download/cancel {id}                                                                 [signed]

The hub imports this file as a library for the node(s) running on the hub
machine itself, so everything is written as plain functions.  Stdlib only;
psutil is used if present.
"""

import os
import sys

# Свой каталог — первым в sys.path: при запуске с -I или через ._pth (приватный Python установщика)
# ленивый `import shield` иначе не находит модуль рядом с агентом (ADR Bastion, Э0a).
try:
    _AGENT_DIR = os.path.dirname(os.path.abspath(__file__))
except NameError:                                   # exec без __file__
    _AGENT_DIR = os.path.dirname(os.path.abspath(sys.argv[0] or "."))
if _AGENT_DIR and (not sys.path or sys.path[0] != _AGENT_DIR):
    sys.path.insert(0, _AGENT_DIR)

import atexit
import base64
import copy
import ctypes
import hashlib
import hmac
import http.client
import http.server
import io
import ipaddress
import itertools
import json
import math
import platform
import re
import shutil
import socket
import stat
import subprocess
import threading
import tempfile
import time
import urllib.error
import urllib.parse
import urllib.request

import uuid
from pathlib import Path

# Вывод всегда в UTF-8: при перенаправлении в файл или в консоли с cp866/cp1252
# кириллица в сообщениях иначе роняла сервер (UnicodeEncodeError) ещё до запуска.
for _stream in (sys.stdout, sys.stderr):
    try:
        _stream.reconfigure(encoding="utf-8", errors="replace")
    except Exception:
        pass


VERSION = "2.0"
AGENT_FILE = os.path.abspath(__file__) if "__file__" in globals() else os.path.abspath(sys.argv[0])


def _file_build():
    """Сборка агента — начало SHA-256 его файла: по ней хаб видит, у кого старая версия."""
    try:
        with open(AGENT_FILE, "rb") as f:
            return hashlib.sha256(f.read()).hexdigest()[:12]
    except Exception:
        return ""


BUILD = _file_build()
_SERVERS = []        # серверы агента (основной и контур) — самообновление их закрывает перед перезапуском
_PORT = 8766
SYSTEM = {"win32": "Windows", "darwin": "Darwin"}.get(sys.platform) or ("Linux" if sys.platform.startswith("linux") else platform.system())   # без WMI на Windows
IS_WIN = SYSTEM == "Windows"
HOME = Path.home()
LMSTUDIO_DIR = HOME / ".lmstudio"
MODELS_DIR = LMSTUDIO_DIR / "models"
AGENT_TOKEN = ""     # legacy shared bearer token
AGENT_SECRET = ""    # HMAC secret for signed control requests (preferred)
ALLOW_CIDRS = []     # extra networks allowed to reach control endpoints
_SECRET_FROM_ENV = False   # секрет пришёл из BLACKFOX_SECRET: из окружения он убран, перезапуску после обновления его вернуть


def no_shell():
    """Человек на узле сам выключил исполнение (BLACKFOX_NO_SHELL). Хаб это снять не может."""
    return bool(os.environ.get("BLACKFOX_NO_SHELL"))

try:
    import psutil  # optional
except Exception:  # pragma: no cover
    psutil = None


def _run(cmd, timeout=15, **kw):
    """Run a command, return (rc, stdout, stderr). Never raises."""
    try:
        if IS_WIN:
            if "creationflags" not in kw:
                kw["creationflags"] = getattr(subprocess, "CREATE_NO_WINDOW", 0x08000000)
            if "startupinfo" not in kw:
                si = subprocess.STARTUPINFO()
                si.dwFlags |= subprocess.STARTF_USESHOWWINDOW
                si.wShowWindow = 0  # SW_HIDE
                kw["startupinfo"] = si
        res = subprocess.run(cmd, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True,
                             timeout=timeout, encoding="utf-8", errors="replace", **kw)
        return res.returncode, res.stdout, res.stderr
    except FileNotFoundError:
        return 127, "", f"not found: {cmd[0]}"
    except subprocess.TimeoutExpired:
        return 124, "", f"timeout after {timeout}s"
    except Exception as e:
        return 1, "", str(e)


def cpu_brand():
    try:
        if IS_WIN:
            import winreg
            with winreg.OpenKey(winreg.HKEY_LOCAL_MACHINE, r"HARDWARE\DESCRIPTION\System\CentralProcessor\0") as k:
                return winreg.QueryValueEx(k, "ProcessorNameString")[0].strip()
        if SYSTEM == "Darwin":
            return subprocess.check_output(["sysctl", "-n", "machdep.cpu.brand_string"], text=True, timeout=2).strip()
        with open("/proc/cpuinfo") as f:
            for line in f:
                if line.lower().startswith("model name"):
                    return line.split(":", 1)[1].strip()
    except Exception:
        pass
    return platform.processor() or platform.machine()


# ---------------------------------------------------------------------------
# CPU / RAM / GPU sampling
# ---------------------------------------------------------------------------

class CpuSampler:
    def __init__(self):
        self.prev = None
        self.percent = 0.0
        self.name = cpu_brand()
        self.cores = os.cpu_count() or 0

    def sample(self):
        try:
            if psutil:
                self.percent = round(psutil.cpu_percent(interval=None), 1)
            elif IS_WIN:
                self._win()
            elif SYSTEM == "Linux":
                self._linux()
            elif SYSTEM == "Darwin":
                self._mac()
        except Exception:
            pass
        return {"percent": self.percent, "name": self.name, "cores": self.cores}

    def _win(self):
        class FILETIME(ctypes.Structure):
            _fields_ = [('lo', ctypes.c_ulong), ('hi', ctypes.c_ulong)]
        idle, kern, user = FILETIME(), FILETIME(), FILETIME()
        ctypes.windll.kernel32.GetSystemTimes(ctypes.byref(idle), ctypes.byref(kern), ctypes.byref(user))
        f = lambda t: (t.hi << 32) + t.lo
        cur = (f(idle), f(kern), f(user))
        if self.prev:
            di, dk, du = (cur[i] - self.prev[i] for i in range(3))
            tot = dk + du
            if tot > 0:
                self.percent = round(max(0.0, min(100.0, (tot - di) / tot * 100)), 1)
        self.prev = cur

    def _linux(self):
        with open("/proc/stat") as f:
            parts = f.readline().split()
        vals = list(map(int, parts[1:8]))
        idle = vals[3] + vals[4]
        total = sum(vals)
        if self.prev:
            dt = total - self.prev[1]
            di = idle - self.prev[0]
            if dt > 0:
                self.percent = round(max(0.0, min(100.0, (dt - di) / dt * 100)), 1)
        self.prev = (idle, total)

    def _mac(self):
        out = subprocess.check_output(["top", "-l", "1", "-n", "0", "-s", "0"], text=True, timeout=4)
        m = re.search(r"CPU usage:\s*([\d.]+)% user,\s*([\d.]+)% sys,\s*([\d.]+)% idle", out)
        if m:
            self.percent = round(100.0 - float(m.group(3)), 1)


def _swap_result(used, total, source):
    if total < 0 or used < 0 or used > total:
        return None
    return {"used_bytes": used, "total_bytes": total,
            "percent": round(used / total * 100, 1) if total else 0, "source": source}


def _sample_windows_swap():
    # EnumPageFiles reports actual pagefile use; CommitTotal includes RAM.
    from ctypes import wintypes

    class PerformanceInformation(ctypes.Structure):
        _fields_ = [("cb", wintypes.DWORD)] + [(name, ctypes.c_size_t) for name in
            ("CommitTotal", "CommitLimit", "CommitPeak", "PhysicalTotal", "PhysicalAvailable",
             "SystemCache", "KernelTotal", "KernelPaged", "KernelNonpaged", "PageSize")] + [
            (name, wintypes.DWORD) for name in ("HandleCount", "ProcessCount", "ThreadCount")]

    class PageFileInformation(ctypes.Structure):
        _fields_ = [("cb", wintypes.DWORD), ("Reserved", wintypes.DWORD)] + [
            (name, ctypes.c_size_t) for name in ("TotalSize", "TotalInUse", "PeakUsage")]

    psapi = ctypes.WinDLL("psapi", use_last_error=True)
    perf = PerformanceInformation()
    perf.cb = ctypes.sizeof(perf)
    psapi.GetPerformanceInfo.argtypes = [ctypes.POINTER(PerformanceInformation), wintypes.DWORD]
    psapi.GetPerformanceInfo.restype = wintypes.BOOL
    if not psapi.GetPerformanceInfo(ctypes.byref(perf), perf.cb) or not perf.PageSize:
        return None
    counts = {"used": 0, "total": 0}
    callback_type = ctypes.WINFUNCTYPE(wintypes.BOOL, ctypes.c_void_p, ctypes.POINTER(PageFileInformation), wintypes.LPCWSTR)

    @callback_type
    def collect(context, info, filename):
        counts["used"] += info.contents.TotalInUse
        counts["total"] += info.contents.TotalSize
        return True

    psapi.EnumPageFilesW.argtypes = [callback_type, ctypes.c_void_p]
    psapi.EnumPageFilesW.restype = wintypes.BOOL
    if not psapi.EnumPageFilesW(collect, None):
        return None
    return _swap_result(counts["used"] * perf.PageSize, counts["total"] * perf.PageSize, "Windows EnumPageFilesW")


def _sample_linux_swap():
    with open("/proc/meminfo") as f:
        text = f.read()
    values = {}
    for field in ("SwapTotal", "SwapFree"):
        m = re.search(r"^" + field + r":\s*(\d+)\s+kB\s*$", text, re.M)
        if not m:
            return None
        values[field] = int(m.group(1)) * 1024
    return _swap_result(values["SwapTotal"] - values["SwapFree"], values["SwapTotal"], "Linux /proc/meminfo")


def _sample_macos_swap():
    """macOS disk-backed swap; allocated size is dynamic, not a fixed limit."""
    try:
        out = subprocess.check_output(["sysctl", "-n", "vm.swapusage"], text=True, timeout=2)
        values = {}
        units = {"": 1, "B": 1, "K": 1024, "M": 1024 ** 2, "G": 1024 ** 3, "T": 1024 ** 4}
        for field in ("total", "used"):
            m = re.search(r"\b" + field + r"\s*=\s*(\d+(?:\.\d+)?)\s*([BKMGT]?)(?=\s|$)", out, re.I)
            if not m:
                return None
            values[field] = int(float(m.group(1)) * units[m.group(2).upper()])
        total, used = values["total"], values["used"]
        return _swap_result(used, total, "sysctl vm.swapusage")
    except Exception:
        return None


def sample_swap():
    """System-wide swap/pagefile use; None means missing data, not zero use."""
    try:
        if SYSTEM == "Windows":
            return _sample_windows_swap()
        if SYSTEM == "Linux":
            return _sample_linux_swap()
        if SYSTEM == "Darwin":
            return _sample_macos_swap()
    except Exception:
        pass
    return None


def sample_memory_pressure():
    """Read macOS kernel pressure notifications, never infer them from RAM use."""
    try:
        raw = int(subprocess.check_output(
            ["sysctl", "-n", "kern.memorystatus_vm_pressure_level"], text=True, timeout=2).strip())
        # sysctl exposes NOTE_MEMORYSTATUS_PRESSURE_* flags, not internal enums.
        status = {1: "normal", 2: "warning", 4: "critical"}.get(raw)
        if status:
            return {"status": status, "raw_level": raw, "source": "kern.memorystatus_vm_pressure_level"}
    except Exception:
        pass
    return None


def sample_ram():
    ram = _sample_physical_ram()
    ram["swap"] = sample_swap()
    if SYSTEM == "Darwin":
        ram["pressure"] = sample_memory_pressure()
    return ram


def _sample_physical_ram():
    try:
        if psutil:
            vm = psutil.virtual_memory()
            return {"percent": int(vm.percent), "used_gb": round((vm.total - vm.available) / 1024 ** 3, 1), "total_gb": round(vm.total / 1024 ** 3, 1)}
        if IS_WIN:
            class MEMORYSTATUSEX(ctypes.Structure):
                _fields_ = [('dwLength', ctypes.c_ulong), ('dwMemoryLoad', ctypes.c_ulong),
                            ('ullTotalPhys', ctypes.c_ulonglong), ('ullAvailPhys', ctypes.c_ulonglong),
                            ('ullTotalPageFile', ctypes.c_ulonglong), ('ullAvailPageFile', ctypes.c_ulonglong),
                            ('ullTotalVirtual', ctypes.c_ulonglong), ('ullAvailVirtual', ctypes.c_ulonglong),
                            ('sullAvailExtendedVirtual', ctypes.c_ulonglong)]
            st = MEMORYSTATUSEX()
            st.dwLength = ctypes.sizeof(MEMORYSTATUSEX)
            ctypes.windll.kernel32.GlobalMemoryStatusEx(ctypes.byref(st))
            return {"percent": int(st.dwMemoryLoad), "used_gb": round((st.ullTotalPhys - st.ullAvailPhys) / 1024 ** 3, 1), "total_gb": round(st.ullTotalPhys / 1024 ** 3, 1)}
        if SYSTEM == "Linux":
            info = {}
            with open("/proc/meminfo") as f:
                for line in f:
                    k, v = line.split(":", 1)
                    info[k] = int(v.strip().split()[0]) * 1024
            total, avail = info["MemTotal"], info.get("MemAvailable", info.get("MemFree", 0))
            return {"percent": int((total - avail) / total * 100), "used_gb": round((total - avail) / 1024 ** 3, 1), "total_gb": round(total / 1024 ** 3, 1)}
        if SYSTEM == "Darwin":
            total = int(subprocess.check_output(["sysctl", "-n", "hw.memsize"], text=True, timeout=2).strip())
            out = subprocess.check_output(["vm_stat"], text=True, timeout=3)
            page = 4096
            m = re.search(r"page size of (\d+) bytes", out)
            if m:
                page = int(m.group(1))
            stats = {}
            for line in out.splitlines():
                m = re.match(r"^(.+?):\s+(\d+)\.", line)
                if m:
                    stats[m.group(1).strip()] = int(m.group(2)) * page
            used = stats.get("Pages active", 0) + stats.get("Pages wired down", 0) + stats.get("Pages occupied by compressor", 0)
            return {"percent": int(used / total * 100), "used_gb": round(used / 1024 ** 3, 1), "total_gb": round(total / 1024 ** 3, 1)}
    except Exception:
        pass
    return {"percent": 0, "used_gb": 0, "total_gb": 0}


def nvidia_gpus():
    if Nvml.load():
        return [{"index": g["index"], "name": g["name"], "util_percent": g["util_percent"] or 0,
                 "mem_used_mb": g["mem_used_mb"] or 0, "mem_total_mb": g["mem_total_mb"] or 0,
                 "mem_percent": g["mem_percent"] or 0.0, "temp_c": g["temp_c"] or 0,
                 "power_w": g["power_w"] or 0.0, "clock_mhz": g["core_clock_mhz"] or 0,
                 "fan_percent": g["fan_percent"] or 0} for g in gpus_detailed_fresh()]
    cmd = ["nvidia-smi",
           "--query-gpu=index,name,utilization.gpu,memory.used,memory.total,temperature.gpu,power.draw,clocks.sm,fan.speed",
           "--format=csv,noheader,nounits"]
    rc, out, _ = _run(cmd, timeout=3)
    if rc != 0:
        return []

    def num(v, cast=float, default=0):
        try:
            return cast(float(v))
        except Exception:
            return default

    gpus = []
    for line in out.strip().splitlines():
        p = [x.strip() for x in line.split(",")]
        if len(p) < 7:
            continue
        used, total = num(p[3], int), num(p[4], int)
        gpus.append({"index": num(p[0], int), "name": p[1], "util_percent": num(p[2], int),
                     "mem_used_mb": used, "mem_total_mb": total, "mem_percent": round(used / max(1, total) * 100, 1),
                     "temp_c": num(p[5], int), "power_w": round(num(p[6]), 1),
                     "clock_mhz": num(p[7], int) if len(p) > 7 else 0, "fan_percent": num(p[8], int) if len(p) > 8 else 0})
    return gpus


def apple_gpu():
    """Apple Silicon: ioreg exposes 'Device Utilization %' without sudo; memory is unified (= RAM)."""
    rc, out, _ = _run(["ioreg", "-r", "-d", "1", "-c", "IOAccelerator"], timeout=4)
    if rc != 0:
        return []
    util = None
    for pat in (r'"Device Utilization %"\s*=\s*(\d+)', r'"GPU Activity\(%\)"\s*=\s*(\d+)'):
        m = re.search(pat, out)
        if m:
            util = int(m.group(1))
            break
    name = cpu_brand() + " GPU"
    m = re.search(r'"In use system memory"\s*=\s*(\d+)', out)
    mem_used_mb = int(int(m.group(1)) / 1024 ** 2) if m else 0
    ram = sample_ram()
    mem_total_mb = int(ram.get("total_gb", 0) * 1024)
    if util is None and not mem_used_mb:
        return []
    return [{"index": 0, "name": name, "util_percent": util or 0, "mem_used_mb": mem_used_mb, "mem_total_mb": mem_total_mb,
             "mem_percent": round(mem_used_mb / max(1, mem_total_mb) * 100, 1), "temp_c": 0, "power_w": 0, "unified": True}]


def sample_gpus():
    gpus = nvidia_gpus()
    if gpus:
        return gpus
    if SYSTEM == "Darwin":
        return apple_gpu()
    return []


# ---------------------------------------------------------------------------
# Deep sensors: temperatures, clocks, fans and power draw
#
# Sources, best first:
#   * LibreHardwareMonitor / OpenHardwareMonitor via WMI — full set on Windows
#     (CPU package temp and power, per-core clocks, fan RPM, board sensors)
#   * nvidia-smi — everything about NVIDIA GPUs
#   * Windows perf counters — effective core frequency (same math as Task Manager)
#   * WMI Win32_* — base clock, configured RAM frequency
#   * Linux /sys/class/hwmon + RAPL, macOS ioreg/sysctl
# Anything the hardware does not expose is reported as null with a reason,
# and values we compute rather than measure are marked estimated.
# ---------------------------------------------------------------------------

SENSOR_INTERVAL = 5.0          # sensors are costly (WMI); sample slower than cpu/ram
MAC_POWER_COMMAND = ["/usr/bin/powermetrics", "-n", "1", "-i", "1000", "-s", "all"]


def configure_mac_telemetry(enable=True):
    """Interactive local setup only; the network agent remains unprivileged."""
    if SYSTEM != "Darwin" or os.getuid() == 0:
        raise RuntimeError("Запустите настройку на Mac от обычного пользователя, без sudo")
    uid = os.getuid()
    target = "/etc/sudoers.d/blackfox-powermetrics-%d" % uid
    if not enable:
        subprocess.run(["/usr/bin/sudo", "/bin/rm", "-f", target], check=True)
        return
    rule = "#%d ALL=(root) NOPASSWD: %s\n" % (uid, " ".join(MAC_POWER_COMMAND))
    with tempfile.TemporaryDirectory(prefix="blackfox-powermetrics-") as folder:
        source = os.path.join(folder, "rule")
        with open(source, "w", encoding="ascii") as f:
            f.write(rule)
        os.chmod(source, 0o600)
        subprocess.run(["/usr/bin/sudo", "/usr/sbin/visudo", "-cf", source], check=True)
        subprocess.run(["/usr/bin/sudo", "/bin/mkdir", "-p", "/etc/sudoers.d"], check=True)
        subprocess.run(["/usr/bin/sudo", "/usr/bin/install", "-o", "root", "-g", "wheel",
                        "-m", "0440", source, target], check=True)
    # Verify the effective policy, including whether sudoers includes sudoers.d.
    rc, _, _ = _run(["/usr/bin/sudo", "-k", "-n", "--"] + MAC_POWER_COMMAND, timeout=8)
    if rc:
        subprocess.run(["/usr/bin/sudo", "/bin/rm", "-f", target], check=True)
        raise RuntimeError("Проверка powermetrics не прошла; правило удалено. Проверьте sudoers и поддержку powermetrics")


# Отступ строки без перевода строки. С \s от каждой пустой строки шаблон просматривал бы все следующие; находит он то же: ^ стоит и в начале нужной строки.
HEAD = r"^[^\S\n]*"


def parse_mac_powermetrics(output):
    """Parse supported text fields only; missing/invalid sensors stay absent."""
    result = {"cpu": {}, "gpu": {}, "fans": [], "power": {}}
    number = r"([+-]?(?:\d+(?:\.\d*)?|\.\d+))"
    for label, field, group in (("CPU Power", "power_w", "cpu"),
                                ("GPU Power", "power_w", "gpu"),
                                ("ANE Power", "ane_w", "power"),
                                ("Combined Power \\(CPU \\+ GPU \\+ ANE\\)", "soc_w", "power")):
        m = re.search(HEAD + label + r":\s*" + number + r"\s*(mW|W)\s*$", output, re.M | re.I)
        if m:
            value = float(m[1]) / (1000 if m[2].lower() == "mw" else 1)
            if math.isfinite(value) and value >= 0:
                result[group][field] = round(value, 3)
    for label, field, group, unit in (("CPU die temperature", "temp_c", "cpu", "C"),
                                      ("GPU die temperature", "temp_c", "gpu", "C"),
                                      ("GPU HW active frequency", "clock_mhz", "gpu", "MHz")):
        m = re.search(HEAD + label + r":\s*" + number + r"\s*" + unit + r"\s*$", output, re.M | re.I)
        if m:
            value = float(m[1])
            if math.isfinite(value) and 0 <= value <= (150 if field == "temp_c" else 10000):
                result[group][field] = round(value, 1)
    clusters = []
    for m in re.finditer(HEAD + r"([EP]\d*-Cluster(?:\s+\d+)?) HW active frequency:\s*" + number + r"\s*MHz\s*$", output, re.M | re.I):
        value = float(m[2])
        if 0 <= value <= 10000:
            clusters.append({"name": m[1], "mhz": round(value, 1)})
    if clusters:
        result["cpu"]["core_clocks"] = clusters
        result["cpu"]["clock_mhz"] = max(c["mhz"] for c in clusters)
        result["cpu"]["clock_source"] = "powermetrics: частота активных кластеров"
    m = re.search(HEAD + r"GPU HW active residency:\s*" + number + r"\s*%", output, re.M | re.I)
    if m and 0 <= float(m[1]) <= 100:
        result["gpu"]["util_percent"] = round(float(m[1]), 1)
    for m in re.finditer(HEAD + r"(Fan(?:\s+\d+)?):\s*" + number + r"\s*rpm\s*$", output, re.M | re.I):
        if 0 <= float(m[2]) <= 50000:
            result["fans"].append({"name": m[1], "rpm": round(float(m[2]))})
    m = re.search(HEAD + r"(?:Current )?Thermal (?:pressure|level):\s*(.+)$", output, re.M | re.I)
    if m:
        result["thermal_pressure"] = m[1].strip()[:80]
    return result

PLATFORM_IDLE_W = 35.0         # board, drives, fans, USB — used only for the total estimate
DIMM_IDLE_W, DIMM_LOAD_W = 1.6, 3.2

PS_SENSORS = r"""
$ErrorActionPreference = 'SilentlyContinue'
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
$cpu = Get-CimInstance Win32_Processor | Select-Object -First 1
if ($cpu) { $out.cpu_name = $cpu.Name; $out.cpu_base_mhz = $cpu.MaxClockSpeed; $out.cpu_wmi_mhz = $cpu.CurrentClockSpeed; $out.cpu_cores = $cpu.NumberOfCores; $out.cpu_threads = $cpu.NumberOfLogicalProcessors }
$perf = (Get-Counter '\Processor Information(_Total)\% Processor Performance').CounterSamples
if ($perf) { $out.cpu_perf_pct = [math]::Round($perf[0].CookedValue,1) }
$cores = (Get-Counter '\Processor Information(*)\% Processor Performance').CounterSamples | Where-Object { $_.InstanceName -match '^\d+,\d+$' }
if ($cores) { $out.cores = @($cores | ForEach-Object { @{ id = $_.InstanceName; perf = [math]::Round($_.CookedValue,1) } }) }
$mem = Get-CimInstance Win32_PhysicalMemory
if ($mem) { $out.ram = @($mem | ForEach-Object { @{ gb = [math]::Round($_.Capacity/1GB,1); speed = $_.Speed; configured = $_.ConfiguredClockSpeed; part = $_.PartNumber } }) }
$tz = Get-CimInstance -Namespace root/WMI -ClassName MSAcpi_ThermalZoneTemperature
if ($tz) { $out.acpi_temps = @($tz | ForEach-Object { [math]::Round(($_.CurrentTemperature/10)-273.15,1) }) }
$fan = Get-CimInstance Win32_Fan
if ($fan) { $out.wmi_fans = @($fan | ForEach-Object { @{ name = $_.Name; rpm = $_.DesiredSpeed } }) }
$bat = Get-CimInstance Win32_Battery
if ($bat) { $out.battery = @($bat | ForEach-Object { @{ charge = $_.EstimatedChargeRemaining; status = $_.BatteryStatus } }) }
$out | ConvertTo-Json -Depth 5 -Compress
"""


def cpu_tdp_guess(name):
    """Rough package TDP, only used when no power sensor exists."""
    n = (name or "").lower()
    table = [("5600x", 65), ("5600", 65), ("5700x", 65), ("5800x3d", 105), ("5800", 105), ("5900", 105), ("5950", 105),
             ("7600", 65), ("7700", 65), ("7800x3d", 120), ("7900", 170), ("7950", 170), ("9600", 65), ("9700", 65), ("9800x3d", 120),
             ("3600", 65), ("3700", 65), ("3900", 105), ("2600", 65),
             ("i3", 60), ("i5", 65), ("i7", 125), ("i9", 125), ("ultra 9", 125), ("ultra 7", 65),
             ("m1 max", 30), ("m1 pro", 30), ("m1", 20), ("m2 max", 35), ("m2 pro", 32), ("m2", 22),
             ("m3 max", 40), ("m3 pro", 35), ("m3", 24), ("m4 max", 45), ("m4 pro", 38), ("m4", 26)]
    for key, w in table:
        if key in n:
            return w
    return 65


def _num(v):
    try:
        f = float(v)
        return None if f != f else round(f, 1)
    except (TypeError, ValueError):
        return None


def parse_lhm(items):
    """LibreHardwareMonitor sensor list -> grouped dict by type and name."""
    groups = {}
    for it in items or []:
        t = (it.get("t") or "").lower()
        groups.setdefault(t, []).append({"name": it.get("n") or "", "value": _num(it.get("v")),
                                         "parent": it.get("p") or "", "id": it.get("i") or ""})
    return groups


def pick(sensors, *patterns, exclude=()):
    """First sensor whose name matches any pattern (case-insensitive substring)."""
    for pat in patterns:
        for s in sensors or []:
            n = s["name"].lower()
            if pat in n and not any(x in n for x in exclude) and s["value"] is not None:
                return s
    return None


def is_cpu_id(ident):
    i = (ident or "").lower()
    return "/amdcpu/" in i or "/intelcpu/" in i or "/cpu/" in i


def is_gpu_id(ident):
    i = (ident or "").lower()
    return "/gpu" in i or "nvidia" in i or "amdgpu" in i or "intelgpu" in i


class Sensors:
    """Background sampler for the deep hardware sensors."""

    def __init__(self, start=True):
        self.lock = threading.Lock()
        self.data = {"source": "none", "available": False, "ts": 0}
        self.raw = {}
        self.last_error = ""
        if os.environ.get("BLACKFOX_NO_SENSORS") or os.environ.get("BLACKFOX_NO_TELEMETRY"):
            start = False
        if start:
            threading.Thread(target=self.loop, daemon=True).start()

    def loop(self):
        while True:
            t0 = time.time()
            try:
                d = self.sample()
                with self.lock:
                    self.data = d
            except Exception as e:
                self.last_error = str(e)[:200]
            time.sleep(max(1.0, SENSOR_INTERVAL - (time.time() - t0)))

    def get(self):
        with self.lock:
            d = copy.deepcopy(self.data)
        return self._refresh_gpus(d)

    def _refresh_gpus(self, d):
        """Датчики GPU подменяются свежими (≤1 с): опрос WMI занимает 10–20 с, и
        без этого частота видеокарты показывала бы состояние далёкого прошлого."""
        try:
            gpus = gpus_detailed_fresh()
        except Exception:
            return d
        if not gpus:
            return d
        if not d.get("ts"):
            # первый медленный опрос ещё идёт — GPU показываем сразу, остальное подтянется
            d = {"source": "nvml", "available": True, "ts": time.time(), "cpu": {}, "ram": {}, "fans": [],
                 "power": {}, "battery": None, "notes": ["Датчики процессора и платы ещё собираются…"]}
        d["gpus"] = gpus
        d["gpu_ts"] = time.time()
        p = d.get("power") or {}
        gpu_w = round(sum((g.get("power_w") or 0) for g in gpus), 1)
        if p:
            p["gpu_w"] = gpu_w or None
            p["total_w_est"] = round((p.get("cpu_w") or 0) + gpu_w + (p.get("ram_w_est") or 0) + (p.get("platform_w_est") or 0), 1)
        return d

    # ---- platform collectors -------------------------------------------
    def _windows_raw(self):
        if os.environ.get("BLACKFOX_NO_SENSORS") or os.environ.get("BLACKFOX_NO_TELEMETRY"):
            return {}
        rc, out, err = _run(["powershell", "-NoProfile", "-NonInteractive", "-Command", PS_SENSORS], timeout=25)
        if rc != 0 or not out.strip():
            self.last_error = (err or "powershell вернул пустой ответ")[:200]
            return {}
        try:
            return json.loads(out)
        except Exception as e:
            self.last_error = "разбор ответа powershell: %s" % e
            return {}

    def _linux_raw(self):
        raw = {"hwmon": [], "rapl": []}
        base = "/sys/class/hwmon"
        try:
            for d in sorted(os.listdir(base)):
                p = os.path.join(base, d)
                try:
                    name = open(os.path.join(p, "name")).read().strip()
                except Exception:
                    continue
                entry = {"name": name, "temps": [], "fans": []}
                for f in sorted(os.listdir(p)):
                    try:
                        if re.match(r"^temp\d+_input$", f):
                            label_f = os.path.join(p, f.replace("_input", "_label"))
                            label = open(label_f).read().strip() if os.path.exists(label_f) else f
                            entry["temps"].append({"label": label, "c": round(int(open(os.path.join(p, f)).read()) / 1000, 1)})
                        elif re.match(r"^fan\d+_input$", f):
                            entry["fans"].append({"label": f, "rpm": int(open(os.path.join(p, f)).read())})
                    except Exception:
                        continue
                if entry["temps"] or entry["fans"]:
                    raw["hwmon"].append(entry)
        except Exception:
            pass
        try:
            rapl = "/sys/class/powercap"
            for d in sorted(os.listdir(rapl)):
                if d.startswith("intel-rapl:") and d.count(":") == 1:
                    p = os.path.join(rapl, d)
                    raw["rapl"].append({"name": open(os.path.join(p, "name")).read().strip(),
                                        "uj": int(open(os.path.join(p, "energy_uj")).read()), "t": time.time()})
        except Exception:
            pass
        try:
            mhz = [float(l.split(":")[1]) for l in open("/proc/cpuinfo") if l.lower().startswith("cpu mhz")]
            if mhz:
                raw["core_mhz"] = [round(m) for m in mhz]
        except Exception:
            pass
        return raw

    def _mac_raw(self):
        raw = {}
        rc, out, _ = _run(["sysctl", "-n", "hw.cpufrequency_max"], timeout=3)
        if rc == 0 and out.strip().isdigit():
            raw["cpu_max_mhz"] = round(int(out.strip()) / 1e6)
        rc, out, _ = _run(["ioreg", "-r", "-c", "AppleSmartBattery"], timeout=4)
        if rc == 0:
            m = re.search(r'"Temperature"\s*=\s*(\d+)', out)
            if m:
                raw["battery_temp_c"] = round(int(m.group(1)) / 100, 1)
        env = os.environ.copy()
        env["LC_ALL"] = "C"
        rc, out, _ = _run(["/usr/bin/sudo", "-k", "-n", "--"] + MAC_POWER_COMMAND, timeout=8, env=env)
        raw["powermetrics_status"] = ("ok" if rc == 0 else "timeout" if rc == 124 else "unavailable")
        if rc == 0:
            raw["powermetrics"] = parse_mac_powermetrics(out)
        return raw

    # ---- main --------------------------------------------------------------
    def sample(self):
        gpus = nvidia_gpus_detailed()
        cpu_load = telemetry.get().get("cpu", {}).get("percent", 0) if telemetry else 0
        res = {"source": "none", "available": False, "ts": time.time(), "notes": [],
               "cpu": {}, "ram": {}, "gpus": gpus, "fans": [], "power": {}, "battery": None}

        if IS_WIN:
            raw = self._windows_raw()
            self.raw = raw
            lhm = parse_lhm(raw.get("lhm"))
            has_lhm = bool(raw.get("lhm"))
            res["source"] = ("LibreHardwareMonitor" if "libre" in (raw.get("lhm_ns") or "").lower() else "OpenHardwareMonitor") if has_lhm else "windows"
            base = _num(raw.get("cpu_base_mhz"))
            perf = _num(raw.get("cpu_perf_pct"))
            cpu = {"name": raw.get("cpu_name") or cpu_brand(), "cores": raw.get("cpu_cores"), "threads": raw.get("cpu_threads"),
                   "base_mhz": base, "load_percent": cpu_load,
                   "effective_mhz": round(base * perf / 100) if (base and perf) else None,
                   "effective_source": "счётчик % Processor Performance" if perf else None}
            temps, clocks, fans, powers = lhm.get("temperature", []), lhm.get("clock", []), lhm.get("fan", []), lhm.get("power", [])
            if has_lhm:
                cpu_temps = [s for s in temps if is_cpu_id(s["id"])]
                t = pick(cpu_temps, "package", "tctl", "tdie", "cpu total", "core (tctl", "core #1") or (cpu_temps[0] if cpu_temps else None)
                if t:
                    cpu["temp_c"] = t["value"]
                    cpu["temp_label"] = t["name"]
                cpu["core_temps"] = [{"name": s["name"], "c": s["value"]} for s in cpu_temps if "core #" in s["name"].lower()][:32]
                cpu_clocks = [s for s in clocks if is_cpu_id(s["id"])]
                cpu["core_clocks"] = [{"name": s["name"], "mhz": s["value"]} for s in cpu_clocks if "core #" in s["name"].lower()][:32]
                bus = pick(cpu_clocks, "bus speed")
                if bus:
                    cpu["bus_mhz"] = bus["value"]
                if cpu["core_clocks"]:
                    vals = [c["mhz"] for c in cpu["core_clocks"] if c["mhz"]]
                    if vals:
                        cpu["clock_mhz"] = round(max(vals))
                        cpu["clock_avg_mhz"] = round(sum(vals) / len(vals))
                p = pick([s for s in powers if is_cpu_id(s["id"])], "package", "cpu total", "cores")
                if p:
                    cpu["power_w"] = p["value"]
                    cpu["power_measured"] = True
                res["fans"] = [{"name": s["name"], "rpm": s["value"], "parent": s["parent"]} for s in fans if s["value"]]
                mb = pick([s for s in temps if not is_cpu_id(s["id"]) and not is_gpu_id(s["id"])], "motherboard", "system", "temperature")
                if mb:
                    res["motherboard_temp_c"] = mb["value"]
            else:
                acpi = [t for t in (raw.get("acpi_temps") or []) if isinstance(t, (int, float)) and 20 <= t <= 110]
                if acpi:
                    cpu["temp_c"] = acpi[0]
                    cpu["temp_label"] = "ACPI thermal zone"
                else:
                    cpu["temp_c"] = None
                    res["notes"].append("Температура и мощность CPU, обороты кулеров: нужен LibreHardwareMonitor "
                                        "(запустите его с опцией Remote/WMI — агент подхватит данные автоматически)")
                res["fans"] = [{"name": f.get("name"), "rpm": f.get("rpm")} for f in (raw.get("wmi_fans") or []) if f.get("rpm")]
            if not cpu.get("clock_mhz") and cpu.get("effective_mhz"):
                cpu["clock_mhz"] = cpu["effective_mhz"]
            if raw.get("cores") and not cpu.get("core_clocks") and base:
                cpu["core_clocks"] = [{"name": "Core " + c["id"], "mhz": round(base * _num(c.get("perf")) / 100)}
                                      for c in raw["cores"] if _num(c.get("perf")) is not None][:32]
            res["cpu"] = cpu
            mods = raw.get("ram") or []
            res["ram"] = {"modules": len(mods), "total_gb": round(sum(_num(m.get("gb")) or 0 for m in mods), 1) or None,
                          "speed_mhz": _num(mods[0].get("configured")) or _num(mods[0].get("speed")) if mods else None,
                          "rated_mhz": _num(mods[0].get("speed")) if mods else None,
                          "part": (mods[0].get("part") or "").strip() if mods else ""}
            if raw.get("battery"):
                b = raw["battery"][0]
                res["battery"] = {"percent": b.get("charge"), "status": b.get("status")}

        elif SYSTEM == "Linux":
            raw = self._linux_raw()
            self.raw = raw
            res["source"] = "hwmon"
            cpu = {"name": cpu_brand(), "cores": os.cpu_count(), "load_percent": cpu_load}
            for h in raw.get("hwmon", []):
                if h["name"] in ("k10temp", "coretemp", "zenpower") and h["temps"]:
                    t = next((x for x in h["temps"] if x["label"].lower() in ("tctl", "tdie", "package id 0")), h["temps"][0])
                    cpu["temp_c"] = t["c"]
                    cpu["temp_label"] = t["label"]
                for f in h["fans"]:
                    res["fans"].append({"name": "%s %s" % (h["name"], f["label"]), "rpm": f["rpm"]})
            mhz = raw.get("core_mhz") or []
            if mhz:
                cpu["core_clocks"] = [{"name": "Core %d" % i, "mhz": m} for i, m in enumerate(mhz)][:32]
                cpu["clock_mhz"] = max(mhz)
                cpu["clock_avg_mhz"] = round(sum(mhz) / len(mhz))
                cpu["effective_mhz"] = cpu["clock_avg_mhz"]
            res["cpu"] = cpu
            res["ram"] = {"total_gb": sample_ram().get("total_gb")}

        elif SYSTEM == "Darwin":
            raw = self._mac_raw()
            self.raw = raw
            res["source"] = "macos"
            res["cpu"] = {"name": cpu_brand(), "cores": os.cpu_count(), "load_percent": cpu_load,
                          "base_mhz": raw.get("cpu_max_mhz")}
            res["ram"] = {"total_gb": sample_ram().get("total_gb")}
            pm = raw.get("powermetrics", {})
            res["cpu"].update(pm.get("cpu", {}))
            if "power_w" in pm.get("cpu", {}):
                res["cpu"]["power_measured"] = True
            if pm.get("gpu"):
                res["gpus"] = apple_gpu() or [{"index": 0, "name": cpu_brand() + " GPU", "unified": True}]
                # apple_gpu's legacy zeros mean unavailable, not measured sensors.
                for field in ("temp_c", "power_w"):
                    res["gpus"][0].pop(field, None)
                res["gpus"][0].update(pm["gpu"])
                res["gpus"][0]["power_measured"] = "power_w" in pm["gpu"]
            res["fans"] = pm.get("fans", [])
            res["thermal_pressure"] = pm.get("thermal_pressure")
            res["powermetrics_status"] = raw["powermetrics_status"]
            if pm.get("cpu") or pm.get("gpu") or pm.get("fans"):
                res["source"] = "macos+powermetrics"
            if raw["powermetrics_status"] != "ok":
                res["notes"].append("Расширенные датчики Mac недоступны (%s). На Mac выполните от обычного пользователя: "
                                    "python3 node_agent.py --enable-mac-telemetry. Пароль запрашивается только при настройке." % raw["powermetrics_status"])
            elif "temp_c" not in res["cpu"]:
                res["notes"].append("powermetrics работает, но macOS не предоставила температуру CPU; это не ошибка прав доступа.")

        # ---- power budget ---------------------------------------------------
        cpu = res["cpu"]
        gpu_w = round(sum((g.get("power_w") or 0) for g in res["gpus"]), 3)
        if cpu.get("power_w") is None:
            tdp = cpu_tdp_guess(cpu.get("name"))
            load = max(0.0, min(100.0, cpu_load)) / 100.0
            cpu["power_w"] = round(tdp * (0.22 + 0.78 * (load ** 1.25)), 1)
            cpu["power_measured"] = False
            cpu["tdp_w"] = tdp
        mods = res["ram"].get("modules") or (2 if (res["ram"].get("total_gb") or 0) > 8 else 1)
        ram_w = round(mods * (DIMM_IDLE_W + (DIMM_LOAD_W - DIMM_IDLE_W) * min(1.0, cpu_load / 100.0)), 1)
        res["ram"]["power_w_est"] = ram_w
        res["power"] = {"cpu_w": cpu.get("power_w"), "cpu_measured": bool(cpu.get("power_measured")),
                        "gpu_w": gpu_w if any(g.get("power_w") is not None for g in res["gpus"]) else None,
                        "ram_w_est": ram_w, "platform_w_est": PLATFORM_IDLE_W,
                        "total_w_est": round((cpu.get("power_w") or 0) + gpu_w + ram_w + PLATFORM_IDLE_W, 1),
                        "estimated": True if SYSTEM == "Darwin" else not bool(cpu.get("power_measured"))}
        if SYSTEM == "Darwin":
            res["power"].update(raw.get("powermetrics", {}).get("power", {}))
        res["available"] = bool(cpu.get("temp_c") or cpu.get("clock_mhz") or cpu.get("power_measured") or res["gpus"])
        res["error"] = self.last_error
        return res


# ---------------------------------------------------------------------------
# NVML напрямую (nvml.dll / libnvidia-ml): те же данные, что у nvidia-smi, но за
# доли миллисекунды и без запуска процесса. Это позволяет обновлять частоты,
# температуру и мощность GPU каждую секунду, а не раз в 15–20 с вместе с
# медленным опросом WMI. Если библиотеки нет — тихий откат на nvidia-smi.
# ---------------------------------------------------------------------------

class _NvmlUtil(ctypes.Structure):
    _fields_ = [("gpu", ctypes.c_uint), ("memory", ctypes.c_uint)]


class _NvmlMem(ctypes.Structure):
    _fields_ = [("total", ctypes.c_ulonglong), ("free", ctypes.c_ulonglong), ("used", ctypes.c_ulonglong)]


class Nvml:
    lib = None
    ok = None            # None — ещё не пробовали, False — недоступно
    lock = threading.Lock()
    CLOCK_GRAPHICS, CLOCK_SM, CLOCK_MEM, CLOCK_VIDEO = 0, 1, 2, 3

    @classmethod
    def load(cls):
        if cls.ok is not None:
            return cls.ok
        with cls.lock:
            if cls.ok is not None:
                return cls.ok
            names = (["nvml.dll", os.path.join(os.environ.get("SystemRoot", r"C:\Windows"), "System32", "nvml.dll"),
                      r"C:\Program Files\NVIDIA Corporation\NVSMI\nvml.dll"] if IS_WIN
                     else ["libnvidia-ml.so.1", "libnvidia-ml.so"])
            for n in names:
                try:
                    cls.lib = ctypes.CDLL(n)
                    break
                except OSError:
                    continue
            if cls.lib is None:
                cls.ok = False
                return False
            try:
                cls.ok = cls.lib.nvmlInit_v2() == 0
            except Exception:
                cls.ok = False
            return cls.ok

    @classmethod
    def _u(cls, fn, handle, *args):
        """Вызов функции, возвращающей одно unsigned int; None при любой ошибке."""
        out = ctypes.c_uint()
        try:
            rc = getattr(cls.lib, fn)(handle, *args, ctypes.byref(out))
        except Exception:
            return None
        return int(out.value) if rc == 0 else None

    @classmethod
    def gpus(cls):
        """Полный набор датчиков по каждому GPU — та же форма, что у nvidia_gpus_detailed()."""
        if not cls.load():
            return None
        lib = cls.lib
        cnt = ctypes.c_uint()
        if lib.nvmlDeviceGetCount_v2(ctypes.byref(cnt)) != 0:
            return None
        out = []
        for i in range(cnt.value):
            h = ctypes.c_void_p()
            if lib.nvmlDeviceGetHandleByIndex_v2(ctypes.c_uint(i), ctypes.byref(h)) != 0:
                continue
            name = ctypes.create_string_buffer(96)
            lib.nvmlDeviceGetName(h, name, ctypes.c_uint(96))
            util = _NvmlUtil()
            has_util = lib.nvmlDeviceGetUtilizationRates(h, ctypes.byref(util)) == 0
            mem = _NvmlMem()
            has_mem = lib.nvmlDeviceGetMemoryInfo(h, ctypes.byref(mem)) == 0
            pstate = ctypes.c_int()
            has_ps = lib.nvmlDeviceGetPerformanceState(h, ctypes.byref(pstate)) == 0
            power = cls._u("nvmlDeviceGetPowerUsage", h)
            limit = cls._u("nvmlDeviceGetEnforcedPowerLimit", h)
            used_mb = round(mem.used / 1048576) if has_mem else None
            total_mb = round(mem.total / 1048576) if has_mem else None
            gr = cls._u("nvmlDeviceGetClockInfo", h, ctypes.c_int(cls.CLOCK_GRAPHICS))
            sm = cls._u("nvmlDeviceGetClockInfo", h, ctypes.c_int(cls.CLOCK_SM))
            out.append({
                "index": i, "name": name.value.decode("utf-8", "replace"),
                "temp_c": cls._u("nvmlDeviceGetTemperature", h, ctypes.c_int(0)),
                "mem_temp_c": None,                      # NVML не отдаёт для потребительских карт
                "core_clock_mhz": gr or sm, "sm_clock_mhz": sm,
                "mem_clock_mhz": cls._u("nvmlDeviceGetClockInfo", h, ctypes.c_int(cls.CLOCK_MEM)),
                "video_clock_mhz": cls._u("nvmlDeviceGetClockInfo", h, ctypes.c_int(cls.CLOCK_VIDEO)),
                "power_w": round(power / 1000, 1) if power is not None else None,
                "power_limit_w": round(limit / 1000, 1) if limit is not None else None,
                "fan_percent": cls._u("nvmlDeviceGetFanSpeed", h),
                "util_percent": int(util.gpu) if has_util else None,
                "mem_util_percent": int(util.memory) if has_util else None,
                "mem_used_mb": used_mb, "mem_total_mb": total_mb,
                "mem_percent": round(used_mb / max(1, total_mb) * 100, 1) if (used_mb is not None and total_mb) else None,
                "pstate": ("P%d" % pstate.value) if has_ps else "",
                "source": "nvml",
            })
        return out


_GPU_CACHE = {"ts": 0.0, "data": None}
GPU_CACHE_TTL = 1.0      # NVML дёшев, но десятки вызовов в секунду не нужны


def gpus_detailed_fresh():
    """Свежие датчики GPU (не старше секунды): NVML, иначе nvidia-smi."""
    now = time.time()
    if now - _GPU_CACHE["ts"] < GPU_CACHE_TTL and _GPU_CACHE["data"] is not None:
        return copy.deepcopy(_GPU_CACHE["data"])
    data = Nvml.gpus()
    if data is None:
        data = nvidia_gpus_detailed_smi()
    _GPU_CACHE.update(ts=now, data=data)
    return copy.deepcopy(data)


def nvidia_gpus_detailed():
    """Full per-GPU sensor set: NVML if available, otherwise nvidia-smi."""
    return gpus_detailed_fresh()


def nvidia_gpus_detailed_smi():
    """Full per-GPU sensor set via nvidia-smi (fallback when NVML is unavailable)."""
    fields = ["index", "name", "temperature.gpu", "temperature.memory", "clocks.sm", "clocks.gr", "clocks.mem",
              "clocks.video", "power.draw", "power.limit", "fan.speed", "utilization.gpu", "utilization.memory",
              "memory.used", "memory.total", "pstate"]
    rc, out, _ = _run(["nvidia-smi", "--query-gpu=" + ",".join(fields), "--format=csv,noheader,nounits"], timeout=4)
    if rc != 0:
        return []
    gpus = []
    for line in out.strip().splitlines():
        p = [x.strip() for x in line.split(",")]
        if len(p) < len(fields):
            continue
        g = dict(zip(fields, p))
        used, total = _num(g["memory.used"]), _num(g["memory.total"])
        gpus.append({
            "index": int(_num(g["index"]) or 0), "name": g["name"],
            "temp_c": _num(g["temperature.gpu"]), "mem_temp_c": _num(g["temperature.memory"]),
            "core_clock_mhz": _num(g["clocks.gr"]) or _num(g["clocks.sm"]), "sm_clock_mhz": _num(g["clocks.sm"]),
            "mem_clock_mhz": _num(g["clocks.mem"]), "video_clock_mhz": _num(g["clocks.video"]),
            "power_w": _num(g["power.draw"]), "power_limit_w": _num(g["power.limit"]),
            "fan_percent": _num(g["fan.speed"]), "util_percent": _num(g["utilization.gpu"]),
            "mem_util_percent": _num(g["utilization.memory"]),
            "mem_used_mb": used, "mem_total_mb": total,
            "mem_percent": round(used / max(1, total) * 100, 1) if (used and total) else None,
            "pstate": g["pstate"],
        })
    return gpus


class Telemetry:
    """Background sampler; .get() returns the latest sample."""

    def __init__(self, start=True):
        self.lock = threading.Lock()
        self.cpu = CpuSampler()
        self.data = {}
        self.hostname = socket.gethostname()
        if os.environ.get("BLACKFOX_NO_TELEMETRY"):
            start = False
        if start:
            threading.Thread(target=self.loop, daemon=True).start()

    def sample_once(self):
        cpu = self.cpu.sample()
        ram = sample_ram()
        gpus = sample_gpus()
        return {"version": VERSION, "build": BUILD, "hostname": self.hostname, "platform": f"{SYSTEM} {platform.release()} ({platform.machine()})",
                "cpu": cpu, "ram": ram, "gpus": gpus, "sensors": sensors.get() if sensors else {}, "ts": time.time()}

    def loop(self):
        while True:
            try:
                d = self.sample_once()
                with self.lock:
                    self.data = d
            except Exception as e:
                with self.lock:
                    self.data = {"version": VERSION, "hostname": self.hostname, "error": str(e)}
            time.sleep(1.5)

    def get(self):
        with self.lock:
            return dict(self.data)


# ---------------------------------------------------------------------------
# System / network information (admin view)
# ---------------------------------------------------------------------------

_cache = {}


def cached(key, ttl, fn):
    now = time.time()
    c = _cache.get(key)
    if c and now - c[0] < ttl:
        return c[1]
    try:
        val = fn()
    except Exception as e:
        val = {"error": str(e)}
    _cache[key] = (now, val)
    return val


def local_ips():
    """All IPv4 addresses of this machine (best effort, no external deps)."""
    ips = set()
    try:
        for info in socket.getaddrinfo(socket.gethostname(), None, socket.AF_INET):
            ips.add(info[4][0])
    except Exception:
        pass
    try:
        s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
        s.connect(("8.8.8.8", 80))
        ips.add(s.getsockname()[0])
        s.close()
    except Exception:
        pass
    if IS_WIN:
        rc, out, _ = _run(["ipconfig"], timeout=5)
        for m in re.finditer(r"IPv4[^:\n]{0,100}:\s*([\d.]+)", out):
            ips.add(m.group(1))
    else:
        rc, out, _ = _run(["ifconfig"], timeout=5)
        if rc != 0:
            rc, out, _ = _run(["ip", "-4", "addr"], timeout=5)
        for m in re.finditer(r"inet (?:addr:)?([\d.]+)", out):
            ips.add(m.group(1))
    ips.discard("127.0.0.1")
    return sorted(ips)


def default_gateway():
    try:
        if IS_WIN:
            rc, out, _ = _run(["ipconfig"], timeout=5)
            m = re.search(r"Default Gateway[^:\n]{0,100}:\s*([\d.]+)", out) or re.search(r"Основной шлюз[^:\n]{0,100}:\s*([\d.]+)", out)
            return m.group(1) if m else ""
        if SYSTEM == "Darwin":
            rc, out, _ = _run(["route", "-n", "get", "default"], timeout=5)
            m = re.search(r"gateway:\s*([\d.]+)", out)
            return m.group(1) if m else ""
        rc, out, _ = _run(["ip", "route"], timeout=5)
        m = re.search(r"default via ([\d.]+)", out)
        return m.group(1) if m else ""
    except Exception:
        return ""


def wifi_ssid():
    try:
        if IS_WIN:
            rc, out, _ = _run(["netsh", "wlan", "show", "interfaces"], timeout=5)
            m = re.search(HEAD + r"SSID\s*:\s*(.+)$", out, re.M)
            return m.group(1).strip() if m else ""
        if SYSTEM == "Darwin":
            rc, out, _ = _run(["ipconfig", "getsummary", "en0"], timeout=5)
            m = re.search(r"\bSSID\s*:\s*(.+)$", out, re.M)
            if m:
                return m.group(1).strip()
            rc, out, _ = _run(["networksetup", "-getairportnetwork", "en0"], timeout=5)
            m = re.search(r"Network:\s*(.+)$", out, re.M)
            return m.group(1).strip() if m else ""
        rc, out, _ = _run(["iwgetid", "-r"], timeout=5)
        return out.strip() if rc == 0 else ""
    except Exception:
        return ""


def tailscale_cmd():
    for c in (["tailscale"], [r"C:\Program Files\Tailscale\tailscale.exe"], ["/Applications/Tailscale.app/Contents/MacOS/Tailscale"], ["/usr/bin/tailscale"]):
        if shutil.which(c[0]) or os.path.exists(c[0]):
            return c
    return None


def tailscale_status():
    cmd = tailscale_cmd()
    if not cmd:
        return {"available": False}
    rc, out, err = _run(cmd + ["status", "--json"], timeout=8)
    if rc != 0:
        return {"available": True, "error": err.strip() or out.strip()}
    try:
        d = json.loads(out)
    except Exception as e:
        return {"available": True, "error": str(e)}
    def peer(p):
        return {"hostname": p.get("HostName"), "dns_name": (p.get("DNSName") or "").rstrip("."), "os": p.get("OS"),
                "ips": p.get("TailscaleIPs") or [], "online": p.get("Online"), "relay": p.get("Relay"),
                "last_seen": p.get("LastSeen"), "cur_addr": p.get("CurAddr"), "exit_node": p.get("ExitNode"),
                "rx_bytes": p.get("RxBytes"), "tx_bytes": p.get("TxBytes")}
    self_ = d.get("Self") or {}
    return {"available": True, "self": peer(self_), "magic_dns": d.get("MagicDNSSuffix"),
            "peers": [peer(p) for p in (d.get("Peer") or {}).values()], "backend_state": d.get("BackendState")}


def public_ip():
    for url in ("https://api.ipify.org", "https://ifconfig.me/ip", "https://icanhazip.com"):
        try:
            req = urllib.request.Request(url, headers={"User-Agent": "curl/8"})
            with urllib.request.urlopen(req, timeout=5) as r:
                ip = r.read().decode().strip()
                if re.match(r"^\d+\.\d+\.\d+\.\d+$", ip):
                    return ip
        except Exception:
            continue
    return ""


def disks():
    out = []
    paths = [str(MODELS_DIR if MODELS_DIR.exists() else HOME)]
    if IS_WIN:
        for d in "CDEF":
            p = f"{d}:\\"
            if os.path.exists(p):
                paths.append(p)
    else:
        paths.append("/")
    seen = set()
    for p in paths:
        try:
            u = shutil.disk_usage(p)
            key = (u.total, u.free)
            if key in seen:
                continue
            seen.add(key)
            out.append({"path": p, "total_gb": round(u.total / 1024 ** 3, 1), "free_gb": round(u.free / 1024 ** 3, 1), "used_percent": round((u.total - u.free) / max(1, u.total) * 100, 1)})
        except Exception:
            pass
    return out


def lms_path():
    cands = [str(LMSTUDIO_DIR / "bin" / ("lms.exe" if IS_WIN else "lms")), "lms"]
    for c in cands:
        if os.path.exists(c) or shutil.which(c):
            return c
    return None


def lms_arg_ok(value):
    """Имя модели или идентификатор для lms: непустое и не начинается с '-' (иначе это флаг lms, а не аргумент)."""
    value = str(value or "").strip()
    return bool(value) and not value.startswith("-")


def lms(args, timeout=60):
    p = lms_path()
    if not p:
        return 127, "", "lms CLI not found (LM Studio → Developer → install lms)"
    return _run([p] + args, timeout=timeout)


LMS_RATE = re.compile(r"(?<![\d.])([\d.]+)\s*(MB|GB|KB)/s", re.I)


def tail_json(text):
    """Массив или объект, которым заканчивается текст: от первой открывающей скобки вида, закрывающего текст. Некоторые версии lms печатают перед JSON заставку."""
    text = text.rstrip()
    opener = {"]": "[", "}": "{"}.get(text[-1:])
    start = text.find(opener) if opener else -1
    return text[start:] if start >= 0 else ""


def lms_json(args, timeout=60):
    rc, out, err = lms(args + ["--json"], timeout=timeout)
    if rc != 0:
        return None, (err or out).strip()
    try:
        return json.loads(out), ""
    except Exception:
        # some lms versions print a banner before json
        tail = tail_json(out)
        if tail:
            try:
                return json.loads(tail), ""
            except Exception:
                pass
        return None, "unparseable lms output"


_LLAMA_STARTED = {}          # pid -> Popen серверов, запущенных llama_server_start этого агента
# Имя исполняемого LLM-сервера; «lms» — только целым словом: «films», «realms» — не он (ревью Э0, C6)
_LLM_PROC_RE = re.compile(r"llama|ollama|koboldcpp|vllm|LM Studio|\blms\b", re.I)


def _llama_started_pids():
    """pid ещё живых серверов этого агента. Завершившиеся выкидываются: их pid ОС может отдать чужому процессу (C6).
    Пока Popen не опрошен, pid не освобождается (зомби на posix, открытый дескриптор на Windows)."""
    for pid, proc in list(_LLAMA_STARTED.items()):
        try:
            done = proc.poll() is not None
        except Exception:
            done = True
        if done:
            _LLAMA_STARTED.pop(pid, None)
    return set(_LLAMA_STARTED)


def llama_processes():
    procs = []
    try:
        if psutil:
            for p in psutil.process_iter(['pid', 'name', 'cmdline']):
                try:
                    name = p.info.get('name') or ''
                    if _LLM_PROC_RE.search(name) and "node_agent" not in name:
                        cmd = " ".join(p.info.get('cmdline') or [])
                        procs.append({"pid": p.info['pid'], "name": name, "cmd": cmd[:400]})
                except Exception:
                    pass
            return procs
        if IS_WIN:
            rc, out, _ = _run(["powershell", "-NoProfile", "-NonInteractive", "-WindowStyle", "Hidden", "-Command",
                               "Get-CimInstance Win32_Process | Where-Object { $_.Name -match 'llama|ollama|koboldcpp|vllm|LM Studio' } | Select-Object ProcessId,Name,CommandLine | ConvertTo-Json -Compress"], timeout=12)
            if rc == 0 and out.strip():
                data = json.loads(out)
                if isinstance(data, dict):
                    data = [data]
                for p in data:
                    procs.append({"pid": p.get("ProcessId"), "name": p.get("Name"), "cmd": (p.get("CommandLine") or "")[:400]})
        else:
            # ревью Э0 (C6): сверяем имя исполняемого (comm), а не всю строку с аргументами — иначе «tail llama-server.log»
            # или «vim films.txt» попадали в список и admin останавливал посторонний процесс. comm на macOS — путь
            # с пробелами («LM Studio»), поэтому имя и аргументы — двумя вызовами ps, сводим по pid
            rc, out, _ = _run(["ps", "-axo", "pid=,comm="], timeout=8)
            names = {}
            for line in out.splitlines():
                parts = line.strip().split(None, 1)
                if len(parts) == 2 and parts[0].isdigit():
                    name = os.path.basename(parts[1].strip())
                    if _LLM_PROC_RE.search(name) and "node_agent" not in name:
                        names[int(parts[0])] = name
            if names:
                rc, out, _ = _run(["ps", "-axo", "pid=,args="], timeout=8)
                args = {}
                for line in out.splitlines():
                    parts = line.strip().split(None, 1)
                    if parts and parts[0].isdigit():
                        args[int(parts[0])] = parts[1] if len(parts) > 1 else ""
                for pid, name in names.items():
                    procs.append({"pid": pid, "name": name, "cmd": args.get(pid, "")[:400]})
    except Exception:
        pass
    return procs


def models_dir_listing(max_items=400):
    items = []
    if not MODELS_DIR.exists():
        return items
    for root, dirs, files in os.walk(MODELS_DIR):
        for f in files:
            if f.lower().endswith((".gguf", ".safetensors", ".bin", ".mlx")) or "mlx" in root.lower():
                p = Path(root) / f
                try:
                    items.append({"path": str(p.relative_to(MODELS_DIR)).replace("\\", "/"), "size_gb": round(p.stat().st_size / 1024 ** 3, 2), "mtime": int(p.stat().st_mtime)})
                except Exception:
                    pass
            if len(items) >= max_items:
                return items
    items.sort(key=lambda x: -x["mtime"])
    return items


def sysinfo(light=False):
    tel = telemetry.get() if telemetry else {}
    info = {
        "version": VERSION, "hostname": socket.gethostname(), "platform": f"{SYSTEM} {platform.release()} ({platform.machine()})",
        "os_detail": platform.platform(), "user": os.environ.get("USERNAME") or os.environ.get("USER") or "",
        "python": platform.python_version(), "cpu": {"name": cpu_brand(), "cores": os.cpu_count()},
        "ram": tel.get("ram") or sample_ram(), "gpus": tel.get("gpus") or sample_gpus(),
        "uptime_s": _uptime(), "ts": time.time(), "sensors": sensors.get() if sensors else {},
    }
    info["network"] = {
        "local_ips": cached("local_ips", 60, local_ips), "gateway": cached("gateway", 120, default_gateway),
        "wifi_ssid": cached("wifi", 60, wifi_ssid), "public_ip": cached("public_ip", 600, public_ip),
        "tailscale": cached("ts", 20, tailscale_status),
    }
    if light:
        return info
    info["disks"] = cached("disks", 60, disks)
    info["lms"] = {"path": lms_path(), "models_dir": str(MODELS_DIR), "models_dir_exists": MODELS_DIR.exists()}
    ls, err = cached("lms_ls", 30, lambda: lms_json(["ls"], timeout=40))
    info["lms"]["models"] = ls if isinstance(ls, list) else []
    info["lms"]["error"] = err
    ps, _ = cached("lms_ps", 5, lambda: lms_json(["ps"], timeout=20))
    info["lms"]["loaded"] = ps if isinstance(ps, list) else []
    info["processes"] = cached("procs", 10, llama_processes)
    info["downloads"] = downloads.list()
    return info


def _uptime():
    try:
        if IS_WIN:
            return int(ctypes.windll.kernel32.GetTickCount64() / 1000)
        if SYSTEM == "Darwin":
            rc, out, _ = _run(["sysctl", "-n", "kern.boottime"], timeout=3)
            m = re.search(r"sec = (\d+)", out)
            return int(time.time() - int(m.group(1))) if m else 0
        with open("/proc/uptime") as f:
            return int(float(f.read().split()[0]))
    except Exception:
        return 0


# ---------------------------------------------------------------------------
# Downloads (lms get / direct URL into the LM Studio models dir)
# ---------------------------------------------------------------------------

# C1 (ADR Bastion, Э0a): загрузка — с любого http/https-хоста, но файл ложится только внутрь MODELS_DIR.
MODEL_NAME_RE = re.compile(r"^[A-Za-z0-9][\w.\- ()]{0,199}$")
# Подкаталог: интерфейс шлёт id репозитория HF («автор/репозиторий», как раскладывает LM Studio),
# поэтому до трёх сегментов, каждый — безопасное имя без «..»; ADR предлагал один сегмент — это урезало бы загрузку из UI.
SUBDIR_SEG_RE = re.compile(r"^[A-Za-z0-9_][\w.\-]{0,99}$")
# устройства Windows: и с надстрочными цифрами (COM¹, LPT³), и консоль; база имени сравнивается без пробелов и точек справа
_WIN_RESERVED = {"CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$"} | {f"{d}{i}" for d in ("COM", "LPT") for i in list(range(1, 10)) + ["¹", "²", "³"]}


def _is_link(p):
    """symlink, junction или иная точка повторного разбора (Windows) — по lstat, без перехода по ссылке."""
    try:
        st = os.lstat(p)
    except FileNotFoundError:
        return False
    if stat.S_ISLNK(st.st_mode):
        return True
    return bool(getattr(st, "st_file_attributes", 0) & getattr(stat, "FILE_ATTRIBUTE_REPARSE_POINT", 0x400))


def _inside(path, base):
    try:
        Path(path).relative_to(base)
        return True
    except ValueError:
        return False


def _safe_segment(name, rx, what):
    if not name or "\0" in name or ".." in name or any(c in name for c in "/\\:"):
        raise ValueError(f"недопустимое {what}: {name!r}")
    # «CON .gguf», «nul  .txt» на Windows 10/Server — тоже устройства: пробелы и точки перед расширением срезаются
    if name.endswith((".", " ")) or name.split(".")[0].rstrip(" .").upper() in _WIN_RESERVED or not rx.match(name):
        raise ValueError(f"недопустимое {what}: {name!r}")
    return name


def safe_model_dest(url, dest_subdir="", base=None):
    """Путь файла загрузки внутри каталога моделей. ValueError — если имя или подкаталог выводят за его пределы.

    Имя — последний сегмент пути URL после unquote, и он обязан совпасть со своим basename (никаких ..%2F, %5C,
    C:, UNC); подкаталог — до трёх безопасных сегментов; итог после resolve() лежит внутри MODELS_DIR, а в цепочке
    от MODELS_DIR до файла нет ссылок (сам MODELS_DIR может быть ссылкой — так его переносят на другой диск)."""
    base = Path(base or MODELS_DIR).resolve()
    parts = urllib.parse.urlsplit(url or "")
    if parts.scheme not in ("http", "https") or not parts.netloc:
        raise ValueError("нужен адрес http:// или https://")
    last = parts.path.rstrip("/").split("/")[-1] if parts.path.strip("/") else ""
    fname = urllib.parse.unquote(last) or "model.bin"
    if fname != os.path.basename(fname) or fname != fname.replace("\\", "/").split("/")[-1]:
        raise ValueError(f"недопустимое имя файла: {fname!r}")
    _safe_segment(fname, MODEL_NAME_RE, "имя файла")
    sub = str(dest_subdir or "").strip().rstrip("/")     # ведущий «/» (абсолютный путь) не срезаем — он отвергается
    segs = sub.split("/") if sub else ["downloads"]
    if len(segs) > 3:
        raise ValueError("подкаталог — не больше трёх уровней")
    for s in segs:
        _safe_segment(s, SUBDIR_SEG_RE, "имя подкаталога")
    dest = base.joinpath(*segs, fname)
    cur = base
    for s in segs + [fname]:                      # ссылки в цепочке ниже MODELS_DIR запрещены
        cur = cur / s
        if _is_link(cur):
            raise ValueError(f"в пути загрузки ссылка (symlink/junction): {cur}")
    if not _inside(dest.resolve(), base):
        raise ValueError("путь загрузки выходит за каталог моделей")
    return dest


class Downloads:
    def __init__(self):
        self.lock = threading.Lock()
        self.jobs = {}

    def list(self):
        with self.lock:
            return [self._pub(j) for j in sorted(self.jobs.values(), key=lambda j: -j["started"])][:30]

    def _pub(self, j):
        return {k: v for k, v in j.items() if k not in ("proc", "cancel")} | {"log": j["log"][-12:]}

    def start(self, source, dest_subdir=""):
        source = (source or "").strip()
        if not source:
            return {"error": "empty source"}
        # проверка до запуска потока: обход пути отвергается сразу ответом, а не ошибкой задачи
        try:
            if source.startswith("url:") or source.startswith(("http://", "https://")):
                safe_model_dest(source[4:].strip() if source.startswith("url:") else source, dest_subdir)
            elif not lms_arg_ok(source[4:] if source.startswith("lms:") else source):
                raise ValueError("имя модели для lms не может быть пустым или начинаться с '-'")
        except ValueError as e:
            return {"error": str(e)}
        jid = uuid.uuid4().hex[:8]
        job = {"id": jid, "source": source, "status": "queued", "progress": None, "speed_mbps": None, "done_bytes": 0,
               "total_bytes": None, "started": time.time(), "finished": None, "error": "", "log": [], "dest": "", "cancel": threading.Event(), "proc": None}
        with self.lock:
            self.jobs[jid] = job
        threading.Thread(target=self._worker, args=(job, dest_subdir), daemon=True).start()
        return self._pub(job)

    def cancel(self, jid):
        with self.lock:
            j = self.jobs.get(jid)
        if not j:
            return False
        j["cancel"].set()
        p = j.get("proc")
        if p:
            try:
                p.kill()
            except Exception:
                pass
        return True

    def _worker(self, job, dest_subdir):
        src = job["source"]
        try:
            job["status"] = "running"
            if src.startswith("lms:"):
                self._lms_get(job, src[4:].strip())
            elif src.startswith("url:"):
                self._url(job, src[4:].strip(), dest_subdir)
            elif src.startswith("http://") or src.startswith("https://"):
                self._url(job, src, dest_subdir)
            else:
                self._lms_get(job, src)
            if job["status"] == "running":
                job["status"] = "cancelled" if job["cancel"].is_set() else "done"
                if job["status"] == "done":
                    job["progress"] = 100
        except Exception as e:
            job["status"] = "error"
            job["error"] = str(e)
        finally:
            job["finished"] = time.time()
            job["proc"] = None
            _cache.pop("lms_ls", None)

    def _lms_get(self, job, name):
        p = lms_path()
        if not p:
            raise RuntimeError("lms CLI not found on this node")
        if not lms_arg_ok(name):
            raise RuntimeError("имя модели для lms не может начинаться с '-'")
        proc = subprocess.Popen([p, "get", name, "-y"], stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True, encoding="utf-8", errors="replace", bufsize=1)
        job["proc"] = proc
        job["dest"] = str(MODELS_DIR)
        buf = ""
        while True:
            ch = proc.stdout.read(1)
            if not ch:
                break
            if ch in "\r\n":
                line = re.sub(r"\x1b\[[0-9;]*[A-Za-z]", "", buf).strip()
                buf = ""
                if not line:
                    continue
                job["log"].append(line[:200])
                if len(job["log"]) > 200:
                    job["log"] = job["log"][-120:]
                m = re.search(r"(\d{1,3}(?:\.\d+)?)\s*%", line)
                if m:
                    job["progress"] = min(100.0, float(m.group(1)))
                m = LMS_RATE.search(line)
                if m:
                    v = float(m.group(1)); u = m.group(2).upper()
                    job["speed_mbps"] = round(v * 8 * (1000 if u == "GB" else 1 if u == "MB" else 0.001), 1)
            else:
                buf += ch
            if job["cancel"].is_set():
                proc.kill()
                break
        rc = proc.wait()
        if rc != 0 and not job["cancel"].is_set():
            job["status"] = "error"
            job["error"] = f"lms get exited with code {rc}: " + " | ".join(job["log"][-3:])

    def _url(self, job, url, dest_subdir):
        dest = safe_model_dest(url, dest_subdir)
        base = MODELS_DIR.resolve()
        dest.parent.mkdir(parents=True, exist_ok=True)
        dest = safe_model_dest(url, dest_subdir)          # повторно: каталоги созданы, ссылки в цепочке проверяются по факту
        part = dest.with_name(dest.name + ".part")
        if _is_link(part):
            raise ValueError(f"в пути загрузки ссылка (symlink/junction): {part}")
        if part.exists():
            part.unlink()                                 # хвост прерванной загрузки (обычный файл — проверено выше)
        job["dest"] = str(dest)
        req = urllib.request.Request(url, headers={"User-Agent": "BlackFoxAgent/" + VERSION})
        with urllib.request.urlopen(req, timeout=30) as r, \
                os.fdopen(os.open(part, os.O_WRONLY | os.O_CREAT | os.O_EXCL | getattr(os, "O_BINARY", 0), 0o644), "wb") as f:
            # .part — с O_EXCL: если после проверки кто-то подложил файл или ссылку, отказ, а не запись по ней
            total = r.headers.get("Content-Length")
            job["total_bytes"] = int(total) if total else None
            t0 = time.time(); last = t0; last_b = 0; done = 0
            while True:
                chunk = r.read(1024 * 256)
                if not chunk:
                    break
                f.write(chunk)
                done += len(chunk)
                job["done_bytes"] = done
                now = time.time()
                if now - last >= 1.0:
                    job["speed_mbps"] = round((done - last_b) * 8 / (now - last) / 1e6, 1)
                    last, last_b = now, done
                if job["total_bytes"]:
                    job["progress"] = round(done / job["total_bytes"] * 100, 1)
                if job["cancel"].is_set():
                    break
        if job["cancel"].is_set():
            try:
                part.unlink()
            except Exception:
                pass
            return
        if _is_link(dest) or not _inside(dest.parent.resolve(), base):
            part.unlink()
            raise ValueError("путь загрузки изменился во время скачивания — файл не сохранён")
        os.replace(part, dest)
        job["log"].append(f"saved to {dest}")


downloads = Downloads()
telemetry = None  # set in main() / by the hub
sensors = None    # deep sensor sampler, started alongside telemetry


# ---------------------------------------------------------------------------
# Whitelisted management actions
# ---------------------------------------------------------------------------

ACTIONS = {
    "lms_ls": "Список моделей LM Studio на узле (lms ls)",
    "lms_ps": "Загруженные сейчас модели (lms ps)",
    "lms_load": "Загрузить модель в память: args {model, ctx?, gpu?('max'|'off'|0..1), identifier?, ttl?}",
    "lms_unload": "Выгрузить модель: args {identifier} или {all: true}",
    "lms_server": "Сервер LM Studio: args {cmd: 'status'|'start'|'stop', port?}",
    "lms_estimate": "Оценка ресурсов для загрузки модели без загрузки: args {model, ctx?}",
    "nvidia_smi": "Вывод nvidia-smi",
    "tailscale_status": "Состояние Tailscale (пиры, адреса)",
    "disk_usage": "Свободное место на дисках",
    "list_models_dir": "Файлы моделей в каталоге LM Studio",
    "delete_model": "Удалить файл модели из каталога LM Studio: args {path} (относительный путь из list_models_dir)",
    "processes": "Процессы inference-серверов на узле",
    "runtime_status": "BlackFox: состояние встроенного загрузчика GGUF",
    "runtime_plan": "BlackFox: проверить GGUF и рассчитать GPU / CPU RAM / mmap",
    "runtime_start": "BlackFox: загрузить GGUF по профилю размещения",
    "runtime_stop": "BlackFox: выгрузить собственный процесс модели",
    "llama_server_start": "Запустить llama-server: args {model_path, port, ctx?, ngl?, device?, alias?, parallel?}",
    "llama_server_stop": "Остановить llama-server: args {port} или {pid}",
    "download": "Скачать модель: args {source: 'lms:<имя|hf-репозиторий[@квант]>' | 'url:https://…', dest_subdir?}",
    "download_cancel": "Отменить загрузку: args {id}",
    "sysinfo": "Полная информация об узле",
    "shell": "Выполнить команду («Агент ПК»): args {shell: 'powershell'|'cmd'|'bash', command, timeout?}. Только по подписи HMAC; BLACKFOX_NO_SHELL=1 выключает",
    "gui_screenshot": "Dev Mode: снимок активного рабочего стола Windows (возвращает PNG base64)",
    "gui_click": "Dev Mode: клик мышью по координатам текущего рабочего стола Windows: args {x, y, clicks?}",
    "gui_move": "Dev Mode human backend: move mouse: args {x, y}",
    "gui_scroll": "Dev Mode human backend: scroll: args {clicks: -20..20}",
    "gui_drag": "Dev Mode human backend: drag: args {start_x, start_y, x, y}",
    "gui_type": "Dev Mode: ввод текста в активное окно Windows: args {text}",
    "gui_key": "Dev Mode: нажатие клавиш Windows: args {key:'ENTER'|'TAB'|'ESC'|'UP'|'DOWN'|'LEFT'|'RIGHT'|'CTRL+L'|'CTRL+A'|'CTRL+C'|'CTRL+V'|'CTRL+S'|'CTRL+W'|'CTRL+SHIFT+N'|'CTRL+SHIFT+P'|'ALT+F4'|'BACKSPACE'|'DELETE'|'SPACE'|'F5'}",
    "self_update": "Обновить агента с хаба: args {url, sha256}. Только по подписи HMAC; проверка хэша и синтаксиса, перезапуск с откатом",
}

SHELL_MAX_OUTPUT = 60000


def _spawn_self(target=None):
    """Новый процесс агента с теми же аргументами, отвязанный от текущего."""
    target = target or AGENT_FILE
    argv = [sys.executable, target] + sys.argv[1:]
    cwd = os.path.dirname(target) or None
    env = dict(os.environ)
    if _SECRET_FROM_ENV and AGENT_SECRET:              # из окружения секрет убран (H8) — новой версии агента он нужен
        env["BLACKFOX_SECRET"] = AGENT_SECRET
    if IS_WIN:
        flags = 0x00000008 | 0x00000200 | 0x08000000     # DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW
        # выйти из «задания» Windows родителя: иначе запускатель (venv python.exe, планировщик) убьёт новую версию вместе со старой
        for extra in (0x01000000, 0):                    # CREATE_BREAKAWAY_FROM_JOB, если задание это разрешает
            try:
                subprocess.Popen(argv, cwd=cwd, env=env, creationflags=flags | extra, close_fds=True, stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
                return
            except OSError:
                continue
    else:
        subprocess.Popen(argv, cwd=cwd, env=env, start_new_session=True, close_fds=True, stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)


def _agent_build_on_port(port):
    try:
        with urllib.request.urlopen("http://127.0.0.1:%d/actions" % port, timeout=3) as r:
            return json.loads(r.read().decode("utf-8")).get("build")
    except Exception:
        return None


def _restart_after_update(expected, backup, me):
    """Закрыть серверы, поднять новую версию; если она не ответила — вернуть прежнюю. Процесс-наследник уже свой."""
    time.sleep(1.0)                                   # ответ хабу должен успеть уйти
    supervised = os.environ.get("XPC_SERVICE_NAME", "").startswith("com.blackfox") or bool(os.environ.get("INVOCATION_ID"))
    if supervised:                                    # launchd / systemd сами перезапустят с новым файлом
        os._exit(0)
    for srv in _SERVERS:
        try:
            srv.shutdown()
            srv.server_close()
        except Exception:
            pass
    for attempt in ("new", "rollback"):
        try:
            _spawn_self(me)
        except Exception:
            pass
        deadline = time.time() + 25                   # по времени: на Windows отказ закрытого порта приходит ~2 с
        while time.time() < deadline:
            time.sleep(0.5)
            b = _agent_build_on_port(_PORT)
            if b:
                if attempt == "rollback" or b == expected:
                    os._exit(0)
                break
        if attempt == "new":                          # новая версия не поднялась — прежний файл обратно
            try:
                shutil.copy(backup, me)
                try:
                    os.utime(me, None)
                except Exception:
                    pass
            except Exception:
                break
    os._exit(1)


def _version_tuple(v):
    return tuple(int(x) for x in re.findall(r"\d+", str(v or "")))


def _fetch_update(url, peer_ip=None):
    """Скачать файл обновления. TLS проверяется всегда (без _create_unverified_context, H7).

    Исключение — хаб с самоподписанным сертификатом или узел без хранилища ЦС (python.org на macOS без «Install
    Certificates»): если проверка сертификата не прошла, а команда пришла подписанной (peer_ip — её отправитель), файл
    всё-таки берётся. Подлинность тогда даёт не TLS, а sha256 из подписанного HMAC тела: подменённый по пути файл
    не совпадёт по хэшу и будет отвергнут. Сверка «url ведёт на отправителя» снята (ревью Э0): хаб ходит к узлу по LAN-
    адресу или 127.0.0.1, а url строит по tunnel_host (100.x) — обновление молча ломалось. Без подписанной команды
    (peer_ip=None) откат не действует."""
    import ssl
    req = urllib.request.Request(url, headers={"User-Agent": "BlackFoxAgent/" + VERSION})
    # SSLContext, а не create_default_context(): тот читает SSLKEYLOGFILE (см. shield.client_context)
    ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_CLIENT)     # check_hostname и CERT_REQUIRED — по умолчанию
    ctx.load_default_certs()
    try:
        with urllib.request.urlopen(req, timeout=60, context=ctx) as r:
            return r.read(5_000_000)
    except urllib.error.URLError as e:
        bad_cert = isinstance(getattr(e, "reason", None), ssl.SSLCertVerificationError)
        if not (url.startswith("https://") and bad_cert and peer_ip):
            raise
    ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_CLIENT)
    ctx.check_hostname = False
    ctx.verify_mode = ssl.CERT_NONE                   # только по подписанной команде; целостность — по sha256 из неё
    with urllib.request.urlopen(req, timeout=60, context=ctx) as r:
        return r.read(5_000_000)


def self_update(url, sha256, peer_ip=None):
    """Скачать агент с хаба, проверить хэш и синтаксис, заменить свой файл (с копией .bak) и перезапуститься.

    Запрет отката (Э0a): хаб раскатывает агент по сборке (sha256 файла), а VERSION при каждом изменении не
    повышается, поэтому строгое «version > текущая» сломало бы автораскатку. Требуем: sha256 отличается от своего
    файла (иначе обновлять нечего — ответ ok без перезапуска) и VERSION в новом файле не ниже текущей.
    Файл без строки VERSION откатом настоящего агента не считается и проходит. Полный запрет отката — подписанный
    манифест в Э5."""
    me = AGENT_FILE
    if getattr(sys, "frozen", False) or os.path.abspath(sys.argv[0] or "") != me:
        return {"ok": False, "error": "агент встроен в приложение — он обновляется вместе с приложением"}
    if not re.match(r"^https?://", url) or not re.match(r"^[0-9a-f]{64}$", sha256):
        return {"ok": False, "error": "нужны url (http/https) и sha256 (64 hex)"}
    try:
        with open(me, "rb") as f:
            if hashlib.sha256(f.read()).hexdigest() == sha256:
                return {"ok": True, "output": {"from": BUILD, "to": sha256[:12], "unchanged": True, "restart": "эта сборка уже установлена"}}
    except OSError:
        pass
    try:
        data = _fetch_update(url, peer_ip)
    except Exception as e:
        return {"ok": False, "error": "не удалось скачать агента: %s" % e}
    got = hashlib.sha256(data).hexdigest()
    if got != sha256:
        return {"ok": False, "error": "хэш скачанного файла не совпал (%s…) — обновление отменено" % got[:12]}
    try:
        text = data.decode("utf-8")
        compile(text, "node_agent.py", "exec")
    except Exception as e:
        return {"ok": False, "error": "новая версия не компилируется: %s" % e}
    m = re.search(r"""^VERSION\s*=\s*["']([^"']+)["']""", text, re.M)
    if m and _version_tuple(m.group(1)) < _version_tuple(VERSION):
        return {"ok": False, "error": "откат версии запрещён: %s < %s" % (m.group(1), VERSION)}
    backup = me + ".bak"
    try:
        shutil.copy2(me, backup)
        tmp = me + ".new"
        with open(tmp, "wb") as f:
            f.write(data)
        os.replace(tmp, me)
    except Exception as e:
        return {"ok": False, "error": "не удалось заменить файл агента: %s" % e}
    threading.Thread(target=_restart_after_update, args=(got[:12], backup, me), daemon=False).start()
    return {"ok": True, "output": {"from": BUILD, "to": got[:12], "restart": "агент перезапускается; при сбое вернётся прежняя версия"}}


def run_shell(shell, command, timeout=120):
    """Неинтерактивное выполнение команды с таймаутом. Вывод в UTF-8 (PowerShell переключается явно)."""
    shell = (shell or "powershell").lower()
    command = command or ""
    if not command.strip():
        return {"ok": False, "error": "пустая команда"}
    timeout = max(5, min(int(timeout or 120), 1800))
    if shell == "powershell":
        exe = shutil.which("pwsh") or shutil.which("powershell")
        if not exe:
            return {"ok": False, "error": "PowerShell не найден на этом узле"}
        prelude = "[Console]::OutputEncoding=[System.Text.Encoding]::UTF8; $ProgressPreference='SilentlyContinue'; "
        argv = [exe, "-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-Command", prelude + command]
    elif shell == "cmd":
        if not IS_WIN:
            return {"ok": False, "error": "cmd есть только на Windows"}
        argv = ["cmd.exe", "/d", "/c", "chcp 65001 >nul & " + command]
    elif shell == "bash":
        exe = shutil.which("bash") or shutil.which("sh")
        if not exe:
            return {"ok": False, "error": "bash не найден на этом узле"}
        argv = [exe, "-lc", command]
    else:
        return {"ok": False, "error": f"неизвестная оболочка: {shell}"}
    t0 = time.time()
    try:
        res = subprocess.run(argv, stdout=subprocess.PIPE, stderr=subprocess.PIPE, timeout=timeout, stdin=subprocess.DEVNULL,
                             cwd=str(HOME), creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0))
        out = {"exit_code": res.returncode, "stdout": _dec(res.stdout)[-SHELL_MAX_OUTPUT:], "stderr": _dec(res.stderr)[-SHELL_MAX_OUTPUT:],
               "duration_ms": int((time.time() - t0) * 1000), "timed_out": False, "shell": shell}
        return {"ok": res.returncode == 0, "output": out, "error": "" if res.returncode == 0 else f"код выхода {res.returncode}"}
    except subprocess.TimeoutExpired as e:
        out = {"exit_code": -1, "stdout": _dec(e.stdout or b"")[-SHELL_MAX_OUTPUT:], "stderr": _dec(e.stderr or b"")[-SHELL_MAX_OUTPUT:],
               "duration_ms": int((time.time() - t0) * 1000), "timed_out": True, "shell": shell}
        return {"ok": False, "output": out, "error": f"превышено время ({timeout} с) — процесс остановлен"}
    except Exception as e:
        return {"ok": False, "error": str(e)}


_GUI_WORKER_LOCK = threading.Lock()


def gui_worker_settings():
    """Machine-local opt-in survives hub launches that do not inherit shell env."""
    settings = {}
    path = os.path.join(os.path.dirname(AGENT_FILE), "gui_backend.json")
    if os.path.isfile(path):
        try:
            with open(path, encoding="utf-8") as source:
                settings = json.load(source)
            if not isinstance(settings, dict):
                raise ValueError("Invalid settings")
        except Exception:
            return {"backend": "invalid", "python": ""}
    return {"backend": os.environ.get("BLACKFOX_GUI_BACKEND", settings.get("backend", "native")),
            "python": os.environ.get("BLACKFOX_GUI_PYTHON", settings.get("python", ""))}


def run_gui_worker(action, args):
    """Optional human-input backend. Stdlib transport; no new listening socket.

    Only run_gui_action calls this after the interactive-desktop guard. Node
    HMAC and the hub's per-step approval remain outside this helper.
    """
    python = gui_worker_settings()["python"]
    worker = os.path.join(os.path.dirname(AGENT_FILE), "integrations", "gui_agent", "worker.py")
    if not python or not os.path.isfile(python) or not os.path.isfile(worker):
        return {"ok": False, "error": "Human GUI backend requires BLACKFOX_GUI_PYTHON and integrations/gui_agent on this node"}
    if not _GUI_WORKER_LOCK.acquire(blocking=False):
        return {"ok": False, "error": "GUI worker is busy"}
    try:
        payload = json.dumps({"action": action, "args": args}, ensure_ascii=True)
        if len(payload) > 64000:
            return {"ok": False, "error": "GUI request exceeds limit"}
        result = subprocess.run([python, "-I", worker], input=payload.encode("utf-8"),
                                stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, timeout=14,
                                creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0))
        if result.returncode or len(result.stdout) > 24_000_000:
            return {"ok": False, "error": "GUI worker failed"}
        parsed = json.loads(result.stdout.decode("utf-8"))
        if not isinstance(parsed, dict) or type(parsed.get("ok")) is not bool:
            raise ValueError("Invalid worker reply")
        return parsed
    except subprocess.TimeoutExpired:
        return {"ok": False, "error": "GUI worker timed out and was stopped"}
    except Exception:
        return {"ok": False, "error": "GUI worker unavailable or invalid response"}
    finally:
        _GUI_WORKER_LOCK.release()


def gui_capture_size(width, height, args):
    """Optional bounds affect the image, never the desktop or input geometry."""
    limits = [args.get("max_width", width), args.get("max_height", height)]
    if any(type(value) is not int or not 1 <= value <= 16000 for value in limits):
        raise ValueError("Invalid screenshot bounds")
    ratio = min(1.0, limits[0] / width, limits[1] / height)
    return max(1, int(width * ratio)), max(1, int(height * ratio))


def gui_png(pixels, width, height):
    """Encode a bottom-up BGRA DIB using C-level slices, with only stdlib."""
    import struct
    import zlib
    raw = bytes(pixels)
    if len(raw) != width * height * 4:
        raise ValueError("Invalid pixel buffer")
    stride = width * 4
    scanlines = bytearray((width * 3 + 1) * height)
    for y in range(height):
        row = raw[(height - y - 1) * stride:(height - y) * stride]
        start = y * (width * 3 + 1) + 1
        stop = start + width * 3
        scanlines[start:stop:3] = row[2::4]
        scanlines[start + 1:stop:3] = row[1::4]
        scanlines[start + 2:stop:3] = row[0::4]
    def chunk(kind, payload):
        return struct.pack(">I", len(payload)) + kind + payload + struct.pack(">I", zlib.crc32(kind + payload) & 0xffffffff)
    return (b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">2I5B", width, height, 8, 2, 0, 0, 0))
            + chunk(b"IDAT", zlib.compress(scanlines, 3)) + chunk(b"IEND", b""))


def run_gui_action(action, args=None):
    """Match the human worker's physical-pixel space without changing process DPI."""
    previous = None
    user32 = None
    capture_lock = False
    if IS_WIN:
        try:
            user32 = ctypes.WinDLL("user32", use_last_error=True)
            user32.SetThreadDpiAwarenessContext.argtypes = [ctypes.c_void_p]
            user32.SetThreadDpiAwarenessContext.restype = ctypes.c_void_p
            previous = user32.SetThreadDpiAwarenessContext(ctypes.c_void_p(-4))
        except (AttributeError, OSError):
            pass
    try:
        target = os.environ.get("BLACKFOX_GUI_TARGET_HWND")
        if IS_WIN and target:
            try:
                user32.GetForegroundWindow.restype = ctypes.c_void_p
                if user32.GetForegroundWindow() != int(target):
                    return {"ok": False, "error": "Target window lost foreground; action stopped"}
            except (ValueError, AttributeError, OSError):
                return {"ok": False, "error": "Target foreground could not be verified; action stopped"}
        if action == "gui_screenshot" and str(gui_worker_settings()["backend"]).lower() == "human":
            capture_lock = _GUI_WORKER_LOCK.acquire(blocking=False)
            if not capture_lock:
                return {"ok": False, "error": "GUI worker is busy"}
        return _run_gui_action(action, args)
    finally:
        if capture_lock:
            _GUI_WORKER_LOCK.release()
        if previous:
            user32.SetThreadDpiAwarenessContext(previous)


def _run_gui_action(action, args=None):
    """Ограниченные действия Dev Mode в интерактивной Windows-сессии, без внешних пакетов."""
    if not IS_WIN:
        return {"ok": False, "error": "Dev Mode пока поддерживается только на Windows"}
    args = args or {}
    try:
        from ctypes import wintypes
        user32 = ctypes.WinDLL("user32", use_last_error=True)
        gdi32 = ctypes.WinDLL("gdi32", use_last_error=True)
        user32.GetDC.restype = wintypes.HDC
        user32.ReleaseDC.argtypes = [wintypes.HWND, wintypes.HDC]
        gdi32.CreateCompatibleDC.argtypes = [wintypes.HDC]
        gdi32.CreateCompatibleDC.restype = wintypes.HDC
        gdi32.CreateCompatibleBitmap.argtypes = [wintypes.HDC, ctypes.c_int, ctypes.c_int]
        gdi32.CreateCompatibleBitmap.restype = wintypes.HBITMAP
        gdi32.SelectObject.argtypes = [wintypes.HDC, wintypes.HGDIOBJ]
        gdi32.SelectObject.restype = wintypes.HGDIOBJ
        gdi32.BitBlt.argtypes = [wintypes.HDC, ctypes.c_int, ctypes.c_int, ctypes.c_int, ctypes.c_int, wintypes.HDC, ctypes.c_int, ctypes.c_int, wintypes.DWORD]
        gdi32.StretchBlt.argtypes = [wintypes.HDC, ctypes.c_int, ctypes.c_int, ctypes.c_int, ctypes.c_int, wintypes.HDC,
                                    ctypes.c_int, ctypes.c_int, ctypes.c_int, ctypes.c_int, wintypes.DWORD]
        gdi32.SetStretchBltMode.argtypes = [wintypes.HDC, ctypes.c_int]
        gdi32.SetBrushOrgEx.argtypes = [wintypes.HDC, ctypes.c_int, ctypes.c_int, ctypes.c_void_p]
        gdi32.GetDIBits.argtypes = [wintypes.HDC, wintypes.HBITMAP, wintypes.UINT, wintypes.UINT, ctypes.c_void_p, ctypes.c_void_p, wintypes.UINT]
        gdi32.DeleteObject.argtypes = [wintypes.HGDIOBJ]
        gdi32.DeleteDC.argtypes = [wintypes.HDC]
        sid = wintypes.DWORD()
        if not ctypes.WinDLL("kernel32", use_last_error=True).ProcessIdToSessionId(os.getpid(), ctypes.byref(sid)) or sid.value == 0:
            return {"ok": False, "error": "Dev Mode требует интерактивную пользовательскую сессию Windows; служба Session 0 не поддерживается"}
        user32.OpenInputDesktop.argtypes = [wintypes.DWORD, wintypes.BOOL, wintypes.DWORD]
        user32.OpenInputDesktop.restype = ctypes.c_void_p
        user32.GetUserObjectInformationW.argtypes = [ctypes.c_void_p, ctypes.c_int, ctypes.c_void_p, wintypes.DWORD, ctypes.POINTER(wintypes.DWORD)]
        user32.CloseDesktop.argtypes = [ctypes.c_void_p]
        desktop = user32.OpenInputDesktop(0, False, 0x0001)
        if not desktop:
            return {"ok": False, "error": "не удалось открыть активный рабочий стол Windows"}
        try:
            name = ctypes.create_unicode_buffer(128)
            needed = wintypes.DWORD()
            if not user32.GetUserObjectInformationW(desktop, 2, name, ctypes.sizeof(name), ctypes.byref(needed)):
                return {"ok": False, "error": "не удалось определить активный рабочий стол Windows"}
            if name.value.lower() != "default":
                return {"ok": False, "error": f"активен защищённый или заблокированный рабочий стол Windows ({name.value}); Dev Mode остановлен"}
        finally:
            user32.CloseDesktop(desktop)

        backend = str(gui_worker_settings()["backend"]).lower()
        width, height = user32.GetSystemMetrics(0), user32.GetSystemMetrics(1)
        if action != "gui_screenshot" and any(key in args and args[key] != actual
                for key, actual in (("screen_width", width), ("screen_height", height))):
            return {"ok": False, "error": "Desktop dimensions changed; request a fresh screenshot"}
        if backend == "human" and action != "gui_screenshot":
            return run_gui_worker(action, args)
        if backend not in ("native", "human"):
            return {"ok": False, "error": "Unknown BLACKFOX_GUI_BACKEND"}
        if action in ("gui_move", "gui_scroll", "gui_drag") or (action == "gui_click" and args.get("button", "left") != "left"):
            return {"ok": False, "error": "This action requires BLACKFOX_GUI_BACKEND=human on the target node"}

        if action == "gui_screenshot":
            if width < 1 or height < 1 or width * height > 16_000_000:
                return {"ok": False, "error": "не удалось определить безопасный размер рабочего стола"}
            screen_width, screen_height = width, height
            width, height = gui_capture_size(width, height, args)
            hdc = user32.GetDC(None)
            memdc = gdi32.CreateCompatibleDC(hdc)
            bmp = gdi32.CreateCompatibleBitmap(hdc, width, height)
            old = gdi32.SelectObject(memdc, bmp)
            try:
                if (width, height) != (screen_width, screen_height):
                    gdi32.SetStretchBltMode(memdc, 4)  # HALFTONE keeps small text legible.
                    gdi32.SetBrushOrgEx(memdc, 0, 0, None)
                    captured = gdi32.StretchBlt(memdc, 0, 0, width, height, hdc, 0, 0, screen_width, screen_height, 0x00CC0020)
                else:
                    captured = (gdi32.BitBlt(memdc, 0, 0, width, height, hdc, 0, 0, 0x00CC0020 | 0x40000000)
                                or gdi32.BitBlt(memdc, 0, 0, width, height, hdc, 0, 0, 0x00CC0020))
                if not captured:
                        return {"ok": False, "error": "не удалось снять рабочий стол"}

                class BITMAPINFOHEADER(ctypes.Structure):
                    _fields_ = [("biSize", wintypes.DWORD), ("biWidth", wintypes.LONG), ("biHeight", wintypes.LONG),
                                ("biPlanes", wintypes.WORD), ("biBitCount", wintypes.WORD), ("biCompression", wintypes.DWORD),
                                ("biSizeImage", wintypes.DWORD), ("biXPelsPerMeter", wintypes.LONG), ("biYPelsPerMeter", wintypes.LONG),
                                ("biClrUsed", wintypes.DWORD), ("biClrImportant", wintypes.DWORD)]
                class BITMAPINFO(ctypes.Structure):
                    _fields_ = [("bmiHeader", BITMAPINFOHEADER), ("bmiColors", wintypes.DWORD * 3)]
                info = BITMAPINFO()
                info.bmiHeader = BITMAPINFOHEADER(ctypes.sizeof(BITMAPINFOHEADER), width, height, 1, 32, 0, width * height * 4, 0, 0, 0, 0)
                pixels = (ctypes.c_ubyte * (width * height * 4))()
                gdi32.SelectObject(memdc, old)  # GetDIBits требует bitmap вне выбранного DC.
                if not gdi32.GetDIBits(hdc, bmp, 0, height, pixels, ctypes.byref(info), 0):
                    return {"ok": False, "error": "не удалось прочитать пиксели рабочего стола"}
                png = gui_png(pixels, width, height)
                return {"ok": True, "output": {"data_url": "data:image/png;base64," + base64.b64encode(png).decode("ascii"),
                        "width": width, "height": height, "screen_width": screen_width, "screen_height": screen_height, "backend": "gdi"}}
            finally:
                gdi32.SelectObject(memdc, old)
                gdi32.DeleteObject(bmp)
                gdi32.DeleteDC(memdc)
                user32.ReleaseDC(None, hdc)

        if action == "gui_click":
            width, height = user32.GetSystemMetrics(0), user32.GetSystemMetrics(1)
            x, y = int(args.get("x", -1)), int(args.get("y", -1))
            clicks = max(1, min(int(args.get("clicks", 1)), 2))
            if not (0 <= x < width and 0 <= y < height):
                return {"ok": False, "error": f"координаты вне экрана {width}x{height}"}
            if not user32.SetCursorPos(x, y):
                return {"ok": False, "error": "не удалось переместить указатель"}
            for _ in range(clicks):
                user32.mouse_event(0x0002, 0, 0, 0, 0)
                user32.mouse_event(0x0004, 0, 0, 0, 0)
                time.sleep(0.06)
            return {"ok": True, "output": {"action": "click", "x": x, "y": y, "clicks": clicks}}

        if action == "gui_type":
            value = str(args.get("text") or "")
            if not value or len(value) > 2000:
                return {"ok": False, "error": "text обязателен и ограничен 2000 символами"}
            class KEYBDINPUT(ctypes.Structure):
                _fields_ = [("wVk", wintypes.WORD), ("wScan", wintypes.WORD), ("dwFlags", wintypes.DWORD),
                            ("time", wintypes.DWORD), ("dwExtraInfo", ctypes.c_size_t)]
            class MOUSEINPUT(ctypes.Structure):
                _fields_ = [("dx", wintypes.LONG), ("dy", wintypes.LONG), ("mouseData", wintypes.DWORD),
                            ("dwFlags", wintypes.DWORD), ("time", wintypes.DWORD), ("dwExtraInfo", ctypes.c_size_t)]
            class HARDWAREINPUT(ctypes.Structure):
                _fields_ = [("uMsg", wintypes.DWORD), ("wParamL", wintypes.WORD), ("wParamH", wintypes.WORD)]
            class INPUTUNION(ctypes.Union):
                _fields_ = [("ki", KEYBDINPUT), ("mi", MOUSEINPUT), ("hi", HARDWAREINPUT)]
            class INPUT(ctypes.Structure):
                _anonymous_ = ("data",)
                _fields_ = [("type", wintypes.DWORD), ("data", INPUTUNION)]
            user32.SendInput.argtypes = [wintypes.UINT, ctypes.POINTER(INPUT), ctypes.c_int]
            user32.SendInput.restype = wintypes.UINT
            events = []
            for ch in value:
                unit = ch.encode("utf-16-le", errors="replace")
                for i in range(0, len(unit), 2):
                    code = unit[i] | (unit[i + 1] << 8)
                    events.append(INPUT(type=1, ki=KEYBDINPUT(0, code, 0x0004, 0, 0)))
                    events.append(INPUT(type=1, ki=KEYBDINPUT(0, code, 0x0004 | 0x0002, 0, 0)))
            inputs = (INPUT * len(events))(*events)
            sent = user32.SendInput(len(inputs), inputs, ctypes.sizeof(INPUT))
            if sent != len(inputs):
                return {"ok": False, "error": f"Windows приняла только {sent} из {len(inputs)} событий ввода"}
            return {"ok": True, "output": {"action": "type", "characters": len(value)}}

        if action == "gui_key":
            key = str(args.get("key") or "").upper().replace(" ", "")
            keys = {"ENTER": 0x0D, "TAB": 0x09, "ESC": 0x1B, "UP": 0x26, "DOWN": 0x28, "LEFT": 0x25, "RIGHT": 0x27,
                    "BACKSPACE": 0x08, "DELETE": 0x2E, "SPACE": 0x20, "F5": 0x74, "CTRL+L": 0x4C, "CTRL+A": 0x41,
                    "CTRL+C": 0x43, "CTRL+V": 0x56, "CTRL+S": 0x53, "CTRL+W": 0x57,
                    "CTRL+SHIFT+N": 0x4E, "CTRL+SHIFT+P": 0x50, "ALT+F4": 0x73}
            vk = keys.get(key)
            if not vk:
                return {"ok": False, "error": "неподдерживаемая клавиша; разрешены ENTER, TAB, ESC, стрелки, BACKSPACE, DELETE, SPACE, F5, CTRL+L/A/C/V/S/W, CTRL+SHIFT+N/P и ALT+F4"}
            mods = [0x11] if key.startswith("CTRL+") else ([0x12] if key.startswith("ALT+") else [])
            if "+SHIFT+" in key:
                mods.append(0x10)
            for mod in mods:
                user32.keybd_event(mod, 0, 0, 0)
            user32.keybd_event(vk, 0, 0, 0)
            user32.keybd_event(vk, 0, 0x0002, 0)
            for mod in reversed(mods):
                user32.keybd_event(mod, 0, 0x0002, 0)
            return {"ok": True, "output": {"action": "key", "key": key}}
        return {"ok": False, "error": "неизвестное действие Dev Mode"}
    except Exception as e:
        return {"ok": False, "error": f"ошибка Dev Mode: {e}"}


def _dec(b):
    if isinstance(b, str):
        return b
    for enc in ("utf-8", "cp866", "cp1251"):
        try:
            return b.decode(enc)
        except Exception:
            continue
    return b.decode("utf-8", errors="replace")


def find_llama_server():
    own = Path(os.environ.get("LOCALAPPDATA") or (Path.home() / ".local" / "share")) / "BlackFox" / "runtimes"
    binaries = sorted(own.glob("llama*/llama-server.exe" if IS_WIN else "llama*/llama-server"), reverse=True) if own.is_dir() else []
    if binaries:
        return str(binaries[0])
    cands = []
    ext = LMSTUDIO_DIR / "extensions" / "backends"
    if ext.exists():
        for p in ext.rglob("llama-server*"):
            if p.is_file() and (p.suffix.lower() == ".exe" or not IS_WIN):
                cands.append(str(p))
    w = shutil.which("llama-server")
    if w:
        cands.append(w)
    cands.sort(reverse=True)
    return cands[0] if cands else None


NO_SHELL_ERROR = "выполнение команд на этом узле выключено (BLACKFOX_NO_SHELL)"


def _llama_no_shell_check(exe, host, model):
    """M7/H6 при BLACKFOX_NO_SHELL: exe — только найденный find_llama_server(), host — 127.0.0.1, модель — в MODELS_DIR.
    Без NO_SHELL произвольные exe, host и model_path сохраняются (решение владельца 02.11). -> текст ошибки | ''."""
    found = find_llama_server()
    norm = lambda p: os.path.normcase(os.path.realpath(p))
    if not found or norm(exe) != norm(found):
        return NO_SHELL_ERROR + ": llama-server — только найденный на узле (%s)" % (found or "не найден")
    if host != "127.0.0.1":
        return NO_SHELL_ERROR + ": llama-server слушает только 127.0.0.1"
    if not _inside(model.resolve(), MODELS_DIR.resolve()):
        return NO_SHELL_ERROR + ": модель — только из каталога моделей"
    return ""


# Built-in BlackFox tiered GGUF loader. Kept in the single-file node agent so
# signed agent upgrades carry exactly the same runtime to every cluster node.
_TIERED_LOCK = threading.RLock()
_TIERED_RUNS = {}
_TIERED_HELP = {}


def gguf_metadata(path):
    """Read bounded GGUF metadata, never tensor contents (including large models)."""
    import struct
    formats = {0: '<B', 1: '<b', 2: '<H', 3: '<h', 4: '<I', 5: '<i',
               6: '<f', 7: '<?', 10: '<Q', 11: '<q', 12: '<d'}
    with open(path, 'rb') as f:
        def unpack(fmt):
            size = struct.calcsize(fmt)
            b = f.read(size)
            if len(b) != size:
                raise ValueError('Повреждён заголовок GGUF')
            return struct.unpack(fmt, b)[0]

        def string(keep=True):
            n = unpack('<Q')
            if n > 16 * 1024 * 1024 or f.tell() + n > size:
                raise ValueError('Недопустимая строка в GGUF')
            if keep and n <= 4096:
                return f.read(n).decode('utf-8', 'replace')
            f.seek(n, 1)
            return ''

        def value(kind, keep=True, depth=0):
            if kind in formats:
                return unpack(formats[kind])
            if kind == 8:
                return string(keep)
            if kind == 9 and depth < 2:
                subtype, count = unpack('<I'), unpack('<Q')
                if count > 2_000_000:
                    raise ValueError('Слишком большой массив GGUF')
                if subtype in formats:
                    n = struct.calcsize(formats[subtype]) * count
                    if f.tell() + n > size:
                        raise ValueError('Повреждён массив GGUF')
                    f.seek(n, 1)
                else:
                    for _ in range(count):
                        value(subtype, False, depth + 1)
                return None
            raise ValueError('Неизвестный тип GGUF')

        size = os.fstat(f.fileno()).st_size
        if f.read(4) != b'GGUF' or unpack('<I') not in (2, 3):
            raise ValueError('Нужен GGUF версии 2 или 3')
        tensors, count = unpack('<Q'), unpack('<Q')
        if count > 100000 or tensors > 1000000:
            raise ValueError('Недопустимый заголовок GGUF')
        result = {}
        for _ in range(count):
            key, kind = string(), unpack('<I')
            keep = key.startswith('general.') or any(key.endswith('.' + x) for x in
                ('block_count', 'embedding_length', 'attention.head_count', 'attention.head_count_kv',
                 'attention.key_length', 'attention.value_length', 'expert_count', 'context_length')) or key.startswith('split.')
            val = value(kind, keep)
            if keep and val is not None:
                result[key] = val
            if f.tell() > 128 * 1024 * 1024:
                raise ValueError('Слишком большой заголовок GGUF')
        result['file_bytes'] = size
        return result


def tiered_profile(raw):
    if not isinstance(raw, dict):
        raise ValueError('Профиль должен быть объектом')
    allowed = {'model_path', 'exe', 'port', 'context', 'gpu_layers', 'gpu_gib', 'ram_gib',
               'disk_offload', 'cpu_experts', 'moe_cache_mib', 'threads', 'alias'}
    if set(raw) - allowed:
        raise ValueError('Неизвестные поля профиля')
    p = dict(model_path='', exe='', port=1237, context=4096, gpu_layers=-1, gpu_gib=8.0,
             ram_gib=16.0, disk_offload=True, cpu_experts=False, moe_cache_mib=0, threads=max(1, (os.cpu_count() or 4) // 2), alias='blackfox-local')
    p.update(raw)
    for key, low, high in [('port', 1024, 65535), ('context', 512, 262144), ('gpu_layers', -1, 1024), ('threads', 1, 256), ('moe_cache_mib', 0, 1048576)]:
        if type(p[key]) is not int or not low <= p[key] <= high:
            raise ValueError(key + ': целое вне диапазона')
    for key in ('gpu_gib', 'ram_gib'):
        if isinstance(p[key], bool) or not isinstance(p[key], (float, int)) or not math.isfinite(p[key]) or not 0 <= p[key] <= 4096:
            raise ValueError(key + ': некорректный бюджет GiB')
    for key in ('disk_offload', 'cpu_experts'):
        if type(p[key]) is not bool:
            raise ValueError(key + ': нужен boolean')
    for key in ('model_path', 'exe', 'alias'):
        if not isinstance(p[key], str) or len(p[key]) > 2000 or '\x00' in p[key]:
            raise ValueError(key + ': неверная строка')
    if not re.fullmatch(r'[\w.\-]{1,80}', p['alias']):
        raise ValueError('alias: 1–80 букв, цифр, точек, дефисов')
    return p


def tiered_plan(raw):
    p = tiered_profile(raw)
    model = Path(p['model_path']).expanduser()
    if not model.is_absolute():
        model = MODELS_DIR / model
    model = model.resolve()
    if model.suffix.lower() != '.gguf' or not model.is_file():
        raise ValueError('GGUF-файл не найден на выбранном узле')
    exe = p['exe'] or find_llama_server()
    if not exe or not Path(exe).is_file():
        raise ValueError('llama-server не найден: укажите путь к исполняемому файлу')
    exe = str(Path(exe).resolve())
    if no_shell():
        why = _llama_no_shell_check(exe, '127.0.0.1', model)
        if why:
            raise ValueError(why)
    meta = gguf_metadata(model)
    parts = [model]
    match = re.fullmatch(r'(.+)-(\d{5})-of-(\d{5})\.gguf', model.name, re.I)
    if match:
        if int(match[2]) != 1:
            raise ValueError('Выберите первый шард GGUF (00001)')
        count = int(match[3])
        if not 1 <= count <= 256:
            raise ValueError('Некорректное число шардов')
        parts = [model.with_name(f'{match[1]}-{i:05d}-of-{count:05d}.gguf') for i in range(1, count + 1)]
        if any(not f.is_file() for f in parts):
            raise ValueError('Не хватает шардов GGUF')
    elif meta.get('split.count', 1) > 1:
        raise ValueError('Шардированная модель должна сохранять имена 00001-of-000NN.gguf')
    gib = 1024 ** 3
    weights = sum(f.stat().st_size for f in parts) / gib
    arch = str(meta.get('general.architecture', 'unknown'))
    layers = int(meta.get(arch + '.block_count') or 0)
    if not 1 <= layers <= 1024:
        raise ValueError('В GGUF нет корректного block_count; автоматическое размещение невозможно')
    emb = int(meta.get(arch + '.embedding_length') or 0)
    heads = int(meta.get(arch + '.attention.head_count') or 0)
    kvheads = int(meta.get(arch + '.attention.head_count_kv') or heads)
    head = emb // heads if heads else 128
    key = int(meta.get(arch + '.attention.key_length') or head)
    val = int(meta.get(arch + '.attention.value_length') or head)
    # Conservative ordinary-attention estimate, not a guarantee for recurrent/hybrid architectures.
    kv = 2 * layers * p['context'] * max(1, kvheads) * (key + val) / gib
    # Expose the dtype assumption and bytes independently of legacy placement fields.
    kv_known = arch in ('llama', 'qwen2', 'qwen3', 'mistral') and all(v > 0 for v in (emb, heads, kvheads, key, val))
    kv_metric = {'value': int(kv * gib) if kv_known else None,
                 'quality': 'estimated' if kv_known else 'unavailable', 'unit': 'bytes', 'scope': 'model_plan',
                 'observed_at': time.time(), 'source': 'full attention, K=f16 and V=f16, no padding or allocator overhead',
                 'tokens': p['context'], 'layers': layers, 'kv_heads': kvheads, 'k_dim': key, 'v_dim': val,
                 'k_bytes': 2, 'v_bytes': 2}
    layer_size = weights / (layers + 1)
    auto = max(0, min(layers + 1, int(max(0, p['gpu_gib'] - p['moe_cache_mib'] / 1024 - 1 - kv) / max(layer_size, .001))))
    ngl = auto if p['gpu_layers'] == -1 else min(p['gpu_layers'], layers + 1)
    gpu = layer_size * ngl
    host = max(0, weights - gpu)
    disk = max(0, host - p['ram_gib']) if p['disk_offload'] else 0
    warnings = ['Оценка: KV-кеш и служебные буферы зависят от архитектуры. Бюджет ОЗУ — цель планировщика, не жёсткий лимит процесса.']
    if p['disk_offload']:
        warnings.append('GGUF отображается через mmap. ОС читает страницы с диска по запросу и управляет кешем ОЗУ. Для активной подкачки нужен SSD; скорость может резко снизиться.')
    elif host + kv + 1 > p['ram_gib']:
        raise ValueError('Недостаточно бюджета ОЗУ: включите дисковый режим, уменьшите контекст или выберите меньшую модель')
    if p['moe_cache_mib'] and not p['cpu_experts']:
        raise ValueError('Кеш экспертов GPU требует CPU experts')
    if p['moe_cache_mib'] / 1024 > p['gpu_gib']:
        raise ValueError('Кеш экспертов превышает бюджет GPU')
    if p['cpu_experts']:
        warnings.append('CPU experts меняет распределение MoE; показанная оценка слоёв приблизительна.')
    cmd = [exe, '-m', str(model), '--host', '127.0.0.1', '--port', str(p['port']), '-c', str(p['context']),
           '-ngl', str(ngl), '-t', str(p['threads']), '-np', '1', '--alias', p['alias']]
    if not p['disk_offload']:
        cmd.append('--no-mmap')
    if p['cpu_experts']:
        if not meta.get(arch + '.expert_count'):
            raise ValueError('CPU experts доступен только для MoE-моделей')
        cmd.append('--cpu-moe')
    if p['moe_cache_mib']:
        cmd += ['--moe-cache-mib', str(p['moe_cache_mib'])]
    return {'profile': p, 'command': cmd, 'engine': 'llama.cpp', 'architecture': arch, 'layers': layers,
            'gpu_layers': ngl, 'weights_gib': round(weights, 2), 'kv_estimate_gib': round(kv, 2), 'kv_estimate': kv_metric,
            'placement': {'gpu_gib': round(gpu, 2), 'ram_gib': round(min(host, p['ram_gib']), 2), 'disk_gib': round(disk, 2)},
            'mmap': p['disk_offload'], 'warnings': warnings,
            'endpoint': 'http://127.0.0.1:%d/v1' % p['port']}


def tiered_status():
    out = []
    with _TIERED_LOCK:
        for port, r in _TIERED_RUNS.items():
            code = r['process'].poll()
            if code is not None and r['state'] not in ('stopped', 'error'):
                r.update(state='error' if code else 'stopped', error='Движок завершился с кодом %s' % code if code else '')
            out.append({k: v for k, v in r.items() if k not in ('process', 'cancel', 'log')})
    return {'engine_found': bool(find_llama_server()), 'default_exe': find_llama_server() or '', 'runs': out,
            'backend': 'BlackFox GGUF loader / llama.cpp', 'disk_mode': 'mmap / OS page cache'}


def _tiered_watch(port, run):
    deadline = time.monotonic() + 600
    while not run['cancel'].wait(1) and time.monotonic() < deadline:
        if run['process'].poll() is not None:
            tiered_status()
            return
        try:
            req = urllib.request.Request('http://127.0.0.1:%d/health' % port)
            with urllib.request.urlopen(req, timeout=2) as resp:
                status = json.loads(resp.read(16384)).get('status')
            if status == 'ok':
                with _TIERED_LOCK:
                    if not run['cancel'].is_set():
                        run['state'] = 'ready'
                return
        except (OSError, ValueError):
            pass
    if not run['cancel'].is_set():
        tiered_stop(port)
        with _TIERED_LOCK:
            run.update(state='error', error='Модель не стала готовой за 10 минут; процесс остановлен')


def tiered_start(raw):
    plan = tiered_plan(raw)
    p, cmd = plan['profile'], plan['command']
    exe = cmd[0]
    with _TIERED_LOCK:
        old = _TIERED_RUNS.get(p['port'])
        if old and old['process'].poll() is None:
            raise ValueError('На этом порту уже загружается или работает модель BlackFox')
        with socket.socket() as probe:
            try:
                probe.bind(('127.0.0.1', p['port']))
            except OSError:
                raise ValueError('Порт занят другим процессом; выберите свободный порт') from None
        env = {k: v for k, v in os.environ.items() if not re.search(r'key|token|secret|passw|credential|auth', k, re.I)
               and not k.upper().startswith('LLAMA_ARG_')}
        flags = getattr(subprocess, 'CREATE_NO_WINDOW', 0)
        signature = (exe, Path(exe).stat().st_mtime_ns)
        if signature not in _TIERED_HELP:
            r = subprocess.run([exe, '--help'], capture_output=True, text=True, errors='replace', timeout=15, env=env, creationflags=flags)
            if r.returncode != 0:
                raise ValueError('llama-server не запускается: проверьте DLL и совместимость сборки')
            _TIERED_HELP[signature] = r.stdout + r.stderr
        helptext = _TIERED_HELP[signature]
        if '--load-mode' in helptext:
            cmd = [a for a in cmd if a != '--no-mmap']
            cmd += ['--load-mode', 'mmap' if p['disk_offload'] else 'none']
        elif not p['disk_offload'] and '--no-mmap' not in helptext:
            raise ValueError('Эта сборка не поддерживает управление mmap')
        if p['disk_offload']:
            if '--lazy-mode' in helptext:
                cmd += ['--lazy-mode', 'on']
            if '--no-repack' in helptext:
                cmd += ['--no-repack']
        if p['moe_cache_mib'] and '--moe-cache-mib' not in helptext:
            raise ValueError('Эта сборка не поддерживает кеш экспертов GPU')
        if p['cpu_experts'] and '--cpu-moe' not in helptext:
            raise ValueError('Эта сборка llama.cpp не поддерживает --cpu-moe')
        # New engines can fit the model themselves, overriding -ngl. The BlackFox planner owns placement.
        if '--fit ' in helptext or '--fit [' in helptext:
            cmd += ['--fit', 'off']
        plan['command'] = cmd
        ram = _sample_physical_ram()
        available = max(0, ram.get('total_gb', 0) - ram.get('used_gb', 0))
        required = (0 if p['disk_offload'] else plan['placement']['ram_gib']) + plan['kv_estimate_gib'] + 1
        if ram.get('total_gb') and required > available:
            raise ValueError('Недостаточно свободной ОЗУ для кеша и буферов: нужно примерно %.1f GiB, доступно %.1f GiB' % (required, available))
        runtime_home = Path(os.environ.get('LOCALAPPDATA') or HOME / '.local' / 'share') / 'BlackFox'
        logs = runtime_home / 'runtime' / 'logs'
        logs.mkdir(parents=True, exist_ok=True)
        log = logs / ('model-%d.log' % p['port'])
        with open(log, 'wb') as stream:
            proc = subprocess.Popen(cmd, stdout=stream, stderr=subprocess.STDOUT, env=env,
                                    creationflags=flags, start_new_session=not IS_WIN)
        run = {'port': p['port'], 'pid': proc.pid, 'state': 'loading', 'model': p['alias'], 'endpoint': plan['endpoint'],
               'started': time.time(), 'error': '', 'plan': plan, 'process': proc, 'log': str(log), 'cancel': threading.Event()}
        _TIERED_RUNS[p['port']] = run
        threading.Thread(target=_tiered_watch, args=(p['port'], run), daemon=True, name='blackfox-model-load').start()
    return tiered_status()


def tiered_stop(port):
    with _TIERED_LOCK:
        run = _TIERED_RUNS.get(int(port))
        if not run:
            raise ValueError('Этот процесс не запускался загрузчиком BlackFox')
        run['cancel'].set()
        proc = run['process']
        if proc.poll() is None:
            proc.terminate()
            try:
                proc.wait(10)
            except subprocess.TimeoutExpired:
                proc.kill()
                proc.wait(5)
        run['state'] = 'stopped'
    return {'port': int(port), 'state': 'stopped'}


def tiered_close():
    for port in list(_TIERED_RUNS):
        try:
            tiered_stop(port)
        except (OSError, ValueError):
            pass



atexit.register(tiered_close)

def run_action(action, args=None, local=False, peer=None):
    """Executes one whitelisted action. Returns {"ok": bool, "output": str|obj, "error": str}.
    local=True — вызов из процесса хаба на его же машине (без сетевого запроса); по сети флаг никогда не ставится.
    peer — адрес, приславший подписанную команду (для self_update с самоподписанным сертификатом хаба)."""
    args = args or {}
    try:
        if action.startswith("runtime_"):
            if not local and not AGENT_SECRET:
                return {"ok": False, "error": "runtime requires a signed hub command"}
            if action == "runtime_status":
                return {"ok": True, "output": tiered_status()}
            if action == "runtime_plan":
                return {"ok": True, "output": tiered_plan(args)}
            if action == "runtime_start":
                result = tiered_start(args)
                LLM_PROXY_PORTS.add(int(args.get("port") or 1237))
                return {"ok": True, "output": result}
            if action == "runtime_stop":
                return {"ok": True, "output": tiered_stop(args.get("port"))}
            return {"ok": False, "error": "unknown runtime action"}
        if action.startswith("custom:"):               # свои команды хаб исполняет через shell; явный ответ на случай прямого вызова
            return {"ok": False, "error": NO_SHELL_ERROR if no_shell() else "custom:* исполняет хаб через действие shell"}
        if action not in ACTIONS:
            return {"ok": False, "error": f"неизвестное действие: {action}", "actions": list(ACTIONS)}
        if action.startswith("gui_"):
            if no_shell():                             # M7: GUI — тот же shell в обход, закрывается вместе с ним
                return {"ok": False, "error": NO_SHELL_ERROR}
            if not local and not AGENT_SECRET:
                return {"ok": False, "error": "Dev Mode доступен только по подписанному каналу хаба (узел не спарен / нет секрета кластера)"}
            return run_gui_action(action, args)
        if action == "shell":
            if no_shell():
                return {"ok": False, "error": NO_SHELL_ERROR}
            if not local and not AGENT_SECRET:
                return {"ok": False, "error": "выполнение команд доступно только по подписанному каналу (узел не спарен / нет секрета кластера)"}
            return run_shell(args.get("shell"), args.get("command"), args.get("timeout") or 120)
        if action == "self_update":
            if no_shell():                             # ревью Э0 (C4): новый код агента снял бы NO_SHELL — обновлять вручную
                return {"ok": False, "error": NO_SHELL_ERROR + ": самообновление ставит любой код — обновите агента вручную на узле"}
            if local or not AGENT_SECRET:
                return {"ok": False, "error": "самообновление — только по подписанному каналу хаба"}
            return self_update(str(args.get("url") or ""), str(args.get("sha256") or "").lower(), peer_ip=peer)
        if action == "sysinfo":
            return {"ok": True, "output": sysinfo()}
        if action == "lms_ls":
            data, err = lms_json(["ls"], timeout=40)
            return {"ok": data is not None, "output": data, "error": err}
        if action == "lms_ps":
            data, err = lms_json(["ps"], timeout=20)
            return {"ok": data is not None, "output": data, "error": err}
        if action == "lms_load":
            model = str(args.get("model") or "").strip()
            if not lms_arg_ok(model) or not re.match(r"^[\w.\-/@:+ ]+$", model):
                return {"ok": False, "error": "model required (не может начинаться с '-')"}
            cmd = ["load", model, "-y"]
            if args.get("ctx"):
                cmd += ["--context-length", str(int(args["ctx"]))]
            if args.get("gpu") not in (None, ""):
                g = str(args["gpu"])
                if g not in ("max", "off") and not re.match(r"^(0(\.\d+)?|1(\.0+)?)$", g):
                    return {"ok": False, "error": "gpu must be max|off|0..1"}
                cmd += ["--gpu", g]
            if args.get("identifier"):
                ident = re.sub(r"[^\w.\-@]", "", str(args["identifier"]))
                if not lms_arg_ok(ident):
                    return {"ok": False, "error": "identifier не может начинаться с '-'"}
                cmd += ["--identifier", ident]
            if args.get("ttl"):
                cmd += ["--ttl", str(int(args["ttl"]))]
            if args.get("parallel"):
                cmd += ["--parallel", str(int(args["parallel"]))]
            rc, out, err = lms(cmd, timeout=600)
            _cache.pop("lms_ps", None)
            return {"ok": rc == 0, "output": _clean(out), "error": _clean(err) if rc != 0 else ""}
        if action == "lms_estimate":
            model = str(args.get("model") or "").strip()
            if not lms_arg_ok(model):
                return {"ok": False, "error": "model required (не может начинаться с '-')"}
            cmd = ["load", model, "--estimate-only"]
            if args.get("ctx"):
                cmd += ["--context-length", str(int(args["ctx"]))]
            rc, out, err = lms(cmd, timeout=60)
            return {"ok": rc == 0, "output": _clean(out), "error": _clean(err) if rc != 0 else ""}
        if action == "lms_unload":
            cmd = ["unload", "--all"] if args.get("all") else ["unload", re.sub(r"[^\w.\-@/:+]", "", str(args.get("identifier") or ""))]
            if not args.get("all") and not lms_arg_ok(cmd[-1]):
                return {"ok": False, "error": "identifier or all required (identifier не может начинаться с '-')"}
            rc, out, err = lms(cmd, timeout=60)
            _cache.pop("lms_ps", None)
            return {"ok": rc == 0, "output": _clean(out), "error": _clean(err) if rc != 0 else ""}
        if action == "lms_server":
            sub = str(args.get("cmd") or "status")
            if sub not in ("status", "start", "stop"):
                return {"ok": False, "error": "cmd must be status|start|stop"}
            cmd = ["server", sub]
            if sub == "start" and args.get("port"):
                cmd += ["--port", str(int(args["port"]))]
            rc, out, err = lms(cmd, timeout=60)
            return {"ok": rc == 0, "output": _clean(out + "\n" + err)}
        if action == "nvidia_smi":
            rc, out, err = _run(["nvidia-smi"], timeout=8)
            return {"ok": rc == 0, "output": out or err}
        if action == "tailscale_status":
            return {"ok": True, "output": tailscale_status()}
        if action == "disk_usage":
            return {"ok": True, "output": disks()}
        if action == "list_models_dir":
            return {"ok": True, "output": {"dir": str(MODELS_DIR), "files": models_dir_listing()}}
        if action == "delete_model":
            rel = str(args.get("path") or "")
            target = (MODELS_DIR / rel).resolve()
            if not rel or MODELS_DIR.resolve() not in target.parents or not target.is_file():
                return {"ok": False, "error": "path must be a file inside the models dir"}
            target.unlink()
            _cache.pop("lms_ls", None)
            return {"ok": True, "output": f"deleted {rel}"}
        if action == "processes":
            return {"ok": True, "output": llama_processes()}
        if action == "llama_server_start":
            # H6: произвольные exe, host и model_path сохраняются, но только по подписанному каналу (или local у хаба)
            if not local and not AGENT_SECRET:
                return {"ok": False, "error": "запуск llama-server — только по подписанному каналу хаба (узел не спарен / нет секрета кластера)"}
            exe = str(args.get("exe") or "") or find_llama_server()
            if not exe or not os.path.exists(exe):
                return {"ok": False, "error": "llama-server executable not found"}
            mp = str(args.get("model_path") or "")
            model = (MODELS_DIR / mp).resolve() if not os.path.isabs(mp) else Path(mp)
            host = str(args.get("host") or "127.0.0.1")
            if no_shell():
                why = _llama_no_shell_check(exe, host, model)
                if why:
                    return {"ok": False, "error": why}
            if not model.is_file():
                return {"ok": False, "error": f"model file not found: {model}"}
            port = int(args.get("port") or 1235)
            cmd = [exe, "-m", str(model), "--port", str(port), "--host", host,
                   "-c", str(int(args.get("ctx") or 8192)), "-ngl", str(int(args.get("ngl") if args.get("ngl") is not None else 99)),
                   "-np", str(int(args.get("parallel") or 1)), "--jinja"]
            if args.get("device"):
                cmd += ["--device", re.sub(r"[^\w,]", "", str(args["device"]))]
            if args.get("alias"):
                cmd += ["--alias", re.sub(r"[^\w.\-@]", "", str(args["alias"]))]
            if args.get("reasoning_off", True):
                cmd += ["--reasoning", "off", "--reasoning-format", "none"]
            flags = subprocess.CREATE_NEW_PROCESS_GROUP | getattr(subprocess, "DETACHED_PROCESS", 0) if IS_WIN else 0
            log = open(LMSTUDIO_DIR / f"llama-server-{port}.log", "ab")
            proc = subprocess.Popen(cmd, stdout=log, stderr=subprocess.STDOUT, creationflags=flags, start_new_session=not IS_WIN)
            _LLAMA_STARTED[proc.pid] = proc       # свой exe с любым именем — остановить его по pid можно и дальше
            _cache.pop("procs", None)
            return {"ok": True, "output": {"pid": proc.pid, "cmd": " ".join(cmd)}}
        if action == "llama_server_stop":
            pid = args.get("pid")
            if pid:
                # ревью Э0: только процесс LLM-сервера (из llama_processes() или запущенный этим агентом), а не любой
                # pid — иначе «остановка llama-server» (класс SAFE, роль admin) завершала бы хаб, Tailscale и что угодно
                try:
                    pid = int(pid)
                except (TypeError, ValueError):
                    return {"ok": False, "error": "pid — число"}
                if pid not in _llama_started_pids() and pid not in {int(p.get("pid") or 0) for p in llama_processes()}:
                    return {"ok": False, "error": f"процесс {pid} — не llama-server (останавливаются только LLM-серверы узла)"}
            if not pid and args.get("port"):
                # свои запущенные (exe с любым именем) — по их команде запуска, затем найденные LLM-серверы узла
                own = [{"pid": k, "cmd": " ".join(map(str, getattr(_LLAMA_STARTED.get(k), "args", None) or []))}
                       for k in _llama_started_pids()]
                for p in own + llama_processes():
                    if re.search(r"--port[ =]%d(?!\d)" % int(args["port"]), p.get("cmd") or ""):     # 80 — не 8080
                        pid = p["pid"]
                        break
            if not pid:
                return {"ok": False, "error": "no matching llama-server process"}
            if IS_WIN:
                rc, out, err = _run(["taskkill", "/F", "/PID", str(int(pid))], timeout=10)
            else:
                os.kill(int(pid), 15)
                rc, out, err = 0, "sent SIGTERM", ""
            _cache.pop("procs", None)
            return {"ok": rc == 0, "output": out, "error": err if rc != 0 else ""}
        if action == "download":
            job = downloads.start(args.get("source"), args.get("dest_subdir", ""))
            return {"ok": not job.get("error"), "output": job, "error": job.get("error", "")}
        if action == "download_cancel":
            return {"ok": downloads.cancel(str(args.get("id") or "")), "output": "cancel requested"}
    except Exception as e:
        return {"ok": False, "error": str(e)}
    return {"ok": False, "error": "unhandled"}


def _clean(s):
    return re.sub(r"\x1b\[[0-9;]*[A-Za-z]", "", s or "").strip()[-4000:]


# ---------------------------------------------------------------------------
# HTTP server
# ---------------------------------------------------------------------------

# ---------------------------------------------------------------------------
# Security: request signing (HMAC-SHA256 + timestamp + nonce) and IP allowlist
#
# Shared by the hub, which imports this module, so both sides use one
# implementation.  A signed request proves the caller knows the cluster secret
# without ever putting it on the wire, and the timestamp+nonce make a captured
# request useless a couple of minutes later (replay protection).
# ---------------------------------------------------------------------------

SIG_WINDOW_S = 120          # how far a request timestamp may drift
_nonce_seen = {}            # nonce -> first seen monotonic time
_nonce_lock = threading.Lock()
# Ревью Э0 (C5): nonce в памяти терялись при перезапуске агента — перехваченную команду можно было повторить в окне
# SIG_WINDOW_S. Агент (main) дописывает принятые nonce с меткой ts запроса в файл и читает его при старте; хаб,
# импортирующий модуль, файла не задаёт. Срок — по ts запроса, а не по времени старта: часы хаба и узла расходятся.
NONCE_RE = re.compile(r"^[A-Za-z0-9_\-]{8,128}$")
_nonce_file = {"path": None, "fh": None, "ts": {}, "appended": 0, "compacted": 0.0, "warned": False}


def nonce_store_open(path):
    """Включить хранение nonce в файле path и загрузить ещё действующие. -> сколько загружено."""
    now, mono, loaded = time.time(), time.monotonic(), {}
    try:
        with open(path, encoding="ascii", errors="replace") as f:
            for line in f:
                parts = line.split()
                if len(parts) == 2 and parts[0].isdigit() and NONCE_RE.match(parts[1]) \
                        and abs(now - int(parts[0])) <= SIG_WINDOW_S * 2:
                    loaded[parts[1]] = int(parts[0])
    except OSError:
        pass
    with _nonce_lock:
        for n, ts in loaded.items():
            _nonce_seen.setdefault(n, mono)
        st = _nonce_file
        st["ts"].update(loaded)
        st["path"] = str(path)
        _nonce_compact()
    return len(loaded)


_store_lock = threading.Lock()


def enable_nonce_store(port=None, data_dir=None):
    """Хранилище nonce агента (C5) и предел дескрипторов (C2) — один раз на процесс. main() зовёт сам; агент внутри
    ядра (blackfox_core.start_agent поднимает Handler без main, секрет может появиться позже — после спаривания) —
    из Handler.setup при первом соединении с секретом. Файл: BLACKFOX_NONCE_FILE, иначе <data_dir или BLACKFOX_DATA>/
    agent-nonces[-<port>].log; без каталога данных (хаб или тесты, импортирующие модуль) — не включается. -> путь|None."""
    with _store_lock:
        if _nonce_file["path"] or (_nonce_file.get("tried") and not (port or data_dir)):
            return _nonce_file["path"]
        _nonce_file["tried"] = True                      # из Handler.setup — одна попытка, не на каждое соединение
        raise_nofile_limit()
        path = os.environ.get("BLACKFOX_NONCE_FILE")
        folder = data_dir or os.environ.get("BLACKFOX_DATA")
        if not path and folder:
            path = Path(folder) / ("agent-nonces-%d.log" % port if port else "agent-nonces.log")
        if not path:
            return None
        nonce_store_open(path)
        return _nonce_file["path"]


def _nonce_compact():
    """Переписать файл только действующими nonce (атомарно). Под _nonce_lock."""
    st = _nonce_file
    if st["fh"]:
        try:
            st["fh"].close()
        except OSError:
            pass
        st["fh"] = None
    for k in [k for k in st["ts"] if k not in _nonce_seen]:
        del st["ts"][k]
    tmp = st["path"] + ".tmp"
    try:
        with open(tmp, "w", encoding="ascii") as f:
            f.writelines("%d %s\n" % (ts, n) for n, ts in st["ts"].items())
        os.replace(tmp, st["path"])
    except OSError as e:
        _nonce_warn(e)
    st["appended"], st["compacted"] = 0, time.monotonic()


def _nonce_warn(e):
    if not _nonce_file["warned"]:
        _nonce_file["warned"] = True
        print("[!] nonce подписи не сохраняются в файл (%s): повтор команды после перезапуска агента не исключён" % e,
              file=sys.stderr)


def _nonce_persist(nonce, ts):
    """Дописать одну строку (без перезаписи файла на каждый запрос); изредка — чистка. Ошибка записи не роняет агента.
    Под _nonce_lock."""
    st = _nonce_file
    if not st["path"]:
        return
    st["ts"][nonce] = ts
    try:
        if st["fh"] is None:
            st["fh"] = open(st["path"], "a", encoding="ascii")
        st["fh"].write("%d %s\n" % (ts, nonce))
        st["fh"].flush()
        st["appended"] += 1
    except OSError as e:
        st["fh"] = None
        _nonce_warn(e)
    if st["appended"] >= 1000 or (st["appended"] and time.monotonic() - st["compacted"] > SIG_WINDOW_S * 4):
        _nonce_compact()

PRIVATE_NETS = [ipaddress.ip_network(c) for c in
                ("127.0.0.0/8", "10.0.0.0/8", "172.16.0.0/12", "192.168.0.0/16",
                 "169.254.0.0/16", "100.64.0.0/10",           # incl. Tailscale CGNAT
                 "::1/128", "fc00::/7", "fe80::/10")]


def ip_in(ip, nets):
    try:
        a = ipaddress.ip_address((ip or "").split("%")[0])
    except ValueError:
        return False
    for n in nets:
        try:
            if a in n:
                return True
        except TypeError:
            continue
    return False


def parse_cidrs(items):
    out = []
    for c in items or []:
        c = str(c).strip()
        if not c:
            continue
        try:
            out.append(ipaddress.ip_network(c, strict=False))
        except ValueError:
            try:
                out.append(ipaddress.ip_network(c + ("/32" if ":" not in c else "/128"), strict=False))
            except ValueError:
                pass
    return out


def _is_private(ip):
    return ip_in(ip, PRIVATE_NETS)


def canonical_request(method, path, body, ts, nonce):
    if isinstance(body, str):
        body = body.encode("utf-8")
    digest = hashlib.sha256(body or b"").hexdigest()
    parts = [method.upper(), path, str(ts), str(nonce), digest]
    return chr(10).join(parts).encode("utf-8")


def sign_headers(secret, method, path, body=b""):
    """Headers proving this request was made by someone holding `secret`."""
    ts = str(int(time.time()))
    nonce = base64.urlsafe_b64encode(os.urandom(12)).decode().rstrip("=")
    sig = hmac.new(secret.encode("utf-8"), canonical_request(method, path, body, ts, nonce), hashlib.sha256).hexdigest()
    return {"X-BF-Ts": ts, "X-BF-Nonce": nonce, "X-BF-Sig": sig}


def verify_signature(secret, method, path, body, headers):
    """-> (ok, reason). Rejects bad signatures, stale timestamps and replays."""
    ts = headers.get("X-BF-Ts") or ""
    nonce = headers.get("X-BF-Nonce") or ""
    sig = headers.get("X-BF-Sig") or ""
    if not (ts and nonce and sig):
        return False, "нет подписи"
    try:
        drift = abs(time.time() - int(ts))
    except ValueError:
        return False, "некорректная метка времени"
    if drift > SIG_WINDOW_S:
        return False, f"метка времени устарела на {int(drift)} с (проверьте часы)"
    if _nonce_file["path"] and not NONCE_RE.match(nonce):
        return False, "некорректный nonce"            # в файл nonce пишется строкой — без пробелов и переводов строк
    expect = hmac.new(secret.encode("utf-8"), canonical_request(method, path, body, ts, nonce), hashlib.sha256).hexdigest()
    if not hmac.compare_digest(expect, sig):
        return False, "подпись не совпадает"
    now = time.monotonic()
    with _nonce_lock:
        for k, seen in list(_nonce_seen.items()):
            if now - seen > SIG_WINDOW_S * 2:
                del _nonce_seen[k]
        if nonce in _nonce_seen:
            return False, "повтор запроса (nonce уже использован)"
        _nonce_seen[nonce] = now
        _nonce_persist(nonce, int(ts))
    return True, ""


def precheck_signature(headers):
    """M6: дешёвая проверка заголовков подписи ДО чтения тела — наличие, формат, окно времени, nonce ещё не был.
    HMAC по телу считает verify_signature() уже после чтения (тело входит в подпись). -> (ok, reason)."""
    ts = headers.get("X-BF-Ts") or ""
    nonce = headers.get("X-BF-Nonce") or ""
    sig = headers.get("X-BF-Sig") or ""
    if not (ts and nonce and sig):
        return False, "нет подписи"
    if not re.match(r"^[0-9a-f]{64}$", sig) or not re.match(r"^[A-Za-z0-9_\-]{8,128}$", nonce) or not re.match(r"^\d{1,12}$", ts):
        return False, "некорректные заголовки подписи"
    drift = abs(time.time() - int(ts))
    if drift > SIG_WINDOW_S:
        return False, f"метка времени устарела на {int(drift)} с (проверьте часы)"
    with _nonce_lock:
        if nonce in _nonce_seen:
            return False, "повтор запроса (nonce уже использован)"
    return True, ""


# M6: тела запросов и потоки ограничены
EXEC_MAX_BODY = 1024 * 1024          # /exec, /download, /download/cancel
UPLOAD_MAX_BODY = 50_000_000         # /upload — замер скорости хабом (как предел /speedtest)
MAX_THREADS = 32
SLOT_WAIT_S = 5                      # сколько соединение ждёт свободный слот, потом 503
_CONN_SLOTS = threading.BoundedSemaphore(MAX_THREADS)
# Ревью Э0: 32 простаивающих неаутентифицированных сокета занимали все слоты — подписанные команды хаба получали 503.
# Теперь слот занимается только после первого байта запроса (FIRST_BYTE_S), одному адресу — не больше SLOT_PER_IP
# соединений, адресам вне разрешённых сетей — свой маленький пул, адресам, недавно доказавшим подпись хаба, —
# запас HUB_RESERVE, а порт контура (mTLS) — отдельный пул: открытый порт его не душит.
# Ревью Э0, второй проход (C2, C3): до первого байта и пока читаются заголовки соединение «ожидающее» — слота нет, но
# таких не больше PENDING_PER_IP с адреса и PENDING_TOTAL всего (сверх — закрываем сразу: дескрипторы не кончаются);
# строка запроса и заголовки — за HEADER_S целиком (байт раз в 100 с больше не держит соединение). Слот берётся
# после заголовков: запас HUB_RESERVE и снятие лимита на адрес — только по доказанной подписи (GET — HMAC уже по
# заголовкам; POST — адрес, недавно доказавший HMAC). precheck_signature (формат, окно, nonce) подделывается без
# секрета — запаса он не даёт (ревью Э0, третий проход). Сразу после перезапуска агента адрес хаба доверенным делает
# первый же подписанный GET (опрос /telemetry, /sysinfo).
FIRST_BYTE_S = 10
HEADER_S = 10
BODY_MIN_RATE = 16384                # тело POST до проверки HMAC — за HEADER_S + размер/16 КБ/с (precheck подделать можно)
PENDING_PER_IP = 16
PENDING_TOTAL = 128
PENDING_POLL_S = 0.5                 # ожидающее соединение раз в столько проверяет, не вытеснено ли оно (PendingGate)
SLOT_PER_IP = 8
HUB_RESERVE = 8
OUTSIDE_SLOTS = 4
SHIELD_THREADS = 64                  # контур: только хаб, без лимита на адрес (C1: прежний параллелизм к LLM)
TRUST_S = 600                        # адрес с верной подписью считается хабом ещё 10 минут
_HUB_SLOTS = threading.BoundedSemaphore(HUB_RESERVE)
_OUTSIDE_SLOTS = threading.BoundedSemaphore(OUTSIDE_SLOTS)
_SHIELD_SLOTS = threading.BoundedSemaphore(SHIELD_THREADS)
_per_ip, _trusted_ips = {}, {}
_slot_lock = threading.Lock()


class PendingGate:
    """Счётчик соединений, ещё не доказавших, кто они (C2): не больше per_ip с адреса и total всего. Адрес хаба
    (доверенный) общим пределом не ограничен, а на адрес ему дано total: всплеск параллельных запросов к LLM через
    контур — это десятки рукопожатий разом.
    Ревью Э0, третий проход: сразу после перезапуска агента (или через TRUST_S без подписанных запросов) хаб ещё не
    доверенный, и чужие адреса, заняв total, отрезали бы его. Поэтому при заполненном пределе новое соединение не
    отвергается, а вытесняет самое старое ожидающее у адреса, где их больше всех (и больше, чем у нового адреса).
    Вытесненное закрывает свой же поток — он проверяет evicted() раз в PENDING_POLL_S (shutdown из чужого потока на
    Windows ждущий recv не будит); пока не закрыл, оно в счёте, и недоверенных всего не больше 2*total."""

    def __init__(self, per_ip=None, total=None):
        self.per_ip, self.total = per_ip, total            # None — взять текущие PENDING_* (тесты их меняют)
        self.by_ip, self.n = {}, 0
        self.live, self.out = {}, set()                    # недоверенные: ключ -> None (порядок входа); вытесненные
        self.seq = itertools.count()
        self.lock = threading.Lock()

    def enter(self, ip):
        """-> ключ соединения (для evicted/leave) или None — закрыть сразу."""
        trusted = _is_trusted(ip)
        per_ip = self.per_ip or PENDING_PER_IP
        total = self.total or PENDING_TOTAL
        with self.lock:
            k = self.by_ip.get(ip, 0)
            if k >= (total if trusted else per_ip):
                return None
            if not trusted and (len(self.live) + len(self.out) >= total * 2
                                or (len(self.live) >= total and not self._evict(k))):
                return None
            key = (ip, next(self.seq))
            self.by_ip[ip], self.n = k + 1, self.n + 1
            if not trusted:
                self.live[key] = None
            return key

    def _evict(self, k):
        """Вытеснить самое старое ожидающее у адреса, где их больше всех и больше k. Под lock. -> bool."""
        count = {}
        for ip, _ in self.live:
            count[ip] = count.get(ip, 0) + 1
        ip = max(count, key=count.get, default=None)
        if ip is None or count[ip] <= k:
            return False
        victim = next(key for key in self.live if key[0] == ip)     # порядок входа: первое — самое старое
        del self.live[victim]
        self.out.add(victim)
        return True

    def evicted(self, key):
        return key in self.out

    def leave(self, key):
        ip = key[0]
        with self.lock:
            self.live.pop(key, None)
            self.out.discard(key)
            k = self.by_ip.get(ip, 0)
            if k <= 1:
                self.by_ip.pop(ip, None)
            else:
                self.by_ip[ip] = k - 1
            self.n = max(0, self.n - 1)


_PENDING = PendingGate()             # открытый порт: от accept до конца заголовков
_SHIELD_PENDING = PendingGate()      # порт контура: от accept до конца TLS-рукопожатия


def raise_nofile_limit():
    """posix: мягкий предел дескрипторов — до жёсткого (на macOS по умолчанию 256). -> новый предел или None."""
    try:
        import resource
    except ImportError:
        return None
    try:
        soft, hard = resource.getrlimit(resource.RLIMIT_NOFILE)
        for want in ((hard if hard != resource.RLIM_INFINITY else 65536), 10240):    # macOS: не выше OPEN_MAX
            if soft != resource.RLIM_INFINITY and want > soft:
                try:
                    resource.setrlimit(resource.RLIMIT_NOFILE, (want, hard))
                    return want
                except (ValueError, OSError):
                    continue
        return soft
    except (ValueError, OSError):
        return None


class _DeadlineReader(io.RawIOBase):
    """Сырое чтение сокета для rfile: пока взведён срок, каждый recv ждёт не дольше остатка срока, а не timeout
    целиком (C3), и раз в PENDING_POLL_S проверяет, не вытеснено ли соединение из ожидающих (PendingGate).
    Без select(): тот не работает с дескрипторами ≥1024."""

    def __init__(self, sock, timeout):
        self.sock, self.timeout, self.deadline = sock, timeout, None
        self.pending = None             # ключ в _PENDING (Handler); без ссылки на Handler — иначе цикл держит сокет до GC

    def readable(self):
        return True

    def arm(self, seconds):
        self.deadline = None if seconds is None else time.monotonic() + seconds
        if seconds is None:
            self.sock.settimeout(self.timeout)

    def readinto(self, b):
        while self.deadline is not None:
            left = self.deadline - time.monotonic()
            if left <= 0 or (self.pending is not None and _PENDING.evicted(self.pending)):
                raise socket.timeout("срок чтения запроса истёк")
            self.sock.settimeout(min(left, self.timeout or left, PENDING_POLL_S))
            try:
                return self.sock.recv_into(b)
            except socket.timeout:
                continue                                # данных нет: срок и вытеснение — заново
        return self.sock.recv_into(b)


def _mark_trusted(ip):
    with _slot_lock:
        _trusted_ips[ip] = time.monotonic()
        if len(_trusted_ips) > 256:                      # не растёт без предела
            for k in sorted(_trusted_ips, key=_trusted_ips.get)[:128]:
                _trusted_ips.pop(k, None)


def _is_trusted(ip):
    with _slot_lock:
        t = _trusted_ips.get(ip)
    return t is not None and time.monotonic() - t < TRUST_S
POST_PATHS = ("/exec", "/download", "/download/cancel", "/upload")
SIGNED_GET_PATHS = ("/sysinfo", "/downloads", "/actions", "/speedtest")
READ_ONLY_PATHS = ("/", "/telemetry", "/health", "/sensors")       # без подписи и без исполнения


def insecure_test_mode(server):
    """BLACKFOX_INSECURE_TEST=1 — прежнее поведение без секрета, только для тестов и только при bind на loopback."""
    if os.environ.get("BLACKFOX_INSECURE_TEST") != "1":
        return False
    try:
        return server.server_address[0] in ("127.0.0.1", "::1")
    except Exception:
        return False


def _machine_names():
    """Имена этой машины для проверки Host: имя хоста (и первая метка), MagicDNS-имя Tailscale, BLACKFOX_ALLOWED_HOSTS.
    -> (имена, ответил ли Tailscale с MagicDNS-именем)."""
    names = {"localhost"}
    for n in (socket.gethostname(),):
        n = (n or "").lower().rstrip(".")
        if n:
            names |= {n, n.split(".")[0], n.split(".")[0] + ".local"}
    ts = cached("ts", 20, tailscale_status) or {}
    me = ts.get("self") or {}
    for n in (me.get("dns_name"), me.get("hostname")):
        n = (n or "").lower().rstrip(".")
        if n:
            names |= {n, n.split(".")[0]}
    names |= {h.strip().lower() for h in os.environ.get("BLACKFOX_ALLOWED_HOSTS", "").split(",") if h.strip()}
    return names, bool(me.get("dns_name"))


_names_cache = {"t": 0.0, "ttl": 0, "names": {"localhost"}}
_REJECTED_HOSTS = []                 # последние отвергнутые имена в Host — в /health и в вывод агента


def machine_names():
    """Имена с кэшем: Tailscale ответил — 300 с; не ответил (tailscaled ещё не готов после загрузки) — 20 с,
    иначе узел, заведённый по MagicDNS-имени, на 5 минут получал 421 и выглядел офлайн (ревью Э0)."""
    c, now = _names_cache, time.time()
    if now - c["t"] >= c["ttl"]:
        names, ts_ok = _machine_names()
        c.update(t=now, ttl=300 if ts_ok else 20, names=names)
    return c["names"]


def host_allowed(host_header, read_only=False):
    """Защита от DNS-rebinding: Host — IP-литерал, localhost, имя этой машины или её имя в тейлнете. Иначе 421.
    read_only — чтение без исполнения (телеметрия, здоровье, датчики): ещё и по первой метке имени — имя из DNS роутера
    (desktop-x.lan, .fritz.box, корпоративный суффикс), как у хаба до Э0. Исполнение по чужому имени идёт только по подписи."""
    h = (host_header or "").strip().lower()
    if not h:
        return True                       # без Host (HTTP/1.0, сырые клиенты) rebinding невозможен — браузер его шлёт всегда
    if h.startswith("["):
        h = h[1:].split("]")[0]
    elif h.count(":") == 1:
        h = h.split(":")[0]
    h = h.rstrip(".")
    try:
        ipaddress.ip_address(h.split("%")[0])
        return True
    except ValueError:
        pass
    if h == "localhost" or h.endswith(".localhost"):
        return True
    host = socket.gethostname().lower().rstrip(".")
    if h in (host, host.split(".")[0]):
        return True
    names = machine_names()                       # tailscale status — только для «чужих» имён, с кэшем
    if h in names:
        return True
    return read_only and h.split(".")[0] in {n.split(".")[0] for n in names if n != "localhost"}


class Handler(http.server.BaseHTTPRequestHandler):
    server_version = "BlackFoxAgent/" + VERSION
    protocol_version = "HTTP/1.1"   # keep-alive; all responses carry Content-Length
    timeout = 120                   # таймаут одного recv тела; строку запроса и заголовки ограничивает HEADER_S целиком

    def log_message(self, *a):
        pass

    def setup(self):
        super().setup()
        self.rfile.close()          # makefile держит ссылку на сокет; вместо него — чтение со сроком (C3)
        self._reader = _DeadlineReader(self.connection, self.timeout)
        self.rfile = io.BufferedReader(self._reader)
        self._pending, self._slot, self._counted = None, None, False
        if AGENT_SECRET and not _nonce_file["path"] and not _nonce_file.get("tried"):
            enable_nonce_store()    # агент внутри ядра (blackfox_core поднимает Handler сам, без main) — C5

    def _busy(self):
        self.close_connection = True
        try:
            self.connection.sendall(b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
        except OSError:
            pass

    def _first_byte(self):
        """Простаивающее соединение не занимает слот: ждём первый байт запроса не дольше FIRST_BYTE_S. -> bool.
        peek буфера, а не select(): данные keep-alive могли уже лежать в буфере, а select не берёт fd ≥1024 (C2)."""
        self._reader.arm(FIRST_BYTE_S)
        try:
            return bool(self.rfile.peek(1))
        except (OSError, ValueError):
            return False

    def _pick_slot(self, ip, hub):
        """-> занятый семафор или None (503). hub — подпись хаба доказана (HMAC) или адрес доверенный: ему запас."""
        if not (_is_private(ip) or (ALLOW_CIDRS and ip_in(ip, ALLOW_CIDRS))):
            # вне разрешённых сетей исполнения нет, а чтение телеметрии — как раньше, но из своего маленького пула
            return _OUTSIDE_SLOTS if _OUTSIDE_SLOTS.acquire(timeout=SLOT_WAIT_S) else None
        if _CONN_SLOTS.acquire(timeout=0 if hub else SLOT_WAIT_S):
            return _CONN_SLOTS
        return _HUB_SLOTS if hub and _HUB_SLOTS.acquire(timeout=SLOT_WAIT_S) else None

    def handle(self):
        # M6 + ревью Э0: соединение до конца заголовков — «ожидающее» (PendingGate, без слота, срок HEADER_S),
        # слот — на время одного запроса (_admit после заголовков); простаивающий keep-alive слота не держит
        ip = self.client_address[0]
        self.close_connection = True
        while True:
            self._pending = self._reader.pending = _PENDING.enter(ip)
            if self._pending is None:
                return                                  # сверх предела ожидающих — закрываем сразу (C2)
            try:
                if not self._first_byte():
                    return
                self._reader.arm(HEADER_S)              # строка запроса и заголовки — за HEADER_S целиком (C3)
                self.handle_one_request()               # parse_request -> _admit: из ожидающих в слот
            finally:
                self._leave_pending()
                self._release_slot()
                try:
                    self._reader.arm(None)
                except OSError:
                    pass
            if self.close_connection:
                return

    def parse_request(self):
        if not super().parse_request():
            return False
        self._reader.arm(None)                          # заголовки прочитаны: тело — с обычным таймаутом
        return self._admit()

    def _leave_pending(self):
        if self._pending is not None:
            _PENDING.leave(self._pending)
            self._pending = self._reader.pending = None

    def _release_slot(self):
        if self._slot is not None:
            self._slot.release()
            self._slot = None
        if self._counted:
            self._counted = False
            ip = self.client_address[0]
            with _slot_lock:
                if _per_ip.get(ip, 0) <= 1:
                    _per_ip.pop(ip, None)
                else:
                    _per_ip[ip] -= 1

    def _proof(self):
        """-> подпись хаба доказана HMAC уже по заголовкам: это GET (тела нет; nonce расходуется, _authorized его не
        перепроверяет). POST доказывается только после чтения тела — до него precheck подделывается без секрета."""
        self._presigned = False
        if not AGENT_SECRET or not self.headers.get("X-BF-Sig") or self.command != "GET":
            return False
        ok, _ = verify_signature(AGENT_SECRET, "GET", urllib.parse.urlparse(self.path).path, b"", self.headers)
        if ok:
            self._presigned = True
            _mark_trusted(self.client_address[0])
        return ok

    def _admit(self):
        """После заголовков (C3): доказанный HMAC запрос или доверенный адрес — с запасом HUB_RESERVE и без лимита на
        адрес; остальные (и POST с непроверенной ещё подписью) — общий пул, не больше SLOT_PER_IP с адреса. -> bool."""
        ip = self.client_address[0]
        proven = self._proof()
        self._leave_pending()
        trusted = proven or _is_trusted(ip)
        with _slot_lock:
            n = _per_ip.get(ip, 0)
            over = not trusted and n >= SLOT_PER_IP
            if not over:
                _per_ip[ip] = n + 1
        if over:
            self._busy()
            return False
        self._counted = True
        self._slot = self._pick_slot(ip, trusted)
        if self._slot is None:
            self._busy()
            return False
        return True

    def _json(self, data, code=200, close=False):
        body = json.dumps(data, ensure_ascii=False, default=str).encode("utf-8")
        self.send_response(code)
        self.send_header("Content-Type", "application/json; charset=utf-8")
        self.send_header("Content-Length", str(len(body)))
        self.send_header("Cache-Control", "no-store")     # CORS не отдаём: браузерным страницам агент не отвечает (H2)
        if close:                                         # тело не прочитано — соединение не переиспользовать
            self.send_header("Connection", "close")
            self.close_connection = True
        self.end_headers()
        self.wfile.write(body)

    def _host_ok(self):
        """Защита от DNS-rebinding. Ревью Э0: подписанный секретом кластера запрос — не страница браузера (подпись
        она не подделает), его Host не проверяется: хаб может звать узел именем, которого агент не знает."""
        path = urllib.parse.urlparse(self.path).path
        if getattr(self, "_presigned", False):
            return True          # подпись чтения уже проверена в _proof (её nonce больше не примут)
        host = self.headers.get("Host")
        if host_allowed(host, read_only=self.command == "GET" and path in READ_ONLY_PATHS):
            return True
        if AGENT_SECRET and self.command == "POST" and path in POST_PATHS and self.headers.get("X-BF-Sig"):
            return True          # подпись по телу проверят _pre_body_auth и _authorized: без верной запрос всё равно отвергнут
        name = str(host or "")[:120]
        if name not in [x[0] for x in _REJECTED_HOSTS]:
            print("[!] Host «%s» отвергнут (DNS-rebinding?): если это имя узла, задайте его в BLACKFOX_ALLOWED_HOSTS" % name, file=sys.stderr)
        _REJECTED_HOSTS[:] = [x for x in _REJECTED_HOSTS if x[0] != name][-4:] + [(name, time.strftime("%Y-%m-%dT%H:%M:%S"))]
        self._json({"error": "misdirected request", "reason": "неизвестное имя в Host (защита от DNS-rebinding): %s — "
                    "задайте адрес узла IP-адресом или добавьте имя в BLACKFOX_ALLOWED_HOSTS" % name}, 421, close=True)
        return False

    def _enrolled(self):
        """Есть секрет кластера (или тестовый режим на loopback): только тогда агент исполняет и пишет (H9)."""
        return bool(AGENT_SECRET) or insecure_test_mode(self.server)

    def _peer_trusted(self):
        """Собеседник уже доказал, что он хаб, иным путём (mTLS контура). У открытого порта — нет."""
        return False

    def _net_ok(self):
        ip = self.client_address[0]
        if _is_private(ip) or (ALLOW_CIDRS and ip_in(ip, ALLOW_CIDRS)):
            return True
        self._deny = f"адрес {ip} вне разрешённых сетей"
        return False

    def _authorized(self, body=b""):
        """Control endpoints: IP allowlist first, then signature / token / private-network."""
        if not self._net_ok():
            return False
        if AGENT_SECRET:
            if getattr(self, "_presigned", False):        # подпись чтения уже проверена в _host_ok
                return True
            ok, why = verify_signature(AGENT_SECRET, self.command, urllib.parse.urlparse(self.path).path, body, self.headers)
            if ok:
                _mark_trusted(self.client_address[0])
            else:
                self._deny = why
            return ok
        if AGENT_TOKEN:
            ok = hmac.compare_digest(self.headers.get("X-BF-Token") or "", AGENT_TOKEN)
            if not ok:
                self._deny = "неверный токен"
            return ok
        return True

    def _forbidden(self, close=False):
        return self._json({"error": "forbidden", "reason": getattr(self, "_deny", "")}, 403, close=close)

    def _get_allowed(self, path):
        """Чтение (sysinfo, загрузки, список действий, замер скорости). С секретом — по подписи; /actions с loopback —
        без неё (проверка живости local_agent.ps1 и самим агентом при перезапуске). Без секрета — как раньше:
        приватные сети (H9, согласованное отступление: телеметрия свежего кластера без секрета не пропадает)."""
        if self._peer_trusted():
            return True
        if path == "/actions" and ip_in(self.client_address[0], [ipaddress.ip_network("127.0.0.0/8"), ipaddress.ip_network("::1/128")]):
            return True
        return self._authorized()

    def do_GET(self):
        if not self._host_ok():
            return
        parsed = urllib.parse.urlparse(self.path)
        if parsed.path in ("/", "/telemetry"):
            return self._json(telemetry.get())
        if parsed.path == "/health":
            return self._json({"ok": True, "version": VERSION, "build": BUILD, "enrolled": bool(AGENT_SECRET),
                               "rejected_hosts": [{"host": h, "at": t} for h, t in _REJECTED_HOSTS]})
        if parsed.path == "/sensors":
            return self._json(sensors.get() if sensors else {"available": False, "error": "сборщик датчиков не запущен"})
        if parsed.path in SIGNED_GET_PATHS and not self._get_allowed(parsed.path):
            return self._forbidden()
        if parsed.path == "/sysinfo":
            q = urllib.parse.parse_qs(parsed.query)
            return self._json(sysinfo(light=bool(q.get("light"))))
        if parsed.path == "/downloads":
            return self._json({"downloads": downloads.list()})
        if parsed.path == "/actions":
            return self._json({"actions": ACTIONS, "build": BUILD, "version": VERSION})
        if parsed.path == "/speedtest":
            q = urllib.parse.parse_qs(parsed.query)
            try:
                n = min(50_000_000, max(1000, int((q.get("bytes") or ["1000000"])[0])))
            except ValueError:
                return self._json({"error": "bytes — число"}, 400)
            self.send_response(200)
            self.send_header("Content-Type", "application/octet-stream")
            self.send_header("Content-Length", str(n))
            self.send_header("Cache-Control", "no-store")
            self.end_headers()
            chunk = os.urandom(65536)
            sent = 0
            while sent < n:
                piece = chunk[: min(len(chunk), n - sent)]
                self.wfile.write(piece)
                sent += len(piece)
            return
        self._json({"error": "not found"}, 404)

    def _pre_body_auth(self):
        """M6: всё, что можно проверить без тела, — до его чтения. При отказе ответ уже отправлен. -> bool."""
        if not self._enrolled():
            # H9 fail-closed: без секрета кластера агент ничего не исполняет и не пишет
            self._json({"error": "not_enrolled", "reason": "у узла нет секрета кластера — исполнение выключено"}, 403, close=True)
            return False
        if insecure_test_mode(self.server) and not AGENT_SECRET and self.headers.get("Origin"):
            self._deny = "тестовый режим без секрета не принимает запросы браузерных страниц"
            self._forbidden(close=True)
            return False
        if self._peer_trusted() or not AGENT_SECRET:
            return True
        if not self._net_ok():
            self._forbidden(close=True)
            return False
        ok, why = precheck_signature(self.headers)
        if not ok:
            self._deny = why
            self._forbidden(close=True)
            return False
        return True

    def do_POST(self):
        if not self._host_ok():
            return
        path = urllib.parse.urlparse(self.path).path
        if path not in POST_PATHS:
            return self._json({"error": "not found"}, 404, close=True)
        if self.headers.get("Transfer-Encoding"):
            return self._json({"error": "нужен Content-Length (chunked не принимается)"}, 411, close=True)
        try:
            n = int(self.headers.get("Content-Length", 0) or 0)
            if n < 0:
                raise ValueError
        except ValueError:
            return self._json({"error": "некорректный Content-Length"}, 400, close=True)
        if not self._pre_body_auth():
            return
        if path == "/upload":
            # тело — мусор для замера скорости, в подпись не входит: хаб подписывает /upload с пустым телом
            if AGENT_SECRET and not self._peer_trusted() and not self._authorized(b""):
                return self._forbidden(close=True)
            if n > UPLOAD_MAX_BODY:
                return self._json({"error": "слишком большое тело", "max": UPLOAD_MAX_BODY}, 413, close=True)
            remaining = n
            while remaining > 0:
                chunk = self.rfile.read(min(65536, remaining))
                if not chunk:
                    break
                remaining -= len(chunk)
            return self._json({"received": n - remaining})
        if n > EXEC_MAX_BODY:
            return self._json({"error": "слишком большое тело", "max": EXEC_MAX_BODY}, 413, close=True)
        if not self._peer_trusted():
            # precheck_signature — только формат и окно времени: с поддельной подписью тело «по байту в 100 с» держало
            # бы слот (и запас хаба) вечно; настоящий хаб шлёт ≤1 МБ быстро
            self._reader.arm(HEADER_S + n / BODY_MIN_RATE)
        raw = self.rfile.read(n) if n else b""
        self._reader.arm(None)
        if not self._authorized(raw):                     # HMAC по телу (и nonce фиксируется) — после чтения
            return self._forbidden()
        try:
            body = json.loads(raw.decode("utf-8") or "{}") if raw else {}
            if not isinstance(body, dict):
                raise ValueError
        except Exception:
            body = {}
        if path == "/exec":
            return self._json(run_action(str(body.get("action") or ""), body.get("args") or {}, peer=self.client_address[0]))
        if path == "/download":
            job = downloads.start(body.get("source", ""), body.get("dest_subdir", ""))
            return self._json(job, 400 if job.get("error") else 200)
        if path == "/download/cancel":
            return self._json({"ok": downloads.cancel(str(body.get("id") or ""))})


# ---------------------------------------------------------------------------
# Внутренний контур (docs/SHIELD.md): порт узла с mTLS 1.3, принимает только
# клиента с сертификатом «hub» от ЦС кластера. Отдаёт те же пути агента и
# проксирует локальный LLM-сервер: /llm/<порт>/v1/... -> http://127.0.0.1:<порт>/v1/...
# Так LM Studio/Ollama могут слушать только 127.0.0.1 и не светиться в тейлнете.
# ---------------------------------------------------------------------------
LLM_PROXY_PORTS = {1234, 1235, 8000, 8080, 11434} | {int(p) for p in re.findall(r"\d{2,5}", os.environ.get("BLACKFOX_LLM_PORTS", ""))}


class ShieldAgentHandler(Handler):
    def handle(self):
        # Ревью Э0 (C0+C1): личность — сразу после рукопожатия, до слота: сертификат узла (даже отозванного) слотов
        # не занимает. Хабу — свой пул SHIELD_THREADS без лимита на адрес: параллельные запросы к LLM через /llm/<порт>
        # не упираются в SLOT_PER_IP, а открытый порт агента этот пул не душит
        if not self._hub_peer():
            return
        _mark_trusted(self.client_address[0])           # адрес хаба — вне общего предела ожидающих (PendingGate)
        if not _SHIELD_SLOTS.acquire(timeout=SLOT_WAIT_S):
            return self._busy()
        try:
            http.server.BaseHTTPRequestHandler.handle(self)
        finally:
            _SHIELD_SLOTS.release()

    def _admit(self):
        return True             # слот уже взят в handle: собеседник — хаб

    def _hub_peer(self):
        import shield
        return shield.peer_identity(self.connection) == shield.HUB_IDENTITY

    def _host_ok(self):
        return True             # собеседник проверен сертификатом хаба: страница браузера (DNS-rebinding) его не предъявит

    def _peer_trusted(self):
        # do_GET/do_POST контура пускают только сертификат хаба: чтение и замер скорости — без HMAC, как раньше;
        # /exec, /download и /sysinfo по-прежнему требуют подписи
        return True

    def _get_allowed(self, path):
        if path == "/sysinfo":
            return self._authorized()
        return True

    def _llm_proxy(self):
        m = re.match(r"^/llm/(\d{2,5})(/.*)$", self.path)
        if not m or int(m.group(1)) not in LLM_PROXY_PORTS:
            return self._json({"error": "порт LLM не разрешён"}, 403)
        port, rest = int(m.group(1)), m.group(2)
        n = int(self.headers.get("Content-Length", 0) or 0)
        body = self.rfile.read(n) if n else None
        fwd = {k: v for k, v in self.headers.items()
               if k.lower() not in ("host", "connection", "content-length", "transfer-encoding", "accept-encoding")}
        conn = http.client.HTTPConnection("127.0.0.1", port, timeout=600)
        try:
            conn.request(self.command, rest, body=body, headers=fwd)
            r = conn.getresponse()
        except OSError as e:
            conn.close()
            return self._json({"error": "LLM-сервер узла недоступен: %s" % e}, 502)
        try:
            # поток (SSE) отдаём по мере поступления, кадрируя chunked — длина заранее неизвестна
            self.send_response(r.status)
            for k, v in r.getheaders():
                if k.lower() not in ("transfer-encoding", "connection", "content-length"):
                    self.send_header(k, v)
            self.send_header("Transfer-Encoding", "chunked")
            self.end_headers()
            while True:
                chunk = r.read1(65536) if hasattr(r, "read1") else r.read(65536)
                if not chunk:
                    break
                self.wfile.write(b"%x\r\n%s\r\n" % (len(chunk), chunk))
                self.wfile.flush()
            self.wfile.write(b"0\r\n\r\n")
        finally:
            conn.close()

    def do_GET(self):
        if not self._hub_peer():
            return self._json({"error": "контур: нужен сертификат хаба"}, 403)
        if self.path.startswith("/llm/"):
            return self._llm_proxy()
        return super().do_GET()

    def do_POST(self):
        if not self._hub_peer():
            return self._json({"error": "контур: нужен сертификат хаба"}, 403)
        if self.path.startswith("/llm/"):
            return self._llm_proxy()
        return super().do_POST()


def start_shield(data_dir, port, bind="0.0.0.0"):
    """Запускает порт контура, если у узла есть сертификат (<data>/shield). -> server | None."""
    import shield
    creds = shield.NodeCreds(data_dir)
    if not creds.present():
        return None

    class AgentShieldServer(shield.ShieldServer):
        def finish_request(self, request, client_address):
            # C2: до конца рукопожатия соединение «ожидающее» — не больше PENDING_PER_IP с адреса и PENDING_TOTAL всего;
            # C3: сигнатура и TLS-рукопожатие — за FIRST_BYTE_S + HEADER_S целиком, а не по 10 с на каждый recv.
            # Срок — таймаутами самого сокета (shutdown из чужого потока сокет, уже отданный wrap_socket, не достаёт)
            ip, gate = client_address[0], _SHIELD_PENDING
            key = gate.enter(ip)
            if key is None:
                return                                   # сокет закроет shutdown_request
            try:
                tls = self.handshake(request, time.monotonic() + FIRST_BYTE_S + HEADER_S,
                                     lambda: gate.evicted(key), PENDING_POLL_S)
            finally:
                gate.leave(key)
            if tls is not None:
                try:
                    return super(shield.ShieldServer, self).finish_request(tls, client_address)
                finally:
                    tls.close()                          # shutdown_request закрывает исходный сокет, уже отсоединённый

    # C0: только сертификат хаба; узлы (в том числе отозванные) рвутся сразу после рукопожатия, до HTTP
    srv = AgentShieldServer((bind, int(port)), ShieldAgentHandler, creds.server_ctx(),
                            accept_peer=lambda ident, der: ident == shield.HUB_IDENTITY)
    threading.Thread(target=srv.serve_forever, daemon=True, name="agent-shield").start()
    return srv


def main():
    global AGENT_TOKEN, AGENT_SECRET, ALLOW_CIDRS, telemetry, sensors, _PORT, _SECRET_FROM_ENV
    args = [a for a in sys.argv[1:]]
    if "--enable-mac-telemetry" in args or "--disable-mac-telemetry" in args:
        try:
            configure_mac_telemetry(enable="--enable-mac-telemetry" in args)
        except (RuntimeError, OSError, subprocess.CalledProcessError) as e:
            print("Настройка телеметрии не выполнена: " + str(e), file=sys.stderr)
            return 1
        print("Расширенная телеметрия Mac: " + ("включена" if "--enable-mac-telemetry" in args else "права отозваны"))
        return 0
    port = 8766
    if args and args[0].isdigit():
        port = int(args.pop(0))

    def opt(name):
        if name in args:
            i = args.index(name)
            return args[i + 1] if i + 1 < len(args) else ""
        return ""

    AGENT_TOKEN = opt("--token")
    AGENT_SECRET = opt("--secret") or os.environ.get("BLACKFOX_SECRET", "")
    _SECRET_FROM_ENV = not opt("--secret") and bool(AGENT_SECRET)
    os.environ.pop("BLACKFOX_SECRET", None)      # H8: shell и llama-server секрет не наследуют
    ALLOW_CIDRS = parse_cidrs([c for c in opt("--allow").split(",") if c.strip()])
    bind = opt("--bind") or "0.0.0.0"
    no_tel = opt("--telemetry") == "none" or "--no-telemetry" in args or bool(os.environ.get("BLACKFOX_NO_TELEMETRY"))
    no_sens = no_tel or "--no-sensors" in args or bool(os.environ.get("BLACKFOX_NO_SENSORS"))
    telemetry = Telemetry(start=not no_tel)
    sensors = Sensors(start=not no_sens)
    raise_nofile_limit()                  # ревью Э0 (C2): macOS — 256 дескрипторов по умолчанию
    shield_dir = opt("--shield")          # папка с shield/{ca.crt,node.crt,node.key} (выдаёт хаб при спаривании)
    if AGENT_SECRET:                      # ревью Э0 (C5): принятые nonce переживают перезапуск агента (*.log — вне git)
        enable_nonce_store(port, shield_dir or _AGENT_DIR)
    if shield_dir:
        ssrv = start_shield(shield_dir, int(opt("--shield-port") or 8768), bind)
        if ssrv is None:
            raise RuntimeError("Shield credentials are missing; refusing unprotected agent startup")
        _SERVERS.append(ssrv)
        print("[*] Контур: " + ("mTLS на порту %s; открытый агент — только 127.0.0.1" % (opt("--shield-port") or 8768) if ssrv
                                else "сертификата нет — контур не запущен"))
        if ssrv:
            bind = "127.0.0.1"
    srv = http.server.ThreadingHTTPServer((bind, port), Handler)
    srv.daemon_threads = True
    _SERVERS.append(srv)
    _PORT = port
    mode = "подпись HMAC" if AGENT_SECRET else ("ТЕСТОВЫЙ режим без секрета (только loopback)" if insecure_test_mode(srv)
                                                else "секрета нет — исполнение выключено, доступно только чтение")
    print(f"[*] BlackFox node agent v{VERSION} on {bind}:{port}  ({SYSTEM}, psutil={'yes' if psutil else 'no'}, lms={'yes' if lms_path() else 'no'})")
    print(f"[*] Защита управления: {mode}" + (f"; дополнительные сети: {[str(c) for c in ALLOW_CIDRS]}" if ALLOW_CIDRS else ""))
    print(f"[*] models dir: {MODELS_DIR}")
    try:
        srv.serve_forever()
    except KeyboardInterrupt:
        pass


if __name__ == "__main__":
    sys.exit(main())
else:
    no_tel = bool(os.environ.get("BLACKFOX_NO_TELEMETRY"))
    no_sens = no_tel or bool(os.environ.get("BLACKFOX_NO_SENSORS"))
    telemetry = Telemetry(start=not no_tel)
    sensors = Sensors(start=not no_sens)
