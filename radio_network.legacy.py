"""
BlackFox AI Workstation: Distributed DevSecOps & Security Engineering Cluster
Server daemon providing a real multi-node workspace for human engineers.
No simulated bot dialogues; executes real tasks across cluster nodes on human demand.

Nodes:
  - macbook:     Chief Systems & Security Architect (Apple Silicon MLX)
  - pc_primary:  Senior Backend & AppSec Engineer (RTX 3060 12GB)
  - laptop_3070: Red Team Automation & Pentest Lead (RTX 3070 8GB)
  - gtx_1060:    SecOps Auditor & Code Integrity Guard (GTX 1060 6GB)
"""

import collections
import concurrent.futures
import ctypes
import http.server
import json
import os
import re
import socket
import subprocess
import sys
import threading
import time
import urllib.error
import urllib.request
from datetime import datetime
from pathlib import Path

BASE_DIR = Path(__file__).resolve().parent
WEB_DIR = BASE_DIR / "web"
TUNNEL_HOST = "100.82.177.40"

# --- Hardware Monitor (Native Windows & NVIDIA) ---
class MEMORYSTATUSEX(ctypes.Structure):
    _fields_ = [
        ('dwLength', ctypes.c_ulong),
        ('dwMemoryLoad', ctypes.c_ulong),
        ('ullTotalPhys', ctypes.c_ulonglong),
        ('ullAvailPhys', ctypes.c_ulonglong),
        ('ullTotalPageFile', ctypes.c_ulonglong),
        ('ullAvailPageFile', ctypes.c_ulonglong),
        ('ullTotalVirtual', ctypes.c_ulonglong),
        ('ullAvailVirtual', ctypes.c_ulonglong),
        ('sullAvailExtendedVirtual', ctypes.c_ulonglong),
    ]

class FILETIME(ctypes.Structure):
    _fields_ = [('dwLowDateTime', ctypes.c_ulong), ('dwHighDateTime', ctypes.c_ulong)]

def to_int(ft):
    return (ft.dwHighDateTime << 32) + ft.dwLowDateTime


class HardwareMonitor:
    def __init__(self, history_len=40):
        self.lock = threading.Lock()
        self.history_len = history_len
        self.prev_idle = 0
        self.prev_kernel = 0
        self.prev_user = 0

        self.cpu_percent = 0.0
        self.cpu_history = collections.deque(maxlen=history_len)

        self.ram = {"percent": 0, "used_gb": 0.0, "total_gb": 0.0}
        self.ram_history = collections.deque(maxlen=history_len)

        self.gpus = []
        self.gpu_histories = {}

    def _sample_cpu(self):
        try:
            idle, kernel, user = FILETIME(), FILETIME(), FILETIME()
            ctypes.windll.kernel32.GetSystemTimes(ctypes.byref(idle), ctypes.byref(kernel), ctypes.byref(user))
            i, k, u = to_int(idle), to_int(kernel), to_int(user)
            if self.prev_idle == 0:
                self.prev_idle, self.prev_kernel, self.prev_user = i, k, u
                return
            idle_diff = i - self.prev_idle
            kernel_diff = k - self.prev_kernel
            user_diff = u - self.prev_user
            total = kernel_diff + user_diff
            if total > 0:
                pct = max(0.0, min(100.0, ((total - idle_diff) / total) * 100.0))
                self.cpu_percent = round(pct, 1)
                self.cpu_history.append(self.cpu_percent)
            self.prev_idle, self.prev_kernel, self.prev_user = i, k, u
        except Exception:
            pass

    def _sample_ram(self):
        try:
            stat = MEMORYSTATUSEX()
            stat.dwLength = ctypes.sizeof(MEMORYSTATUSEX)
            ctypes.windll.kernel32.GlobalMemoryStatusEx(ctypes.byref(stat))
            total_gb = round(stat.ullTotalPhys / (1024 ** 3), 1)
            used_gb = round((stat.ullTotalPhys - stat.ullAvailPhys) / (1024 ** 3), 1)
            pct = int(stat.dwMemoryLoad)
            self.ram = {"percent": pct, "used_gb": used_gb, "total_gb": total_gb}
            self.ram_history.append(pct)
        except Exception:
            pass

    def _sample_gpus(self):
        try:
            cmd = ["nvidia-smi", "--query-gpu=index,name,utilization.gpu,memory.used,memory.total,temperature.gpu,power.draw", "--format=csv,noheader,nounits"]
            res = subprocess.run(cmd, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True, timeout=1.5)
            if res.returncode == 0:
                new_gpus = []
                for line in res.stdout.strip().split("\n"):
                    if not line.strip():
                        continue
                    parts = [p.strip() for p in line.split(",")]
                    if len(parts) >= 7:
                        idx = int(parts[0])
                        name = parts[1]
                        util = int(float(parts[2])) if parts[2] != "[Not Supported]" else 0
                        mem_used = int(float(parts[3]))
                        mem_total = int(float(parts[4]))
                        temp = int(float(parts[5]))
                        power = round(float(parts[6]), 1) if parts[6] != "[Not Supported]" else 0.0
                        mem_pct = round((mem_used / max(1, mem_total)) * 100, 1)

                        if idx not in self.gpu_histories:
                            self.gpu_histories[idx] = collections.deque(maxlen=self.history_len)
                        self.gpu_histories[idx].append(util)

                        new_gpus.append({
                            "index": idx,
                            "name": name,
                            "util_percent": util,
                            "mem_used_mb": mem_used,
                            "mem_total_mb": mem_total,
                            "mem_percent": mem_pct,
                            "temp_c": temp,
                            "power_w": power,
                            "history": list(self.gpu_histories[idx])
                        })
                self.gpus = new_gpus
        except Exception:
            pass

    def tick(self):
        with self.lock:
            self._sample_cpu()
            self._sample_ram()
            self._sample_gpus()

    def get_data(self):
        with self.lock:
            return {
                "cpu": {
                    "percent": self.cpu_percent,
                    "history": list(self.cpu_history)
                },
                "ram": {
                    "percent": self.ram["percent"],
                    "used_gb": self.ram["used_gb"],
                    "total_gb": self.ram["total_gb"],
                    "history": list(self.ram_history)
                },
                "gpus": self.gpus
            }

