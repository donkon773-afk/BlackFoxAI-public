"""
BlackFox Shield — внутренний контур шифрования поверх Tailscale (docs/SHIELD.md).

Модель угрозы: сама сеть Tailscale (координационный сервер, DERP, MagicDNS,
ACME-сертификаты *.ts.net) считается недоверенной. Её разработчики теоретически
могут подложить узлу чужой WireGuard-ключ (MITM без Tailnet Lock), получить
публично доверенный сертификат на имя хаба в ts.net или перенаправить имя.
Контур делает всё это бесполезным для содержимого трафика:

  * собственный ЦС кластера (ECDSA P-256), ключ которого живёт только на хабе;
    Tailscale к нему доступа не имеет и выпустить «правильный» сертификат не может;
  * взаимный TLS 1.3 (mTLS) внутри WireGuard: хаб <-> узлы, приложение -> хаб;
  * личность стороны — CN сертификата ("hub", "node:<ключ>"), а НЕ IP/имя
    из тейлнета: адреса выдаёт Tailscale, поэтому им доверять нельзя;
  * первичное доверие — отпечаток ЦС (SHA-256 DER), передаваемый вне Tailscale
    (приглашение/QR у администратора), либо TOFU с явной пометкой;
  * реестр выпущенных сертификатов = список отзыва: удалённый/перевыпущенный
    узел теряет доступ сразу, без ожидания срока действия.

Выпуск сертификатов — только на хабе и только через openssl CLI (у хаба он уже
нужен для самоподписанного TLS). Узлам openssl не нужен: ключ и сертификат
приходят с хаба по уже проверенному каналу. Всё остальное — stdlib (ssl).
"""

import hashlib
import hmac
import http.client
import http.server
import ipaddress
import json
import os
import re
import secrets
import shutil
import socket
import ssl
import subprocess
import tempfile
import threading
import time
import weakref
import urllib.error
import urllib.parse
import urllib.request
from datetime import datetime
from pathlib import Path

HUB_IDENTITY = "hub"
NODE_PREFIX = "node:"
PIN_MIN_HEX = 20                 # 80 бит: минимум для ручного ввода префикса отпечатка
DEFAULT_HUB_PORT = 8767
# Кадр контура: 5 байт сигнатуры перед TLS-рукопожатием. Зачем: TLS-сканеры
# антивирусов (на хабе стоит Avast Web Shield) и корпоративные прокси узнают TLS
# по первому байту 0x16 и подменяют сертификат своим — закреплённый канал такое
# соединение справедливо отвергает, и связь просто не работает. С сигнатурой
# поток для них не TLS, и они его не трогают. Криптографической роли у сигнатуры
# нет: вся защита — в TLS 1.3 после неё. Браузеры приходят на тот же порт
# обычным TLS (первый байт 0x16) — сервер различает оба варианта.
MAGIC = b"BFX1\n"
DEFAULT_NODE_PORT = 8768
CA_DAYS = 3650
LEAF_DAYS = 825
NODE_LEAF_DAYS = 90           # сертификат узла (Bastion Э4): узел сам продлевает его после 2/3 срока

# Имена, на которые ЦС вообще может выпускать сертификаты (nameConstraints).
# Если корень ЦС поставить в браузер/ОС, он не сможет «подтвердить» ни один
# внешний сайт — даже при краже ключа ЦС. Адреса тейлнета (100.64/10, fd7a:115c:a1e0::/48),
# частные сети, loopback и внутренняя зона .blackfox.internal.
PERMITTED = [
    "IP:100.64.0.0/255.192.0.0", "IP:10.0.0.0/255.0.0.0", "IP:172.16.0.0/255.240.0.0",
    "IP:192.168.0.0/255.255.0.0", "IP:127.0.0.0/255.0.0.0",
    "IP:fd7a:115c:a1e0:0:0:0:0:0/ffff:ffff:ffff:0:0:0:0:0", "IP:0:0:0:0:0:0:0:1/ffff:ffff:ffff:ffff:ffff:ffff:ffff:ffff",
    "DNS:blackfox.internal",
]


class ShieldError(Exception):
    pass


def now_iso():
    return datetime.now().isoformat(timespec="seconds")


