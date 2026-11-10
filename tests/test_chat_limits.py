"""Значение одной роли не становится тяжёлым для всех.

Чаты, сессии и файлы общие: поле без предела от роли user уходило в threads.json, secrets.json и index.json, оттуда в /api/state всех ролей, и всё это переживало перезапуск.
"""
import json
import os
import sys
import tempfile
import threading
import time
from pathlib import Path

import pytest

from _bastion import FakeNode, add_agent_node, start_hub
from conftest import USER_PW

ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT))
os.environ.setdefault("BLACKFOX_DATA", tempfile.mkdtemp(prefix="bf-limits-"))

import hub_files                                # noqa: E402
import hub_server as hs                         # noqa: E402
from security_store import SESSION_NAME_MAX, SecurityStore, clip_name    # noqa: E402

LONG = "я" * 200_000


@pytest.fixture(scope="module")
def own_hub(tmp_path_factory):
    hub = start_hub(tmp_path_factory, "limits")
    yield hub
    hub["proc"].kill()
    hub["proc"].wait(10)


@pytest.fixture(scope="module")
def nodes(own_hub):
    one, two = FakeNode(), FakeNode()
    keys = add_agent_node(own_hub["super"], one, "Узел один"), add_agent_node(own_hub["super"], two, "Узел два")
    yield keys, (one, two)
    one.close()
    two.close()


def fresh_store(tmp_path):
    return SecurityStore(tmp_path)


def wait_task(who, tid, seconds=20):
    deadline = time.monotonic() + seconds
    while time.monotonic() < deadline:
        st, r = who.call("/api/threads/" + tid)
        if st == 200 and not r["busy"]:
            return r["thread"]
        time.sleep(.1)
    raise AssertionError("ход не закончился")


# ---- имя сессии ----------------------------------------------------------

def test_login_clips_the_name_and_the_chat_gets_the_clipped_one(own_hub):
    who = own_hub["login"](USER_PW, "user", "limits-name")
    st, r = who.call("/api/auth/login", {"password": USER_PW, "role": "user", "name": "  " + LONG})
    assert st == 200, r
    who.token = r["token"]
    st, r = who.call("/api/threads/create", {"title": "имя"})
    assert st == 200 and r["thread"]["owner_name"] == "я" * SESSION_NAME_MAX, r
    stored = json.loads((Path(own_hub["data"]) / "secrets.json").read_text(encoding="utf-8"))
    assert max(len(s["name"]) for s in stored["sessions"].values()) <= SESSION_NAME_MAX
    log = (Path(own_hub["data"]) / "security.log").read_text(encoding="utf-8").splitlines()
    assert all(len(row["detail"]) <= SESSION_NAME_MAX for row in map(json.loads, log) if row["event"] == "login_ok")


def test_blank_name_falls_back_to_the_client_name(own_hub):
    who = own_hub["login"](USER_PW, "user", "limits-blank")
    st, r = who.call("/api/auth/login", {"password": USER_PW, "role": "user", "name": "   "}, headers={"X-BF-Client-Name": "Device"})
    assert st == 200, r
    who.token = r["token"]
    st, r = who.call("/api/threads/create", {"title": "имя"}, headers={"X-BF-Client-Name": ""})
    assert st == 200 and r["thread"]["owner_name"] == "Device", r


@pytest.mark.parametrize("name", [["список"], {"a": 1}, 5, True])
def test_login_refuses_a_name_that_is_not_a_string(own_hub, name):
    st, r = own_hub["anon"].call("/api/auth/login", {"password": USER_PW, "role": "user", "name": name})
    assert st == 400 and "name" in r["error"], r


def test_setup_refuses_a_name_that_is_not_a_string(own_hub):
    st, r = own_hub["anon"].call("/api/auth/setup", {"code": "x", "password": "y", "name": ["список"]})
    assert st == 400 and "name" in r["error"], r


def test_login_refuses_a_client_id_that_is_not_a_string(own_hub):
    st, r = own_hub["anon"].call("/api/auth/login", {"password": USER_PW, "role": "user", "client_id": ["id"]})
    assert st == 400 and "client_id" in r["error"], r


@pytest.mark.parametrize("value,expected", [("  имя ", "имя"), ("я" * 500, "я" * SESSION_NAME_MAX), (["x"], ""), (None, ""), (5, "")])
def test_clip_name(value, expected):
    assert clip_name(value) == expected


def test_create_session_clips_without_the_route(tmp_path):
    store = fresh_store(tmp_path)
    token = store.create_session("user", "10.0.0.1", name=LONG)
    assert store.session(token)["name"] == "я" * SESSION_NAME_MAX
    assert store.session(store.create_session("user", "10.0.0.1", name=["список"]))["name"] == ""


