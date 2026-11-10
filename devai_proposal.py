"""Пакет предложения B -> D -> A для песочницы Dev AI (B32, docs/ADR_DEVAI.md §7).

Поток:
1. A -> B: хаб регистрирует запуск (`new_run`) — одноразовая пара Ed25519; закрытый ключ
   кладётся рядом со снапшотом вводных (в ISO — B31), открытый — в реестр запусков хаба
   вместе с SHA-256 архива вводных. Ключ ничего в A не открывает.
2. B: `build` пишет в выходной диск `devai-proposal-<run>.tar`: MANIFEST.json, MANIFEST.sig
   (подпись манифеста ключом запуска), proposal.diff (патч атласа), по желанию report.aml
   (AML-кадр) и report.md (краткая проза).
3. B -> D -> A: D сам переносит файл и загружает его в хаб (super_admin). Хаб пакеты не
   забирает. `verify` проверяет состав, подпись открытым ключом запуска, хэши файлов,
   привязку к хэшу вводных и однократность запуска; патч разбирается строго.
4. `AtlasVersions`: патч накладывается на копию — отдельная версия атласа в data/; перенос в
   рабочее дерево (`promote`) — отдельное решение D, с резервной копией затронутых файлов и
   откатом (`rollback`). Любое расхождение хэшей — отказ, ничего не меняется.

Патч — только текстовые правки файлов под `atlas/`: без переименований, режимов, симлинков и
бинарных частей; каждая часть должна лечь точно (без смещений и «fuzz»).

Только stdlib (ядро переносимо на узлы): Ed25519 — эталонная реализация RFC 8032 §6.
Подписывает B (одноразовый ключ), хаб только проверяет — постоянного времени не требуется.
"""
import hashlib
import io
import json
import os
import re
import secrets as _secrets
import stat
import tarfile
import time
from datetime import datetime, timezone
from pathlib import Path

FORMAT = "blackfox-devai-proposal/1"
MAX_PACKAGE = 8 * 1024 * 1024
MAX_FILE = {"MANIFEST.json": 256 * 1024, "MANIFEST.sig": 256, "proposal.diff": 6 * 1024 * 1024,
            "report.aml": 512 * 1024, "report.md": 512 * 1024}
REQUIRED = ("MANIFEST.json", "MANIFEST.sig", "proposal.diff")
ALLOWED_PREFIXES = ("atlas/",)
RUN_RE = re.compile(r"^r[0-9]{14}-[0-9a-f]{8}$")


class ProposalError(Exception):
    """Пакет отклонён: проверка не пройдена, ничего не применено."""


# --- Ed25519 (RFC 8032 §6) ------------------------------------------------------

_P = 2 ** 255 - 19
_L = 2 ** 252 + 27742317777372353535851937790883648493


def _inv(x):
    return pow(x, _P - 2, _P)