# ---------------------------------------------------------------------------
# отпечатки
# ---------------------------------------------------------------------------
def pem_to_der(pem):
    if isinstance(pem, bytes):
        pem = pem.decode("ascii", "replace")
    return ssl.PEM_cert_to_DER_cert(pem.strip() + "\n")


def _pass_bytes(key_pass):
    """Пароль ключа для stdin openssl: одна строка."""
    raw = key_pass.encode("utf-8") if isinstance(key_pass, str) else bytes(key_pass)
    if not raw or b"\n" in raw or b"\r" in raw:
        raise ShieldError("пароль ключа: непустая строка без переводов строки")
    return raw + b"\n"


def cert_pin(pem_or_der):
    """SHA-256 от DER сертификата ЦС — 64 hex, верхний регистр."""
    der = pem_or_der if isinstance(pem_or_der, (bytes, bytearray)) and not pem_or_der.startswith(b"-----") else pem_to_der(pem_or_der)
    return hashlib.sha256(der).hexdigest().upper()


def normalise_pin(value):
    """Принимает hex с любыми разделителями; возвращает hex или '' (слишком короткий/мусор)."""
    v = re.sub(r"[^0-9a-fA-F]", "", str(value or "")).upper()
    return v if PIN_MIN_HEX <= len(v) <= 64 else ""


def pin_matches(expected, actual):
    """Полный отпечаток или его префикс (не короче PIN_MIN_HEX) — в постоянное время."""
    e, a = normalise_pin(expected), normalise_pin(actual)
    if not e or len(a) != 64:
        return False
    return hmac.compare_digest(e, a[:len(e)])


def pretty_pin(pin, groups=None):
    p = normalise_pin(pin)
    if groups:
        p = p[:groups * 4]
    return "-".join(p[i:i + 4] for i in range(0, len(p), 4))


# ---------------------------------------------------------------------------
# ЦС кластера (только хаб)
# ---------------------------------------------------------------------------
def find_openssl():
    for c in ("openssl", r"C:\Program Files\Git\usr\bin\openssl.exe", r"C:\Program Files\Git\mingw64\bin\openssl.exe",
              "/usr/bin/openssl", "/opt/homebrew/bin/openssl", "/usr/local/opt/openssl/bin/openssl"):
        if shutil.which(c) or os.path.exists(c):
            return shutil.which(c) or c
    return None


_SID = []


def _current_sid():
    """SID эффективного токена процесса (whoami /user), а не переменная USERNAME: её наследуют от родителя,
    и под другой учётной записью ACL выдавался чужому имени — ключ ЦС становился нечитаемым (B22, critic 02.10)."""
    if not _SID:
        out = subprocess.run(["whoami", "/user", "/fo", "csv", "/nh"], capture_output=True, text=True, errors="replace",
                             timeout=10, creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0)).stdout
        sid = out.strip().rsplit(",", 1)[-1].strip().strip('"')
        if not sid.startswith("S-1-"):
            raise ShieldError("не удалось определить SID текущей учётной записи (whoami /user)")
        _SID.append(sid)
    return _SID[0]


def _restrict(path):
    """Доступ к секретному файлу — только текущей учётной записи. Ошибка — исключение: молча оставить
    унаследованные права на ключ хуже, чем не включить контур."""
    if os.name == "nt":
        r = subprocess.run(["icacls", str(path), "/inheritance:r", "/grant:r", f"*{_current_sid()}:F"],
                           capture_output=True, text=True, errors="replace", timeout=10,
                           creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0))
        if r.returncode != 0:
            raise ShieldError(f"icacls не ограничил доступ к {Path(path).name}: {(r.stdout + r.stderr).strip()[:200]}")
    else:
        os.chmod(path, 0o600)


def _ip_ok(ip):
    try:
        a = ipaddress.ip_address(ip)
    except ValueError:
        return False
    nets = ("100.64.0.0/10", "10.0.0.0/8", "172.16.0.0/12", "192.168.0.0/16", "127.0.0.0/8", "fd7a:115c:a1e0::/48", "::1/128")
    return any(a in ipaddress.ip_network(n) for n in nets)


