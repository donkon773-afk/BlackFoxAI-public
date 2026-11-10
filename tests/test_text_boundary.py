"""Одиночный суррогат не выходит за границу хаба.

JSON законно несёт половину пары, а файл, sqlite и ответ в UTF-8 её не принимают. Без очистки одно поле закрывало вход всем ролям и список чатов до перезапуска.
Граница даёт U+FFFD, страховка записи и ответа даёт «?»: поэтому проверки ниже различают, какой из двух слоёв сработал.
"""
import ast
import io
import json
import os
import sys
import tempfile
import time
import types
import urllib.error
import urllib.request
from pathlib import Path

import pytest

from _bastion import SUPER_PW, FakeNode, add_agent_node, start_hub
from conftest import ADMIN_PW, USER_PW

ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT))
os.environ.setdefault("BLACKFOX_DATA", tempfile.mkdtemp(prefix="bf-boundary-"))

import blackfox_mcp                             # noqa: E402
import code_manager                             # noqa: E402
import hub_files                                # noqa: E402
import hub_server as hs                         # noqa: E402
import sky_support                              # noqa: E402
from cognitive import adapters                  # noqa: E402
from security_store import SecurityStore        # noqa: E402
from tool_text import clean_text, clean_tree    # noqa: E402

HALF = "\ud83d"
FIXED = "�"
WRITERS = ("blackfox_core.py", "blackfox_mcp.py", "code_manager.py", "cognitive/calibrate.py", "devai_proposal.py", "hub_files.py", "hub_server.py", "security_store.py", "shield.py",
           "sky_support.py", "studio_core.py", "studio_registry.py", "studio_runtime.py", "synapse_proxy.py", "usage_stats.py")


@pytest.fixture(scope="module")
def own_hub(tmp_path_factory):
    hub = start_hub(tmp_path_factory, "boundary")
    yield hub
    hub["proc"].kill()
    hub["proc"].wait(10)


def wait_for(check, seconds=10):
    deadline = time.monotonic() + seconds
    while time.monotonic() < deadline:
        found = check()
        if found:
            return found
        time.sleep(.2)
    return check()


def clean_log(hub):
    return "UnicodeEncodeError" not in (Path(hub["data"]) / "hub.log").read_text(encoding="utf-8", errors="replace")


def test_clean_tree_reaches_every_string_and_key():
    tree = clean_tree({"a" + HALF: ["x" + HALF, {"b": [HALF + "\ude00"]}], "n": 1, "ok": None})
    assert tree == {"a" + FIXED: ["x" + FIXED, {"b": ["\U0001F600"]}], "n": 1, "ok": None}
    assert clean_tree("y" + HALF) == "y" + FIXED and clean_tree(5) == 5


def test_clean_tree_has_no_recursion_limit():
    root = node = []
    for _ in range(sys.getrecursionlimit() * 20):
        node.append([])
        node = node[0]
    node.append(HALF)
    clean_tree(root)
    assert node == [FIXED]


def test_login_with_half_a_pair_leaves_login_open_for_every_role(own_hub):
    st, r = own_hub["anon"].call("/api/auth/login", {"password": USER_PW, "role": "user", "name": "имя" + HALF})
    assert st == 200 and r["role"] == "user", r
    for password, role, cid in ((USER_PW, "user", "fresh-u"), (ADMIN_PW, "admin", "fresh-a"), (SUPER_PW, "super_admin", "fresh-s")):
        assert own_hub["login"](password, role, cid)
    stored = json.loads((Path(own_hub["data"]) / "secrets.json").read_text(encoding="utf-8"))
    assert any(s.get("name") == "имя" + FIXED for s in stored["sessions"].values())
    assert clean_log(own_hub)