_D = -121665 * _inv(121666) % _P
_SQRT_M1 = pow(2, (_P - 1) // 4, _P)


def _recover_x(y, sign):
    if y >= _P:
        return None
    x2 = (y * y - 1) * _inv(_D * y * y + 1)
    if x2 == 0:
        return None if sign else 0
    x = pow(x2, (_P + 3) // 8, _P)
    if (x * x - x2) % _P:
        x = x * _SQRT_M1 % _P
    if (x * x - x2) % _P:
        return None
    if (x & 1) != sign:
        x = _P - x
    return x


_GY = 4 * _inv(5) % _P
_GX = _recover_x(_GY, 0)
_G = (_GX, _GY, 1, _GX * _GY % _P)


def _add(p, q):
    a = (p[1] - p[0]) * (q[1] - q[0]) % _P
    b = (p[1] + p[0]) * (q[1] + q[0]) % _P
    c = 2 * p[3] * q[3] * _D % _P
    d = 2 * p[2] * q[2] % _P
    e, f, g, h = b - a, d - c, d + c, b + a
    return e * f % _P, g * h % _P, f * g % _P, e * h % _P


def _mul(s, p):
    q = (0, 1, 1, 0)
    while s > 0:
        if s & 1:
            q = _add(q, p)
        p = _add(p, p)
        s >>= 1
    return q


def _equal(p, q):
    return (p[0] * q[2] - q[0] * p[2]) % _P == 0 and (p[1] * q[2] - q[1] * p[2]) % _P == 0


def _compress(p):
    zi = _inv(p[2])
    x, y = p[0] * zi % _P, p[1] * zi % _P
    return int.to_bytes(y | ((x & 1) << 255), 32, "little")


def _decompress(s):
    if len(s) != 32:
        return None
    y = int.from_bytes(s, "little")
    sign = y >> 255
    y &= (1 << 255) - 1
    x = _recover_x(y, sign)
    return None if x is None else (x, y, 1, x * y % _P)


def _h(*parts):
    return int.from_bytes(hashlib.sha512(b"".join(parts)).digest(), "little")


def _expand(seed):
    if len(seed) != 32:
        raise ValueError("ключ Ed25519 — 32 байта")
    h = hashlib.sha512(seed).digest()
    a = int.from_bytes(h[:32], "little")
    a &= (1 << 254) - 8
    a |= 1 << 254
    return a, h[32:]


def ed25519_public(seed):
    return _compress(_mul(_expand(seed)[0], _G))


def ed25519_sign(seed, msg):
    a, prefix = _expand(seed)
    pub = _compress(_mul(a, _G))
    r = _h(prefix, msg) % _L
    rs = _compress(_mul(r, _G))
    s = (r + _h(rs, pub, msg) % _L * a) % _L
    return rs + int.to_bytes(s, 32, "little")


def ed25519_verify(pub, msg, sig):
    if len(pub) != 32 or len(sig) != 64:
        return False
    a = _decompress(pub)
    r = _decompress(sig[:32])
    if a is None or r is None:
        return False
    s = int.from_bytes(sig[32:], "little")
    if s >= _L:
        return False
    k = _h(sig[:32], pub, msg) % _L
    return _equal(_mul(s, _G), _add(r, _mul(k, a)))


# --- реестр запусков (сторона A) ------------------------------------------------

def _now_iso(now=None):
    return datetime.fromtimestamp(now or time.time(), timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")


def _read_json(path, default):
    try:
        return json.loads(Path(path).read_text(encoding="utf-8"))
    except (OSError, ValueError):
        return default


def _write_json(path, obj):
    path = Path(path)
    path.parent.mkdir(parents=True, exist_ok=True)
    tmp = path.with_name(path.name + ".tmp")
    tmp.write_text(json.dumps(obj, ensure_ascii=False, indent=2, sort_keys=True) + "\n", encoding="utf-8", errors="replace")
    tmp.replace(path)


def new_run(registry_path, key_dir, inputs_sha256, *, template="", who="", now=None):
    """Регистрирует запуск B: пара Ed25519, открытый ключ и хэш вводных — в реестр A, закрытый —
    в key_dir/<run>.key (кладётся в ISO вводных, B31). -> {run, public_key, inputs_sha256, key_file}."""
    if not re.fullmatch(r"[0-9a-f]{64}", inputs_sha256 or ""):
        raise ProposalError("нужен SHA-256 архива вводных")
    now = now or time.time()
    run = "r" + datetime.fromtimestamp(now, timezone.utc).strftime("%Y%m%d%H%M%S") + "-" + _secrets.token_hex(4)
    seed = _secrets.token_bytes(32)
    pub = ed25519_public(seed).hex()
    reg = _read_json(registry_path, {"runs": {}})
    reg.setdefault("runs", {})[run] = {"public_key": pub, "inputs_sha256": inputs_sha256, "template": str(template)[:80],
                                       "who": str(who)[:80], "created_at": _now_iso(now), "proposal": ""}
    key_dir = Path(key_dir)
    key_dir.mkdir(parents=True, exist_ok=True)
    key_file = key_dir / f"{run}.key"
    tpl = reg["runs"][run]["template"]
    key_file.write_text(json.dumps({"format": FORMAT, "run": run, "inputs_sha256": inputs_sha256, "template": tpl,
                                    "seed": seed.hex()}) + "\n", encoding="ascii")
    _write_json(registry_path, reg)
    return {"run": run, "public_key": pub, "inputs_sha256": inputs_sha256, "template": tpl, "key_file": key_file.name}


def mark_imported(registry_path, run, proposal_id):
    reg = _read_json(registry_path, {"runs": {}})
    reg["runs"][run]["proposal"] = proposal_id
    _write_json(registry_path, reg)


# --- сборка пакета (сторона B) ---------------------------------------------------

def _canon(obj):
    return (json.dumps(obj, ensure_ascii=False, indent=2, sort_keys=True) + "\n").encode("utf-8")


def build(out_dir, *, key, diff, summary, aml="", report="", limits=None, usage=None, now=None):
    """Собирает подписанный пакет предложения в out_dir.

    key: содержимое <run>.key из вводных (dict или JSON-строка) — run, inputs_sha256, seed.
    diff: унифицированный патч атласа (git diff), summary: описание изменения для D,
    aml: AML-кадр отчёта, report: краткая проза, limits/usage: лимиты шаблона и расход (вызовы Sky и т.п.).
    -> {"file", "sha256", "manifest"}.
    """
    key = json.loads(key) if isinstance(key, (str, bytes)) else key
    seed = bytes.fromhex(key["seed"])
    blobs = {"proposal.diff": diff.encode("utf-8")}
    if aml:
        blobs["report.aml"] = aml.encode("utf-8")
    if report:
        blobs["report.md"] = report.encode("utf-8")
    parse_diff(diff)                                    # B не выпускает пакет, который A всё равно отклонит
    now = now or time.time()
    manifest = {"format": FORMAT, "run": key["run"], "inputs_sha256": key["inputs_sha256"],
                "template": str(key.get("template") or ""), "created_at": _now_iso(now), "summary": str(summary),
                "limits": limits or {}, "usage": usage or {},
                "files": {n: {"sha256": hashlib.sha256(b).hexdigest(), "bytes": len(b)} for n, b in sorted(blobs.items())}}
    blobs["MANIFEST.json"] = _canon(manifest)
    blobs["MANIFEST.sig"] = (ed25519_sign(seed, blobs["MANIFEST.json"]).hex() + "\n").encode("ascii")
    buf = io.BytesIO()
    with tarfile.open(fileobj=buf, mode="w", format=tarfile.PAX_FORMAT) as tar:
        for name in ["MANIFEST.json", "MANIFEST.sig"] + sorted(n for n in blobs if not n.startswith("MANIFEST")):
            ti = tarfile.TarInfo(name)
            ti.size, ti.mtime, ti.mode = len(blobs[name]), int(now), 0o444
            tar.addfile(ti, io.BytesIO(blobs[name]))
    data = buf.getvalue()
    out_dir = Path(out_dir)
    out_dir.mkdir(parents=True, exist_ok=True)
    path = out_dir / f"devai-proposal-{key['run']}.tar"
    path.write_bytes(data)
    return {"file": path.name, "sha256": hashlib.sha256(data).hexdigest(), "manifest": manifest}


# --- проверка пакета (сторона A) -------------------------------------------------

def read_package(data):
    if len(data) > MAX_PACKAGE:
        raise ProposalError(f"пакет больше {MAX_PACKAGE // (1024 * 1024)} МиБ")
    try:
        tar = tarfile.open(fileobj=io.BytesIO(data), mode="r:")
        members = tar.getmembers()
    except (tarfile.TarError, EOFError) as e:
        raise ProposalError(f"не tar-архив: {e}")
    blobs = {}
    for m in members:
        if not m.isfile():
            raise ProposalError(f"в пакете не файл: {m.name}")
        if m.name not in MAX_FILE:
            raise ProposalError(f"лишний файл в пакете: {m.name[:80]}")
        if m.name in blobs:
            raise ProposalError(f"файл повторяется: {m.name}")
        if m.size > MAX_FILE[m.name]:
            raise ProposalError(f"{m.name} слишком большой")
        blobs[m.name] = tar.extractfile(m).read()
    for name in REQUIRED:
        if name not in blobs:
            raise ProposalError(f"нет {name}")
    return blobs


def verify(data, registry_path):
    """Проверяет пакет (байты) по реестру запусков A.

    -> {"manifest", "sha256", "diff", "aml", "report", "patches"}; ProposalError при любом расхождении.
    """
    blobs = read_package(data)
    try:
        manifest = json.loads(blobs["MANIFEST.json"].decode("utf-8"))
    except ValueError:
        raise ProposalError("MANIFEST.json не JSON")
    if not isinstance(manifest, dict) or manifest.get("format") != FORMAT:
        raise ProposalError("неизвестный формат пакета")
    run = manifest.get("run")
    if not isinstance(run, str) or not RUN_RE.match(run):
        raise ProposalError("неверный идентификатор запуска")
    rec = (_read_json(registry_path, {}).get("runs") or {}).get(run)
    if not rec:
        raise ProposalError("запуск не зарегистрирован в этом хабе")
    try:
        sig = bytes.fromhex(blobs["MANIFEST.sig"].decode("ascii").strip())
    except ValueError:
        raise ProposalError("подпись не hex")
    if not ed25519_verify(bytes.fromhex(rec["public_key"]), blobs["MANIFEST.json"], sig):
        raise ProposalError("подпись манифеста неверна")
    if manifest.get("inputs_sha256") != rec["inputs_sha256"]:
        raise ProposalError("пакет не относится к вводным этого запуска")
    if manifest.get("template") != rec.get("template", ""):
        raise ProposalError("шаблон пакета не совпадает с шаблоном запуска")
    if rec.get("proposal"):
        raise ProposalError(f"предложение этого запуска уже импортировано ({rec['proposal']})")
    files = manifest.get("files")
    payload = {n: b for n, b in blobs.items() if not n.startswith("MANIFEST")}
    if not isinstance(files, dict) or set(files) != set(payload):
        raise ProposalError("состав пакета не совпадает с манифестом")
    for n, b in payload.items():
        if not isinstance(files[n], dict) or hashlib.sha256(b).hexdigest() != files[n].get("sha256"):
            raise ProposalError(f"хэш {n} не совпадает")
    try:
        text = {n: b.decode("utf-8") for n, b in payload.items()}
    except UnicodeDecodeError:
        raise ProposalError("файлы пакета — не UTF-8")
    return {"manifest": manifest, "sha256": hashlib.sha256(data).hexdigest(), "diff": text["proposal.diff"],
            "aml": text.get("report.aml", ""), "report": text.get("report.md", ""),
            "patches": parse_diff(text["proposal.diff"])}


# --- строгий разбор и наложение патча -------------------------------------------

_HUNK = re.compile(r"^@@ -(\d+)(?:,(\d+))? \+(\d+)(?:,(\d+))? @@")
_FORBIDDEN_HDR = ("old mode", "new mode", "new file mode", "deleted file mode", "rename ", "copy ", "similarity",
                  "dissimilarity", "GIT binary patch", "Binary files")


def _clean_path(raw):
    p = raw.split("\t")[0].strip()
    if p == "/dev/null":
        return None
    if p.startswith(("a/", "b/")):
        p = p[2:]
    parts = p.split("/")
    if (not p or "\\" in p or ":" in p or p.startswith("/") or any(s in ("", ".", "..") for s in parts)
            or any(s.lower() == ".git" for s in parts) or any(ord(c) < 32 for c in p)):
        raise ProposalError(f"недопустимый путь в патче: {p[:120]!r}")
    if not p.startswith(ALLOWED_PREFIXES):
        raise ProposalError(f"патч вне атласа: {p[:120]}")
    return p


def parse_diff(text):
    """Унифицированный патч -> [{"path", "op": modify|create|delete, "hunks": [(old_start, old, new)]}].
    old/new — списки строк С окончаниями (последняя без \\n, если в патче «\\ No newline»)."""
    lines = text.split("\n")
    if lines and lines[-1] == "":
        lines.pop()
    patches, cur, i = [], None, 0
    while i < len(lines):
        ln = lines[i]
        if ln.startswith("diff --git ") or ln.startswith("index "):
            i += 1
            continue
        if ln in ("new file mode 100644", "deleted file mode 100644"):
            i += 1
            continue
        if ln.startswith(_FORBIDDEN_HDR):
            raise ProposalError(f"в патче недопустимо: {ln[:60]}")
        if ln.startswith("--- "):
            if i + 1 >= len(lines) or not lines[i + 1].startswith("+++ "):
                raise ProposalError("за '---' нет '+++'")
            old, new = _clean_path(ln[4:]), _clean_path(lines[i + 1][4:])
            if old is None and new is None:
                raise ProposalError("пустой заголовок файла")
            if old is not None and new is not None and old != new:
                raise ProposalError("переименования в патче недопустимы")
            path = new or old
            if any(p["path"] == path for p in patches):
                raise ProposalError(f"файл дважды в патче: {path}")
            cur = {"path": path, "op": "create" if old is None else "delete" if new is None else "modify", "hunks": []}
            patches.append(cur)
            i += 2
            continue
        m = _HUNK.match(ln)
        if m:
            if cur is None:
                raise ProposalError("часть патча без заголовка файла")
            ostart, olen = int(m.group(1)), int(m.group(2) if m.group(2) is not None else 1)
            nlen = int(m.group(4) if m.group(4) is not None else 1)
            old, new, o, n = [], [], 0, 0
            i += 1
            last = None
            while o < olen or n < nlen or (i < len(lines) and lines[i].startswith("\\ ")):
                if i >= len(lines):
                    raise ProposalError(f"патч обрывается: {cur['path']}")
                body = lines[i]
                tag, content = body[:1], body[1:] + "\n"
                if tag == "\\":
                    if last is None:
                        raise ProposalError("'\\ No newline' не на месте")
                    for side in last:
                        side[-1] = side[-1][:-1]
                    last = None
                elif tag == " " and o < olen and n < nlen:
                    old.append(content), new.append(content)
                    o, n, last = o + 1, n + 1, (old, new)
                elif tag == "-" and o < olen:
                    old.append(content)
                    o, last = o + 1, (old,)
                elif tag == "+" and n < nlen:
                    new.append(content)
                    n, last = n + 1, (new,)
                else:
                    raise ProposalError(f"битая часть патча: {cur['path']}")
                i += 1
            if cur["hunks"] and ostart < cur["hunks"][-1][0] + len(cur["hunks"][-1][1]):
                raise ProposalError(f"части патча не по порядку: {cur['path']}")
            cur["hunks"].append((ostart, old, new))
            continue
        raise ProposalError(f"непонятная строка патча: {ln[:60]!r}")
    if not patches:
        raise ProposalError("патч пуст")
    for p in patches:
        if not p["hunks"]:
            raise ProposalError(f"нет изменений для {p['path']}")
    return patches


def _split(text):
    parts = text.split("\n")
    return [s + "\n" for s in parts[:-1]] + ([parts[-1]] if parts[-1] else [])


_REPARSE_POINT = 0x400                                  # FILE_ATTRIBUTE_REPARSE_POINT: junction, симлинк, точка монтирования


def _is_link(p):
    try:
        st = os.lstat(p)
    except FileNotFoundError:
        return False
    return stat.S_ISLNK(st.st_mode) or bool(getattr(st, "st_file_attributes", 0) & _REPARSE_POINT)


def safe_target(root, rel):
    """root/rel, если ни один компонент пути (каталоги и сам файл) не симлинк, junction или иная точка
    повторного разбора и реальный путь остаётся внутри root; иначе ProposalError."""
    root = Path(root)
    cur = root
    for part in rel.split("/"):
        cur = cur / part
        if _is_link(cur):
            raise ProposalError(f"ссылка или junction на пути: {rel}")
    real_root = os.path.realpath(root)
    if os.path.commonpath([real_root, os.path.realpath(cur)]) != real_root:
        raise ProposalError(f"путь выходит за рабочее дерево: {rel}")
    if cur.exists() and not cur.is_file():
        raise ProposalError(f"не обычный файл: {rel}")
    return cur


def apply_patch(root, patches):
    """Накладывает патч на файлы под root, ничего не записывая.
    -> [{"path", "op", "before": bytes|None, "after": bytes|None}]; ProposalError, если часть не ложится точно."""
    root = Path(root)
    out = []
    for p in patches:
        f = safe_target(root, p["path"])
        before = f.read_bytes() if f.exists() else None
        if p["op"] == "create":
            if before is not None:
                raise ProposalError(f"файл уже существует: {p['path']}")
            lines = []
        else:
            if before is None:
                raise ProposalError(f"нет файла: {p['path']}")
            try:
                lines = _split(before.decode("utf-8"))
            except UnicodeDecodeError:
                raise ProposalError(f"не текст UTF-8: {p['path']}")
        delta = 0
        for ostart, old, new in p["hunks"]:
            pos = (ostart if not old else ostart - 1) + delta
            if pos < 0 or pos > len(lines) or lines[pos:pos + len(old)] != old:
                raise ProposalError(f"часть патча не ложится: {p['path']} строка {ostart}")
            lines[pos:pos + len(old)] = new
            delta += len(new) - len(old)
        if p["op"] == "delete":
            if lines:
                raise ProposalError(f"удаление не до конца: {p['path']}")
            after = None
        else:
            after = "".join(lines).encode("utf-8")
        out.append({"path": p["path"], "op": p["op"], "before": before, "after": after})
    return out


# --- версии атласа и откат (сторона A) ------------------------------------------

def _sha(b):
    return hashlib.sha256(b).hexdigest() if b is not None else None


class AtlasVersions:
    """Предложение -> отдельная версия атласа в store/<id>/version; promote — в рабочее дерево root
    с резервной копией store/<id>/backup; rollback — возврат, если файлы не менялись после promote."""

    def __init__(self, store, root):
        self.store, self.root = Path(store), Path(root)

    def _dir(self, pid):
        if not RUN_RE.match(pid or ""):
            raise ProposalError("неверный id предложения")
        return self.store / pid

    def meta(self, pid):
        m = _read_json(self._dir(pid) / "meta.json", None)
        if m is None:
            raise ProposalError("предложение не найдено")
        return m

    def save_meta(self, pid, meta):
        _write_json(self._dir(pid) / "meta.json", meta)

    def list(self):
        out = []
        for d in sorted(self.store.glob("r*"), reverse=True)[:100]:
            m = _read_json(d / "meta.json", None)
            if m:
                out.append({k: m.get(k) for k in ("id", "status", "summary", "template", "imported_at", "who",
                                                   "applied_at", "rolled_back_at", "sha256")} | {"files": len(m.get("changes") or [])})
        return out

    def stage(self, checked, package, *, who="", now=None):
        """Импорт проверенного пакета: патч на копию атласа (рабочее дерево не трогается)."""
        pid = checked["manifest"]["run"]
        d = self._dir(pid)
        if d.exists():
            raise ProposalError("предложение уже импортировано")
        changes = apply_patch(self.root, checked["patches"])
        d.mkdir(parents=True)
        (d / "package.tar").write_bytes(package)
        for c in changes:
            if c["after"] is not None:
                dst = d / "version" / c["path"]
                dst.parent.mkdir(parents=True, exist_ok=True)
                dst.write_bytes(c["after"])
        man = checked["manifest"]
        meta = {"id": pid, "status": "imported", "sha256": checked["sha256"], "who": str(who)[:80],
                "imported_at": _now_iso(now), "summary": str(man.get("summary") or "")[:2000],
                "template": str(man.get("template") or "")[:80], "inputs_sha256": man.get("inputs_sha256"),
                "usage": man.get("usage") or {}, "limits": man.get("limits") or {},
                "changes": [{"path": c["path"], "op": c["op"], "before": _sha(c["before"]), "after": _sha(c["after"])}
                            for c in changes]}
        self.save_meta(pid, meta)
        return meta

    def _check_tree(self, meta, side):
        for c in meta["changes"]:
            f = safe_target(self.root, c["path"])
            if _sha(f.read_bytes() if f.exists() else None) != c[side]:
                raise ProposalError(f"файл изменился: {c['path']}")

    def _write(self, path, data):
        f = safe_target(self.root, path)                # перепроверка перед каждой записью
        if data is None:
            if f.exists():
                f.unlink()
            return
        f.parent.mkdir(parents=True, exist_ok=True)
        tmp = f.with_name(f.name + ".devai-tmp")
        tmp.write_bytes(data)
        os.replace(tmp, f)

    def _swap(self, meta, src_of):
        """Пишет файлы из src_of(change) -> bytes|None; при сбое возвращает прежнее содержимое."""
        done = []
        try:
            for c in meta["changes"]:
                f = safe_target(self.root, c["path"])
                done.append((c["path"], f.read_bytes() if f.exists() else None))
                self._write(c["path"], src_of(c))
        except Exception:
            for path, data in reversed(done):
                self._write(path, data)
            raise

    def promote(self, pid, *, who="", now=None):
        d, meta = self._dir(pid), self.meta(pid)
        if meta["status"] not in ("imported", "rolled_back"):
            raise ProposalError(f"нельзя применить из статуса {meta['status']}")
        self._check_tree(meta, "before")
        for c in meta["changes"]:                       # точка отката — до записи
            if c["before"] is not None:
                dst = d / "backup" / c["path"]
                dst.parent.mkdir(parents=True, exist_ok=True)
                dst.write_bytes(safe_target(self.root, c["path"]).read_bytes())
        self._swap(meta, lambda c: (d / "version" / c["path"]).read_bytes() if c["after"] is not None else None)
        meta.update(status="applied", applied_at=_now_iso(now), applied_by=str(who)[:80])
        self.save_meta(pid, meta)
        return meta

    def rollback(self, pid, *, who="", now=None):
        d, meta = self._dir(pid), self.meta(pid)
        if meta["status"] != "applied":
            raise ProposalError("откатывать нечего: предложение не применено")
        self._check_tree(meta, "after")
        self._swap(meta, lambda c: (d / "backup" / c["path"]).read_bytes() if c["before"] is not None else None)
        meta.update(status="rolled_back", rolled_back_at=_now_iso(now), rolled_back_by=str(who)[:80])
        self.save_meta(pid, meta)
        return meta

    def reject(self, pid, *, who="", now=None):
        meta = self.meta(pid)
        if meta["status"] == "applied":
            raise ProposalError("сначала откат")
        meta.update(status="rejected", rejected_at=_now_iso(now), rejected_by=str(who)[:80])
        self.save_meta(pid, meta)
        return meta