def test_request_identity_clips_a_session_saved_before_the_limit(monkeypatch):
    monkeypatch.setattr(hs, "request_session", lambda handler: {"name": LONG, "client_id": "c"})
    assert hs.request_identity(None, None) == ("c", "я" * SESSION_NAME_MAX)
    monkeypatch.setattr(hs, "request_session", lambda handler: {"name": ["список"], "client_id": "c"})
    assert hs.request_identity(None, {"id": "x", "name": "запасное"}) == ("c", "запасное")
    monkeypatch.setattr(hs, "request_session", lambda handler: None)
    assert hs.request_identity(None, {"id": "x", "name": LONG})[1] == "я" * SESSION_NAME_MAX


def test_secrets_file_from_before_the_limit_is_trimmed_on_load(tmp_path):
    store = fresh_store(tmp_path)
    good = store.create_session("user", "10.0.0.1", name="короткое")
    other = store.create_session("user", "10.0.0.2", name="другое")
    raw = json.loads(store.path.read_text(encoding="utf-8"))
    keys = list(raw["sessions"])
    raw["sessions"][keys[0]]["name"] = LONG
    raw["sessions"][keys[1]]["name"] = ["список"] * 1000
    raw["sessions"][keys[1]]["ua"] = "u" * 1000
    store.path.write_text(json.dumps(raw, ensure_ascii=False), encoding="utf-8")
    again = SecurityStore(tmp_path)
    assert again.session(good)["name"] == "я" * SESSION_NAME_MAX and again.session(other)["name"] == ""
    assert len(again.session(other)["ua"]) == 180
    assert store.path.stat().st_size < 20_000       # файл переписан сразу: следующий запуск не читает старое значение


def test_sessions_of_one_role_and_address_are_bounded(tmp_path):
    store = fresh_store(tmp_path)
    store.save = lambda: None                       # сотня записей файла ради счётчика не нужна
    first = store.create_session("user", "10.0.0.1")
    keep_role = store.create_session("admin", "10.0.0.1")
    keep_ip = store.create_session("user", "10.0.0.2")
    tokens = [store.create_session("user", "10.0.0.1") for _ in range(store.SESSIONS_PER_ORIGIN + 5)]
    same = [s for s in store.data["sessions"].values() if s["role"] == "user" and s["ip"] == "10.0.0.1"]
    assert len(same) == store.SESSIONS_PER_ORIGIN
    assert store.session(first) is None and store.session(tokens[-1])
    assert store.session(keep_role) and store.session(keep_ip)


def test_failed_save_gives_the_evicted_session_back(tmp_path):
    store = fresh_store(tmp_path)
    store.SESSIONS_PER_ORIGIN = 1
    token = store.create_session("user", "10.0.0.1")

    def broken():
        raise OSError("диск")
    store.save = broken
    with pytest.raises(OSError):
        store.create_session("user", "10.0.0.1")
    assert store.session(token) and len(store.data["sessions"]) == 1


def test_client_headers_are_bounded_in_the_shared_list():
    registry = hs.ClientRegistry()
    client = registry.touch("10.0.0.1", {"X-BF-Client-Id": "i" * 5000, "X-BF-Client-Name": "n" * 5000}, "/api/" + "p" * 5000)
    assert len(client["id"]) == 80 and len(client["name"]) == SESSION_NAME_MAX and len(client["last_path"]) == 200
    client = registry.touch("10.0.0.1", {"X-BF-Client-Id": "i" * 5000}, "/api/other" + "p" * 5000)
    assert len(client["last_path"]) == 200


def test_file_index_from_before_the_limit_is_trimmed(tmp_path):
    store = hub_files.FileStore(tmp_path)
    fid = store.add("a.txt", b"x", owner_name="имя")["id"]
    raw = json.loads(store.index_path.read_text(encoding="utf-8"))
    raw[fid]["owner_name"] = LONG
    store.index_path.write_text(json.dumps(raw, ensure_ascii=False), encoding="utf-8")
    again = hub_files.FileStore(tmp_path)
    assert again.get(fid)["owner_name"] == "я" * hub_files.OWNER_NAME_MAX
    assert store.index_path.stat().st_size < 5000


# ---- поля чата -----------------------------------------------------------

@pytest.mark.parametrize("council", [[0], "текст", 5, {"nodes": "a"}, {"nodes": [1]}, {"nodes": [{"key": 1}]}, {"nodes": [["a"]]}, {"nodes": ["a"] * 65}, {"nodes": ["я" * 301]},
                                     {"moderator": 5}, {"moderator": "я" * 301}, {"rounds": "2"}, {"rounds": True}, {"rounds": -1}, {"rounds": 17}, {"rounds": 1e308}])
