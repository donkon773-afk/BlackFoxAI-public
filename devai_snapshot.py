"""Снапшот вводных A -> B для песочницы Dev AI (B30, docs/ADR_DEVAI.md §3).

Хаб (A) собирает срез своего состояния в ОДИН архив `devai-inputs-<время>.tar`
с манифестом и SHA-256; B получает его только для чтения (ISO/DVD — B31) и
работает на слегка устаревших данных. Живого канала из B в A нет: подписка по
сертификату shield отклонена ADR §3.2 (дала бы B ключ и маршрут к A).

Фильтр — БЕЛЫЙ список полей, не чёрный: в архив попадает только то, что здесь
перечислено. Поверх белого списка — проверка готового архива (`audit_payload`):
запрещённые имена полей (пароли, ключи, токены, промпты, роли, чаты, адреса)
и значения известных секретов хаба, переданные вызывающим, — при находке
архив не создаётся.

Никогда не попадает: data/ (secrets.json, сертификаты и ключи shield,
sky/keys.json, synapse.key, threads.json), роли узлов и их промпты,
библиотека ролей, чаты пользователей, адреса узлов (endpoint, agent_url, IP,
hostname), конфигурация безопасности.

Только stdlib (ядро переносимо на узлы).
"""
import hashlib
import io
import json
import re
import subprocess
import tarfile
import time
from datetime import datetime, timezone
from pathlib import Path

FORMAT = "blackfox-devai-inputs/1"

# --- белые списки ----------------------------------------------------------

NODE_FIELDS = ("name", "hardware", "kind", "model", "enabled", "status", "vision")
CPU_FIELDS = ("name", "percent", "cores")
RAM_FIELDS = ("total_gb", "used_gb", "percent")
GPU_FIELDS = ("index", "name", "mem_total_mb", "mem_used_mb", "mem_percent", "util_percent", "unified")
FIT_FIELDS = ("class", "profile", "vram_gb", "ram_gb", "unified", "gpu", "bandwidth_gbs", "best_model", "kind")
FIT_MODEL_FIELDS = ("id", "params_b", "quant", "weights_gb", "kv_gb", "total_gb", "budget_gb", "fit", "est_tok_s", "quality")
MODE_FIELDS = {
    "llm": ("max_tokens", "temperature", "top_p", "reasoning_effort", "timeout_s", "stream", "history_turns",
            "pipeline_context_chars", "force_language"),
    "council": ("rounds", "draft_chars", "critique_chars", "critique_max_tokens"),
    "files": ("max_mb", "per_file_chars", "total_chars", "history_chars"),
}

# --- проверка готового содержимого -----------------------------------------

# имена полей, которых в снапшоте не может быть ни на каком уровне вложенности
FORBIDDEN_KEY = re.compile(
    r"(pass|secret|token|key|hmac|private|cert|pin|prompt|role|thread|chat|message|endpoint|url|"
    r"ip|addr|host|cidr|tailscale|session|cookie|auth|security|shield|synapse|sky|admin)", re.I)
# разрешённые имена, которые формально попадают под шаблон выше
ALLOWED_KEYS = {"max_tokens", "critique_max_tokens", "pipeline", "pipeline_context_chars"}
# пути, где ключи словаря — идентификаторы узлов, а не имена полей
ID_MAPS = {"$.nodes", "$.telemetry.nodes", "$.fit"}
FORBIDDEN_TEXT = (re.compile(r"-----BEGIN [A-Z ]*PRIVATE KEY-----"), re.compile(r"-----BEGIN CERTIFICATE-----"))
# пути в code.tar, которых там быть не может: .gitignore не защищает уже отслеживаемые файлы.
# Корневой data/ хаба целиком; по имени в любом месте — чаты, роли, секреты, ключи и сертификаты.
# (atlas/*/data/ — данные атласов, допустимы: правило data/ только для корня.)
FORBIDDEN_CODE_PATH = re.compile(
    r"^data/|(^|/)(threads|roles?|secrets?|sessions?|passwords?|keys|users)(\.[\w.-]+)?\.json$|"
    r"(^|/)synapse\.key$|\.(pem|key|crt|cer|p12|pfx|jks)$", re.I)