hw_monitor = HardwareMonitor(history_len=30)


# --- Cluster Nodes Configuration ---
CONFIG = {
    "macbook": {
        "name": "MacBook Pro",
        "tag": "ARCH-01",
        "role": "Chief Systems & Security Architect",
        "hardware": "Apple Silicon (Metal / MLX)",
        "location": "Архитектурный узел (MacBook)",
        "endpoint": "http://100.113.124.125:1234/v1/chat/completions",
        "model": "qwen3.5-9b-uncensored-hauhaucs-aggressive-mlx",
        "enabled": True,
        "status": "online",
        "color": "#38bdf8",
        "avatar": "🏛️",
        "latency_ms": 45,
        "system_prompt": (
            "Ты — ведущий системный архитектор и специалист по кибербезопасности высшей квалификации. "
            "Твоя задача — анализировать требования, разрабатывать масштабируемые и безопасные архитектурные спецификации, "
            "моделировать угрозы (STRIDE, OWASP), проектировать микросервисы, интеграции, схемы баз данных и модели нулевого доверия (Zero Trust). "
            "Отвечай структурированно, профессионально, с диаграммами и архитектурными обоснованиями."
        )
    },
    "pc_primary": {
        "name": "Рабочая станция RTX 3060",
        "tag": "DEV-01",
        "role": "Senior Backend & AppSec Engineer",
        "hardware": "NVIDIA GeForce RTX 3060 12GB",
        "location": "Вычислительный узел разработки (ПК-1)",
        "endpoint": "http://127.0.0.1:1234/v1/chat/completions",
        "model": "qwen3.5-9b-uncensored-hauhaucs-aggressive@q4_k_m",
        "enabled": True,
        "status": "online",
        "color": "#818cf8",
        "avatar": "💻",
        "latency_ms": 14,
        "system_prompt": (
            "Ты — Senior Backend и AppSec инженер мирового уровня. "
            "Твоя специализация — написание чистого, производительного и защищенного продакшен-кода на Python, Go, TypeScript, C++, Rust и SQL. "
            "Ты пишешь безопасный код, исключающий инъекции, состояния гонки и уязвимости памяти, оптимизируешь алгоритмическую сложность (Big-O) "
            "и проектируешь надежные API. Всегда сопровождай решения готовым к запуску кодом с комментариями."
        )
    },
    "laptop_3070": {
        "name": "Ноутбук RTX 3070",
        "tag": "PENTEST-01",
        "role": "Red Team & Automation Lead",
        "hardware": "NVIDIA GeForce RTX 3070 8GB",
        "location": "Полевой узел тестирования (Ноутбук-3070)",
        "endpoint": "http://100.69.85.57:1234/v1/chat/completions",
        "model": "qwen3.5-9b-uncensored-hauhaucs-aggressive",
        "enabled": True,
        "status": "online",
        "color": "#f43f5e",
        "avatar": "🎯",
        "latency_ms": 11,
        "system_prompt": (
            "Ты — ведущий пентестер и эксперт наступательной безопасности (Red Team Lead). "
            "Твоя задача — исследовать векторы атак, анализировать уязвимости кода и API (BOLA, IDOR, SSRF, RCE, race conditions, обходы аутентификации), "
            "писать автоматизированные PoC-скрипты проверки защищенности и тесты на устойчивость к фаззингу. "
            "Предоставляй глубокий технический анализ векторов атак и PoC-скрипты для верификации уязвимостей."
        )
    },
    "gtx_1060": {
        "name": "Вспомогательный узел GTX 1060",
        "tag": "SECOPS-01",
        "role": "SecOps Auditor & Integrity Gatekeeper",
        "hardware": "NVIDIA GeForce GTX 1060 6GB",
        "location": "Узел валидации и аудита (ПК-0)",
        "endpoint": "http://127.0.0.1:1235/v1/chat/completions",
        "model": "qwen3.5-2b-gtx1060",
        "enabled": True,
        "status": "online",
        "color": "#10b981",
        "avatar": "🛡️",
        "latency_ms": 2,
        "system_prompt": (
            "Ты — SecOps аудитор и шлюз контроля целостности кода (Integrity Gatekeeper). "
            "Твоя задача — проводить строгий статический анализ (SAST), проверять утечки секретов и ключей, соответствие стандартам CWE / OWASP Top 10, "
            "валидировать конфигурации безопасности (Dockerfile, K8s, CORS, TLS) и выдавать лаконичный вердикт по безопасности."
        )
    }
}


