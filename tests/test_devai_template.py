"""B33: шаблоны работ Dev AI — цепочка операций белого списка кадром AML с плейсхолдерами."""
import copy
import io
import json
import tarfile

import pytest

import devai_snapshot as ds
import devai_template as dt
from conftest import ADMIN_PW, USER_PW, Client, _spawn, free_port, wait_port

H = dt.HEADER


def spec(*rows, params=None, limits=None):
    return {"title": "t", "frame": "\n".join((H,) + rows), "params": params or {}, "limits": limits}


# ---------------------------------------------------------------------------
# Белый список
# ---------------------------------------------------------------------------

@pytest.mark.parametrize("row", [
    "$shell:#ALL:x:#s2",                 # действие агента узла — у B его нет
    "$lms_load:#ALL:qwen:#s2",
    "$self_update:#ALL:x:#s2",
    "$EXEC:#ALL:x:#s2",
    "$ATK:#ALL:x:#s2",                   # код AML из другого профиля (→ ASSAULT)
    "$RSG:#ALL:x:#s2",                   # REASSIGN кластерного профиля
])
def test_op_outside_whitelist_rejected_on_save(row):
    with pytest.raises(dt.TemplateError, match="вне белого списка|не разобран"):
        dt.compile_template(spec("$READ:#ALL:nodes:#s1", row))


def test_placeholder_cannot_choose_operation():
    with pytest.raises(dt.TemplateError, match="позиции операции"):
        dt.compile_template(spec("${{op}}:#ALL:nodes:#s1", params={"op": {"kind": "choice", "choices": ["READ"]}}))
    with pytest.raises(dt.TemplateError, match="id шага"):
        dt.compile_template(spec("$READ:#ALL:nodes:#{{sid}}", params={"sid": {"default": "s1"}}))


@pytest.mark.parametrize("value", [
    "x:#s9\n$shell", "a\n$shell:#ALL:x:#s9", "x|y", "#s1", "@1,2", "{{model}}", "a b", "", "x" * 201,
])
def test_placeholder_value_cannot_inject_rows(value):
    rec = dt.put({}, "t1", spec("$FIT:#ALL:{{model}}:#s1", params={"model": {}}))
    rec = dict(rec, params={"model": {"kind": "id", "hint": ""}})
    with pytest.raises(dt.TemplateError):
        dt.instantiate(rec, {"model": value})


def test_value_turning_into_other_field_rejected():
    # «CAS» кодек читает как support, а не аргумент — шаг не по форме, план не строится
    rec = dt.put({}, "t1", spec("$LLM:#ALL:{{task}}:#s1", params={"task": {}}))
    with pytest.raises(dt.TemplateError, match="лишние поля|аргумент"):
        dt.instantiate(rec, {"task": "CAS"})
    with pytest.raises(dt.TemplateError, match="аргумент"):
        dt.instantiate(rec, {"task": "Digest"})


def test_atlas_path_stays_under_atlas():
    rec = dt.put({}, "t1", spec("$ATLAS:#ALL:{{f}}:#s1", params={"f": {}}))
    for bad in ("hub_server.py", "atlas/../hub_server.py", "data/secrets.json"):
        with pytest.raises(dt.TemplateError):
            dt.instantiate(rec, {"f": bad})
    assert dt.instantiate(rec, {"f": "atlas/cluster/js/fit.js"})["steps"][0]["argument"] == "atlas/cluster/js/fit.js"


def test_frame_structure_checks():
    for bad in [
        {"frame": "$READ:#ALL:nodes:#s1"},                                       # без заголовка
        spec("$READ:#ALL:nodes:#s1", "$READ:#ALL:fit:#s1"),                      # повтор id
        spec("$READ:#ALL:secrets:#s1"),                                          # аргумент вне допустимых
        spec("$READ:#ALL:nodes:#s1", "!AML:2|STATE|x|a→b|1|0|0"),               # чужая строка
        spec("$READ:#ALL:nodes:#s1", "$READ:#ALL:fit:#s2", params={"x": {}}),    # неиспользуемый параметр
        spec("$FIT:#ALL:{{m}}:#s1"),                                             # плейсхолдер без описания
        spec("$SKY:#ALL:ask:#s1"),                                               # Sky без лимитов cloud_*
        spec("$READ:#ALL:nodes:#s1", limits={"time_min": 10000}),                # выше потолка
        spec("$READ:#ALL:nodes:#s1", limits={"gpu": 1}),
    ]:
        with pytest.raises(dt.TemplateError):
            dt.compile_template(bad)


# ---------------------------------------------------------------------------
# Уровень автономии = самый рискованный шаг
# ---------------------------------------------------------------------------

