"""Общие фикстуры: изолированный хаб и ядро на свободных портах с пустой data/.

Живой хаб на 8765 не трогается: каждый тест-сеанс поднимает свою копию
(`python hub_server.py <port>` с BLACKFOX_DATA=<tmp>) и гасит её в конце.
"""
import json
import os
import socket
import ssl
import subprocess
import sys
import time
import urllib.error
import urllib.request
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parent.parent
PY = sys.executable
ADMIN_PW = "TestAdmin123"
USER_PW = "TestUser1"


def free_port():
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


def wait_port(port, timeout=20):
    t0 = time.time()
    while time.time() - t0 < timeout:
        try:
            with socket.create_connection(("127.0.0.1", port), timeout=0.5):
                return True
        except OSError:
            time.sleep(0.2)
    return False


class Client:
    def __init__(self, base, token="", cid="", password=""):
        self.base = base
        self.token = token
        self.cid = cid or f"test-{token[:6] or 'anon'}"     # разные «устройства» для admin/user
        self.ctx = ssl._create_unverified_context()
        # Bastion Э0b: опасные маршруты отвечают 403 stepup_required (ревью C7: не 401), пока сессия не подтвердила пароль
        # повторно. Клиент с известным паролем делает это сам, как интерфейс (web/app.js api → Auth.stepup: по error на
        # любом коде), и повторяет запрос; тесты самого step-up берут клиента без пароля (test_stepup.py, test_admin_cannot_exec.py).
        self.password = password

    def call(self, path, body=None, method=None, headers=None, raw=False):
        if path == "/api/auth/setup" and isinstance(body, dict) and "code" not in body:
            # Bastion Э1 (ADR L6): первичная настройка — по коду BFS-…, который хаб печатает в консоль (лог копии теста).
            # Тест, проверяющий сам код, передаёт "code" явно (tests/test_first_run_setup.py)
            body = dict(body, code=setup_code(self.base))
        st, r = self._call(path, body, method, headers, raw)
        if (st >= 400 and isinstance(r, dict) and r.get("error") == "stepup_required" and self.password
                and path != "/api/auth/stepup"):
            sst, sr = self._call("/api/auth/stepup", {"password": self.password})
            assert sst == 200, sr
            st, r = self._call(path, body, method, headers, raw)
        return st, r

    def _call(self, path, body=None, method=None, headers=None, raw=False):
        data = json.dumps(body).encode() if body is not None else None
        h = {"Content-Type": "application/json", "X-BF-Client-Id": self.cid}
        if self.token:
            h["X-BF-Auth"] = self.token
        h.update(headers or {})
        req = urllib.request.Request(self.base + path, data=data, method=method or ("POST" if data is not None else "GET"), headers=h)
        try:
            with urllib.request.urlopen(req, context=self.ctx, timeout=60) as r:
                payload = r.read()
                return r.status, (payload if raw else json.loads(payload or b"{}"))
        except urllib.error.HTTPError as e:
            payload = e.read()
            try:
                return e.code, json.loads(payload or b"{}")
            except Exception:
                return e.code, payload


HUB_LOGS = {}        # порт копии хаба -> файл, куда _spawn пишет её консоль


def setup_code(base_or_port, timeout=15):
    """Код первичной настройки BFS-XXXX-XXXX из консоли копии хаба (последний напечатанный)."""
    import re
    port = base_or_port if isinstance(base_or_port, int) else int(str(base_or_port).rstrip("/").rsplit(":", 1)[-1])
    log = HUB_LOGS.get(port)
    t0 = time.time()
    while log and time.time() - t0 < timeout:
        try:
            found = re.findall(r"BFS-[A-Z2-9]{4}-[A-Z2-9]{4}", Path(log).read_text(encoding="utf-8", errors="replace"))
        except OSError:
            found = []
        if found:
            return found[-1]
        time.sleep(0.2)
    return ""


def _listeners(port):
    """PID процессов, слушающих TCP-порт (netstat — без WMI, который на ПК хаба 02.10 висел)."""
    out = subprocess.run(["netstat", "-ano", "-p", "TCP"], capture_output=True, text=True, errors="replace", timeout=30,
                         creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0)).stdout
    pids = set()
    for line in out.splitlines():
        f = line.split()
        if len(f) >= 5 and f[3] == "LISTENING" and f[1].rsplit(":", 1)[-1] == str(port) and f[4].isdigit():
            pids.add(int(f[4]))
    return pids