class ShieldCA:
    """Файлы в <data>/shield/: ca.key, ca.crt, hub.key, hub.crt, registry.json."""

    def __init__(self, data_dir, openssl=None):
        self.dir = Path(data_dir) / "shield"
        self.openssl = openssl or find_openssl()
        self.lock = threading.RLock()
        self.ca_key, self.ca_crt = self.dir / "ca.key", self.dir / "ca.crt"
        self.hub_key, self.hub_crt = self.dir / "hub.key", self.dir / "hub.crt"
        self.reg_path = self.dir / "registry.json"

    # ---- состояние -------------------------------------------------------
    def exists(self):
        return self.ca_key.is_file() and self.ca_crt.is_file()

    def ca_pem(self):
        return self.ca_crt.read_text(encoding="ascii") if self.ca_crt.is_file() else ""

    def pin(self):
        pem = self.ca_pem()
        return cert_pin(pem) if pem else ""

    def registry(self):
        try:
            return json.loads(self.reg_path.read_text(encoding="utf-8"))
        except Exception:
            return {"certs": {}}

    def _save_registry(self, reg):
        tmp = self.reg_path.with_suffix(".tmp")
        tmp.write_text(json.dumps(reg, ensure_ascii=False, indent=2), encoding="utf-8", errors="replace")
        os.replace(tmp, self.reg_path)

    # ---- openssl ---------------------------------------------------------
    def _ossl(self, args, stdin=None):
        if not self.openssl:
            raise ShieldError("openssl не найден: установите Git for Windows (в нём есть openssl) — нужен только на хабе")
        env = dict(os.environ, MSYS_NO_PATHCONV="1", MSYS2_ARG_CONV_EXCL="*")    # Git-openssl не должен «чинить» /CN=… как путь
        r = subprocess.run([self.openssl] + args, input=stdin, capture_output=True, timeout=60, env=env,
                           creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0))
        if r.returncode != 0:
            raise ShieldError("openssl: " + (r.stderr or r.stdout or b"").decode("utf-8", "replace").strip()[:300])
        return r.stdout

    def _genkey(self, path, key_pass=None):
        """Ключ P-256. С key_pass — сразу зашифрованным (AES-256): открытого ключа на диске нет ни на миг (Bastion L2).
        Пароль уходит openssl через stdin, а не аргументом (виден в списке процессов) и не fd:0 (не работает в Windows-сборке)."""
        args = ["genpkey", "-algorithm", "EC", "-pkeyopt", "ec_paramgen_curve:P-256"]
        if key_pass:
            args += ["-aes-256-cbc", "-pass", "stdin"]
        self._ossl(args + ["-out", str(path)], stdin=_pass_bytes(key_pass) if key_pass else None)
        _restrict(path)

    # ---- выпуск ----------------------------------------------------------
    def ensure(self, hub_ips=()):
        """Создаёт ЦС (однократно) и сертификат хаба. -> True, если что-то выпущено."""
        with self.lock:
            self.dir.mkdir(parents=True, exist_ok=True)
            made = False
            if not self.exists():
                self._genkey(self.ca_key)
                with tempfile.TemporaryDirectory() as td:
                    cnf = Path(td) / "ca.cnf"
                    cnf.write_text("[req]\ndistinguished_name=dn\n[dn]\n[ext]\n"
                                   "basicConstraints=critical,CA:TRUE,pathlen:0\n"
                                   "keyUsage=critical,keyCertSign,cRLSign\n"
                                   "subjectKeyIdentifier=hash\n"
                                   "nameConstraints=critical," + ",".join("permitted;" + p for p in PERMITTED) + "\n",
                                   encoding="ascii")
                    uid = secrets.token_hex(4)
                    self._ossl(["req", "-x509", "-new", "-key", str(self.ca_key), "-sha256", "-days", str(CA_DAYS),
                                "-subj", "/O=BlackFox/CN=BlackFox Cluster CA %s" % uid, "-config", str(cnf), "-extensions", "ext",
                                "-out", str(self.ca_crt)])
                self._save_registry({"certs": {}, "created": now_iso()})
                made = True
            want = sorted({ip for ip in hub_ips if _ip_ok(ip)} | {"127.0.0.1"})
            meta = self.registry().get("hub") or {}
            if made or not self.hub_crt.is_file() or meta.get("ips") != want or meta.get("expires", 0) < time.time() + 30 * 86400:
                # Bastion L1: ключ хаба стабилен. Смена адреса или срока перевыпускает только сертификат — отпечаток ключа,
                # разосланный узлам в командах установки, остаётся верным. Новый ключ — только явным rotate_hub_key().
                keep = self.hub_key if (self.hub_key.is_file() and not made) else None
                pem, key = self.issue(HUB_IDENTITY, ips=want, dns=["hub.blackfox.internal"], reuse_key=keep)
                if keep is None:
                    self.hub_key.write_text(key, encoding="ascii")
                    _restrict(self.hub_key)
                self.hub_crt.write_text(pem, encoding="ascii")
                reg = self.registry()
                reg["hub"] = {"ips": want, "expires": time.time() + LEAF_DAYS * 86400, "sha256": cert_pin(pem)}
                self._save_registry(reg)
                made = True
            return made

    def issue(self, identity, ips=(), dns=(), key_pass=None, reuse_key=None, days=None, keep_prev=False):
        """Выпуск листового сертификата (serverAuth+clientAuth). -> (cert_pem, key_pem).
        Ключ генерируется здесь и отдаётся владельцу один раз. key_pass — ключ создаётся и возвращается зашифрованным
        этим паролем (для узлов: хаб не держит открытый ключ узла даже во временном каталоге). reuse_key — путь к уже
        существующему ключу: выпускается только новый сертификат (стабильный ключ хаба)."""
        if not re.fullmatch(r"[A-Za-z0-9_.:\-]{1,64}", identity or ""):
            raise ShieldError("недопустимая личность сертификата")
        if key_pass and reuse_key:
            raise ShieldError("key_pass и reuse_key вместе не задаются")
        with self.lock, tempfile.TemporaryDirectory() as td:
            td = Path(td)
            key, csr, crt, ext = td / "k.pem", td / "r.csr", td / "c.pem", td / "ext.cnf"
            if reuse_key:
                key = Path(reuse_key)
            else:
                self._genkey(key, key_pass)
            self._ossl(["req", "-new", "-key", str(key)] + (["-passin", "stdin"] if key_pass else [])
                       + ["-subj", "/O=BlackFox/CN=%s" % identity, "-out", str(csr)],
                       stdin=_pass_bytes(key_pass) if key_pass else None)
            san = ["IP:%s" % ip for ip in ips if _ip_ok(ip)] + ["DNS:%s" % d for d in dns if d.endswith("blackfox.internal")]
            ext.write_text("basicConstraints=critical,CA:FALSE\nkeyUsage=critical,digitalSignature\n"
                           "extendedKeyUsage=serverAuth,clientAuth\n" + ("subjectAltName=" + ",".join(san) + "\n" if san else ""),
                           encoding="ascii")
            serial = "0x" + secrets.token_hex(16)
            self._ossl(["x509", "-req", "-in", str(csr), "-CA", str(self.ca_crt), "-CAkey", str(self.ca_key),
                        "-set_serial", serial, "-days", str(int(days or LEAF_DAYS)), "-sha256", "-extfile", str(ext), "-out", str(crt)])
            pem, kpem = crt.read_text(encoding="ascii"), key.read_text(encoding="ascii")
        if identity != HUB_IDENTITY:
            with self.lock:
                reg = self.registry()
                old = reg.setdefault("certs", {}).get(identity) or {}
                rec = {"sha256": cert_pin(pem), "issued": now_iso(), "revoked": False}
                if keep_prev and old.get("sha256") and not old.get("revoked"):
                    rec["prev_sha256"] = old["sha256"]      # продление: прежний сертификат действует, пока узел не подтвердит новый
                reg["certs"][identity] = rec
                self._save_registry(reg)
        return pem, kpem

    def rotate_hub_key(self, hub_ips=()):
        """Явная смена ключа хаба (ADR §4.3): узлам придётся разослать новый отпечаток. -> отпечаток нового сертификата."""
        with self.lock:
            old = self.hub_key.with_name(self.hub_key.name + ".old-" + time.strftime("%Y%m%d-%H%M%S"))
            if self.hub_key.is_file():
                os.replace(self.hub_key, old)
            reg = self.registry()
            reg.pop("hub", None)
            self._save_registry(reg)
            self.ensure(hub_ips)
            return (self.registry().get("hub") or {}).get("sha256", "")

    def revoke(self, identity):
        with self.lock:
            reg = self.registry()
            rec = reg.setdefault("certs", {}).get(identity)
            if not rec:
                return False
            rec["revoked"], rec["revoked_at"] = True, now_iso()
            self._save_registry(reg)
            return True

    def is_active(self, identity, cert_der):
        """Сертификат клиента: наш ЦС уже проверен рукопожатием; здесь — список отзыва."""
        if identity == HUB_IDENTITY:
            return False          # хаб не бывает клиентом собственного сервера
        rec = self.registry().get("certs", {}).get(identity)
        if not rec or rec.get("revoked"):
            return False
        pin = cert_pin(cert_der)
        return hmac.compare_digest(rec.get("sha256", ""), pin) or bool(rec.get("prev_sha256") and hmac.compare_digest(rec["prev_sha256"], pin))

    def confirm_renewal(self, identity, cert_der):
        """Узел подтвердил продление, придя с новым сертификатом: прежний отзывается. -> True, если подтверждено."""
        with self.lock:
            reg = self.registry()
            rec = reg.get("certs", {}).get(identity)
            if not rec or rec.get("revoked") or not hmac.compare_digest(rec.get("sha256", ""), cert_pin(cert_der)):
                return False
            if rec.pop("prev_sha256", None):
                self._save_registry(reg)
            return True

    def reset(self):
        """Полный перевыпуск ЦС: все узлы придётся спарить заново."""
        with self.lock:
            if self.dir.exists():
                stamp = time.strftime("%Y%m%d-%H%M%S")
                self.dir.rename(self.dir.with_name("shield.old-" + stamp))


