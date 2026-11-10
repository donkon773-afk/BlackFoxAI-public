"""BlackFox MCP stdio-мост (только stdlib): для клиентов, которые запускают MCP-сервер подпроцессом.

Читает JSON-RPC построчно из stdin, пересылает каждое сообщение POST-ом на `<hub_url>/api/mcp`
(Streamable HTTP, ревизия 2026-07-28 и legacy) и печатает ответ в stdout. Токен читается только из
локального файла настроек, не из аргументов командной строки и не попадает в контекст модели.

Файл настроек (JSON): {"hub_url": "https://host:8765", "token": "bfmcp_...", "ca_file": "необязательно"}
"""
import argparse
import base64
import json
import re
import ssl
import sys
import urllib.error
import urllib.parse
import urllib.request
from pathlib import Path

PV_KEY = "io.modelcontextprotocol/protocolVersion"
SAFE_HEADER = re.compile(r"^[\x21-\x7e]+$")


class NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, req, fp, code, msg, headers, newurl):
        return None                                   # токен не уходит на другой хост


class Bridge:
    def __init__(self, config):
        self.url = str(config["hub_url"]).rstrip("/")
        parsed = urllib.parse.urlsplit(self.url)
        if (parsed.scheme not in ("https", "http") or not parsed.hostname or parsed.username or parsed.password
                or parsed.path not in ("", "/") or parsed.query or parsed.fragment):
            raise ValueError("hub_url должен быть адресом HTTP(S) без учётных данных и пути")
        if parsed.scheme == "http" and parsed.hostname not in ("127.0.0.1", "::1", "localhost"):
            raise ValueError("Удалённый хаб требует HTTPS")
        self.token = str(config["token"]).strip()
        if not self.token or any(c.isspace() for c in self.token):
            raise ValueError("Некорректный токен")
        context = ssl.create_default_context(cafile=config.get("ca_file") or None)
        self.opener = urllib.request.build_opener(NoRedirect(), urllib.request.HTTPSHandler(context=context))
        self.legacy_version = None                    # версия, согласованная через initialize

    @staticmethod
    def _name_header(value):
        value = str(value)
        if SAFE_HEADER.match(value) and not (value.startswith("=?base64?") and value.endswith("?=")):
            return value
        return "=?base64?" + base64.b64encode(value.encode("utf-8")).decode("ascii") + "?="

    def headers_for(self, msg):
        h = {"Authorization": "Bearer " + self.token, "Content-Type": "application/json",
             "Accept": "application/json, text/event-stream"}
        method, params = msg.get("method"), msg.get("params") if isinstance(msg.get("params"), dict) else {}
        if not isinstance(method, str):
            return h
        meta = params.get("_meta") if isinstance(params.get("_meta"), dict) else {}
        if meta.get(PV_KEY):
            h["MCP-Protocol-Version"] = str(meta[PV_KEY])
            h["Mcp-Method"] = method
            key = {"tools/call": "name", "resources/read": "uri", "prompts/get": "name"}.get(method)
            if key and key in params:
                h["Mcp-Name"] = self._name_header(params[key])
        elif self.legacy_version and method != "initialize":
            h["MCP-Protocol-Version"] = self.legacy_version
        return h

    def forward(self, msg):
        """-> строка ответа | None (уведомление принято: 202)."""
        data = json.dumps(msg, ensure_ascii=False).encode("utf-8")
        req = urllib.request.Request(self.url + "/api/mcp", data=data, headers=self.headers_for(msg))
        try:
            # code_run_command ждёт подтверждения человека (до 3 мин) и выполняется до 10 мин
            params = msg.get("params") if isinstance(msg.get("params"), dict) else {}
            timeout = 900 if params.get("name") == "code_run_command" else 60
            with self.opener.open(req, timeout=timeout) as response:
                raw = response.read(8_000_000)
        except urllib.error.HTTPError as error:
            raw = error.read(1_000_000)
            if not self._is_rpc(raw):
                return self._error(msg, -32000, "Хаб ответил HTTP %d" % error.code)
        except (urllib.error.URLError, OSError):
            return self._error(msg, -32000, "Нет связи с хабом: проверьте hub_url и TLS")
        if not raw:
            return None
        if msg.get("method") == "initialize":
            try:
                self.legacy_version = json.loads(raw)["result"]["protocolVersion"]
            except (ValueError, KeyError, TypeError):
                pass
        return raw.decode("utf-8", "replace")

    @staticmethod
    def _is_rpc(raw):
        try:
            data = json.loads(raw)
        except ValueError:
            return False
        return isinstance(data, dict) and data.get("jsonrpc") == "2.0"

    @staticmethod
    def _error(msg, code, text):
        if "id" not in msg:
            return None
        return json.dumps({"jsonrpc": "2.0", "id": msg["id"], "error": {"code": code, "message": text}}, ensure_ascii=False)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--config", required=True, type=Path)
    args = parser.parse_args()
    try:
        bridge = Bridge(json.loads(args.config.read_text(encoding="utf-8-sig")))
    except (OSError, ValueError, KeyError):
        print("BlackFox MCP stdio: неверный или отсутствующий файл настроек", file=sys.stderr)
        return 1
    sys.stdin.reconfigure(encoding="utf-8")
    sys.stdout.reconfigure(encoding="utf-8")
    for line in sys.stdin:
        if not line.strip():
            continue
        try:
            msg = json.loads(line)
            if not isinstance(msg, dict):
                raise ValueError()
        except ValueError:
            print(json.dumps({"jsonrpc": "2.0", "id": None, "error": {"code": -32700, "message": "Invalid JSON"}}), flush=True)
            continue
        reply = bridge.forward(msg)
        if reply:
            print(reply.replace("\n", " "), flush=True)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