def _parents():
    """{pid: ppid} снимком Toolhelp32 (ctypes, без WMI). PPID сохраняется и после выхода родителя."""
    import ctypes
    from ctypes import wintypes

    class PE(ctypes.Structure):
        _fields_ = [("dwSize", wintypes.DWORD), ("cntUsage", wintypes.DWORD), ("th32ProcessID", wintypes.DWORD),
                    ("th32DefaultHeapID", ctypes.c_size_t), ("th32ModuleID", wintypes.DWORD), ("cntThreads", wintypes.DWORD),
                    ("th32ParentProcessID", wintypes.DWORD), ("pcPriClassBase", ctypes.c_long), ("dwFlags", wintypes.DWORD),
                    ("szExeFile", ctypes.c_wchar * 260)]
    k32 = ctypes.WinDLL("kernel32", use_last_error=True)
    k32.CreateToolhelp32Snapshot.restype = wintypes.HANDLE
    snap = k32.CreateToolhelp32Snapshot(0x2, 0)
    out, e = {}, PE()
    e.dwSize = ctypes.sizeof(PE)
    try:
        ok = k32.Process32FirstW(snap, ctypes.byref(e))
        while ok:
            out[e.th32ProcessID] = e.th32ParentProcessID
            ok = k32.Process32NextW(snap, ctypes.byref(e))
    finally:
        k32.CloseHandle(snap)
    return out


def _proc_start_time(pid):
    if os.name != "nt":
        return 0
    import ctypes
    from ctypes import wintypes
    k32 = ctypes.WinDLL("kernel32", use_last_error=True)
    h = k32.OpenProcess(0x1000, False, int(pid))
    if not h:
        return 0
    try:
        class FT(ctypes.Structure):
            _fields_ = [("lo", wintypes.DWORD), ("hi", wintypes.DWORD)]
        ct, et, kt, ut = FT(), FT(), FT(), FT()
        if k32.GetProcessTimes(h, ctypes.byref(ct), ctypes.byref(et), ctypes.byref(kt), ctypes.byref(ut)):
            ft = (ct.hi << 32) | ct.lo
            return (ft - 116444736000000000) / 10000000
    finally:
        k32.CloseHandle(h)
    return 0


def _started_by_test(pid, root, t0):
    """PID — потомок именно этого тестового запуска (цепочка PPID доходит до root) и стартовал не раньше t0
    (защита от повторного использования PID). Посторонний python на том же порту не подходит, даже если
    запущен позже (B25 critic 02.10)."""
    par, cur, seen = _parents(), int(pid), set()
    while cur in par and cur not in seen and cur != root:
        seen.add(cur)
        cur = par[cur]
    if cur != root:
        return False
    st = _proc_start_time(pid)
    return st >= t0 - 2 if st else True


class TreeProc(subprocess.Popen):
    """Popen, у которого kill()/terminate() гасят процесс вместе с потомками.

    python.exe из .venv и blackfox-core.exe (PyInstaller) на Windows — запускатели:
    настоящий хаб/узел работает их дочерним процессом. Обычный kill() убивал только
    запускатель, и узлы-сироты жили после тестов, опрашивая датчики через PowerShell
    каждые несколько секунд (мигающие окна, 24.09.2026). На Windows terminate() —
    это тот же TerminateProcess, так что поведение тестов не меняется.

    restart_core() перезапускает ядро через os.execv — на Windows это новый процесс
    вне дерева, поэтому процессы с той же временной папкой --data добиваются отдельно.
    """

    def __init__(self, *a, **kw):
        self._t0 = time.time()
        super().__init__(*a, **kw)

    def kill(self):
        if os.name != "nt":
            return super().kill()
        flags = getattr(subprocess, "CREATE_NO_WINDOW", 0)
        # B25 critic 02.10: результат taskkill не проверялся — копия хаба оставалась слушать порт после зелёного
        # прогона (02.10 таких сирот набралось десятки, когда хаб висел на импорте). Проверяем и повторяем.
        for _ in range(3):
            if self.poll() is not None:
                break
            try:
                subprocess.run(["taskkill", "/PID", str(self.pid), "/T", "/F"], capture_output=True, creationflags=flags, timeout=30)
            except subprocess.TimeoutExpired:
                pass
            try:
                self.wait(10)
            except subprocess.TimeoutExpired:
                super().kill()          # TerminateProcess самого процесса, если дерево не снялось
        if self.poll() is None:
            raise RuntimeError(f"тестовый процесс {self.pid} не завершился: {self.args}")
        args = [str(a) for a in self.args] if isinstance(self.args, (list, tuple)) else []
        # Запускатель мог уже выйти, а его дочерний хаб — слушать порт (B25 critic 02.10, env-only BLACKFOX_DATA:
        # поиска по --data нет). Порт из аргументов — надёжный признак: добиваем слушателя и требуем, чтобы порт закрылся.
        # Завершаем только подтверждённо свой процесс: потомок этого TreeProc по цепочке PPID, стартовавший после него
        # (порт мог занять посторонний сервис — его не трогаем, B25 critic 02.10).
        for port in {int(a) for a in args[1:] if a.isdigit() and 1024 <= int(a) <= 65535}:
            for _ in range(3):
                mine = {pid for pid in _listeners(port) - {os.getpid()} if _started_by_test(pid, self.pid, self._t0)}
                if not mine:
                    break
                for pid in mine:
                    subprocess.run(["taskkill", "/PID", str(pid), "/T", "/F"], capture_output=True, creationflags=flags, timeout=30)
                    if pid in _listeners(port):     # taskkill бывает «Access denied» (песочница codex) — TerminateProcess
                        import ctypes
                        k32 = ctypes.WinDLL("kernel32", use_last_error=True)
                        h = k32.OpenProcess(0x0001, False, int(pid))
                        if h:
                            k32.TerminateProcess(h, 1)
                            k32.CloseHandle(h)
                time.sleep(1)
            left = {pid for pid in _listeners(port) if _started_by_test(pid, self.pid, self._t0)}
            if left:
                raise RuntimeError(f"тестовый порт {port} всё ещё слушает PID {sorted(left)} после остановки {self.args}")
        if "--data" in args[:-1]:
            marker = args[args.index("--data") + 1].replace("'", "''")
            ps = ("Get-CimInstance Win32_Process | Where-Object { $_.ProcessId -ne $PID -and $_.CommandLine -and "
                  f"$_.CommandLine.Contains('{marker}') }} | ForEach-Object {{ Stop-Process -Id $_.ProcessId -Force -ErrorAction SilentlyContinue }}")
            subprocess.run(["powershell", "-NoProfile", "-NonInteractive", "-Command", ps], capture_output=True, creationflags=flags, timeout=60)

    def terminate(self):
        if os.name == "nt":
            self.kill()
        else:
            super().terminate()