# ---------------------------------------------------------------------------
# TLS-контексты
# ---------------------------------------------------------------------------
def server_context(cert, key, ca_pem, require_client=False, password=None):
    ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    ctx.minimum_version = ssl.TLSVersion.TLSv1_3
    ctx.load_cert_chain(str(cert), str(key), password=password)      # password — ключ узла хранится зашифрованным (Э3)
    ctx.load_verify_locations(cadata=ca_pem)
    ctx.verify_mode = ssl.CERT_REQUIRED if require_client else ssl.CERT_OPTIONAL
    return ctx


def client_context(ca_pem, cert=None, key=None, password=None):
    """Доверие — ТОЛЬКО нашему ЦС (системные корни не загружаются вовсе), TLS 1.3.
    Имя хоста не проверяется: его выдаёт Tailscale; проверяется CN (identity)."""
    # SSLContext(), а не create_default_context(): последний читает SSLKEYLOGFILE,
    # а на хабе эту переменную выставляет антивирус — ключи сессий ушли бы ему.
    ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_CLIENT)
    ctx.minimum_version = ssl.TLSVersion.TLSv1_3
    ctx.check_hostname = False
    ctx.verify_mode = ssl.CERT_REQUIRED
    ctx.load_verify_locations(cadata=ca_pem)
    if cert and key:
        ctx.load_cert_chain(str(cert), str(key), password=password)
    return ctx


