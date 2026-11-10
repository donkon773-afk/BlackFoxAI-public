#!/usr/bin/env python3
"""Small localhost-only bridge for the TypeSafe System One API (stdlib only)."""

from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import http.client
import hmac
import json
import os
import secrets
import ssl


HOST = "127.0.0.1"
PORT = 8791
MAX_BODY = 1_048_576
MAX_RESPONSE = 4_194_304
ALLOWED_ORIGINS = {"null"}  # Standalone atlas pages use the opaque file:// origin.
PROXY_TOKEN = secrets.token_urlsafe(24)


class ProxyHandler(BaseHTTPRequestHandler):
    server_version = "TypeSafeLocalProxy"
    sys_version = ""

    def log_message(self, fmt, *args):
        # Request bodies, query data, API keys, and upstream errors can be sensitive.
        return

    def _reply(self, status, body, content_type="application/json"):
        payload = body if isinstance(body, bytes) else body.encode("utf-8")
        self.send_response(status)
        self.send_header("Content-Type", content_type)
        self.send_header("Content-Length", str(len(payload)))
        self.send_header("Cache-Control", "no-store")
        origin = self.headers.get("Origin")
        if origin in ALLOWED_ORIGINS:
            self.send_header("Access-Control-Allow-Origin", origin)
            self.send_header("Vary", "Origin")
        self.end_headers()
        self.wfile.write(payload)

    def _error(self, status, message):
        self._reply(status, json.dumps({"error": message}, ensure_ascii=False))

    def _valid_origin(self):
        origin = self.headers.get("Origin")
        if origin is not None and origin not in ALLOWED_ORIGINS:
            self._error(403, "Origin is not allowed")
            return False
        host = self.headers.get("Host", "").lower()
        if host != f"127.0.0.1:{PORT}":
            self._error(403, "Host is not allowed")
            return False
        return True

    def _valid_token(self):
        supplied = self.headers.get("X-TypeSafe-Proxy-Token", "").encode("utf-8")
        if not hmac.compare_digest(supplied, PROXY_TOKEN.encode("ascii")):
            self._error(403, "Local proxy code is missing or invalid")
            return False
        return True

    def do_OPTIONS(self):
        if self.path not in {"/v1/systemone", "/v1/models"} or not self._valid_origin():
            if self.path not in {"/v1/systemone", "/v1/models"}:
                self._error(404, "Not found")
            return
        origin = self.headers.get("Origin")
        self.send_response(204)
        self.send_header("Content-Length", "0")
        if origin in ALLOWED_ORIGINS:
            self.send_header("Access-Control-Allow-Origin", origin)
            self.send_header("Vary", "Origin")
        self.send_header("Access-Control-Allow-Methods", "GET, POST, OPTIONS")
        self.send_header("Access-Control-Allow-Headers", "Content-Type, X-TypeSafe-Proxy-Token")
        self.send_header("Access-Control-Max-Age", "300")
        self.end_headers()

    def do_GET(self):
        if self.path != "/v1/models":
            self._error(404, "Not found")
            return
        if not self._valid_origin() or not self._valid_token():
            return
        self._forward("GET", "/v1/models", None)

    def do_POST(self):
        if self.path != "/v1/systemone":
            self._error(404, "Not found")
            return
        if not self._valid_origin() or not self._valid_token():
            return
        if self.headers.get("Transfer-Encoding"):
            self._error(400, "Chunked request bodies are not supported")
            return
        try:
            length = int(self.headers.get("Content-Length", "-1"))
        except ValueError:
            self._error(400, "Invalid Content-Length")
            return
        if length < 0:
            self._error(400, "Content-Length is required")
            return
        if length > MAX_BODY:
            self._error(413, "Request body exceeds the 1 MiB limit")
            return
        if "application/json" not in self.headers.get("Content-Type", "").lower():
            self._error(415, "Content-Type must be application/json")
            return
        body = self.rfile.read(length)
        try:
            parsed = json.loads(body)
        except (json.JSONDecodeError, UnicodeDecodeError):
            self._error(400, "Request body must be valid JSON")
            return
        if not isinstance(parsed, dict) or "state" not in parsed or not isinstance(parsed.get("questions"), dict):
            self._error(400, "Expected a JSON object with state and questions")
            return
        self._forward("POST", "/v1/systemone", body)

    def _forward(self, method, path, body):
        key = os.environ.get("TYPESAFE_API_KEY", "").strip()
        if not key:
            self._error(503, "TYPESAFE_API_KEY is not set in the proxy environment")
            return
        if any(ord(char) < 32 or ord(char) == 127 for char in key):
            self._error(503, "TYPESAFE_API_KEY contains invalid control characters")
            return
        headers = {"Authorization": f"Bearer {key}", "Accept": "application/json"}
        if body is not None:
            headers["Content-Type"] = "application/json"
        connection = http.client.HTTPSConnection("api.typesafe.ai", timeout=60, context=ssl.create_default_context())
        try:
            connection.request(method, path, body=body, headers=headers)
            response = connection.getresponse()
            payload = response.read(MAX_RESPONSE + 1)
            if len(payload) > MAX_RESPONSE:
                self._error(502, "Upstream response exceeds the 4 MiB limit")
                return
            self._reply(response.status, payload, "application/json")
        except (TimeoutError, OSError, http.client.HTTPException) as error:
            # Avoid returning exception text, which may contain request details.
            self._error(502, f"Could not reach api.typesafe.ai ({type(error).__name__})")
        finally:
            connection.close()


if __name__ == "__main__":
    server = ThreadingHTTPServer((HOST, PORT), ProxyHandler)
    server.daemon_threads = True
    print(f"TypeSafe proxy listening on http://{HOST}:{PORT} (Ctrl+C to stop)")
    print(f"Local page access code: {PROXY_TOKEN}")
    try:
        server.serve_forever()
    except KeyboardInterrupt:
        pass
    finally:
        server.server_close()
