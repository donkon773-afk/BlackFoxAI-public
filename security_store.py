"""
BlackFox hub — security store.

Holds everything secret outside of config.json:
  * password hashes (PBKDF2-HMAC-SHA256, per-password random salt)
  * the cluster HMAC secret used to sign hub -> agent control requests
  * active sessions (revocable)
and provides brute-force lockout plus an append-only audit log.

The file is created with owner-only permissions (chmod 600 / icacls on
Windows) and is never sent to the browser — the API only ever reports
whether a secret exists, never its value.

Stdlib only.
"""

import base64
import copy
import hashlib
import hmac
import json
import os
import platform
import secrets
import subprocess
import threading
import time
from datetime import datetime
from pathlib import Path

PBKDF2_ITERATIONS = 240_000
IS_WINDOWS = os.name == "nt"          # не platform.system(): в Python 3.12 он опрашивает WMI и при зависшей службе виснет импорт


def now_iso():
    return datetime.now().isoformat(timespec="seconds")


_SID = []


def _current_sid():
    """SID эффективного токена процесса. Не USERNAME: переменная наследуется от родителя, и под другой
    учётной записью (служба, песочница) доступ выдавался чужому имени — хаб отрезал secrets.json сам себе."""
    if not _SID:
        out = subprocess.run(["whoami", "/user", "/fo", "csv", "/nh"], capture_output=True, text=True, errors="replace",
                             timeout=10, creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0)).stdout
        sid = out.strip().rsplit(",", 1)[-1].strip().strip('"')
        _SID.append(sid if sid.startswith("S-1-") else "")
    return _SID[0]


def _restrict_permissions(path: Path):
    """Owner-only access, best effort on both platforms (права — текущей учётной записи по SID)."""
    try:
        if IS_WINDOWS:
            sid = _current_sid()
            if sid:
                subprocess.run(["icacls", str(path), "/inheritance:r", "/grant:r", f"*{sid}:F"],
                               stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, timeout=10,
                               creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0))
        else:
            os.chmod(path, 0o600)
    except Exception:
        pass


def hash_password(password: str, iterations: int = PBKDF2_ITERATIONS) -> dict:
    salt = os.urandom(16)
    dk = hashlib.pbkdf2_hmac("sha256", password.encode("utf-8"), salt, iterations)
    return {"algo": "pbkdf2_sha256", "iterations": iterations,
            "salt": base64.b64encode(salt).decode(), "hash": base64.b64encode(dk).decode(),
            "set_at": now_iso()}


def verify_password(password: str, record: dict) -> bool:
    if not record or not password:
        return False
    try:
        salt = base64.b64decode(record["salt"])
        expected = base64.b64decode(record["hash"])
        dk = hashlib.pbkdf2_hmac("sha256", password.encode("utf-8"), salt, int(record["iterations"]))
        return hmac.compare_digest(dk, expected)
    except Exception:
        return False


def new_token(nbytes: int = 32) -> str:
    return base64.urlsafe_b64encode(os.urandom(nbytes)).decode().rstrip("=")


def token_hash(token) -> str:
    """Ключ сессии на диске (ADR Bastion L6/L8): sha256 токена. Сам токен знает только браузер."""
    return hashlib.sha256(str(token or "").encode("utf-8")).hexdigest()


SESSION_NAME_MAX = 120


def clip_name(value) -> str:
    """Имя сессии: только строка, не длиннее SESSION_NAME_MAX. Это имя идёт в каждый чат, сообщение и файл его владельца и видно другим ролям."""
    return value.strip()[:SESSION_NAME_MAX] if isinstance(value, str) else ""


def _is_hash(key) -> bool:
    return isinstance(key, str) and len(key) == 64 and all(c in "0123456789abcdef" for c in key)


LOCK_KINDS = ("login", "stepup", "enroll", "setup")     # раздельные счётчики: пароль входа, повторный пароль, коды узлов, код настройки


def _number(record, key):
    return isinstance(record.get(key, 0), (int, float))


def _timed(record):
    """Запись со сроком: expires и created читаются без проверки, а сравнение со строкой роняло бы каждый запрос."""
    return isinstance(record, dict) and isinstance(record.get("expires"), (int, float)) and isinstance(record.get("created"), str)