# Допуск состава code.tar — БЕЛЫЙ список форматов кода/документации; любой другой файл (дампы, базы,
# архивы, .jsonl, .csv, .bak...) — отказ, как бы он ни назывался.
CODE_EXT = {".py", ".js", ".mjs", ".html", ".css", ".md", ".txt", ".ps1", ".cmd", ".bat", ".sh", ".yml", ".yaml",
            ".ini", ".cfg", ".toml", ".spec", ".png", ".ico", ".svg", ".webmanifest", ".json"}
CODE_NAMES = {".gitignore", ".gitattributes", ".editorconfig", "LICENSE", "Makefile", "Dockerfile"}
# не код и в B не нужно: архив доски агентов
CODE_EXCLUDE = (".agent-sync",)
# JSON внутри code.tar: поля рабочих данных (чаты, роли, промпты, учётки) на любом уровне — отказ
CODE_JSON_KEY = re.compile(r"(thread|chat|message|role|prompt|passw|secret|token|session|private|hmac|owner|cookie)", re.I)
CODE_JSON_ALLOWED = {"input_tokens", "output_tokens", "max_tokens"}
# Тестовые фикстуры (tests/*.fixtures.json) — данные, придуманные для тестов: эвристика имён полей к ним не применяется
# (atlas/tests/cluster.fixtures.json хранит «roles» библиотеки ролей). Запрещённые пути, белый список форматов,
# поиск живых чатов/промптов и секретов в байтах архива действуют и для них.
CODE_JSON_FIXTURE = re.compile(r"(^|/)tests/[\w.\-]+\.fixtures\.json$")


class SnapshotLeak(Exception):
    """Снапшот не создан: в содержимом найдено то, чего в B быть не должно."""


def _pick(src, fields):
    src = src if isinstance(src, dict) else {}
    return {f: src[f] for f in fields if f in src and isinstance(src[f], (str, int, float, bool, type(None)))}


def filter_nodes(nodes):
    """nodes_public() хаба -> узлы без роли, промпта, адресов, тега и места."""
    out = {}
    for key, cfg in (nodes or {}).items():
        out[str(key)] = _pick(cfg, NODE_FIELDS)
    return out


def _hw(d):
    d = d if isinstance(d, dict) else {}
    return {"online": bool(d.get("online")), "platform": d.get("platform") if isinstance(d.get("platform"), str) else "",
            "cpu": _pick(d.get("cpu"), CPU_FIELDS), "ram": _pick(d.get("ram"), RAM_FIELDS),
            "gpus": [_pick(g, GPU_FIELDS) for g in (d.get("gpus") or []) if isinstance(g, dict)]}


def filter_telemetry(snap, node_keys):
    """node_telemetry.snapshot() -> только железо и загрузка, без hostname, сети и ошибок."""
    snap = snap or {}
    data = snap.get("nodes") or {}
    return {"ts": snap.get("ts") or "", "hub": _hw(snap.get("host")),
            "nodes": {k: _hw(data.get(k)) for k in node_keys if k in data}}


def filter_fit(recs):
    """{node_key: recommend_node(...)} -> оценка VRAM-fit моделей, без библиотеки ролей и заметок."""
    out = {}
    for key, rec in (recs or {}).items():
        r = _pick(rec, FIT_FIELDS)
        r["fits"] = [_pick(f, FIT_MODEL_FIELDS) for f in (rec or {}).get("fits") or [] if isinstance(f, dict)]
        out[str(key)] = r
    return out


def filter_modes(settings):
    """Настройки хаба -> только числовые режимы генерации; конвейер — числом шагов (шаг = привязка роли к узлу)."""
    s = settings or {}
    out = {sec: _pick(s.get(sec), fields) for sec, fields in MODE_FIELDS.items()}
    out["pipeline"] = {"steps": len(s.get("pipeline") or [])}
    return out


def audit_payload(obj, secrets=(), path="$"):
    """Бросает SnapshotLeak, если в obj есть запрещённое имя поля, PEM или значение известного секрета."""
    secrets = [s for s in secrets if isinstance(s, str) and len(s) >= 6]
    if isinstance(obj, dict):
        for k, v in obj.items():
            ks = str(k)
            if path not in ID_MAPS and ks not in ALLOWED_KEYS and FORBIDDEN_KEY.search(ks):
                raise SnapshotLeak(f"запрещённое поле {path}.{ks}")
            audit_payload(v, secrets, f"{path}.{ks}")
    elif isinstance(obj, list):
        for i, v in enumerate(obj):
            audit_payload(v, secrets, f"{path}[{i}]")
    elif isinstance(obj, str):
        for rx in FORBIDDEN_TEXT:
            if rx.search(obj):
                raise SnapshotLeak(f"PEM в {path}")
        for s in secrets:
            if s in obj:
                raise SnapshotLeak(f"значение секрета в {path}")


