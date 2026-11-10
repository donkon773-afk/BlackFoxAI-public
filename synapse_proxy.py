"""
Синапс, этап 1 — прокси /lab/ боевого хаба BlackFox на площадку NeuroLaB (ADR «Синапс» §3.1, SY-4). Только stdlib.

Вход — сессия хаба (X-BF-Auth) после его ворот (_gate: сеть, строгий контур, сессия, бан). Дальше:
  * /lab/api/* — матрица ролей (белый список), снятие всех входящих заголовков, подпись личности ключом синапса
    (X-Synapse-*: user, role, channel, ts, nonce, sig), Host 127.0.0.1:5800, тело ≤ 2 МБ, таймаут 30 с, ответ буфером;
    исполнение кода (запуски, подтверждение команд, диспетчер, авто-подтверждение, смена модели, способ запуска,
    рабочая папка ветки) — только super_admin по каналу shield или с loopback хаба, каждое — в security.log (synapse_exec);
  * /lab/ и /lab/<файл> — статика интерфейса площадки (код без данных): только GET и без подписи — браузер не может
    добавить заголовок сессии к переходу по ссылке; данные страница берёт через /lab/api/* с X-BF-Auth.

Площадка проверяет подпись и матрицу повторно (neurolab_hub.py 1.3.1, SY-3). Выключен по умолчанию:
settings.synapse.enabled; включает супер-админ маршрутом /api/security/synapse. Падение площадки — 502, хаб не задет.
"""

import hashlib
import hmac
import json
import re
import secrets
import time
import urllib.error
import urllib.parse
import urllib.request
from pathlib import Path

DEFAULT_SETTINGS = {"enabled": False, "upstream": "http://127.0.0.1:5800", "key_file": ""}
MAX_BODY = 2 * 1024 * 1024
TIMEOUT = 30
EXEC_CHANNELS = ("shield", "loopback")
USER_RE = re.compile(r"[^\w.@\-]")
KEY_NAME = "synapse.key"
# что из ответа площадки отдаём браузеру; остальное (Server, Date, Connection…) ставит хаб
PASS_RESPONSE = ("content-type", "cache-control", "x-frame-options", "content-security-policy", "x-content-type-options", "referrer-policy",
                 "last-modified", "etag")
PASS_REQUEST = ("content-type", "accept", "if-none-match", "if-modified-since")


def signature(key, method, target, ts, nonce, user, role, channel, body=b""):
    """То же, что neurolab_hub.synapse_signature: HMAC-SHA256 по «метод \\n цель \\n ts \\n nonce \\n user \\n role \\n channel \\n
    sha256(тело)», hex. Цель — путь с query, как её получит площадка (без префикса /lab)."""
    msg = "\n".join([method, target, str(ts), nonce, user, role, channel, hashlib.sha256(body or b"").hexdigest()])
    return hmac.new(key, msg.encode("utf-8"), hashlib.sha256).hexdigest()


def settings_of(config):
    s = dict(DEFAULT_SETTINGS)
    s.update((config.settings.get("synapse") or {}))
    return s


def loopback_upstream(url):
    """Площадка — только на этой машине: подписанные заголовки не уходят в сеть (SSRF), и хаб не становится прокси наружу."""
    p = urllib.parse.urlparse(url or "")
    return p.scheme == "http" and p.hostname in ("127.0.0.1", "localhost", "::1") and not p.path.strip("/") and not p.query


def valid_key_file(path):
    """Файл ключа на стороне площадки: имя строго synapse.key в существующей папке — маршрут не пишет в произвольный путь."""
    try:
        p = Path(path)
        return p.name == KEY_NAME and p.parent.is_dir()
    except (TypeError, ValueError, OSError):
        return False


def sync_key_file(security, config):
    """Ключ синапса — в secrets.json хаба; площадке — копия в settings.synapse.key_file (права владельца).
    Пишем, только если содержимое другое: площадка перечитывает файл по времени изменения. -> True, если файл актуален."""
    s = settings_of(config)
    path = s.get("key_file") or ""
    if not s.get("enabled") or not valid_key_file(path):
        return False
    key = security.ensure_synapse_key()
    p = Path(path)
    try:
        if p.exists() and p.read_text(encoding="utf-8-sig").strip() == key:
            return True
        p.write_text(key + "\n", encoding="utf-8", errors="replace")
        try:
            from security_store import _restrict_permissions
            _restrict_permissions(p)
        except Exception:
            pass
        return True
    except OSError:
        return False