def ping_node(node_key):
    if node_key not in CONFIG:
        return {"status": "error", "error": "Unknown node"}
    cfg = CONFIG[node_key]
    url = cfg["endpoint"].replace("/chat/completions", "/models")
    t0 = time.time()
    try:
        req = urllib.request.Request(url, method="GET")
        with urllib.request.urlopen(req, timeout=3.0) as resp:
            lat = max(1, int((time.time() - t0) * 1000))
            cfg["status"] = "online"
            cfg["latency_ms"] = lat
            return {"status": "online", "latency_ms": lat}
    except Exception as e:
        cfg["status"] = "offline"
        return {"status": "offline", "error": str(e)}


def clean_llm_text(text):
    if not text:
        return ""
    # Extract think blocks if present, or format nicely
    text = re.sub(r"^<think>[\s\S]*?</think>\s*", "", text, flags=re.IGNORECASE)
    return text.strip()


def query_llm(node_key, messages, max_tokens=2048, temperature=0.3):
    if node_key not in CONFIG:
        return {"error": f"Unknown node: {node_key}"}
    cfg = CONFIG[node_key]
    if not cfg.get("enabled", True):
        return {"error": f"Node {cfg['name']} is disabled"}

    endpoint = cfg["endpoint"]
    model = cfg["model"]

    payload = {
        "model": model if model else "default",
        "messages": messages,
        "temperature": temperature,
        "max_tokens": max_tokens,
        "reasoning_effort": "none"
    }

    t_start = time.time()
    try:
        req = urllib.request.Request(
            endpoint,
            data=json.dumps(payload).encode("utf-8"),
            headers={"Content-Type": "application/json"},
            method="POST"
        )
        with urllib.request.urlopen(req, timeout=120) as resp:
            lat = max(1, int((time.time() - t_start) * 1000))
            data = json.loads(resp.read().decode("utf-8"))
            choice = data["choices"][0]["message"]
            raw_content = choice.get("content") or choice.get("reasoning_content") or ""
            clean_content = clean_llm_text(raw_content)

            cfg["status"] = "online"
            cfg["latency_ms"] = lat

            return {
                "content": clean_content,
                "latency_ms": lat,
                "model": model,
                "node_key": node_key,
                "node_name": cfg["name"],
                "node_tag": cfg["tag"],
                "node_role": cfg["role"],
                "node_color": cfg["color"],
                "node_avatar": cfg["avatar"],
                "node_hardware": cfg["hardware"]
            }
    except Exception as e:
        cfg["status"] = "offline"
        lat = max(1, int((time.time() - t_start) * 1000))
        return {
            "error": str(e),
            "latency_ms": lat,
            "node_key": node_key,
            "node_name": cfg["name"]
        }