@pytest.mark.parametrize("path", ["/api/threads/create", "/api/threads/meta"])
def test_council_outside_the_schema_is_refused(own_hub, path, council):
    user = own_hub["user"]
    body = {"council": council}
    if path.endswith("meta"):
        st, r = user.call("/api/threads/create", {"title": "схема"})
        body["thread_id"] = r["thread"]["id"]
    st, r = user.call(path, body)
    assert st == 400 and "council" in r["error"], r


def test_council_is_stored_by_the_schema(own_hub):
    st, r = own_hub["user"].call("/api/threads/create", {"council": {"nodes": ["a", {"key": "b"}, "a"], "moderator": "a", "rounds": 2, "лишнее": "я" * 1000}})
    assert st == 200 and r["thread"]["council"] == {"nodes": ["a", "b"], "moderator": "a", "rounds": 2}, r


@pytest.mark.parametrize("aml", [[1], "текст", 7])
def test_aml_must_be_an_object(own_hub, aml):
    st, r = own_hub["user"].call("/api/threads/create", {"aml": aml})
    assert st == 400 and "aml" in r["error"], r


def test_aml_on_create_goes_through_normalize(own_hub):
    st, r = own_hub["user"].call("/api/threads/create", {"aml": {"format": "мусор", "sum_chars": 10 ** 9, "лишнее": "я" * 1000}})
    assert st == 200, r
    assert r["thread"]["aml"]["format"] == "res_sum" and r["thread"]["aml"]["sum_chars"] == 1000 and "лишнее" not in r["thread"]["aml"]


@pytest.mark.parametrize("field,value", [("plan", {"stages": [], "common_plan": LONG * 2}), ("aml", {"fixed_drafts": {"D1": LONG * 2}}), ("council", {"nodes": ["a"], "x": LONG * 2}),
                                         ("pipeline_plan", {"stages": [{"nodes": ["a"]}] * 2, "common_plan": LONG * 2})])
@pytest.mark.parametrize("path", ["/api/threads/create", "/api/threads/meta"])
def test_value_over_the_shared_limit_is_refused(own_hub, path, field, value):
    user = own_hub["user"]
    body = {field: value}
    if path.endswith("meta"):
        st, r = user.call("/api/threads/create", {"title": "предел"})
        body["thread_id"] = r["thread"]["id"]
    st, r = user.call(path, body)
    assert st == 400 and "КБ" in r["error"], r


@pytest.mark.parametrize("plan", [[1], {"stages": "a"}, {"stages": [1]}, {"stages": [{"nodes": 5}]}, {"stages": [{"nodes": [5]}]}, {"stages": [{"name": 5}]}, {"stages": [{"context": "чужое"}]},
                                  {"stages": [{"context": ["all"]}]}, {"stages": [{"nodes": [{"key": "a", "instruction": 5}]}]}, {"common_plan": 5},
                                  {"stages": [{}] * 65}, {"stages": [{"nodes": ["a"] * 65}]}])
def test_plan_outside_the_schema_is_refused_instead_of_500(own_hub, plan):
    st, r = own_hub["user"].call("/api/threads/create", {"plan": plan})
    assert st == 400, r


def test_pipeline_plan_stage_count_is_bounded():
    with pytest.raises(ValueError, match="не больше"):
        hs.normalize_pipeline_plan({"stages": [{"nodes": ["a"]}] * (hs.MAX_PLAN_STAGES + 1)})


def test_meta_flags_are_stored_as_flags(own_hub):
    user = own_hub["user"]
    st, r = user.call("/api/threads/create", {"title": "флаги"})
    tid = r["thread"]["id"]
    st, r = user.call("/api/threads/meta", {"thread_id": tid, "pinned": [0] * 100000, "no_roles": {"a": 1}, "llm_enabled": "да"})
    assert st == 200 and (r["thread"]["pinned"], r["thread"]["no_roles"], r["thread"]["llm_enabled"]) == (True, True, True), r


@pytest.mark.parametrize("body,field", [({"target_node": "я" * 301}, "node"), ({"target_node": ["a"]}, "node"), ({"mode": "я" * 301}, "mode"), ({"mode": {"a": 1}}, "mode"), ({"skill": ["a"]}, "skill")])
def test_execute_refuses_what_it_would_write_into_the_chat(own_hub, body, field):
    user = own_hub["user"]
    before = len(user.call("/api/threads")[1]["threads"])
    st, r = user.call("/api/execute", dict(body, prompt="привет"))
    assert st == 400 and field in r["message"], r
    assert len(user.call("/api/threads")[1]["threads"]) == before      # отказ не оставляет пустой чат


@pytest.mark.parametrize("body", [{"council": [0] * 1000}, {"aml": "текст"}, {"plan": [1]}, {"pipeline_plan": {"stages": []}}, {"history_turns": "много"}, {"history_turns": True}, {"history_turns": [1]}])
def test_execute_checks_the_fields_before_the_thread(own_hub, body):
    user = own_hub["user"]
    before = len(user.call("/api/threads")[1]["threads"])
    st, r = user.call("/api/execute", dict(body, prompt="привет"))
    assert st == 400, r
    assert len(user.call("/api/threads")[1]["threads"]) == before