def _json_keys(obj):
    if isinstance(obj, dict):
        for k, v in obj.items():
            yield str(k)
            yield from _json_keys(v)
    elif isinstance(obj, list):
        for v in obj:
            yield from _json_keys(v)


def audit_code_paths(data):
    """code.tar: рабочие данные хаба, даже отслеживаемые git, — SnapshotLeak.
    Запрещённые пути (data/, чаты, роли, ключи); файлы вне белого списка форматов; JSON с полями
    чатов/ролей/промптов/учёток (содержимое, а не имя файла)."""
    bad = []
    with tarfile.open(fileobj=io.BytesIO(data)) as tar:
        for m in tar.getmembers():
            if not m.isfile():
                continue
            name, base = m.name, m.name.rsplit("/", 1)[-1]
            ext = ("." + base.rsplit(".", 1)[-1].lower()) if "." in base.lstrip(".") else ""
            if FORBIDDEN_CODE_PATH.search(name) or (ext not in CODE_EXT and base not in CODE_NAMES):
                bad.append(name)
                continue
            if ext in (".json", ".webmanifest"):
                try:
                    obj = json.loads(tar.extractfile(m).read().decode("utf-8-sig"))
                except ValueError:
                    bad.append(name)           # нечитаемый JSON не проверить — не пропускаем
                    continue
                if not CODE_JSON_FIXTURE.search(name) and any(k not in CODE_JSON_ALLOWED and CODE_JSON_KEY.search(k) for k in _json_keys(obj)):
                    bad.append(name)
    if bad:
        raise SnapshotLeak(f"рабочие данные в коде ({len(bad)}): {', '.join(sorted(bad)[:5])}")


def private_fragments(values, min_len=20, max_len=120):
    """Живые данные хаба (чаты, промпты, роли) -> фрагменты для поиска в байтах архива: из каждого
    значения самая длинная строка (обрезана до max_len), как есть и в JSON-экранировании (\\uXXXX)."""
    out = set()
    for v in values:
        if not isinstance(v, str):
            continue
        line = max((s.strip() for s in v.splitlines()), key=len, default="")[:max_len]
        if len(line) >= min_len:
            out.add(line.encode("utf-8"))
            out.add(json.dumps(line)[1:-1].encode("ascii"))
    return out


def audit_bytes(data, secrets=()):
    """То же для сырых байтов (код из git archive): PEM закрытых ключей и значения секретов."""
    if FORBIDDEN_TEXT[0].search(data.decode("latin-1")):
        raise SnapshotLeak("закрытый ключ PEM в коде")
    for s in secrets:
        if isinstance(s, str) and len(s) >= 6 and s.encode() in data:
            raise SnapshotLeak("значение секрета в коде")


def audit_code_private(data, private):
    """code.tar: фрагменты живых чатов/ролей/промптов хаба (private_fragments) — в любом файле под любым
    именем и в любом формате. В отказе — имя файла (не текст), чтобы супер-админ нашёл и убрал его из git."""
    if not private:
        return
    with tarfile.open(fileobj=io.BytesIO(data)) as tar:
        for m in tar.getmembers():
            if m.isfile():
                blob = tar.extractfile(m).read()
                if any(frag in blob for frag in private):
                    raise SnapshotLeak(f"данные чатов/ролей хаба в коде: {m.name}")


def git_code(repo_dir):
    """-> (commit, tar-байты `git archive HEAD`). Только отслеживаемые файлы; состав проверяет audit_code_paths."""
    run = lambda *a: subprocess.run(["git", "-C", str(repo_dir), *a], capture_output=True, timeout=120, check=True,
                                    creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0)).stdout
    commit = run("rev-parse", "HEAD").decode().strip()
    return commit, run("archive", "--format=tar", "HEAD", "--", ".", *(f":(exclude){p}" for p in CODE_EXCLUDE))