def test_chat_title_and_message_with_half_a_pair_stay_readable(own_hub):
    user, admin = own_hub["user"], own_hub["admin"]
    st, r = admin.call("/api/threads/create", {"title": "чат" + HALF, "visibility": "shared", "llm_enabled": False, "mode": "single"})
    assert st == 200, r
    tid = r["thread"]["id"] if "thread" in r else r["id"]
    st, r = admin.call("/api/messages/send", {"thread_id": tid, "content": "МЕТКА" + HALF})
    assert st == 200, r
    for who in (user, admin, own_hub["super"]):
        st, r = who.call("/api/threads")
        assert st == 200, r
    st, r = admin.call("/api/threads")
    assert any(t["title"] == "чат" + FIXED for t in r["threads"])
    st, r = admin.call("/api/threads/" + tid)
    assert st == 200 and "МЕТКА" + FIXED in json.dumps(r, ensure_ascii=False), r
    path = Path(own_hub["data"]) / "threads.json"
    assert wait_for(lambda: path.exists() and "МЕТКА" + FIXED in path.read_text(encoding="utf-8")), "threads.json не сохранён"
    json.loads(path.read_text(encoding="utf-8"))
    assert clean_log(own_hub)


@pytest.mark.parametrize("pieces, fixed", [("половина " + HALF + " конец", "половина " + FIXED + " конец"),
                                           (["пара ", "\ud83d", "\ude00", " цела"], "пара \U0001F600 цела")])
def test_model_text_is_cleaned_while_the_stream_is_read(own_hub, pieces, fixed):
    """Ответ узла идёт потоком: половина пары приходит одной дельтой, разрезанная пара склеивается по накопленному тексту."""
    fake = FakeNode(replies=[pieces])
    try:
        node = add_agent_node(own_hub["super"], fake, "surrogate-node-%d" % abs(hash(fixed)))
        admin = own_hub["admin"]
        st, r = admin.call("/api/threads/create", {"title": "поток", "mode": "single", "node": node})
        assert st == 200, r
        tid = r["thread"]["id"] if "thread" in r else r["id"]
        st, r = admin.call("/api/execute", {"thread_id": tid, "prompt": "вопрос", "mode": "single", "target_node": node})
        assert st == 200, r

        def answer():
            st, r = admin.call("/api/threads/" + tid)
            assert st == 200, r
            thread = r.get("thread", r)
            return [m for m in thread["messages"] if m["role"] == "assistant" and m.get("content")]
        found = wait_for(answer, 20)
        assert found and found[-1]["content"] == fixed
        assert admin.call("/api/threads")[0] == 200 and clean_log(own_hub)
    finally:
        fake.close()


def test_reasoning_is_cleaned_with_the_answer(own_hub):
    fake = FakeNode(replies=[[{"reasoning_content": "думаю " + HALF}, "ответ"]])
    try:
        node = add_agent_node(own_hub["super"], fake, "surrogate-reasoning")
        admin = own_hub["admin"]
        st, r = admin.call("/api/threads/create", {"title": "рассуждения", "mode": "single", "node": node})
        assert st == 200, r
        tid = r["thread"]["id"] if "thread" in r else r["id"]
        assert admin.call("/api/execute", {"thread_id": tid, "prompt": "вопрос", "mode": "single", "target_node": node})[0] == 200

        def answer():
            thread = admin.call("/api/threads/" + tid)[1]
            return [m for m in thread.get("thread", thread)["messages"] if m["role"] == "assistant" and m.get("content")]
        found = wait_for(answer, 20)
        assert found and found[-1]["reasoning"] == "думаю " + FIXED
    finally:
        fake.close()


class Reply(io.BytesIO):
    def __enter__(self):
        return self

    def __exit__(self, *a):
        return False


MODEL_REPLY = json.dumps({"choices": [{"message": {"content": "ответ" + HALF}, "finish_reason": "stop"}]}).encode()


def test_sky_answer_is_cleaned(monkeypatch):
    monkeypatch.setattr(sky_support._API_OPENER, "open", lambda req, timeout: Reply(MODEL_REPLY))
    assert sky_support._post_json("https://sky.invalid/v1/chat/completions", {}, {}, 5)["choices"][0]["message"]["content"] == "ответ" + FIXED


def test_cognitive_answer_is_cleaned():
    adapter = adapters.OpenAICompatNode(types.SimpleNamespace(name="x"), "http://127.0.0.1:1", "m", opener=lambda req, timeout: Reply(MODEL_REPLY), reachable=lambda endpoint: None)
    assert adapter.chat("s", "u", 10, 5)[0] == "ответ" + FIXED