def identity_of(peercert):
    for rdn in (peercert or {}).get("subject", ()):
        for k, v in rdn:
            if k == "commonName":
                return v
    return ""


def peer_identity(sock):
    """CN проверенного сертификата собеседника или ''."""
    try:
        return identity_of(sock.getpeercert())
    except Exception:
        return ""


def wrap_accepted(ctx, sock, timeout=10):
    """TLS-рукопожатие в потоке соединения (не в accept): медленный клиент не держит сервер."""
    sock.settimeout(timeout)
    tls = ctx.wrap_socket(sock, server_side=True)
    tls.settimeout(None)
    return tls


class ShieldHTTPSConnection(http.client.HTTPSConnection):
    """HTTPS поверх кадра BFX1: сигнатура, затем TLS 1.3 с нашим ЦС и проверкой CN."""
    def __init__(self, host, expect_identity="", **kw):
        self._expect = expect_identity
        super().__init__(host, **kw)

    def connect(self):
        sock = socket.create_connection((self.host, self.port), self.timeout, self.source_address)
        sock.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
        sock.sendall(MAGIC)
        self.sock = self._context.wrap_socket(sock, server_hostname=None)
        got = peer_identity(self.sock)
        if self._expect and got != self._expect:
            self.close()
            raise ssl.SSLCertVerificationError("защищённый канал: собеседник «%s», ожидался «%s»" % (got, self._expect))