def channel_of(h, loopback):
    return "shield" if getattr(h, "shield", False) else "loopback" if h.client_address[0] in loopback else "net"


def user_of(uid, name, role):
    """Имя для X-Synapse-User: [\\w.@-]{1,36} (вход у хаба — по паролю роли, логина нет — имя устройства или его id)."""
    u = USER_RE.sub("_", (name or uid or "").strip())[:36].strip("_")
    return u or role


def is_exec(method, path, body):
    """Запрос исполняет код на площадке или меняет, как и где он исполняется (ADR §3.1, §3.1.1)."""
    seg = path.split("/")[2:]
    head, n = (seg[0] if seg else ""), len(seg)
    return ((method == "POST" and head == "runs") or (method == "POST" and head == "commands" and n == 3 and seg[2] == "approve")
            or (method == "PUT" and path in ("/api/hub/dispatcher", "/api/hub/auto-approve")) or (method == "POST" and path == "/api/models/switch")
            or (method == "PUT" and head == "agents" and n == 3 and seg[2] == "route") or (method == "PUT" and head == "agents" and "runner" in body)
            or (method in ("POST", "PUT") and head == "branches" and "workdir" in body) or (method == "DELETE" and head == "agents"))


def allowed(method, path, body, role, channel):
    """Матрица ролей ADR §3.1 (+ §3.1.1). path — путь площадки (/api/…), без query. -> None | (код, текст)."""
    if role not in ("admin", "super_admin", "dev_admin"):
        return 403, "Лаборатория доступна административным ролям"
    seg = path.split("/")[2:]
    head, n = (seg[0] if seg else ""), len(seg)
    if is_exec(method, path, body):
        if role not in ("super_admin", "dev_admin") or channel not in EXEC_CHANNELS:
            return 403, "Исполнение кода на площадке — только супер-админ по защищённому контуру или с машины хаба"
        return None
    if method == "GET":
        return None
    if (method == "POST" and path in ("/api/inbox", "/api/inbox/read")) or \
       (method == "PUT" and head == "tasks" and n == 2 and set(body) <= {"comment", "by"} and body.get("comment")):
        return None
    if role in ("super_admin", "dev_admin") and ((method in ("POST", "PUT") and head in ("tasks", "branches"))
                                  or (method == "POST" and path in ("/api/logs", "/api/orchestrate/run"))
                                  or (method == "DELETE" and head in ("tasks", "branches") and n == 2)
                                  or (method == "POST" and head == "agents") or (method == "PUT" and head == "agents" and n == 2)):
        return None
    return 403, "Это действие в лаборатории не разрешено вашей роли"


def _forward(upstream, method, target, headers, body):
    req = urllib.request.Request(upstream.rstrip("/") + target, data=body if method in ("POST", "PUT") else None, method=method, headers=headers)
    # без системного прокси: площадка на loopback, и подписанные заголовки не должны уйти стороннему прокси
    opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
    try:
        with opener.open(req, timeout=TIMEOUT) as r:
            return r.status, r.getheaders(), r.read()
    except urllib.error.HTTPError as e:
        return e.code, e.headers.items(), e.read()