# --- Workstation Task Session Manager ---
class WorkstationManager:
    def __init__(self):
        self.lock = threading.Lock()
        self.tasks = []
        self.is_busy = False
        self.active_task_info = None
        self.task_counter = 0

    def get_state(self):
        with self.lock:
            nodes_data = {}
            for k, cfg in CONFIG.items():
                nodes_data[k] = {
                    "name": cfg["name"],
                    "tag": cfg.get("tag", "NODE"),
                    "role": cfg["role"],
                    "hardware": cfg.get("hardware", ""),
                    "location": cfg.get("location", ""),
                    "endpoint": cfg["endpoint"],
                    "model": cfg["model"],
                    "enabled": cfg.get("enabled", True),
                    "status": cfg.get("status", "offline"),
                    "color": cfg.get("color", "#64748b"),
                    "avatar": cfg.get("avatar", "💻"),
                    "latency_ms": cfg.get("latency_ms", 0)
                }

            telemetry = hw_monitor.get_data()

            return {
                "nodes": nodes_data,
                "tasks": list(self.tasks),
                "is_busy": self.is_busy,
                "active_task_info": self.active_task_info,
                "tunnel_host": TUNNEL_HOST,
                "telemetry": telemetry
            }

    def execute_task_async(self, mode, target_node, prompt, system_prompt=None, max_tokens=2048, temperature=0.3):
        with self.lock:
            self.task_counter += 1
            task_id = self.task_counter
            task_entry = {
                "id": task_id,
                "time": datetime.now().strftime("%H:%M:%S"),
                "mode": mode,
                "prompt": prompt,
                "status": "processing",
                "responses": []
            }
            self.tasks.append(task_entry)
            self.is_busy = True
            self.active_task_info = {
                "task_id": task_id,
                "mode": mode,
                "target_node": target_node,
                "status": "Инициализация запроса..."
            }

        t = threading.Thread(
            target=self._run_task_worker,
            args=(task_id, mode, target_node, prompt, system_prompt, max_tokens, temperature),
            daemon=True
        )
        t.start()
        return task_id

    def _run_task_worker(self, task_id, mode, target_node, prompt, system_prompt, max_tokens, temperature):
        try:
            if mode == "single":
                # Single node query
                n_key = target_node if target_node in CONFIG else "pc_primary"
                with self.lock:
                    if self.active_task_info:
                        self.active_task_info["status"] = f"Генерация ответа: {CONFIG[n_key]['name']}..."

                sys_p = system_prompt or CONFIG[n_key]["system_prompt"]
                messages = [
                    {"role": "system", "content": sys_p},
                    {"role": "user", "content": prompt}
                ]
                res = query_llm(n_key, messages, max_tokens=max_tokens, temperature=temperature)

                with self.lock:
                    for t in self.tasks:
                        if t["id"] == task_id:
                            t["status"] = "completed" if "content" in res else "failed"
                            t["responses"] = [res]
                            break

            elif mode == "all":
                # Parallel comparison across all enabled nodes
                enabled_nodes = [k for k, v in CONFIG.items() if v.get("enabled", True)]
                with self.lock:
                    if self.active_task_info:
                        self.active_task_info["status"] = f"Параллельная обработка на {len(enabled_nodes)} узлах..."

                def _query_single(nk):
                    sys_p = system_prompt or CONFIG[nk]["system_prompt"]
                    messages = [
                        {"role": "system", "content": sys_p},
                        {"role": "user", "content": prompt}
                    ]
                    return query_llm(nk, messages, max_tokens=max_tokens, temperature=temperature)

                responses = []
                with concurrent.futures.ThreadPoolExecutor(max_workers=len(enabled_nodes) or 1) as executor:
                    futures = {executor.submit(_query_single, nk): nk for nk in enabled_nodes}
                    for fut in concurrent.futures.as_completed(futures):
                        try:
                            responses.append(fut.result())
                        except Exception as e:
                            nk = futures[fut]
                            responses.append({"error": str(e), "node_key": nk, "node_name": CONFIG[nk]["name"]})

                # Sort responses in standard node order
                order = ["macbook", "pc_primary", "laptop_3070", "gtx_1060"]
                responses.sort(key=lambda r: order.index(r.get("node_key", "")) if r.get("node_key") in order else 99)

                with self.lock:
                    for t in self.tasks:
                        if t["id"] == task_id:
                            t["status"] = "completed"
                            t["responses"] = responses
                            break

            elif mode == "pipeline":
                # Collaborative Engineering Pipeline:
                # Step 1: Architect (macbook) designs structure & requirements
                # Step 2: Backend (pc_primary) writes code implementation
                # Step 3: Red Team (laptop_3070) assesses vulnerabilities & attacks
                # Step 4: SecOps (gtx_1060) audits & verifies compliance
                pipeline_steps = [
                    ("macbook", "Шаг 1: Системная архитектура & Спецификация",
                     "Спроектируй архитектуру решения, определи компоненты, структуры данных, интерфейсы и модель безопасности для следующей задачи:\n" + prompt),

                    ("pc_primary", "Шаг 2: Реализация продакшен-кода",
                     "На основе архитектурных требований напиши полный, безопасный и оптимизированный продакшен-код с обработкой ошибок:\n" + prompt),

                    ("laptop_3070", "Шаг 3: Red Team анализ векторов атак",
                     "Проанализируй предложенное решение на уязвимости (BOLA, OWASP, race conditions, обходы), опиши векторы атак и предложи PoC-проверку:\n" + prompt),

                    ("gtx_1060", "Шаг 4: SecOps аудит и финальная верификация",
                     "Проведи финальный аудит безопасности, проверь код на соответствие CWE/OWASP и дай итоговый вердикт по релизу:\n" + prompt)
                ]

                pipeline_results = []
                context_accumulator = f"Исходная задача пользователя:\n{prompt}\n\n"

                for nk, step_label, step_prompt in pipeline_steps:
                    if not CONFIG.get(nk, {}).get("enabled", True):
                        continue

                    with self.lock:
                        if self.active_task_info:
                            self.active_task_info["status"] = f"{step_label} ({CONFIG[nk]['name']})..."

                    full_input = context_accumulator + step_prompt
                    sys_p = CONFIG[nk]["system_prompt"]
                    messages = [
                        {"role": "system", "content": sys_p},
                        {"role": "user", "content": full_input}
                    ]
                    res = query_llm(nk, messages, max_tokens=max_tokens, temperature=temperature)
                    res["step_label"] = step_label
                    pipeline_results.append(res)

                    if "content" in res and res["content"]:
                        context_accumulator += f"\n--- Результат {step_label} ---\n{res['content'][:600]}\n"

                with self.lock:
                    for t in self.tasks:
                        if t["id"] == task_id:
                            t["status"] = "completed"
                            t["responses"] = pipeline_results
                            break

        finally:
            with self.lock:
                self.is_busy = False
                self.active_task_info = None

    def clear(self):
        with self.lock:
            self.tasks = []