class ShieldHTTPSHandler(urllib.request.HTTPSHandler):
    def __init__(self, ctx, expect_identity):
        super().__init__(context=ctx)
        self._expect = expect_identity

    def https_open(self, req):
        return self.do_open(lambda host, **kw: ShieldHTTPSConnection(host, self._expect, **kw), req, context=self._context)


class _NoRedirect(urllib.request.HTTPRedirectHandler):
    """Защищённый канал не уходит по редиректу на чужой адрес/схему."""
    def redirect_request(self, *a, **kw):
        return None


def opener(ca_pem, expect_identity, cert=None, key=None, password=None):
    ctx = client_context(ca_pem, cert, key, password)
    return urllib.request.build_opener(ShieldHTTPSHandler(ctx, expect_identity), _NoRedirect())


# ---------------------------------------------------------------------------
# первичное доверие (узел/приложение)
# ---------------------------------------------------------------------------
def fetch_info(base_url, timeout=10):
    """GET /shield/info с хаба БЕЗ проверки канала. Ответу нельзя верить, пока
    отпечаток ЦС не сверен с отпечатком из приглашения (или не принят TOFU)."""
    url = base_url.rstrip("/") + "/shield/info"
    req = urllib.request.Request(url, headers={"User-Agent": "BlackFoxShield/1"})
    ctx = ssl._create_unverified_context()
    with urllib.request.urlopen(req, timeout=timeout, context=ctx) as r:
        info = json.loads(r.read(200_000).decode("utf-8"))
    pem = info.get("ca_pem") or ""
    if not pem.startswith("-----BEGIN CERTIFICATE-----"):
        raise ShieldError("хаб не отдал сертификат ЦС (защищённый контур выключен?)")
    info["pin"] = cert_pin(pem)          # считаем сами, поле из ответа не используется
    return info


class EnrollError(ShieldError):
    """Отказ зачисления. code — машинное имя причины (mitm_suspected, not_found, pair_self_blocked, http_<n>, unreachable)."""
    def __init__(self, code, message, status=0):
        super().__init__(message)
        self.code, self.status = code, status


def _post_json(op, url, payload, headers=None, timeout=30, raw=None):
    data = raw if raw is not None else json.dumps(payload).encode("utf-8")
    req = urllib.request.Request(url, data=data, method="POST",
                                 headers=dict({"Content-Type": "application/json", "User-Agent": "BlackFoxShield/1"}, **(headers or {})))
    try:
        with op.open(req, timeout=timeout) as r:
            return json.loads(r.read(2_000_000) or b"{}")
    except urllib.error.HTTPError as e:
        try:
            body = json.loads(e.read(200_000) or b"{}")
        except ValueError:
            body = {}
        raise EnrollError(str(body.get("error") or "http_%d" % e.code), str(body.get("message") or body.get("error") or "хаб: HTTP %d" % e.code), e.code)
    except (OSError, ValueError) as e:
        raise EnrollError("unreachable", "контур хаба недоступен: %s" % str(e)[:160])


def enroll_client(shield_url, ca_pin, payload, timeout=30):
    """Зачисление узла (Bastion Э3): сверить ЦС хаба с отпечатком из команды установки и только потом предъявить код.

    Отпечаток приходит в команде установки, то есть вне Tailscale: без него или при несовпадении — отказ без
    «доверия при первом подключении». Код уходит уже по TLS 1.3, проверенному этим ЦС (ожидается CN=hub).
    -> ответ хаба на /api/enroll/claim (сертификат, зашифрованный ключ, личность). Отказ — EnrollError."""
    if len(normalise_pin(ca_pin or "")) != 64:
        raise EnrollError("ca_pin_required", "нужен полный отпечаток ЦС хаба (64 знака) из команды установки")
    try:
        info = fetch_info(shield_url, timeout=timeout)
    except ShieldError:
        raise
    except (OSError, ValueError) as e:
        raise EnrollError("unreachable", "контур хаба %s недоступен: %s" % (shield_url, str(e)[:160]))
    if not pin_matches(ca_pin, info["pin"]):
        raise EnrollError("mitm_suspected", "отпечаток ЦС хаба не совпал с командой установки — подключение небезопасно, сообщите владельцу")
    data = _post_json(opener(info["ca_pem"], HUB_IDENTITY), shield_url.rstrip("/") + "/api/enroll/claim", payload, timeout=timeout)
    if cert_pin(data.get("ca_pem") or "") != info["pin"] or not data.get("cert_pem") or not data.get("key_pem_enc"):
        raise EnrollError("bad_reply", "хаб прислал неполный ответ или другой ЦС, чем проверенный")
    return data