def test_level_is_riskiest_step_and_not_declarable():
    auto = dt.compile_template(spec("$READ:#ALL:telemetry:#s1", "$WRITE:#ALL:md:#s2"))
    assert auto["level"] == "auto"
    mixed = dt.compile_template(dict(spec("$READ:#ALL:telemetry:#s1", "$LLM:#ALL:atlas_note:#s2",
                                          "$ATLAS:#ALL:atlas/cluster/js/fit.js:#s3"), level="auto"))
    assert mixed["level"] == "approve"
    sky = dt.compile_template(spec("$SKY:#ALL:ask:#s1", limits={"cloud_calls": 3, "cloud_chars": 9000}))
    assert sky["level"] == "approve"


def test_builtins_examples():
    sec = {}
    assert dt.seed(sec) and not dt.seed(sec)
    items = sec["templates"]
    assert items["weekly_digest"]["level"] == "auto" and items["weekly_digest"]["version"] == 1
    assert items["model_fit_check"]["level"] == "approve"
    plan = dt.instantiate(items["model_fit_check"], {"model": "qwen2.5-7b@q4_k_m"})
    assert [s["op"] for s in plan["steps"]] == ["READ", "FIT", "LLM", "WRITE", "ATLAS"]
    assert plan["steps"][1]["argument"] == "qwen2.5-7b@q4_k_m" and plan["values"]["atlas_file"] == "atlas/cluster/js/fit.js"
    with pytest.raises(dt.TemplateError, match="не заполнен"):
        dt.instantiate(items["model_fit_check"], {})
    with pytest.raises(dt.TemplateError, match="лишние"):
        dt.instantiate(items["weekly_digest"], {"op": "shell"})
    assert dt.instantiate(items["weekly_digest"], {"scope": "pc_primary"})["steps"][3]["target"] == "pc_primary"


# ---------------------------------------------------------------------------
# Версии, история, откат
# ---------------------------------------------------------------------------

def test_versions_history_rollback():
    sec = {}
    v1 = dt.put(sec, "digest", spec("$READ:#ALL:nodes:#s1", "$WRITE:#ALL:md:#s2"), who="D", now=1790000000)
    assert v1["version"] == 1 and v1["history"] == []
    assert dt.put(sec, "digest", spec("$READ:#ALL:nodes:#s1", "$WRITE:#ALL:md:#s2"), who="D")["version"] == 1
    v2 = dt.put(sec, "digest", spec("$READ:#ALL:fit:#s1", "$ATLAS:#ALL:atlas/x.md:#s2"), who="D")
    assert v2["version"] == 2 and v2["level"] == "approve" and [h["version"] for h in v2["history"]] == [1]
    v3 = dt.rollback(sec, "digest", 1, who="D")
    assert v3["version"] == 3 and v3["level"] == "auto" and v3["note"] == "откат к v1"
    assert sec["templates"]["digest"]["frame"] == v1["frame"]
    assert [h["version"] for h in v3["history"]] == [1, 2]
    with pytest.raises(dt.TemplateError):
        dt.rollback(sec, "digest", 7)
    with pytest.raises(dt.TemplateError):                                   # неверная правка не портит текущую
        dt.put(sec, "digest", spec("$shell:#ALL:x:#s1"))
    assert sec["templates"]["digest"]["version"] == 3
    for i in range(dt.HISTORY_MAX + 5):
        dt.put(sec, "digest", spec(f"$FIT:#ALL:m{i}:#s1"))
    assert len(sec["templates"]["digest"]["history"]) == dt.HISTORY_MAX


# ---------------------------------------------------------------------------
# Исполнитель в B
# ---------------------------------------------------------------------------

def handlers(log):
    return {op: (lambda s, ctx, op=op: log.append((op, s["id"])) or f"{op}:{s['argument']}") for op in dt.OPS}


def test_execute_runs_steps_in_order():
    sec = {}
    dt.seed(sec)
    log = []
    res = dt.execute(dt.instantiate(sec["templates"]["weekly_digest"], {}), handlers(log))
    assert [x[0] for x in log] == ["READ", "READ", "READ", "LLM", "WRITE"] and res["results"]["s5"] == "WRITE:md"


def test_execute_refuses_op_outside_whitelist_before_any_step():
    sec = {}
    dt.seed(sec)
    plan = dt.instantiate(sec["templates"]["weekly_digest"], {})
    log = []
    tampered = copy.deepcopy(plan)
    tampered["frame"] = plan["frame"] + "\n$shell:#ALL:x:#s9"
    tampered["steps"].append({"op": "shell", "target": "ALL", "argument": "x", "id": "s9"})
    tampered["sha256"] = dt.plan_digest(tampered)
    h = dict(handlers(log))
    with pytest.raises(dt.TemplateError, match="вне белого списка"):
        dt.execute(tampered, h)
    with pytest.raises(dt.TemplateError, match="обработчики вне белого списка"):
        dt.execute(plan, dict(h, shell=lambda s, c: None))
    stale = dict(plan, frame=plan["frame"].replace("digest", "atlas_note"))
    with pytest.raises(dt.TemplateError, match="хэш"):
        dt.execute(stale, h)
    assert log == []