def test_value_cost_stops_at_the_limit():
    class Counting(list):
        def __iter__(self):
            raise AssertionError("обход списка больше предела")
    assert hs.value_cost(Counting([0] * 1000), 10) > 10
    assert hs.value_cost({"a": ["bb", 1]}, 1000) == (1 + 2) + (1 + 2) + (2 + 2) + (2 + 2) + 4
    assert hs.value_cost("я" * 100, 50) == 102


def test_old_record_does_not_slow_or_fill_the_list():
    t = hs.threads.create(title="старая запись", owner_id="limits")
    try:
        t["council"] = [0] * 3_000_000
        t["plan"] = {"common_plan": "я" * 3_000_000}
        started = time.perf_counter()
        summary = next(s for s in hs.threads.summaries() if s["id"] == t["id"])
        assert time.perf_counter() - started < .5
        assert summary["council"] is None and summary["plan"] is None
        assert summary["detail_omitted"] == ["plan", "council"]
        assert hs.threads.get(t["id"])["council"]            # открытие чата отдаёт запись как есть
    finally:
        hs.threads.delete(t["id"])


def test_many_chats_share_one_budget(monkeypatch):
    monkeypatch.setattr(hs, "SUMMARY_DETAIL_BUDGET", 3000)
    made = [hs.threads.create(title="бюджет", owner_id="limits") for _ in range(10)]
    try:
        for t in made:
            t["plan"] = {"common_plan": "я" * 1000}
        rows = [s for s in hs.threads.summaries() if s["title"] == "бюджет"]
        assert sum(1 for s in rows if s["plan"]) == 2 and sum(1 for s in rows if s.get("detail_omitted") == ["plan"]) == 8
        assert rows[0]["plan"]                               # свежий чат в начале порядка получает поле первым
    finally:
        for t in made:
            hs.threads.delete(t["id"])


def test_small_fields_stay_in_the_summary_without_a_mark():
    t = hs.threads.create(title="обычный", owner_id="limits", council={"nodes": ["a"]}, plan={"stages": []})
    try:
        summary = next(s for s in hs.threads.summaries() if s["id"] == t["id"])
        assert summary["council"] == {"nodes": ["a"]} and summary["plan"] == {"stages": [], "common_plan": ""} and "detail_omitted" not in summary
    finally:
        hs.threads.delete(t["id"])


def test_interface_does_not_replace_a_plan_the_summary_left_out():
    text = (ROOT / "web" / "app.js").read_text(encoding="utf-8")
    assert "if (!t.plan && t.id && !t.detail_omitted)" in text
    assert "?.detail_omitted && State.thread?.id !== tid) return;" in text


def load_threads(monkeypatch, tmp_path, rows):
    path = tmp_path / "threads.json"
    path.write_text(json.dumps({"threads": rows}, ensure_ascii=False), encoding="utf-8")
    monkeypatch.setattr(hs, "THREADS_FILE", path)
    store = hs.ThreadStore.__new__(hs.ThreadStore)       # без потока записи: он бы писал в общий файл тестов
    store.lock, store.threads, store.order, store._dirty = threading.RLock(), {}, [], False
    store.load()
    return store


def test_thread_file_from_before_the_limits_is_healed_on_load(monkeypatch, tmp_path):
    small = {"nodes": ["a"]}
    row = {"id": "t1", "title": "я" * 400, "created_at": "", "updated_at": "", "mode": ["x"], "node": "я" * 400, "owner_name": LONG, "pinned": [0] * 10, "council": [0] * 300_000,
           "plan": {"common_plan": LONG * 2}, "aml": small, "messages": [{"id": "m", "role": "user", "content": "текст", "author": LONG, "files": [{"id": "f", "owner_name": LONG}]}]}
    store = load_threads(monkeypatch, tmp_path, [row])
    t = store.threads["t1"]
    assert t["council"] is None and t["plan"] is None and t["aml"] == small
    assert t["title"] == "Новый чат" and t["mode"] == "single" and t["node"] == "" and t["pinned"] is True
    assert t["owner_name"] == "я" * SESSION_NAME_MAX and t["messages"][0]["author"] == "я" * SESSION_NAME_MAX
    assert t["messages"][0]["files"][0]["owner_name"] == "я" * SESSION_NAME_MAX
    assert store._dirty is True


def test_clean_thread_file_is_not_rewritten(monkeypatch, tmp_path):
    row = {"id": "t1", "title": "чат", "created_at": "", "updated_at": "", "mode": "single", "node": "a", "owner_name": "имя", "pinned": False, "lab": False, "messages": [
        {"id": "m", "role": "user", "content": "текст", "author": "имя"}]}
    assert load_threads(monkeypatch, tmp_path, [row])._dirty is False