def enroll_complete(shield_url, creds, payload, headers, timeout=30):
    """Подтверждение зачисления: соединение по контуру с НОВЫМ сертификатом узла (creds — NodeCreds) и подписью узла
    в headers. Тело отправляется теми же байтами, по которым считалась подпись."""
    raw = json.dumps(payload).encode("utf-8")
    return _post_json(creds.opener(), shield_url.rstrip("/") + "/api/enroll/complete", None, headers=headers(raw), timeout=timeout, raw=raw)


def shield_url_for(base_url, port):
    p = urllib.parse.urlparse(base_url)
    host = p.hostname or "127.0.0.1"
    if ":" in host:
        host = "[%s]" % host
    return "https://%s:%d" % (host, int(port))


class NodeCreds:
    """Узел/приложение: <data>/shield/{ca.crt,node.crt,node.key,node.json}."""

    def __init__(self, data_dir):
        self.dir = Path(data_dir) / "shield"
        self.ca, self.crt, self.key, self.meta_path = (self.dir / "ca.crt", self.dir / "node.crt",
                                                       self.dir / "node.key", self.dir / "node.json")
        self.key_pass = self.dir / "node.key.pass"

    def password(self):
        """Пароль зашифрованного ключа узла или None (ключ хранится открытым — спаривание приложением)."""
        try:
            return self.key_pass.read_text(encoding="ascii").strip() or None
        except OSError:
            return None

    def present(self):
        return self.ca.is_file() and self.crt.is_file() and self.key.is_file()

    def meta(self):
        try:
            return json.loads(self.meta_path.read_text(encoding="utf-8"))
        except Exception:
            return {}

    def save(self, bundle, hub_shield_url, tofu=False):
        """bundle["key_pem"] — открытый ключ (спаривание приложением) или, с bundle["key_pass"], зашифрованный
        (зачисление Э3): тогда пароль лежит рядом в node.key.pass с правами владельца, а сам ключ открытым на
        диск не попадает."""
        self.dir.mkdir(parents=True, exist_ok=True)
        self.ca.write_text(bundle["ca_pem"], encoding="ascii")
        self.crt.write_text(bundle["cert_pem"], encoding="ascii")
        if bundle.get("key_pass"):
            self.key_pass.touch()
            _restrict(self.key_pass)                 # права — на пустой файл: пароль не лежит с наследованным доступом
            self.key_pass.write_text(bundle["key_pass"], encoding="ascii")
        elif self.key_pass.exists():
            self.key_pass.unlink()
        self.key.write_text(bundle["key_pem"], encoding="ascii")
        _restrict(self.key)
        meta = {"identity": bundle["identity"], "hub_url": hub_shield_url, "hub_identity": HUB_IDENTITY,
                "node_port": int(bundle.get("node_port") or DEFAULT_NODE_PORT), "ca_sha256": cert_pin(bundle["ca_pem"]),
                "tofu": bool(tofu), "saved_at": now_iso()}
        self.meta_path.write_text(json.dumps(meta, ensure_ascii=False, indent=2), encoding="utf-8", errors="replace")
        return meta

    def clear(self):
        for p in (self.ca, self.crt, self.key, self.meta_path, self.key_pass):
            try:
                p.unlink()
            except FileNotFoundError:
                pass

    def hub_opener(self):
        """Кэш по времени изменения файлов: прокси интерфейса зовёт это на каждый запрос."""
        stamp = tuple(p.stat().st_mtime_ns for p in (self.ca, self.crt, self.key))
        cached = getattr(self, "_opener", None)
        if not cached or cached[0] != stamp:
            cached = (stamp, opener(self.ca.read_text(encoding="ascii"), HUB_IDENTITY, self.crt, self.key))
            self._opener = cached
        return cached[1]

    def server_ctx(self):
        return server_context(self.crt, self.key, self.ca.read_text(encoding="ascii"), require_client=True, password=self.password())

    def opener(self):
        """Клиент узла к хабу по контуру: свой сертификат, ожидается CN=hub."""
        return opener(self.ca.read_text(encoding="ascii"), HUB_IDENTITY, self.crt, self.key, self.password())