def _spawn(args, env, log):
    e = dict(os.environ)
    e.update(env)
    e["PYTHONIOENCODING"] = "utf-8"
    e.setdefault("BLACKFOX_NO_SENSORS", "1")
    e.setdefault("BLACKFOX_NO_TELEMETRY", "1")
    if args and args[0] == "hub_server.py" and len(args) > 1 and str(args[1]).isdigit():
        HUB_LOGS[int(args[1])] = Path(log)
    if args and args[0] == "hub_server.py" and env.get("BLACKFOX_DATA"):
        # Empty test data must never poll the real hosts embedded in legacy defaults.
        cfg_path = Path(env["BLACKFOX_DATA"]) / "config.json"
        if not cfg_path.exists():
            cfg_path.write_text(json.dumps({"nodes": {
                key: {"endpoint": "http://127.0.0.1:1/v1/chat/completions", "enabled": True, "telemetry": {"type": "local" if key == "pc_primary" else "none"}}
                for key in ("pc_primary", "macbook", "laptop_3070", "gtx_1060")},
                "settings": {"connection": {"tunnel_host": "127.0.0.1"}, "telemetry": {"speedtest_interval_s": 0}}}), encoding="utf-8")
    return TreeProc([PY, "-u", *args], cwd=str(ROOT), env=e, stdout=open(log, "w", encoding="utf-8"), stderr=subprocess.STDOUT,
                            creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0))


@pytest.fixture(scope="session")
def hub(tmp_path_factory):
    data = tmp_path_factory.mktemp("hubdata")
    port = free_port()
    proc = _spawn(["hub_server.py", str(port)], {"BLACKFOX_DATA": str(data)}, data / "hub.log")
    assert wait_port(port), (data / "hub.log").read_text(encoding="utf-8")
    c = Client(f"http://127.0.0.1:{port}")
    st, r = c.call("/api/auth/setup", {"admin_password": ADMIN_PW, "user_password": USER_PW})
    assert st == 200, r

    def login(pw, role, cid, name=""):
        """Вход от имени конкретного «устройства»: сессия запоминает его client_id,
        и по нему считается владелец чатов."""
        who = Client(c.base, cid=cid)
        st, r = who.call("/api/auth/login", {"password": pw, "role": role, "name": name})
        assert st == 200, r
        who.token = r["token"]
        who.password = pw
        return who

    admin = login(ADMIN_PW, "admin", "dev-admin", "Админ")
    user = login(USER_PW, "user", "dev-user", "Первый")
    user2 = login(USER_PW, "user", "dev-user2", "Второй")
    # These legacy fake models parse protocol markers and share one hub for the whole
    # suite. Keep unrelated test cases stateless; memory lifecycle tests enable capture explicitly.
    assert admin.call("/api/settings", {"memory": {"capture_short": False}})[0] == 200
    yield {"port": port, "data": data, "anon": c, "admin": admin, "user": user, "user2": user2, "proc": proc}
    proc.kill()


@pytest.fixture(scope="session")
def core(hub, tmp_path_factory):
    data = tmp_path_factory.mktemp("coredata")
    cport, aport = free_port(), free_port()
    proc = _spawn(["blackfox_core.py", "--mode", "node", "--hub", hub["anon"].base, "--agent-port", str(aport),
                   "--control", str(cport), "--control-token", "t-test", "--data", str(data)], {}, data / "core.out")
    assert wait_port(cport), (data / "core.out").read_text(encoding="utf-8")
    yield {"port": cport, "agent_port": aport, "data": data, "token": "t-test",
           "c": Client(f"http://127.0.0.1:{cport}"), "proc": proc}
    proc.kill()
