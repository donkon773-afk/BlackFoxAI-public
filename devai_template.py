"""Шаблоны работ Dev AI (B33, docs/ADR_DEVAI.md §2, §4).

Шаблон — не новый канал прав, а именованная цепочка уже разрешённых операций песочницы B
(белый список `OPS` ниже). Описание — кадр AML/2 PROP, строки действий `$ОП:#цель:аргумент:#id`,
параметры — плейсхолдеры `{{имя}}` в цели или аргументе; запуск = заполнение плейсхолдеров,
отдельного формата нет:

    !AML:2|PROP|devai|A→B|1|0|0
    $READ:#ALL:fit:#s1
    $FIT:#ALL:{{model}}:#s2
    $ATLAS:#ALL:{{atlas_file}}:#s3

Правила:
- операция — только из `OPS`; её имя в шаблоне фиксировано (плейсхолдер в позиции операции
  запрещён), поэтому набор операций и уровень известны при сохранении, а не при запуске;
- уровень автономии шаблона = самый рискованный шаг (`auto` < `approve`), объявить ниже нельзя —
  уровень всегда вычисляется;
- после заполнения кадр снова разбирается кодеком и проверяется целиком (операции, аргументы,
  уникальные id) — до первого шага; исполнитель в B (`execute`) проверяет план ещё раз;
- хранение — раздел `devai_templates` в data/config.json: версия, история правок, откат
  новой версией (как у атласа: прежнее не теряется).

Операции работают только с тем, что есть в B: снапшот вводных (B30), локальная модель, узкий
канал Sky (§6.2) и выходной пакет (B32). Действий агента узла (`shell`, `lms_load`…) здесь нет:
у B нет ни узлов, ни секрета HMAC. Только stdlib.
"""
import copy
import hashlib
import json
import re
import time
from datetime import datetime, timezone

from aml_codec import AMLCodec, AMLError

LEVELS = ("auto", "approve")                 # по возрастанию риска

# белый список операций песочницы B: уровень и допустимый аргумент (после заполнения плейсхолдеров)
OPS = {
    "READ": {"level": "auto", "arg": r"(nodes|telemetry|fit|modes|atlas)",
             "title": "прочитать срез снапшота вводных (state/*.json, atlas/ из code.tar)"},
    "FIT": {"level": "auto", "arg": r"[A-Za-z0-9_][A-Za-z0-9._/+=@-]{0,119}",
            "title": "VRAM-fit модели по state/fit.json (без загрузки на узлы)"},
    "LLM": {"level": "auto", "arg": r"[a-z][a-z0-9_]{0,39}",
            "title": "текст локальной моделью в B по ключу задания (digest, atlas_note…)"},
    "WRITE": {"level": "auto", "arg": r"(md|aml)",
              "title": "записать report.md / report.aml в пакет предложения"},
    "SKY": {"level": "approve", "arg": r"[a-z][a-z0-9_]{0,39}",
            "title": "запрос в облако через узкий канал Sky (лимиты cloud_* шаблона)"},
    "ATLAS": {"level": "approve", "arg": r"atlas/(?!.*\.\.)[A-Za-z0-9_][A-Za-z0-9._/-]{0,199}",
              "title": "правка атласа — патч в proposal.diff (импорт и перенос — D, B32)"},
}

TARGET_RE = re.compile(r"[A-Za-z0-9_][A-Za-z0-9._/+=@-]{0,119}")
VALUE_RE = re.compile(r"[A-Za-z0-9_][A-Za-z0-9._/+=@-]{0,199}")   # без : | # { } пробелов и переводов строк
NAME_RE = re.compile(r"[a-z][a-z0-9_]{1,39}")
PARAM_RE = re.compile(r"[a-z][a-z0-9_]{0,39}")
OP_ID_RE = re.compile(r"[a-z][a-z0-9_]{0,15}")
PLACEHOLDER = re.compile(r"\{\{([a-z][a-z0-9_]{0,39})\}\}")
HEADER = "!AML:2|PROP|devai|A→B|1|0|0"
MAX_STEPS = 32
MAX_FRAME = 8000
HISTORY_MAX = 20
PARAM_KINDS = ("id", "int", "choice")