# ---- текст сообщения -----------------------------------------------------

def test_message_text():
    assert hs.message_text("  а ") == "а" and hs.message_text(None) == ""
    with pytest.raises(ValueError):
        hs.message_text("я" * (hs.MAX_MESSAGE_CHARS + 1))
    with pytest.raises(ValueError):
        hs.message_text(["список"])
    assert len(hs.message_text("я" * hs.MAX_MESSAGE_CHARS)) == hs.MAX_MESSAGE_CHARS


@pytest.mark.parametrize("path,body", [("/api/execute", {"prompt": "я" * 1_000_001}), ("/api/execute", {"prompt": ["список"]}),
                                       ("/api/messages/send", {"content": "я" * 1_000_001}), ("/api/messages/send", {"content": {"a": 1}})])
def test_long_message_is_refused(own_hub, path, body):
    st, r = own_hub["user"].call("/api/threads/create", {"visibility": "shared", "llm_enabled": False})
    tid = r["thread"]["id"]
    st, r = own_hub["user"].call(path, dict(body, thread_id=tid))
    assert st == 400, r
    assert own_hub["user"].call("/api/threads/" + tid)[1]["thread"]["messages"] == []


@pytest.mark.parametrize("text", ["я" * 1_000_001, ["список"]], ids=["long", "list"])
def test_steer_refuses_a_long_text(own_hub, text):
    st, r = own_hub["user"].call("/api/threads/create", {"title": "вмешательство"})
    st, r = own_hub["user"].call("/api/task/steer", {"thread_id": r["thread"]["id"], "text": text})
    assert st == 400, r


def test_task_journal_keeps_only_the_start_of_the_prompt(own_hub, nodes):
    (key, _), _ = nodes
    st, r = own_hub["user"].call("/api/execute", {"prompt": "начало " + "я" * 300_000, "target_node": key, "mode": "single"})
    assert st == 200, r
    wait_task(own_hub["user"], r["thread_id"])
    st, state = own_hub["admin"].call("/api/state")
    assert st == 200 and state["tasks"]
    assert max(len(t["prompt"]) for t in state["tasks"]) <= hs.LEGACY_PROMPT_CHARS


# ---- узлы хода -----------------------------------------------------------

def test_council_repeats_collapse_before_the_turn(own_hub, nodes):
    (a, b), fakes = nodes
    before = sum(len(f.prompts) for f in fakes)
    st, r = own_hub["user"].call("/api/execute", {"prompt": "консилиум", "mode": "council", "target_node": a, "stream": False,
                                                  "council": {"nodes": [a] * 30 + [{"key": b}] * 30, "moderator": a, "rounds": 0}})
    assert st == 200, r
    t = wait_task(own_hub["user"], r["thread_id"])
    assert t["council"]["nodes"] == [a, b]
    assert sum(len(f.prompts) for f in fakes) - before == 3        # два черновика и итог


def test_too_many_council_nodes_never_reach_the_pool(own_hub, nodes):
    (a, _), _ = nodes
    st, r = own_hub["user"].call("/api/execute", {"prompt": "консилиум", "mode": "council", "target_node": a, "council": {"nodes": [a] * 3000}})
    assert st == 400 and "council" in r["message"], r


def test_old_council_outside_the_schema_runs_with_defaults(own_hub, nodes):
    (a, b), _ = nodes
    st, r = own_hub["user"].call("/api/threads/create", {"title": "старый", "mode": "council", "node": a})
    assert hs.stored_council([a] * 3000) == {} and hs.stored_council({"nodes": [a] * 3000}) == {} and hs.stored_council(None) == {}
    assert hs.stored_council({"nodes": [a, a, b], "rounds": 1}) == {"nodes": [a, b], "rounds": 1}


def test_turn_keeps_settings_rounds_readable_by_the_schema(monkeypatch):
    t = hs.threads.create(title="раунды", owner_id="limits", council={"nodes": ["a", "b"]})

    class Quiet:
        def __init__(self, target=None, args=(), **kw):
            pass

        def start(self):
            pass
    monkeypatch.setattr(hs.threading, "Thread", Quiet)
    monkeypatch.setattr(hs.config, "nodes", {"a": {"enabled": True, "name": "a"}, "b": {"enabled": True, "name": "b"}})
    monkeypatch.setitem(hs.config.settings, "council", {"rounds": 99})
    task, err = hs.runner.start(t["id"], "council", "a", "привет", {"_role": "user"})
    with hs.runner.lock:
        hs.runner.active.pop(task, None)
        hs.runner.cancel_flags.pop(task, None)
    saved = dict(t["council"])
    hs.threads.delete(t["id"])
    assert err is None and saved["rounds"] == hs.MAX_COUNCIL_ROUNDS and hs.stored_council(saved)["nodes"] == ["a", "b"]