def test_mcp_request_is_cleaned(own_hub):
    from test_mcp_gateway import modern_body, modern_headers
    admin = own_hub["super"]
    assert admin.call("/api/mcp/admin", {"action": "enable"})[0] == 200
    token = admin.call("/api/mcp/admin", {"action": "issue", "name": "boundary", "scopes": ["read"]})[1]["token"]
    body = json.loads(modern_body("tools/list", rid="id" + HALF))
    st, r = own_hub["anon"].call("/api/mcp", body, headers=modern_headers(token, "tools/list"))
    assert st == 200 and r["id"] == "id" + FIXED, r


def test_answer_survives_a_string_that_came_past_the_boundary():
    sent = []
    handler = types.SimpleNamespace(_send_bytes=lambda body, ctype, code=200: sent.append(body))
    hs.RequestHandler._json(handler, {"a": "x" + HALF})
    assert json.loads(sent[0]) == {"a": "x?"}
    status, _, body = blackfox_mcp.Gateway._reply(200, {"a": "x" + HALF})
    assert status == 200 and json.loads(body) == {"a": "x?"}


def test_thread_store_survives_a_string_that_came_past_the_boundary(tmp_path, monkeypatch):
    monkeypatch.setattr(hs, "THREADS_FILE", tmp_path / "threads.json")
    store = hs.ThreadStore.__new__(hs.ThreadStore)
    store.lock, store.threads, store.order, store._dirty = hs.threading.RLock(), {"t": {"id": "t", "title": "x" + HALF}}, ["t"], True
    store.save()
    assert json.loads((tmp_path / "threads.json").read_text(encoding="utf-8"))["threads"][0]["title"] == "x?"


def test_stores_survive_a_string_that_came_past_the_boundary(tmp_path):
    security = SecurityStore(tmp_path)
    security.data["note"] = "x" + HALF
    security.save()
    assert json.loads((tmp_path / "secrets.json").read_text(encoding="utf-8"))["note"] == "x?"
    security.audit("event", "ip", "x" + HALF)
    assert "x?" in (tmp_path / "security.log").read_text(encoding="utf-8")
    security.fails["login"]["x" + HALF] = {"n": 1, "until": time.time() + 1000, "at": time.time()}
    security._save_lockout()
    files = hub_files.FileStore(tmp_path / "files")
    files.index["id"] = {"name": "x" + HALF}
    files._save()
    assert json.loads((tmp_path / "files" / "index.json").read_text(encoding="utf-8"))["id"]["name"] == "x?"
    manager = code_manager.CodeManager.__new__(code_manager.CodeManager)
    manager.root, manager.workspaces, manager.sessions = tmp_path, [{"name": "x" + HALF}], {}
    manager._save()
    assert json.loads((tmp_path / "workspaces.json").read_text(encoding="utf-8"))[0]["name"] == "x?"


@pytest.mark.parametrize("module", WRITERS)
def test_every_text_write_replaces_what_utf8_refuses(module):
    """Одна строка не должна закрывать запись всего файла: хранилищ много, поэтому правило проверяется по исходникам."""
    tree = ast.parse((ROOT / module).read_text(encoding="utf-8"))
    for call in ast.walk(tree):
        if not isinstance(call, ast.Call) or not isinstance(call.func, (ast.Attribute, ast.Name)):
            continue
        name = call.func.attr if isinstance(call.func, ast.Attribute) else call.func.id
        words = {k.arg: k.value.value for k in call.keywords if k.arg and isinstance(k.value, ast.Constant)}
        writing = name == "write_text" or (name == "open" and any(isinstance(a, ast.Constant) and a.value in ("a", "w") for a in call.args))
        if writing and words.get("encoding") == "utf-8":
            assert words.get("errors") == "replace", "%s:%d" % (module, call.lineno)


def test_failed_save_leaves_no_session_in_memory(tmp_path, monkeypatch):
    security = SecurityStore(tmp_path)
    good = security.create_session("user", "100.1.2.3", client_id="старый")
    before = json.dumps(security.data["ip_clients"], sort_keys=True)
    monkeypatch.setattr(security, "save", lambda: (_ for _ in ()).throw(OSError("диск полон")))
    for ip, cid in (("100.1.2.3", "новый"), ("100.9.9.9", "другой")):
        with pytest.raises(OSError):
            security.create_session("user", ip, client_id=cid)
    assert len(security.data["sessions"]) == 1 and len(security._touched) <= 1
    assert json.dumps(security.data["ip_clients"], sort_keys=True) == before
    assert security.session(good)