# Раздел -> годится ли запись. Бан чужой формы отдельно: _settle_bans его не снимает.
SECTION_FORMS = {
    "passwords": lambda r: isinstance(r, dict),
    "sessions": lambda r: isinstance(r, dict) and all(isinstance(r.get(key), str) for key in ("role", "ip", "created", "last")) and isinstance(r.get("expires"), (int, float))
    and _number(r, "created_ts") and _number(r, "last_ts"),
    "install_tokens": lambda r: _timed(r) and _number(r, "uses_left"),
    "pair_codes": _timed,
    "ip_clients": lambda r: isinstance(r, dict) and isinstance(r.get("cids"), list),
    "bans": lambda r: True,
}


class SecurityStore:
    def __init__(self, data_dir: Path):
        self.lock = threading.RLock()
        self.path = Path(data_dir) / "secrets.json"
        self.audit_path = Path(data_dir) / "security.log"
        self.lockout_path = Path(data_dir) / "lockout.json"
        self.data = {"passwords": {}, "agent_secret": "", "sessions": {}, "install_tokens": {}, "bans": {}, "created_at": now_iso()}
        self.fails = {k: {} for k in LOCK_KINDS}     # kind -> ip -> {"n": int, "until": epoch}; переживает перезапуск (lockout.json)
        # простой и абсолютный срок сессии, с (ADR L6: security.web.session_idle_h / session_max_h) — хаб подставляет свои
        self.limits = lambda: (12 * 3600, 168 * 3600)
        self.setup_code = None   # код первичной настройки: {"hash", "expires"} — только в памяти и только хэшем
        self._touched = {}       # sha256 сессии -> когда её активность последний раз записана на диск
        self.load()
        self._load_lockout()

    # ---- persistence -----------------------------------------------------
    def load(self):
        if not self.path.exists():
            return
        try:
            data = json.loads(self.path.read_text(encoding="utf-8-sig"))
            if not isinstance(data, dict):
                raise ValueError("invalid security store structure")
        except Exception as e:
            raise RuntimeError("secrets.json unreadable; restore a verified backup before starting the hub") from e
        with self.lock:
            self.data = data
            migrated = self._settle()
            self.data.setdefault("agent_secret", "")
            old = self.data.pop("device_ips", None)    # прежняя схема «участник → адреса» (B20) — перенос, не потеря
            for ocid, orec in (old.items() if isinstance(old, dict) else ()):
                ips = orec.get("ips") if isinstance(orec, dict) else None
                for oip in ips if isinstance(ips, list) else ():
                    if isinstance(oip, str) and self._ban_ip_ok(oip):
                        r = self.data["ip_clients"].setdefault(oip, {"cids": []}).setdefault("cids", [])
                        if ocid not in r and len(r) < self.IP_CIDS_MAX:
                            r.append(ocid)
            for step in (self._migrate_sessions, self._trim_sessions):
                try:
                    migrated = step() or migrated
                except Exception as e:      # сбой прохода не останавливает запуск: записи остаются как есть
                    print("[!] secrets.json: %s не завершён: %s" % (step.__name__, ascii(repr(e))[:300]), flush=True)
        if migrated:
            self.save()

    def _set_aside(self, section, key, record):
        """Запись чужой формы: хаб её не читает, файл хранит в разделе foreign. Значение в журнал не идёт, это файл секретов."""
        print("[!] secrets.json: запись раздела %s чужой формы (%s) отложена" % (section, type(record).__name__), flush=True)
        if not isinstance(self.data.get("foreign"), dict):
            self.data["foreign"] = {}
        self.data["foreign"].setdefault(section, {})[key] = record

    def _settle(self):
        """Форма разделов и записей: дальше код читает их без проверок. Отказ запуска остался только на файле, который не разобрать целиком:
        на раздел чужой формы хаб поднимается с пустым разделом, без паролей это режим первичной настройки по коду из консоли. -> было ли что менять."""
        changed = False
        for section, fits in SECTION_FORMS.items():
            value = self.data.get(section)
            if value is not None and not isinstance(value, dict):
                self._set_aside(section, "*", value)
                value, changed = None, True
            self.data[section] = {} if value is None else value
            for key, record in list(self.data[section].items()):
                if not fits(record):
                    del self.data[section][key]
                    self._set_aside(section, key, record)
                    changed = True
        for key in ("agent_secret", "synapse_key"):
            if not isinstance(self.data.get(key, ""), str):
                self._set_aside("keys", key, self.data.pop(key))
                changed = True
        return self._settle_bans() or changed

    def _settle_bans(self):
        """Бан чужой формы не снимается: ключ остаётся в bans, а непонятное значение рядом в поле foreign."""
        changed = False
        for key, record in self.data["bans"].items():
            if not isinstance(record, dict):
                self.data["bans"][key] = record = {"foreign": record}
                changed = True
            ips = record.get("ips", [])
            if not isinstance(ips, list) or not all(isinstance(ip, str) for ip in ips):
                record["foreign_ips"], record["ips"], changed = ips, [ip for ip in ips if isinstance(ip, str)] if isinstance(ips, list) else [], True
            if not isinstance(record.get("at", ""), str):
                record["at"], changed = "", True
            record.setdefault("id", key)
        return changed

    def _trim_sessions(self):
        """Сессии, записанные до предела имени: файл переписывается целиком, и старое значение тормозило бы вход всем ролям и после перезапуска. -> было ли что менять."""
        changed = False
        for sess in self.data["sessions"].values():
            for key, clean in (("name", clip_name(sess.get("name"))), ("ua", str(sess.get("ua") or "")[:180]), ("client_id", str(sess.get("client_id") or "")[:80])):
                if sess.get(key, "") != clean:
                    sess[key], changed = clean, True
        return changed

    def _migrate_sessions(self):
        """Сессии до Э1 лежали под открытым токеном: переносим под sha256(токен) — владелец остаётся залогинен,
        а копия secrets.json больше не даёт войти. Заодно — CSRF-токен и отметки времени для простоя. -> было ли что менять."""
        now = time.time()
        out, changed = {}, False
        for key, sess in (self.data.get("sessions") or {}).items():
            if not isinstance(sess, dict):
                changed = True
                continue
            if not _is_hash(key):
                key, changed = token_hash(key), True
            if not sess.get("csrf"):
                sess["csrf"], changed = new_token(18), True
            # отметки простоя и абсолютного срока — от момента миграции: «last» до Э1 на диск почти не писался (только
            # в памяти), и по нему живую сессию владельца выбросило бы как простаивающую; верхнюю границу держит expires
            if "created_ts" not in sess:
                sess["created_ts"], changed = now, True
            if "last_ts" not in sess:
                sess["last_ts"], changed = now, True
            out[key] = sess
        self.data["sessions"] = out
        return changed

    def save(self):
        with self.lock:
            payload = json.dumps(self.data, ensure_ascii=False, indent=2)
            tmp = self.path.with_suffix(".tmp")
            tmp.write_text(payload, encoding="utf-8", errors="replace")
            os.replace(tmp, self.path)
            _restrict_permissions(self.path)

    # ---- audit -----------------------------------------------------------
    def audit(self, event, ip="", detail="", role="", limit=400):
        line = json.dumps({"ts": now_iso(), "event": event, "ip": ip, "role": role, "detail": str(detail)[:max(1, int(limit))]}, ensure_ascii=False)
        try:
            with self.lock, open(self.audit_path, "a", encoding="utf-8", errors="replace") as f:
                f.write(line + "\n")
        except Exception:
            pass

    def audit_tail(self, n=200):
        try:
            lines = self.audit_path.read_text(encoding="utf-8").splitlines()[-n:]
        except Exception:
            return []
        out = []
        for l in lines:
            try:
                out.append(json.loads(l))
            except Exception:
                continue
        out.reverse()
        return out

    def audit_after(self, after, limit=300):
        """События журнала начиная со строки `after` (0-based) в хронологическом порядке.
        Возвращает (events, cursor). after=None — только инициализация курсора (старое не отдаём)."""
        try:
            lines = self.audit_path.read_text(encoding="utf-8").splitlines()
        except Exception:
            return [], (after or 0)
        total = len(lines)
        if after is None or after < 0 or after > total:
            return [], total
        out = []
        for l in lines[after:after + max(1, int(limit))]:
            try:
                out.append(json.loads(l))
            except Exception:
                continue
        return out, min(after + max(1, int(limit)), total)

    # ---- state -----------------------------------------------------------
    def needs_setup(self):
        """Нет пароля владельца (super_admin) — режим первичной настройки (ADR L6, §6.1). Пароль admin его не заменяет."""
        with self.lock:
            return not self.data["passwords"].get("super_admin")

    # ---- код первичной настройки BFS-XXXX-XXXX (ADR L6) --------------------
    # Печатается в консоль/лог запуска хаба; в памяти — только хэш и срок, в security.log — факт выдачи и code_id.
    def new_setup_code(self, minutes=10):
        raw = "".join(secrets.choice(self.PAIR_ALPHABET) for _ in range(8))
        code = "BFS-%s-%s" % (raw[:4], raw[4:])
        with self.lock:
            self.setup_code = {"hash": token_hash(code), "expires": time.time() + minutes * 60}
        return code

    def setup_code_active(self):
        with self.lock:
            return bool(self.setup_code) and self.setup_code["expires"] > time.time()

    def check_setup_code(self, code):
        raw = str(code or "").strip().upper().replace(" ", "").replace("-", "")       # BFS-ABCD-EFGH, bfsabcdefgh, ABCDEFGH
        raw = raw[3:] if raw.startswith("BFS") and len(raw) == 11 else raw
        code = "BFS-%s-%s" % (raw[:4], raw[4:]) if len(raw) == 8 else ""
        with self.lock:
            rec = self.setup_code
            return bool(rec and code) and rec["expires"] > time.time() and hmac.compare_digest(rec["hash"], token_hash(code))

    def clear_setup_code(self):
        with self.lock:
            self.setup_code = None

    def has_password(self, which):
        with self.lock:
            return bool(self.data["passwords"].get(which))

    def set_password(self, which, password):
        if which not in ("admin", "user", "super_admin", "dev_admin"):
            raise ValueError("which must be admin|user|super_admin|dev_admin")
        with self.lock:
            if password:
                self.data["passwords"][which] = hash_password(password)
            else:
                self.data["passwords"].pop(which, None)
            # смена пароля любого из административных слотов обнуляет обе
            # административные роли — семантика ролей могла поменяться
            # (например, появление/исчезновение отдельного пароля супер-админа)
            kill = ("dev_admin",) if which == "dev_admin" else ("admin", "super_admin", "dev_admin") if which in ("admin", "super_admin") else ("user",)
            for t, sess in list(self.data["sessions"].items()):
                if sess.get("role") in kill:
                    del self.data["sessions"][t]
        self.save()

    def check_password(self, password, role=None):
        """-> 'super_admin' | 'admin' | 'user' | None.

        Три пароля — три роли. Bastion Э1 (ADR §5.1, §6.1): пароль администратора больше никогда не повышается
        до супер-админа — пока своего пароля супер-админа нет, admin остаётся admin, а хаб ждёт первичной
        настройки (код BFS-…). Пароль супер-админа на кнопке «Администратор» открывает свою роль: это тот же
        владелец, роль соответствует паролю, а не кнопке."""
        with self.lock:
            pw = dict(self.data["passwords"])

        def matches(slot):
            rec = pw.get(slot)
            return bool(rec) and verify_password(password, rec)

        order = {"dev_admin": ("dev_admin",), "super_admin": ("super_admin",), "admin": ("super_admin", "admin"), "user": ("user",)}.get(
            role, ("super_admin", "dev_admin", "admin", "user"))
        for r in order:
            if matches(r):
                return r
        return None

    # ---- bans ------------------------------------------------------------
    # Бан супер-админа: участник теряет доступ к API хаба, но пароль роли не
    # меняется — это мера модерации, а не смена учётных данных.
    @staticmethod
    def _ban_ip_ok(ip):
        """Адрес устройства, по которому можно банить: не loopback/пустой (иначе бан закрыл бы хаб с этой машины)."""
        ip = str(ip or "").strip()
        return bool(ip) and not (ip.startswith("127.") or ip in ("::1", "localhost") or ip.startswith("::ffff:127."))

    def ban(self, client_id, name="", reason="", by="super_admin", ips=()):
        """Бан по идентификатору клиента и по адресам его устройства (B20): client_id выбирает сам браузер,
        и смена идентификатора с повторным входом по общему паролю user обходила бан. Адрес в тейлнете
        закреплён за устройством; адреса берутся из сессий участника и из ips (реестр клиентов хаба)."""
        cid = str(client_id or "").strip()
        if not cid:
            return None
        rec = {"id": cid, "name": str(name or "")[:80], "reason": str(reason or "")[:200],
               "by": by, "at": now_iso()}
        with self.lock:
            found = {str(x) for x in ips if self._ban_ip_ok(x)}
            found |= {sess.get("ip") for sess in self.data["sessions"].values()
                      if sess.get("client_id") == cid and sess.get("role") not in ("super_admin", "dev_admin") and self._ban_ip_ok(sess.get("ip"))}
            found |= {ip for ip, rec in (self.data.get("ip_clients") or {}).items() if cid in (rec.get("cids") or ())}   # переживает выход и перезапуск
            rec["ips"] = sorted(found)[:16]
            self.data["bans"][cid] = rec
            # активные сессии забаненного участника закрываются немедленно
            for t, sess in list(self.data["sessions"].items()):
                if sess.get("client_id") == cid and sess.get("role") not in ("super_admin", "dev_admin"):
                    del self.data["sessions"][t]
        self.save()
        return rec

    def unban(self, client_id):
        with self.lock:
            existed = self.data["bans"].pop(str(client_id or ""), None) is not None
        if existed:
            self.save()
        return existed

    def is_banned(self, client_id, ip=None):
        cid = str(client_id or "")
        with self.lock:
            if cid and cid in self.data["bans"]:
                return True
            if ip and self._ban_ip_ok(ip):
                return any(ip in (b.get("ips") or ()) for b in self.data["bans"].values())
            return False

    def ips_of(self, client_id):
        """Адреса устройства, с которых входил участник (по памяти банов ip_clients)."""
        cid = str(client_id or "")
        with self.lock:
            return sorted(ip for ip, rec in (self.data.get("ip_clients") or {}).items() if cid and cid in (rec.get("cids") or ()))

    def bans(self):
        with self.lock:
            return sorted(self.data["bans"].values(), key=lambda b: b.get("at", ""), reverse=True)

    # ---- agent secret ----------------------------------------------------
    def agent_secret(self):
        with self.lock:
            return self.data.get("agent_secret") or ""

    def rotate_agent_secret(self):
        sec = new_token(24)
        with self.lock:
            self.data["agent_secret"] = sec
        self.save()
        return sec

    def ensure_agent_secret(self):
        return self.agent_secret() or self.rotate_agent_secret()

    # ---- ключ синапса (ADR «Синапс» §3.1): им прокси /lab/ подписывает личность вошедшего для площадки NeuroLaB.
    # Отдельный от секрета кластера: утечка ключа площадки не даёт права подписывать команды узлам.
    def synapse_key(self):
        with self.lock:
            return self.data.get("synapse_key") or ""

    def rotate_synapse_key(self):
        key = new_token(32)
        with self.lock:
            self.data["synapse_key"] = key
        self.save()
        return key

    def ensure_synapse_key(self):
        return self.synapse_key() or self.rotate_synapse_key()

    # ---- одноразовые ключи установки агента -------------------------------
    # Установщик содержит секрет кластера в открытом виде, поэтому отдавать его
    # всем подряд нельзя. Админ выпускает короткоживущий ключ, вводит команду на
    # новом узле — ключ гасится после использования или по истечении срока.
    def new_install_token(self, minutes=30, uses=1, note="", ip=""):
        tok = new_token(18)
        with self.lock:
            self.data.setdefault("install_tokens", {})[tok] = {
                "created": now_iso(), "expires": time.time() + minutes * 60,
                "uses_left": max(1, int(uses)), "note": str(note)[:80], "by_ip": ip, "used_by": []}
        self.save()
        return tok

    def install_token_valid(self, tok):
        """Действует ли ключ установки — без списания использования (скачивание /node_agent.py по ключу, H7)."""
        if not tok:
            return False
        with self.lock:
            rec = self.data.setdefault("install_tokens", {}).get(tok)
            return bool(rec) and rec.get("expires", 0) >= time.time() and int(rec.get("uses_left", 1)) > 0

    def use_install_token(self, tok, ip=""):
        """-> (ok, причина отказа). Списывает одно использование."""
        if not tok:
            return False, "ключ установки не указан"
        with self.lock:
            rec = self.data.setdefault("install_tokens", {}).get(tok)
            if not rec:
                return False, "ключ установки неизвестен или уже использован"
            if rec.get("expires", 0) < time.time():
                del self.data["install_tokens"][tok]
                dirty = True
            else:
                rec["uses_left"] = int(rec.get("uses_left", 1)) - 1
                rec.setdefault("used_by", []).append({"ip": ip, "ts": now_iso()})
                if rec["uses_left"] <= 0:
                    del self.data["install_tokens"][tok]
                dirty = False
        self.save()
        return (False, "срок действия ключа установки истёк") if dirty else (True, "")

    # ---- парные коды (регистрация узла из приложения) ---------------------
    # Код XXXX-XXXX без похожих символов, 10 минут, одно использование. Обмен:
    # код -> секрет кластера. Выдаёт администратор из «🔗 Подключение».
    PAIR_ALPHABET = "ABCDEFGHJKLMNPQRSTUVWXYZ23456789"

    def new_pair_code(self, minutes=10, note="", ip=""):
        raw = "".join(secrets.choice(self.PAIR_ALPHABET) for _ in range(8))
        code = raw[:4] + "-" + raw[4:]
        with self.lock:
            codes = self.data.setdefault("pair_codes", {})
            for c in [c for c, r in codes.items() if r.get("expires", 0) < time.time()]:
                del codes[c]
            codes[code] = {"created": now_iso(), "expires": time.time() + minutes * 60, "note": str(note)[:80], "by_ip": ip}
        self.save()
        return code

    @staticmethod
    def _pair_norm(code):
        code = (code or "").strip().upper().replace(" ", "")
        return code[:4] + "-" + code[4:] if len(code) == 8 else code

    def use_pair_code(self, code, ip=""):
        """-> (ok, причина). Код гасится при первом использовании."""
        code = self._pair_norm(code)
        with self.lock:
            codes = self.data.setdefault("pair_codes", {})
            rec = codes.pop(code, None)
        if rec is not None:
            self.save()
        if not rec:
            return False, "парный код неизвестен или уже использован"
        if rec.get("expires", 0) < time.time():
            return False, "срок действия парного кода истёк"
        return True, ""

    def pair_codes(self):
        now = time.time()
        with self.lock:
            codes = self.data.setdefault("pair_codes", {})
            for c in [c for c, r in codes.items() if r.get("expires", 0) < now]:
                del codes[c]
            return [{"code": c, "note": r.get("note", ""), "created": r["created"], "expires_in_min": max(0, round((r["expires"] - now) / 60))}
                    for c, r in sorted(codes.items(), key=lambda kv: kv[1]["created"], reverse=True)]

    def install_tokens(self):
        now = time.time()
        with self.lock:
            toks = self.data.setdefault("install_tokens", {})
            for t in [t for t, r in toks.items() if r.get("expires", 0) < now]:
                del toks[t]
            return [{"id": t[:6], "token": t, "note": r.get("note", ""), "created": r["created"],
                     "uses_left": r.get("uses_left", 1), "by_ip": r.get("by_ip", ""),
                     "expires_in_min": max(0, round((r["expires"] - now) / 60))}
                    for t, r in sorted(toks.items(), key=lambda kv: kv[1]["created"], reverse=True)]

    def revoke_install_token(self, tok):
        with self.lock:
            gone = self.data.setdefault("install_tokens", {}).pop(tok, None) is not None
        if gone:
            self.save()
        return gone

    # ---- brute force -----------------------------------------------------
    # Lockout на диске (data/lockout.json, ADR L6): перезапуск хаба больше не обнуляет счётчики перебора.
    # Счётчики раздельные (LOCK_KINDS): перебор кодов узлов не запирает вход владельца и наоборот.
    def _load_lockout(self):
        try:
            raw = json.loads(self.lockout_path.read_text(encoding="utf-8-sig"))
        except (OSError, ValueError):
            return
        now = time.time()
        with self.lock:
            for kind in LOCK_KINDS:
                recs = raw.get(kind) if isinstance(raw, dict) else None
                for ip, rec in (recs.items() if isinstance(recs, dict) else ()):
                    try:
                        if float(rec.get("until") or 0) > now or int(rec.get("n") or 0) > 0:
                            self.fails[kind][str(ip)[:64]] = {"n": int(rec.get("n") or 0), "until": float(rec.get("until") or 0),
                                                              "at": float(rec.get("at") or now)}
                    except (AttributeError, TypeError, ValueError):
                        continue

    def _save_lockout(self):
        now = time.time()
        with self.lock:
            for kind in LOCK_KINDS:           # просроченные баны и счётчики старше суток — не храним
                for ip in [ip for ip, r in self.fails[kind].items() if r.get("until", 0) <= now and now - r.get("at", now) > 86400]:
                    del self.fails[kind][ip]
            payload = json.dumps(self.fails, ensure_ascii=False, indent=1)
            try:
                tmp = self.lockout_path.with_suffix(".tmp")
                tmp.write_text(payload, encoding="utf-8", errors="replace")
                os.replace(tmp, self.lockout_path)
            except OSError:
                pass

    def locked_for(self, ip, max_fails, minutes, kind="login"):
        """Сколько секунд ещё действует блокировка адреса по счётчику kind (0 — не заблокирован)."""
        with self.lock:
            rec = self.fails.setdefault(kind, {}).get(ip)
            if not rec:
                return 0
            if rec.get("until", 0) > time.time():
                return int(rec["until"] - time.time())
            return 0

    def note_fail(self, ip, max_fails, minutes, kind="login"):
        with self.lock:
            rec = self.fails.setdefault(kind, {}).setdefault(ip, {"n": 0, "until": 0})
            rec["n"] = int(rec.get("n", 0)) + 1
            rec["at"] = time.time()
            locked = rec["n"] >= max_fails
            if locked:
                rec["until"] = time.time() + minutes * 60
                rec["n"] = 0
        self._save_lockout()
        return locked

    def note_success(self, ip, kind="login"):
        with self.lock:
            gone = self.fails.setdefault(kind, {}).pop(ip, None) is not None
        if gone:
            self._save_lockout()

    # ---- sessions --------------------------------------------------------
    # Для бана (B20): «адрес устройства → client_id, входившие с него». Ключ — адрес: его не подделать и не
    # наплодить (адрес тейлнета выдаёт Tailscale), а client_id плодит кто угодно. Поэтому записи не вытесняются:
    # ранние client_id адреса хранятся навсегда, сверх IP_CIDS_MAX новые просто не записываются (overflow) —
    # адрес уже известен, бан любого из записанных закроет его целиком. Число адресов ограничено самой сетью.
    IP_CIDS_MAX = 200
    IP_MAX = 2000
    SESSIONS_PER_ORIGIN = 64

    def _evict_sessions(self, role, ip):
        """Место под новую сессию пары «роль, адрес»: давно не работавшие уходят. Вход не отзывает прежние сессии, а файл переписывается целиком на каждое сохранение,
        поэтому без предела повторные входы растили его до истечения сроков. Адреса выдаёт сеть, а ролей четыре, поэтому предел на пару держит и общее число. -> вытесненные записи."""
        same = [key for key, s in self.data["sessions"].items() if s.get("role") == role and s.get("ip") == ip]
        same.sort(key=lambda key: float(self.data["sessions"][key].get("last_ts") or 0))
        gone = {}
        for key in same[:max(0, len(same) - self.SESSIONS_PER_ORIGIN + 1)]:
            gone[key] = self.data["sessions"].pop(key)
            self._touched.pop(key, None)
        return gone

    def create_session(self, role, ip, name="", ua="", hours=72, client_id=""):
        token = new_token()
        churn = ""
        with self.lock:
            evicted = self._evict_sessions(role, ip)
            known = copy.deepcopy(self.data.get("ip_clients", {}).get(ip))
            cid = str(client_id or "")[:80]
            if cid and role not in ("super_admin", "dev_admin") and self._ban_ip_ok(ip):
                byip = self.data.setdefault("ip_clients", {})
                rec = byip.get(ip)
                if rec is None and len(byip) < self.IP_MAX:
                    rec = byip[ip] = {"cids": []}
                if rec is not None:
                    if cid not in rec["cids"]:
                        if len(rec["cids"]) < self.IP_CIDS_MAX:
                            rec["cids"].append(cid)
                        elif not rec.get("overflow"):
                            rec["overflow"] = True          # признак злоупотребления: client_id плодят с одного устройства
                            churn = ip
                    rec["at"] = now_iso()
            now = time.time()
            # на диске — только sha256(токен) (ADR L6/L8); csrf — для запросов с одной cookie (X-BF-CSRF)
            self.data["sessions"][token_hash(token)] = {"role": role, "ip": ip, "name": clip_name(name), "ua": ua[:180],
                                                        "client_id": str(client_id or "")[:80],
                                                        "created": now_iso(), "last": now_iso(), "created_ts": now, "last_ts": now,
                                                        "expires": now + hours * 3600, "csrf": new_token(18)}
            self._touched[token_hash(token)] = now
        try:
            self.save()
        except Exception:
            with self.lock:              # сессии нет на диске; оставшись в памяти, она ломала бы каждое следующее сохранение
                self.data["sessions"].pop(token_hash(token), None)
                self._touched.pop(token_hash(token), None)
                self.data["sessions"].update(evicted)
                self._touched.update(dict.fromkeys(evicted, time.time()))
                if known is None:
                    self.data.get("ip_clients", {}).pop(ip, None)
                elif ip in self.data.get("ip_clients", {}):
                    self.data["ip_clients"][ip] = known
            raise
        if churn:
            self.audit("client_id_churn", churn, f"больше {self.IP_CIDS_MAX} client_id с одного адреса — новых не запоминаем; бан — по адресу")
        return token

    def _dead(self, sess, now):
        """Сессия истекла: абсолютный срок (expires при входе и session_max_h сейчас) или простой дольше session_idle_h."""
        idle_s, max_s = self.limits()
        return (sess.get("expires", 0) < now or float(sess.get("created_ts") or 0) + max_s < now
                or float(sess.get("last_ts") or 0) + idle_s < now)

    def session(self, token, touch=True):
        """-> запись сессии (копия, с полями token и key=sha256) | None. touch — отметка активности для простоя;
        на диск она пишется не чаще раза в 10 минут (каждый запрос — лишняя запись secrets.json и icacls)."""
        if not token:
            return None
        key = token_hash(token)
        flush = False
        with self.lock:
            sess = self.data["sessions"].get(key)
            if not sess:
                return None
            now = time.time()
            if self._dead(sess, now):
                del self.data["sessions"][key]
                flush = True
                sess = None
            elif touch:
                sess["last"], sess["last_ts"] = now_iso(), now
                flush = now - self._touched.get(key, 0) > 600
                if flush:
                    self._touched[key] = now
            out = dict(sess, token=token, key=key) if sess else None
        if flush:
            self.save()
        return out

    def csrf_ok(self, token, value):
        """X-BF-CSRF совпадает с CSRF-токеном сессии (запрос, пришедший только с cookie)."""
        with self.lock:
            sess = self.data["sessions"].get(token_hash(token)) if token else None
            want = (sess or {}).get("csrf") or ""
        return bool(want and value) and hmac.compare_digest(want, str(value))

    # ---- повторный пароль (step-up, ADR Bastion L7) ----------------------
    # Опасные действия человека (shell, GUI, выпуск кодов, ключей и удостоверений) требуют
    # недавнего повторного ввода пароля супер-админа. Отметка живёт в самой сессии: украденный
    # токен без пароля опасного не исполнит, а выход/отзыв сессии гасит и отметку.
    def set_stepup(self, token, seconds=300):
        with self.lock:
            sess = self.data["sessions"].get(token_hash(token)) if token else None
            if not sess or self._dead(sess, time.time()):
                return False
            sess["stepup_until"] = time.time() + max(1, int(seconds))
        self.save()
        return True

    def stepup_ok(self, token):
        """Действует ли повторный пароль у сессии с этим токеном."""
        if not token:
            return False
        with self.lock:
            sess = self.data["sessions"].get(token_hash(token))
            now = time.time()
            return bool(sess) and not self._dead(sess, now) and float(sess.get("stepup_until") or 0) > now

    def revoke(self, token):
        return self.revoke_key(token_hash(token)) if token else False

    def revoke_key(self, key):
        """Отзыв по ключу sha256 (список сессий «Безопасности» токенов не знает)."""
        with self.lock:
            existed = self.data["sessions"].pop(str(key or ""), None) is not None
            self._touched.pop(str(key or ""), None)
        if existed:
            self.save()
        return existed

    def revoke_all(self, keep_token=None):
        with self.lock:
            kk = token_hash(keep_token) if keep_token else ""
            keep = self.data["sessions"].get(kk) if kk else None
            self.data["sessions"] = {kk: keep} if keep else {}
        self.save()

    def sessions(self):
        """Активные сессии: id — первые 8 знаков sha256, key — весь sha256 (для отзыва). Самих токенов хаб не хранит."""
        with self.lock:
            now = time.time()
            stale = [t for t, s in self.data["sessions"].items() if self._dead(s, now)]
            for t in stale:
                del self.data["sessions"][t]
            _, max_s = self.limits()
            return [{"id": t[:8], "key": t, "role": s["role"], "ip": s["ip"], "name": s.get("name", ""),
                     "ua": s.get("ua", ""), "created": s["created"], "last": s["last"],
                     "expires_in_h": round((min(s["expires"], float(s.get("created_ts") or now) + max_s) - now) / 3600, 1)}
                    for t, s in sorted(self.data["sessions"].items(), key=lambda kv: kv[1]["last"], reverse=True)]

    def purge_sessions(self):
        with self.lock:
            self.data["sessions"] = {}
        self.save()
