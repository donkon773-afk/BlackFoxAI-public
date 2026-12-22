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
import contextlib
import sqlite3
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
import queue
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
import zipfile

import uuid
from pathlib import Path

# Вывод всегда в UTF-8: при перенаправлении в файл или в консоли с cp866/cp1252
# кириллица в сообщениях иначе роняла сервер (UnicodeEncodeError) ещё до запуска.
for _stream in (sys.stdout, sys.stderr):
    try:
        _stream.reconfigure(encoding="utf-8", errors="replace")
    except Exception:
        pass


VERSION = "2.4"
AGENT_FILE = os.path.abspath(__file__) if "__file__" in globals() else os.path.abspath(sys.argv[0])

# R6 (аудит 12.11): откат обновления, которое не может запуститься. self_update пишет отметку рядом с файлом
# агента; каждый запуск увеличивает в ней счётчик, а UPDATE_HEALTHY_S секунд нормальной работы её снимают.
# Если новая сборка падает при старте и надзиратель (systemd, launchd, планировщик) перезапускает её по кругу,
# на UPDATE_MAX_BOOTS+1-м запуске прежний файл из .bak возвращается на место и запускается вместо неё.
# Проверка стоит сразу после импортов stdlib: сюда доходит любая сборка, прошедшая compile() в self_update.
def _update_mark():
    """Путь отметки — от текущего AGENT_FILE (тесты подменяют его копией агента)."""
    return AGENT_FILE + ".update.json"


UPDATE_MAX_BOOTS = 3
UPDATE_HEALTHY_S = 90


def _update_note(msg):
    line = "[%s] %s" % (time.strftime("%Y-%m-%d %H:%M:%S"), msg)
    print("[!] " + msg, file=sys.stderr, flush=True)
    try:
        with open(AGENT_FILE + ".update.log", "a", encoding="utf-8") as f:
            f.write(line + "\n")
    except OSError:
        pass


def _update_guard_boot():
    try:
        with open(_update_mark(), encoding="utf-8") as f:
            st = json.load(f)
        if not isinstance(st, dict):
            raise ValueError("mark")
    except FileNotFoundError:
        return
    except Exception:
        try:
            os.remove(_update_mark())
        except OSError:
            pass
        return
    boots = int(st.get("boots") or 0) + 1
    backup = str(st.get("backup") or AGENT_FILE + ".bak")
    if boots <= UPDATE_MAX_BOOTS:
        st["boots"] = boots
        try:
            with open(_update_mark(), "w", encoding="utf-8") as f:
                json.dump(st, f)
        except OSError:
            pass
        return
    try:
        os.remove(_update_mark())
    except OSError:
        pass
    if not os.path.isfile(backup):
        _update_note("обновление %s не запустилось %d раз, а копии %s нет — откат невозможен" % (st.get("build"), boots - 1, backup))
        return
    try:
        shutil.copy2(backup, AGENT_FILE)
    except OSError as e:
        _update_note("откат обновления не удался: %s" % e)
        return
    _update_note("обновление %s не запустилось %d раз подряд — возвращена прежняя версия из %s" % (st.get("build"), boots - 1, os.path.basename(backup)))
    try:
        os.execv(sys.executable, [sys.executable, AGENT_FILE] + sys.argv[1:])
    except OSError:
        sys.exit(3)                                    # надзиратель запустит восстановленный файл


def _update_guard_ok():
    """Новая сборка проработала UPDATE_HEALTHY_S секунд — отметка снимается, обновление считается принятым."""
    try:
        os.remove(_update_mark())
    except OSError:
        pass


if __name__ == "__main__":
    _update_guard_boot()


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
#   * Windows perf counters (PDH, in-process) — effective core frequency (same math as Task Manager)
#   * WMI Win32_* — base clock, configured RAM frequency (cached, one long-lived PowerShell)
#   * Linux /sys/class/hwmon + RAPL, macOS ioreg/sysctl
# Anything the hardware does not expose is reported as null with a reason,
# and values we compute rather than measure are marked estimated.
# ---------------------------------------------------------------------------

SENSOR_INTERVAL = 5.0          # опрос датчиков, пока на них кто-то смотрит
SENSOR_IDLE_INTERVAL = 15.0    # без зрителей — реже; меньше 30 с, после которых web/power.js считает данные устаревшими
SENSOR_VIEW_S = 30.0           # столько после последнего обращения зритель считается присутствующим
SENSOR_SLOW_INTERVAL = 60.0    # WMI: модель CPU, модули ОЗУ, батарея, появился ли LibreHardwareMonitor
SENSOR_RETRY_MAX = 600.0       # предел паузы после повторных сбоев WMI (каждый перезапуск PowerShell — около 2 CPU-с)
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

# Один долгоживущий PowerShell вместо процесса на каждый опрос: сам запуск пустого PowerShell стоит около 2 CPU-с, а
# запрос в готовом — 15–30 мс. Поэтому процесс не закрывается и между редкими опросами (около 75 МБ памяти). Команды
# построчно в stdin: full — всё, live — только меняющееся; ответ — одна строка JSON. Конец stdin (агент завершился)
# завершает и процесс. Win32_Processor — только нужные поля: без списка он около секунды считает LoadPercentage.
PS_WORKER = r"""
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
"""
PS_LIVE_KEYS = ("lhm_ns", "lhm", "acpi_temps")


class PsWorker:
    """Долгоживущий PowerShell для WMI. ask() запускает его при необходимости; сбой или таймаут — процесс снят, ответ None."""

    def __init__(self, script=PS_WORKER):
        self.script = script
        self.proc = None
        self.lines = None
        self.error = ""

    def _start(self):
        si = subprocess.STARTUPINFO()
        si.dwFlags |= subprocess.STARTF_USESHOWWINDOW
        si.wShowWindow = 0
        flags = getattr(subprocess, "CREATE_NO_WINDOW", 0) | getattr(subprocess, "BELOW_NORMAL_PRIORITY_CLASS", 0)
        self.proc = subprocess.Popen(["powershell", "-NoProfile", "-NonInteractive", "-Command", self.script],
                                     stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
                                     text=True, encoding="utf-8", errors="replace", bufsize=1, creationflags=flags, startupinfo=si)
        self.lines = queue.Queue()
        threading.Thread(target=self._pump, args=(self.proc.stdout, self.lines), daemon=True).start()

    @staticmethod
    def _pump(stream, lines):
        try:
            with stream:
                for line in stream:
                    lines.put(line)
        except (OSError, ValueError):
            pass
        lines.put(None)

    def ask(self, command, timeout):
        self.error = ""
        try:
            if self.proc is None or self.proc.poll() is not None:
                self.close()
                self._start()
            self.proc.stdin.write(command + "\n")
            self.proc.stdin.flush()
            deadline = time.monotonic() + timeout
            while True:
                line = self.lines.get(timeout=max(0.05, deadline - time.monotonic()))
                if line is None:
                    raise OSError("процесс завершился без ответа")
                line = line.strip().lstrip("﻿")
                if line:
                    data = json.loads(line)
                    if isinstance(data, dict):
                        return data
                    raise ValueError("ответ не объект")
        except queue.Empty:
            self.error = "powershell не ответил за %d с" % timeout
        except ValueError as e:
            self.error = ("разбор ответа powershell: %s" % e)[:200]
        except OSError as e:
            self.error = ("powershell: %s" % e)[:200]
        self.close()
        return None

    def close(self):
        proc, self.proc = self.proc, None
        if proc is None:
            return
        try:
            proc.stdin.close()               # конец stdin — штатное завершение
        except (OSError, ValueError):
            pass
        try:
            proc.wait(timeout=2)
        except subprocess.TimeoutExpired:
            proc.kill()
            try:
                proc.wait(timeout=2)
            except subprocess.TimeoutExpired:
                pass


class PdhQuery:
    """Постоянный запрос счётчиков производительности Windows (PDH): без отдельного процесса, доли миллисекунды.
    Скорости PDH считает с прошлого collect(), поэтому первый набор после открытия значений не даёт."""
    FMT = 0x00000200 | 0x00008000            # PDH_FMT_DOUBLE | PDH_FMT_NOCAP100: в бусте больше 100 %
    MORE_DATA = 0x800007D2

    def __init__(self):
        self.pdh = self.query = None
        self.counters = []

    def open(self, paths):
        """-> True: счётчики добавлены и сделан первый сбор."""
        from ctypes import wintypes
        pdh = ctypes.WinDLL("pdh")
        handle, dword = ctypes.c_void_p, wintypes.DWORD
        pdh.PdhOpenQueryW.argtypes = [wintypes.LPCWSTR, ctypes.c_size_t, ctypes.POINTER(handle)]
        pdh.PdhAddEnglishCounterW.argtypes = [handle, wintypes.LPCWSTR, ctypes.c_size_t, ctypes.POINTER(handle)]
        pdh.PdhCollectQueryData.argtypes = [handle]
        pdh.PdhCloseQuery.argtypes = [handle]
        pdh.PdhGetFormattedCounterArrayW.argtypes = [handle, dword, ctypes.POINTER(dword), ctypes.POINTER(dword), handle]
        for fn in ("PdhOpenQueryW", "PdhAddEnglishCounterW", "PdhCollectQueryData", "PdhCloseQuery", "PdhGetFormattedCounterArrayW"):
            getattr(pdh, fn).restype = dword

        class Value(ctypes.Structure):
            _fields_ = [("status", dword), ("value", ctypes.c_double)]

        class Item(ctypes.Structure):
            _fields_ = [("name", wintypes.LPWSTR), ("v", Value)]

        query, counters = handle(), []
        if pdh.PdhOpenQueryW(None, 0, ctypes.byref(query)):
            return False
        for path in paths:
            counter = handle()
            if pdh.PdhAddEnglishCounterW(query, path, 0, ctypes.byref(counter)):
                pdh.PdhCloseQuery(query)
                return False
            counters.append(counter)
        if pdh.PdhCollectQueryData(query):
            pdh.PdhCloseQuery(query)
            return False
        self.pdh, self.query, self.counters, self.dword, self.item = pdh, query, counters, dword, Item
        return True

    def close(self):
        if self.query is not None:
            self.pdh.PdhCloseQuery(self.query)
        self.query, self.counters = None, []

    def collect(self):
        if self.pdh.PdhCollectQueryData(self.query):
            raise OSError("PdhCollectQueryData")

    def values(self, index):
        """[(имя экземпляра, значение)] счётчика номер index после collect()."""
        counter = self.counters[index]
        size, count = self.dword(0), self.dword(0)
        rc = self.pdh.PdhGetFormattedCounterArrayW(counter, self.FMT, ctypes.byref(size), ctypes.byref(count), None)
        if rc != self.MORE_DATA:
            raise OSError("PdhGetFormattedCounterArrayW %#x" % rc)
        buf = ctypes.create_string_buffer(size.value)
        rc = self.pdh.PdhGetFormattedCounterArrayW(counter, self.FMT, ctypes.byref(size), ctypes.byref(count), buf)
        if rc:
            raise OSError("PdhGetFormattedCounterArrayW %#x" % rc)
        return [(it.name, it.v.value) for it in ctypes.cast(buf, ctypes.POINTER(self.item))[:count.value]
                if it.v.status <= 1]             # 0 — PDH_CSTATUS_VALID_DATA, 1 — PDH_CSTATUS_NEW_DATA


class CpuPerf:
    """«% Processor Performance» по ядрам через PDH (то же, что Get-Counter, но доли миллисекунды и без процесса).
    Значение — среднее с прошлого чтения, поэтому первое чтение ждёт MIN_GAP."""
    COUNTER = r"\Processor Information(*)\% Processor Performance"
    MIN_GAP = 1.0

    def __init__(self):
        self.query = None
        self.at = 0.0
        self.last = {}

    def _open(self):
        query = PdhQuery()
        if not query.open([self.COUNTER]):
            return False
        self.query = query
        self.at = time.monotonic()
        return True

    def close(self):
        if self.query is not None:
            self.query.close()
        self.query = None

    def read(self):
        """-> {"cpu_perf_pct": …, "cores": [{"id": "0,0", "perf": …}]}; {} — счётчика нет."""
        try:
            if self.query is None and not self._open():
                return {}
            gap = time.monotonic() - self.at
            if gap < self.MIN_GAP:
                if self.last:
                    return copy.deepcopy(self.last)
                time.sleep(self.MIN_GAP - gap)
            self.query.collect()
            self.at = time.monotonic()
            out, cores = {}, []
            for name, value in self.query.values(0):
                if name == "_Total":
                    out["cpu_perf_pct"] = round(value, 1)
                elif re.match(r"^\d+,\d+$", name):
                    cores.append({"id": name, "perf": round(value, 1)})
            if cores:
                out["cores"] = cores
            self.last = out
            return copy.deepcopy(out)
        except Exception:                    # счётчики сломаны или перезапущены — открываем заново в следующий раз
            self.close()
            self.last = {}
            return {}


def battery_percent():
    """Заряд батареи в процентах (GetSystemPowerStatus) или None."""
    class Status(ctypes.Structure):
        _fields_ = [("ac", ctypes.c_ubyte), ("flag", ctypes.c_ubyte), ("percent", ctypes.c_ubyte), ("saver", ctypes.c_ubyte),
                    ("left", ctypes.c_ulong), ("full", ctypes.c_ulong)]
    st = Status()
    if not ctypes.windll.kernel32.GetSystemPowerStatus(ctypes.byref(st)) or st.percent > 100:
        return None
    return int(st.percent)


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
        self._wake = threading.Event()
        self._view_at = float("-inf")
        self._win_lock = threading.Lock()
        self._worker = PsWorker()
        self._perf = CpuPerf()
        self._slow, self._slow_due, self._live, self._fails = {}, float("-inf"), False, 0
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
            interval = SENSOR_INTERVAL if self.watched() else SENSOR_IDLE_INTERVAL
            self._wake.wait(max(1.0, interval - (time.time() - t0)))
            self._wake.clear()

    def watched(self):
        return time.monotonic() - self._view_at <= SENSOR_VIEW_S

    def viewed(self):
        """Датчики кто-то читает (интерфейс, хаб): опрос чаще, а после простоя — сразу."""
        if not self.watched():
            self._wake.set()
        self._view_at = time.monotonic()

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
        with self._win_lock:
            self._read_wmi()
            raw = dict(self._slow)
            if raw.get("battery"):
                pct = battery_percent()
                if pct is not None:
                    raw["battery"] = [dict(raw["battery"][0], charge=pct)] + raw["battery"][1:]
            raw.update(self._perf.read())
            return raw

    def _read_wmi(self):
        """self._slow: постоянное из WMI — раз в SENSOR_SLOW_INTERVAL; LibreHardwareMonitor и ACPI, если есть, — каждый опрос."""
        now = time.monotonic()
        full = now >= self._slow_due
        if not full and not self._live:
            return
        data = self._worker.ask("full" if full else "live", 25 if full else 15)
        for k in PS_LIVE_KEYS:                   # прежние показания за свежие не выдаём
            self._slow.pop(k, None)
        if data is None:
            self.last_error = self._worker.error
            self._slow_due = now + min(SENSOR_RETRY_MAX, SENSOR_SLOW_INTERVAL * 2 ** self._fails)
            self._fails, self._live = self._fails + 1, False
            return
        self.last_error, self._fails = "", 0
        if full:
            self._slow, self._slow_due = {}, now + SENSOR_SLOW_INTERVAL
        self._slow.update(data)
        self._live = bool(self._slow.get("lhm") or any(isinstance(t, (int, float)) and 20 <= t <= 110 for t in self._slow.get("acpi_temps") or []))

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


class DiskIO:
    """Чтение и запись всех физических дисков машины, МБ/с, и занятость самого загруженного диска.
    Именно всей машины: подкачку весов через mmap в счётчиках процесса сервера модели не видно.
    sample() -> None, пока мерить не с чем сравнивать или система счётчиков не даёт."""

    def __init__(self):
        self.query = None
        self.prev = None

    def sample(self):
        try:
            if IS_WIN:
                return self._windows()
            if SYSTEM == "Linux":
                return self._rates(*self._linux_totals())
            if SYSTEM == "Darwin":
                return self._rates(*self._mac_totals())
        except Exception:
            if self.query is not None:
                self.query.close()
            self.query = self.prev = None
        return None

    def _windows(self):
        if self.query is None:
            query = PdhQuery()
            if query.open([r"\PhysicalDisk(*)\Disk Read Bytes/sec", r"\PhysicalDisk(*)\Disk Write Bytes/sec",
                           r"\PhysicalDisk(*)\% Idle Time"]):
                self.query = query
            return None
        self.query.collect()
        read, write = (dict(self.query.values(i)).get("_Total", 0.0) for i in (0, 1))
        idle = [value for name, value in self.query.values(2) if name != "_Total"]
        return self._result(read, write, 100 - min(idle) if idle else None)

    def _linux_totals(self):
        """-> (прочитано байт, записано байт, {диск: мс занятости}) с загрузки системы."""
        whole = {d for d in os.listdir("/sys/block") if not d.startswith(("loop", "ram", "zram", "dm-", "md", "sr"))}
        read = write = 0
        busy = {}
        with open("/proc/diskstats") as f:
            for line in f:
                p = line.split()
                if len(p) > 12 and p[2] in whole:
                    read += int(p[5]) * 512
                    write += int(p[9]) * 512
                    busy[p[2]] = int(p[12])
        return read, write, busy

    def _mac_totals(self):
        rc, out, _ = _run(["ioreg", "-r", "-c", "IOBlockStorageDriver", "-w0"], timeout=4)
        if rc != 0:
            raise OSError("ioreg")
        total = lambda what: sum(int(x) for x in re.findall(r'"Bytes \(%s\)"=(\d+)' % what, out))
        return total("Read"), total("Write"), {}

    def _rates(self, read, write, busy):
        now, prev = time.monotonic(), self.prev
        self.prev = (now, read, write, busy)
        if not prev or now - prev[0] < 0.2:
            return None
        gap = now - prev[0]
        shares = [(busy[d] - prev[3][d]) / (gap * 10) for d in busy if d in prev[3]]
        return self._result((read - prev[1]) / gap, (write - prev[2]) / gap, max(shares) if shares else None)

    @staticmethod
    def _result(read, write, busy):
        return {"read_mb_s": round(max(0.0, read) / 1024 ** 2, 1), "write_mb_s": round(max(0.0, write) / 1024 ** 2, 1),
                "busy_percent": None if busy is None else round(max(0.0, min(100.0, busy)), 1)}


_SDR_LOCK = threading.Lock()
_SDR_CACHE = None
_SDR_AT = -float('inf')


def parse_sdr_usb(text):
    """Только известные USB-приёмники. Не запускает драйвер и не открывает устройство."""
    rows, seen = [], set()
    for line in text.splitlines():
        if '&MI_' in line.upper():
            continue  # Интерфейс составного USB-устройства не является вторым SDR.
        match = re.search(r'(?:VID_|\b)(0bda|1d50|1df7)(?:&PID_|:)([0-9a-f]{4})', line, re.I)
        if not match:
            continue
        vid, pid = (v.lower() for v in match.groups())
        family = ('RTL-SDR' if vid == '0bda' and pid in ('2832', '2838') else
                  'HackRF' if (vid, pid) == ('1d50', '6089') else
                  'Airspy' if (vid, pid) == ('1d50', '60a1') else
                  'SDRplay' if vid == '1df7' else '')
        if not family:
            continue
        identity = line.strip()
        if identity in seen:
            continue
        seen.add(identity)
        # sysfs: VID:PID|путь|серийный номер; PnP: USB\VID_...\серийный номер.
        serial = identity.split('|')[-1] if '|' in identity else identity.rsplit('\\', 1)[-1] if '\\' in identity else ''
        if not re.fullmatch(r'[A-Za-z0-9_-]{1,64}', serial):
            serial = ''
        rows.append(dict(id=hashlib.sha256(identity.encode()).hexdigest()[:24], family=family,
                         vid=vid, pid=pid, serial=serial))
    return rows


def discover_sdr():
    """Один дорогой опрос PnP за 30 с, включая неудачный. Старые агенты поля sdr не имеют."""
    global _SDR_CACHE, _SDR_AT
    with _SDR_LOCK:
        now = time.monotonic()
        if _SDR_CACHE is not None and now - _SDR_AT < 30:
            return json.loads(json.dumps(_SDR_CACHE))
        _SDR_AT = now
        try:
            if os.name == 'nt':
                script = "[Console]::OutputEncoding=[Text.Encoding]::UTF8; Get-CimInstance Win32_PnPEntity -Filter \"PNPDeviceID LIKE 'USB%'\" | Where-Object Status -eq 'OK' | Select-Object -ExpandProperty PNPDeviceID"
                result = subprocess.run(['powershell.exe', '-NoProfile', '-NonInteractive', '-Command', script],
                    capture_output=True, timeout=12, shell=False, creationflags=getattr(subprocess, 'CREATE_NO_WINDOW', 0))
                if result.returncode:
                    raise OSError('PnP')
                raw = result.stdout.decode('utf-8', 'replace')
            elif sys.platform.startswith('linux'):
                raw = ''
                usb = Path('/sys/bus/usb/devices')
                if usb.is_dir():
                    for path in sorted(usb.iterdir()):
                        try:
                            vid = (path / 'idVendor').read_text().strip()
                            pid = (path / 'idProduct').read_text().strip()
                            serial = (path / 'serial').read_text().strip() if (path / 'serial').exists() else ''
                            raw += '%s:%s|%s|%s\n' % (vid, pid, path.name, serial)
                        except OSError:
                            continue
                else:
                    result = subprocess.run(['lsusb'], capture_output=True, timeout=5, shell=False)
                    if result.returncode:
                        raise OSError('USB')
                    raw = result.stdout.decode('utf-8', 'replace')
            else:
                raise OSError('USB')
            _SDR_CACHE = dict(known=True, receivers=parse_sdr_usb(raw), note='')
        except (OSError, subprocess.SubprocessError):
            _SDR_CACHE = dict(known=False, receivers=[], note='Не удалось опросить USB-приёмники')
        return json.loads(json.dumps(_SDR_CACHE))


class Telemetry:
    """Background sampler; .get() returns the latest sample."""

    def __init__(self, start=True):
        self.lock = threading.Lock()
        self.cpu = CpuSampler()
        self.disk = DiskIO()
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
                "cpu": cpu, "ram": ram, "gpus": gpus, "disk_io": self.disk.sample(),
                "sensors": sensors.get() if sensors else {}, "sdr": discover_sdr(), "ts": time.time()}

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


_ARCH_CACHE = {}


def _gguf_arch(path):
    """general.architecture из заголовка GGUF ('' — не прочиталась). Заголовок разбирается один раз на версию файла."""
    try:
        st = path.stat()
        key = (str(path), st.st_size, int(st.st_mtime))
        if key not in _ARCH_CACHE:
            try:
                _ARCH_CACHE[key] = str(gguf_metadata(path).get("general.architecture") or "")[:60]
            except ValueError:
                _ARCH_CACHE[key] = ""
        return _ARCH_CACHE[key]
    except OSError:
        return ""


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
                    if f.lower().endswith(".gguf"):
                        items[-1]["arch"] = _gguf_arch(p)
                except Exception:
                    pass
            if len(items) >= max_items:
                return items
    items.sort(key=lambda x: -x["mtime"])
    return items