def handle(h, method, ctx):
    """Запрос к /lab… в RequestHandler хаба. ctx: config, security, loopback, gate(path) -> (role, stop), identity() -> (uid, name)."""
    s = settings_of(ctx["config"])
    raw = h.path
    parsed = urllib.parse.urlsplit(raw)
    if not s.get("enabled"):
        return h._json({"error": "Лаборатория (синапс) выключена"}, 404)
    if parsed.path == "/lab":           # иначе относительные пути страницы (app.js, style.css) ушли бы в корень хаба
        h.send_response(301)
        h.send_header("Location", "/lab/")
        h.send_header("Content-Length", "0")
        h.end_headers()
        return None
    rest = parsed.path[len("/lab"):]
    # точки, обратные слеши, нулевой байт и пустые сегменты в пути — отказ: площадка получает ровно то, что проверено здесь
    # («//api/tasks» http.server площадки сводит к «/api/tasks» — API без ворот и подписи под видом статики)
    plain = urllib.parse.unquote(rest)
    if "\\" in plain or "\x00" in plain or "//" in plain or any(seg in (".", "..") for seg in plain.split("/")):
        return h._json({"error": "недопустимый путь"}, 400)
    upstream = s.get("upstream") or DEFAULT_SETTINGS["upstream"]
    if not loopback_upstream(upstream):
        return h._json({"error": "settings.synapse.upstream — только http://127.0.0.1:<порт>"}, 500)
    target = rest + (("?" + parsed.query) if parsed.query else "")
    host = urllib.parse.urlparse(upstream).netloc
    if not rest.startswith("/api/"):
        # статика интерфейса площадки: только GET, без подписи и без данных
        if method != "GET" or plain.lstrip("/").lower().startswith("api"):
            return h._json({"error": "только GET для страниц лаборатории"}, 405)
        role, stop = ctx["gate"](parsed.path)
        if stop:
            return None
        hdrs = {k: v for k, v in h.headers.items() if k.lower() in PASS_REQUEST}
        hdrs["Host"] = host
        return _reply(h, upstream, "GET", target, hdrs, b"")
    # API: ворота хаба как у его собственного API (путь без /lab: строгий контур, сессия, бан)
    role, stop = ctx["gate"](rest)
    if stop:
        return None
    try:
        n = int(h.headers.get("Content-Length") or 0)
    except ValueError:
        return h._json({"error": "неверный Content-Length"}, 400)
    if n > MAX_BODY:
        return h._json({"error": "слишком большой запрос"}, 413)
    body = h.rfile.read(n) if n > 0 else b""        # прочитать в любом случае — соединение keep-alive
    if method not in ("POST", "PUT"):
        body = b""          # площадка тело GET/DELETE не читает и подпись считает по пустому
    try:
        obj = json.loads(body.decode("utf-8")) if body else {}
    except (ValueError, UnicodeDecodeError):
        obj = None
    if not isinstance(obj, dict):
        return h._json({"error": "тело запроса — JSON-объект"}, 400)
    ch = channel_of(h, ctx["loopback"])
    ip = h.client_address[0]
    deny = allowed(method, rest, obj, role, ch)
    if deny:
        ctx["security"].audit("synapse_denied", ip, f"{method} {rest}", role)
        return h._json({"error": deny[1]}, deny[0])
    if is_exec(method, rest, obj) and ctx.get("exec_gate"):
        # исполнение на площадке — опасный запуск человеком: kill-switch, повторный пароль, danger_exec (Bastion L7)
        stop = ctx["exec_gate"](method, rest, obj, role)
        if stop:
            ctx["security"].audit("synapse_denied", ip, f"{method} {rest}: {stop[0]}", role)
            return h._json(stop[1], stop[0])
    key = ctx["security"].synapse_key()
    if not key:
        return h._json({"error": "нет ключа синапса — выключите и включите лабораторию"}, 503)
    uid, name = ctx["identity"]()
    # значения заголовков — ASCII: имя (часто кириллицей) — процентной кодировкой UTF-8; подписывается как передано
    user = urllib.parse.quote(user_of(uid, name, role), safe="")
    ts, nonce = str(int(time.time())), secrets.token_hex(16)
    # NeuroLaB's signed protocol predates DevAdmin. Authorize with the real hub
    # role above, then encode its equivalent upstream role; keep audit identity.
    upstream_role = "super_admin" if role == "dev_admin" else role
    hdrs = {k: v for k, v in h.headers.items() if k.lower() in PASS_REQUEST}
    hdrs.update({"Host": host, "X-Synapse-User": user, "X-Synapse-Role": upstream_role, "X-Synapse-Channel": ch, "X-Synapse-Ts": ts,
                 "X-Synapse-Nonce": nonce, "X-Synapse-Sig": signature(key.encode("utf-8"), method, target, ts, nonce, user, upstream_role, ch, body)})
    if is_exec(method, rest, obj):
        ctx["security"].audit("synapse_exec", ip, f"{method} {rest} as {user}", role)
    return _reply(h, upstream, method, target, hdrs, body)


# ---- этап 2, SY-8: команды блоков run: агентов площадки исполняет хаб — площадка больше не читает secrets.json хаба
SERVICE_PATH = "/api/synapse/exec"
SERVICE_USER, SERVICE_ROLE, SERVICE_CHANNEL = "neurolab", "service", "loopback"
SHELLS = ("powershell", "pwsh", "cmd", "bash", "sh")
TS_RE = re.compile(r"^\d{9,11}$")
WINDOW = 60