def test_old_values_outside_the_schema_do_not_stop_a_turn(monkeypatch):
    t = hs.threads.create(title="старые значения", owner_id="limits")
    t["council"], t["aml"] = [0] * 10, ["список"]

    class Quiet:
        def __init__(self, target=None, args=(), **kw):
            pass

        def start(self):
            pass
    monkeypatch.setattr(hs.threading, "Thread", Quiet)
    monkeypatch.setattr(hs.config, "nodes", {"a": {"enabled": True, "name": "a", "endpoint": "http://a"}, "b": {"enabled": True, "name": "b", "endpoint": "http://b"}})
    task, err = hs.runner.start(t["id"], "aml", "a", "привет", {"_role": "user"})
    with hs.runner.lock:
        hs.runner.active.pop(task, None)
        hs.runner.cancel_flags.pop(task, None)
    council, aml = t["council"], t["aml"]
    hs.threads.delete(t["id"])
    assert err is None and council["nodes"] and aml["format"] == "res_sum"


def test_hybrid_stage_repeats_collapse(own_hub, nodes):
    (a, b), fakes = nodes
    before = sum(len(f.prompts) for f in fakes)
    plan = {"stages": [{"name": "этап", "nodes": [a] * 30 + [b] * 30, "context": "none"}]}
    st, r = own_hub["user"].call("/api/execute", {"prompt": "гибрид", "mode": "hybrid", "target_node": a, "stream": False, "plan": plan})
    assert st == 200, r
    t = wait_task(own_hub["user"], r["thread_id"])
    assert [n["key"] for n in t["plan"]["stages"][0]["nodes"]] == [a, b]
    assert sum(len(f.prompts) for f in fakes) - before == 2


def test_normalize_plan_bounds_a_stored_plan(monkeypatch):
    monkeypatch.setattr(hs.config, "nodes", {"k%d" % i: {} for i in range(100)})
    many = {"stages": [{"nodes": ["k0"] * 12000 + ["k%d" % i for i in range(100)]}] * 500}
    plan = hs.normalize_plan(many)
    assert len(plan["stages"]) == hs.MAX_PLAN_STAGES
    assert len(plan["stages"][0]["nodes"]) == hs.MAX_STAGE_NODES
    assert len({n["key"] for n in plan["stages"][0]["nodes"]}) == hs.MAX_STAGE_NODES


def test_normalize_plan_survives_any_stored_shape(monkeypatch):
    monkeypatch.setattr(hs.config, "nodes", {"a": {}})
    assert hs.normalize_plan(["x"]) == {"stages": [], "common_plan": ""}
    assert hs.normalize_plan({"stages": "x", "common_plan": 5}) == {"stages": [], "common_plan": ""}
    plan = hs.normalize_plan({"stages": [1, {"name": 5, "nodes": [7, {"key": ["a"]}, "a"], "instruction": 5, "context": ["all"]}]})
    assert plan["stages"] == [{"name": "Этап 2", "nodes": [{"key": "a", "instruction": ""}], "instruction": "", "context": "all"}]


def test_thread_pool_sizes_come_from_bounded_lists():
    """Новый пул с длиной из запроса не пройдёт незамеченным: длину дают только списки, ограниченные выше."""
    src = (ROOT / "hub_server.py").read_text(encoding="utf-8")
    import re
    sizes = set(re.findall(r"ThreadPoolExecutor\(max_workers=(.*?)\) as ", src))
    assert sizes == {"4", "6", "8", "len(parts)", "len(snapshot)", "max(1, len(subs))", 'max(1, len(stage["nodes"]))', "max(1, len(keys))", "max(1, len(config.nodes))", "len(LLM_PORTS)",
                     "min(10, len(targets))"}


# ---- история -------------------------------------------------------------

@pytest.mark.parametrize("value,expected", [(0, 0), (8, 8), (50, 50), (51, 50), (10 ** 9, 50), (1e308, 50), (-5, 0), ("7", 7), (3.9, 3)])
def test_history_limit(value, expected):
    assert hs.history_limit(value) == expected


@pytest.mark.parametrize("value", [None, "", "много", True, [1], {}, float("inf")])
def test_history_limit_refuses_what_is_not_a_number(value):
    with pytest.raises(ValueError):
        hs.history_limit(value)


def test_settings_keep_history_turns_in_bounds(own_hub):
    admin = own_hub["admin"]
    st, r = admin.call("/api/settings", {"llm": {"history_turns": 100000}})
    assert st == 200 and r["settings"]["llm"]["history_turns"] == hs.MAX_HISTORY_TURNS, r
    st, r = admin.call("/api/settings", {"llm": {"history_turns": "много"}})
    assert st == 400, r
    st, r = admin.call("/api/settings", {"llm": {"history_turns": 8}})
    assert st == 200 and r["settings"]["llm"]["history_turns"] == 8


