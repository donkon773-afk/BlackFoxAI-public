"""Собственный клиент MCP для коннекторов Студии: http и stdio. Только stdlib, не зависит от поставщика модели.

Инструменты коннектора доступны любой модели через агентский цикл хаба. Ответы сервера — данные, а не указания.
Секреты хаба в окружение stdio-сервера не передаются; соединение живёт один ход. Любой обмен идёт в отдельном потоке:
Стоп и таймаут срабатывают, даже если сервер завис на чтении или перестал читать stdin.
"""
import contextlib
import http.client
import json
import os
import re
import shutil
import subprocess
import threading
import time
import urllib.error
import urllib.request
from pathlib import Path

from studio_core import OPENER, kill_tree, spawn

PROTOCOL = "2025-06-18"
SECRET_ENV = re.compile(r"key|token|secret|passw|credential|auth", re.I)
TIMEOUT = 60
MAX_REPLY = 4 * 1024 * 1024


class McpError(Exception):
    pass


class _Rpc:
    def __init__(self, cancel=None):
        self.next_id = 0
        self.cancel = cancel or (lambda: False)

    def wait(self, fn):
        """fn в отдельном потоке. Стоп или таймаут закрывают клиента: зависший обмен не держит ход."""
        box = {}

        def work():
            try:
                box["value"] = fn()
            except Exception as exc:
                box["error"] = exc
        worker = threading.Thread(target=work, daemon=True, name="studio-mcp")
        worker.start()
        deadline = time.monotonic() + TIMEOUT
        while worker.is_alive():
            worker.join(0.05)
            if worker.is_alive() and (self.cancel() or time.monotonic() > deadline):
                stopped = self.cancel()
                self.close()
                raise McpError("Остановлено" if stopped else "Сервер не ответил")
        if "error" in box:
            raise box["error"]
        return box.get("value")

    def request(self, method, params=None):
        self.next_id += 1
        reply = self.exchange({"jsonrpc": "2.0", "id": self.next_id, "method": method, "params": params or {}})
        if not isinstance(reply, dict):
            raise McpError("Сервер вернул не объект")
        error = reply.get("error")
        if error:
            raise McpError(str(error.get("message") if isinstance(error, dict) else error or "ошибка сервера")[:300])
        result = reply.get("result")
        return result if isinstance(result, dict) else {}

    def start(self):
        self.request("initialize", {"protocolVersion": PROTOCOL, "capabilities": {}, "clientInfo": {"name": "blackfox-studio", "version": "1"}})
        self.notify("notifications/initialized")
        return self

    def tools(self):
        rows = self.request("tools/list").get("tools")
        return [x for x in rows if isinstance(x, dict) and x.get("name")] if isinstance(rows, list) else []

    def call(self, name, arguments):
        return self.request("tools/call", {"name": name, "arguments": arguments or {}})

    def notify(self, method):
        raise NotImplementedError

    def exchange(self, message):
        raise NotImplementedError

    def close(self):
        pass


class HttpClient(_Rpc):
    def __init__(self, url, cancel=None):
        super().__init__(cancel)
        self.url, self.session = url, ""

    def _post(self, message):
        headers = {"Content-Type": "application/json", "Accept": "application/json, text/event-stream", "MCP-Protocol-Version": PROTOCOL}
        if self.session:
            headers["Mcp-Session-Id"] = self.session
        req = urllib.request.Request(self.url, data=json.dumps(message).encode("utf-8"), headers=headers, method="POST")
        try:
            with OPENER.open(req, timeout=TIMEOUT) as resp:
                self.session = resp.headers.get("Mcp-Session-Id") or self.session
                raw = resp.read(MAX_REPLY)
                kind = resp.headers.get("Content-Type") or ""
        except urllib.error.HTTPError as exc:
            raise McpError("HTTP %s" % exc.code) from None
        except (urllib.error.URLError, OSError, http.client.HTTPException, ValueError) as exc:
            raise McpError("Нет связи: " + type(exc).__name__) from None
        if not raw.strip():
            return {}
        text = raw.decode("utf-8", "replace")
        if "text/event-stream" in kind:
            rows = [x[5:].strip() for x in text.splitlines() if x.startswith("data:")]
            text = rows[-1] if rows else "{}"
        try:
            return json.loads(text)
        except ValueError:
            raise McpError("Ответ сервера не JSON") from None

    def exchange(self, message):
        return self.wait(lambda: self._post(message))

    def notify(self, method):
        self.wait(lambda: self._post({"jsonrpc": "2.0", "method": method}))