class NonceCache:
    """Одноразовые nonce служебных запросов площадки в пределах окна подписи."""

    def __init__(self, ttl=2 * WINDOW, cap=20000):
        import threading
        self.ttl, self.cap, self.seen, self.lock = ttl, cap, {}, threading.Lock()

    def use(self, nonce):
        now = time.time()
        with self.lock:
            if len(self.seen) >= self.cap // 2:
                for k in [k for k, exp in self.seen.items() if exp < now]:
                    del self.seen[k]
            if nonce in self.seen or len(self.seen) >= self.cap:
                return False
            self.seen[nonce] = now + self.ttl
            return True


_service_nonces = NonceCache()


def service_exec(h, ctx):
    """POST /api/synapse/exec от площадки: {node, shell, command, timeout?, ref?, approved_by?}. Вход — только с loopback хаба
    (не по контуру) и только с подписью ключом синапса (user neurolab, role service, channel loopback), окно 60 с, nonce.
    Проверки хаба — его реестр узлов, exec_enabled, запрет установки агента (tool_block_reason); каждое — в security.log."""
    s = settings_of(ctx["config"])
    if not s.get("enabled"):
        return h._json({"ok": False, "error": "синапс выключен"}, 404)
    ip = h.client_address[0]
    if ip not in ctx["loopback"] or getattr(h, "shield", False):
        ctx["security"].audit("synapse_exec_denied", ip, "не loopback")
        return h._json({"ok": False, "error": "только с этой машины"}, 403)
    try:
        n = int(h.headers.get("Content-Length") or 0)
    except ValueError:
        n = -1
    if not 0 < n <= 64 * 1024:
        return h._json({"ok": False, "error": "тело 1 Б – 64 КБ"}, 413 if n > 0 else 400)
    body = h.rfile.read(n)
    key = ctx["security"].synapse_key()
    user, role, ch, ts, nonce, sig = (h.headers.get(x) or "" for x in (
        "X-Synapse-User", "X-Synapse-Role", "X-Synapse-Channel", "X-Synapse-Ts", "X-Synapse-Nonce", "X-Synapse-Sig"))
    good = key and (user, role, ch) == (SERVICE_USER, SERVICE_ROLE, SERVICE_CHANNEL) and TS_RE.match(ts) \
        and abs(time.time() - int(ts)) <= WINDOW and 8 <= len(nonce) <= 128 \
        and hmac.compare_digest(signature(key.encode("utf-8"), "POST", h.path, ts, nonce, user, role, ch, body), sig.strip().lower())
    if not good or not _service_nonces.use(nonce):
        ctx["security"].audit("synapse_exec_denied", ip, "подпись/окно/повтор")
        return h._json({"ok": False, "error": "неверная подпись синапса"}, 401)
    try:
        obj = json.loads(body.decode("utf-8"))
        node, shell, command = str(obj["node"]), str(obj.get("shell") or "powershell"), str(obj["command"])
        timeout = max(1, min(600, int(obj.get("timeout") or 120)))
    except (ValueError, KeyError, TypeError, UnicodeDecodeError):
        return h._json({"ok": False, "error": "нужно {node, shell, command, timeout?}"}, 400)
    if shell not in SHELLS or not command.strip():
        return h._json({"ok": False, "error": f"shell: {' | '.join(SHELLS)}; command не пустая"}, 400)
    who = f"{str(obj.get('ref') or '')[:40]} подтвердил {str(obj.get('approved_by') or '?')[:60]}"
    deny = ctx["check"](node, command)
    if deny:
        ctx["security"].audit("synapse_exec_denied", ip, f"{node} [{shell}] {who}: {deny[1][:120]}", SERVICE_USER)
        return h._json({"ok": False, "error": deny[1]}, deny[0])
    ctx["security"].audit("synapse_node_exec", ip, f"{node} [{shell}] {who}: {command[:300]}", SERVICE_USER)
    return h._json(ctx["exec"](node, shell, command, timeout))


def _reply(h, upstream, method, target, hdrs, body):
    try:
        code, headers, data = _forward(upstream, method, target, hdrs, body)
    except Exception as e:
        return h._json({"error": f"площадка NeuroLaB недоступна ({e.__class__.__name__})"}, 502)
    h.send_response(code)
    for k, v in headers:
        if k.lower() in PASS_RESPONSE:
            h.send_header(k, v)
    h.send_header("Content-Length", str(len(data)))
    h.end_headers()
    if method != "HEAD":
        h.wfile.write(data)
    return None
