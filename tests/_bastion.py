"""Обвязка тестов Bastion Э0b (docs/ADR_SECURITY_BASTION.md): своя копия хаба с раздельными ролями
(admin ≠ super_admin, отдельный пароль супер-админа) и узел-заглушка — агент и LLM в одном HTTP-сервере.

Заглушка ничего не исполняет: /exec записывает действие и аргументы (так видно, что хаб отправил и что нет),
/v1/chat/completions отвечает по очереди заданными текстами. Живой хаб 8765 не трогается.
"""
import http.server
import json
import threading
import urllib.parse

from conftest import ADMIN_PW, USER_PW, Client, _spawn, free_port, wait_port

SUPER_PW = "TestSuperBastion1"


class FakeNode:
    """Агент узла + OpenAI-совместимый сервер. calls — [(action, args)] пришедших /exec; replies — ответы LLM по очереди."""

    def __init__(self, replies=None):
        self.calls = []
        self.replies = list(replies or [])
        self.prompts = []
        fake = self

        class Handler(http.server.BaseHTTPRequestHandler):
            def log_message(self, *a):
                pass

            def _send(self, obj, code=200):
                raw = json.dumps(obj, ensure_ascii=False).encode("utf-8")
                self.send_response(code)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(raw)))
                self.end_headers()
                self.wfile.write(raw)

            def do_GET(self):
                if self.path.startswith("/v1/models"):
                    return self._send({"data": [{"id": "fake-model"}]})
                return self._send({"ok": True})

            def do_POST(self):
                body = json.loads(self.rfile.read(int(self.headers.get("Content-Length") or 0)) or b"{}")
                path = urllib.parse.urlsplit(self.path).path
                if path == "/exec":
                    fake.calls.append((body.get("action"), body.get("args") or {}))
                    return self._send({"ok": True, "output": {"stdout": "fake-ok", "exit_code": 0, "duration_ms": 1}})
                fake.prompts.append(body)
                text = fake.replies.pop(0) if fake.replies else "Готово."
                if not body.get("stream"):
                    return self._send({"model": "fake-model", "choices": [{"message": {"role": "assistant", "content": text}, "finish_reason": "stop"}]})
                self.send_response(200)
                self.send_header("Content-Type", "text/event-stream")
                self.end_headers()
                pieces = text if isinstance(text, list) else [text]        # список — дельты потока по одной; словарь — дельта как есть
                for delta, fin in ([(piece if isinstance(piece, dict) else {"content": piece}, None) for piece in pieces] + [({}, "stop")]):
                    self.wfile.write(("data: " + json.dumps({"choices": [{"delta": delta, "finish_reason": fin}]}) + "\n\n").encode())
                self.wfile.write(b"data: [DONE]\n\n")
                self.wfile.flush()

        self.srv = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        threading.Thread(target=self.srv.serve_forever, daemon=True).start()
        self.url = "http://127.0.0.1:%d" % self.srv.server_address[1]

    def actions(self):
        return [a for a, _ in self.calls]

    def close(self):
        self.srv.shutdown()
        self.srv.server_close()


def start_hub(tmp_path_factory, name, setup=True):
    """Своя копия хаба. setup=True — вход включён, пароли admin/user и отдельный пароль супер-админа.
    -> dict: base, data, proc, anon, super (сам делает step-up), super_raw (без пароля: step-up — вручную), admin, user."""
    data = tmp_path_factory.mktemp(name)
    port = free_port()
    proc = _spawn(["hub_server.py", str(port)], {"BLACKFOX_DATA": str(data)}, data / "hub.log")
    assert wait_port(port), (data / "hub.log").read_text(encoding="utf-8")
    base = "http://127.0.0.1:%d" % port
    out = {"base": base, "port": port, "data": data, "proc": proc, "anon": Client(base, cid="anon")}
    if not setup:
        return out
    st, r = Client(base).call("/api/auth/setup", {"admin_password": ADMIN_PW, "user_password": USER_PW})
    assert st == 200, r
    root = Client(base, token=r["token"], cid="root")
    st, r = root.call("/api/auth/password", {"which": "super_admin", "new_password": SUPER_PW, "current_password": ADMIN_PW})
    assert st == 200, r

    def login(pw, role, cid, keep_pw=True):
        who = Client(base, cid=cid)
        st, r = who.call("/api/auth/login", {"password": pw, "role": role, "name": cid})
        assert st == 200 and r["role"] == role, r
        who.token = r["token"]
        if keep_pw:
            who.password = pw
        return who

    out.update(super=login(SUPER_PW, "super_admin", "sup"), super_raw=login(SUPER_PW, "super_admin", "sup-raw", keep_pw=False),
               admin=login(ADMIN_PW, "admin", "adm"), user=login(USER_PW, "user", "usr"), login=login)
    return out


def add_agent_node(sup, fake, name, **fields):
    """Удалённый узел с агентом-заглушкой: endpoint и телеметрия — на заглушку. fields — exec_enabled, gui_enabled, vision…"""
    st, r = sup.call("/api/node/add", {"name": name, "endpoint": fake.url, "model": "fake-model", "agent_url": fake.url})
    assert st == 200, r
    key = r["key"]
    if fields:
        st, r = sup.call("/api/node/update", dict(fields, node_key=key))
        assert st == 200, r
    return key


def add_local_node(sup, fake, name, **fields):
    """Узел, исполняемый в процессе хаба (telemetry.type=local → run_action(local=True))."""
    st, r = sup.call("/api/node/add", {"name": name, "endpoint": fake.url, "model": "fake-model", "telemetry": {"type": "local"}})
    assert st == 200, r
    key = r["key"]
    st, r = sup.call("/api/node/update", dict(fields, node_key=key, telemetry={"type": "local"}))
    assert st == 200, r
    return key


def audit(hub, limit=300):
    st, r = hub["super"].call("/api/security/audit", {"limit": limit})
    assert st == 200, r
    return r["events"]