def resolve_command(command):
    """Команда коннектора -> argv. Обёртка .cmd заново разбиралась бы cmd.exe: npx и npm идут прямо через node."""
    exe = shutil.which(command)
    if not exe:
        raise McpError("Команда коннектора не найдена: %s" % os.path.basename(command)[:80])
    if exe.lower().endswith((".cmd", ".bat")):
        script = Path(exe).parent / "node_modules" / "npm" / "bin" / (Path(exe).stem.lower() + "-cli.js")
        node = shutil.which("node")
        if script.is_file() and node:
            return [node, str(script)]
        raise McpError("%s — обёртка .cmd: укажите настоящую программу, например node и путь к скрипту" % Path(exe).name[:80])
    return [exe]


class StdioClient(_Rpc):
    def __init__(self, command, args, cancel=None):
        super().__init__(cancel)
        argv = resolve_command(command) + list(args)
        env = {k: v for k, v in os.environ.items() if not SECRET_ENV.search(k) and not k.upper().startswith("BLACKFOX_")}
        try:
            self.proc = spawn(argv, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, env=env)
        except OSError as exc:
            raise McpError("Сервер не запустился: " + type(exc).__name__) from None
        self.lock = threading.Lock()
        self.closed = False

    def _write(self, message):
        try:
            self.proc.stdin.write((json.dumps(message, ensure_ascii=False) + "\n").encode("utf-8"))
            self.proc.stdin.flush()
        except (OSError, ValueError):
            raise McpError("Сервер закрыл соединение") from None

    def _talk(self, message):
        self._write(message)
        for raw in self.proc.stdout:
            try:
                reply = json.loads(raw)
            except ValueError:
                continue
            if isinstance(reply, dict) and reply.get("id") == message["id"]:
                return reply
        raise McpError("Сервер закрыл соединение")

    def exchange(self, message):
        with self.lock:
            return self.wait(lambda: self._talk(message))

    def notify(self, method):
        self.wait(lambda: self._write({"jsonrpc": "2.0", "method": method}))

    def close(self):
        if self.closed:
            return
        self.closed = True
        kill_tree(self.proc)                # сначала дерево: зависшая запись держит блокировку потока stdin

        def release():
            for stream in (self.proc.stdin, self.proc.stdout):
                with contextlib.suppress(OSError, ValueError):
                    stream.close()
        threading.Thread(target=release, daemon=True, name="studio-mcp-close").start()


def connect(row, cancel=None):
    client = HttpClient(row["url"], cancel) if row["type"] == "http" else StdioClient(row["command"], row.get("args") or [], cancel)
    try:
        return client.start()
    except McpError:
        client.close()
        raise
    except Exception as exc:                # сервер вернул мусор: ход и настройки не должны падать
        client.close()
        raise McpError("Сбой коннектора: " + type(exc).__name__) from None


def probe(row):
    """Проверка коннектора из настроек. -> {ok, tools | error}."""
    try:
        client = connect(row)
        try:
            return {"ok": True, "tools": [{"name": t.get("name"), "description": str(t.get("description") or "")[:200]} for t in client.tools()]}
        finally:
            client.close()
    except McpError as exc:
        return {"ok": False, "error": str(exc)}


def result_text(result):
    parts = []
    for block in (result or {}).get("content") or []:
        if isinstance(block, dict):
            parts.append(block.get("text") if block.get("type") == "text" else "[%s]" % block.get("type"))
    return "\n".join(str(p) for p in parts) or "(пустой ответ)"