def _canon(obj):
    return (json.dumps(obj, ensure_ascii=False, indent=2, sort_keys=True) + "\n").encode("utf-8")


def build(state, out_dir, *, who="", template="", plan=None, repo_dir=None, secrets=(), private=(), now=None):
    """Собирает архив вводных.

    state: {"nodes": nodes_public(), "telemetry": node_telemetry.snapshot(),
            "fit": {key: recommend_node(...)}, "settings": config.settings}
    secrets: значения секретов хаба (секрет кластера, пароли...) — их не должно быть нигде в архиве.
    private: живые чаты, промпты и роли хаба (строки) — их фрагментов не должно быть в коде.
    plan: заполненный шаблон работ (devai_template.instantiate, B33) — кладётся как template.json.
    -> {"file", "sha256", "created_at", "commit", "files"}; рядом пишется <file>.sha256.
    """
    now = now or time.time()
    created = datetime.fromtimestamp(now, timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")
    nodes = filter_nodes(state.get("nodes"))
    files = {
        "state/nodes.json": {"nodes": nodes},
        "state/telemetry.json": {"telemetry": filter_telemetry(state.get("telemetry"), list(nodes))},
        "state/fit.json": {"fit": filter_fit({k: v for k, v in (state.get("fit") or {}).items() if k in nodes})},
        "state/modes.json": {"modes": filter_modes(state.get("settings"))},
    }
    if plan is not None:
        files["template.json"] = plan
    blobs = {}
    for name, obj in files.items():
        audit_payload(obj, secrets)
        blobs[name] = _canon(obj)
    commit = ""
    if repo_dir:
        commit, code = git_code(repo_dir)
        audit_code_paths(code)
        audit_bytes(code, secrets)
        audit_code_private(code, private_fragments(private))
        blobs["code.tar"] = code          # код на коммите вместе с atlas/ (текущие атласы)
    manifest = {"format": FORMAT, "created_at": created, "commit": commit, "who": who, "template": template,
                "files": {n: {"sha256": hashlib.sha256(b).hexdigest(), "bytes": len(b)} for n, b in sorted(blobs.items())}}
    audit_payload({k: v for k, v in manifest.items() if k != "files"}, secrets)
    blobs["MANIFEST.json"] = _canon(manifest)

    buf = io.BytesIO()
    with tarfile.open(fileobj=buf, mode="w", format=tarfile.PAX_FORMAT) as tar:
        for name in ["MANIFEST.json"] + sorted(n for n in blobs if n != "MANIFEST.json"):
            ti = tarfile.TarInfo(name)
            ti.size, ti.mtime, ti.mode = len(blobs[name]), int(now), 0o444
            tar.addfile(ti, io.BytesIO(blobs[name]))
    data = buf.getvalue()
    digest = hashlib.sha256(data).hexdigest()
    out_dir = Path(out_dir)
    out_dir.mkdir(parents=True, exist_ok=True)
    path = out_dir / f"devai-inputs-{created.replace(':', '').replace('-', '')}.tar"
    tmp = path.with_suffix(".tmp")
    tmp.write_bytes(data)
    tmp.replace(path)
    path.with_name(path.name + ".sha256").write_text(f"{digest}  {path.name}\n", encoding="ascii")
    return {"file": path.name, "sha256": digest, "created_at": created, "commit": commit, "bytes": len(data),
            "files": manifest["files"]}


def verify(path):
    """Проверка архива на стороне B/D: хэш архива по .sha256 и хэш каждого файла по манифесту -> manifest."""
    path = Path(path)
    data = path.read_bytes()
    side = path.with_name(path.name + ".sha256")
    if side.exists() and side.read_text(encoding="ascii").split()[0] != hashlib.sha256(data).hexdigest():
        raise ValueError("хэш архива не совпадает")
    with tarfile.open(fileobj=io.BytesIO(data)) as tar:
        blobs = {m.name: tar.extractfile(m).read() for m in tar.getmembers() if m.isfile()}
    manifest = json.loads(blobs.pop("MANIFEST.json"))
    if set(blobs) != set(manifest["files"]):
        raise ValueError("состав архива не совпадает с манифестом")
    for n, b in blobs.items():
        if hashlib.sha256(b).hexdigest() != manifest["files"][n]["sha256"]:
            raise ValueError(f"хэш {n} не совпадает")
    return manifest