def test_turn_clamps_history_from_request_settings_and_skill(monkeypatch):
    t = hs.threads.create(title="ходы", owner_id="limits")
    started = []

    class Quiet:
        def __init__(self, target=None, args=(), **kw):
            started.append(args)

        def start(self):
            pass
    monkeypatch.setattr(hs.threading, "Thread", Quiet)
    monkeypatch.setattr(hs.config, "nodes", {"a": {"enabled": True, "name": "a"}})
    monkeypatch.setattr(hs.config, "llm", lambda: {"history_turns": 100000})
    task, err = hs.runner.start(t["id"], "single", "a", "привет", {"_role": "user"})
    monkeypatch.undo()
    with hs.runner.lock:
        hs.runner.active.pop(task, None)
        hs.runner.cancel_flags.pop(task, None)
    hs.threads.delete(t["id"])
    assert err is None
    assert any(isinstance(a, dict) and a.get("history_turns") == hs.MAX_HISTORY_TURNS for args in started for a in args)


def test_history_reads_files_without_the_lock(monkeypatch):
    t = hs.threads.create(title="вложения", owner_id="limits")
    hs.threads.add_message(t["id"], {"role": "user", "content": "вопрос", "files": [{"id": "f", "name": "f.txt", "kind": "text"}]})
    free = []

    def text(fid, limit=None):
        got = []
        worker = threading.Thread(target=lambda: got.append(hs.threads.lock.acquire(timeout=1) and (hs.threads.lock.release() or True)))
        worker.start()
        worker.join()
        free.append(bool(got and got[0]))
        return "текст файла"
    monkeypatch.setattr(hs.FILES, "text", text)
    try:
        history = hs.threads.history_for(t["id"], "a", 8)
    finally:
        hs.threads.delete(t["id"])
    assert free == [True] and "текст файла" in history[0]["content"]


def test_history_for_itself_stays_inside_the_limit(monkeypatch):
    t = hs.threads.create(title="окно", owner_id="limits")
    for i in range(hs.MAX_HISTORY_TURNS + 10):
        hs.threads.add_message(t["id"], {"role": "user", "content": "вопрос %d" % i})
        hs.threads.add_message(t["id"], {"role": "assistant", "content": "ответ"})
    try:
        history = hs.threads.history_for(t["id"], "a", 100000)
    finally:
        hs.threads.delete(t["id"])
    assert sum(1 for m in history if m["role"] == "user") == hs.MAX_HISTORY_TURNS


def read_sizes(monkeypatch):
    sizes, real = [], open

    class Spy:
        def __init__(self, f):
            self.f = f

        def __enter__(self):
            return self

        def __exit__(self, *exc):
            self.f.close()

        def read(self, n=-1):
            sizes.append(n)
            return self.f.read(n)
    monkeypatch.setattr(hub_files, "open", lambda *a, **kw: Spy(real(*a, **kw)), raising=False)
    return sizes


def test_text_reads_only_the_start_of_the_file(tmp_path, monkeypatch):
    store = hub_files.FileStore(tmp_path)
    fid = store.add("a.txt", ("я" * 100000).encode("utf-8"))["id"]
    sizes = read_sizes(monkeypatch)
    assert store.text(fid, 10) == "я" * 10
    assert sizes == [40]
    assert len(store.text(fid)) == 100000


@pytest.mark.parametrize("text", ["😀" * 50, "а😀b" * 30, "abc" * 30, "\r\nя" * 30])
def test_text_cut_is_exact_for_any_width(tmp_path, text):
    store = hub_files.FileStore(tmp_path)
    fid = store.add("a.md", text.encode("utf-8"))["id"]
    for limit in (0, 1, 2, 7, 25, 10000):
        assert store.text(fid, limit) == store.text(fid)[:limit]


def test_text_limit_on_a_file_from_before_the_split(tmp_path):
    store = hub_files.FileStore(tmp_path)
    (tmp_path / "old.txt").write_bytes("старый текст\nвторая".encode("utf-8"))
    assert store.text("old", 6) == "старый" and store.text("old") == "старый текст\nвторая"
    assert store.text("нет", 5) == ""


def test_block_shows_the_full_length_without_reading_the_file(tmp_path, monkeypatch):
    store = hub_files.FileStore(tmp_path)
    m = store.add("a.txt", ("я" * 100000).encode("utf-8"))
    sizes = read_sizes(monkeypatch)
    block = hub_files.files_block(store, [m], per_file_chars=100, total_chars=300)
    assert "(100000 симв.)" in block and "показано 100 из 100000 символов" in block
    assert sizes and 0 < min(sizes) and max(sizes) <= 404