def test_execute_approve_level_needs_confirmation():
    sec = {}
    dt.seed(sec)
    plan = dt.instantiate(sec["templates"]["model_fit_check"], {"model": "m1"})
    log = []
    with pytest.raises(dt.TemplateError, match="approve"):
        dt.execute(plan, handlers(log))
    lowered = dict(plan, level="auto")
    lowered["sha256"] = dt.plan_digest(lowered)
    with pytest.raises(dt.TemplateError, match="ниже вычисленного"):
        dt.execute(lowered, handlers(log))
    with pytest.raises(dt.TemplateError, match="хэш"):
        dt.execute(dict(plan, level="auto"), handlers(log), approved=True)
    assert log == []
    dt.execute(plan, handlers(log), approved=True)
    assert log[-1] == ("ATLAS", "s5")


def sky_plan(calls=1, chars=100):
    rec = dt.put({}, "ask", spec("$SKY:#ALL:ask:#s1", "$SKY:#ALL:ask:#s2",
                                 limits={"cloud_calls": calls, "cloud_chars": chars}))
    return dt.instantiate(dict(rec, name="ask"), {})


def sky_handlers(log, chars=10, charge=True):
    def sky(step, ctx):
        if charge:
            ctx["budget"].cloud(chars)
        log.append(step["id"])
        return "ok"
    return {"SKY": sky}


def test_execute_rechecks_limits_against_cap():
    # critic B33: cloud_calls 1 → 1000000 в плане не должен дойти до обработчика
    plan = sky_plan(calls=2)
    log = []
    forged = copy.deepcopy(plan)
    forged["limits"]["cloud_calls"] = 1000000
    with pytest.raises(dt.TemplateError, match="хэш"):
        dt.execute(forged, sky_handlers(log), approved=True)
    forged["sha256"] = dt.plan_digest(forged)                 # хэш пересчитан — потолок всё равно держит
    with pytest.raises(dt.TemplateError, match="потолка"):
        dt.execute(forged, sky_handlers(log), approved=True)
    raised = copy.deepcopy(plan)
    raised["limits"]["cloud_calls"] = 50
    raised["sha256"] = dt.plan_digest(raised)                 # в пределах потолка, но не тот план, что выдал A
    with pytest.raises(dt.TemplateError, match="выдан A"):
        dt.execute(raised, sky_handlers(log), approved=True, expect_sha256=plan["sha256"])
    for field, value in (("cloud_calls", 0), ("gpu", 1)):
        bad = copy.deepcopy(plan)
        bad["limits"][field] = value
        bad["sha256"] = dt.plan_digest(bad)
        with pytest.raises(dt.TemplateError):
            dt.execute(bad, sky_handlers(log), approved=True)
    assert log == []
    res = dt.execute(plan, sky_handlers(log), approved=True, expect_sha256=plan["sha256"])
    assert log == ["s1", "s2"] and res["usage"] == {"calls": 2, "chars": 20}


def test_execute_enforces_budget():
    log = []
    with pytest.raises(dt.TemplateError, match="вызовов облака 1"):
        dt.execute(sky_plan(calls=1), sky_handlers(log), approved=True)
    assert log == ["s1"]                                        # второй вызов остановлен до запроса
    with pytest.raises(dt.TemplateError, match="символов облака"):
        dt.execute(sky_plan(calls=2, chars=15), sky_handlers([]), approved=True)
    with pytest.raises(dt.TemplateError, match="без списания"):
        dt.execute(sky_plan(), sky_handlers([], charge=False), approved=True)
    t = iter([0, 0, 59 * 60, 61 * 60, 61 * 60])
    sec = {}
    dt.seed(sec)
    with pytest.raises(dt.TemplateError, match="времени"):
        dt.execute(dt.instantiate(sec["templates"]["weekly_digest"], {}), handlers([]), clock=lambda: next(t) * 1.0)


def test_plan_passes_snapshot_audit(tmp_path):
    sec = {}
    dt.seed(sec)
    plan = dt.instantiate(sec["templates"]["model_fit_check"], {"model": "m1"}, now=1790000000)
    res = ds.build({}, tmp_path, template="model_fit_check@v1", plan=plan, now=1790000000)
    man = ds.verify(tmp_path / res["file"])
    assert "template.json" in man["files"]
    with tarfile.open(tmp_path / res["file"]) as tar:
        assert json.loads(tar.extractfile("template.json").read()) == plan


# ---------------------------------------------------------------------------
# Хаб: /api/devai/template и шаблон в снапшоте
# ---------------------------------------------------------------------------

