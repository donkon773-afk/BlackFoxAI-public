"""
BlackFox Cyber Command Desktop Window: Distributed DevSecOps & Security Cluster
Native Tkinter GUI client synchronized with the orchestrator API.
"""

import json
import sys
import threading
import time
import tkinter as tk
from tkinter import ttk, messagebox
import urllib.error
import urllib.request

API_URL = "http://127.0.0.1:8765/api/state"
EXECUTE_URL = "http://127.0.0.1:8765/api/execute"
CLEAR_URL = "http://127.0.0.1:8765/api/clear"

TEMPLATES = {
    "sast": "Провести статический аудит безопасности (SAST) кодовой базы на предмет OWASP Top 10, утечек секретов, SQL/Command Injection и некорректной санитизации.",
    "pentest": "Проанализировать векторы атак на REST API аутентификации, разработать PoC-скрипт проверки стойкости к фаззингу и обходу rate-limiting.",
    "refactor": "Провести профилирование серверной логики: найти узкие места, алгоритмическую сложность O(N^2) и предложить оптимизированный патч с асинхронной обработкой.",
    "zero_trust": "Спроектировать микросервисную архитектуру с принципом Zero Trust, взаимной аутентификацией mTLS и ролевой моделью RBAC для распределенного кластера.",
    "fuzzing": "Разработать тестовый сценарий для фаззинга входных JSON-параметров API с проверкой на переполнение буфера, граничные значения и десериализацию."
}

