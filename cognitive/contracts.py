"""Контракты функциональной сети (ADR_COGNITIVE_NETWORK §7, §21.4).

JSON — каноническая форма. Байты артефакта для хэша: UTF-8 от
json.dumps(ensure_ascii=False, sort_keys=True, separators=(",", ":")).
Проверки — явный Python, без внешних библиотек. Валидная структура не означает
верное содержание: смысловую приёмку делает диспетчер по acceptance_policy.
"""
import hashlib
import json
import math
import re

TASK_SCHEMA = "cognitive-task/1"
CANDIDATE_SCHEMA = "cognitive-candidate/1"
CHECK_SCHEMA = "cognitive-check/1"

CANDIDATE_STATUSES = ("candidate", "insufficient_data", "cannot_solve")
VERDICTS = ("pass", "fail", "unknown")
TASK_KINDS = ("solve", "check")

MAX_ARTIFACT_BYTES = 256 * 1024
MAX_INSTRUCTION_CHARS = 4000
MAX_LIST = 64

ID_RE = re.compile(r"^[A-Za-z0-9][A-Za-z0-9_.-]{0,63}$")
SHA_RE = re.compile(r"^[0-9a-f]{64}$")
SEGMENT_RE = re.compile(r"^[A-Za-z0-9_][A-Za-z0-9_.-]{0,79}$")
POLICY_RE = re.compile(r"^(independent-check|program:[a-z0-9_]{1,40})$")

NO_PERMISSIONS = {"tools": [], "network": False, "write": False}


class ContractError(ValueError):
    pass


def _require(cond, msg):
    if not cond:
        raise ContractError(msg)


def canonical_bytes(obj):
    """Детерминированные байты JSON-артефакта (NaN/Infinity запрещены)."""
    try:
        text = json.dumps(obj, ensure_ascii=False, sort_keys=True, separators=(",", ":"), allow_nan=False)
    except (TypeError, ValueError) as exc:
        raise ContractError(f"not canonical JSON: {exc}") from exc
    return text.encode("utf-8")


def sha256_hex(data):
    return hashlib.sha256(data).hexdigest()


def check_id(value, name="id"):
    _require(isinstance(value, str) and ID_RE.fullmatch(value) is not None, f"bad {name}")
    return value


def check_sha(value, name="sha256"):
    _require(isinstance(value, str) and SHA_RE.fullmatch(value) is not None, f"bad {name}")
    return value


def check_logical_path(path):
    """ART.path — логическое имя в области запроса, не путь к диску (§21.4).

    Разрешено только requests/<request_id>/<имя>: без абсолютных путей, `..`,
    схем URL, двоеточий, обратных слэшей, букв дисков и переводов строки.
    """
    _require(isinstance(path, str) and 0 < len(path) <= 200, "bad artifact path")
    _require(not any(c in path for c in ":\\\r\n\t ") and not path.startswith("/"), "bad artifact path")
    parts = path.split("/")
    _require(len(parts) == 3 and parts[0] == "requests", "artifact path must be requests/<request>/<name>")
    for seg in parts[1:]:
        _require(SEGMENT_RE.fullmatch(seg) is not None and seg not in (".", ".."), "bad artifact path segment")
    check_id(parts[1], "request id in path")
    return path


def artifact_path(request_id, alias):
    return check_logical_path(f"requests/{request_id}/{alias}.json")


def _check_json_value(value, depth=0):
    _require(depth <= 16, "payload nested too deeply")
    if isinstance(value, float):
        _require(math.isfinite(value), "non-finite number")
    elif isinstance(value, dict):
        _require(all(isinstance(k, str) for k in value), "payload keys must be strings")
        for v in value.values():
            _check_json_value(v, depth + 1)
    elif isinstance(value, list):
        for v in value:
            _check_json_value(v, depth + 1)
    else:
        _require(value is None or isinstance(value, (str, int, bool)), "unsupported payload value")


def _id_list(obj, key):
    v = obj.get(key)
    _require(isinstance(v, list) and len(v) <= MAX_LIST, f"{key} must be a list")
    for x in v:
        check_id(x, key)
    return v


def _str_list(obj, key, max_chars=1000):
    v = obj.get(key)
    _require(isinstance(v, list) and len(v) <= MAX_LIST, f"{key} must be a list")
    _require(all(isinstance(x, str) and len(x) <= max_chars for x in v), f"bad {key}")
    return v


def _exact_keys(obj, required, optional=()):
    _require(isinstance(obj, dict), "contract must be an object")
    missing = [k for k in required if k not in obj]
    _require(not missing, "missing fields: " + ", ".join(missing))
    extra = [k for k in obj if k not in required and k not in optional]
    _require(not extra, "unknown fields: " + ", ".join(extra))


def _common(obj, schema):
    _require(obj["schema_version"] == schema, f"schema_version must be {schema}")
    check_id(obj["request_id"], "request_id")
    check_id(obj["task_id"], "task_id")
    check_id(obj["attempt_id"], "attempt_id")
    _require(isinstance(obj["lease_epoch"], int) and not isinstance(obj["lease_epoch"], bool)
             and obj["lease_epoch"] >= 1, "lease_epoch must be int >= 1")