# ---------------------------------------------------------------------------
# сервер с TLS-рукопожатием в потоке соединения
# ---------------------------------------------------------------------------
class ShieldServer(http.server.ThreadingHTTPServer):
    daemon_threads = True
    shield = True
    QUIET = (ssl.SSLError, ConnectionResetError, ConnectionAbortedError, BrokenPipeError, TimeoutError, OSError)

    def __init__(self, addr, handler, ctx, accept_peer=None, plain_ok=None, plain_handler=None):
        self.ctx = ctx
        self.accept_peer = accept_peer          # (identity, der) -> bool; None = любой сертификат нашего ЦС
        # Bastion L1, один порт на всё: кадр BFX1 и TLS — в контур, а открытый HTTP (первый байт — буква метода)
        # принимается, только если plain_ok(адрес собеседника) истинно, и уходит в plain_handler: у такого
        # соединения нет сертификата, оно не считается хабом. plain_ok=None — открытый HTTP не принимается (как раньше).
        self.plain_ok = plain_ok
        self.plain_handler = plain_handler
        self._plain = weakref.WeakSet()
        super().__init__(addr, handler)

    def handle_error(self, request, client_address):
        import sys
        if isinstance(sys.exc_info()[1], self.QUIET):
            return
        super().handle_error(request, client_address)

    def finish_request(self, request, client_address):
        request = self.handshake(request)
        if request is not None:
            try:
                if request in self._plain:
                    return (self.plain_handler or self.RequestHandlerClass)(request, client_address, self)
                return super().finish_request(request, client_address)
            finally:
                request.close()            # shutdown_request получит исходный сокет — wrap_socket его уже отсоединил

    def is_plain(self, request):
        """Соединение пришло открытым HTTP (без сертификата) — обработчик не должен считать его хабом."""
        return request in self._plain

    def handshake(self, request, deadline=None, cancelled=None, poll=0.5):
        """Сигнатура BFX1 (или голый TLS), рукопожатие и accept_peer. -> TLS-сокет или None (соединение закрыто).
        Отдельно от finish_request: агент считает соединения, ещё не прошедшие рукопожатие (ревью Э0, C2).
        deadline (time.monotonic()) — срок всего рукопожатия, сигнатура и TLS вместе; ожидание — кусками по poll с
        проверкой cancelled() (агент вытесняет ожидающие соединения). Без deadline — как раньше: 10 с на этап."""
        def wait():
            if deadline is None:
                return 10
            left = deadline - time.monotonic()
            if left <= 0 or (cancelled and cancelled()):
                raise TimeoutError("срок рукопожатия истёк")
            return min(left, poll)

        def step(sock, fn, *a):
            while True:                                  # таймаут куска — не конец: срок и cancelled проверит wait()
                sock.settimeout(wait())
                try:
                    return fn(*a)
                except TimeoutError:
                    if deadline is None:
                        raise

        try:
            first = step(request, request.recv, 1, socket.MSG_PEEK)
            if first == MAGIC[:1]:
                got = b""
                while len(got) < len(MAGIC):
                    chunk = step(request, request.recv, len(MAGIC) - len(got))
                    if not chunk:
                        raise OSError("обрыв до рукопожатия")
                    got += chunk
                if got != MAGIC:
                    raise OSError("неизвестная сигнатура")
            elif first != b"\x16":                       # не TLS и не BFX1
                peer = ""
                try:
                    peer = request.getpeername()[0]
                except OSError:
                    pass
                if first[:1].isalpha() and self.plain_ok is not None and self.plain_ok(peer):
                    request.settimeout(None)
                    self._plain.add(request)             # открытый HTTP с разрешённого адреса: без TLS, без личности
                    return request
                raise OSError("не TLS")
            if deadline is None:
                request = wrap_accepted(self.ctx, request)
            else:                                        # do_handshake после таймаута продолжается с того же места
                request = self.ctx.wrap_socket(request, server_side=True, do_handshake_on_connect=False)
                step(request, request.do_handshake)
                request.settimeout(None)
        except (OSError, ValueError):
            try:
                request.close()
            except OSError:
                pass
            return None
        der = request.getpeercert(binary_form=True)
        if der and self.accept_peer is not None and not self.accept_peer(peer_identity(request), der):
            request.close()        # отозванный или чужой сертификат — рвём до HTTP
            return None
        return request