# лимиты запуска (ADR §4, §6.2): по умолчанию и жёсткий потолок A
LIMITS_DEFAULT = {"time_min": 60, "cpu": 2, "ram_gb": 4, "disk_gb": 10, "cloud_calls": 0, "cloud_chars": 0}
LIMITS_CAP = {"time_min": 180, "cpu": 8, "ram_gb": 32, "disk_gb": 100, "cloud_calls": 50, "cloud_chars": 200000}


class TemplateError(ValueError):
    pass


def _now_iso(now=None):
    return datetime.fromtimestamp(now or time.time(), timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")


def level_of(ops):
    """Уровень цепочки = самый рискованный шаг."""
    return max((OPS[o]["level"] for o in ops), key=LEVELS.index, default="auto")


def _limits(raw):
    if raw is None:
        raw = {}
    if not isinstance(raw, dict):
        raise TemplateError("limits: ожидается объект")
    extra = set(raw) - set(LIMITS_DEFAULT)
    if extra:
        raise TemplateError(f"limits: неизвестные поля {sorted(extra)}")
    out = dict(LIMITS_DEFAULT)
    for k, v in raw.items():
        if not isinstance(v, int) or isinstance(v, bool) or v < 0:
            raise TemplateError(f"limits.{k}: целое ≥ 0")
        if v > LIMITS_CAP[k]:
            raise TemplateError(f"limits.{k}={v} выше потолка {LIMITS_CAP[k]}")
        out[k] = v
    if out["time_min"] < 1:
        raise TemplateError("limits.time_min ≥ 1")
    return out


def _params(raw):
    if raw is None:
        raw = {}
    if not isinstance(raw, dict) or len(raw) > 16:
        raise TemplateError("params: объект, не больше 16 параметров")
    out = {}
    for name, p in raw.items():
        if not PARAM_RE.fullmatch(str(name)) or not isinstance(p, dict):
            raise TemplateError(f"params.{name}: имя [a-z][a-z0-9_] и описание-объект")
        kind = p.get("kind", "id")
        if kind not in PARAM_KINDS:
            raise TemplateError(f"params.{name}.kind: {' | '.join(PARAM_KINDS)}")
        q = {"kind": kind, "hint": str(p.get("hint") or "")[:200]}
        if kind == "choice":
            ch = p.get("choices")
            if not isinstance(ch, list) or not ch or not all(isinstance(c, str) and VALUE_RE.fullmatch(c) for c in ch):
                raise TemplateError(f"params.{name}.choices: непустой список допустимых значений")
            q["choices"] = list(ch)
        if "default" in p:
            q["default"] = _value(name, q, p["default"])
        out[name] = q
    return out


def _value(name, spec, v):
    """Значение плейсхолдера: строго по типу, только безопасные символы (не ломает строку кадра)."""
    if spec["kind"] == "int":
        if isinstance(v, bool) or not (isinstance(v, int) or (isinstance(v, str) and re.fullmatch(r"\d{1,9}", v))):
            raise TemplateError(f"{name}: целое число")
        return str(int(v))
    if not isinstance(v, str) or not VALUE_RE.fullmatch(v):
        raise TemplateError(f"{name}: допустимы буквы, цифры и ._/+=@- (без : | # пробелов), до 200 знаков")
    if spec["kind"] == "choice" and v not in spec["choices"]:
        raise TemplateError(f"{name}: одно из {spec['choices']}")
    return v


def parse_frame(text):
    """Заполненный кадр → шаги [{op, target, argument, id}]; любая операция вне OPS — отказ целиком."""
    if not isinstance(text, str) or len(text) > MAX_FRAME:
        raise TemplateError("кадр: строка до 8000 знаков")
    if PLACEHOLDER.search(text) or "{{" in text or "}}" in text:
        raise TemplateError("кадр: остались незаполненные плейсхолдеры")
    lines = [ln for ln in text.strip().splitlines()]
    if not lines or lines[0].strip() != HEADER:
        raise TemplateError(f"кадр: первая строка — {HEADER}")
    for ln in lines[1:]:
        if not ln.startswith("$"):
            raise TemplateError(f"кадр: допустимы только строки действий $ОП:#цель:аргумент:#id — {ln[:60]!r}")
    try:
        msg = AMLCodec.decode("\n".join(lines))
    except AMLError as e:
        raise TemplateError(f"кадр AML не разобран: {e}") from None
    acts = (msg.get("body") or {}).get("actions") or []
    if len(acts) != len(lines) - 1 or not acts:
        raise TemplateError("кадр: нет шагов или строка разобрана не как действие")
    if len(acts) > MAX_STEPS:
        raise TemplateError(f"кадр: не больше {MAX_STEPS} шагов")
    steps, seen = [], set()
    for a in acts:
        op = a.get("type")
        if op not in OPS:
            raise TemplateError(f"операция {op!r} вне белого списка Dev AI ({', '.join(OPS)})")
        extra = set(a) - {"type", "target", "argument", "op"}
        if extra:
            raise TemplateError(f"шаг {a.get('op')}: лишние поля {sorted(extra)} — аргумент не по форме")
        sid, target, arg = a.get("op", ""), a.get("target", ""), a.get("argument", "")
        if not OP_ID_RE.fullmatch(sid) or sid in seen:
            raise TemplateError(f"шаг #{sid}: id [a-z][a-z0-9_], уникальный")
        if not TARGET_RE.fullmatch(target):
            raise TemplateError(f"шаг #{sid}: цель {target!r} не по форме")
        if not re.fullmatch(OPS[op]["arg"], arg or ""):
            raise TemplateError(f"шаг #{sid}: аргумент {arg!r} не подходит операции {op}")
        seen.add(sid)
        steps.append({"op": op, "target": target, "argument": arg, "id": sid})
    return steps


def compile_template(spec):
    """Проверка описания шаблона при сохранении → нормализованная запись (без версии и истории)."""
    if not isinstance(spec, dict):
        raise TemplateError("шаблон: ожидается объект")
    frame = spec.get("frame")
    if not isinstance(frame, str) or len(frame) > MAX_FRAME:
        raise TemplateError("frame: строка кадра AML до 8000 знаков")
    frame = "\n".join(ln.rstrip() for ln in frame.strip().splitlines())
    params = _params(spec.get("params"))
    used = set(PLACEHOLDER.findall(frame))
    for ln in frame.splitlines()[1:]:
        if "{{" in ln.split(":", 1)[0]:
            raise TemplateError("плейсхолдер в позиции операции запрещён: набор операций фиксирован шаблоном")
        if PLACEHOLDER.search(ln.rsplit(":", 1)[-1]):
            raise TemplateError("плейсхолдер в id шага запрещён")
    if PLACEHOLDER.search(frame.splitlines()[0] if frame else ""):
        raise TemplateError("плейсхолдер в заголовке кадра запрещён")
    if used - set(params):
        raise TemplateError(f"плейсхолдеры без описания в params: {sorted(used - set(params))}")
    if set(params) - used:
        raise TemplateError(f"параметры не используются в кадре: {sorted(set(params) - used)}")
    # пробное заполнение: структура и операции проверяются до сохранения
    probe = {n: p.get("default") or (p["choices"][0] if p["kind"] == "choice" else ("1" if p["kind"] == "int" else "x"))
             for n, p in params.items()}
    for n, p in params.items():           # для ATLAS аргумент — путь: пробное значение подбираем под операцию
        if "default" not in p and re.search(r"\$ATLAS:[^\n]*\{\{" + n + r"\}\}", frame):
            probe[n] = "atlas/x"
    steps = parse_frame(PLACEHOLDER.sub(lambda m: probe[m.group(1)], frame))
    limits = _limits(spec.get("limits"))
    if any(s["op"] == "SKY" for s in steps) and not (limits["cloud_calls"] and limits["cloud_chars"]):
        raise TemplateError("шаг SKY требует limits.cloud_calls и limits.cloud_chars > 0")
    return {"title": str(spec.get("title") or "")[:200], "frame": frame, "params": params, "limits": limits,
            "ops": [s["op"] for s in steps], "level": level_of(s["op"] for s in steps)}


# --- хранилище: раздел settings["devai_templates"] в data/config.json ------------------------

def _content(rec):
    return {k: copy.deepcopy(rec[k]) for k in ("title", "frame", "params", "limits", "ops", "level")}


def put(section, name, spec, *, who="", note="", now=None):
    """Новая версия шаблона (или первая). Прежняя — в history. Возвращает запись без истории."""
    if not NAME_RE.fullmatch(str(name or "")):
        raise TemplateError("имя шаблона: [a-z][a-z0-9_], 2–40 знаков")
    body = compile_template(spec)
    items = section.setdefault("templates", {})
    old = items.get(name)
    if old and _content(old) == body:
        return public(old)
    rec = dict(body, name=name, version=(old["version"] + 1) if old else 1, updated_at=_now_iso(now),
               by=str(who)[:80], note=str(note)[:200], history=[])
    if old:
        hist = old.get("history") or []
        prev = {k: v for k, v in old.items() if k != "history"}
        rec["history"] = (hist + [prev])[-HISTORY_MAX:]
    items[name] = rec
    return public(rec)


def rollback(section, name, version, *, who="", now=None):
    """Откат = новая версия с содержимым прежней (история не переписывается)."""
    rec = (section.get("templates") or {}).get(name)
    if not rec:
        raise TemplateError("шаблон не найден")
    old = next((h for h in rec.get("history") or [] if h.get("version") == version), None)
    if not old:
        raise TemplateError(f"версии v{version} нет в истории")
    return put(section, name, _content(old), who=who, note=f"откат к v{version}", now=now)


def public(rec):
    out = {k: copy.deepcopy(v) for k, v in rec.items() if k != "history"}
    out["history"] = [{k: h.get(k) for k in ("version", "updated_at", "by", "note", "level")} for h in rec.get("history") or []]
    return out


def seed(section, now=None):
    """Встроенные примеры — если таких имён ещё нет. Возвращает True, если раздел изменён."""
    items = section.setdefault("templates", {})
    changed = False
    for name, spec in BUILTIN.items():
        if name not in items:
            put(section, name, spec, who="builtin", note="встроенный пример", now=now)
            changed = True
    return changed


def instantiate(rec, values, *, now=None):
    """Запуск = заполнение плейсхолдеров. -> план для B: шаги, уровень, лимиты, хэш кадра."""
    values = values or {}
    if not isinstance(values, dict):
        raise TemplateError("params: ожидается объект")
    params = rec["params"]
    extra = set(values) - set(params)
    if extra:
        raise TemplateError(f"лишние параметры: {sorted(extra)}")
    filled = {}
    for n, p in params.items():
        if n in values:
            filled[n] = _value(n, p, values[n])
        elif "default" in p:
            filled[n] = p["default"]
        else:
            raise TemplateError(f"не заполнен параметр {n}")
    frame = PLACEHOLDER.sub(lambda m: filled[m.group(1)], rec["frame"])
    steps = parse_frame(frame)
    if [s["op"] for s in steps] != list(rec["ops"]):
        raise TemplateError("набор операций после заполнения отличается от сохранённого")
    level = level_of(s["op"] for s in steps)
    plan = {"template": rec["name"], "version": rec["version"], "level": level, "frame": frame, "values": filled,
            "steps": steps, "limits": _limits(rec["limits"]), "created_at": _now_iso(now)}
    plan["sha256"] = plan_digest(plan)
    return plan


PLAN_SIGNED = ("template", "version", "level", "frame", "values", "steps", "limits")


def plan_digest(plan):
    """SHA-256 смысловой части плана: кадр, шаги, уровень и лимиты — подмена любого поля меняет хэш."""
    body = {k: plan.get(k) for k in PLAN_SIGNED}
    return hashlib.sha256(json.dumps(body, ensure_ascii=False, sort_keys=True, separators=(",", ":")).encode("utf-8")).hexdigest()


class Budget:
    """Лимиты запуска на стороне исполнителя: время и облако (§4, §6.2). Обработчик SKY обязан
    вызвать ctx["budget"].cloud(chars) до запроса; превышение — TemplateError, запуск прерывается."""

    def __init__(self, limits, clock=time.monotonic):
        self.limits, self.clock = limits, clock
        self.deadline = clock() + limits["time_min"] * 60
        self.calls = self.chars = 0

    def tick(self):
        if self.clock() > self.deadline:
            raise TemplateError(f"превышен лимит времени {self.limits['time_min']} мин")

    def cloud(self, chars):
        if not isinstance(chars, int) or isinstance(chars, bool) or chars < 0:
            raise TemplateError("cloud(chars): целое ≥ 0")
        if self.calls + 1 > self.limits["cloud_calls"]:
            raise TemplateError(f"превышен лимит вызовов облака {self.limits['cloud_calls']}")
        if self.chars + chars > self.limits["cloud_chars"]:
            raise TemplateError(f"превышен лимит символов облака {self.limits['cloud_chars']}")
        self.calls += 1
        self.chars += chars


# --- исполнитель в B (B31): чистая диспетчеризация по белому списку --------------------------

def execute(plan, handlers, *, approved=False, expect_sha256=None, clock=time.monotonic):
    """Выполнить план в песочнице B. handlers: {ОП: fn(step, ctx) -> результат} — только для операций OPS.

    План проверяется заново до первого шага: хэш плана (кадр, шаги, уровень, лимиты; если задан
    expect_sha256 — ещё и равенство хэшу из манифеста вводных A), шаги по кадру, уровень, лимиты по
    потолку LIMITS_CAP и наличие лимитов облака под шаги SKY. Подменённый план не выполнит ни одного шага.
    Лимиты применяет сам исполнитель: время — перед каждым шагом, облако — ctx["budget"].cloud(chars)
    (SKY без списания вызова — отказ). Уровень approve без approved=True — отказ.
    -> {"results": {id: результат}, "steps": [...], "usage": {calls, chars}}"""
    if not isinstance(plan, dict):
        raise TemplateError("план: ожидается объект")
    bad = set(handlers) - set(OPS)
    if bad:
        raise TemplateError(f"обработчики вне белого списка: {sorted(bad)}")
    if plan_digest(plan) != plan.get("sha256"):
        raise TemplateError("хэш плана не совпадает")
    if expect_sha256 is not None and plan.get("sha256") != expect_sha256:
        raise TemplateError("план не тот, что выдан A (хэш из манифеста вводных)")
    limits = _limits(plan.get("limits"))
    frame = plan.get("frame") or ""
    steps = parse_frame(frame)
    if steps != plan.get("steps"):
        raise TemplateError("шаги плана не совпадают с кадром")
    level = level_of(s["op"] for s in steps)
    if plan.get("level") != level:
        raise TemplateError(f"уровень плана {plan.get('level')!r} ниже вычисленного {level!r}")
    if level == "approve" and not approved:
        raise TemplateError("шаблон уровня approve: запуск только с подтверждением супер-админа")
    missing = sorted({s["op"] for s in steps} - set(handlers))
    if missing:
        raise TemplateError(f"нет обработчиков для {missing}")
    if any(s["op"] == "SKY" for s in steps) and not (limits["cloud_calls"] and limits["cloud_chars"]):
        raise TemplateError("шаг SKY без лимитов cloud_*")
    budget = Budget(limits, clock)
    ctx = {"plan": plan, "results": {}, "limits": dict(limits), "budget": budget}
    for s in steps:
        budget.tick()
        calls = budget.calls
        ctx["results"][s["id"]] = handlers[s["op"]](dict(s), ctx)
        if s["op"] == "SKY" and budget.calls == calls:
            raise TemplateError(f"шаг #{s['id']}: SKY без списания из бюджета облака")
    budget.tick()
    return {"results": ctx["results"], "steps": steps, "usage": {"calls": budget.calls, "chars": budget.chars}}


def plan_bytes(plan):
    return (json.dumps(plan, ensure_ascii=False, indent=2, sort_keys=True) + "\n").encode("utf-8")


# первые примеры (ADR_DEVAI §9, B33)
BUILTIN = {
    "weekly_digest": {
        "title": "Еженедельный дайджест по узлам",
        "frame": "\n".join([HEADER,
                            "$READ:#ALL:nodes:#s1",
                            "$READ:#ALL:telemetry:#s2",
                            "$READ:#ALL:fit:#s3",
                            "$LLM:#{{scope}}:digest:#s4",
                            "$WRITE:#ALL:md:#s5"]),
        "params": {"scope": {"kind": "id", "default": "ALL", "hint": "имя узла или ALL"}},
        "limits": {"time_min": 20},
    },
    "model_fit_check": {
        "title": "Проверка совместимости новой модели (VRAM-fit) и предложение правки атласа",
        "frame": "\n".join([HEADER,
                            "$READ:#ALL:fit:#s1",
                            "$FIT:#ALL:{{model}}:#s2",
                            "$LLM:#ALL:atlas_note:#s3",
                            "$WRITE:#ALL:md:#s4",
                            "$ATLAS:#ALL:{{atlas_file}}:#s5"]),
        "params": {"model": {"kind": "id", "hint": "id модели, например qwen2.5-7b@q4_k_m"},
                   "atlas_file": {"kind": "id", "default": "atlas/cluster/js/fit.js", "hint": "файл атласа под atlas/"}},
        "limits": {"time_min": 30},
    },
}