workstation = WorkstationManager()


# --- HTTP Server ---
class RequestHandler(http.server.SimpleHTTPRequestHandler):
    def __init__(self, *args, **kwargs):
        super().__init__(*args, directory=str(WEB_DIR), **kwargs)

    def address_string(self):
        return str(self.client_address[0])

    def log_message(self, format, *args):
        pass

    def end_headers(self):
        self.send_header("Access-Control-Allow-Origin", "*")
        self.send_header("Access-Control-Allow-Methods", "GET, POST, OPTIONS")
        self.send_header("Access-Control-Allow-Headers", "Content-Type, Authorization")
        super().end_headers()

    def do_OPTIONS(self):
        self.send_response(200)
        self.end_headers()

    def do_GET(self):
        if self.path == "/api/state":
            data = workstation.get_state()
            self._send_json(data)
            return

        elif self.path == "/api/telemetry":
            telem = hw_monitor.get_data()
            self._send_json(telem)
            return

        return super().do_GET()

    def do_POST(self):
        content_length = int(self.headers.get("Content-Length", 0))
        post_data = self.rfile.read(content_length) if content_length > 0 else b"{}"
        try:
            body = json.loads(post_data.decode("utf-8"))
        except Exception:
            body = {}

        if self.path == "/api/execute":
            prompt = body.get("prompt", "").strip()
            if not prompt:
                self._send_json({"status": "error", "message": "Prompt is required"}, code=400)
                return

            mode = body.get("mode", "single") # "single", "all", "pipeline"
            target_node = body.get("target_node", "pc_primary")
            system_prompt = body.get("system_prompt", None)
            max_tokens = int(body.get("max_tokens", 2048))
            temperature = float(body.get("temperature", 0.3))

            task_id = workstation.execute_task_async(
                mode=mode,
                target_node=target_node,
                prompt=prompt,
                system_prompt=system_prompt,
                max_tokens=max_tokens,
                temperature=temperature
            )
            self._send_json({"status": "started", "task_id": task_id})
            return

        elif self.path == "/api/clear":
            workstation.clear()
            self._send_json({"status": "cleared"})
            return

        elif self.path == "/api/node/toggle":
            node_key = body.get("node_key", "")
            enabled = bool(body.get("enabled", True))
            if node_key in CONFIG:
                CONFIG[node_key]["enabled"] = enabled
                if enabled:
                    threading.Thread(target=ping_node, args=(node_key,), daemon=True).start()
                self._send_json({"status": "ok", "node_key": node_key, "enabled": enabled})
                return
            self._send_json({"status": "error", "message": "Unknown node"}, code=404)
            return

        elif self.path == "/api/node/ping":
            node_key = body.get("node_key", "")
            if node_key in CONFIG:
                result = ping_node(node_key)
                self._send_json({"status": "ok", "node_key": node_key, "result": result})
                return
            self._send_json({"status": "error", "message": "Unknown node"}, code=404)
            return

        elif self.path == "/api/node/update":
            node_key = body.get("node_key", "")
            if node_key in CONFIG:
                if "endpoint" in body:
                    CONFIG[node_key]["endpoint"] = body["endpoint"].strip()
                if "model" in body:
                    CONFIG[node_key]["model"] = body["model"].strip()
                threading.Thread(target=ping_node, args=(node_key,), daemon=True).start()
                self._send_json({"status": "ok", "node_key": node_key})
                return
            self._send_json({"status": "error", "message": "Unknown node"}, code=404)
            return

        self.send_error(404, "Not Found")

    def _send_json(self, data, code=200):
        response_bytes = json.dumps(data, ensure_ascii=False).encode("utf-8")
        self.send_response(code)
        self.send_header("Content-Type", "application/json; charset=utf-8")
        self.send_header("Content-Length", str(len(response_bytes)))
        self.end_headers()
        self.wfile.write(response_bytes)


def background_telemetry_loop():
    while True:
        try:
            hw_monitor.tick()
        except Exception:
            pass
        time.sleep(1.5)


def start_server(port=8765):
    server = http.server.ThreadingHTTPServer(("0.0.0.0", port), RequestHandler)
    print(f"[*] BlackFox AI Workstation running on http://127.0.0.1:{port}")
    print(f"[*] Tunnel access available on http://{TUNNEL_HOST}:{port}")

    t_telem = threading.Thread(target=background_telemetry_loop, daemon=True)
    t_telem.start()

    # Initial ping all nodes
    for nk in CONFIG:
        threading.Thread(target=ping_node, args=(nk,), daemon=True).start()

    try:
        server.serve_forever()
    except KeyboardInterrupt:
        print("\nShutting down...")
        server.server_close()


if __name__ == "__main__":
    port = 8765
    if len(sys.argv) > 1:
        port = int(sys.argv[1])
    start_server(port)