def test_lone_half_and_split_pair_in_clean_text():
    assert clean_text("😀") == "😀" and clean_text("😀") == "😀" and clean_text("a" + HALF) == "a" + FIXED


def strict(text):
    def refuse(token):
        raise AssertionError("не JSON: " + token)
    return json.loads(text, parse_constant=refuse)


@pytest.mark.parametrize("value", [float("nan"), float("inf"), float("-inf")])
def test_non_finite_value_from_user_does_not_break_answers(own_hub, value):
    """Браузер не разбирает NaN: одно поле в общем чате лишило бы интерфейса все роли."""
    user = own_hub["user"]
    st, r = user.call("/api/threads/create", {"title": "число", "visibility": "shared", "llm_enabled": False, "mode": "single"})
    assert st == 200, r
    tid = r["thread"]["id"] if "thread" in r else r["id"]
    assert user.call("/api/threads/meta", {"thread_id": tid, "pinned": value})[0] == 200
    for who in (user, own_hub["admin"], own_hub["super"]):
        for path in ("/api/threads", "/api/state"):
            st, r = who.call(path, raw=True)
            assert st == 200
            strict(r.decode("utf-8") if isinstance(r, bytes) else r)
    path = Path(own_hub["data"]) / "threads.json"
    assert wait_for(lambda: path.exists() and tid in path.read_text(encoding="utf-8"))
    strict(path.read_text(encoding="utf-8"))


def nested(levels):
    return json.loads("[" * levels + "]" * levels)


@pytest.mark.parametrize("field", ["title", "council", "aml", "plan"])
def test_deep_value_from_user_does_not_break_the_list(own_hub, field):
    """Чат записывался раньше падения copy.deepcopy, и список закрывался всем ролям даже после перезапуска."""
    st, r = own_hub["user"].call("/api/threads/create", {"visibility": "shared", field: nested(600)})
    assert st == 400, r
    for who in (own_hub["user"], own_hub["admin"], own_hub["super"]):
        assert who.call("/api/threads")[0] == 200 and who.call("/api/state")[0] == 200


def test_very_deep_body_is_refused(own_hub):
    user, levels = own_hub["user"], 5000
    data = ('{"title": ' + "[" * levels + "]" * levels + "}").encode()
    req = urllib.request.Request(user.base + "/api/threads/create", data=data, headers={"Content-Type": "application/json", "X-BF-Client-Id": user.cid, "X-BF-Auth": user.token})
    with pytest.raises(urllib.error.HTTPError) as caught:
        urllib.request.urlopen(req, context=user.ctx, timeout=30)
    assert caught.value.code == 400


@pytest.mark.parametrize("path,body", [("/api/threads/create", {"title": ["список"]}), ("/api/threads/create", {"mode": {"a": 1}}), ("/api/threads/create", {"node": 5})])
def test_thread_fields_must_be_strings(own_hub, path, body):
    assert own_hub["user"].call(path, body)[0] == 400


def test_old_deep_record_does_not_close_the_list(monkeypatch):
    item = {"id": "x", "title": "t"}
    monkeypatch.setattr(hs.threads, "summaries", lambda ids=None: [item])
    monkeypatch.setattr(hs.threads, "get", lambda tid: item)
    monkeypatch.setattr(hs, "can_view_thread", lambda *a: True)
    real = hs.public_thread

    def deep(*a, **k):
        raise RecursionError
    monkeypatch.setattr(hs, "public_thread", deep)
    assert hs.visible_thread_summaries("user", "u") == []
    monkeypatch.setattr(hs, "public_thread", real)


def test_answer_survives_a_number_that_came_past_the_boundary():
    sent = []
    handler = types.SimpleNamespace(_send_bytes=lambda body, ctype, code=200: sent.append(body))
    hs.RequestHandler._json(handler, {"a": float("nan"), "b": [float("inf")], "c": 1.5})
    assert strict(sent[0].decode("utf-8")) == {"a": None, "b": [None], "c": 1.5}