def sysinfo(light=False):
    if sensors:
        sensors.viewed()
    tel = telemetry.get() if telemetry else {}
    info = {
        "version": VERSION, "hostname": socket.gethostname(), "platform": f"{SYSTEM} {platform.release()} ({platform.machine()})",
        "os_detail": platform.platform(), "user": os.environ.get("USERNAME") or os.environ.get("USER") or "",
        "python": platform.python_version(), "cpu": {"name": cpu_brand(), "cores": os.cpu_count()},
        "ram": tel.get("ram") or sample_ram(), "gpus": tel.get("gpus") or sample_gpus(),
        "uptime_s": _uptime(), "ts": time.time(), "sensors": sensors.get() if sensors else {}, "sdr": discover_sdr(),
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


def _literal_loopback(host):
    try:
        return ipaddress.ip_address(host or "").is_loopback
    except ValueError:
        return False


def check_download_url(url, from_url=None):
    """NS3-1: адрес загрузки после разрешения имени не ведёт на служебные адреса: loopback, link-local (169.254/16 —
    метаданные облака, fe80::/10), unspecified, multicast. Частные сети (LAN, Tailscale 100.64/10) разрешены — узлы
    качают модели с хаба и друг с друга. Loopback допустим, только если он записан числом в самой команде
    (свой файловый сервер на этой машине), а при перенаправлении (from_url) — если и исходный адрес был таким же:
    имя, разрешившееся в 127.0.0.1, и перенаправление с чужого хоста на loopback отклоняются. ValueError — отказ."""
    parts = urllib.parse.urlsplit(url or "")
    host = parts.hostname or ""
    if parts.scheme not in ("http", "https") or not host:
        raise ValueError("нужен адрес http:// или https://")
    loop_ok = _literal_loopback(host) and (from_url is None or _literal_loopback(urllib.parse.urlsplit(from_url).hostname))
    try:
        infos = socket.getaddrinfo(host, parts.port or (443 if parts.scheme == "https" else 80), type=socket.SOCK_STREAM)
    except (OSError, UnicodeError):
        raise ValueError("адрес загрузки не найден: %s" % host)
    for info in infos:
        ip = ipaddress.ip_address(info[4][0].split("%")[0])
        ip = getattr(ip, "ipv4_mapped", None) or ip
        if ip.is_link_local or ip.is_unspecified or ip.is_multicast or (ip.is_loopback and not loop_ok):
            raise ValueError("загрузка с адреса %s (%s) запрещена: служебный адрес" % (host, ip))


class _DownloadRedirects(urllib.request.HTTPRedirectHandler):
    """NS3-1: перенаправление проходит ту же проверку адреса, что и исходная ссылка."""
    def redirect_request(self, req, fp, code, msg, headers, newurl):
        check_download_url(newurl, from_url=req.full_url)
        return super().redirect_request(req, fp, code, msg, headers, newurl)


DOWNLOAD_SPACE_STEP = 64 * 1024 * 1024     # NS6-4: шаг проверки свободного места, когда сервер не сообщил размер
_SELF_UPDATE_LOCK = threading.Lock()       # NS6-5: одно самообновление за раз — файлы .new и .bak общие


HF_REPO_RE = re.compile(r"^[A-Za-z0-9_][\w.\-]*/[A-Za-z0-9_][\w.\-]*(@[\w\-][\w.\-]*)?$")


class Downloads:
    def __init__(self):
        self.lock = threading.Lock()
        self.jobs = {}

    def list(self):
        with self.lock:
            return [self._pub(j) for j in sorted(self.jobs.values(), key=lambda j: -j["started"])][:30]

    def _pub(self, j):
        return {k: v for k, v in j.items() if k not in ("proc", "cancel")} | {"log": j["log"][-12:]}

    def start(self, source, dest_subdir="", sha256="", engine_install=False):
        source = (source or "").strip()
        if not source:
            return {"error": "empty source"}
        if source.startswith("engine:") != engine_install:
            return {"error": "движки ставит только действие engine_install"}
        sha256 = str(sha256 or "").strip().lower()
        if sha256 and not re.fullmatch(r"[0-9a-f]{64}", sha256):
            return {"error": "sha256: 64 шестнадцатеричных знака или пусто"}
        # проверка до запуска потока: обход пути отвергается сразу ответом, а не ошибкой задачи
        try:
            if engine_install:
                if source[7:] not in ENGINES:
                    raise ValueError("неизвестный движок")
                with self.lock:
                    if any(j["source"] == source and j["status"] in ("queued", "running") for j in self.jobs.values()):
                        raise ValueError("этот движок уже устанавливается")
            elif source.startswith("url:") or source.startswith(("http://", "https://")):
                safe_model_dest(source[4:].strip() if source.startswith("url:") else source, dest_subdir)
            elif source.startswith("ollama:"):
                if not OLLAMA_NAME_RE.match(source[7:]):
                    raise ValueError("недопустимое имя модели Ollama")
            elif source.startswith("hf:"):
                if not HF_REPO_RE.match(source[3:]):
                    raise ValueError("ожидается hf:автор/репозиторий[@ветка]")
            elif not lms_arg_ok(source[4:] if source.startswith("lms:") else source):
                raise ValueError("имя модели для lms не может быть пустым или начинаться с '-'")
        except ValueError as e:
            return {"error": str(e)}
        jid = uuid.uuid4().hex[:8]
        job = {"id": jid, "source": source, "status": "queued", "progress": None, "speed_mbps": None, "done_bytes": 0,
               "total_bytes": None, "started": time.time(), "finished": None, "error": "", "log": [], "dest": "", "cancel": threading.Event(), "proc": None,
               "sha256": sha256}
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
            if src.startswith("engine:"):
                install_engine(job, src[7:])
            elif src.startswith("lms:"):
                self._lms_get(job, src[4:].strip())
            elif src.startswith("ollama:"):
                self._ollama_pull(job, src[7:].strip())
            elif src.startswith("hf:"):
                self._hf_repo(job, src[3:].strip())
            elif src.startswith("url:"):
                self._url(job, src[4:].strip(), dest_subdir, job.get("sha256", ""))
            elif src.startswith("http://") or src.startswith("https://"):
                self._url(job, src, dest_subdir, job.get("sha256", ""))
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

    def _ollama_pull(self, job, name):
        job["dest"] = "Ollama"
        with _ollama_open("/api/pull", {"model": name, "stream": True}, timeout=600) as resp:
            last_t, last_b = time.time(), 0
            for line in resp:
                if job["cancel"].is_set():
                    return                          # обрыв соединения останавливает pull; повторный запуск докачивает
                try:
                    row = json.loads(line)
                except ValueError:
                    continue
                if row.get("error"):
                    raise RuntimeError(row["error"])
                status = str(row.get("status") or "")
                if status and (not job["log"] or job["log"][-1] != status):
                    job["log"] = job["log"][-40:] + [status]
                total, done = row.get("total"), row.get("completed") or 0
                if total:
                    job["total_bytes"], job["done_bytes"] = total, done
                    job["progress"] = round(done / total * 100, 1)
                    now = time.time()
                    if now - last_t >= 1:
                        job["speed_mbps"] = round(max(0, done - last_b) * 8 / (now - last_t) / 1e6, 1)
                        last_t, last_b = now, done
            if not job["log"] or job["log"][-1] != "success":
                raise RuntimeError("Ollama не подтвердила загрузку")

    def _hf_repo(self, job, spec):
        """Весь репозиторий Hugging Face (нужен моделям-каталогам, например EXL3): файлы корня по одному через _url."""
        repo, _, rev = spec.partition("@")
        rev = rev or "main"
        quoted = urllib.parse.quote(rev, safe="")
        req = urllib.request.Request("https://huggingface.co/api/models/%s/revision/%s" % (repo, quoted),
                                     headers={"User-Agent": "BlackFoxAgent"})
        with urllib.request.urlopen(req, timeout=30) as resp:
            siblings = json.loads(resp.read(8 * 1024 * 1024)).get("siblings") or []
        names = [s.get("rfilename") or "" for s in siblings]
        names = [n for n in names if n and "/" not in n and not n.startswith(".")]
        if not names or len(names) > 200:
            raise RuntimeError("в репозитории нет файлов в корне или их больше 200")
        author, model = repo.split("/")
        subdir = "%s/%s" % (author, model if rev == "main" else "%s-%s" % (model, rev))
        for i, name in enumerate(names):
            if job["cancel"].is_set():
                return
            job["log"] = job["log"][-40:] + ["файл %d из %d: %s" % (i + 1, len(names), name)]
            job["done_bytes"], job["total_bytes"], job["progress"] = 0, None, None
            self._url(job, "https://huggingface.co/%s/resolve/%s/%s" % (repo, quoted, urllib.parse.quote(name)), subdir)
            if job["status"] != "running":
                return

    def _url(self, job, url, dest_subdir, sha256=""):
        """Загрузка по ссылке (R2, аудит 12.11). Под финальным именем файл появляется только целиком:
        размер сверяется с Content-Length / Content-Range, при заданном sha256 — и хэш. Оборванная загрузка
        оставляет .part, и повторный запуск с той же ссылкой докачивает его запросом Range. Перед записью
        проверяется свободное место."""
        dest = safe_model_dest(url, dest_subdir)
        base = MODELS_DIR.resolve()
        dest.parent.mkdir(parents=True, exist_ok=True)
        dest = safe_model_dest(url, dest_subdir)          # повторно: каталоги созданы, ссылки в цепочке проверяются по факту
        part = dest.with_name(dest.name + ".part")
        src_note = dest.with_name(dest.name + ".part.src")    # ссылка, с которой качался .part: чужой хвост не докачиваем
        for p in (part, src_note):
            if _is_link(p):
                raise ValueError(f"в пути загрузки ссылка (symlink/junction): {p}")
        have = 0
        if part.exists():
            try:
                same = src_note.read_text(encoding="utf-8").strip() == url
            except OSError:
                same = False
            if same:
                have = part.stat().st_size
            else:
                part.unlink()                             # хвост другой загрузки (обычный файл — проверено выше)
        job["dest"] = str(dest)
        headers = {"User-Agent": "BlackFoxAgent/" + VERSION}
        if have:
            headers["Range"] = "bytes=%d-" % have
        req = urllib.request.Request(url, headers=headers)
        digest = hashlib.sha256() if sha256 else None
        check_download_url(url)                               # NS3-1: до запроса и на каждом перенаправлении
        no_space = ""
        with urllib.request.build_opener(_DownloadRedirects()).open(req, timeout=30) as r:
            crange = r.headers.get("Content-Range") or ""
            resumed = bool(have) and getattr(r, "status", 200) == 206 and crange.startswith("bytes %d-" % have)
            length = r.headers.get("Content-Length")
            body_len = int(length) if length and length.isdigit() else None
            if resumed:
                tail = crange.rsplit("/", 1)[-1]
                total = int(tail) if tail.isdigit() else (have + body_len if body_len is not None else None)
                job["log"].append("докачка с %d байт" % have)
            else:
                if have:
                    job["log"].append("сервер не поддерживает докачку — загрузка заново")
                    part.unlink()
                have = 0
                total = body_len
            job["total_bytes"] = total
            if total is not None:
                need = total - have
                free = shutil.disk_usage(dest.parent).free
                if need > free:
                    raise ValueError("мало места на диске: нужно %.1f ГБ, свободно %.1f ГБ" % (need / 1e9, free / 1e9))
            else:
                job["log"].append("сервер не сообщил размер — целостность проверяется " + ("по sha256" if digest else "только по обрыву соединения"))
            if digest and have:
                with open(part, "rb") as f:
                    for chunk in iter(lambda: f.read(1024 * 1024), b""):
                        digest.update(chunk)
            src_note.write_text(url, encoding="utf-8")
            if resumed:
                fd = os.open(part, os.O_WRONLY | os.O_APPEND | getattr(os, "O_BINARY", 0) | getattr(os, "O_NOFOLLOW", 0))
            else:
                # .part — с O_EXCL: если после проверки кто-то подложил файл или ссылку, отказ, а не запись по ней
                fd = os.open(part, os.O_WRONLY | os.O_CREAT | os.O_EXCL | getattr(os, "O_BINARY", 0), 0o644)
            with os.fdopen(fd, "wb") as f:
                t0 = time.time()
                last = t0
                done = have
                last_b = done
                next_check = done
                while True:
                    chunk = r.read(1024 * 256)
                    if not chunk:
                        break
                    if total is None and done >= next_check:
                        # NS6-4: размер неизвестен — место сверяется по ходу, раз в DOWNLOAD_SPACE_STEP байт
                        next_check = done + DOWNLOAD_SPACE_STEP
                        free = shutil.disk_usage(dest.parent).free
                        if free < DOWNLOAD_SPACE_STEP:
                            no_space = ("мало места на диске: сервер не сообщил размер, получено %.1f ГБ, свободно %.2f ГБ — "
                                        "загрузка остановлена, файл удалён" % (done / 1e9, free / 1e9))
                            break
                    f.write(chunk)
                    if digest:
                        digest.update(chunk)
                    done += len(chunk)
                    job["done_bytes"] = done
                    now = time.time()
                    if now - last >= 1.0:
                        job["speed_mbps"] = round((done - last_b) * 8 / (now - last) / 1e6, 1)
                        last, last_b = now, done
                    if total:
                        job["progress"] = round(done / total * 100, 1)
                    if job["cancel"].is_set():
                        break
                f.flush()
                os.fsync(f.fileno())
        if no_space:
            part.unlink()
            src_note.unlink(missing_ok=True)
            raise ValueError(no_space)
        if job["cancel"].is_set():
            for p in (part, src_note):
                try:
                    p.unlink()
                except Exception:
                    pass
            return
        if total is not None and done != total:
            raise ValueError("загрузка оборвалась: получено %d из %d байт; .part сохранён — повторный запуск с той же ссылкой докачает" % (done, total))
        if digest and digest.hexdigest() != sha256:
            part.unlink()
            src_note.unlink(missing_ok=True)
            raise ValueError("контрольная сумма не совпала (%s…) — файл удалён" % digest.hexdigest()[:12])
        if _is_link(dest) or not _inside(dest.parent.resolve(), base):
            part.unlink()
            raise ValueError("путь загрузки изменился во время скачивания — файл не сохранён")
        os.replace(part, dest)
        src_note.unlink(missing_ok=True)
        job["log"].append(f"saved to {dest}" + (" (sha256 сверен)" if digest else ""))


downloads = Downloads()
telemetry = None  # set in main() / by the hub
sensors = None    # deep sensor sampler, started alongside telemetry


# ---------------------------------------------------------------------------
# Whitelisted management actions
# ---------------------------------------------------------------------------

ACTIONS = {
    "net_speed": "Одноразовый TCP-тест с хабом: до 15 секунд, до 16 МиБ в каждую сторону",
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
    "keep_awake": "Не давать узлу засыпать: args {mode: 'status'|'on'|'off', hours?: 0.1..168}. macOS — caffeinate, Linux — systemd-inhibit, Windows — SetThreadExecutionState; держится, пока жив агент, и включается заново при его запуске",
    "engines": "Движки инференса на узле: какие найдены и какие параметры принимают",
    "engine_options": "Все параметры движка из его справки: args {engine}",
    "engine_install": "Установить движок из зашитого списка (версия и sha256 фиксированы): args {engine}",
    "ollama_status": "Ollama: служба, модели на диске и в памяти",
    "ollama_show": "Ollama: сведения о модели: args {model}",
    "ollama_load": "Ollama: загрузить модель в память: args {model, ctx?, gpu_layers?, keep_alive?}",
    "ollama_unload": "Ollama: выгрузить модель: args {model}",
    "ollama_delete": "Ollama: удалить модель с диска: args {model}",
    "download": "Скачать модель: args {source: 'lms:<имя|hf-репозиторий[@квант]>' | 'ollama:<имя>' | 'hf:<автор/репозиторий[@ветка]>' | 'url:https://…', dest_subdir?, sha256?}. По ссылке: докачка .part, сверка размера и sha256",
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
    "enroll_v2": "Перевести узел на свои ключи: args {shield, code, ca_pin}. Только командой хаба, подписанной общим секретом",
    "finalize_v2": "Завершить перевод: узел перестаёт принимать общий секрет. Только командой, подписанной ключом узла",
    "toolbox_run": "Пакет «Инструменты»: выполнить инструмент на узле: args {tool, args, files, role}. Запуск — отдельным "
                   "процессом (hub_toolbox.runner); нужна папка hub_toolbox рядом с агентом",
    "toolbox_catalog": "Пакет «Инструменты»: каталог инструментов, доступных роли на этом узле: args {role}",
}

SHELL_MAX_OUTPUT = 60000


def _spawn_self(target=None, python=None):
    """Новый процесс агента с теми же аргументами, отвязанный от текущего. python — другой интерпретатор
    (перевод на контур со сменой Python на приватную среду)."""
    target = target or AGENT_FILE
    argv = [python or sys.executable, target] + sys.argv[1:]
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
            _update_guard_ok()                        # откат делается здесь; отметка запуска больше не нужна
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


def self_update(url, sha256, peer_ip=None, files=None):
    """Скачать агент с хаба, проверить хэш и синтаксис, заменить свой файл (с копией .bak) и перезапуститься.
    files — необязательные дополнительные файлы обновления от хаба: {"имя": {"url", "sha256"}} (напр. hub_toolbox.zip);
    скачиваются и проверяются до замены агента и записываются рядом с ним.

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
            if hashlib.sha256(f.read()).hexdigest() == sha256 and BUILD == sha256[:12]:
                # агент уже этой сборки, но рядом может не быть файлов релиза (shield.py у узла, поставленного без него:
                # перевод на контур падал с «No module named 'shield'») — их доставляем без перезапуска
                try:
                    put = _install_missing_release_files(files, peer_ip)
                except (OSError, ValueError) as e:
                    return {"ok": False, "error": "агент этой сборки уже стоит, но файлы обновления не записаны: %s" % e}
                return {"ok": True, "output": {"from": BUILD, "to": sha256[:12], "unchanged": True, "files": put,
                                               "restart": "эта сборка уже установлена" + ("; доставлено: " + ", ".join(put) if put else "")}}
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
    try:
        extra = _release_extra_files(files, peer_ip)
    except ValueError as e:
        return {"ok": False, "error": str(e)}
    if extra:
        try:
            _install_release_files(extra)
        except (OSError, ValueError) as e:
            return {"ok": False, "error": "не удалось записать файлы обновления: %s" % e}
    return _install_agent(data, text, got)


def _install_agent(data, text, got):
    """Заменить файл агента проверенным содержимым (с копией .bak) и перезапуститься; общий конец обоих путей обновления."""
    me = AGENT_FILE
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
    try:                                              # R6: отметка для отката, если новая сборка не сможет запуститься
        with open(_update_mark(), "w", encoding="utf-8") as f:
            json.dump({"backup": backup, "boots": 0, "build": got[:12], "from": BUILD, "at": time.time()}, f)
    except OSError:
        pass
    threading.Thread(target=_restart_after_update, args=(got[:12], backup, me), daemon=False).start()
    return {"ok": True, "output": {"from": BUILD, "to": got[:12], "restart": "агент перезапускается; при сбое вернётся прежняя версия"}}


# ---------------------------------------------------------------------------
# Bastion Э5 (ADR L5): подписанные релизы. Открытый ключ релиза закрепляется на узле при установке
# (release_pub.json рядом с агентом); хаб удалённо заменить его не может. С закреплённым ключом узел применяет
# только обновление, манифест которого подписан этим ключом, и только с номером выше уже применённого.
# Хэш из команды хаба больше не решает ничего: файлы сверяются с подписанным манифестом.
# ---------------------------------------------------------------------------
RELEASE_PUB = {}                  # {"n": int, "e": 65537} — пусто, пока ключ релиза не закреплён (узел старого образца)
TOOLBOX_BUNDLE = "hub_toolbox.zip"  # архив пакета «Инструменты» в релизе/обновлении; распаковывается в папку рядом с агентом
RELEASE_FILES = ("node_agent.py", "shield.py", TOOLBOX_BUNDLE)
_RSA_SHA256_PREFIX = bytes.fromhex("3031300d060960864801650304020105000420")


def rsa_pkcs1_verify(n, data, sig, e=65537):
    """Подпись RSASSA-PKCS1-v1_5 / SHA-256 верна (копия release_sign.rsa_pkcs1_verify: агент — один файл)."""
    if e != 65537 or not isinstance(n, int) or n.bit_length() < 2048:
        return False
    k = (n.bit_length() + 7) // 8
    if not isinstance(sig, (bytes, bytearray)) or len(sig) != k:
        return False
    num = int.from_bytes(sig, "big")
    if num >= n:
        return False
    digest = hashlib.sha256(data).digest()
    pad = k - 3 - len(_RSA_SHA256_PREFIX) - len(digest)
    if pad < 8:
        return False
    expected = b"\x00\x01" + b"\xff" * pad + b"\x00" + _RSA_SHA256_PREFIX + digest
    return hmac.compare_digest(pow(num, e, n).to_bytes(k, "big"), expected)


def release_pub_load(path=None):
    """Закреплённый ключ релиза из release_pub.json. -> True, если ключ есть."""
    path = path or os.path.join(_AGENT_DIR, "release_pub.json")
    RELEASE_PUB.clear()
    try:
        with open(path, encoding="utf-8-sig") as f:
            raw = json.load(f)
        n = int(str(raw["n"]), 16)
        if raw.get("e") == 65537 and n.bit_length() >= 2048:
            RELEASE_PUB.update(n=n, e=65537)
    except (OSError, ValueError, KeyError, TypeError):
        pass
    return bool(RELEASE_PUB)


def release_seq(path=None):
    """Номер последнего применённого релиза (запрет отката)."""
    try:
        with open(path or os.path.join(_AGENT_DIR, "release_seq"), encoding="ascii") as f:
            return int(f.read().strip() or 0)
    except (OSError, ValueError):
        return 0


def self_update_release(manifest, sig_hex, urls, peer_ip=None):
    """Обновление подписанным релизом. manifest — объект манифеста, sig_hex — подпись ключом релиза,
    urls — {имя файла: адрес} (хаб или зеркало: откуда брать файлы, неважно — они сверяются с манифестом)."""
    if not RELEASE_PUB:
        return {"ok": False, "error": "на узле не закреплён ключ релиза"}
    try:
        canon = json.dumps(manifest, sort_keys=True, separators=(",", ":"), ensure_ascii=False).encode("utf-8")
        sig = bytes.fromhex(str(sig_hex or ""))
    except (TypeError, ValueError):
        return {"ok": False, "error": "манифест или подпись заданы неверно"}
    if not isinstance(manifest, dict) or not rsa_pkcs1_verify(RELEASE_PUB["n"], canon, sig):
        return {"ok": False, "error": "подпись релиза не прошла проверку закреплённым ключом — обновление отменено"}
    try:
        seq = int(manifest.get("seq"))
        want = {str(f["name"]): str(f["sha256"]) for f in manifest.get("files") or []}
    except (TypeError, ValueError, KeyError):
        return {"ok": False, "error": "манифест релиза повреждён"}
    if manifest.get("v") != 1 or "node_agent.py" not in want or set(want) - set(RELEASE_FILES):
        return {"ok": False, "error": "манифест релиза: неизвестный формат или состав файлов"}
    if seq <= release_seq():
        return {"ok": False, "error": "откат релиза запрещён: №%d не новее применённого №%d" % (seq, release_seq())}
    me = AGENT_FILE
    if getattr(sys, "frozen", False) or os.path.abspath(sys.argv[0] or "") != me:
        return {"ok": False, "error": "агент встроен в приложение — он обновляется вместе с приложением"}
    got = {}
    for name, digest in want.items():
        url = str((urls or {}).get(name) or "")
        if not re.match(r"^https?://", url):
            return {"ok": False, "error": "нет адреса файла %s" % name}
        try:
            data = _fetch_update(url, peer_ip)
        except Exception as e:
            return {"ok": False, "error": "не удалось скачать %s: %s" % (name, e)}
        if hashlib.sha256(data).hexdigest() != digest:
            return {"ok": False, "error": "файл %s не совпал с подписанным манифестом — обновление отменено" % name}
        got[name] = data
    try:
        text = got["node_agent.py"].decode("utf-8")
        compile(text, "node_agent.py", "exec")
    except Exception as e:
        return {"ok": False, "error": "новая версия не компилируется: %s" % e}
    try:
        _install_release_files(got)                     # остальные файлы релиза — до замены самого агента
    except (OSError, ValueError) as e:
        return {"ok": False, "error": "не удалось записать файлы релиза: %s" % e}

    def applied():
        # номер релиза — только после удачной установки: сорванную замену того же релиза можно повторить
        with open(os.path.join(_AGENT_DIR, "release_seq"), "w", encoding="ascii") as f:
            f.write(str(seq))

    try:
        if hashlib.sha256(open(me, "rb").read()).hexdigest() == want["node_agent.py"]:
            applied()
            return {"ok": True, "output": {"release": seq, "unchanged": True, "restart": "файл агента уже этой сборки"}}
        res = _install_agent(got["node_agent.py"], text, want["node_agent.py"])
        if res.get("ok"):
            applied()
            res["output"]["release"] = seq
    except OSError as e:
        return {"ok": False, "error": "не удалось записать номер релиза: %s" % e}
    return res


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


def _llama_no_shell_check(exe, host, model, engine='llamacpp'):
    """M7/H6 при BLACKFOX_NO_SHELL: exe — только найденный find_llama_server(), host — 127.0.0.1, модель — в MODELS_DIR.
    Без NO_SHELL произвольные exe, host и model_path сохраняются (решение владельца 02.11). -> текст ошибки | ''."""
    found = find_llama_server() if engine == 'llamacpp' else find_engine(engine)
    norm = lambda p: os.path.normcase(os.path.realpath(p))
    if not found or norm(exe) != norm(found):
        return NO_SHELL_ERROR + ": llama-server — только найденный на узле (%s)" % (found or "не найден")
    if host != "127.0.0.1":
        return NO_SHELL_ERROR + ": llama-server слушает только 127.0.0.1"
    if not _inside(model.resolve(), MODELS_DIR.resolve()):
        return NO_SHELL_ERROR + ": модель — только из каталога моделей"
    return ""


# ---------------------------------------------------------------------------
# Движки инференса. Все, кроме Ollama и LM Studio (это службы со своим API), запускаются загрузчиком
# BlackFox отдельным процессом на 127.0.0.1. Флаги сверены по исходникам и документации движков 28.11.2026.
# Бинарники агент не скачивает: владелец ставит движок сам, агент только находит его.
# ---------------------------------------------------------------------------

_LLAMA_PARAMS = ('gpu_layers', 'disk_offload', 'cpu_experts', 'moe_cache_mib', 'threads', 'flash_attn', 'cache_type_k',
                 'cache_type_v', 'batch', 'ubatch', 'parallel', 'mlock', 'main_gpu', 'split_mode', 'tensor_split', 'seed',
                 'mmproj', 'draft_model', 'reasoning', 'cache_ram_mib')
# Архитектуры (general.architecture из заголовка GGUF), которые движок понимает. Сверено с исходниками 28.11.2026:
# ik_llama.cpp — таблица src/llama-arch.cpp (c9643ae), RustingStrata 1.4.2 — src/config.rs, QuestWend b007 — core/model.cpp.
# У llama.cpp список самый широкий, поэтому не перечисляется. Это подсказка интерфейсу, запуск она не запрещает.
_IK_ARCHS = '''arctic baichuan bailingmoe2 bailingmoe3 bert bitnet bitnet-25 bitnet-b1.58 bloom chatglm codeshell cohere2
cohere2_moe command-r dbrx deci deepseek2 deepseek4 deepseek41 dflash dflash-draft dots1 ernie4_5 ernie4_5-moe falcon
flint gemma gemma2 gemma3 gemma4 gemma4-assistant gemma4_mtp glm-dsa glm4 glm4moe glm5-next glm5next gpt-oss gpt2 gptj
gptneox granite granitemoe grok hunyuan-moe hy_v3 inkling2_loop internlm2 jais jina-bert-v2 k2-horizon laguna lfm2
lfm2moe lfm3 llama llama4 mamba maple mellum mimo2 minicpm minimax-m2 minimax-m3 mistral3 mistral4 mpt muse-glimmer
nanbeige nemotron_h nemotron_h_moe nomic-bert olmo openelm openpangu orion phi2 phi3 plamo qwen qwen2 qwen2moe qwen2vl
qwen3 qwen35 qwen35moe qwen3moe qwen3next qwen3vl qwen3vlmoe qwen4exp raon1 raon1nano refact ricursive seed_oss
sensenova_loop smollm3 spark2_5 stablelm starcoder starcoder2 step35 step5 t5 t5encoder xing4_0 xverse'''.split()
_STRATA_ARCHS = '''qwen3 qwen3moe qwen35 qwen35moe qwen3next qwen4exp flint sensenova_loop gemma4 deepseek41 glm5-next
hy_v4_flash kolibri1 gigachat4 inkling2 inkling2_loop raon1'''.split()
_QUESTWEND_ARCHS = 'qwen3 qwen3moe qwen35 qwen35moe qwen3next qwen4exp lfm2 lfm2moe inkling2 inkling2_loop'.split()

ENGINES = {
    'llamacpp': {'title': 'llama.cpp', 'formats': ['gguf'], 'bin': 'llama-server', 'dirs': 'llama*', 'params': _LLAMA_PARAMS,
                 'home': 'https://github.com/ggml-org/llama.cpp'},
    'ik_llama': {'title': 'ik_llama.cpp', 'formats': ['gguf'], 'bin': 'llama-server', 'dirs': 'ik*', 'params': _LLAMA_PARAMS, 'archs': _IK_ARCHS,
                 'home': 'https://github.com/ikawrakow/ik_llama.cpp'},
    'rustingstrata': {'title': 'RustingStrata', 'formats': ['gguf'], 'bin': 'rustingstrata', 'dirs': 'rustingstrata*',
                      'archs': _STRATA_ARCHS,
                      'params': ('threads', 'cache_type_k', 'cache_type_v', 'parallel', 'tensor_split', 'mmproj', 'draft_model',
                                 'mtp', 'draft_tokens', 'cache_ram_mib', 'vram_margin_mib', 'idle_ttl_s'),
                      'home': 'https://github.com/RustingStudio/RustingStrata'},
    'questwend': {'title': 'QuestWend', 'formats': ['gguf'], 'bin': 'qw-server', 'dirs': 'questwend*', 'archs': _QUESTWEND_ARCHS,
                  'params': ('mmproj', 'experts', 'mtp', 'draft_tokens', 'tensor_split', 'reasoning'),
                  'home': 'https://github.com/kishida/questwend'},
    'exllamav3': {'title': 'ExLlamaV3 (TabbyAPI)', 'formats': ['exl3'], 'bin': 'main.py', 'dirs': 'tabbyapi*', 'params': (),
                  'home': 'https://github.com/turboderp-org/exllamav3'},
}
CACHE_TYPES = ('', 'f16', 'f32', 'bf16', 'q8_0', 'q4_0', 'q4_1', 'q5_0', 'q5_1', 'iq4_nl', 'q8', 'q4', 'q2', 'turbo4', 'turbo3', 'turbo2')


def _runtimes_home():
    return Path(os.environ.get('LOCALAPPDATA') or (Path.home() / '.local' / 'share')) / 'BlackFox' / 'runtimes'


def find_engine(engine):
    """Путь к исполняемому файлу движка (у TabbyAPI — к main.py) или None.
    Порядок: BLACKFOX_ENGINE_<ID>, каталог BlackFox/runtimes, обычное место установщика, PATH."""
    if engine == 'llamacpp':
        return find_llama_server()
    spec = ENGINES.get(engine)
    if not spec:
        return None
    override = os.environ.get('BLACKFOX_ENGINE_' + engine.upper())
    if override and Path(override).is_file():
        return override
    name = spec['bin'] if spec['bin'].endswith('.py') else spec['bin'] + ('.exe' if IS_WIN else '')
    own = _runtimes_home()
    if own.is_dir():
        found = sorted((str(d / name) for d in own.glob(spec['dirs']) if (d / name).is_file()), reverse=True)
        if found:
            return found[0]
    if engine == 'rustingstrata' and IS_WIN and os.environ.get('LOCALAPPDATA'):
        p = Path(os.environ['LOCALAPPDATA']) / 'Programs' / 'RustingStrata' / name
        if p.is_file():
            return str(p)
    # llama-server из PATH — это обычный llama.cpp, а не ik_llama: форк берём только из своего каталога
    if engine in ('rustingstrata', 'questwend'):
        return shutil.which(spec['bin'])
    return None


def engines_status():
    out = []
    for eid, spec in ENGINES.items():
        path = find_engine(eid)
        out.append({'id': eid, 'title': spec['title'], 'formats': spec['formats'], 'params': list(spec['params']),
                    'home': spec['home'], 'path': path or '', 'found': bool(path), 'archs': list(spec.get('archs') or []),
                    'install': engine_install_plan(eid)})
    return out


# ---------------------------------------------------------------------------
# Установка движков по кнопке (решение владельца 28.11.2026). Скачивается только перечисленное здесь: официальный
# адрес, зафиксированная версия и sha256. Хаб и интерфейс называют лишь движок — адрес и команду подставить нельзя.
# Действие engine_install опасного класса: супер-админ с паролем, только по подписанной команде, не при NO_SHELL.
# ---------------------------------------------------------------------------
_ENGINE_PINS = {
    'llamacpp': {
        'win-x64': {'dir': 'llama-b13056-cuda', 'files': [
            ('https://github.com/ggml-org/llama.cpp/releases/download/b13056/llama-b13056-bin-win-cuda-13.5-x64.zip',
             'f9d68ac70fadcd7e03b9e2aad43d40c1137050e204683af09d655c94f102da23', 235317502, ''),
            ('https://github.com/ggml-org/llama.cpp/releases/download/b13056/cudart-llama-bin-win-cuda-13.5-x64.zip',
             'c2bf4cc202bfbaaa7a0b75f5082457c3811326947bb216059b72839d844e9cba', 426314199, ''),
        ]},
        'linux-x64': {'dir': 'llama-b11960-vulkan', 'files': [('https://github.com/ggml-org/llama.cpp/releases/download/b11960/llama-b11960-bin-ubuntu-vulkan-x64.tar.gz',
         '164199e978304bb32a8a6c24b8efa015528ddf286821596eab676c90b375feac', 35474467, '')]},
        'mac-arm64': {'dir': 'llama-b11960', 'files': [('https://github.com/ggml-org/llama.cpp/releases/download/b11960/llama-b11960-bin-macos-arm64.tar.gz',
         '58e5a5e1d7c2bf66cedd9c29e0323f3e570660a70a1e2156d32eed08f4cc1e3c', 16465074, '')]}},
    'rustingstrata': {
        'win-x64': {'dir': 'rustingstrata-1.7.0', 'files': [('https://github.com/RustingStudio/RustingStrata/releases/download/v1.7.0/rustingstrata-windows-x86_64.exe',
         'e01017513e1aaf0d28ba7989f477eb9327be36093b1f09374977c0a6d5a41da0', 29438976, 'rustingstrata.exe')]},
        'linux-x64': {'dir': 'rustingstrata-1.4.2', 'files': [('https://github.com/RustingStudio/RustingStrata/releases/download/v1.4.2/rustingstrata-linux-x86_64',
         'f729849296448a6b989e1727bad13191e91f4ff718be7d097afc5b6acfbb95a8', 24749024, 'rustingstrata')]}},
    'questwend': {
        'win-x64': {'cuda': {'dir': 'questwend-b007-cuda', 'files': [('https://github.com/kishida/questwend/releases/download/b007/questwend-win-cuda-x64-b007.zip',
         'a81adecad15842f3c1c9be9fea156f18a020cc3801c179b624bd8d0a66af34ea', 122905002, ''), ('https://github.com/kishida/questwend/releases/download/b007/cudart-win-x64-cu12.9.2.zip',
         '3b17a7efc1bd8aa331b061aa7689d941a82040b9ec6b6bef8047586839421127', 549515579, '')]},
                    'vulkan': {'dir': 'questwend-b007-vulkan', 'files': [('https://github.com/kishida/questwend/releases/download/b007/questwend-win-vulkan-x64-b007.zip',
         '08420d656a187f38199e0023242632f6cdabaed4310a5c69303ca9ca774dadd4', 14838899, '')]}},
        'linux-x64': {'cuda': {'dir': 'questwend-b007-cuda', 'files': [('https://github.com/kishida/questwend/releases/download/b007/questwend-linux-cuda-x64-b007.tar.gz',
         '466b8e80f586449a15271e2e07cd7f02e37e98d390089b71a90172d0671fbbaf', 248375812, '')]},
                      'vulkan': {'dir': 'questwend-b007-vulkan', 'files': [('https://github.com/kishida/questwend/releases/download/b007/questwend-linux-vulkan-x64-b007.tar.gz',
         'c5490528476b55dea6c7232e1b5a03019e8e1f88efab787ef2f5eb83fc605c79', 30568723, '')]}},
        'mac-arm64': {'dir': 'questwend-b007-metal', 'files': [('https://github.com/kishida/questwend/releases/download/b007/questwend-macos-metal-arm64-b007.tar.gz',
         '66670146008c9c6d40c0f6cdd1daca33ed5420874c5c481b021adaf19ae77200', 4731841, '')]}},
}
_CUDA_PINS = [
    ('cuda_nvcc/windows-x86_64/cuda_nvcc-windows-x86_64-12.9.86-archive.zip',
     '227b109663b5e57d2718bcabb24a4ba0d9d4e52d958e327dc476f7c28691be85', 126917884),
    ('cuda_cudart/windows-x86_64/cuda_cudart-windows-x86_64-12.9.79-archive.zip',
     '179e9c43b0735ffe67207b3da556eb5a0c50f3047961882b7657d3b822d34ef8', 3521238),
    ('libcublas/windows-x86_64/libcublas-windows-x86_64-12.9.1.4-archive.zip',
     'd534d98b0b453a98914dbf3adf47d7e84b55037abf02f87466439e1dcef581ed', 549755186),
    ('cuda_cccl/windows-x86_64/cuda_cccl-windows-x86_64-12.9.27-archive.zip',
     '17aaa7c6b8f94a417d8f3261780b7e34b9cbdfab7513bce86768623b06aa28b5', 3127658),
    ('cuda_nvtx/windows-x86_64/cuda_nvtx-windows-x86_64-12.9.79-archive.zip',
     'b9d506ce9ba056bf171b60e9dada06fb3d8bed5453a6399d0541960bf9b81659', 87029),
    ('cuda_nvml_dev/windows-x86_64/cuda_nvml_dev-windows-x86_64-12.9.79-archive.zip',
     '1894b70c5487a739c740929263fa3fbca80e53790647abc02b74eac024b97be8', 144955),
    ('cuda_profiler_api/windows-x86_64/cuda_profiler_api-windows-x86_64-12.9.79-archive.zip',
     'b05519f8ce4f02167bfc859358f62eb771d89ac2af3a6952a82317f2af4bc5bd', 20352),
]
_TABBY_COMMIT = '220bcaaa04cd3ac13a4fc06eff0e99016e5ecb38'
_IK_COMMIT = '839f8cdb82197dccf825dfb7f557a2a5dd496a2a'


def _platform_key():
    machine = platform.machine().lower()
    arm = machine in ('arm64', 'aarch64')
    if IS_WIN:
        return 'win-x64' if not arm else ''
    if sys.platform == 'darwin':
        return 'mac-arm64' if arm else ''
    return 'linux-x64' if not arm else ''


def _has_nvidia():
    return bool(shutil.which('nvidia-smi'))


def _msvc_tools():
    """Visual Studio Build Tools с C++ и CMake (нужны только для сборки ik_llama.cpp) -> путь установки или ''."""
    base = os.environ.get('ProgramFiles(x86)') or r'C:\Program Files (x86)'
    vswhere = Path(base) / 'Microsoft Visual Studio' / 'Installer' / 'vswhere.exe'
    if not vswhere.is_file():
        return ''
    try:
        out = subprocess.run([str(vswhere), '-all', '-products', '*', '-requires', 'Microsoft.VisualStudio.Component.VC.Tools.x86.x64',
                              '-property', 'installationPath'], capture_output=True, text=True, timeout=20).stdout
    except (OSError, subprocess.SubprocessError):
        return ''
    for line in out.splitlines():
        root = Path(line.strip())
        if (root / 'Common7/IDE/CommonExtensions/Microsoft/CMake/CMake/bin/cmake.exe').is_file() \
                and (root / 'VC/Auxiliary/Build/vcvars64.bat').is_file() \
                and root.parts and '2022' in str(root):            # CUDA 12.9 поддерживает MSVC 2022
            return str(root)
    return ''


def _engine_files(engine, plat):
    """Какие файлы нужны этому узлу -> (каталог, [файлы]) или (None, причина)."""
    spec = _ENGINE_PINS.get(engine, {}).get(plat)
    if not spec:
        return None, 'для этой системы готовой сборки нет'
    if engine == 'questwend' and plat != 'mac-arm64':
        kind = 'cuda' if _has_nvidia() else 'vulkan'
        return spec[kind]['dir'], spec[kind]['files']
    return spec['dir'], spec['files']


def engine_install_plan(engine):
    """Можно ли поставить движок на этот узел и что будет скачано. Ничего не меняет."""
    plat, out = _platform_key(), {'supported': False, 'reason': '', 'download_mb': 0, 'how': ''}
    if engine not in ENGINES or not plat:
        out['reason'] = 'эта система не поддерживается'
    elif engine == 'exllamav3':
        if plat == 'mac-arm64' or not _has_nvidia():
            out['reason'] = 'нужна видеокарта NVIDIA (Windows или Linux)'
        elif not shutil.which('git'):
            out['reason'] = 'нужен git'
        elif not (shutil.which('uv') or sys.version_info[:2] in ((3, 10), (3, 11), (3, 12), (3, 13))):
            out['reason'] = 'нужен uv или Python 3.10–3.13'
        else:
            out.update(supported=True, download_mb=3500, how='git clone TabbyAPI и пакеты Python (torch, ExLlamaV3) в отдельное окружение')
    elif engine == 'ik_llama':
        if plat != 'win-x64':
            out['reason'] = 'сборка из исходников настроена только для Windows'
        elif not _has_nvidia():
            out['reason'] = 'сборка настроена под видеокарту NVIDIA'
        elif not shutil.which('git'):
            out['reason'] = 'нужен git'
        elif not _msvc_tools():
            out['reason'] = 'нужны Visual Studio Build Tools 2022 с C++ и CMake'
        else:
            out.update(supported=True, download_mb=int(sum(f[2] for f in _CUDA_PINS) / 1e6) + 60,
                       how='сборка из исходников с CUDA, 15–40 минут')
    else:
        folder, files = _engine_files(engine, plat)
        if folder is None:
            out['reason'] = files
        else:
            out.update(supported=True, download_mb=int(sum(f[2] for f in files) / 1e6), how='готовая сборка с GitHub, sha256 сверяется')
    return out


def _fetch_pinned(job, url, sha256, size, dest):
    """Файл из зашитого списка: качается во временный, под своим именем появляется только после сверки sha256."""
    if dest.is_file() and _file_sha256(dest) == sha256:
        return
    part = dest.with_name(dest.name + '.part')
    digest, done, last = hashlib.sha256(), 0, time.time()
    req = urllib.request.Request(url, headers={'User-Agent': 'BlackFoxAgent/' + VERSION})
    with urllib.request.urlopen(req, timeout=60) as r, open(part, 'wb') as f:
        job['total_bytes'], mark = size, 0
        while True:
            if job['cancel'].is_set():
                raise RuntimeError('отменено')
            chunk = r.read(1 << 20)
            if not chunk:
                break
            f.write(chunk)
            digest.update(chunk)
            done += len(chunk)
            if done > size * 1.05 + 1024:
                raise RuntimeError('файл больше ожидаемого')
            if time.time() - last >= 1:
                job.update(done_bytes=done, progress=round(done / size * 100, 1),
                           speed_mbps=round((done - mark) * 8 / (time.time() - last) / 1e6, 1))
                last, mark = time.time(), done
    if digest.hexdigest() != sha256:
        part.unlink()
        raise RuntimeError('sha256 не совпал: %s' % dest.name)
    os.replace(part, dest)


def _file_sha256(path):
    h = hashlib.sha256()
    with open(path, 'rb') as f:
        for chunk in iter(lambda: f.read(1 << 20), b''):
            h.update(chunk)
    return h.hexdigest()


def _unpack(archive, into, strip=True):
    """zip / tar.gz в каталог. Пути с выходом наружу и ссылки не распаковываются; общий верхний каталог убирается."""
    import tarfile
    import zipfile
    into.mkdir(parents=True, exist_ok=True)
    base = into.resolve()
    if archive.name.endswith('.zip'):
        z = zipfile.ZipFile(archive)
        items = [(i.filename, lambda i=i: z.open(i), 0) for i in z.infolist() if not i.is_dir()]
    else:
        t = tarfile.open(archive)
        items = [(m.name, lambda m=m: t.extractfile(m), m.mode) for m in t.getmembers() if m.isfile()]
        links = [(m.name, m.linkname) for m in t.getmembers() if m.issym()]      # lib*.so -> lib*.so.0 в сборках Linux
    names = [n.replace('\\', '/') for n, _, _ in items]
    tops = {n.split('/')[0] for n in names}
    cut = strip and len(tops) == 1 and all('/' in n for n in names)
    rel = lambda n: n.replace('\\', '/').split('/', 1)[1] if cut else n.replace('\\', '/')
    for name, opener, mode in items:
        target = (base / rel(name)).resolve()
        if not _inside(target, base):
            raise RuntimeError('архив пытается писать вне каталога')
        target.parent.mkdir(parents=True, exist_ok=True)
        with opener() as src, open(target, 'wb') as dst:
            shutil.copyfileobj(src, dst)
        if mode & 0o111 and not IS_WIN:
            target.chmod(0o755)
    if not archive.name.endswith('.zip') and not IS_WIN:
        for name, link in links:
            at = base / rel(name)
            if '/' not in link and _inside(at.parent.resolve(), base) and not at.exists():
                at.symlink_to(link)


def _run_logged(job, cmd, cwd=None, env=None):
    """Команда установки: вывод — в журнал задачи, отмена убивает всё дерево."""
    flags = getattr(subprocess, 'CREATE_NO_WINDOW', 0)
    proc = subprocess.Popen(cmd, cwd=cwd, env=env, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True,
                            encoding='utf-8', errors='replace', creationflags=flags, start_new_session=not IS_WIN)
    job['proc'] = proc
    tail = []
    for line in proc.stdout:
        line = line.strip()
        if line:
            tail = tail[-30:] + [line[:200]]
            job['log'] = job['log'][-60:] + [line[:200]]
            m = re.match(r'\[(\d+)/(\d+)\]', line)
            if m:
                job['progress'] = round(int(m[1]) / int(m[2]) * 100, 1)
        if job['cancel'].is_set():
            _kill_tree(proc)
            break
    rc = proc.wait()
    if job['cancel'].is_set():
        raise RuntimeError('отменено')
    if rc:
        raise RuntimeError('%s завершился с кодом %s: %s' % (Path(cmd[0]).name, rc, ' | '.join(tail[-4:])))


def _kill_tree(proc):
    try:
        if IS_WIN:
            subprocess.run(['taskkill', '/PID', str(proc.pid), '/T', '/F'], capture_output=True, timeout=20)
        else:
            os.killpg(proc.pid, 9)
    except (OSError, subprocess.SubprocessError):
        proc.kill()


def _install_binaries(job, engine, home, cache):
    folder, files = _engine_files(engine, _platform_key())
    if folder is None:
        raise RuntimeError(files)
    stage = home / ('.stage-' + folder)
    shutil.rmtree(stage, ignore_errors=True)
    stage.mkdir(parents=True)
    for url, sha256, size, name in files:
        got = cache / url.rsplit('/', 1)[-1]
        job['log'].append('скачиваю ' + got.name)
        _fetch_pinned(job, url, sha256, size, got)
        if got.name.endswith(('.zip', '.tar.gz')):
            _unpack(got, stage)
        else:
            shutil.copy2(got, stage / name)
            if not IS_WIN:
                (stage / name).chmod(0o755)
    return stage, home / folder


def _install_tabby(job, home, cache):
    final = home / 'tabbyapi'
    stage = home / '.stage-tabbyapi'
    shutil.rmtree(stage, ignore_errors=True)
    stage.mkdir(parents=True)
    git = shutil.which('git')
    for cmd in (['init', '-q'], ['fetch', '-q', '--depth', '1', 'https://github.com/theroyallab/tabbyAPI', _TABBY_COMMIT],
                ['checkout', '-q', 'FETCH_HEAD']):
        _run_logged(job, [git] + cmd, cwd=str(stage))
    # окружение не переносится переименованием каталога, поэтому сначала переезд, потом venv и пакеты
    if final.exists():
        shutil.rmtree(final)
    os.replace(stage, final)
    uv = shutil.which('uv')
    py = final / 'venv' / ('Scripts/python.exe' if IS_WIN else 'bin/python')
    try:
        if uv:
            _run_logged(job, [uv, 'venv', '--python', '3.12', 'venv'], cwd=str(final))
            _run_logged(job, [uv, 'pip', 'install', '--python', str(py), '-e', '.[cu12]'], cwd=str(final))
        else:
            _run_logged(job, [sys.executable, '-m', 'venv', 'venv'], cwd=str(final))
            _run_logged(job, [str(py), '-m', 'pip', 'install', '-e', '.[cu12]'], cwd=str(final))
    except Exception:
        (final / 'main.py').unlink(missing_ok=True)           # недоустановленный движок не должен считаться найденным
        raise


def _install_ik(job, home, cache):
    """Сборка ik_llama.cpp: компоненты CUDA — архивы NVIDIA в свой каталог, без системного установщика."""
    vs = _msvc_tools()
    if not vs:
        raise RuntimeError('нужны Visual Studio Build Tools 2022 с C++ и CMake')
    build = home.parent / 'build'
    cuda, src = build / 'cuda-12.9.1', build / 'ik_llama.cpp'
    build.mkdir(parents=True, exist_ok=True)
    for rel, sha256, size in _CUDA_PINS:
        got = cache / rel.rsplit('/', 1)[-1]
        job['log'].append('CUDA: ' + got.name)
        _fetch_pinned(job, 'https://developer.download.nvidia.com/compute/cuda/redist/' + rel, sha256, size, got)
        _unpack(got, cuda)
    git = shutil.which('git')
    if not (src / '.git').is_dir():
        src.mkdir(parents=True, exist_ok=True)
        _run_logged(job, [git, 'init', '-q'], cwd=str(src))
    _run_logged(job, [git, 'fetch', '-q', '--depth', '1', 'https://github.com/ikawrakow/ik_llama.cpp', _IK_COMMIT], cwd=str(src))
    _run_logged(job, [git, '-c', 'core.longpaths=true', 'checkout', '-q', '--force', 'FETCH_HEAD'], cwd=str(src))     # пути webui длиннее 260
    cmake = Path(vs) / 'Common7/IDE/CommonExtensions/Microsoft/CMake/CMake/bin/cmake.exe'
    ninja = Path(vs) / 'Common7/IDE/CommonExtensions/Microsoft/CMake/Ninja'
    for value in (vs, str(src), str(cuda)):
        if any(c in value for c in '"%&|<>^'):
            raise RuntimeError('недопустимый символ в пути: ' + value)
    bat = build / 'build_ik.bat'
    bat.write_text('\r\n'.join([
        '@echo off', 'call "%s\\VC\\Auxiliary\\Build\\vcvars64.bat" >nul || exit /b 1' % vs,
        'set "PATH=%s\\bin;%s;%%PATH%%"' % (cuda, ninja), 'set "CUDA_PATH=%s"' % cuda,
        '"%s" -S "%s" -B "%s\\build" -G Ninja -DCMAKE_BUILD_TYPE=Release -DGGML_NATIVE=ON -DGGML_CUDA=ON '
        '-DCUDAToolkit_ROOT="%s" -DCMAKE_CUDA_COMPILER="%s\\bin\\nvcc.exe" -DLLAMA_CURL=OFF || exit /b 1' % (cmake, src, src, cuda, cuda),
        '"%s" --build "%s\\build" --target llama-server -j %d || exit /b 1' % (cmake, src, max(2, (os.cpu_count() or 4) // 2)), '']),
        encoding='mbcs' if IS_WIN else 'utf-8')
    _run_logged(job, ['cmd.exe', '/c', str(bat)], cwd=str(build))
    stage = home / '.stage-ik_llama-cuda'
    shutil.rmtree(stage, ignore_errors=True)
    stage.mkdir(parents=True)
    exe = next((src / 'build').rglob('llama-server.exe'))
    shutil.copy2(exe, stage)
    for dll in (src / 'build').rglob('*.dll'):
        shutil.copy2(dll, stage)
    for dll in ('cublas64_12.dll', 'cublasLt64_12.dll', 'cudart64_12.dll'):
        shutil.copy2(cuda / 'bin' / dll, stage)
    return stage, home / 'ik_llama-cuda'


def install_engine(job, engine):
    home = _runtimes_home()
    cache = home.parent / 'downloads'
    home.mkdir(parents=True, exist_ok=True)
    cache.mkdir(parents=True, exist_ok=True)
    job['dest'] = str(home)
    plan = engine_install_plan(engine)
    if not plan['supported']:
        raise RuntimeError(plan['reason'])
    with _TIERED_LOCK:                                   # переустановка удаляет каталог движка из-под работающего сервера
        if any(r['engine'] == engine and r['process'].poll() is None for r in _TIERED_RUNS.values()):
            raise RuntimeError('этим движком сейчас загружена модель: сначала выгрузите её')
    free =shutil.disk_usage(str(home)).free / 1e6
    if free < plan['download_mb'] * 3 + 1000:
        raise RuntimeError('мало места на диске: нужно примерно %d МБ' % (plan['download_mb'] * 3 + 1000))
    if engine == 'exllamav3':
        _install_tabby(job, home, cache)
    else:
        stage, final = _install_ik(job, home, cache) if engine == 'ik_llama' else _install_binaries(job, engine, home, cache)
        if final.exists():
            shutil.rmtree(final)
        os.replace(stage, final)
    found = find_engine(engine)
    if not found:
        raise RuntimeError('установка прошла, но исполняемый файл не найден')
    job['dest'] = found
    job['log'].append('готово: ' + found)


# ---- Все параметры движка: читаются из --help установленного бинарника, поэтому совпадают с его версией.
# Свои значения человека хранятся в профиле (extra) и добавляются к команде. Не даются флаги, которые открывают сеть,
# читают или пишут файлы, включают инструменты или заняты самим загрузчиком; в значениях нет путей и адресов.
_DENY_FLAG = re.compile(r'^--(no-)?(host|port|addr|ssl|webui|ui|alias|help|usage|version|licen|completion|list|cache-list|check|open|'
                        r'tools$|mcp|agent|allowed|disable-auth|cors|proxy|rpc|offline|hf|hugging|docker|mmproj|models?($|-)|'
                        r'lora|control-vector|grammar|chat-template|prompt|json-schema|override-kv|cache-profile|ple$|'
                        r'lookup-cache|mtp-model|draft-model|spec-draft-model|embedding|rerank|media|props|slots|config|export|'
                        r'send-tracebacks|use-dummy|dummy|api|sleep|reuse-port|slot-save|listen|download|repo|exec|shell|command)|'
                        r'(^|-)(file|files|fname|path|url|dir|dirs|key|keys|log|secret)(-|$)|logdir|logfile')
_EXTRA_FLAG = re.compile(r'^--[a-zA-Z0-9][\w\-]{0,60}$')
_EXTRA_VALUE = re.compile(r'^[\w.,:+=%| \-]{0,120}$')
_OPTIONS_CACHE = {}


def parse_help(text):
    # Разбор справки llama.cpp, ik_llama.cpp, clap (RustingStrata), qw-server и argparse (TabbyAPI).
    out, seen, section, current = [], set(), '', None
    for line in text.splitlines():
        stripped = line.strip()
        head = re.match(r'^-{3,}\s*(.+?)\s*-{3,}$', stripped) or re.match(r'^([A-Za-z][\w \-]{1,40}):$', line.rstrip())
        if head:
            section, current = head[1], None
            continue
        m = re.match(r'^\s{0,12}(?:-(?!-)[\w\-]{1,12},\s+)*(--[a-zA-Z][\w\-]*)(.*)$', line)
        if m:
            flag, rest, negative = m[1], m[2], ''
            while True:                                     # «--kv-offload, -nkvo, --no-kv-offload»
                more = re.match(r'^,\s+(-[\w\-]{1,40})(.*)$', rest)
                if not more:
                    break
                if more[1].startswith('--no-'):
                    negative = more[1]
                rest = more[2]
            meta, desc = '', rest.strip()
            single = re.match(r'^[ =](\S.*?)(?:\s{2,}(.*))?$', rest)
            if single:
                candidate = single[1].strip()
                if len(candidate) <= 70 and (' ' not in candidate or re.search(r'[\[<({]', candidate)):
                    meta, desc = candidate, (single[2] or '').strip()
            current = None
            if flag in seen or _DENY_FLAG.search(flag):
                continue
            seen.add(flag)
            current = {'flag': flag, 'negative': negative, 'meta': meta, 'desc': desc, 'section': section, 'choices': []}
            out.append(current)
            continue
        if current is not None and stripped and line.startswith('      ') and not stripped.startswith(('--', '-', '(env')):
            if len(current['desc']) < 400:
                current['desc'] = (current['desc'] + ' ' + stripped).strip()
        elif current is not None and current['desc'] and stripped.startswith('- ') and len(current['desc']) < 400:
            current['desc'] += ' ' + stripped
        elif not stripped:
            continue
        elif not line.startswith(' '):
            current = None
    for o in out:
        found = re.match(r'^[\[({<]+([\w.\-]+(?:\s*[|,]\s*[\w.\-]+)+)[\])}>]+$', o['meta'])
        if not found:
            found = re.search(r'\[possible values: ([^\]]+)\]', o['desc'])
        if found:
            o['choices'] = [c.strip() for c in re.split(r'[|,]', found[1]) if c.strip()][:30]
        o['desc'] = o['desc'][:400]
    return out[:400]


def _help_command(engine, exe):
    if engine == 'exllamav3':
        return [_tabby_python(exe), exe, '--help']
    if engine == 'rustingstrata':
        return [exe, 'serve', '--help']
    return [exe, '--help']


def engine_options(engine, exe=''):
    exe = exe or find_engine(engine)
    if engine not in ENGINES or not exe or not Path(exe).is_file():
        raise ValueError('движок не найден на узле')
    key = (engine, exe, Path(exe).stat().st_mtime_ns)
    if key not in _OPTIONS_CACHE:
        env = {k: v for k, v in os.environ.items() if not re.search(r'key|token|secret|passw|credential|auth', k, re.I)
               and not k.upper().startswith('LLAMA_ARG_')}
        env['COLUMNS'] = '120'
        r = subprocess.run(_help_command(engine, exe), capture_output=True, text=True, errors='replace', timeout=150, env=env,
                           cwd=str(Path(exe).parent), creationflags=getattr(subprocess, 'CREATE_NO_WINDOW', 0))
        found = parse_help(r.stdout + '\n' + r.stderr)
        if not found:
            raise ValueError('движок не показал справку о параметрах')
        _OPTIONS_CACHE[key] = found
    return _OPTIONS_CACHE[key]


def check_extra(extra):
    # Форма пользовательских параметров профиля; наличие флага у движка проверяется при построении команды.
    if not isinstance(extra, dict) or len(extra) > 60:
        raise ValueError('extra: не более 60 параметров')
    for flag, value in extra.items():
        if not isinstance(flag, str) or not _EXTRA_FLAG.match(flag) or _DENY_FLAG.search(flag):
            raise ValueError('параметр %s задавать нельзя' % str(flag)[:60])
        if value is True:
            continue
        if not isinstance(value, str) or not _EXTRA_VALUE.match(value) or value.startswith('--'):
            raise ValueError(flag + ': в значении только буквы, цифры и знаки . , : + = % | - (без путей и адресов)')
    return dict(extra)


def apply_extra(cmd, extra, options):
    known = {}
    for o in options:
        known[o['flag']] = o
        if o['negative']:
            known[o['negative']] = o
    out = list(cmd)
    for flag, value in extra.items():
        option = known.get(flag)
        if option is None:
            raise ValueError('у этой сборки движка нет параметра ' + flag)
        for name in (option['flag'], option['negative']):
            while name and name in out:                    # своё значение заменяет выставленное загрузчиком
                i = out.index(name)
                end = i + 1
                while end < len(out) and not re.match(r'^--?[a-zA-Z]', out[end]):
                    end += 1
                del out[i:end]
        if value is True:
            out.append(flag)
        else:
            out += [flag] + (value.split() if '...' in option['meta'] else [value])
    return out


def _with_extra(plan):
    p = plan['profile']
    if p['extra']:
        if no_shell():
            raise ValueError(NO_SHELL_ERROR + ': свои параметры движка недоступны')
        plan['command'] = apply_extra(plan['command'], p['extra'], engine_options(p['engine'], plan['command'][1] if p['engine'] == 'exllamav3' else plan['command'][0]))
    return plan


# ---- Ollama: служба со своим API, процесс не наш
OLLAMA_URL = 'http://127.0.0.1:11434'
OLLAMA_NAME_RE = re.compile(r'^(?:hf\.co/\w[\w.\-]*/\w[\w.\-]*|(?:\w[\w\-]*/)?\w[\w.\-]*)(?::[\w.\-]+)?$')
_OPENER_LOCAL = urllib.request.build_opener(urllib.request.ProxyHandler({}))      # loopback мимо системного прокси


def _ollama_open(path, body=None, method=None, timeout=20):
    req = urllib.request.Request(OLLAMA_URL + path, data=None if body is None else json.dumps(body).encode('utf-8'),
                                 headers={'Content-Type': 'application/json'},
                                 method=method or ('GET' if body is None else 'POST'))
    return _OPENER_LOCAL.open(req, timeout=timeout)


def _ollama_json(path, body=None, method=None, timeout=20):
    with _ollama_open(path, body, method, timeout) as resp:
        raw = resp.read(8 * 1024 * 1024)
    return json.loads(raw) if raw.strip() else {}


_OLLAMA_OPTIONS = {'num_gpu': int, 'num_thread': int, 'num_batch': int, 'num_keep': int, 'main_gpu': int, 'num_predict': int,
                   'seed': int, 'top_k': int, 'temperature': float, 'top_p': float, 'min_p': float, 'repeat_penalty': float,
                   'use_mmap': bool, 'use_mlock': bool, 'low_vram': bool}


def ollama_action(op, args):
    name = str(args.get('model') or '').strip()
    if op in ('show', 'load', 'unload', 'delete') and not OLLAMA_NAME_RE.match(name):
        return {'ok': False, 'error': 'model: недопустимое имя модели Ollama'}
    try:
        if op == 'status':
            try:
                models = _ollama_json('/api/tags', timeout=4).get('models') or []
            except OSError:
                return {'ok': True, 'output': {'running': False, 'installed': bool(shutil.which('ollama')), 'models': [], 'loaded': []}}
            loaded = _ollama_json('/api/ps', timeout=4).get('models') or []
            return {'ok': True, 'output': {'running': True, 'installed': True, 'models': models, 'loaded': loaded}}
        if op == 'show':
            data = _ollama_json('/api/show', {'model': name})
            return {'ok': True, 'output': {k: data.get(k) for k in ('details', 'parameters', 'template', 'capabilities')}}
        if op in ('load', 'unload'):
            body = {'model': name, 'stream': False, 'keep_alive': 0 if op == 'unload' else str(args.get('keep_alive') or '30m')}
            if op == 'load':
                options = {}
                for name, value in (args.get('options') or {}).items():
                    kind = _OLLAMA_OPTIONS.get(name)
                    if kind and value not in (None, ''):
                        options[name] = kind(value) if kind is not bool else str(value).lower() in ('1', 'true', 'on')
                if args.get('ctx'):
                    options['num_ctx'] = max(512, min(1048576, int(args['ctx'])))
                if args.get('gpu_layers') not in (None, ''):
                    options['num_gpu'] = max(0, int(args['gpu_layers']))
                if options:
                    body['options'] = options
            _ollama_json('/api/generate', body, timeout=600)
            return {'ok': True, 'output': '%s: %s' % ('выгружена' if op == 'unload' else 'загружена', name)}
        if op == 'delete':
            _ollama_json('/api/delete', {'model': name}, method='DELETE')
            return {'ok': True, 'output': 'удалена: ' + name}
    except (OSError, ValueError) as exc:
        return {'ok': False, 'error': 'Ollama: %s' % exc}
    return {'ok': False, 'error': 'неизвестное действие Ollama'}


# Built-in BlackFox tiered GGUF loader. Kept in the single-file node agent so
# signed agent upgrades carry exactly the same runtime to every cluster node.
_TIERED_LOCK = threading.RLock()
_TIERED_RUNS = {}
_TIERED_HELP = {}


def gguf_file_problem(path):
    """Почему файл заведомо не годится как модель, или '' если с виду в порядке.

    Читает только размер и первые 4 байта, поэтому дешёвая проверка перед запуском любого загрузчика:
    оборванная загрузка оставляет файл на 0 байт, и загрузчик отвечает сырым «failed to load model»."""
    try:
        size = os.stat(path).st_size
        if size == 0:
            return 'Файл модели пустой (0 байт): загрузка или копирование оборвались. Скачайте модель заново'
        with open(path, 'rb') as f:
            head = f.read(4)
    except OSError as e:
        return 'Файл модели не читается: ' + (e.strerror or 'ошибка доступа')
    if head != b'GGUF':
        return 'Файл не похож на GGUF (нет заголовка GGUF): он повреждён или это не модель. Скачайте заново'
    return ''


def lms_model_problem(model):
    """Для имени модели LM Studio ('репозиторий' или 'публикатор/репозиторий', суффикс '@квант' необязателен)
    находит её GGUF-файлы в каталоге моделей. Возвращает причину, только если годных файлов нет совсем;
    не нашли папку по имени — молчим: проверять нечего, решает LM Studio."""
    key, _, quant = str(model).partition('@')
    name, quant = key.strip().lower().rsplit('/', 1)[-1], quant.strip().lower()
    if not name or not MODELS_DIR.is_dir():
        return ''
    files = []
    for repo in MODELS_DIR.glob('*/*'):
        if repo.is_dir() and re.sub(r'-gguf$', '', repo.name.lower()) == name:
            files += [f for f in repo.glob('*.gguf')
                      if not f.name.lower().startswith('mmproj') and (not quant or quant in f.name.lower())]
    problems = [(f.name, gguf_file_problem(f)) for f in files[:64]]
    if problems and all(why for _, why in problems):
        return '%s: %s' % problems[0]
    return ''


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


# Поле профиля -> значение по умолчанию. Значение по умолчанию означает «флаг движку не передавать».
_PROFILE_EXTRA = dict(engine='llamacpp', flash_attn='', cache_type_k='', cache_type_v='', batch=0, ubatch=0, parallel=1,
                      mlock=False, main_gpu=-1, split_mode='', tensor_split='', seed=-1, mmproj='', draft_model='',
                      mtp=False, draft_tokens=0, reasoning='', cache_ram_mib=-1, vram_margin_mib=0, experts='', idle_ttl_s=0, extra={})


def tiered_profile(raw):
    if not isinstance(raw, dict):
        raise ValueError('Профиль должен быть объектом')
    base = dict(model_path='', exe='', port=1237, context=4096, gpu_layers=-1, gpu_gib=8.0,
                ram_gib=16.0, disk_offload=True, cpu_experts=False, moe_cache_mib=0,
                threads=max(1, (os.cpu_count() or 4) // 2), alias='blackfox-local')
    if set(raw) - set(base) - set(_PROFILE_EXTRA):
        raise ValueError('Неизвестные поля профиля')
    p = dict(base, **_PROFILE_EXTRA)
    p.update(raw)
    p['extra'] = check_extra(p['extra'])
    for key, low, high in [('port', 1024, 65535), ('context', 512, 262144), ('gpu_layers', -1, 1024), ('threads', 1, 256),
                           ('moe_cache_mib', 0, 1048576), ('batch', 0, 65536), ('ubatch', 0, 65536), ('parallel', 1, 64),
                           ('main_gpu', -1, 15), ('seed', -1, 2 ** 32 - 1), ('draft_tokens', 0, 64),
                           ('cache_ram_mib', -1, 1048576), ('vram_margin_mib', 0, 65536), ('idle_ttl_s', 0, 86400)]:
        if type(p[key]) is not int or not low <= p[key] <= high:
            raise ValueError(key + ': целое вне диапазона')
    for key in ('gpu_gib', 'ram_gib'):
        if isinstance(p[key], bool) or not isinstance(p[key], (float, int)) or not math.isfinite(p[key]) or not 0 <= p[key] <= 4096:
            raise ValueError(key + ': некорректный бюджет GiB')
    for key in ('disk_offload', 'cpu_experts', 'mlock', 'mtp'):
        if type(p[key]) is not bool:
            raise ValueError(key + ': нужен boolean')
    for key in ('model_path', 'exe', 'alias', 'mmproj', 'draft_model', 'tensor_split'):
        if not isinstance(p[key], str) or len(p[key]) > 2000 or '\x00' in p[key]:
            raise ValueError(key + ': неверная строка')
    if not re.fullmatch(r'[\w.\-]{1,80}', p['alias']):
        raise ValueError('alias: 1–80 букв, цифр, точек, дефисов')
    for key, allowed in (('engine', tuple(ENGINES)), ('flash_attn', ('', 'on', 'off', 'auto')),
                         ('cache_type_k', CACHE_TYPES), ('cache_type_v', CACHE_TYPES),
                         ('split_mode', ('', 'none', 'layer', 'row', 'tensor', 'graph')),
                         ('reasoning', ('', 'on', 'off', 'auto')), ('experts', ('', 'ram', 'ssd', 'auto'))):
        if not isinstance(p[key], str) or p[key] not in allowed:
            raise ValueError(key + ': недопустимое значение')
    if p['tensor_split'] and not re.fullmatch(r'\d+(\.\d+)?(,\d+(\.\d+)?){0,15}', p['tensor_split']):
        raise ValueError('tensor_split: доли через запятую, например 70,30')
    # общие поля (threads, gpu_layers…) имеют значения и у движков, которые их не читают; проверяем только дополнительные
    unsupported = [k for k, default in _PROFILE_EXTRA.items()
                   if k not in ('engine', 'extra') and p[k] != default and k not in ENGINES[p['engine']]['params']]
    if p['engine'] not in ('llamacpp', 'ik_llama'):
        unsupported += [k for k in ('cpu_experts', 'moe_cache_mib') if p[k]]
    if unsupported:
        raise ValueError('%s не поддерживает: %s' % (ENGINES[p['engine']]['title'], ', '.join(unsupported)))
    return p


def _model_file(value, what):
    """Дополнительный файл модели (mmproj, черновая): только .gguf из каталога моделей."""
    path = Path(value).expanduser()
    path = (path if path.is_absolute() else MODELS_DIR / path).resolve()
    if path.suffix.lower() != '.gguf' or not path.is_file() or not _inside(path, MODELS_DIR.resolve()):
        raise ValueError(what + ': нужен .gguf из каталога моделей')
    return str(path)


def _tiered_engine_exe(p, model):
    engine = p['engine']
    exe = p['exe'] or find_engine(engine)
    if not exe or not Path(exe).is_file():
        if engine == 'llamacpp':
            raise ValueError('llama-server не найден: укажите путь к исполняемому файлу')
        raise ValueError('%s не найден: установите движок или укажите путь к %s' % (ENGINES[engine]['title'], ENGINES[engine]['bin']))
    exe = str(Path(exe).resolve())
    if no_shell():
        why = _llama_no_shell_check(exe, '127.0.0.1', model, engine)
        if why:
            raise ValueError(why)
    return exe


def _tabby_python(exe):
    root = Path(exe).parent
    for venv in ('venv', '.venv'):
        py = root / venv / ('Scripts/python.exe' if IS_WIN else 'bin/python')
        if py.is_file():
            return str(py)
    raise ValueError('TabbyAPI: нет окружения venv рядом с main.py. Сначала выполните его start.bat')


def _exl3_plan(p):
    """ExLlamaV3 работает с каталогом модели EXL3, а не с одним файлом; сервер — TabbyAPI."""
    model = Path(p['model_path']).expanduser()
    model = (model if model.is_absolute() else MODELS_DIR / model).resolve()
    if not (model / 'config.json').is_file():
        raise ValueError('ExLlamaV3: нужен каталог модели EXL3 с config.json')
    exe = _tiered_engine_exe(p, model)
    if Path(exe).name != 'main.py':
        raise ValueError('ExLlamaV3: путь должен указывать на main.py из TabbyAPI')
    weights = sum(f.stat().st_size for f in model.glob('*.safetensors')) / 1024 ** 3
    # --disable-auth: сервер слушает только loopback, наружу его открывает лишь агент с подписью хаба.
    # Без --allowed-origins TabbyAPI пускает ("*") любой сайт из браузера этой машины, включая админские маршруты;
    # пустой список из командной строки не передать, поэтому разрешён только собственный адрес сервера.
    cmd = [_tabby_python(exe), exe, '--host', '127.0.0.1', '--port', str(p['port']), '--model-dir', str(model.parent),
           '--model-name', model.name, '--max-seq-len', str(p['context']), '--disable-auth', 'true',
           '--allowed-origins', 'http://127.0.0.1:%d' % p['port']]
    return {'profile': p, 'command': cmd, 'engine': 'exllamav3', 'architecture': 'exl3', 'layers': 0, 'gpu_layers': 0,
            'weights_gib': round(weights, 2), 'kv_estimate_gib': 0, 'kv_estimate': None,
            'placement': {'gpu_gib': round(weights, 2), 'ram_gib': 0, 'disk_gib': 0}, 'mmap': False, 'cwd': str(Path(exe).parent),
            'warnings': ['ExLlamaV3 держит веса только на GPU NVIDIA; расход кэша задаётся настройками TabbyAPI.'],
            'endpoint': 'http://127.0.0.1:%d/v1' % p['port']}


def _engine_command(p, exe, model, ngl):
    engine, port, ctx = p['engine'], str(p['port']), str(p['context'])

    def pairs(table):
        out = []
        for key, flag, unset in table:
            if p[key] != unset:
                out += [flag, str(p[key])]
        return out

    if engine in ('llamacpp', 'ik_llama'):
        cmd = [exe, '-m', str(model), '--host', '127.0.0.1', '--port', port, '-c', ctx,
               '-ngl', str(ngl), '-t', str(p['threads']), '-np', str(p['parallel']), '--alias', p['alias']]
        if not p['disk_offload']:
            cmd.append('--no-mmap')
        cmd += pairs((('flash_attn', '--flash-attn', ''), ('cache_type_k', '--cache-type-k', ''), ('cache_type_v', '--cache-type-v', ''),
                      ('split_mode', '--split-mode', ''), ('tensor_split', '--tensor-split', ''), ('reasoning', '--reasoning', ''),
                      ('batch', '--batch-size', 0), ('ubatch', '--ubatch-size', 0), ('main_gpu', '--main-gpu', -1),
                      ('seed', '--seed', -1), ('cache_ram_mib', '--cache-ram', -1)))
        if p['mlock']:
            cmd.append('--mlock')
        if p['mmproj']:
            cmd += ['--mmproj', _model_file(p['mmproj'], 'mmproj')]
        if p['draft_model']:
            cmd += ['--model-draft', _model_file(p['draft_model'], 'draft_model')]
    elif engine == 'rustingstrata':
        cmd = [exe, 'serve', '--model', str(model), '--gpu', '--addr', '127.0.0.1:' + port, '--ctx', ctx,
               '--alias', p['alias'], '--threads', str(p['threads']), '--parallel', str(p['parallel'])]
        cmd += pairs((('cache_type_k', '--k', ''), ('cache_type_v', '--v', ''), ('tensor_split', '--split', ''),
                      ('cache_ram_mib', '--cache-ram', -1), ('vram_margin_mib', '--vram-margin', 0), ('idle_ttl_s', '--auto-unload', 0)))
        if p['mtp']:
            cmd += ['--mtp'] + ([str(p['draft_tokens'])] if p['draft_tokens'] else [])
        if p['mmproj']:
            cmd += ['--mmproj', _model_file(p['mmproj'], 'mmproj')]
        if p['draft_model']:
            cmd += ['--draft-model', _model_file(p['draft_model'], 'draft_model')]
    else:                                   # questwend: на неизвестный флаг завершается с кодом 1
        cmd = [exe, '-m', str(model), '--host', '127.0.0.1', '--port', port, '--n-ctx', ctx]
        if p['gpu_gib']:
            cmd += ['--vram-budget', '%g' % p['gpu_gib']]
        cmd += pairs((('experts', '--experts', ''), ('tensor_split', '--gpu-split', '')))
        if p['reasoning'] in ('on', 'off'):             # 'auto' qw-server не знает и завершается с ошибкой
            cmd += ['--reasoning', p['reasoning']]
        if p['mtp']:
            cmd.append('--mtp')
            if p['draft_tokens']:
                cmd += ['--draft', str(p['draft_tokens'])]
        if p['mmproj']:
            cmd += ['--mmproj', _model_file(p['mmproj'], 'mmproj')]
    return cmd


def tiered_plan(raw):
    p = tiered_profile(raw)
    if p['engine'] == 'exllamav3':
        return _with_extra(_exl3_plan(p))
    llama = p['engine'] in ('llamacpp', 'ik_llama')
    model = Path(p['model_path']).expanduser()
    if not model.is_absolute():
        model = MODELS_DIR / model
    model = model.resolve()
    if model.suffix.lower() != '.gguf' or not model.is_file():
        raise ValueError('GGUF-файл не найден на выбранном узле')
    why = gguf_file_problem(model)
    if why:
        raise ValueError(why)
    exe = _tiered_engine_exe(p, model)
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
        for f in parts[1:]:
            why = gguf_file_problem(f)
            if why:
                raise ValueError('Шард %s: %s' % (f.name, why))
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
    if not llama:
        warnings = ['Слои и эксперты размещает сам движок %s; расчёт — ориентир по размеру весов.' % ENGINES[p['engine']]['title']]
    elif p['disk_offload']:
        warnings.append('GGUF отображается через mmap. ОС читает страницы с диска по запросу и управляет кешем ОЗУ. Для активной подкачки нужен SSD; скорость может резко снизиться.')
    elif llama and host + kv + 1 > p['ram_gib']:
        raise ValueError('Недостаточно бюджета ОЗУ: включите дисковый режим, уменьшите контекст или выберите меньшую модель')
    if p['moe_cache_mib'] and not p['cpu_experts']:
        raise ValueError('Кеш экспертов GPU требует CPU experts')
    if p['moe_cache_mib'] / 1024 > p['gpu_gib']:
        raise ValueError('Кеш экспертов превышает бюджет GPU')
    if p['cpu_experts']:
        warnings.append('CPU experts меняет распределение MoE; показанная оценка слоёв приблизительна.')
    if p['cpu_experts'] and not meta.get(arch + '.expert_count'):
        raise ValueError('CPU experts доступен только для MoE-моделей')
    cmd = _engine_command(p, exe, model, ngl)
    if p['cpu_experts']:
        cmd.append('--cpu-moe')
    if p['moe_cache_mib']:
        cmd += ['--moe-cache-mib', str(p['moe_cache_mib'])]
    return _with_extra({'profile': p, 'command': cmd, 'engine': 'llama.cpp' if p['engine'] == 'llamacpp' else p['engine'], 'architecture': arch, 'layers': layers,
            'gpu_layers': ngl, 'weights_gib': round(weights, 2), 'kv_estimate_gib': round(kv, 2), 'kv_estimate': kv_metric,
            'placement': {'gpu_gib': round(gpu, 2), 'ram_gib': round(min(host, p['ram_gib']), 2), 'disk_gib': round(disk, 2)},
            'mmap': p['disk_offload'], 'warnings': warnings,
            'endpoint': 'http://127.0.0.1:%d/v1' % p['port']})


def tiered_status():
    out = []
    with _TIERED_LOCK:
        for port, r in _TIERED_RUNS.items():
            code = r['process'].poll()
            if code is not None and r['state'] not in ('stopped', 'error'):
                r.update(state='error' if code else 'stopped', error='Движок завершился с кодом %s' % code if code else '')
            out.append({k: v for k, v in r.items() if k not in ('process', 'cancel', 'log')})
    return {'engine_found': bool(find_llama_server()), 'default_exe': find_llama_server() or '', 'runs': out,
            'engines': engines_status(),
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
                LLM_PROXY_PORTS.add(int(port))
                hello_soon()                       # модель готова — хаб узнаёт о движке сразу
                return
        except (OSError, ValueError):
            pass
    if not run['cancel'].is_set():
        tiered_stop(port)
        with _TIERED_LOCK:
            run.update(state='error', error='Модель не стала готовой за 10 минут; процесс остановлен')


def _load_mode(disk, lock):
    """Значение --load-mode: mmap — читать веса с диска по запросу, mlock — не давать системе вытеснять их из ОЗУ."""
    return ('mmap+mlock' if lock else 'mmap') if disk else ('mlock' if lock else 'none')


def _help_ok(returncode, text):
    """ik_llama.cpp печатает справку и выходит с кодом 1; несовместимая сборка (нет DLL) не печатает ничего."""
    return returncode == 0 or (returncode == 1 and '--ctx-size' in text)


def _fit_takes_value(helptext):
    """У llama.cpp это «--fit [on|off]», включено по умолчанию. У ik_llama.cpp «--fit» — голый переключатель,
    выключенный по умолчанию: «--fit off» для него неизвестный аргумент."""
    return re.search(r'--fit\s+\[on\|off\]', helptext) is not None


# ---------------------------------------------------------------------------
# Порт загрузчика при смене движка. Новая модель встаёт на порт прежней, чтобы адрес узла не менялся:
# прежний запуск BlackFox останавливается сам, «осиротевший» сервер движка BlackFox (остался после перезапуска
# агента) гасится, а порт, занятый чужой программой (LM Studio, Ollama…), заменяется ближайшим свободным.
# ---------------------------------------------------------------------------
PORT_RELEASE_S = 10


def _port_is_free(port):
    with socket.socket() as probe:
        try:
            probe.bind(('127.0.0.1', int(port)))
            return True
        except OSError:
            return False


def _wait_port_free(port, seconds=PORT_RELEASE_S):
    deadline = time.monotonic() + seconds
    while True:
        if _port_is_free(port):
            return True
        if time.monotonic() >= deadline:
            return False
        time.sleep(0.25)


def _port_listener_pids(port):
    """PID процессов, слушающих TCP-порт. Без psutil — netstat (Windows) или lsof. Ошибка поиска — пустой список."""
    port, pids = int(port), set()
    try:
        if psutil:
            for c in psutil.net_connections(kind='tcp'):
                if c.status == psutil.CONN_LISTEN and c.laddr and c.laddr.port == port and c.pid:
                    pids.add(int(c.pid))
            return sorted(pids)
    except Exception:
        pids = set()                                    # нет прав на список соединений — пробуем системной утилитой
    if IS_WIN:
        rc, out, _ = _run(['netstat', '-ano', '-p', 'TCP'], timeout=10)
        for line in (out or '').splitlines():
            parts = line.split()
            if len(parts) >= 5 and parts[3].upper() == 'LISTENING' and parts[1].rsplit(':', 1)[-1] == str(port) and parts[4].isdigit():
                pids.add(int(parts[4]))
    else:
        rc, out, _ = _run(['lsof', '-nP', '-iTCP:%d' % port, '-sTCP:LISTEN', '-t'], timeout=10)
        pids.update(int(x) for x in (out or '').split() if x.isdigit())
    return sorted(pids)


def _process_cmdline(pid):
    """Путь исполняемого файла и командная строка процесса одной строкой ('' — не удалось узнать)."""
    try:
        if psutil:
            pr = psutil.Process(int(pid))
            return ' '.join([pr.exe() or ''] + list(pr.cmdline() or []))
    except Exception:
        pass
    if IS_WIN:
        rc, out, _ = _run(['powershell', '-NoProfile', '-NonInteractive', '-WindowStyle', 'Hidden', '-Command',
                           '(Get-CimInstance Win32_Process -Filter "ProcessId=%d" | ForEach-Object { $_.ExecutablePath + " " + $_.CommandLine })' % int(pid)],
                          timeout=12)
        return (out or '').strip()
    rc, out, _ = _run(['ps', '-o', 'args=', '-p', str(int(pid))], timeout=8)
    return (out or '').strip()


def _blackfox_engine_paths():
    paths = {str(_runtimes_home())}
    for eid in ENGINES:
        try:
            found = find_engine(eid)
        except Exception:
            found = None
        if found:
            paths.add(str(Path(found).parent) if eid == 'exllamav3' else found)
    return [os.path.normcase(os.path.normpath(p)) for p in paths if p]


def _is_blackfox_engine(cmdline):
    """Процесс — сервер движка, который ставит и запускает BlackFox (каталог runtimes или найденный движок)."""
    text = os.path.normcase(cmdline.replace('/', os.sep)) if cmdline else ''
    return bool(text) and any(p in text for p in _blackfox_engine_paths())


def _kill_pid_tree(pid):
    try:
        if IS_WIN:
            subprocess.run(['taskkill', '/PID', str(int(pid)), '/T', '/F'], capture_output=True, timeout=20,
                           creationflags=getattr(subprocess, 'CREATE_NO_WINDOW', 0))
        else:
            import signal
            os.kill(int(pid), signal.SIGTERM)
            for _ in range(20):
                time.sleep(0.25)
                os.kill(int(pid), 0)                    # ProcessLookupError — процесс завершился
            os.kill(int(pid), signal.SIGKILL)
    except (OSError, subprocess.SubprocessError):
        pass


def _free_port_after(port):
    busy = {int(x) for x in _TIERED_RUNS}
    for cand in range(int(port) + 1, min(int(port) + 200, 65535) + 1):
        if cand not in busy and _port_is_free(cand):
            return cand
    raise ValueError('Не нашёл свободного порта рядом с %d для нового движка' % int(port))


def _tiered_take_port(port):
    """Освободить порт под новый запуск или выбрать другой. Вызывается под _TIERED_LOCK.
    -> (порт, заметка для человека: что было сделано)."""
    port, note = int(port), ''
    old = _TIERED_RUNS.get(port)
    if old and old['process'].poll() is None:
        tiered_stop(port)                               # смена движка или модели на том же порту — без отказа
        note = 'прежняя модель на порту %d выгружена' % port
    if _port_is_free(port) or _wait_port_free(port, 2 if not note else PORT_RELEASE_S):
        return port, note
    killed = []
    for pid in _port_listener_pids(port):
        if pid != os.getpid() and _is_blackfox_engine(_process_cmdline(pid)):
            _kill_pid_tree(pid)
            killed.append(pid)
    if killed and _wait_port_free(port):
        return port, 'остановлен оставшийся сервер движка BlackFox на порту %d (PID %s)' % (port, ', '.join(map(str, killed)))
    new = _free_port_after(port)
    return new, 'порт %d занят другой программой — модель запущена на порту %d' % (port, new)


def tiered_start(raw):
    plan = tiered_plan(raw)                             # проверка профиля до того, как что-то выгружать
    with _TIERED_LOCK:
        port, port_note = _tiered_take_port(plan['profile']['port'])
        if port != plan['profile']['port']:
            plan = tiered_plan(dict(raw, port=port))
        result = _tiered_launch(plan)
    result.update(port=port, port_note=port_note)
    return result


def _tiered_launch(plan):
    p, cmd = plan['profile'], plan['command']
    exe = cmd[0]
    llama = p['engine'] in ('llamacpp', 'ik_llama')
    with _TIERED_LOCK:
        env = {k: v for k, v in os.environ.items() if not re.search(r'key|token|secret|passw|credential|auth', k, re.I)
               and not k.upper().startswith('LLAMA_ARG_')}
        flags = getattr(subprocess, 'CREATE_NO_WINDOW', 0)
        if p['engine'] == 'rustingstrata':
            env['STRATA_NO_UPDATE_CHECK'] = '1'
        if llama:
            signature = (exe, Path(exe).stat().st_mtime_ns)
            if signature not in _TIERED_HELP:
                r = subprocess.run([exe, '--help'], capture_output=True, text=True, errors='replace', timeout=15, env=env, creationflags=flags)
                if not _help_ok(r.returncode, r.stdout + r.stderr):
                    raise ValueError('llama-server не запускается: проверьте DLL и совместимость сборки')
                _TIERED_HELP[signature] = r.stdout + r.stderr
            helptext = _TIERED_HELP[signature]
            if '--load-mode' in helptext:
                cmd = [a for a in cmd if a not in ('--no-mmap', '--mlock')]        # новые сборки: один режим вместо флагов
                cmd += ['--load-mode', _load_mode(p['disk_offload'], p['mlock'])]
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
            if _fit_takes_value(helptext):
                cmd += ['--fit', 'off']
            # флаг из профиля, которого эта сборка не знает: понятный отказ вместо мгновенного падения процесса
            for flag in ('--flash-attn', '--cache-type-k', '--cache-type-v', '--split-mode', '--tensor-split', '--reasoning',
                         '--batch-size', '--ubatch-size', '--main-gpu', '--seed', '--cache-ram', '--mlock', '--mmproj', '--model-draft'):
                if flag in cmd and flag not in helptext:
                    raise ValueError('Эта сборка движка не поддерживает ' + flag)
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
            proc = subprocess.Popen(cmd, stdout=stream, stderr=subprocess.STDOUT, env=env, cwd=plan.get('cwd'),
                                    creationflags=flags, start_new_session=not IS_WIN)
        # у TabbyAPI нет флага имени: модель в его API называется по каталогу
        served = Path(p['model_path']).name if p['engine'] == 'exllamav3' else p['alias']
        run = {'engine': p['engine'], 'port': p['port'], 'pid': proc.pid, 'state': 'loading', 'model': served, 'endpoint': plan['endpoint'],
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
            if IS_WIN:
                _kill_pid_tree(proc.pid)                # terminate на Windows убивает только родителя: дочерний сервер держал бы порт
            else:
                proc.terminate()
            try:
                proc.wait(10)
            except subprocess.TimeoutExpired:
                proc.kill()
                proc.wait(5)
        run['state'] = 'stopped'
        _wait_port_free(int(port), 5)
    return {'port': int(port), 'state': 'stopped'}


def tiered_close():
    for port in list(_TIERED_RUNS):
        try:
            tiered_stop(port)
        except (OSError, ValueError):
            pass



atexit.register(tiered_close)


# ---------------------------------------------------------------------------
# Пакет «Инструменты» (hub_toolbox) на узле. Папка hub_toolbox лежит рядом с
# агентом и доставляется обновлением (архив hub_toolbox.zip в релизе); без неё
# агент работает как раньше — действия отвечают понятной ошибкой.
# ---------------------------------------------------------------------------
TOOLBOX_NOT_INSTALLED = "на узле нет пакета инструментов (папки hub_toolbox рядом с агентом) — обновите агента"
# Сумма сырых байт файлов одного toolbox_run: в base64 (~4/3) плюс JSON-оболочка обязаны
# уложиться в предел тела запроса /exec (EXEC_MAX_BODY = 1 МБ).
TOOLBOX_MAX_FILES_BYTES = 512 * 1024
# Выходные файлы одного запуска: ответ агента уходит хабу целиком одним JSON.
TOOLBOX_MAX_OUTPUT_BYTES = 8 * 1024 * 1024


def _toolbox_pkg():
    """hub_toolbox рядом с агентом или None. sys.path[0] — каталог агента, поэтому импорт ленивый:
    без папки агент запускается и работает как раньше."""
    try:
        import hub_toolbox
        import hub_toolbox.core
        import hub_toolbox.runner
        return hub_toolbox
    except ImportError:
        return None


def _toolbox_unpack(zip_bytes):
    """Распаковать hub_toolbox.zip в каталог агента. Только имена вида hub_toolbox/<файл> — защита от zip-slip.
    -> число файлов. ValueError — архив подозрительный."""
    dest = _AGENT_DIR
    if os.path.isfile(os.path.join(dest, "hub_server.py")):
        return 0        # агент запущен из папки самого хаба: там пакет полный, урезанной поставкой его не заменяем
    with zipfile.ZipFile(io.BytesIO(zip_bytes)) as z:
        names = [n for n in z.namelist() if not n.endswith("/")]
        if not names or len(names) > 500:
            raise ValueError("архив пакета инструментов пуст или слишком велик")
        for n in names:
            parts = n.replace("\\", "/").split("/")
            if len(parts) < 2 or parts[0] != "hub_toolbox" or any(p in ("", ".", "..") for p in parts):
                raise ValueError("в архиве пакета инструментов недопустимое имя: " + n[:80])
        folder = os.path.join(dest, "hub_toolbox")
        if os.path.isdir(folder):
            shutil.rmtree(folder, ignore_errors=True)
        for n in names:
            target = os.path.join(dest, *n.replace("\\", "/").split("/"))
            os.makedirs(os.path.dirname(target), exist_ok=True)
            with z.open(n) as src, open(target, "wb") as dst:
                shutil.copyfileobj(src, dst)
    return len(names)


def _toolbox_unpack_if_needed():
    """При старте агента: если hub_toolbox.zip рядом свежее папки hub_toolbox — распаковать (архив из поставки)."""
    zpath = os.path.join(_AGENT_DIR, TOOLBOX_BUNDLE)
    try:
        if not os.path.isfile(zpath):
            return
        zmt = os.path.getmtime(zpath)
        folder = os.path.join(_AGENT_DIR, "hub_toolbox")
        if os.path.isdir(folder) and os.path.getmtime(folder) >= zmt:
            return
        with open(zpath, "rb") as f:
            n = _toolbox_unpack(f.read())
        print("[*] распакован пакет инструментов hub_toolbox (%d файлов)" % n, flush=True)
    except Exception as e:
        print("[!] hub_toolbox.zip не распакован: %s" % e, file=sys.stderr, flush=True)


def _toolbox_clean_name(raw):
    name = os.path.basename(str(raw or "").replace("\\", "/")).strip()[:120]
    if not name or "\x00" in name or any(ord(c) < 32 or ord(c) == 127 for c in name):
        raise ValueError("некорректное имя файла")
    return name


def _toolbox_file_arg(spec, budget):
    """{"name", "b64"} -> FileArg; суммарный предел сырых байт — budget[0] (под предел тела /exec)."""
    if not isinstance(spec, dict) or set(spec) - {"name", "b64"} or not isinstance(spec.get("b64"), str):
        raise ValueError("файл задаётся объектом {\"name\", \"b64\"}")
    b64 = spec["b64"]
    limit_kb = TOOLBOX_MAX_FILES_BYTES // 1024
    if len(b64) > (budget[0] * 4) // 3 + 64:
        raise ValueError("общий размер файлов превышает %d КБ (предел тела запроса /exec)" % limit_kb)
    try:
        raw = base64.b64decode(b64, validate=True)
    except (ValueError, TypeError):
        raise ValueError("содержимое файла не является корректным base64") from None
    if len(raw) > budget[0]:
        raise ValueError("общий размер файлов превышает %d КБ (предел тела запроса /exec)" % limit_kb)
    budget[0] -= len(raw)
    return _toolbox_pkg().FileArg(_toolbox_clean_name(spec.get("name")), raw)


def _toolbox_run(args):
    """toolbox_run: выполнить инструмент пакета в отдельном процессе (hub_toolbox.runner.run)."""
    pkg = _toolbox_pkg()
    if pkg is None:
        return {"ok": False, "error": TOOLBOX_NOT_INSTALLED}
    try:
        tool = pkg.get(str(args.get("tool") or "").strip())
    except pkg.core.ToolError as e:
        return {"ok": False, "error": str(e)}
    role = str(args.get("role") or "user")
    if not pkg.core.allowed(tool, role):
        return {"ok": False, "error": "инструмент «%s» недоступен роли «%s» на узле" % (tool.id, role)}
    raw_args = args.get("args")
    if raw_args is None:
        raw_args = {}
    if not isinstance(raw_args, dict):
        return {"ok": False, "error": "args должен быть объектом"}
    raw_files = args.get("files")
    if raw_files is None:
        raw_files = {}
    if not isinstance(raw_files, dict):
        return {"ok": False, "error": "files должен быть объектом {имя параметра: список файлов}"}
    known = {p.name for p in tool.params}
    unknown = (set(raw_args) | set(raw_files)) - known
    if unknown:
        return {"ok": False, "error": "Лишние поля: " + ", ".join(sorted(map(str, unknown))[:5])}
    budget = [TOOLBOX_MAX_FILES_BYTES]
    resolved = {}
    try:
        for p in tool.params:
            if p.name in raw_files:
                specs = raw_files[p.name]
                if not isinstance(specs, list) or not 1 <= len(specs) <= pkg.core.MAX_FILES:
                    return {"ok": False, "error": "«%s»: приложите от 1 до %d файлов" % (p.label, pkg.core.MAX_FILES)}
                items = [_toolbox_file_arg(s, budget) for s in specs]
                resolved[p.name] = items[0] if p.type == "file" else items
            elif p.name in raw_args:
                resolved[p.name] = raw_args[p.name]
    except ValueError as e:
        return {"ok": False, "error": str(e)}
    t0 = time.monotonic()
    answer = pkg.runner.run(tool.id, resolved, role)
    duration_ms = max(0, int(round((time.monotonic() - t0) * 1000)))
    if not answer.get("ok"):
        return {"ok": False, "error": str(answer.get("error") or "инструмент завершился с ошибкой"),
                "tool": tool.id, "duration_ms": duration_ms}
    raw_out = list(answer.get("files") or [])
    if sum(len(d) for _, d in raw_out) > TOOLBOX_MAX_OUTPUT_BYTES:
        return {"ok": False, "error": "выходные файлы превышают предел %d МБ" % (TOOLBOX_MAX_OUTPUT_BYTES // 1048576),
                "tool": tool.id}
    out = {"tool": tool.id, "text": answer.get("text", ""), "data": answer.get("data"), "duration_ms": duration_ms,
           "files": [{"name": str(n), "size": len(d), "b64": base64.b64encode(d).decode("ascii")} for n, d in raw_out]}
    if answer.get("table"):
        out["table"] = answer["table"]
    return {"ok": True, "output": out}


def _toolbox_catalog(args):
    """toolbox_catalog: каталог инструментов пакета, доступных роли на этом узле."""
    pkg = _toolbox_pkg()
    if pkg is None:
        return {"ok": False, "error": TOOLBOX_NOT_INSTALLED}
    role = str(args.get("role") or "user")
    return {"ok": True, "output": {"tools": pkg.catalog(role), "categories": list(pkg.CATEGORIES)}}


def _release_extra_files(raw, peer_ip=None):
    """Дополнительные файлы обновления от хаба (v1 self_update): {"имя": {"url", "sha256"}} -> {имя: bytes}.
    Имя — только из RELEASE_FILES (кроме самого агента), адрес и хэш проверяются. ValueError — отказ."""
    out = {}
    if not raw:
        return out
    if not isinstance(raw, dict) or len(raw) > len(RELEASE_FILES):
        raise ValueError("слишком много файлов в обновлении")
    for name, spec in raw.items():
        if name not in RELEASE_FILES or name == "node_agent.py":
            raise ValueError("недопустимый файл обновления: %s" % name)
        if not isinstance(spec, dict):
            raise ValueError("файл %s: нужен объект {url, sha256}" % name)
        url, sha = str(spec.get("url") or ""), str(spec.get("sha256") or "").lower()
        if not re.match(r"^https?://", url) or not re.fullmatch(r"[0-9a-f]{64}", sha):
            raise ValueError("файл %s: нужны url (http/https) и sha256 (64 hex)" % name)
        try:
            data = _fetch_update(url, peer_ip)
        except Exception as e:
            raise ValueError("не удалось скачать %s: %s" % (name, e)) from None
        if hashlib.sha256(data).hexdigest() != sha:
            raise ValueError("файл %s не совпал с хэшем — обновление отменено" % name)
        out[name] = data
    return out


def _install_missing_release_files(raw, peer_ip=None):
    """Агент уже нужной сборки: дописать рядом с ним файлы релиза (кроме архива инструментов), которых нет или которые
    отличаются от присланного sha256. Проверки те же, что в _release_extra_files. -> список записанных имён."""
    if not raw:
        return []
    if not isinstance(raw, dict):
        raise ValueError("files: нужен объект")
    need = {}
    for name, spec in raw.items():
        if name == TOOLBOX_BUNDLE or not isinstance(spec, dict):
            continue
        path = os.path.join(os.path.dirname(AGENT_FILE), name)
        try:
            with open(path, "rb") as f:
                if hashlib.sha256(f.read()).hexdigest() == str(spec.get("sha256") or "").lower():
                    continue
        except OSError:
            pass
        need[name] = spec
    got = _release_extra_files(need, peer_ip)
    _install_release_files(got)
    return sorted(got)


def _install_release_files(got):
    """Записать файлы релиза/обновления рядом с агентом, кроме самого node_agent.py;
    hub_toolbox.zip распаковывается в папку hub_toolbox рядом с агентом."""
    me = AGENT_FILE
    for name, data in got.items():
        if name == "node_agent.py":
            continue
        if name == TOOLBOX_BUNDLE:
            _toolbox_unpack(data)
            continue
        path = os.path.join(os.path.dirname(me), name)
        if os.path.exists(path):
            shutil.copy2(path, path + ".bak")
        with open(path + ".new", "wb") as f:
            f.write(data)
        os.replace(path + ".new", path)


_NET_SPEED_LOCK = threading.Lock()


def net_speed_start(args, peer):
    """Один TCP-поток только с IP подписавшего хаба; пропуск живёт не более 15 секунд.

    Не читает диски и не передаёт трафик пользователя: только нулевые байты.
    Порт закрывается при halt, ошибке, исчерпании времени или объёма.
    """
    count = args.get('bytes', 16 * 1024 * 1024)
    if set(args) - {'bytes'} or type(count) is not int or not 65536 <= count <= 16*1024*1024:
        raise ValueError('Объём теста: от 64 КиБ до 16 МиБ')
    expected = ipaddress.ip_address(peer)
    if not (expected.is_loopback or expected.version == 4 and any(expected in ipaddress.ip_network(n) for n in
            ('10.0.0.0/8', '172.16.0.0/12', '192.168.0.0/16', '100.64.0.0/10'))):
        raise ValueError('Измерение доступно только хабу в частной сети')
    if not _NET_SPEED_LOCK.acquire(blocking=False):
        raise ValueError('Измеритель скорости уже занят')
    listener = None
    try:
        family = socket.AF_INET6 if expected.version == 6 else socket.AF_INET
        # UDP connect здесь только выбирает локальный адрес маршрута, байты не отправляются.
        with socket.socket(family, socket.SOCK_DGRAM) as route:
            route.connect((str(expected), 9))
            bind = route.getsockname()[0]
        listener = socket.socket(family, socket.SOCK_STREAM)
        listener.bind((bind, 0))
        listener.listen(2);listener.settimeout(.25)
        token = os.urandom(32).hex()
        deadline = time.monotonic() + 15
        port = listener.getsockname()[1]
        def check(sock):
            if _HALT['active'] or time.monotonic() >= deadline:
                raise ValueError('Измерение остановлено или превысило 15 секунд')
            sock.settimeout(min(.25, deadline-time.monotonic()))
        def read(sock, n):
            data = bytearray()
            while len(data) < n:
                check(sock)
                try:
                    chunk = sock.recv(min(65536, n-len(data)))
                except socket.timeout:
                    continue
                if not chunk:
                    raise ValueError('Поток прерван')
                data.extend(chunk)
            return bytes(data)
        def send(sock, data):
            offset = 0
            while offset < len(data):
                check(sock)
                try:
                    offset += sock.send(data[offset:offset+65536])
                except socket.timeout:
                    continue
        def work():
            try:
                while True:
                    check(listener)
                    try:
                        conn, remote = listener.accept()
                    except socket.timeout:
                        continue
                    with conn:
                        if ipaddress.ip_address(remote[0]) != expected:
                            continue
                        conn.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
                        if not hmac.compare_digest(read(conn, 64), token.encode('ascii')):
                            continue
                        send(conn, b'OK')
                        if read(conn, 4) != b'PING':
                            raise ValueError('Неверный запрос RTT')
                        send(conn, b'PING')
                        read(conn, count);send(conn, b'UP')
                        if read(conn, 2) != b'GO':
                            raise ValueError('Неверное направление потока')
                        send(conn, b'\0' * count)
                        break
                actions_log('net_speed_done', {'bytes_each': count}, {'ok': True})
            except (OSError, ValueError):
                actions_log('net_speed_stopped', {}, {'ok': False, 'error': 'Измерение остановлено'})
            finally:
                listener.close();_NET_SPEED_LOCK.release()
        threading.Thread(target=work, daemon=True, name='net-speed').start()
        return {'port': port, 'token': token, 'bytes': count, 'expires_s': 15}
    except Exception:
        if listener is not None:
            listener.close()
        _NET_SPEED_LOCK.release()
        raise


# ---------------------------------------------------------------------------
# keep_awake: узел не засыпает, пока работает агент. Команда фиксированная, аргументов от хаба в неё не попадает.
# ---------------------------------------------------------------------------
_KEEP = {"proc": None, "stop": None, "timer": None, "since": "", "until": 0.0, "method": "", "path": None}
_KEEP_LOCK = threading.Lock()
_ES_CONTINUOUS, _ES_SYSTEM, _ES_DISPLAY = 0x80000000, 0x00000001, 0x00000002


def _keep_supported():
    if IS_WIN:
        return "SetThreadExecutionState"
    if sys.platform == "darwin":
        return "caffeinate" if shutil.which("caffeinate") else ""
    if sys.platform.startswith("linux"):
        return "systemd-inhibit" if shutil.which("systemd-inhibit") and shutil.which("tail") else ""
    return ""


def _keep_save(on):
    if not _KEEP["path"]:
        return
    try:
        with open(_KEEP["path"], "w", encoding="utf-8") as f:
            json.dump({"on": bool(on), "until": _KEEP["until"]}, f)
    except OSError:
        pass


def _keep_hold_windows(stop):
    ctypes.windll.kernel32.SetThreadExecutionState(_ES_CONTINUOUS | _ES_SYSTEM | _ES_DISPLAY)
    stop.wait()
    ctypes.windll.kernel32.SetThreadExecutionState(_ES_CONTINUOUS)


def _keep_release():
    """Снять удержание (под _KEEP_LOCK)."""
    if _KEEP["timer"]:
        _KEEP["timer"].cancel()
    if _KEEP["stop"]:
        _KEEP["stop"].set()
    proc = _KEEP["proc"]
    if proc and proc.poll() is None:
        with contextlib.suppress(Exception):
            proc.terminate()
    _KEEP.update(proc=None, stop=None, timer=None, since="", until=0.0, method="")


def _keep_active():
    if _KEEP["stop"] and not _KEEP["stop"].is_set():
        return True
    proc = _KEEP["proc"]
    return bool(proc and proc.poll() is None)


def keep_awake(args):
    mode = str((args or {}).get("mode") or "status")
    if mode not in ("status", "on", "off"):
        return {"ok": False, "error": "mode must be status|on|off"}
    method = _keep_supported()
    with _KEEP_LOCK:
        if mode == "on":
            if not method:
                return {"ok": False, "error": "на этой системе удержание от сна не поддерживается (нужен caffeinate / systemd-inhibit)"}
            hours = 0.0
            if (args or {}).get("hours") not in (None, "", 0):
                try:
                    hours = float(args["hours"])
                except (TypeError, ValueError):
                    return {"ok": False, "error": "hours: число от 0.1 до 168"}
                if not 0.1 <= hours <= 168:
                    return {"ok": False, "error": "hours: число от 0.1 до 168"}
            _keep_release()
            if IS_WIN:
                _KEEP["stop"] = threading.Event()
                threading.Thread(target=_keep_hold_windows, args=(_KEEP["stop"],), daemon=True, name="keep_awake").start()
            else:
                pid = str(os.getpid())
                cmd = ["caffeinate", "-dimsu", "-w", pid] if method == "caffeinate" else \
                      ["systemd-inhibit", "--what=sleep:idle", "--who=BlackFox", "--why=keep_awake", "--mode=block",
                       "tail", "--pid=" + pid, "-f", "/dev/null"]
                try:
                    _KEEP["proc"] = subprocess.Popen(cmd, stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
                except OSError as exc:
                    return {"ok": False, "error": "не удалось запустить %s: %s" % (method, exc)}
            _KEEP["method"], _KEEP["since"] = method, time.strftime("%Y-%m-%dT%H:%M:%S")
            if hours:
                _KEEP["until"] = time.time() + hours * 3600
                timer = threading.Timer(hours * 3600, lambda: keep_awake({"mode": "off"}))
                timer.daemon = True
                _KEEP["timer"] = timer
                timer.start()
            _keep_save(True)
        elif mode == "off":
            _keep_release()
            _keep_save(False)
        active = _keep_active()
        out = {"active": active, "supported": bool(method), "method": _KEEP["method"] or method, "since": _KEEP["since"],
               "until": time.strftime("%Y-%m-%dT%H:%M:%S", time.localtime(_KEEP["until"])) if _KEEP["until"] else ""}
    return {"ok": mode != "on" or active, "output": out, **({} if mode != "on" or active else {"error": "удержание не запустилось"})}


def keep_awake_restore(path):
    """При старте агента: если удержание было включено и срок не вышел — включить снова."""
    _KEEP["path"] = path
    try:
        with open(path, encoding="utf-8") as f:
            saved = json.load(f)
    except (OSError, ValueError):
        return
    if not isinstance(saved, dict) or not saved.get("on"):
        return
    until = float(saved.get("until") or 0)
    if until and until <= time.time():
        return
    hours = (until - time.time()) / 3600 if until else 0
    res = keep_awake({"mode": "on", "hours": max(hours, 0.1)} if hours else {"mode": "on"})
    print("[*] удержание от сна восстановлено" if res.get("ok") else "[!] удержание от сна не восстановилось: %s" % res.get("error"))


def run_action(action, args=None, local=False, peer=None):
    """Executes one whitelisted action. Returns {"ok": bool, "output": str|obj, "error": str}.
    local=True — вызов из процесса хаба на его же машине (без сетевого запроса); по сети флаг никогда не ставится.
    peer — адрес, приславший подписанную команду (для self_update с самоподписанным сертификатом хаба)."""
    args = args or {}
    if not local:
        halt_refresh()
        if _HALT["active"] and halt_blocks(action):
            # исполнение на узле остановлено (хабом или человеком на узле): чтение и телеметрия работают
            res = {"ok": False, "error": "halted", "halted": True, "since": _HALT["since"], "reason": _HALT["reason"]}
            actions_log(action, args, res)
            return res
        item = policy_item(action)
        if item and item in policy_load():
            # добровольное ограничение человека на узле (ADR L4): хаб его не снимает
            res = {"ok": False, "error": "restricted_on_node", "restricted": item,
                   "message": "на этом узле возможность «%s» выключена его владельцем" % item}
            actions_log(action, args, res)
            return res
        res = _run_action(action, args, local, peer)
        if item or action in HALT_ACTIONS:
            actions_log(action, args, res)                  # в журнал — то, что исполняет или меняет, не чтение
        return res
    return _run_action(action, args, local, peer)


_ENGINE_ACTIONS = ("runtime_start", "runtime_stop", "lms_load", "lms_unload", "lms_server", "llama_server_start",
                   "llama_server_stop", "ollama_load", "ollama_unload")


def _run_action(action, args, local=False, peer=None):
    if action in _ENGINE_ACTIONS:
        hello_soon(3, 20, 60)                      # смена движка: хаб получает новый список портов, не дожидаясь минуты
    try:
        if action == 'net_speed':
            if local or not has_creds() or not peer:
                return {'ok': False, 'error': 'Для измерения нужна подписанная команда удалённого хаба'}
            return {'ok': True, 'output': net_speed_start(args, peer)}
        if action.startswith("runtime_"):
            if not local and not has_creds():
                return {"ok": False, "error": "runtime requires a signed hub command"}
            if action == "runtime_status":
                return {"ok": True, "output": tiered_status()}
            if action == "runtime_plan":
                return {"ok": True, "output": tiered_plan(args)}
            if action == "runtime_start":
                result = tiered_start(args)
                LLM_PROXY_PORTS.add(int(result.get("port") or args.get("port") or 1237))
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
            if not local and not has_creds():
                return {"ok": False, "error": "Dev Mode доступен только по подписанному каналу хаба (узел не спарен / нет секрета кластера)"}
            return run_gui_action(action, args)
        if action == "shell":
            if no_shell():
                return {"ok": False, "error": NO_SHELL_ERROR}
            if not local and not has_creds():
                return {"ok": False, "error": "выполнение команд доступно только по подписанному каналу (узел не спарен / нет секрета кластера)"}
            return run_shell(args.get("shell"), args.get("command"), args.get("timeout") or 120)
        if action == "self_update":
            if no_shell():                             # ревью Э0 (C4): новый код агента снял бы NO_SHELL — обновлять вручную
                return {"ok": False, "error": NO_SHELL_ERROR + ": самообновление ставит любой код — обновите агента вручную на узле"}
            if local or not has_creds():
                return {"ok": False, "error": "самообновление — только по подписанному каналу хаба"}
            if not _SELF_UPDATE_LOCK.acquire(blocking=False):      # NS6-5: два обновления делили бы .new и .bak
                return {"ok": False, "error": "обновление уже идёт"}
            try:
                if RELEASE_PUB:                        # Э5: узел с закреплённым ключом релиза принимает только подписанный релиз
                    if not args.get("manifest"):
                        return {"ok": False, "error": "узел принимает только подписанные релизы: опубликуйте релиз на хабе"}
                    urls = args.get("urls") if isinstance(args.get("urls"), dict) else {}
                    if args.get("url") and "node_agent.py" not in urls:
                        urls = dict(urls, **{"node_agent.py": str(args.get("url"))})
                    return self_update_release(args.get("manifest"), args.get("sig"), urls, peer_ip=peer)
                extra = {"files": args["files"]} if args.get("files") else {}     # без доп. файлов — вызов как раньше
                return self_update(str(args.get("url") or ""), str(args.get("sha256") or "").lower(), peer_ip=peer, **extra)
            finally:
                _SELF_UPDATE_LOCK.release()
        if action == "enroll_v2":
            if local or not AGENT_SECRET:
                return {"ok": False, "error": "перевод на v2 — только подписанной командой хаба"}
            return enroll_v2(args, peer=peer)
        if action == "finalize_v2":
            if local or not NODE_CREDS:
                return {"ok": False, "error": "финализация — только командой хаба узлу с личностью"}
            return finalize_v2()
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
            why = lms_model_problem(model)
            if why:
                return {"ok": False, "error": why}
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
            if args.get("auto"):
                cmd.append("--auto")
            if args.get("mtp"):
                cmd.append("--speculative-draft-mtp")
            if args.get("draft_max"):
                cmd += ["--speculative-draft-max-tokens", str(int(args["draft_max"]))]
            rc, out, err = lms(cmd, timeout=600)
            _cache.pop("lms_ps", None)
            return {"ok": rc == 0, "output": _clean(out), "error": _clean(err) if rc != 0 else ""}
        if action == "lms_estimate":
            model = str(args.get("model") or "").strip()
            if not lms_arg_ok(model):
                return {"ok": False, "error": "model required (не может начинаться с '-')"}
            why = lms_model_problem(model)
            if why:
                return {"ok": False, "error": why}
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
        if action == "keep_awake":
            return keep_awake(args)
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
            if not local and not has_creds():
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
            LLM_PROXY_PORTS.add(port)             # хаб достаёт до него через контур (/llm/<порт>)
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
        if action == "engines":
            return {"ok": True, "output": engines_status()}
        if action.startswith("ollama_"):
            return ollama_action(action[7:], args)
        if action == "engine_options":
            engine = str(args.get("engine") or "")
            return {"ok": True, "output": {"engine": engine, "options": engine_options(engine)}}
        if action == "engine_install":
            if no_shell():
                return {"ok": False, "error": NO_SHELL_ERROR + ": установка движка запускает программы"}
            if not local and not has_creds():
                return {"ok": False, "error": "установка движка — только по подписанной команде хаба"}
            job = downloads.start("engine:" + str(args.get("engine") or ""), engine_install=True)
            return {"ok": not job.get("error"), "output": job, "error": job.get("error", "")}
        if action == "download":
            job = downloads.start(args.get("source"), args.get("dest_subdir", ""), args.get("sha256", ""))
            return {"ok": not job.get("error"), "output": job, "error": job.get("error", "")}
        if action == "download_cancel":
            return {"ok": downloads.cancel(str(args.get("id") or "")), "output": "cancel requested"}
        if action in ("toolbox_run", "toolbox_catalog"):
            if not local and not has_creds():
                return {"ok": False, "error": "пакет инструментов — только по подписанному каналу хаба (узел не спарен / нет секрета кластера)"}
            return _toolbox_run(args) if action == "toolbox_run" else _toolbox_catalog(args)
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

SIG_WINDOW_S = 600          # how far a request timestamp may drift (07.12: 120 → 600 по слову владельца — у узла 3070 часы уходят на 2+ мин; nonce хранятся 2×окно, повтор по-прежнему отсекается)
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


# ---------------------------------------------------------------------------
# Bastion Э2 (ADR L2, L3): личность узла и подпись v2.
# У каждого узла свой ключ K_node, выведенный хабом из мастер-ключа: утечка ключа одного узла не даёт подписывать
# команды остальным (C2). В подписи — имя узла, версия ключа и направление: запрос хаба нельзя предъявить другому
# узлу или вернуть хабу как ответ. Примитивы лежат здесь, а не в отдельном модуле: агент доставляется на узел одним
# файлом, а хаб и так берёт подпись из node_agent.
# ---------------------------------------------------------------------------
NODE_ID_RE = re.compile(r"^[a-z0-9_]{1,32}$")
NONCE2_RE = re.compile(r"^[A-Za-z0-9_\-]{22}$")       # 16 байт, base64url без «=»
NODE_CREDS = {}      # {"node_id", "kver", "k_node": bytes, ["kver_prev", "k_node_prev": bytes, "prev_until"], "v1_disabled"}


def derive_k_node(master, node_id, kver):
    """K_node = HMAC-SHA256(node_master_v2, "bfx2/node/<node_id>/<kver>"). master — bytes."""
    return hmac.new(master, ("bfx2/node/%s/%d" % (node_id, int(kver))).encode("utf-8"), hashlib.sha256).digest()


def k_dir(k_node, direction):
    """Ключ направления: "h2n" (хаб → узел) или "n2h" (узел → хаб)."""
    if direction not in ("h2n", "n2h"):
        raise ValueError("direction: h2n | n2h")
    return hmac.new(k_node, direction.encode("ascii"), hashlib.sha256).digest()


def canonical_v2(direction, node_id, kver, method, target, ts, nonce, body=b""):
    """Каноническая строка BFX2. target — путь и запрос ровно как в строке запроса (query входит в подпись)."""
    if isinstance(body, str):
        body = body.encode("utf-8")
    parts = ["BFX2", direction, str(node_id), str(int(kver)), method.upper(), target, str(ts), str(nonce),
             hashlib.sha256(body or b"").hexdigest()]
    return chr(10).join(parts).encode("utf-8")


def sign_headers_v2(k_node, node_id, kver, method, target, body=b"", direction="h2n", ts=None, nonce=None):
    ts = str(int(time.time())) if ts is None else str(ts)
    nonce = nonce or base64.urlsafe_b64encode(os.urandom(16)).decode().rstrip("=")
    sig = hmac.new(k_dir(k_node, direction), canonical_v2(direction, node_id, kver, method, target, ts, nonce, body),
                   hashlib.sha256).hexdigest()
    return {"X-BF-Node": str(node_id), "X-BF-Kver": str(int(kver)), "X-BF-Ts": ts, "X-BF-Nonce": nonce, "X-BF-Sig2": sig}


def verify_signature_v2(creds, method, target, body, headers, direction="h2n", remember=True):
    """-> (ok, reason). creds — NODE_CREDS узла. Отказ: чужое имя узла, неизвестная версия ключа, устаревшая метка
    времени, повтор nonce, неверная подпись."""
    node, kver = headers.get("X-BF-Node") or "", headers.get("X-BF-Kver") or ""
    ts, nonce, sig = headers.get("X-BF-Ts") or "", headers.get("X-BF-Nonce") or "", headers.get("X-BF-Sig2") or ""
    if not (node and kver and ts and nonce and sig):
        return False, "нет подписи v2"
    if not creds or node != creds.get("node_id"):
        return False, "запрос подписан для другого узла"
    try:
        kver, drift = int(kver), abs(time.time() - int(ts))
    except ValueError:
        return False, "некорректные версия ключа или метка времени"
    if kver == creds.get("kver"):
        key = creds.get("k_node")
    elif kver == creds.get("kver_prev") and creds.get("k_node_prev") and time.time() < float(creds.get("prev_until") or 0):
        key = creds["k_node_prev"]                      # прежний ключ действует до конца срока замены (ротация, Э4)
    else:
        return False, "версия ключа %d не действует" % kver
    if drift > SIG_WINDOW_S:
        return False, f"метка времени устарела на {int(drift)} с (проверьте часы)"
    if not NONCE2_RE.match(nonce):
        return False, "некорректный nonce"
    expect = hmac.new(k_dir(key, direction), canonical_v2(direction, node, kver, method, target, ts, nonce, body),
                      hashlib.sha256).hexdigest()
    if not hmac.compare_digest(expect, sig):
        return False, "подпись не совпадает"
    if remember:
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


def request_key(creds, headers):
    """Ключ, которым подписан принятый запрос v2 (текущий или прежний на срок замены): тем же ключом узел подпишет ответ —
    иначе хаб, ещё не перешедший на новый ключ после оборванной ротации, не смог бы проверить ответ."""
    try:
        kver = int(headers.get("X-BF-Kver") or "")
    except ValueError:
        return creds.get("k_node")
    return creds.get("k_node_prev") if kver == creds.get("kver_prev") and kver != creds.get("kver") else creds.get("k_node")


def resp_signature(k_node, nonce, status, body=None):
    """Подпись ответа узла (M5): HMAC(K_n2h, "BFX2R\n<nonce запроса>\n<status>\n<sha256 тела>"); у потока вместо
    хэша тела — слово stream (целостность самого потока даёт mTLS контура)."""
    tail = "stream" if body is None else hashlib.sha256(body or b"").hexdigest()
    msg = chr(10).join(["BFX2R", str(nonce), str(int(status)), tail]).encode("utf-8")
    return hmac.new(k_dir(k_node, "n2h"), msg, hashlib.sha256).hexdigest()


# ---- Kill-switch на узле (ADR L4): хаб командой /halt останавливает всё исполнение на узле; телеметрия и чат
# с LLM продолжают работать. Снимается только подписанной командой /resume. Состояние переживает перезапуск агента.
HALT_ACTIONS = ("net_speed", "shell", "llama_server_start", "runtime_start", "download", "self_update", "delete_model",
                "ollama_load", "ollama_delete", "engine_install", "toolbox_run", "lms_load", "lms_server")
_HALT = {"active": False, "since": "", "by": "", "reason": ""}
_halt_file = {"path": None}


def halt_blocks(action):
    """Действие исполняет или меняет что-то на узле — при остановке не выполняется. Чтение и телеметрия не входят."""
    action = str(action or "")
    return action in HALT_ACTIONS or action.startswith("gui_") or action.startswith("custom:")


def _halt_save():
    if not _halt_file["path"]:
        return
    try:
        tmp = _halt_file["path"] + ".tmp"
        with open(tmp, "w", encoding="utf-8") as f:
            json.dump(_HALT, f, ensure_ascii=False)
        os.replace(tmp, _halt_file["path"])
    except OSError as e:
        print("[!] состояние остановки не сохранено: %s" % e, file=sys.stderr)


def halt_load(path):
    """Файл состояния остановки. Нечитаемый файл считается остановкой: лучше не исполнять, чем исполнить после сбоя."""
    _halt_file["path"] = path
    try:
        with open(path, encoding="utf-8") as f:
            raw = json.load(f)
        _HALT.update(active=bool(raw.get("active")), since=str(raw.get("since") or ""), by=str(raw.get("by") or "")[:60],
                     reason=str(raw.get("reason") or "")[:200])
    except FileNotFoundError:
        pass
    except (OSError, ValueError, AttributeError):
        _HALT.update(active=True, since=time.strftime("%Y-%m-%dT%H:%M:%S"), by="agent", reason="файл состояния остановки не читается")


def halt_set(active, by="hub", reason=""):
    if active:
        if not _HALT["active"]:
            _HALT.update(active=True, since=time.strftime("%Y-%m-%dT%H:%M:%S"))
        _HALT.update(by=str(by)[:60], reason=str(reason)[:200])
    else:
        _HALT.update(active=False, since="", by=str(by)[:60], reason="")
    _halt_save()
    return dict(_HALT)


def has_creds():
    """Узел зачислен: есть общий секрет кластера или личность v2. Исполнение по сети разрешено только зачисленному узлу;
    узел, переведённый на v2, общего секрета не имеет — и все возможности у него остаются."""
    return bool(AGENT_SECRET) or bool(NODE_CREDS)


# ---- хранение личности узла (Bastion Э3в, ADR L8): на Windows ключ узла шифруется DPAPI под учётной записью
# пользователя — файл, скопированный на другую машину или прочитанный другим пользователем, бесполезен. На Unix —
# права 0600. Формат защищённого файла: {"v": 2, "protected": "dpapi", "node_id", "blob": base64}.
def _dpapi(data, protect):
    """CryptProtectData / CryptUnprotectData через ctypes. -> bytes. OSError, если DPAPI недоступен или отказал."""
    import ctypes
    from ctypes import wintypes

    class Blob(ctypes.Structure):
        _fields_ = [("cbData", wintypes.DWORD), ("pbData", ctypes.POINTER(ctypes.c_char))]

    crypt32, kernel32 = ctypes.windll.crypt32, ctypes.windll.kernel32
    kernel32.LocalFree.argtypes = [ctypes.c_void_p]
    buf = ctypes.create_string_buffer(data, len(data))
    src, out = Blob(len(data), ctypes.cast(buf, ctypes.POINTER(ctypes.c_char))), Blob()
    entropy_raw = b"BlackFox node creds v2"
    ebuf = ctypes.create_string_buffer(entropy_raw, len(entropy_raw))
    entropy = Blob(len(entropy_raw), ctypes.cast(ebuf, ctypes.POINTER(ctypes.c_char)))
    fn = crypt32.CryptProtectData if protect else crypt32.CryptUnprotectData
    ok = fn(ctypes.byref(src), None, ctypes.byref(entropy), None, None, 0x1, ctypes.byref(out))      # 0x1 — без окон
    if not ok:
        raise OSError("DPAPI отказал (код %d)" % ctypes.GetLastError())
    try:
        return ctypes.string_at(out.pbData, out.cbData)
    finally:
        kernel32.LocalFree(ctypes.cast(out.pbData, ctypes.c_void_p))


def creds_protection():
    """Чем защищён файл личности на этой системе: "dpapi" (Windows) или "file" (права владельца)."""
    return "dpapi" if SYSTEM == "Windows" else "file"


def save_node_creds(path, creds, restrict=None):
    """Записать личность узла атомарно. На Windows содержимое шифруется DPAPI; если он недоступен — открытый файл
    с правами владельца (и это видно в поле protection ответа). restrict(path) — ограничение прав (shield._restrict).
    -> "dpapi" | "file"."""
    plain = json.dumps(creds).encode("utf-8")
    method, payload = "file", plain
    if creds_protection() == "dpapi":
        try:
            blob = _dpapi(plain, True)
            payload = json.dumps({"v": 2, "protected": "dpapi", "node_id": creds.get("node_id"),
                                  "blob": base64.b64encode(blob).decode("ascii")}).encode("utf-8")
            method = "dpapi"
        except (OSError, AttributeError, ImportError) as e:
            print("[!] DPAPI недоступен (%s) — личность узла сохранена файлом с правами владельца" % e, file=sys.stderr)
    tmp = str(path) + ".new"
    with open(tmp, "wb"):
        pass
    if restrict:
        restrict(tmp)                                   # права — на пустой файл, потом запись
    elif SYSTEM != "Windows":
        os.chmod(tmp, 0o600)
    with open(tmp, "wb") as f:
        f.write(payload)
        f.flush()
        os.fsync(f.fileno())
    os.replace(tmp, str(path))
    if restrict:
        restrict(str(path))
    elif SYSTEM != "Windows":
        os.chmod(str(path), 0o600)
    return method


# ---------------------------------------------------------------------------
# Политика узла и локальный журнал (ADR L4). Профиль узла всегда полный: хаб не может ни урезать узел, ни снять
# ограничение. Ограничить свой узел может только человек на нём — локальной командой `policy restrict …`; хаб видит
# ограничения, но команды записи политики у агента нет. Журнал actions.log показывает человеку на узле, что хаб
# делал на его машине; `pause` останавливает исполнение, пока он сам не снимет паузу.
# ---------------------------------------------------------------------------
POLICY_ITEMS = ("shell", "gui", "download", "llama", "self_update", "custom", "managed", "toolbox")
_policy = {"path": None, "mtime": None, "restrict": ()}
_actions_log = {"path": None}
ACTIONS_LOG_MAX = 2 * 1024 * 1024


def policy_item(action):
    """К какой возможности относится действие (для добровольных ограничений) или ""."""
    action = str(action or "")
    if action == "shell":
        return "shell"
    if action.startswith("custom:"):
        return "custom"
    if action.startswith("gui_"):
        return "gui"
    if action in ("download", "download_cancel"):
        return "download"
    if action in ("llama_server_start", "runtime_start", "ollama_load", "lms_load", "lms_server"):
        return "llama"
    if action in ("toolbox_run", "toolbox_catalog"):
        return "toolbox"
    return "self_update" if action == "self_update" else ""


def policy_load(path=None):
    """agent.json рядом с агентом: {"v": 2, "profile": "full", "restrict": [...]}. Нет файла — ограничений нет.
    Перечитывается при изменении: команда `policy` выполняется отдельным процессом."""
    path = path or _policy["path"]
    if not path:
        return ()
    _policy["path"] = path
    try:
        mtime = os.path.getmtime(path)
    except OSError:
        _policy.update(mtime=None, restrict=())
        return ()
    if mtime != _policy["mtime"]:
        try:
            with open(path, encoding="utf-8-sig") as f:
                raw = json.load(f)
            items = tuple(i for i in (raw.get("restrict") or []) if i in POLICY_ITEMS) if isinstance(raw, dict) else ()
        except (OSError, ValueError):
            items = POLICY_ITEMS          # нечитаемая политика — всё ограничено: человек на узле что-то запрещал
        _policy.update(mtime=mtime, restrict=items)
    return _policy["restrict"]


def policy_save(path, restrict):
    restrict = sorted(set(i for i in restrict if i in POLICY_ITEMS))
    tmp = path + ".new"
    with open(tmp, "w", encoding="utf-8") as f:
        json.dump({"v": 2, "profile": "full", "restrict": restrict}, f, ensure_ascii=False, indent=1)
    os.replace(tmp, path)
    _policy.update(path=path, mtime=None)
    return restrict


def halt_refresh():
    """Пауза, включённая человеком на узле отдельной командой, замечается работающим агентом по времени файла."""
    path = _halt_file["path"]
    if not path:
        return
    try:
        mtime = os.path.getmtime(path)
    except OSError:
        return
    if mtime != _halt_file.get("mtime"):
        _halt_file["mtime"] = mtime
        halt_load(path)


def actions_log(action, args, result):
    """Строка локального журнала: время, действие, аргументы без секретов и больших тел, итог."""
    path = _actions_log["path"]
    if not path:
        return
    safe = {}
    for k, v in (args or {}).items() if isinstance(args, dict) else ():
        if any(word in str(k).lower() for word in ("secret", "token", "password", "key", "sha")):
            safe[k] = "…"
        else:
            safe[k] = v if isinstance(v, (int, float, bool)) or v is None else str(v)[:300]
    row = {"ts": time.strftime("%Y-%m-%dT%H:%M:%S"), "action": str(action)[:60], "args": safe,
           "ok": bool(isinstance(result, dict) and result.get("ok")),
           "error": str((result or {}).get("error") or "")[:200] if isinstance(result, dict) else ""}
    try:
        if os.path.exists(path) and os.path.getsize(path) > ACTIONS_LOG_MAX:
            os.replace(path, path + ".1")
        with open(path, "a", encoding="utf-8", errors="replace") as f:
            f.write(json.dumps(row, ensure_ascii=False) + "\n")
    except OSError:
        pass


def node_cli(name, args):
    """Локальные команды человека на узле: policy show|restrict|unrestrict <что>, pause, resume, log [N]."""
    port = int(args[args.index("--port") + 1]) if "--port" in args and len(args) > args.index("--port") + 1 else 8766
    policy_path = os.path.join(_AGENT_DIR, "agent.json")
    if name == "policy":
        action = args[0] if args else "show"
        current = set(policy_load(policy_path))
        if action in ("restrict", "unrestrict"):
            items = [a for a in args[1:] if a in POLICY_ITEMS]
            if not items:
                print("BlackFox: укажите, что ограничить: " + ", ".join(POLICY_ITEMS), file=sys.stderr)
                return 2
            current = (current | set(items)) if action == "restrict" else (current - set(items))
            policy_save(policy_path, current)
        print("BlackFox: профиль узла — полный%s." % ("; ограничено вами: " + ", ".join(sorted(current)) if current else ", ограничений нет"))
        if "self_update" in current:
            print("  Самообновление выключено: узел не будет получать исправления безопасности.")
        return 0
    if name in ("pause", "resume"):
        halt_load(os.path.join(_AGENT_DIR, "halt.%d.json" % port))
        if name == "resume" and _HALT["active"] and _HALT["by"] == "hub":
            print("BlackFox: исполнение остановил хаб (kill-switch) — снять остановку может только владелец хаба.", file=sys.stderr)
            return 1
        halt_set(name == "pause", by="owner-on-node", reason="пауза на узле" if name == "pause" else "")
        print("BlackFox: исполнение на узле %s." % ("приостановлено. Телеметрия и чат с моделью работают" if name == "pause" else "возобновлено"))
        return 0
    path = os.path.join(_AGENT_DIR, "actions.log")
    count = int(args[0]) if args and args[0].isdigit() else 30
    try:
        with open(path, encoding="utf-8", errors="replace") as f:
            lines = f.readlines()[-count:]
    except OSError:
        lines = []
    if not lines:
        print("BlackFox: журнал действий пуст.")
    for line in lines:
        try:
            r = json.loads(line)
            print("%s  %-22s %s  %s" % (r.get("ts"), r.get("action"), "ок" if r.get("ok") else "отказ: " + str(r.get("error")),
                                         json.dumps(r.get("args"), ensure_ascii=False)[:160]))
        except ValueError:
            continue
    return 0


def load_node_creds(path):
    """Файл личности узла (creds.v2): {"v": 2, "node_id", "kver", "k_node": hex, …}. -> dict для NODE_CREDS.
    Ключ хранится в файле с правами владельца, не в окружении и не в аргументах (H8)."""
    with open(path, encoding="utf-8-sig") as f:
        raw = json.load(f)
    if isinstance(raw, dict) and raw.get("protected") == "dpapi":
        try:
            raw = json.loads(_dpapi(base64.b64decode(raw.get("blob") or ""), False).decode("utf-8"))
        except (OSError, AttributeError, ImportError, ValueError) as e:
            raise ValueError("файл личности узла защищён DPAPI и не расшифровывается под этой учётной записью: %s" % e)
    if not isinstance(raw, dict) or raw.get("v") != 2 or not NODE_ID_RE.match(str(raw.get("node_id") or "")):
        raise ValueError("файл личности узла: нужен объект v=2 с node_id")
    creds = {"node_id": raw["node_id"], "kver": int(raw["kver"]), "k_node": bytes.fromhex(raw["k_node"]),
             "v1_disabled": bool(raw.get("v1_disabled"))}
    if len(creds["k_node"]) != 32:
        raise ValueError("файл личности узла: k_node — 32 байта в hex")
    if raw.get("k_node_prev"):
        creds.update(kver_prev=int(raw["kver_prev"]), k_node_prev=bytes.fromhex(raw["k_node_prev"]),
                     prev_until=float(raw.get("prev_until") or 0))
    return creds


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

# Model grants use a separate v2-only endpoint. Nothing here dispatches a caller-supplied
# command or address. Keep this part in the agent: enrolled agents update as a single file.
MANAGED_OPS = {
    "status": "Состояние агента и список процессов моделей, запущенных BlackFox",
    "list": "Список папок и обычных файлов в рабочей области",
    "read": "Чтение файла до 32 КиБ. Для двоичного формата возвращаются метаданные и первые байты",
    "write": "Создание или замена текстового документа после разового подтверждения",
    "disk": "Свободное место на диске рабочей области",
    "model_catalog": "Список установленных однофайловых GGUF-моделей и версий их файлов",
    "load_model": "Загрузка выбранной установленной GGUF-модели в локальный загрузчик на 127.0.0.1:1237 после подтверждения",
    "stop_model": "Остановка указанного экземпляра загрузчика моделей BlackFox после разового подтверждения",
    "owner_action": "Передать владельцу конкретное системное действие для самостоятельного выполнения",
    "system_command": "Выполнить системную команду с правами процесса агента",
    "file_read": "Читать блоки файлов любых форматов",
    "file_create": "Создавать файлы любых форматов блоками",
    "file_change": "Изменять файлы любых форматов блоками",
    "file_delete": "Удалять файлы",
}
MANAGED_FILE_OPS = frozenset(("file_read", "file_create", "file_change", "file_delete"))
MANAGED_MUTATIONS = frozenset(("write", "load_model", "stop_model", "owner_action", "system_command", "file_create", "file_change", "file_delete"))
MANAGED_SUFFIXES = frozenset((".txt", ".md", ".csv", ".tsv", ".rst"))
_MANAGED_PRIVATE = {"data", "appdata", "windows", "programdata", "program files", "startup", "etc",
                    "program files (x86)", "program files (arm)", "system volume information", "recovery", "winsxs",
                    "chats", "threads", "conversations", "chat_history", "credentials", "backups"}


def managed_parts(value, allow_empty=False):
    if value == "" and allow_empty:
        return ()
    if not isinstance(value, str) or len(value) > 480:
        raise ValueError("Недопустимый путь в рабочей области")
    parts = value.split("/")
    for part in parts:
        if (not re.fullmatch(r"[\w][\w .()-]{0,95}", part) or part.endswith((".", " "))
                or part.lower() in _MANAGED_PRIVATE or part.lower().startswith(("secret", "password", "token", "credential", "id_rsa", "id_ed25519", "id_ecdsa"))
                or part.lower().endswith((".pem",".key",".pfx",".p12",".kdbx",".token",".sqlite",".sqlite3",".db"))
                or part.lower().endswith(".json") and any(x in part.lower() for x in ("secret","auth","creds","token","key"))
                or re.fullmatch(r"(con|prn|aux|nul|com[1-9]|lpt[1-9])(\..*)?", part, re.I)):
            raise ValueError("Недопустимый путь в рабочей области")
    return tuple(parts)


def managed_file_parts(value, allow_empty=False):
    if value == "" and allow_empty:
        return ()
    if not isinstance(value, str) or not value or "\0" in value or "\\" in value:
        raise ValueError("Некорректный путь файла")
    parts = value.split("/")
    if any(not part or part in (".", "..") for part in parts):
        raise ValueError("Переход за пределы выбранной области запрещён")
    return tuple(parts)


def managed_args(raw, machine=False):
    if not isinstance(raw, dict):
        raise ValueError("Нужен объект с операцией")
    op = raw.get("op")
    fields = {"status": set(), "disk": set(), "model_catalog": set(), "list": {"path"}, "read": {"path"},
              "write": {"path", "text", "expected"}, "load_model": {"model", "version"}, "stop_model": {"instance"},
              "owner_action": {"description"}, "system_command": {"shell", "command", "timeout"},
              "file_read": {"path", "offset", "length", "version"},
              "file_create": {"path", "upload", "offset", "data", "chunk_sha256", "total", "sha256", "finish"},
              "file_change": {"path", "upload", "offset", "data", "chunk_sha256", "total", "sha256", "finish", "expected"},
              "file_delete": {"path", "expected"}, "file_hash": {"data"}}
    if not isinstance(op, str) or op not in fields or set(raw) - fields[op] - {"op"}:
        raise ValueError("Неизвестная операция или аргумент")
    args = {"op": op}
    if op in ("list", "read", "write") or op in MANAGED_FILE_OPS:
        value = raw.get("path", "")
        parse_parts = managed_file_parts if op in MANAGED_FILE_OPS else managed_parts
        if machine:
            if not isinstance(value, str) or len(value) > 1024 or "\\" in value:
                raise ValueError("Укажите абсолютный путь через /")
            match = re.fullmatch(r"([A-Za-z]:/|/)(.*)", value)
            if not match:
                raise ValueError("Укажите абсолютный локальный путь")
            prefix = match.group(1)
            parts = parse_parts(match.group(2), op == "list")
            value = prefix + "/".join(parts)
        else:
            parts = parse_parts(value, op == "list")
            value = "/".join(parts)
        if op == "write" and Path(parts[-1]).suffix.lower() not in MANAGED_SUFFIXES:
            raise ValueError("Записывать можно только TXT, MD, CSV, TSV и RST")
        args["path"] = value
    if op == "file_read":
        offset, length, version = raw.get("offset", 0), raw.get("length", 16384), raw.get("version", "")
        if type(offset) is not int or offset < 0 or type(length) is not int or not 1 <= length <= 16384:
            raise ValueError("Некорректный размер или смещение блока")
        if not isinstance(version, str) or version and not re.fullmatch("[0-9a-f]{64}", version):
            raise ValueError("Некорректная версия файла")
        args.update(offset=offset, length=length, version=version)
    if op in ("file_create", "file_change"):
        upload, offset, data = raw.get("upload"), raw.get("offset"), raw.get("data")
        total, digest, chunk_hash, finish = raw.get("total"), raw.get("sha256"), raw.get("chunk_sha256"), raw.get("finish")
        if (not isinstance(upload, str) or not re.fullmatch("[0-9a-f]{32}", upload)
                or type(offset) is not int or offset < 0 or type(total) is not int or total < 0
                or not isinstance(data, str) or len(data) > 22000
                or not isinstance(digest, str) or digest and not re.fullmatch("[0-9a-f]{64}", digest)
                or not isinstance(chunk_hash, str) or not re.fullmatch("[0-9a-f]{64}", chunk_hash)
                or type(finish) is not bool):
            raise ValueError("Некорректные параметры загрузки файла")
        try:
            chunk = base64.b64decode(data, validate=True)
        except (ValueError, TypeError):
            raise ValueError("Некорректный блок файла")
        if len(chunk) > 16384 or hashlib.sha256(chunk).hexdigest() != chunk_hash or offset + len(chunk) > total:
            raise ValueError("Размер или контрольная сумма блока не совпадают")
        args.update(upload=upload, offset=offset, data=data, chunk_sha256=chunk_hash,
                    total=total, sha256=digest, finish=finish)
    if op == "file_hash":
        data = raw.get("data")
        if not isinstance(data, str) or len(data) > 22000:
            raise ValueError("Некорректный блок")
        try:
            decoded = base64.b64decode(data, validate=True)
        except (ValueError, TypeError):
            raise ValueError("Некорректный блок")
        if len(decoded) > 16384:
            raise ValueError("Блок превышает 16384 байта")
        args["data"] = data
    if op in ("file_change", "file_delete"):
        expected = raw.get("expected")
        if not isinstance(expected, str) or not re.fullmatch("[0-9a-f]{64}", expected):
            raise ValueError("Нужна контрольная сумма текущей версии файла")
        args["expected"] = expected
    if op == "write":
        value, expected = raw.get("text"), raw.get("expected")
        if not isinstance(value, str) or "\0" in value or len(value.encode("utf-8")) > 32768:
            raise ValueError("Текст должен занимать до 32 КиБ в UTF-8")
        if not isinstance(expected, str) or expected and not re.fullmatch("[0-9a-f]{64}", expected):
            raise ValueError("Для записи нужен SHA-256 прочитанной версии, для нового файла — пустая строка")
        args.update(text=value, expected=expected)
    if op == "load_model":
        parts = managed_parts(raw.get("model"))
        if not parts[-1].lower().endswith(".gguf") or not re.fullmatch("[0-9a-f]{64}", str(raw.get("version") or "")):
            raise ValueError("Выберите установленную GGUF-модель и версию из model_catalog")
        args.update(model="/".join(parts), version=raw["version"])
    if op == "stop_model":
        if not re.fullmatch("[0-9a-f]{32}", str(raw.get("instance") or "")):
            raise ValueError("Выберите экземпляр из результата status")
        args["instance"] = raw["instance"]
    if op == "owner_action":
        description = raw.get("description")
        if not isinstance(description, str) or not description.strip() or len(description) > 2000 or "\0" in description:
            raise ValueError("Опишите конкретное действие для владельца")
        args["description"] = description.strip()
    if op == "system_command":
        shell, command, timeout = raw.get("shell"), raw.get("command"), raw.get("timeout", 120)
        if shell not in ("powershell", "cmd", "bash") or not isinstance(command, str) or not command.strip() or "\0" in command:
            raise ValueError("Укажите оболочку и команду")
        if type(timeout) is not int or not 5 <= timeout <= 1800:
            raise ValueError("Тайм-аут команды должен составлять от 5 до 1800 секунд")
        args.update(shell=shell, command=command, timeout=timeout)
    return args


def managed_digest(value):
    return hashlib.sha256(json.dumps(value, ensure_ascii=False, sort_keys=True, separators=(",", ":")).encode()).hexdigest()


def _managed_win_handle(path, access, flags, share):
    import ctypes.wintypes as wt
    dll = ctypes.WinDLL("kernel32", use_last_error=True)
    create = dll.CreateFileW
    create.argtypes = (wt.LPCWSTR, wt.DWORD, wt.DWORD, wt.LPVOID, wt.DWORD, wt.DWORD, wt.HANDLE)
    create.restype = wt.HANDLE
    handle = create(str(path), access, share, None, 3, flags | 0x00200000, None)  # OPEN_REPARSE_POINT
    if handle == ctypes.c_void_p(-1).value:
        raise ctypes.WinError(ctypes.get_last_error())
    return handle


def _managed_close(handle):
    ctypes.windll.kernel32.CloseHandle(ctypes.c_void_p(handle))


@contextlib.contextmanager
def managed_directory(path, grant_root=None, grant_identity=None):
    """Pin each ancestor, including the exported directory. The model never supplies an absolute path."""
    with contextlib.ExitStack() as stack:
        fd = None
        for component in (*reversed(path.parents), path):
            if os.name == "nt":
                handle = _managed_win_handle(component, 0x80, 0x02000000, 3)  # directory, share read/write only
                stack.callback(_managed_close, handle)
                entry = component.lstat()
                if not stat.S_ISDIR(entry.st_mode) or entry.st_file_attributes & stat.FILE_ATTRIBUTE_REPARSE_POINT:
                    raise ValueError("Ссылки и точки соединения недоступны")
            else:
                name = component.name if fd is not None else str(component)
                fd = os.open(name, os.O_DIRECTORY | os.O_RDONLY | os.O_NOFOLLOW, dir_fd=fd)
                stack.callback(os.close, fd)
                entry = os.fstat(fd)
            if component == grant_root and [entry.st_dev, entry.st_ino] != grant_identity:
                raise ValueError("Рабочая область была заменена. Требуется новая выдача.")
        yield path, fd


def _managed_read(directory, name):
    path, parent = directory
    if os.name == "nt":
        import msvcrt
        handle = _managed_win_handle(path / name, 0x80000000, 0, 1)
        try:
            fd = msvcrt.open_osfhandle(handle, os.O_RDONLY | os.O_BINARY)
        except BaseException:
            _managed_close(handle)
            raise
    else:
        fd = os.open(name, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK, dir_fd=parent)
    with os.fdopen(fd, "rb") as stream:
        entry = os.fstat(fd)
        if (not stat.S_ISREG(entry.st_mode) or entry.st_nlink != 1
                or getattr(entry, "st_file_attributes", 0) & stat.FILE_ATTRIBUTE_REPARSE_POINT):
            raise ValueError("Доступен только обычный файл без ссылок")
        data = stream.read(32769)
        if len(data) > 32768:
            raise ValueError("Документ превышает 32 КиБ")
        return data


@contextlib.contextmanager
def _managed_open_binary(directory, name, delete=False):
    path, parent = directory
    if os.name == "nt":
        import msvcrt
        handle = _managed_win_handle(path / name, 0x80000000 | (0x00010000 if delete else 0), 0, 1)
        try:
            fd = msvcrt.open_osfhandle(handle, os.O_RDONLY | os.O_BINARY)
        except BaseException:
            _managed_close(handle)
            raise
    else:
        fd = os.open(name, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK, dir_fd=parent)
    with os.fdopen(fd, "rb") as stream:
        entry = os.fstat(fd)
        if (not stat.S_ISREG(entry.st_mode) or entry.st_nlink != 1
                or getattr(entry, "st_file_attributes", 0) & stat.FILE_ATTRIBUTE_REPARSE_POINT):
            raise ValueError("Доступен только обычный файл без ссылок")
        yield stream, entry


def _managed_hash(stream):
    digest = hashlib.sha256()
    stream.seek(0)
    while True:
        data = stream.read(1024 * 1024)
        if not data:
            return digest.hexdigest()
        digest.update(data)


def _managed_file_read(directory, args, cache):
    name = args["path"].rsplit("/", 1)[-1]
    with _managed_open_binary(directory, name) as (stream, before):
        key = (before.st_dev, before.st_ino, before.st_size, before.st_mtime_ns, before.st_ctime_ns)
        version = cache.get(key)
        if not version:
            version = _managed_hash(stream)
            if len(cache) >= 64:
                cache.clear()
            cache[key] = version
        if args["version"] and args["version"] != version:
            raise ValueError("Файл изменился. Начните чтение заново.")
        stream.seek(args["offset"])
        block = stream.read(args["length"])
        after = os.fstat(stream.fileno())
        if key != (after.st_dev, after.st_ino, after.st_size, after.st_mtime_ns, after.st_ctime_ns):
            cache.pop(key, None)
            raise ValueError("Файл изменился во время чтения")
    return {"data": base64.b64encode(block).decode("ascii"), "offset": args["offset"],
            "next_offset": args["offset"] + len(block), "size": before.st_size,
            "version": version, "chunk_sha256": hashlib.sha256(block).hexdigest()}


def _managed_file_upload(state, db, directory, args, grant):
    db.execute("CREATE TABLE IF NOT EXISTS uploads(id TEXT PRIMARY KEY, grant_id TEXT, path TEXT, op TEXT, "
               "total INTEGER, digest TEXT, expected TEXT, state TEXT, result TEXT NOT NULL DEFAULT '', "
               "commit_input TEXT NOT NULL DEFAULT '')")
    columns = {row[1] for row in db.execute("PRAGMA table_info(uploads)")}
    if "result" not in columns:
        db.execute("ALTER TABLE uploads ADD COLUMN result TEXT NOT NULL DEFAULT ''")
    if "commit_input" not in columns:
        db.execute("ALTER TABLE uploads ADD COLUMN commit_input TEXT NOT NULL DEFAULT ''")
    row = db.execute("SELECT * FROM uploads WHERE id=?", (args["upload"],)).fetchone()
    expected = args.get("expected", "")
    identity = (grant, args["path"], args["op"], args["total"], args["sha256"], expected)
    uploads = state / "uploads"
    uploads.mkdir(parents=True, exist_ok=True)
    spool = uploads / (args["upload"] + ".part")
    if not row:
        if args["offset"] != 0:
            raise ValueError("Начните передачу с нулевого смещения")
        db.execute("INSERT INTO uploads(id,grant_id,path,op,total,digest,expected,state) VALUES(?,?,?,?,?,?,?,'initializing')",
                   (args["upload"], *identity))
        db.commit()
        row = db.execute("SELECT * FROM uploads WHERE id=?", (args["upload"],)).fetchone()
    if tuple(row[k] for k in ("grant_id", "path", "op", "total", "digest", "expected")) != identity:
        raise ValueError("Передача принадлежит другому разрешению или файлу")
    if row["state"] == "done":
        if not args["finish"] or row["commit_input"] != managed_digest(args):
            raise ValueError("Передача уже завершена")
        return {"upload": args["upload"], "state": "done", "next_offset": args["total"], "sha256": row["result"] or args["sha256"]}
    if row["state"] == "initializing":
        try:
            fd = os.open(spool, os.O_WRONLY | os.O_CREAT | os.O_EXCL | getattr(os, "O_BINARY", 0), 0o600)
        except FileExistsError:
            entry = spool.lstat()
            if not stat.S_ISREG(entry.st_mode) or entry.st_size or entry.st_nlink != 1:
                raise ManagedOutcomeUnknown("Не удалось безопасно восстановить начало передачи.")
        else:
            os.close(fd)
        db.execute("UPDATE uploads SET state='receiving' WHERE id=?", (args["upload"],))
        db.commit()
        row = db.execute("SELECT * FROM uploads WHERE id=?", (args["upload"],)).fetchone()
    if row["state"] != "receiving":
        raise ManagedOutcomeUnknown("Исход завершения передачи неизвестен. Проверьте файл перед повтором.")
    chunk = base64.b64decode(args["data"], validate=True)
    with spool.open("r+b") as stream:
        stream.seek(0, os.SEEK_END)
        size = stream.tell()
        if args["offset"] > size:
            raise ValueError("Передача прервана: продолжите с последнего подтверждённого смещения")
        if args["offset"] < size:
            stream.seek(args["offset"])
            existing = stream.read(len(chunk))
            if not chunk.startswith(existing):
                raise ValueError("Повторный блок отличается от ранее принятого")
            if len(existing) < len(chunk):
                stream.seek(size)
                stream.write(chunk[len(existing):])
                stream.flush()
                os.fsync(stream.fileno())
                size += len(chunk) - len(existing)
        else:
            stream.write(chunk)
            stream.flush()
            os.fsync(stream.fileno())
            size += len(chunk)
        if not args["finish"]:
            return {"upload": args["upload"], "state": "receiving", "next_offset": size}
        actual_hash = _managed_hash(stream)
        if size != args["total"] or args["sha256"] and actual_hash != args["sha256"]:
            raise ValueError("Размер или контрольная сумма переданного файла не совпадают")
    base, parent = directory
    name = args["path"].rsplit("/", 1)[-1]
    attributes = []
    if args["op"] == "file_change":
        with _managed_open_binary(directory, name) as (source, before):
            if _managed_hash(source) != expected:
                raise ValueError("Исходный файл изменился")
            if os.name != "nt" and hasattr(os, "listxattr"):
                attributes = [(key, os.getxattr(source.fileno(), key)) for key in os.listxattr(source.fileno())]
    else:
        try:
            with _managed_open_binary(directory, name):
                raise ValueError("Файл уже существует")
        except FileNotFoundError:
            pass
    db.execute("UPDATE uploads SET state='committing',commit_input=? WHERE id=?", (managed_digest(args), args["upload"]))
    db.commit()
    temp_name = ".blackfox-upload-" + args["upload"]
    loc = lambda n: base / n if parent is None else n
    fd = os.open(loc(temp_name), os.O_WRONLY | os.O_CREAT | os.O_EXCL | getattr(os, "O_BINARY", 0), 0o600, dir_fd=parent)
    try:
        with os.fdopen(fd, "wb") as target, spool.open("rb") as source:
            shutil.copyfileobj(source, target, 1024 * 1024)
            if args["op"] == "file_change" and os.name != "nt":
                temp_info = os.fstat(target.fileno())
                if (temp_info.st_uid, temp_info.st_gid) != (before.st_uid, before.st_gid):
                    os.fchown(target.fileno(), before.st_uid, before.st_gid)
                os.fchmod(target.fileno(), stat.S_IMODE(before.st_mode))
                for key, value in attributes:
                    os.setxattr(target.fileno(), key, value)
            target.flush()
            os.fsync(target.fileno())
        with _managed_open_binary(directory, temp_name) as (check, _):
            if _managed_hash(check) != actual_hash:
                raise ValueError("Контрольная сумма подготовленного файла не совпадает")
        if args["op"] == "file_change":
            with _managed_open_binary(directory, name) as (current, _):
                if _managed_hash(current) != expected:
                    raise ValueError("Исходный файл изменился во время передачи")
        if args["op"] == "file_create":
            if os.name == "nt":
                os.rename(loc(temp_name), loc(name))
            else:
                os.link(temp_name, name, src_dir_fd=parent, dst_dir_fd=parent, follow_symlinks=False)
        elif os.name == "nt":
            replace = ctypes.WinDLL("kernel32", use_last_error=True).ReplaceFileW
            replace.argtypes = (ctypes.c_wchar_p, ctypes.c_wchar_p, ctypes.c_wchar_p, ctypes.c_ulong, ctypes.c_void_p, ctypes.c_void_p)
            replace.restype = ctypes.c_int
            if not replace(str(base / name), str(base / temp_name), None, 0, None, None):
                raise ctypes.WinError(ctypes.get_last_error())
        else:
            os.replace(loc(temp_name), loc(name), src_dir_fd=parent, dst_dir_fd=parent)
    finally:
        try:
            os.unlink(loc(temp_name), dir_fd=parent)
        except FileNotFoundError:
            pass
    db.execute("UPDATE uploads SET state='done',result=? WHERE id=?", (actual_hash, args["upload"]))
    db.commit()
    spool.unlink(missing_ok=True)
    return {"upload": args["upload"], "state": "done", "next_offset": size, "sha256": actual_hash}


def _managed_file_delete(directory, args):
    base, parent = directory
    name = args["path"].rsplit("/", 1)[-1]
    with _managed_open_binary(directory, name, delete=True) as (stream, before):
        if _managed_hash(stream) != args["expected"]:
            raise ValueError("Файл изменился. Обновите его версию перед удалением.")
        after = os.fstat(stream.fileno())
        if (before.st_dev, before.st_ino, before.st_size, before.st_mtime_ns) != (
                after.st_dev, after.st_ino, after.st_size, after.st_mtime_ns):
            raise ValueError("Файл изменился во время проверки")
        if os.name == "nt":
            import msvcrt
            handle = msvcrt.get_osfhandle(stream.fileno())
            disposition = ctypes.c_byte(1)
            fn = ctypes.windll.kernel32.SetFileInformationByHandle
            fn.argtypes = (ctypes.c_void_p, ctypes.c_int, ctypes.c_void_p, ctypes.c_ulong)
            fn.restype = ctypes.c_int
            if not fn(handle, 4, ctypes.byref(disposition), ctypes.sizeof(disposition)):
                raise ctypes.WinError(ctypes.get_last_error())
        else:
            current = os.stat(name, dir_fd=parent, follow_symlinks=False)
            if (current.st_dev, current.st_ino) != (before.st_dev, before.st_ino):
                raise ValueError("Файл был заменён")
            os.unlink(name, dir_fd=parent)
    return {"deleted": True, "sha256": args["expected"]}


def _managed_file(directory, args):
    base, parent = directory
    name = args.get("path", "").rsplit("/", 1)[-1]
    if args["op"] == "list":
        with os.scandir(base if parent is None else parent) as entries:
            rows = []
            for item in entries:
                try:
                    managed_parts(item.name)
                    s = item.stat(follow_symlinks=False)
                    if getattr(s, "st_file_attributes", 0) & stat.FILE_ATTRIBUTE_REPARSE_POINT:
                        continue
                    is_dir = stat.S_ISDIR(s.st_mode)
                    if is_dir or stat.S_ISREG(s.st_mode) and s.st_nlink == 1:
                        rows.append({"name": item.name, "dir": is_dir})
                    if len(rows) == 200:
                        break
                except (OSError, ValueError):
                    continue
            return {"entries": sorted(rows, key=lambda row: row["name"].casefold())}
    try:
        raw = _managed_read(directory, name)
    except FileNotFoundError:
        if args["op"] == "read":
            raise ValueError("Файл не найден")
        raw = None
    fingerprint = hashlib.sha256(raw).hexdigest() if raw is not None else ""
    if args["op"] == "read":
        try:
            value = raw.decode("utf-8-sig")
            if "\x00" not in value:
                return {"text": value, "sha256": fingerprint, "bytes": len(raw)}
        except UnicodeDecodeError:
            pass
        return {"hex": raw[:2048].hex(), "sha256": fingerprint, "bytes": len(raw)}
    if args["expected"] != fingerprint:
        raise ValueError("Версия файла изменилась. Прочитайте его заново.")
    data = args["text"].encode("utf8")
    loc = lambda n: base / n if parent is None else n
    tmp = ".blackfox-" + uuid.uuid4().hex
    fd = os.open(loc(tmp), os.O_WRONLY | os.O_CREAT | os.O_EXCL | getattr(os, "O_BINARY", 0), 0o600, dir_fd=parent)
    try:
        with os.fdopen(fd, "wb") as stream:
            stream.write(data)
            stream.flush()
            os.fsync(stream.fileno())
        if raw is None:
            if os.name == "nt":
                os.rename(loc(tmp), loc(name))
            else:
                os.link(tmp, name, src_dir_fd=parent, dst_dir_fd=parent, follow_symlinks=False)
        else:
            os.replace(loc(tmp), loc(name), src_dir_fd=parent, dst_dir_fd=parent)
    finally:
        try:
            os.unlink(loc(tmp), dir_fd=parent)
        except FileNotFoundError:
            pass
    return {"bytes": len(data), "sha256": hashlib.sha256(data).hexdigest()}


class ManagedOutcomeUnknown(Exception):
    """The agent already accepted this request. A transport retry cannot certify its outcome."""


class ManagedTarget:
    """An enrolled agent's own grant ledger and local policy. Nothing is enabled on construction."""
    def __init__(self, identity, state, workspace, protected=(), blocked=None):
        self.identity, self.state = identity, Path(state)
        self.device = device_fingerprint("managed-target-v1:" + identity)
        self.workspace = Path(workspace).absolute()
        self.protected = tuple(Path(p).resolve() for p in protected) + (self.state.resolve(),)
        self.blocked = blocked or (lambda: False)
        self.lock = threading.RLock()
        self.file_hash_cache = {}

    def folder(self, scope, path=()):
        if isinstance(scope, str) and scope.startswith("area:"):
            try:
                area = json.loads(scope[5:])
            except (TypeError, ValueError):
                raise ValueError("Некорректная область разрешения")
            if not isinstance(area, dict) or not {"kind", "path"}.issubset(area) or set(area) - {"kind", "path", "confirm", "wide"}:
                raise ValueError("Некорректная область разрешения")
            if area.get("kind") == "exchange":
                return self.folder(area["path"], path)
            if area.get("kind") != "directory":
                raise ValueError("Некорректная область разрешения")
            value = area["path"]
            if not isinstance(value, str) or not value or len(value) > 1024:
                raise ValueError("Выберите существующую абсолютную папку")
            root = Path(value)
            if not root.is_absolute() or root.anchor.startswith("\\\\") or any(p in (".", "..") for p in root.parts):
                raise ValueError("Нужен абсолютный локальный путь без ссылок")
            if any(root == p or root.is_relative_to(p) for p in self.protected):
                raise ValueError("Защищённые данные агента недоступны")
            if not area.get("wide") and any(part.startswith(".") or part.casefold() in _MANAGED_PRIVATE for part in root.parts[1:]):
                raise ValueError("Эта папка закрыта для инструментов")
            if not area.get("wide") and any(root == p or root.is_relative_to(p) or p.is_relative_to(root) for p in self.protected):
                raise ValueError("Эта папка пересекается с защищёнными данными")
            if path:
                root = root.joinpath(*path)
            return root
        root = self.workspace
        temp = Path(tempfile.gettempdir()).resolve()
        export_parts = root.relative_to(temp).parts if root != temp and root.is_relative_to(temp) else root.parts[1:]
        system_dir = os.name != "nt" and len(root.parts) > 1 and root.parts[1] in {
            "bin", "boot", "dev", "etc", "lib", "lib64", "proc", "run", "sbin", "sys", "usr", "System", "Library"}
        if (system_dir or root == temp or len(root.parts) < 3 or root.anchor.startswith("\\\\") or root == Path.home() or root in Path.home().parents
                or any(root.is_relative_to(p) or p.is_relative_to(root) for p in self.protected)
                or any(s.startswith(".") or s.casefold() in _MANAGED_PRIVATE for s in export_parts)):
            raise ValueError("Владелец машины должен выбрать отдельную рабочую папку вне системных путей")
        return root.joinpath(*managed_parts(scope, True), *path)

    def installed_models(self):
        rows = []
        for model in models_dir_listing():
            rel = model["path"]
            try:
                parts = managed_parts(rel)
                path = MODELS_DIR.joinpath(*parts)
                if path.suffix.lower() != ".gguf" or re.search(r"-\d{5}-of-\d{5}\.gguf$", path.name, re.I):
                    continue
                with managed_directory(path.parent):
                    s = path.lstat()
                    if not stat.S_ISREG(s.st_mode) or s.st_nlink != 1 or getattr(s, "st_file_attributes", 0) & stat.FILE_ATTRIBUTE_REPARSE_POINT:
                        continue
                    revision = managed_digest([rel, s.st_dev, s.st_ino, s.st_size, s.st_mtime_ns])
                    rows.append({"model": rel, "version": revision, "bytes": s.st_size})
            except (ValueError, OSError):
                continue
        return rows

    def runtime(self, args):
        if args["op"] in ("model_catalog","load_model"):
            catalog = self.installed_models()
            if args["op"] == "model_catalog":
                return {"models": catalog}
            item = next((m for m in catalog if (m["model"],m["version"]) == (args["model"],args["version"])), None)
            if not item:
                raise ValueError("Файл модели отсутствует или изменился. Обновите каталог.")
            # Only the node's configured loader and its existing GGUF catalog. No caller-supplied flags, port or binary.
            profile = {"model_path": str(MODELS_DIR.joinpath(*managed_parts(item["model"]))), "port":1237,
                       "context":2048, "alias":"blackfox-managed"}
            if not find_llama_server():
                raise ValueError("На машине отсутствует штатный загрузчик GGUF")
            started = tiered_start(profile)
            return {"model": item["model"], "state": "loading", "port": (started or {}).get("port", 1237)}
        if args["op"] == "disk":
            sample = self.workspace if self.workspace.is_dir() else self.state
            usage = shutil.disk_usage(sample)
            return {"total_bytes":usage.total, "free_bytes":usage.free}
        with _TIERED_LOCK:
            runs = []
            for port, row in list(_TIERED_RUNS.items()):
                if row["process"].poll() is not None:
                    continue
                instance = row.setdefault("managed_instance", uuid.uuid4().hex)
                if args["op"] == "stop_model" and instance == args.get("instance"):
                    return tiered_stop(port)
                runs.append({"instance": instance, "model": Path(str(row.get("model") or row.get("model_path") or "")).name,
                             "port": port, "state": row.get("state", "")})
            if args["op"] == "stop_model":
                raise ValueError("Этот экземпляр модели уже остановлен или заменён")
            return {"agent": VERSION, "os": platform.system(), "cores": os.cpu_count(), "models": runs}

    def handle(self, body):
        try:
            with self.lock:
                return self._handle(body)
        except ManagedOutcomeUnknown as exc:
            return {"ok": False, "error": str(exc), "denied": False}
        except (ValueError, UnicodeError, OSError, sqlite3.Error) as exc:
            # OSError strings can contain absolute paths. Do not expose local installation/credential paths.
            error = str(exc) if isinstance(exc, ValueError) and not isinstance(exc, UnicodeError) else "Файл, область или хранилище недоступны"
            return {"ok": False, "error": error[:260], "denied": isinstance(exc, ValueError)}

    def available_ops(self):
        if self.blocked():
            return []
        restricted_loader = "llama" in policy_load()
        restricted_shell = no_shell() or "shell" in policy_load()
        return [op for op in MANAGED_OPS
                if not (restricted_loader and op in ("load_model", "stop_model"))
                and not (restricted_shell and op == "system_command")]

    def _handle(self, body):
        if not isinstance(body, dict) or body.get("target") != self.identity:
            raise ValueError("Подписанная команда адресована другой машине")
        method, gid = body.get("method"), body.get("grant")
        if method == "describe":
            if os.name == "nt":
                drives = ctypes.windll.kernel32.GetLogicalDrives()
                volumes = [chr(65 + i) + ":/" for i in range(26)
                           if drives & (1 << i) and ctypes.windll.kernel32.GetDriveTypeW(chr(65 + i) + ":\\") in (2, 3, 6)]
            else:
                volumes = ["/"]
            elevated = bool(ctypes.windll.shell32.IsUserAnAdmin()) if os.name == "nt" else os.geteuid() == 0
            return {"ok": True, "result": {"protocol": 1, "agent": VERSION, "operations": self.available_ops(),
                                           "volumes": volumes, "confirmation_policy": True,
                                           "platform": platform.system(), "elevated": elevated}}
        if method not in ("issue", "revoke", "use") or not re.fullmatch("[0-9a-f]{32}", str(gid or "")):
            raise ValueError("Недействительное разрешение")
        owner, subject = body.get("owner"), body.get("subject")
        if not all(re.fullmatch("[0-9a-f]{64}", str(value or "")) for value in (owner, subject)):
            raise ValueError("Отсутствует удостоверенная учётная запись или исполнитель")
        if method != "revoke" and self.blocked():
            raise ValueError("Управление выключено владельцем машины")
        self.state.mkdir(parents=True, exist_ok=True)
        with contextlib.closing(sqlite3.connect(self.state / "grants.sqlite3")) as db, db:
            db.row_factory = sqlite3.Row
            db.execute("CREATE TABLE IF NOT EXISTS grants(id TEXT PRIMARY KEY,owner TEXT,subject TEXT,body TEXT,revoked INTEGER)")
            db.execute("CREATE TABLE IF NOT EXISTS uses(id TEXT PRIMARY KEY,grant_id TEXT,op TEXT,state TEXT)")
            row = db.execute("SELECT * FROM grants WHERE id=?", (gid,)).fetchone()
            if row and (row["owner"], row["subject"]) != (owner, subject):
                raise ValueError("Разрешение принадлежит другому аккаунту или исполнителю")
            if method == "revoke":
                db.execute("INSERT INTO grants VALUES(?,?,?,'{}',1) ON CONFLICT(id) DO UPDATE SET revoked=1", (gid, owner, subject))
                table = db.execute("SELECT 1 FROM sqlite_master WHERE type='table' AND name='uploads'").fetchone()
                if table:
                    pending = db.execute("SELECT id FROM uploads WHERE grant_id=? AND state IN ('initializing','receiving')", (gid,)).fetchall()
                    db.execute("UPDATE uploads SET state='revoked' WHERE grant_id=? AND state IN ('initializing','receiving')", (gid,))
                    db.commit()
                    for item in pending:
                        with contextlib.suppress(OSError):
                            (self.state / "uploads" / (item["id"] + ".part")).unlink(missing_ok=True)
                return {"ok": True}
            if method == "issue":
                ops, scope, expires = body.get("operations"), body.get("scope"), body.get("expires")
                if (not isinstance(ops, list) or not ops or len(ops) > len(MANAGED_OPS)
                        or any(not isinstance(op, str) or op not in MANAGED_OPS for op in ops)
                        or type(expires) is not int or not time.time() < expires <= time.time() + 86410):
                    raise ValueError("Некорректные операции или срок разрешения")
                if not set(ops).issubset(self.available_ops()):
                    raise ValueError("Владелец машины ограничил выбранные операции")
                area = None
                if isinstance(scope, str) and scope.startswith("area:"):
                    try:
                        area = json.loads(scope[5:])
                    except ValueError:
                        raise ValueError("Некорректная область разрешения")
                    if (not isinstance(area, dict) or not {"kind", "path"}.issubset(area) or set(area) - {"kind", "path", "confirm", "wide"}
                            or area.get("kind") not in ("exchange", "directory", "volume", "machine")
                            or not isinstance(area.get("path"), str)):
                        raise ValueError("Некорректная область разрешения")
                    if "wide" in area and area["wide"] is not True:
                        raise ValueError("Некорректная область файлов")
                    if "confirm" in area and (not isinstance(area["confirm"], list)
                            or any(not isinstance(op, str) or op not in ops for op in area["confirm"])
                            or "owner_action" in ops and "owner_action" not in area["confirm"]):
                        raise ValueError("Некорректная политика подтверждений")
                    if area["kind"] == "machine" and area["path"] != "":
                        raise ValueError("Некорректная область машины")
                    if area["kind"] == "exchange":
                        managed_parts(area["path"], True)
                    if area["kind"] == "volume":
                        volume = Path(area["path"])
                        if (not volume.is_absolute() or volume.anchor.startswith("\\\\") or str(volume) != volume.anchor
                                or not volume.is_dir() or os.name == "nt" and ctypes.windll.kernel32.GetDriveTypeW(volume.anchor) not in (2, 3, 6)):
                            raise ValueError("Выберите существующий локальный том")
                else:
                    managed_parts(scope, True)
                if MANAGED_FILE_OPS.intersection(ops) and (not area or area.get("wide") is not True):
                    raise ValueError("Поблочный доступ не был явно разрешён")
                if "system_command" in ops and (not area or area["kind"] != "machine"):
                    raise ValueError("Системные команды доступны только для области всей машины")
                spec = {"ops": sorted(set(ops)), "scope": scope, "expires": expires, "device": self.device}
                if area and area["kind"] == "volume":
                    with managed_directory(Path(area["path"])) as (volume_path, volume_fd):
                        st = os.fstat(volume_fd) if volume_fd is not None else volume_path.stat()
                        spec["volume_identity"] = [st.st_dev, st.st_ino]
                if ({"read", "write", "list"} | MANAGED_FILE_OPS).intersection(ops) and not (area and area["kind"] in ("machine", "volume")):
                    root = self.folder(scope)
                    # Create only the dedicated default export. Subfolders are selected from existing local folders.
                    if not self.workspace.exists():
                        self.workspace.mkdir(exist_ok=True)
                    with managed_directory(root) as (_, directory_fd):
                        st = os.fstat(directory_fd) if directory_fd is not None else root.stat()
                        spec["directory"] = [st.st_dev, st.st_ino]
                encoded = json.dumps(spec, sort_keys=True)
                if row and (row["revoked"] or row["body"] != encoded):
                    raise ValueError("Разрешение уже отозвано или было выдано с другими условиями")
                db.execute("INSERT OR IGNORE INTO grants VALUES(?,?,?,?,0)", (gid, owner, subject, encoded))
                return {"ok": True}
            if not row or row["revoked"]:
                raise ValueError("Разрешение отозвано или отсутствует на этой машине")
            spec = json.loads(row["body"])
            scope = spec["scope"]
            area = json.loads(scope[5:]) if scope.startswith("area:") else None
            machine = area and area.get("kind") in ("machine", "volume")
            args = managed_args(body.get("args"), machine=machine)
            op = args["op"]
            if spec.get("device") != self.device:
                raise ValueError("Разрешение выдано на другой машине. Требуется новая выдача.")
            if spec["expires"] <= time.time() or (op not in spec["ops"]
                    and not (op == "file_hash" and MANAGED_FILE_OPS.intersection(spec["ops"]))):
                raise ValueError("Срок истёк или операция выходит за пределы разрешения")
            rid = str(body.get("request") or "")
            if not re.fullmatch("[0-9a-f]{32}", rid) or type(body.get("at")) is not int or abs(time.time() - body["at"]) > 45:
                raise ValueError("Команда устарела")
            confirm = op in MANAGED_MUTATIONS or machine and op in ("list", "read", "file_read")
            if area and "confirm" in area:
                confirm = op in area["confirm"]
            if confirm:
                proof = managed_digest([self.identity, gid, owner, subject, rid, args])
                if not hmac.compare_digest(proof, str(body.get("confirmation") or "")):
                    raise ValueError("Нет подтверждения владельца для этой операции")
            if confirm or op in MANAGED_MUTATIONS:
                if db.execute("SELECT 1 FROM uses WHERE id=?", (rid,)).fetchone():
                    raise ManagedOutcomeUnknown("Эта команда уже была принята. Сверьте её результат.")
                db.execute("INSERT INTO uses VALUES(?,?,?,'started')", (rid, gid, op))
                db.commit()
            if op in MANAGED_MUTATIONS:
                if op in ("stop_model","load_model") and "llama" in policy_load():
                    raise ValueError("Управление загрузчиком отключено владельцем узла")
                if op == "system_command" and (not area or area["kind"] != "machine" or no_shell() or "shell" in policy_load()):
                    raise ValueError("Системные команды отключены владельцем узла")
            if op == "file_hash":
                result = {"sha256": hashlib.sha256(base64.b64decode(args["data"], validate=True)).hexdigest()}
            elif op == "owner_action":
                result = {"status": "owner_acknowledged", "message": "Владелец подтвердил получение запроса. Исполнение и результат нужно проверить отдельно."}
            elif op == "system_command":
                # The accepted command may outlive its grant, but revocation must
                # remain available and block every subsequent request.
                self.lock.release()
                try:
                    result = run_shell(args["shell"], args["command"], args["timeout"])
                finally:
                    self.lock.acquire()
            elif op in ("status","disk","model_catalog","load_model","stop_model"):
                result = self.runtime(args)
            else:
                if machine:
                    selected = Path(args["path"])
                    if not selected.is_absolute() or selected.anchor.startswith("\\\\"):
                        raise ValueError("Путь не принадлежит этой машине")
                    if os.name == "nt" and ctypes.windll.kernel32.GetDriveTypeW(selected.anchor) not in (2, 3, 6):
                        raise ValueError("Сетевой том недоступен")
                    if area["kind"] == "volume" and Path(area["path"]).anchor != selected.anchor:
                        raise ValueError("Путь находится на другом томе")
                    if any(selected == p or selected.is_relative_to(p) for p in self.protected):
                        raise ValueError("Защищённая папка недоступна")
                    parent = selected if op == "list" else selected.parent
                    root = Path(area["path"]) if area["kind"] == "volume" else None
                    identity = spec.get("volume_identity") if root else None
                else:
                    root = self.folder(spec["scope"])
                    parse_parts = managed_file_parts if op in MANAGED_FILE_OPS else managed_parts
                    parts = parse_parts(args.get("path", ""), op == "list")
                    parent = root.joinpath(*(parts if op == "list" else parts[:-1]))
                    identity = spec["directory"]
                if op in MANAGED_FILE_OPS:
                    selected_file = parent / args["path"].rsplit("/", 1)[-1]
                    if any(selected_file == p or selected_file.is_relative_to(p) for p in self.protected):
                        raise ValueError("Защищённые данные агента недоступны")
                with managed_directory(parent, root, identity) as directory:
                    if op == "file_read":
                        result = _managed_file_read(directory, args, self.file_hash_cache)
                    elif op in ("file_create", "file_change"):
                        result = _managed_file_upload(self.state, db, directory, args, gid)
                    elif op == "file_delete":
                        result = _managed_file_delete(directory, args)
                    else:
                        result = _managed_file(directory, args)
            if confirm or op in MANAGED_MUTATIONS:
                db.execute("UPDATE uses SET state='done' WHERE id=?", (rid,))
            return {"ok": True, "result": result}


_managed_target = None
_managed_target_lock = threading.Lock()


def managed_agent_target():
    global _managed_target
    with _managed_target_lock:
        identity = NODE_CREDS.get("node_id", "")
        if not identity:
            raise ValueError("Требуется зарегистрированная личность узла v2")
        if _managed_target is None or _managed_target.identity != identity:
            base = Path(_creds_path["path"]).parent if _creds_path["path"] else Path(_AGENT_DIR)
            def blocked():
                halt_refresh()
                return _HALT["active"] or "managed" in policy_load()
            _managed_target = ManagedTarget(identity, base / "managed-access",
                                           os.environ.get("BLACKFOX_MANAGED_WORKSPACE") or Path.home() / "BlackFoxExchange",
                                           (base, _AGENT_DIR), blocked)
        return _managed_target


POST_PATHS = ("/managed-access", "/exec", "/download", "/download/cancel", "/upload", "/halt", "/resume", "/rotate", "/revoke")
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
        if has_creds() and not _nonce_file["path"] and not _nonce_file.get("tried"):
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
        nonce = getattr(self, "_v2_nonce", None)
        if nonce and NODE_CREDS:                          # Э2 (M5): хаб отбросит ответ узла v2 без верной подписи
            self.send_header("X-BF-Resp-Sig", resp_signature(getattr(self, "_v2_key", None) or NODE_CREDS["k_node"], nonce, code, body))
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
        if NODE_CREDS and self.headers.get("X-BF-Sig2") and (self.command == "GET" or path in POST_PATHS):
            return True          # Э2: подпись v2 проверит _authorized — без верной запрос отвергнут, страница её не подделает
        name = str(host or "")[:120]
        if name not in [x[0] for x in _REJECTED_HOSTS]:
            print("[!] Host «%s» отвергнут (DNS-rebinding?): если это имя узла, задайте его в BLACKFOX_ALLOWED_HOSTS" % name, file=sys.stderr)
        _REJECTED_HOSTS[:] = [x for x in _REJECTED_HOSTS if x[0] != name][-4:] + [(name, time.strftime("%Y-%m-%dT%H:%M:%S"))]
        self._json({"error": "misdirected request", "reason": "неизвестное имя в Host (защита от DNS-rebinding): %s — "
                    "задайте адрес узла IP-адресом или добавьте имя в BLACKFOX_ALLOWED_HOSTS" % name}, 421, close=True)
        return False

    def _enrolled(self):
        """Есть секрет кластера или личность узла v2 (или тестовый режим на loopback): только тогда агент исполняет и пишет (H9)."""
        return bool(AGENT_SECRET) or bool(NODE_CREDS) or insecure_test_mode(self.server)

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
        if NODE_CREDS and self.headers.get("X-BF-Sig2"):      # Э2: подпись личным ключом узла
            if getattr(self, "_v2_nonce", None):              # уже проверена для этого запроса (повторный вызов)
                return True
            ok, why = verify_signature_v2(NODE_CREDS, self.command, self.path, body, self.headers)
            if ok:
                self._v2_nonce = self.headers.get("X-BF-Nonce")   # ответ на такой запрос узел подпишет (M5)
                self._v2_key = request_key(NODE_CREDS, self.headers)
                _mark_trusted(self.client_address[0])
            else:
                self._deny = why
            return ok
        if NODE_CREDS.get("v1_disabled"):                     # узел переведён на v2: общий секрет кластера больше не принимается
            self._deny = "узел принимает только подпись v2"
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
        self._v2_nonce = self._v2_key = None    # Э2: подпись v2 проверяется заново на каждый запрос соединения (keep-alive, контур)
        if not self._host_ok():
            return
        if NODE_CREDS and self.headers.get("X-BF-Sig2"):
            # чтение, подписанное ключом узла: проверяется сразу (тела нет), и ответ на него узел подпишет — хаб
            # принимает ответы узла v2 только с подписью, в том числе телеметрию
            ok, why = verify_signature_v2(NODE_CREDS, "GET", self.path, b"", self.headers)
            if not ok:
                self._deny = why
                return self._forbidden()
            self._v2_nonce = self.headers.get("X-BF-Nonce")
            self._v2_key = request_key(NODE_CREDS, self.headers)
            _mark_trusted(self.client_address[0])
        parsed = urllib.parse.urlparse(self.path)
        if parsed.path in ("/", "/telemetry", "/sensors") and sensors:
            sensors.viewed()
        if parsed.path in ("/", "/telemetry"):
            return self._json(dict(telemetry.get(), halt={"active": _HALT["active"], "since": _HALT["since"], "by": _HALT["by"]}))
        if parsed.path == "/health":
            return self._json({"ok": True, "version": VERSION, "build": BUILD, "enrolled": has_creds(), "v2": bool(NODE_CREDS), "release_pinned": bool(RELEASE_PUB),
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
        if insecure_test_mode(self.server) and not has_creds() and self.headers.get("Origin"):
            self._deny = "тестовый режим без секрета не принимает запросы браузерных страниц"
            self._forbidden(close=True)
            return False
        if self._peer_trusted() or not (AGENT_SECRET or NODE_CREDS):
            return True
        if not self._net_ok():
            self._forbidden(close=True)
            return False
        if NODE_CREDS and self.headers.get("X-BF-Sig2"):      # Э2: до чтения тела — только свежесть метки; подпись — в _authorized
            try:
                fresh = abs(time.time() - int(self.headers.get("X-BF-Ts") or "")) <= SIG_WINDOW_S
            except ValueError:
                fresh = False
            if fresh and self.headers.get("X-BF-Node") == NODE_CREDS.get("node_id"):
                return True
            self._deny = "подпись v2: устаревшая метка времени или чужой узел"
            self._forbidden(close=True)
            return False
        ok, why = precheck_signature(self.headers)
        if not ok:
            self._deny = why
            self._forbidden(close=True)
            return False
        return True

    def do_POST(self):
        self._v2_nonce = self._v2_key = None    # Э2: подпись v2 проверяется заново на каждый запрос соединения (keep-alive, контур)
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
            if has_creds() and not self._peer_trusted() and not self._authorized(b""):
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
        if path == "/managed-access":
            if not getattr(self, "_v2_nonce", None) or not NODE_CREDS.get("node_id"):
                self._deny = "Требуется персональная подпись зарегистрированного узла"
                return self._forbidden()
            executor = getattr(self.server, "managed_target", None) or managed_agent_target()
            result = executor.handle(body)
            safe_op = (body.get("args") or {}).get("op") if isinstance(body.get("args"), dict) else ""
            actions_log("managed_access", {"method": str(body.get("method",""))[:12],
                        "op": safe_op if isinstance(safe_op, str) and safe_op in MANAGED_OPS else "",
                        "grant": str(body.get("grant",""))[:12]}, result)
            return self._json(result)
        if path in ("/rotate", "/revoke"):
            # Э4: ротация ключа и отзыв — только командой, подписанной действующим ключом узла (v2)
            if not getattr(self, "_v2_nonce", None):
                self._deny = "нужна команда хаба, подписанная ключом узла"
                return self._forbidden()
            if path == "/rotate":
                ok, why = rotate_key(body.get("new_kver"), body.get("k_node"))
                if ok:
                    self._v2_key = NODE_CREDS["k_node"]
                # ответ подписывается уже НОВЫМ ключом: это доказывает хабу, что узел принял материал
                return self._json({"ok": ok, "kver": NODE_CREDS.get("kver"), "error": why}, 200 if ok else 400)
            self._json({"ok": True, "revoked": True})
            threading.Thread(target=revoke_self, args=(str(body.get("reason") or ""),), daemon=False, name="revoke").start()
            return None
        if path in ("/halt", "/resume"):
            # снять остановку может только тот, кто доказал подписью, что он хаб: доверенного адреса и тестового режима мало
            signed = bool(getattr(self, "_v2_nonce", None)) or bool(AGENT_SECRET and self.headers.get("X-BF-Sig"))
            if path == "/resume" and not signed:
                self._deny = "снять остановку можно только подписанной командой хаба"
                return self._forbidden()
            state = halt_set(path == "/halt", by="hub", reason=str(body.get("reason") or ""))
            print("[*] исполнение на узле %s командой хаба" % ("остановлено" if state["active"] else "возобновлено"), flush=True)
            return self._json({"ok": True, "halt": state})
        if path == "/exec":
            if str(body.get("action") or "") == "finalize_v2" and not getattr(self, "_v2_nonce", None):
                self._deny = "финализация миграции — только командой, подписанной ключом узла"
                return self._forbidden()
            result = run_action(str(body.get("action") or ""), body.get("args") or {}, peer=self.client_address[0])
            return self._json(result, 503 if isinstance(result, dict) and result.get("halted") else 200)
        if path == "/download":
            if _HALT["active"]:
                return self._json({"ok": False, "error": "halted", "halted": True}, 503)
            job = downloads.start(body.get("source", ""), body.get("dest_subdir", ""), body.get("sha256", ""))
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


def llm_port_allowed(port):
    """Порт не из списка прокси открывается, только если на нём сейчас LLM-сервер: известный порт движка или порт
    из командной строки LLM-процесса — и он отвечает списком моделей. Произвольный локальный сервис так не открыть."""
    try:
        probe = tuple(x for x in LLM_PROBES if x[0] == port)
        if not probe:
            owners = llm_port_owners()
            if port not in owners:
                return False
            probe = ((port, owners[port], "/api/tags" if owners[port] == "ollama" else "/v1/models"),)
        # только ответивший сервер на этом порту; запись о загрузке модели (loading) прокси не открывает
        return any(r["port"] == port and not r.get("loading") for r in detect_llm(probes=probe, owners={}))
    except Exception:
        return False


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
        if m and int(m.group(1)) not in LLM_PROXY_PORTS and llm_port_allowed(int(m.group(1))):
            LLM_PROXY_PORTS.add(int(m.group(1)))       # движок поднят после старта агента или до первого hello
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


def plain_allowed(ip):
    """Кому узел с одним портом отвечает по открытому HTTP (ADR L1). Всегда — самой машине (локальная отладка, проверка
    живости). Пока узел ещё принимает общий секрет кластера (идёт миграция) — приватным адресам, как раньше: запрос всё
    равно должен быть подписан. Узел, переведённый на свои ключи, открытым HTTP снаружи не отвечает вовсе."""
    if ip_in(ip, [ipaddress.ip_network("127.0.0.0/8"), ipaddress.ip_network("::1/128")]):
        return True
    return not NODE_CREDS.get("v1_disabled") and _is_private(ip)


def start_shield(data_dir, port, bind="0.0.0.0", mux=False):
    """Запускает порт контура, если у узла есть сертификат (<data>/shield). -> server | None.
    mux=True — один порт на всё (Bastion Э6): тот же порт принимает и TLS контура, и открытый HTTP с адресов,
    которые разрешает plain_allowed; отдельного порта и нового правила брандмауэра узлу не нужно."""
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
                    if mux and self.is_plain(tls):       # открытый HTTP с разрешённого адреса: обычный обработчик, без личности хаба
                        return Handler(tls, client_address, self)
                    return super(shield.ShieldServer, self).finish_request(tls, client_address)
                finally:
                    tls.close()                          # shutdown_request закрывает исходный сокет, уже отсоединённый

    # C0: только сертификат хаба; узлы (в том числе отозванные) рвутся сразу после рукопожатия, до HTTP
    # Узел, поставленный до Bastion Э2, держит рядом прежний shield.py: его сервер не знает про общий порт. Агент
    # обновляется отдельно от shield.py, поэтому новые параметры передаются, только когда общий порт действительно нужен.
    extra = {"plain_ok": plain_allowed, "plain_handler": Handler} if mux else {}
    srv = AgentShieldServer((bind, int(port)), ShieldAgentHandler, creds.server_ctx(),
                            accept_peer=lambda ident, der: ident == shield.HUB_IDENTITY, **extra)
    threading.Thread(target=srv.serve_forever, daemon=True, name="agent-shield").start()
    return srv


# ---------------------------------------------------------------------------
# Bastion Э3 (ADR §3.3): зачисление узла. `node_agent.py enroll` читает параметры из stdin (код не попадает ни в
# аргументы, ни в историю команд), сверяет ЦС хаба с отпечатком из команды установки, получает личность и
# сертификат и доказывает хабу, что они у него. После этого агент запускается без параметров: личность и контур
# он находит в своей папке сам.
# ---------------------------------------------------------------------------
CREDS_FILE_NAME = "creds.v2.json"
# Где искать LLM-сервер на самом узле (ADR §3.3, шаг 4): порт, вид сервера, адрес списка моделей.
# Все движки, которые узел умеет поднимать: LM Studio, llama-server агента (1235) и загрузчика BlackFox (1237),
# Ollama, vLLM, MLX (mlx_lm.server — 8080, mlx-omni-server — 10240) и др. Порт, занятый не тем движком, уточняется
# по процессу и по ответу /v1/models (_llm_kind).
LLM_PROBES = ((1234, "lmstudio", "/v1/models"), (1235, "llamacpp", "/v1/models"), (1236, "llamacpp", "/v1/models"),
              (1237, "blackfox", "/v1/models"), (11434, "ollama", "/api/tags"), (8080, "llamacpp", "/v1/models"),
              (8081, "llamacpp", "/v1/models"), (8000, "vllm", "/v1/models"), (30000, "sglang", "/v1/models"),
              (5001, "koboldcpp", "/v1/models"), (10240, "mlx", "/v1/models"))
HELLO_EVERY_S = 60
_HELLO_NOW = threading.Event()          # движок запущен/остановлен — хаб узнаёт сразу, а не через минуту
_PORT_ARG_RE = re.compile(r"--port[ =](\d{2,5})(?!\d)")
_MLX_CMD_RE = re.compile(r"mlx[_-]lm|mlx[_-]vlm|mlx-omni-server", re.I)


def hello_soon(*delays):
    """Внеочередной hello: сразу и/или через delays секунд (движку нужно время, чтобы загрузить модель)."""
    for d in (delays or (0,)):
        if d <= 0:
            _HELLO_NOW.set()
        else:
            t = threading.Timer(d, _HELLO_NOW.set)
            t.daemon = True
            t.start()


def _kind_from_cmd(cmd):
    c = cmd or ""
    if _MLX_CMD_RE.search(c):
        return "mlx"
    for rx, kind in ((r"ollama", "ollama"), (r"vllm", "vllm"), (r"sglang", "sglang"), (r"koboldcpp", "koboldcpp"),
                     (r"LM Studio|\blms\b", "lmstudio"), (r"ik_llama|[\\/]ik[^\\/]*[\\/]", "ik_llama"), (r"llama", "llamacpp")):
        if re.search(rx, c, re.I):
            return kind
    return ""


def _mlx_processes():
    """mlx_lm.server и родственные идут как python — llama_processes их по имени не видит."""
    out = []
    try:
        if psutil:
            for p in psutil.process_iter(['pid', 'cmdline']):
                cmd = " ".join(p.info.get('cmdline') or [])
                if _MLX_CMD_RE.search(cmd):
                    out.append({"pid": p.info['pid'], "cmd": cmd[:400]})
        elif not IS_WIN:
            rc, text, _ = _run(["ps", "-axo", "pid=,args="], timeout=8)
            for line in (text or "").splitlines():
                parts = line.strip().split(None, 1)
                if len(parts) == 2 and _MLX_CMD_RE.search(parts[1]):
                    out.append({"pid": int(parts[0]) if parts[0].isdigit() else 0, "cmd": parts[1][:400]})
    except Exception:
        pass
    return out


def llm_port_owners():
    """Порты LLM-серверов, известные по процессам: запущенные этим агентом (llama_server_start, загрузчик) и найденные
    в системе. -> {порт: вид движка}. Так виден движок на нестандартном порту."""
    owners = {}
    try:
        with _TIERED_LOCK:
            for port, r in _TIERED_RUNS.items():
                if r.get('state') not in ('stopped', 'error'):
                    owners[int(port)] = "blackfox"
    except Exception:
        pass
    procs = []
    try:
        procs += [{"cmd": " ".join(map(str, getattr(_LLAMA_STARTED.get(pid), "args", None) or []))} for pid in _llama_started_pids()]
    except Exception:
        pass
    for fn in (llama_processes, _mlx_processes):
        try:
            procs += fn()
        except Exception:
            pass
    for p in procs:
        cmd = p.get("cmd") or ""
        m = _PORT_ARG_RE.search(cmd)
        if m and 1 <= int(m.group(1)) <= 65535:
            owners.setdefault(int(m.group(1)), _kind_from_cmd(cmd) or "llamacpp")
        elif _MLX_CMD_RE.search(cmd):
            owners.setdefault(8080, "mlx")                 # mlx_lm.server без --port слушает 8080
    return owners


def _llm_kind(kind, rows):
    """Уточнение вида движка по ответу /v1/models (на 8080 может быть и llama-server, и mlx_lm.server)."""
    owned = {str(m.get("owned_by") or "").lower() for m in rows if isinstance(m, dict)}
    if "vllm" in owned:
        return "vllm"
    if "llamacpp" in owned or any(isinstance(m, dict) and isinstance(m.get("meta"), dict) for m in rows):
        return "llamacpp" if kind not in ("blackfox", "ik_llama") else kind
    if "organization_owner" in owned:
        return "lmstudio"
    if "library" in owned and kind == "ollama":
        return "ollama"
    return kind


def _probe_llm(host, port, kind, path, timeout):
    try:
        with urllib.request.urlopen("http://%s:%d%s" % (host, port, path), timeout=timeout) as r:
            data = json.loads(r.read(500_000).decode("utf-8", "replace"))
    except Exception:
        return None
    rows = data.get("data") if isinstance(data, dict) and isinstance(data.get("data"), list) else \
        data.get("models") if isinstance(data, dict) and isinstance(data.get("models"), list) else []
    models = [str(m.get("id") or m.get("name") or "")[:160] for m in rows if isinstance(m, dict)]
    return {"port": port, "kind": _llm_kind(kind, rows), "models": [m for m in models if m][:50]}


def detect_llm(timeout=0.3, probes=None, host="127.0.0.1", owners=None):
    """LLM-серверы, запущенные на этом узле. -> [{"port", "kind", "models": [имена]}]. Опрашиваются известные порты
    всех движков и порты из командных строк запущенных LLM-процессов; порты — параллельно, с коротким тайм-аутом:
    поиск идёт при установке, раз в минуту и после смены движка, он не должен задерживать агент."""
    if probes is None:
        probes = LLM_PROBES
        if owners is None:
            owners = llm_port_owners()
    owners = owners or {}
    plan, seen = [], set()
    for port, kind, path in probes:
        if port not in seen:
            seen.add(port)
            plan.append((port, owners.get(port) or kind, path))
    for port, kind in sorted(owners.items()):
        if port not in seen:
            seen.add(port)
            plan.append((port, kind, "/api/tags" if kind == "ollama" else "/v1/models"))
    res = []
    if plan:
        import concurrent.futures
        with concurrent.futures.ThreadPoolExecutor(max_workers=min(8, len(plan))) as ex:
            res = list(ex.map(lambda p: _probe_llm(host, p[0], p[1], p[2], timeout), plan))
    out = [r for r in res if r]
    if host == "127.0.0.1":
        # порт загрузчика, где модель ещё грузится, молчит; хаб должен знать, что это смена движка, а не пропажа узла
        answered = {r["port"] for r in out}
        try:
            with _TIERED_LOCK:
                loading = [(int(p), r.get("model") or "") for p, r in _TIERED_RUNS.items()
                           if r.get("state") == "loading" and r["process"].poll() is None]
        except Exception:
            loading = []
        out += [{"port": p, "kind": "blackfox", "models": [], "loading": True, "model": m[:160]}
                for p, m in loading if p not in answered]
    return out


ROTATE_GRACE_S = 24 * 3600
RENEW_AFTER = 0.66            # доля срока сертификата, после которой узел продлевает его сам
_creds_path = {"path": None}  # откуда загружена личность — туда же пишется новый ключ при ротации


def rotate_key(new_kver, k_node_hex):
    """Плановая ротация ключа узла (ADR §4.2). Новый ключ становится текущим, прежний действует ещё ROTATE_GRACE_S:
    если ответ хабу потеряется, хаб продолжит подписывать прежним ключом, и узел его примет. Повтор той же ротации
    безвреден. -> (ok, причина)."""
    try:
        new_kver, key = int(new_kver), bytes.fromhex(str(k_node_hex or ""))
    except (TypeError, ValueError):
        return False, "new_kver и k_node заданы неверно"
    cur = int(NODE_CREDS.get("kver") or 0)
    if len(key) != 32:
        return False, "k_node — 32 байта в hex"
    if new_kver == cur and hmac.compare_digest(key, NODE_CREDS.get("k_node") or b""):
        return True, ""                                   # эта ротация уже принята (ответ в прошлый раз потерялся)
    if new_kver != cur + 1:
        return False, "ожидается версия ключа %d" % (cur + 1)
    updated = dict(NODE_CREDS, kver=new_kver, k_node=key, kver_prev=cur, k_node_prev=NODE_CREDS["k_node"],
                   prev_until=time.time() + ROTATE_GRACE_S)
    if _creds_path["path"]:
        stored = {"v": 2, "node_id": updated["node_id"], "kver": new_kver, "k_node": key.hex(), "v1_disabled": bool(updated.get("v1_disabled")),
                  "kver_prev": cur, "k_node_prev": updated["k_node_prev"].hex(), "prev_until": updated["prev_until"]}
        try:
            save_node_creds(_creds_path["path"], stored)   # сначала диск: после перезапуска узел не останется со старым ключом
        except OSError as e:
            return False, "ключ не сохранён: %s" % e
    NODE_CREDS.update(updated)
    print("[*] ключ узла сменён: версия %d (прежняя действует ещё сутки)" % new_kver, flush=True)
    return True, ""


def revoke_self(reason=""):
    """Отзыв узла хабом (ADR §4.4): ключи стираются, автозапуск снимается, агент завершается. Запись — в локальный журнал."""
    time.sleep(1.0)                                        # ответ хабу должен успеть уйти
    actions_log("revoked_by_hub", {"reason": reason}, {"ok": True})
    print("[!] узел отозван хабом%s: ключи стираются, агент завершается" % (" (%s)" % reason[:120] if reason else ""), flush=True)
    try:
        import shield
        shield.NodeCreds(_AGENT_DIR).clear()
    except Exception:
        pass
    for path in (_creds_path["path"], os.path.join(_AGENT_DIR, CREDS_FILE_NAME)):
        if path:
            try:
                os.remove(path)
            except OSError:
                pass
    NODE_CREDS.clear()
    if not os.environ.get("BLACKFOX_KEEP_AUTOSTART"):
        try:
            apply_plan(autostart_plan(), undo=True)
        except Exception:
            pass
    os._exit(0)


def cert_times(cert_path):
    """-> (not_before, not_after) сертификата в секундах UNIX."""
    import ssl
    info = ssl._ssl._test_decode_cert(str(cert_path))
    return ssl.cert_time_to_seconds(info["notBefore"]), ssl.cert_time_to_seconds(info["notAfter"])


def renew_due(cert_path, now=None):
    """Пора ли продлевать сертификат узла: прошло больше RENEW_AFTER его срока. Истёкший сам не продлевается
    (нужен код переподключения от владельца)."""
    try:
        start, end = cert_times(cert_path)
    except Exception:
        return False
    now = time.time() if now is None else now
    return start + (end - start) * RENEW_AFTER <= now < end


def renew_cert(data_dir, creds=None):
    """Продление сертификата узла (ADR §4.3): узел просит новую пару по контуру со СТАРЫМ сертификатом и подписью,
    сохраняет её и подтверждает уже НОВЫМ сертификатом — только тогда хаб отзывает старый. -> True, если продлён."""
    import shield
    creds = creds or shield.NodeCreds(data_dir)
    hub = (creds.meta().get("hub_url") or "").rstrip("/")
    if not (NODE_CREDS and creds.present() and hub):
        return False

    def call(path, extra=None):
        body = dict({"node_id": NODE_CREDS["node_id"], "kver": NODE_CREDS["kver"], "time": int(time.time())}, **(extra or {}))
        raw = json.dumps(body).encode("utf-8")
        headers = sign_headers_v2(NODE_CREDS["k_node"], NODE_CREDS["node_id"], NODE_CREDS["kver"], "POST", path, raw, direction="n2h")
        return shield._post_json(creds.opener(), hub + path, None, headers=headers, timeout=30, raw=raw)
    data = call("/api/node/renew")
    if not data.get("cert_pem") or not data.get("key_pem_enc"):
        return False
    meta = creds.meta()
    creds.save({"ca_pem": creds.ca.read_text(encoding="ascii"), "cert_pem": data["cert_pem"], "key_pem": data["key_pem_enc"],
                "key_pass": data["key_pass"], "identity": meta.get("identity"), "node_port": meta.get("node_port")}, hub)
    call("/api/node/renew/confirm", {"sha256": data.get("sha256")})      # уже с новым сертификатом
    print("[*] сертификат узла продлён", flush=True)
    return True


def hello_once(data_dir, creds=None):
    """Сигнал узла хабу (ADR §3.3, шаг 8): «я жив», найденные LLM-серверы, версия агента. Идёт от узла к хабу по
    контуру, поэтому работает и без входящей связности (закрытый брандмауэр, NAT). В ответе хаб сообщает состояние
    kill-switch — узел, до которого хаб не дотягивается сам, получает остановку и её снятие этим путём.
    -> ответ хаба (dict) или None, если узел не зачислен."""
    import shield
    creds = creds or shield.NodeCreds(data_dir)
    hub = (creds.meta().get("hub_url") or "").rstrip("/")
    if not (NODE_CREDS and creds.present() and hub):
        return None
    llm = detect_llm()
    LLM_PROXY_PORTS.update(item["port"] for item in llm)        # найденный порт сразу доступен хабу через /llm/<порт>
    body = {"node_id": NODE_CREDS["node_id"], "kver": NODE_CREDS["kver"], "agent_version": VERSION, "build": BUILD,
            "llm": llm, "halt": {"active": _HALT["active"], "by": _HALT["by"]}, "time": int(time.time())}
    raw = json.dumps(body).encode("utf-8")
    headers = sign_headers_v2(NODE_CREDS["k_node"], NODE_CREDS["node_id"], NODE_CREDS["kver"], "POST", "/api/node/hello", raw,
                              direction="n2h")
    res = shield._post_json(creds.opener(), hub + "/api/node/hello", None, headers=headers, timeout=20, raw=raw)
    want = res.get("halt") if isinstance(res, dict) else None
    if isinstance(want, bool) and want != _HALT["active"] and (want or _HALT["by"] in ("hub", "agent")):
        halt_set(want, by="hub", reason=str(res.get("halt_reason") or ""))      # остановку человека на узле хаб не снимает
    return res


def hello_loop(data_dir, stop=None):
    while not (stop and stop.is_set()):
        try:
            hello_once(data_dir)
        except Exception as e:
            print("[~] hello: хаб не ответил (%s)" % str(e)[:120], file=sys.stderr)
        try:
            if renew_due(os.path.join(data_dir, "shield", "node.crt")):
                renew_cert(data_dir)
        except Exception as e:
            print("[~] продление сертификата не удалось (%s)" % str(e)[:120], file=sys.stderr)
        for _ in range(HELLO_EVERY_S):                     # раз в минуту — или сразу после смены движка (hello_soon)
            if (stop and stop.is_set()) or _HELLO_NOW.wait(1.0):
                break
        _HELLO_NOW.clear()


def leave_node(data_dir):
    """`node_agent.py leave`: выйти из кластера. Хаб отзывает сертификат и личность узла; на узле стираются ключи,
    снимаются автозапуск и правило брандмауэра. -> True, если хаб подтвердил (ключи стираются в любом случае)."""
    import shield
    creds = shield.NodeCreds(data_dir)
    creds_file = os.path.join(data_dir, CREDS_FILE_NAME)
    confirmed = False
    try:
        me = load_node_creds(creds_file)
        hub = (creds.meta().get("hub_url") or "").rstrip("/")
        raw = json.dumps({"node_id": me["node_id"], "kver": me["kver"], "time": int(time.time())}).encode("utf-8")
        headers = sign_headers_v2(me["k_node"], me["node_id"], me["kver"], "POST", "/api/node/bye", raw, direction="n2h")
        res = shield._post_json(creds.opener(), hub + "/api/node/bye", None, headers=headers, timeout=20, raw=raw)
        confirmed = bool(isinstance(res, dict) and res.get("status") == "ok")
    except Exception as e:
        print("BlackFox: хаб не подтвердил выход (%s) — ключи на узле всё равно стираются; владелец отзовёт узел сам" % str(e)[:160],
              file=sys.stderr)
    for path in (creds_file, creds_file + ".new"):
        try:
            os.remove(path)
        except OSError:
            pass
    creds.clear()
    return confirmed


def device_fingerprint(salt=""):
    """Отпечаток устройства: по нему хаб узнаёт переустановку на той же машине и держит резерв кода за ней.
    Идентификатор машины наружу не уходит — только его хэш с солью (отпечатком ЦС хаба)."""
    mid = ""
    try:
        if SYSTEM == "Windows":
            import winreg
            with winreg.OpenKey(winreg.HKEY_LOCAL_MACHINE, r"SOFTWARE\Microsoft\Cryptography") as k:
                mid = str(winreg.QueryValueEx(k, "MachineGuid")[0])
        elif SYSTEM == "Darwin":
            out = subprocess.run(["ioreg", "-rd1", "-c", "IOPlatformExpertDevice"], capture_output=True, text=True, timeout=5).stdout
            m = re.search(r'"IOPlatformUUID"\s*=\s*"([^"]+)"', out)
            mid = m.group(1) if m else ""
        else:
            for path in ("/etc/machine-id", "/var/lib/dbus/machine-id"):
                if os.path.isfile(path):
                    with open(path, encoding="ascii", errors="replace") as f:
                        mid = f.read().strip()
                    break
    except Exception:
        mid = ""
    if not mid:
        import uuid
        mid = "node-%012x-%s" % (uuid.getnode(), socket.gethostname())
    return hashlib.sha256((mid + "|" + str(salt)).encode("utf-8", "replace")).hexdigest()


def _own_address_towards(host, port):
    """Свой адрес на том интерфейсе, через который виден хаб, — именно его хаб увидит адресом соединения."""
    family = socket.AF_INET6 if ":" in host else socket.AF_INET
    with socket.socket(family, socket.SOCK_DGRAM) as sock:
        sock.connect((host, port))
        return sock.getsockname()[0]


def enroll_node(params, data_dir):
    """Зачислить этот узел в кластер. params: {"shield": адрес контура хаба, "code": код, "ca_pin": отпечаток ЦС}.
    -> {"node_id", "creds_file"}. Отказ — исключение shield.EnrollError (code: mitm_suspected, not_found, …)."""
    import shield
    import ssl
    if not getattr(ssl, "HAS_TLSv1_3", False):
        # контур хаба принимает только TLS 1.3; без этой проверки отказ приходит непонятным «tlsv1 alert protocol version»
        raise shield.EnrollError("no_tls13", "Python %s (%s) на узле не умеет TLS 1.3, нужный контуру. Спарьте узел заново "
                                 "командой из «🔗 Подключение»: установщик сам поставит подходящий Python"
                                 % (platform.python_version(), ssl.OPENSSL_VERSION))
    shield_url = str(params.get("shield") or "").rstrip("/")
    parts = urllib.parse.urlsplit(shield_url)
    if parts.scheme != "https" or not parts.hostname:
        raise shield.EnrollError("bad_params", "нужен адрес контура хаба вида https://<хаб>:8767")
    ca_pin = str(params.get("ca_pin") or "")
    try:
        gpus, ram = sample_gpus(), sample_ram()
    except Exception:
        gpus, ram = [], {}
    payload = {"code": str(params.get("code") or ""), "hostname": socket.gethostname(),
               "platform": "%s-%s" % (SYSTEM.lower(), platform.machine().lower()),
               "ts_ip": _own_address_towards(parts.hostname, parts.port or 8767),
               "device_fp": device_fingerprint(shield.normalise_pin(ca_pin)),
               "hw": {"cpu": {"name": cpu_brand(), "cores": os.cpu_count()}, "ram": ram, "gpus": gpus},
               "agent_port": int(params.get("agent_port") or 8766), "mux": True,      # один порт: контур и открытый HTTP вместе
               "migrate": bool(params.get("migrate")),                                # перевод работающего узла: общий секрет ещё действует
               "llm": detect_llm(), "agent_version": VERSION, "py": {"version": platform.python_version(), "tls13": bool(getattr(__import__("ssl"), "HAS_TLSv1_3", False))}}
    data = shield.enroll_client(shield_url, ca_pin, payload)
    node, c = data["node_id"], data["creds"]
    os.makedirs(data_dir, exist_ok=True)
    creds = shield.NodeCreds(data_dir)
    creds_file = os.path.join(data_dir, CREDS_FILE_NAME)
    try:
        creds.save({"ca_pem": data["ca_pem"], "cert_pem": data["cert_pem"], "key_pem": data["key_pem_enc"], "key_pass": data["key_pass"],
                    "identity": data["identity"], "node_port": payload["agent_port"]}, shield_url)
        protection = save_node_creds(creds_file, c, shield._restrict)
        if isinstance(data.get("release_pub"), dict) and data["release_pub"].get("n"):
            # ключ релиза закрепляется при установке: дальше узел применяет только обновления, подписанные им
            with open(os.path.join(data_dir, "release_pub.json"), "w", encoding="utf-8") as f:
                json.dump({"n": str(data["release_pub"]["n"]), "e": 65537}, f)
            with open(os.path.join(data_dir, "release_seq"), "w", encoding="ascii") as f:
                f.write(str(int(data.get("release_seq") or 0)))
        k_node = bytes.fromhex(c["k_node"])
        body = {"node_id": node, "code_id": data["code_id"], "kver": c["kver"], "probe": data["probe"]}
        shield.enroll_complete(shield_url, creds, body,
                               lambda raw: sign_headers_v2(k_node, node, c["kver"], "POST", "/api/enroll/complete", raw, direction="n2h"))
    except Exception:
        # зачисление не подтверждено — ключи не оставляем: хаб отзовёт выданное, повторная установка получит новые
        for path in (creds_file, creds_file + ".new"):
            try:
                os.remove(path)
            except OSError:
                pass
        creds.clear()
        raise
    return {"node_id": node, "creds_file": creds_file, "trust": data.get("trust"), "profile": data.get("profile"),
            "creds_protection": protection}


# ---------------------------------------------------------------------------
# Bastion Э3в (ADR §3.3, шаги 5–6): автозапуск без секретов и правило брандмауэра до первого прослушивания порта.
# Обе вещи сначала строятся как план — что будет записано и какие команды выполнены, — и только потом применяются:
# человек на узле видит план командой `show`, а тесты проверяют его, ничего не меняя в системе.
# ---------------------------------------------------------------------------
AUTOSTART_NAME = "BlackFoxAgent"
TAILNET_SOURCES = ("100.64.0.0/10", "fd7a:115c:a1e0::/48")


def _pythonw(python):
    """На Windows агент в автозапуске идёт под pythonw.exe: без окна консоли."""
    cand = os.path.join(os.path.dirname(python), "pythonw.exe")
    return cand if SYSTEM == "Windows" and os.path.isfile(cand) else python


def autostart_plan(python=None, agent_file=None, system=None, home=None):
    """Запись автозапуска агента для этой системы. В ней только путь к Python и к агенту: личность и контур агент
    находит в своей папке сам, секретов в автозапуске нет (L8).
    -> {"kind", "files": {путь: текст}, "commands": [[...]], "undo": [[...]], "note"}"""
    python, agent_file = python or sys.executable, agent_file or AGENT_FILE
    system, home = system or SYSTEM, home or os.path.expanduser("~")
    workdir = os.path.dirname(agent_file)
    if system == "Windows":
        value = '"%s" -I "%s"' % (_pythonw(python), agent_file)
        key = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run"
        return {"kind": "hkcu_run", "files": {},
                "commands": [["reg", "add", key, "/v", AUTOSTART_NAME, "/t", "REG_SZ", "/d", value, "/f"]],
                "undo": [["reg", "delete", key, "/v", AUTOSTART_NAME, "/f"]],
                "note": "запись в автозапуске пользователя (HKCU Run): права администратора не нужны"}
    if system == "Darwin":
        path = os.path.join(home, "Library", "LaunchAgents", "com.blackfox.agent.plist")
        plist = ('<?xml version="1.0" encoding="UTF-8"?>\n'
                 '<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">\n'
                 '<plist version="1.0"><dict>\n'
                 '  <key>Label</key><string>com.blackfox.agent</string>\n'
                 '  <key>ProgramArguments</key><array><string>%s</string><string>-I</string><string>%s</string></array>\n'
                 '  <key>WorkingDirectory</key><string>%s</string>\n'
                 '  <key>RunAtLoad</key><true/><key>KeepAlive</key><true/>\n'
                 '  <key>StandardOutPath</key><string>%s</string><key>StandardErrorPath</key><string>%s</string>\n'
                 '</dict></plist>\n') % (python, agent_file, workdir, os.path.join(workdir, "agent.log"), os.path.join(workdir, "agent.log"))
        return {"kind": "launchagent", "files": {path: plist},
                "commands": [["launchctl", "unload", path], ["launchctl", "load", "-w", path]],
                "undo": [["launchctl", "unload", "-w", path]], "remove_files": [path],
                "note": "LaunchAgent пользователя: агент стартует при входе и перезапускается при сбое"}
    unit_path = os.path.join(home, ".config", "systemd", "user", "blackfox-agent.service")
    unit = ("[Unit]\nDescription=BlackFox node agent\nAfter=network-online.target\n\n"
            "[Service]\nExecStart=%s -I %s\nWorkingDirectory=%s\nRestart=always\nRestartSec=5\n\n"
            "[Install]\nWantedBy=default.target\n") % (python, agent_file, workdir)
    return {"kind": "systemd_user", "files": {unit_path: unit},
            "commands": [["systemctl", "--user", "daemon-reload"], ["systemctl", "--user", "enable", "--now", "blackfox-agent.service"],
                         ["loginctl", "enable-linger"]],
            "undo": [["systemctl", "--user", "disable", "--now", "blackfox-agent.service"]], "remove_files": [unit_path],
            "note": "служба systemd пользователя; enable-linger — чтобы агент работал без входа в систему (может спросить пароль)"}


def firewall_plan(python=None, port=8766, system=None):
    """Правило брандмауэра для входящих соединений агента — только из тейлнета. Создаётся до первого прослушивания:
    иначе Windows покажет окно «Разрешить доступ», а «Отмена» в нём создаёт блокирующее правило, которое потом
    незаметно мешает хабу достучаться до узла. -> {"kind", "commands", "elevated", "script", "note"}"""
    python, system = python or sys.executable, system or SYSTEM
    port = int(port)
    if system == "Windows":
        programs = sorted({python, _pythonw(python)})
        lines = ["$ErrorActionPreference = 'SilentlyContinue'"]
        for prog in programs:                       # блок-правила, оставшиеся от «Отмена» в окне «Разрешить доступ»
            lines.append("Get-NetFirewallApplicationFilter -Program '%s' | Get-NetFirewallRule | Where-Object { $_.Action -eq 'Block' } | Remove-NetFirewallRule"
                         % prog.replace("'", "''"))
        lines.append("Remove-NetFirewallRule -DisplayName '%s'" % AUTOSTART_NAME)
        for prog in programs:
            lines.append("New-NetFirewallRule -DisplayName '%s' -Direction Inbound -Action Allow -Program '%s' -Protocol TCP "
                         "-LocalPort %d -RemoteAddress %s -Profile Any | Out-Null"
                         % (AUTOSTART_NAME, prog.replace("'", "''"), port, ",".join(TAILNET_SOURCES)))
        script = "\n".join(lines)
        encoded = base64.b64encode(script.encode("utf-16-le")).decode("ascii")
        launcher = ("Start-Process powershell -Verb RunAs -Wait -WindowStyle Hidden -ArgumentList "
                    "'-NoProfile','-ExecutionPolicy','Bypass','-EncodedCommand','%s'" % encoded)
        return {"kind": "windows_firewall", "elevated": True, "script": script,
                "commands": [["powershell", "-NoProfile", "-Command", launcher]],
                "note": "одно окно UAC: удаляются блокирующие правила для Python агента и создаётся разрешение только из тейлнета"}
    if system == "Darwin":
        return {"kind": "macos_app_firewall", "elevated": False, "script": "", "commands": [],
                "note": "если включён брандмауэр приложений, система один раз спросит «Разрешить входящие» для Python агента"}
    ufw = shutil.which("ufw")
    if ufw:
        return {"kind": "ufw", "elevated": True, "script": "",
                "commands": [["sudo", "ufw", "allow", "in", "on", "tailscale0", "to", "any", "port", str(port), "proto", "tcp"]],
                "note": "ufw: вход на порт агента только с интерфейса Tailscale (спросит пароль sudo)"}
    if shutil.which("firewall-cmd"):
        return {"kind": "firewalld", "elevated": True, "script": "",
                "commands": [["sudo", "firewall-cmd", "--permanent", "--zone=trusted", "--add-interface=tailscale0"],
                             ["sudo", "firewall-cmd", "--reload"]],
                "note": "firewalld: интерфейс Tailscale добавляется в доверенную зону (спросит пароль sudo)"}
    return {"kind": "none", "elevated": False, "script": "", "commands": [], "note": "брандмауэр не обнаружен — правило не требуется"}


def apply_plan(plan, undo=False, run=None):
    """Применить план: записать файлы и выполнить команды (undo=True — отменить). run — подмена subprocess.run в тестах.
    -> [(команда, код возврата)]"""
    run = run or (lambda cmd: subprocess.run(cmd, capture_output=True, timeout=120).returncode)
    done = []
    if not undo:
        for path, text in (plan.get("files") or {}).items():
            os.makedirs(os.path.dirname(path), exist_ok=True)
            with open(path, "w", encoding="utf-8") as f:
                f.write(text)
    for cmd in plan.get("undo" if undo else "commands") or []:
        try:
            done.append((cmd, run(cmd)))
        except (OSError, subprocess.SubprocessError):
            done.append((cmd, -1))
    if undo:
        for path in plan.get("remove_files") or []:
            try:
                os.remove(path)
            except OSError:
                pass
    return done


def plan_cli(name, args):
    """`node_agent.py autostart show|install|remove` и `node_agent.py fix-firewall [show] [--port N]`."""
    action = args[0] if args and not args[0].startswith("-") else ("install" if name == "autostart" else "apply")
    port = int(args[args.index("--port") + 1]) if "--port" in args and len(args) > args.index("--port") + 1 else 8766
    plan = autostart_plan() if name == "autostart" else firewall_plan(port=port)
    print("BlackFox: %s" % plan["note"])
    if action == "show":
        for path in plan.get("files") or {}:
            print("  файл: %s" % path)
        for cmd in plan.get("commands") or []:
            print("  команда: %s" % " ".join(cmd)[:300])
        return 0
    done = apply_plan(plan, undo=action == "remove")
    # не считаются сбоем: выгрузка ещё не загруженного LaunchAgent и enable-linger (без него агент работает после входа)
    failed = [cmd for cmd, rc in done if rc != 0 and cmd[:2] != ["launchctl", "unload"] and cmd[:1] != ["loginctl"]]
    if failed:
        print("BlackFox: не выполнено: %s" % "; ".join(" ".join(c)[:120] for c in failed), file=sys.stderr)
        return 1
    return 0


def _restart_self():
    """Перезапуск агента теми же аргументами (после миграции он поднимается с личностью и одним портом)."""
    time.sleep(1.0)                                    # ответ хабу должен успеть уйти
    if os.environ.get("XPC_SERVICE_NAME", "").startswith("com.blackfox") or os.environ.get("INVOCATION_ID"):
        os._exit(0)                                    # launchd / systemd перезапустят сами
    for srv in _SERVERS:
        try:
            srv.shutdown()
            srv.server_close()
        except Exception:
            pass
    try:
        _spawn_self(AGENT_FILE)
    except Exception:
        pass
    os._exit(0)


RUNTIME_PROBE = "import sys,ssl;print(int(sys.version_info>=(3,9) and ssl.HAS_TLSv1_3))"
RUNTIME_MAX_BYTES = 300 * 1024 * 1024
RUNTIME_DIR_NAME = "python"                 # как у установщика: <папка агента>/python/bin/python3


def _runtime_platform():
    """Имя платформы приватной среды Python (как у установщика и --add-runtime) или ''."""
    m = platform.machine().lower()
    arm, x64 = m in ("arm64", "aarch64"), m in ("x86_64", "amd64")
    if SYSTEM == "Darwin":
        return "macos-arm64" if arm else "macos-x86_64" if x64 else ""
    if SYSTEM == "Linux":
        return "linux-aarch64" if arm else "linux-x86_64" if x64 else ""
    return ""


def _runtime_ok(python):
    try:
        r = subprocess.run([python, "-I", "-c", RUNTIME_PROBE], capture_output=True, text=True, timeout=30)
        return r.returncode == 0 and r.stdout.strip() == "1"
    except (OSError, subprocess.SubprocessError):
        return False


def _fetch_runtime(url, dest, peer_ip=None):
    """Скачать архив среды в файл. TLS проверяется; если на узле нет хранилища ЦС, по подписанной команде (peer_ip)
    архив берётся и без проверки сертификата — подлинность тогда даёт sha256 из той же команды (как _fetch_update).
    В URL только короткоживущий билет хаба, код зачисления по такому каналу не уходит. -> sha256 скачанного."""
    import ssl
    req = urllib.request.Request(url, headers={"User-Agent": "BlackFoxAgent/" + VERSION})
    ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_CLIENT)
    ctx.load_default_certs()
    try:
        resp = urllib.request.urlopen(req, timeout=60, context=ctx)
    except urllib.error.URLError as e:
        if not (url.startswith("https://") and isinstance(getattr(e, "reason", None), ssl.SSLCertVerificationError) and peer_ip):
            raise
        ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_CLIENT)
        ctx.check_hostname = False
        ctx.verify_mode = ssl.CERT_NONE
        resp = urllib.request.urlopen(req, timeout=60, context=ctx)
    digest, size = hashlib.sha256(), 0
    with resp, open(dest, "wb") as f:
        while True:
            chunk = resp.read(1024 * 1024)
            if not chunk:
                break
            size += len(chunk)
            if size > RUNTIME_MAX_BYTES:
                raise ValueError("архив среды больше %d МБ" % (RUNTIME_MAX_BYTES // 1048576))
            digest.update(chunk)
            f.write(chunk)
    return digest.hexdigest()


def install_private_runtime(spec, peer_ip=None, agent_dir=None):
    """Поставить приватную среду Python с хаба рядом с агентом (то же, что делает установщик зачисления).
    spec — из подписанной команды enroll_v2: {"base": адрес хаба, "ticket": билет, "pins": {платформа: sha256}}.
    -> путь к python3 новой среды. Отказ — ValueError с понятной причиной."""
    agent_dir = agent_dir or _AGENT_DIR
    plat = _runtime_platform()
    pins = spec.get("pins") if isinstance(spec.get("pins"), dict) else {}
    sha = str(pins.get(plat) or "").lower()
    if not plat or not re.fullmatch(r"[0-9a-f]{64}", sha):
        raise ValueError("на хабе нет среды Python для %s: владелец добавляет её командой "
                         "python hub_server.py --add-runtime %s <архив>" % (plat or "этой системы", plat or "<платформа>"))
    base, ticket = str(spec.get("base") or "").rstrip("/"), str(spec.get("ticket") or "")
    if not re.match(r"^https?://[^/?#]+$", base) or not re.fullmatch(r"[\w-]{8,100}", ticket):
        raise ValueError("в команде хаба неверный адрес или билет среды Python")
    final = os.path.join(agent_dir, RUNTIME_DIR_NAME)
    python = os.path.join(final, "bin", "python3")
    marker = os.path.join(final, ".blackfox-runtime")
    try:
        with open(marker, encoding="ascii") as f:
            if f.read().strip() == sha and _runtime_ok(python):
                return python                         # эта среда уже стоит (повторная попытка перевода)
    except OSError:
        pass
    archive = os.path.join(agent_dir, "python-runtime.tgz")
    stage = final + ".new"
    try:
        got = _fetch_runtime("%s/e/runtime/%s?u=%s" % (base, plat, ticket), archive, peer_ip)
        if got != sha:
            raise ValueError("среда Python с хаба не совпала по sha256 (%s…) — установка остановлена" % got[:12])
        shutil.rmtree(stage, ignore_errors=True)
        os.makedirs(stage)
        r = subprocess.run(["tar", "-xzf", archive, "-C", stage, "--strip-components", "1"], capture_output=True, text=True, timeout=300)
        if r.returncode:
            raise ValueError("архив среды Python не распакован: %s" % (r.stderr or "").strip()[-200:])
        if not _runtime_ok(os.path.join(stage, "bin", "python3")):
            raise ValueError("приватная среда Python не запустилась или в ней нет TLS 1.3")
        old = final + ".old"
        shutil.rmtree(old, ignore_errors=True)
        if os.path.exists(final):
            os.replace(final, old)
        os.replace(stage, final)
        shutil.rmtree(old, ignore_errors=True)
        with open(marker, "w", encoding="ascii") as f:
            f.write(sha)
    finally:
        for leftover in (archive,):
            try:
                os.remove(leftover)
            except OSError:
                pass
        shutil.rmtree(stage, ignore_errors=True)
    return python


def _enroll_with(python, params, agent_dir=None):
    """Зачисление тем же агентом под другим Python (`node_agent.py enroll`). -> node_id. Отказ — ValueError."""
    r = subprocess.run([python, "-I", AGENT_FILE, "enroll", "--data", agent_dir or _AGENT_DIR], input=json.dumps(params).encode("utf-8"),
                       capture_output=True, timeout=180, cwd=os.path.dirname(AGENT_FILE) or None)
    out, err = r.stdout.decode("utf-8", "replace"), r.stderr.decode("utf-8", "replace")
    if r.returncode:
        raise ValueError((err.strip().splitlines() or ["код %d" % r.returncode])[-1].replace("BlackFox: ", "")[:300])
    m = re.search(r"узел (\S+) подключён", out)
    return m.group(1) if m else ""


def _restart_on_python(python):
    """После перевода со сменой Python: автозапуск указывает на новый Python, агент поднимается уже им."""
    time.sleep(1.0)                                    # ответ хабу должен успеть уйти
    plan = autostart_plan(python=python)
    launchd = os.environ.get("XPC_SERVICE_NAME", "").startswith("com.blackfox")
    systemd = bool(os.environ.get("INVOCATION_ID"))
    installed = any(os.path.isfile(p) for p in plan.get("files") or {})
    if installed or launchd or systemd:
        for path, text in (plan.get("files") or {}).items():
            try:
                os.makedirs(os.path.dirname(path), exist_ok=True)
                with open(path, "w", encoding="utf-8") as f:
                    f.write(text)
            except OSError:
                pass
    if launchd or systemd:
        # launchd/systemd держат прежний путь к Python в памяти: перечитать запись и перезапустить службу. Команды —
        # отдельным сеансом: выгрузка службы завершает этот процесс, а загрузка должна выполниться после неё
        cmds = ([["launchctl", "unload", p] for p in plan["files"]] + [["launchctl", "load", "-w", p] for p in plan["files"]]) if launchd \
            else [["systemctl", "--user", "daemon-reload"], ["systemctl", "--user", "restart", "blackfox-agent.service"]]
        script = "sleep 1; " + "; ".join(" ".join(shlex_quote(a) for a in c) for c in cmds)
        try:
            subprocess.Popen(["/bin/sh", "-c", script], start_new_session=True, close_fds=True,
                             stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
            time.sleep(30)                             # служба завершит этот процесс сама
        except OSError:
            pass
        os._exit(0)
    for srv in _SERVERS:
        try:
            srv.shutdown()
            srv.server_close()
        except Exception:
            pass
    try:
        _spawn_self(AGENT_FILE, python=python)
    except Exception:
        pass
    os._exit(0)


def shlex_quote(arg):
    import shlex
    return shlex.quote(str(arg))


def enroll_v2(args, peer=None):
    """Перевод работающего узла на свои ключи командой хаба (ADR §6.3, шаг M4). Команда подписана действующим общим
    секретом вместе с отпечатком ЦС, поэтому подменить отпечаток по пути нельзя. Узел сам проходит зачисление и
    перезапускается; общий секрет он принимает до финализации — если что-то пойдёт не так, хаб по-прежнему его видит.
    Узел на Python без TLS 1.3 (CLT python3 на macOS) сначала ставит приватную среду с хаба (args["runtime"]),
    проходит зачисление ею и переводит на неё автозапуск."""
    if NODE_CREDS:
        return {"ok": True, "output": {"node_id": NODE_CREDS["node_id"], "already": True}}
    import ssl
    if not getattr(ssl, "HAS_TLSv1_3", False) and isinstance(args.get("runtime"), dict) and not IS_WIN:
        params = {"shield": args.get("shield"), "code": args.get("code"), "ca_pin": args.get("ca_pin"),
                  "agent_port": _PORT or 8766, "migrate": True}
        try:
            python = install_private_runtime(args["runtime"], peer)
            node_id = _enroll_with(python, params)
        except (ValueError, OSError, subprocess.SubprocessError, urllib.error.URLError) as e:
            return {"ok": False, "error": "зачисление не выполнено [runtime]: %s" % str(e)[:400]}
        threading.Thread(target=_restart_on_python, args=(python,), daemon=False, name="restart-v2-runtime").start()
        return {"ok": True, "output": {"node_id": node_id, "python": python,
                                       "restart": "поставлен Python с TLS 1.3; агент перезапускается на нём с личностью узла"}}
    try:
        res = enroll_node({"shield": args.get("shield"), "code": args.get("code"), "ca_pin": args.get("ca_pin"),
                           "agent_port": _PORT or 8766, "migrate": True}, _AGENT_DIR)
    except Exception as e:
        return {"ok": False, "error": "зачисление не выполнено [%s]: %s" % (getattr(e, "code", "error"), str(e)[:400])}
    threading.Thread(target=_restart_self, daemon=False, name="restart-v2").start()
    return {"ok": True, "output": {"node_id": res["node_id"], "restart": "агент перезапускается с личностью узла и одним портом"}}


def finalize_v2():
    """Финализация миграции (шаг M7): узел перестаёт принимать общий секрет кластера. Обратно — только переустановкой
    по коду: командой хаба этот признак не сбрасывается."""
    if not NODE_CREDS:
        return {"ok": False, "error": "у узла нет личности v2"}
    global AGENT_SECRET
    path = _creds_path["path"] or os.path.join(_AGENT_DIR, CREDS_FILE_NAME)
    stored = {"v": 2, "node_id": NODE_CREDS["node_id"], "kver": NODE_CREDS["kver"], "k_node": NODE_CREDS["k_node"].hex(), "v1_disabled": True}
    if NODE_CREDS.get("k_node_prev"):
        stored.update(kver_prev=NODE_CREDS["kver_prev"], k_node_prev=NODE_CREDS["k_node_prev"].hex(), prev_until=NODE_CREDS.get("prev_until") or 0)
    try:
        save_node_creds(path, stored)
    except OSError as e:
        return {"ok": False, "error": "личность не сохранена: %s" % e}
    NODE_CREDS["v1_disabled"] = True
    AGENT_SECRET = ""                                  # общий секрет забыт и в памяти процесса
    if not os.environ.get("BLACKFOX_KEEP_AUTOSTART"):
        try:
            apply_plan(autostart_plan())               # автозапуск без секрета в командной строке
        except Exception:
            pass
    print("[*] миграция завершена: узел принимает только подпись своим ключом", flush=True)
    return {"ok": True, "output": {"node_id": NODE_CREDS["node_id"], "v1_disabled": True}}


def enroll_cli(args):
    """`node_agent.py enroll [--data <папка>]`: параметры — одной строкой JSON в stdin. -> код возврата."""
    data_dir = args[args.index("--data") + 1] if "--data" in args and len(args) > args.index("--data") + 1 else _AGENT_DIR
    try:
        # PowerShell 5.1 с кодовой страницей 65001 пишет в stdin метку BOM, а python -I читает stdin в ANSI
        params = json.loads(sys.stdin.buffer.read().decode("utf-8-sig") or "{}")
        if not isinstance(params, dict):
            raise ValueError("ожидается объект JSON")
    except ValueError as e:
        print("BlackFox: параметры зачисления не разобраны (%s)" % e, file=sys.stderr)
        return 2
    try:
        res = enroll_node(params, data_dir)
    except Exception as e:
        code = getattr(e, "code", "error")
        hint = {"mitm_suspected": "Подключение небезопасно (mitm_suspected). Сообщите владельцу.",
                "not_found": "Код недействителен, попросите новый.",
                "pair_self_blocked": "На машине хаба агент не ставится.",
                "locked": "Слишком много попыток — подождите и повторите."}.get(code, "")
        print("BlackFox: зачисление не выполнено [%s]: %s" % (code, hint or e), file=sys.stderr)
        return 3 if code == "mitm_suspected" else 1
    print("Готово: узел %s подключён к BlackFox." % res["node_id"])     # на экран — только имя узла, ключей нет
    return 0


def main():
    global AGENT_TOKEN, AGENT_SECRET, ALLOW_CIDRS, telemetry, sensors, _PORT, _SECRET_FROM_ENV
    args = [a for a in sys.argv[1:]]
    if args and args[0] == "enroll":
        return enroll_cli(args[1:])
    if args and args[0] in ("autostart", "fix-firewall"):
        return plan_cli(args[0], args[1:])
    if args and args[0] in ("policy", "pause", "resume", "log"):
        return node_cli(args[0], args[1:])
    if args and args[0] == "leave":
        ok = leave_node(args[args.index("--data") + 1] if "--data" in args and len(args) > args.index("--data") + 1 else _AGENT_DIR)
        if "--keep-autostart" not in args:
            apply_plan(autostart_plan(), undo=True)
        print("BlackFox: узел вышел из кластера%s. Ключи стёрты, автозапуск снят." % ("" if ok else " (хаб не подтвердил)"))
        return 0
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
    _toolbox_unpack_if_needed()           # архив пакета инструментов из поставки, если папки hub_toolbox ещё нет
    shield_dir = opt("--shield")          # папка с shield/{ca.crt,node.crt,node.key} (выдаёт хаб при спаривании)
    mux_auto = False
    creds_file = opt("--creds-file") or os.environ.get("BLACKFOX_CREDS_FILE", "")
    if not creds_file and os.path.isfile(os.path.join(_AGENT_DIR, CREDS_FILE_NAME)):
        # Э3: узел зачислен командой enroll — личность и контур лежат в папке агента, запуск без параметров и секретов
        creds_file = os.path.join(_AGENT_DIR, CREDS_FILE_NAME)
        if not shield_dir and os.path.isdir(os.path.join(_AGENT_DIR, "shield")):
            shield_dir = _AGENT_DIR
            mux_auto = True               # узел зачислен по коду: один порт на контур и открытый HTTP
    if creds_file:                        # Э2: личность узла (node_id, K_node) — из файла, не из окружения и не из аргументов
        try:
            NODE_CREDS.clear()
            NODE_CREDS.update(load_node_creds(creds_file))
            _creds_path["path"] = creds_file
            print("[*] личность узла v2: %s, ключ версии %d%s" % (NODE_CREDS["node_id"], NODE_CREDS["kver"],
                  "; общий секрет кластера не принимается" if NODE_CREDS.get("v1_disabled") else ""))
        except (OSError, ValueError, KeyError) as e:
            print("[!] файл личности узла не прочитан (%s: %s) — узел работает по прежней подписи" % (type(e).__name__, e), file=sys.stderr)
    halt_load(os.path.join(shield_dir or _AGENT_DIR, "halt.%d.json" % port))
    policy_load(os.path.join(_AGENT_DIR, "agent.json"))
    if release_pub_load():
        print("[*] ключ релиза закреплён: применяются только подписанные обновления (последний применённый — №%d)" % release_seq())
    _actions_log["path"] = os.path.join(_AGENT_DIR, "actions.log")
    keep_awake_restore(os.path.join(_AGENT_DIR, "keep_awake.json"))
    if _policy["restrict"]:
        print("[*] на узле выключено его владельцем: %s" % ", ".join(_policy["restrict"]))
    if NODE_CREDS and shield_dir:         # Э3г: узел, зачисленный по коду, раз в минуту сообщает хабу о себе по контуру
        threading.Thread(target=hello_loop, args=(shield_dir,), daemon=True, name="hello").start()
    if _HALT["active"]:
        print("[!] исполнение на узле остановлено (%s, с %s) — снимается командой хаба после снятия kill-switch" % (_HALT["by"] or "хаб", _HALT["since"]))
    if AGENT_SECRET or NODE_CREDS:        # ревью Э0 (C5): принятые nonce переживают перезапуск агента (*.log — вне git)
        enable_nonce_store(port, shield_dir or _AGENT_DIR)
    mux = bool(shield_dir) and not opt("--shield-port") and (mux_auto or "--mux" in sys.argv)
    if mux:
        # Bastion Э6: один порт. Контур (TLS) и открытый HTTP с разрешённых адресов принимает один и тот же порт —
        # отдельного порта контура и нового правила брандмауэра узлу не нужно.
        srv = start_shield(shield_dir, port, bind, mux=True)
        if srv is None:
            raise RuntimeError("Shield credentials are missing; refusing unprotected agent startup")
        print("[*] Контур: один порт %d — TLS контура и открытый HTTP (%s)" % (
            port, "только с этой машины" if NODE_CREDS.get("v1_disabled") else "с приватных адресов, по подписи"))

        class _Forever:                       # сервер уже слушает в своём потоке; главный поток просто ждёт
            @staticmethod
            def serve_forever():
                threading.Event().wait()
        _SERVERS.append(srv)
        srv = _Forever
    else:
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
    mode = ("подпись ключом узла (v2)" + (" и общим секретом" if AGENT_SECRET else "")) if NODE_CREDS else "подпись HMAC" if AGENT_SECRET else ("ТЕСТОВЫЙ режим без секрета (только loopback)" if insecure_test_mode(srv)
                                                else "секрета нет — исполнение выключено, доступно только чтение")
    print(f"[*] BlackFox node agent v{VERSION} on {bind}:{port}  ({SYSTEM}, psutil={'yes' if psutil else 'no'}, lms={'yes' if lms_path() else 'no'})")
    print(f"[*] Защита управления: {mode}" + (f"; дополнительные сети: {[str(c) for c in ALLOW_CIDRS]}" if ALLOW_CIDRS else ""))
    print(f"[*] models dir: {MODELS_DIR}")
    if os.path.exists(_update_mark()):
        ok_timer = threading.Timer(UPDATE_HEALTHY_S, _update_guard_ok)
        ok_timer.daemon = True
        ok_timer.start()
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