@pytest.fixture(scope="module")
def hub_b33(tmp_path_factory):
    base = tmp_path_factory.mktemp("b33")
    data = base / "data"
    data.mkdir()
    port = free_port()
    proc = _spawn(["hub_server.py", str(port)], {"BLACKFOX_DATA": str(data)}, base / "hub.log")
    try:
        assert wait_port(port), (base / "hub.log").read_text(encoding="utf-8")
        c = Client(f"http://127.0.0.1:{port}")
        assert c.call("/api/auth/setup", {"admin_password": ADMIN_PW, "user_password": USER_PW})[0] == 200

        def login(pw, role, cid):
            who = Client(c.base, cid=cid)
            st, r = who.call("/api/auth/login", {"password": pw, "role": role, "name": role})
            assert st == 200, r
            who.token = r["token"]
            who.password = pw          # повторный пароль (step-up) клиент даёт сам, как интерфейс
            return who
        yield {"data": data, "admin": login(ADMIN_PW, "admin", "b33-admin"), "user": login(USER_PW, "user", "b33-user")}
    finally:
        proc.kill()


def test_hub_templates(hub_b33):
    admin, user, data = hub_b33["admin"], hub_b33["user"], hub_b33["data"]
    for action in ("list", "save", "render", "rollback"):
        assert user.call("/api/devai/template", {"action": action})[0] == 403
    st, r = admin.call("/api/devai/template", {"action": "list"})
    assert st == 200 and {t["name"] for t in r["templates"]} == {"weekly_digest", "model_fit_check"}

    # обход через общие настройки не проходит — раздел защищён
    admin.call("/api/settings", {"devai_templates": {"templates": {}}})
    admin.call("/api/settings/reset", {"section": "devai_templates"})
    assert len(admin.call("/api/devai/template", {"action": "list"})[1]["templates"]) == 2
    assert "devai_templates" not in json.dumps(user.call("/api/state")[1])

    st, r = admin.call("/api/devai/template", {"action": "save", "name": "evil",
                                               "frame": H + "\n$READ:#ALL:nodes:#s1\n$shell:#ALL:whoami:#s2"})
    assert st == 400 and "вне белого списка" in r["error"]
    frame = H + "\n$READ:#ALL:telemetry:#s1\n$WRITE:#ALL:md:#s2"
    st, r = admin.call("/api/devai/template", {"action": "save", "name": "tele", "title": "Телеметрия", "frame": frame})
    assert st == 200 and r["template"]["version"] == 1 and r["template"]["level"] == "auto"
    st, r = admin.call("/api/devai/template", {"action": "save", "name": "tele",
                                               "frame": frame + "\n$ATLAS:#ALL:atlas/cluster/js/fit.js:#s3"})
    assert st == 200 and r["template"]["version"] == 2 and r["template"]["level"] == "approve"
    st, r = admin.call("/api/devai/template", {"action": "rollback", "name": "tele", "version": 1})
    assert st == 200 and r["template"]["version"] == 3 and r["template"]["level"] == "auto"
    saved = json.loads((data / "config.json").read_text(encoding="utf-8"))["settings"]["devai_templates"]["templates"]["tele"]
    assert saved["version"] == 3 and [h["version"] for h in saved["history"]] == [1, 2]

    st, r = admin.call("/api/devai/template", {"action": "render", "name": "model_fit_check", "params": {"model": "m1:#x"}})
    assert st == 400

    # снапшот по шаблону: approve без подтверждения — 409; с подтверждением — template.json в архиве
    for name in ("model_fit_check@v1", "nonexistent"):          # critic B33: метка без записи — не снапшот
        st, r = admin.call("/api/devai/snapshot", {"action": "create", "template": name, "params": {"model": "m1"}})
        assert st == 404, (name, r)
    st, r = admin.call("/api/devai/snapshot", {"action": "create", "template": "model_fit_check", "params": {"model": "m1"}})
    assert st == 409 and r["plan"]["level"] == "approve"
    st, r = admin.call("/api/devai/snapshot", {"action": "create", "template": "model_fit_check",
                                               "params": {"model": "m1"}, "approve": True})
    assert st == 200, r
    path = data / "devai" / "snapshots" / r["snapshot"]["file"]
    man = ds.verify(path)
    assert man["template"] == "model_fit_check@v1" and "template.json" in man["files"]
    with tarfile.open(path) as tar:
        plan = json.loads(tar.extractfile("template.json").read())
    assert plan["steps"][1] == {"op": "FIT", "target": "ALL", "argument": "m1", "id": "s2"}

    log = (data / "security.log").read_text(encoding="utf-8")
    for ev in ("devai_template_save", "devai_template_rollback", "devai_template_rejected", "devai_template_unapproved",
               "devai_template_unknown"):
        assert ev in log, ev