TASK_FIELDS = ("schema_version", "request_id", "task_id", "attempt_id", "lease_epoch", "graph_version", "kind",
               "operation", "output_type", "requirement_ids", "depends_on", "input_refs", "input_sha256",
               "instruction", "acceptance_policy", "limits", "deadline_ms", "executor", "permissions")
CHECK_TASK_FIELDS = ("target_artifact", "target_sha256")


def validate_task(obj):
    """TaskDispatch (§7, §21.4). Полномочий у исполнителя в v1 нет."""
    _exact_keys(obj, TASK_FIELDS, CHECK_TASK_FIELDS)
    _common(obj, TASK_SCHEMA)
    _require(obj["kind"] in TASK_KINDS, "bad kind")
    _require(isinstance(obj["graph_version"], int) and obj["graph_version"] >= 1, "bad graph_version")
    check_id(obj["operation"], "operation")
    check_id(obj["output_type"], "output_type")
    check_id(obj["executor"], "executor")
    _id_list(obj, "requirement_ids")
    _id_list(obj, "depends_on")
    refs = _id_list(obj, "input_refs")
    shas = obj["input_sha256"]
    _require(isinstance(shas, dict) and set(shas) == set(refs), "input_sha256 must cover input_refs exactly")
    for v in shas.values():
        check_sha(v, "input sha256")
    _require(isinstance(obj["instruction"], str) and 0 < len(obj["instruction"]) <= MAX_INSTRUCTION_CHARS, "bad instruction")
    _require(isinstance(obj["acceptance_policy"], str) and POLICY_RE.fullmatch(obj["acceptance_policy"]), "bad acceptance_policy")
    lim = obj["limits"]
    _require(isinstance(lim, dict) and set(lim) == {"max_output_tokens", "timeout_s"}, "limits need max_output_tokens and timeout_s")
    _require(isinstance(lim["max_output_tokens"], int) and 1 <= lim["max_output_tokens"] <= 32768, "bad max_output_tokens")
    _require(isinstance(lim["timeout_s"], int) and 1 <= lim["timeout_s"] <= 3600, "bad timeout_s")
    _require(isinstance(obj["deadline_ms"], int) and obj["deadline_ms"] > 0, "bad deadline_ms")
    _require(obj["permissions"] == NO_PERMISSIONS, "v1 executors get no tools, network or write access")
    if obj["kind"] == "check":
        _require(all(k in obj for k in CHECK_TASK_FIELDS), "check task needs target_artifact and target_sha256")
        check_id(obj["target_artifact"], "target_artifact")
        check_sha(obj["target_sha256"], "target_sha256")
    else:
        _require(not any(k in obj for k in CHECK_TASK_FIELDS), "solve task must not name a check target")
    return obj


CANDIDATE_FIELDS = ("schema_version", "request_id", "task_id", "attempt_id", "lease_epoch", "status", "output_type",
                    "model_fingerprint", "payload", "evidence_refs", "assumptions")


def validate_candidate(obj):
    """Ответ исполнителя (§7). Статус accepted исполнитель себе не назначает."""
    _exact_keys(obj, CANDIDATE_FIELDS)
    _common(obj, CANDIDATE_SCHEMA)
    _require(obj["status"] in CANDIDATE_STATUSES, "bad candidate status")
    check_id(obj["output_type"], "output_type")
    check_id(obj["model_fingerprint"], "model_fingerprint")
    _check_json_value(obj["payload"])
    _id_list(obj, "evidence_refs")
    _str_list(obj, "assumptions")
    return obj


CHECK_FIELDS = ("schema_version", "request_id", "task_id", "attempt_id", "lease_epoch", "target_artifact",
                "target_sha256", "verdict", "method", "mismatch", "model_fingerprint", "evidence_refs")


def validate_check(obj):
    """CheckResult (§7): pass / fail / unknown и основание. Уверенность модели не используется."""
    _exact_keys(obj, CHECK_FIELDS)
    _common(obj, CHECK_SCHEMA)
    check_id(obj["target_artifact"], "target_artifact")
    check_sha(obj["target_sha256"], "target_sha256")
    _require(obj["verdict"] in VERDICTS, "bad verdict")
    check_id(obj["method"], "method")
    _require(obj["mismatch"] is None or (isinstance(obj["mismatch"], str) and len(obj["mismatch"]) <= 2000), "bad mismatch")
    check_id(obj["model_fingerprint"], "model_fingerprint")
    _id_list(obj, "evidence_refs")
    return obj


def parse_artifact(data, expected_schema):
    """Байты → проверенный объект. Байты должны быть каноничными: иначе хэш неоднозначен."""
    _require(isinstance(data, (bytes, bytearray)) and 0 < len(data) <= MAX_ARTIFACT_BYTES, "artifact size")
    try:
        obj = json.loads(bytes(data).decode("utf-8"))
    except (UnicodeDecodeError, ValueError) as exc:
        raise ContractError(f"artifact is not JSON: {exc}") from exc
    _require(canonical_bytes(obj) == bytes(data), "artifact bytes are not canonical JSON")
    validators = {CANDIDATE_SCHEMA: validate_candidate, CHECK_SCHEMA: validate_check, TASK_SCHEMA: validate_task}
    _require(isinstance(obj, dict) and obj.get("schema_version") == expected_schema, f"expected {expected_schema}")
    return validators[expected_schema](obj)