def test_block_of_a_short_file_has_no_cut_mark(tmp_path):
    store = hub_files.FileStore(tmp_path)
    m = store.add("a.txt", "строка".encode("utf-8"))
    block = hub_files.files_block(store, [m], per_file_chars=6, total_chars=6)
    assert "(6 симв.)" in block and "обрезано" not in block


def test_block_of_a_record_without_length_still_marks_the_cut(tmp_path):
    store = hub_files.FileStore(tmp_path)
    m = store.add("a.txt", ("я" * 500).encode("utf-8"))
    store.index[m["id"]].pop("chars")
    block = hub_files.files_block(store, [{"id": m["id"], "name": "a.txt"}], per_file_chars=10, total_chars=100)
    assert "показано 10 из" in block


def test_upload_preview_stays_short(own_hub):
    import base64
    st, r = own_hub["user"].call("/api/files/upload", {"name": "a.txt", "data": base64.b64encode(b"x" * 5000).decode()})
    assert st == 200 and r["preview"] == "x" * 400, r


# ---- обычные запросы интерфейса ------------------------------------------

def test_what_the_interface_sends_keeps_working(own_hub, nodes):
    (a, b), _ = nodes
    user = own_hub["user"]
    draft = {"format": "res_sum", "sum_chars": 400, "frame_max_tokens": 200, "retries": 1, "fallback": "prose", "moderator_input": "frames", "ttl_ms": 60000, "reasoning": "none",
             "numeric_reference": None, "fixed_drafts": {"D1": "черновик", "D2": ""}, "draft_chars": 8000, "critique_chars": 3000, "justify": "quote", "sum_guard": "drop"}
    plan = {"common_plan": "", "stages": [{"name": "Этап 1", "nodes": [{"key": a, "instruction": ""}], "instruction": "", "context": "all"},
                                          {"name": "", "nodes": [], "instruction": "проверь", "context": "none"}, {"name": "Этап 3", "nodes": [b], "context": "last"}]}
    pipeline = {"common_plan": "", "stages": [{"name": "Этап 1", "nodes": [{"key": a, "instruction": ""}], "instruction": "", "context": "all"},
                                              {"name": "Этап 2", "nodes": [{"key": b, "instruction": ""}], "instruction": "", "context": "all"}]}
    st, r = user.call("/api/threads/create", {"title": "Новый чат", "mode": "pipeline", "node": a, "visibility": "private", "lab": False, "pipeline_protocol": "aml", "pipeline_plan": pipeline})
    assert st == 200, r
    tid = r["thread"]["id"]
    st, r = user.call("/api/threads/create", {"title": "Новый чат", "mode": "hybrid", "node": a, "visibility": "private", "lab": False, "plan": plan})
    assert st == 200, r
    for patch in ({"plan": plan}, {"plan": None}, {"pipeline_plan": pipeline}, {"council": {"nodes": [a, b], "moderator": a, "rounds": 1}}, {"council": {"nodes": [], "moderator": "", "rounds": 0}},
                  {"council": None}, {"aml": draft, "council": {"nodes": [a], "moderator": b, "rounds": 1}}, {"aml": None}, {"pinned": True}, {"no_roles": False}, {"no_history": True},
                  {"llm_enabled": True}, {"mode": "council"}, {"node": a}, {"skill": "default"}, {"pipeline_protocol": "text"}):
        st, r = user.call("/api/threads/meta", dict(patch, thread_id=tid))
        assert st == 200, (patch, r)
    st, r = user.call("/api/threads/meta", {"thread_id": tid, "no_history": False})
    st, r = user.call("/api/execute", {"thread_id": tid, "mode": "aml", "target_node": a, "prompt": "вопрос", "skill": "default", "no_roles": False, "no_history": False, "history_turns": 50,
                                       "temperature": .2, "max_tokens": 64, "council": {"nodes": [a, b], "moderator": b, "rounds": 1}, "aml": draft})
    assert st == 200, r
    wait_task(user, tid)


def test_big_but_ordinary_values_pass(own_hub):
    user = own_hub["user"]
    text = "я" * 900_000
    st, r = user.call("/api/threads/create", {"visibility": "shared", "llm_enabled": False, "plan": {"stages": [], "common_plan": "я" * 200_000}})
    assert st == 200, r
    tid = r["thread"]["id"]
    assert user.call("/api/threads/" + tid)[1]["thread"]["plan"]["common_plan"] == "я" * 200_000
    st, r = user.call("/api/messages/send", {"thread_id": tid, "content": text})
    assert st == 200, r
    st, r = own_hub["super"].call("/api/state")
    row = next(t for t in r["threads"] if t["id"] == tid)
    assert row["plan"] is None and row["detail_omitted"] == ["plan"]