class BlackFoxCyberGUI:
    def __init__(self, root):
        self.root = root
        self.root.title("BLACKFOX CYBER CLUSTER — DEVSECOPS & CODE HUB [4 NODES]")
        self.root.geometry("1180x860+60+30")
        self.root.configure(bg="#090d16")
        self.root.minsize(850, 620)

        self.last_msg_count = 0
        self.is_paused = False

        self._setup_styles()
        self._build_header()
        self._build_nodes_bar()
        self._build_templates_bar()
        self._build_chat_area()
        self._build_footer()

        # Force window to foreground
        self.root.lift()
        self.root.attributes("-topmost", True)
        self.root.after(600, lambda: self.root.attributes("-topmost", False))
        self.root.focus_force()

        # Start polling thread
        self.running = True
        self.poll_thread = threading.Thread(target=self._poll_loop, daemon=True)
        self.poll_thread.start()

        # Handle window close
        self.root.protocol("WM_DELETE_WINDOW", self._on_close)

    def _setup_styles(self):
        self.style = ttk.Style()
        self.style.theme_use("clam")

    def _build_header(self):
        header_frame = tk.Frame(self.root, bg="#0f172a", height=65, bd=0, highlightthickness=1, highlightbackground="#1e293b")
        header_frame.pack(side=tk.TOP, fill=tk.X)

        title_box = tk.Frame(header_frame, bg="#0f172a")
        title_box.pack(side=tk.LEFT, padx=16, pady=8)

        lbl_icon = tk.Label(title_box, text="🦊", font=("Segoe UI Emoji", 20), bg="#0f172a", fg="#3b82f6")
        lbl_icon.pack(side=tk.LEFT, padx=(0, 10))

        text_box = tk.Frame(title_box, bg="#0f172a")
        text_box.pack(side=tk.LEFT)

        lbl_title = tk.Label(text_box, text="BLACKFOX CYBER CLUSTER", font=("Consolas", 12, "bold"), bg="#0f172a", fg="#f8fafc")
        lbl_title.pack(anchor="w")

        lbl_sub = tk.Label(text_box, text="DISTRIBUTED DEVSECOPS, CODE ARCHITECTURE & AUDIT [4 NODES]", font=("Segoe UI", 8), bg="#0f172a", fg="#94a3b8")
        lbl_sub.pack(anchor="w")

        # Security score
        self.score_frame = tk.Frame(header_frame, bg="#06281e", bd=1, relief=tk.SOLID, highlightbackground="#10b981", padx=10, pady=3)
        self.score_frame.pack(side=tk.LEFT, padx=20)

        tk.Label(self.score_frame, text="SECURITY INTEGRITY:", font=("Consolas", 8, "bold"), bg="#06281e", fg="#34d399").pack(side=tk.LEFT, padx=(0, 6))
        self.lbl_score = tk.Label(self.score_frame, text="99.0%", font=("Consolas", 12, "bold"), bg="#06281e", fg="#10b981")
        self.lbl_score.pack(side=tk.LEFT)

        # Header Buttons
        btn_box = tk.Frame(header_frame, bg="#0f172a")
        btn_box.pack(side=tk.RIGHT, padx=16)

        self.btn_pause = tk.Button(btn_box, text="⏸️ Пауза", font=("Segoe UI", 9, "bold"), 
                                   bg="#1e293b", fg="#f1f5f9", activebackground="#334155", activeforeground="#ffffff",
                                   bd=1, relief=tk.FLAT, padx=10, pady=5, cursor="hand2", command=self._toggle_pause)
        self.btn_pause.pack(side=tk.LEFT, padx=4)

        btn_incident = tk.Button(btn_box, text="🛡️ Инцидент SOC", font=("Segoe UI", 9, "bold"),
                                 bg="#065f46", fg="#ffffff", activebackground="#047857", activeforeground="#ffffff",
                                 bd=1, relief=tk.FLAT, padx=10, pady=5, cursor="hand2", command=self._trigger_event)
        btn_incident.pack(side=tk.LEFT, padx=4)

        btn_clear = tk.Button(btn_box, text="🗑️ Очистить", font=("Segoe UI", 9),
                              bg="#1e293b", fg="#94a3b8", activebackground="#334155", activeforeground="#ffffff",
                              bd=1, relief=tk.FLAT, padx=8, pady=5, cursor="hand2", command=self._clear_chat)
        btn_clear.pack(side=tk.LEFT, padx=4)

    def _build_nodes_bar(self):
        self.nodes_bar = tk.Frame(self.root, bg="#0b1120", bd=0, highlightthickness=1, highlightbackground="#1e293b", padx=12, pady=6)
        self.nodes_bar.pack(side=tk.TOP, fill=tk.X)

        self.node_labels = {}
        node_defs = [
            ("macbook", "[ARCH-01] MacBook Pro", "🏛️", "#38bdf8"),
            ("pc_primary", "[DEV-01] RTX 3060 12GB", "💻", "#818cf8"),
            ("laptop_3070", "[PENTEST-01] RTX 3070 8GB", "🎯", "#f43f5e"),
            ("gtx_1060", "[SECOPS-01] GTX 1060 6GB", "🛡️", "#34d399"),
        ]

        for key, name, ico, color in node_defs:
            f = tk.Frame(self.nodes_bar, bg="#131d31", bd=1, relief=tk.SOLID, highlightbackground="#1e293b", padx=8, pady=3)
            f.pack(side=tk.LEFT, padx=4, expand=True, fill=tk.X)

            lbl = tk.Label(f, text=f"{ico} {name}", font=("Consolas", 9, "bold"), bg="#131d31", fg=color)
            lbl.pack(side=tk.LEFT)

            stat = tk.Label(f, text="● ONLINE", font=("Consolas", 8, "bold"), bg="#131d31", fg="#10b981")
            stat.pack(side=tk.RIGHT)
            self.node_labels[key] = stat

    def _build_templates_bar(self):
        tpl_frame = tk.Frame(self.root, bg="#0d1424", padx=12, pady=4)
        tpl_frame.pack(side=tk.TOP, fill=tk.X)

        tk.Label(tpl_frame, text="БЫСТРЫЕ ШАБЛОНЫ:", font=("Consolas", 8, "bold"), bg="#0d1424", fg="#64748b").pack(side=tk.LEFT, padx=(0, 6))

        buttons = [
            ("🛡️ SAST / Аудит", "sast"),
            ("🎯 Red Team PoC", "pentest"),
            ("⚡ Big-O Оптимизация", "refactor"),
            ("🏛️ Zero Trust", "zero_trust"),
            ("🔍 Фаззинг API", "fuzzing"),
        ]

        for title, tkey in buttons:
            btn = tk.Button(
                tpl_frame, text=title, font=("Segoe UI", 8),
                bg="#1a253b", fg="#cbd5e1", activebackground="#253554", activeforeground="#ffffff",
                bd=0, padx=8, pady=3, cursor="hand2",
                command=lambda k=tkey: self._insert_template(k)
            )
            btn.pack(side=tk.LEFT, padx=3)

    def _insert_template(self, key):
        if key in TEMPLATES:
            self.entry_msg.delete(0, tk.END)
            self.entry_msg.insert(0, TEMPLATES[key])
            self.entry_msg.focus_set()

    def _build_chat_area(self):
        chat_frame = tk.Frame(self.root, bg="#070a0f")
        chat_frame.pack(side=tk.TOP, fill=tk.BOTH, expand=True, padx=16, pady=12)

        self.scrollbar = tk.Scrollbar(chat_frame, bg="#1e293b", troughcolor="#070a0f", bd=0, width=12)
        self.scrollbar.pack(side=tk.RIGHT, fill=tk.Y)

        self.text_area = tk.Text(
            chat_frame,
            wrap=tk.WORD,
            bg="#070a0f",
            fg="#e2e8f0",
            insertbackground="#ffffff",
            selectbackground="#334155",
            selectforeground="#ffffff",
            font=("Segoe UI", 11),
            bd=0,
            padx=16,
            pady=16,
            yscrollcommand=self.scrollbar.set
        )
        self.text_area.pack(side=tk.LEFT, fill=tk.BOTH, expand=True)
        self.scrollbar.config(command=self.text_area.yview)

        # Configure rich styling tags
        self.text_area.tag_config("arch_header", font=("Consolas", 11, "bold"), foreground="#38bdf8")
        self.text_area.tag_config("arch_body", font=("Segoe UI", 11), foreground="#e0f2fe", lmargin1=18, lmargin2=18, spacing3=12)

        self.text_area.tag_config("dev_header", font=("Consolas", 11, "bold"), foreground="#818cf8")
        self.text_area.tag_config("dev_body", font=("Segoe UI", 11), foreground="#e0e7ff", lmargin1=18, lmargin2=18, spacing3=12)

        self.text_area.tag_config("pentest_header", font=("Consolas", 11, "bold"), foreground="#f43f5e")
        self.text_area.tag_config("pentest_body", font=("Segoe UI", 11), foreground="#ffe4e6", lmargin1=18, lmargin2=18, spacing3=12)

        self.text_area.tag_config("secops_header", font=("Consolas", 11, "bold"), foreground="#34d399")
        self.text_area.tag_config("secops_body", font=("Segoe UI", 11), foreground="#d1fae5", lmargin1=18, lmargin2=18, spacing3=12)

        self.text_area.tag_config("user_header", font=("Consolas", 11, "bold"), foreground="#fbbf24")
        self.text_area.tag_config("user_body", font=("Segoe UI", 11, "bold"), foreground="#fef08a", lmargin1=18, lmargin2=18, spacing3=12)

        self.text_area.tag_config("system_header", font=("Consolas", 11, "bold"), foreground="#10b981")
        self.text_area.tag_config("system_body", font=("Consolas", 10, "bold"), foreground="#a7f3d0", lmargin1=18, lmargin2=18, spacing3=12)

        self.text_area.tag_config("meta", font=("Consolas", 9), foreground="#64748b")
        self.text_area.tag_config("divider", font=("Consolas", 8), foreground="#1e293b", justify=tk.CENTER)

        # Make text read-only for typing directly into the log
        self.text_area.bind("<Key>", lambda e: "break" if e.keysym not in ("Up", "Down", "Next", "Prior", "c", "C") or (e.state & 4 == 0 and e.keysym in ("c", "C")) else None)

        # Space shortcut for pause
        self.root.bind("<space>", lambda e: self._toggle_pause() if self.root.focus_get() != self.entry_msg else None)

    def _build_footer(self):
        footer = tk.Frame(self.root, bg="#0f172a", bd=0, highlightthickness=1, highlightbackground="#1e293b", padx=16, pady=10)
        footer.pack(side=tk.BOTTOM, fill=tk.X)

        lbl_prefix = tk.Label(footer, text="[TASK / RFC]:", font=("Consolas", 10, "bold"), bg="#0f172a", fg="#f59e0b")
        lbl_prefix.pack(side=tk.LEFT, padx=(0, 10))

        self.entry_msg = tk.Entry(
            footer,
            font=("Segoe UI", 11),
            bg="#070a12",
            fg="#f8fafc",
            insertbackground="#ffffff",
            bd=1,
            relief=tk.SOLID,
            highlightthickness=1,
            highlightbackground="#26354a"
        )
        self.entry_msg.pack(side=tk.LEFT, fill=tk.X, expand=True, padx=(0, 10), ipady=5)
        self.entry_msg.bind("<Return>", lambda e: self._send_user_message())

        btn_send = tk.Button(
            footer,
            text="🚀 Запустить задачу",
            font=("Segoe UI", 10, "bold"),
            bg="#2563eb",
            fg="#ffffff",
            activebackground="#1d4ed8",
            activeforeground="#ffffff",
            bd=0,
            padx=16,
            pady=5,
            cursor="hand2",
            command=self._send_user_message
        )
        btn_send.pack(side=tk.RIGHT)

    def _poll_loop(self):
        while self.running:
            try:
                req = urllib.request.Request(API_URL)
                with urllib.request.urlopen(req, timeout=3) as resp:
                    data = json.loads(resp.read().decode("utf-8"))
                    self.root.after(0, self._update_ui, data)
            except Exception:
                pass
            time.sleep(1.2)

    def _update_ui(self, data):
        # Update node badges
        nodes = data.get("nodes", {})
        for k, stat_lbl in self.node_labels.items():
            if k in nodes:
                n = nodes[k]
                if n.get("status") == "online" and n.get("enabled", True):
                    lat = n.get("latency_ms", 10)
                    stat_lbl.config(text=f"● {lat}мс", fg="#10b981")
                elif not n.get("enabled", True):
                    stat_lbl.config(text="ВЫКЛ", fg="#64748b")
                else:
                    stat_lbl.config(text="OFFLINE", fg="#ef4444")

        is_busy = data.get("is_busy", False)
        active_info = data.get("active_task_info")
        if is_busy and active_info:
            self.lbl_score.config(text="ВЫЧИСЛЕНИЕ...", fg="#f59e0b")
        else:
            self.lbl_score.config(text="ОЖИДАНИЕ", fg="#10b981")

        tasks = data.get("tasks", [])
        if len(tasks) != self.last_msg_count:
            self.text_area.delete("1.0", tk.END)
            for t in tasks:
                self._append_task(t)
            self.last_msg_count = len(tasks)
            self.text_area.see(tk.END)

    def _append_task(self, task):
        t_id = task.get("id", "")
        tm = task.get("time", "")
        mode = task.get("mode", "single")
        prompt = task.get("prompt", "")

        self.text_area.insert(tk.END, f"━" * 70 + "\n", "meta")
        self.text_area.insert(tk.END, f"👤 ЗАДАЧА #{t_id} [{mode.upper()}]  🕒 {tm}\n", "user_header")
        self.text_area.insert(tk.END, f"{prompt}\n\n", "user_body")

        for r in task.get("responses", []):
            name = r.get("node_name", "Узел")
            tag = r.get("node_tag", "NODE")
            lat = r.get("latency_ms", "")
            content = r.get("content", "")
            err = r.get("error")

            tag_style = "dev_header"
            body_style = "dev_body"
            if tag.startswith("ARCH"):
                tag_style, body_style = "arch_header", "arch_body"
            elif tag.startswith("PENTEST"):
                tag_style, body_style = "pentest_header", "pentest_body"
            elif tag.startswith("SECOPS"):
                tag_style, body_style = "secops_header", "secops_body"

            self.text_area.insert(tk.END, f"💻 {name} [{tag}]  ⚡ {lat}мс\n", tag_style)
            if err:
                self.text_area.insert(tk.END, f"Ошибка: {err}\n\n", "pentest_body")
            else:
                self.text_area.insert(tk.END, f"{content}\n\n", body_style)

    def _send_user_message(self):
        text = self.entry_msg.get().strip()
        if not text:
            return
        self.entry_msg.delete(0, tk.END)
        def _post():
            try:
                payload = json.dumps({
                    "prompt": text,
                    "mode": "single",
                    "target_node": "pc_primary",
                    "max_tokens": 800
                }).encode("utf-8")
                req = urllib.request.Request(EXECUTE_URL, data=payload, headers={"Content-Type": "application/json"})
                urllib.request.urlopen(req, timeout=5)
            except Exception as e:
                print("Error sending task:", e)
        threading.Thread(target=_post, daemon=True).start()

    def _toggle_pause(self):
        pass

    def _trigger_event(self):
        pass

    def _clear_chat(self):
        if messagebox.askyesno("Очистить", "Очистить текущий журнал задач и ответов?"):
            def _post():
                try:
                    req = urllib.request.Request(CLEAR_URL, data=b"{}", headers={"Content-Type": "application/json"})
                    urllib.request.urlopen(req, timeout=3)
                except Exception as e:
                    print("Error clear:", e)
            threading.Thread(target=_post, daemon=True).start()

    def _on_close(self):
        self.running = False
        self.root.destroy()


def main():
    root = tk.Tk()
    app = BlackFoxCyberGUI(root)
    root.mainloop()

if __name__ == "__main__":
    main()
