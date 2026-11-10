"""OpenCode Go в Студии: подключение ключом и галочками, заголовки, запреты, вычистка секретов."""
import json
import re
import threading
import types
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

import pytest

from test_studio import ADMIN, FakeLlm, SUPER, act, answers, delta, done, lab, llm_server, new_chat, rt, seat, send, sse      # noqa: F401 (lab, llm_server — фикстуры)

CATALOG = [{"id": "deepseek-v4-pro", "name": "DeepSeek V4 Pro", "modalities": {"input": ["text"]}, "cost": {"text": {"input": {"price": 0.66}, "output": {"price": 2.2}}},
            "capabilities": {"reasoning": {"supported": True, "effort": ["high", "max"]}}},
           {"id": "gpt-6-luna", "name": "GPT 6 Luna", "modalities": {"input": ["text", "image/png"]}, "cost": {"text": {"input": {"price": 0.1}, "output": {"price": 0.4}}},
            "capabilities": {"reasoning": {"supported": True, "effort": ["none", "low", "high"]}}},
           {"id": "minimax-m3", "name": "MiniMax M3", "modalities": {"input": ["text"]}, "cost": {"text": {"input": {"price": 0.3}, "output": {"price": 1.2}}},
            "capabilities": {"reasoning": {"supported": True}}},
           {"id": "beam-free", "name": "Beam Free", "modalities": {"input": ["text"]}, "cost": {"text": {"input": {"price": 0}, "output": {"price": 0}}}, "capabilities": {}},
           {"id": "iceman-contributor-free", "name": "Iceman", "cost": {"text": {"input": {"price": 0}, "output": {"price": 0}}}},
           {"id": "muse-spark-1.3-contributor", "name": "Muse", "cost": {"text": {"input": {"price": 0.1}, "output": {"price": 1}}}},
           {"id": "new-gift", "name": "Без цены"}, "мусор"]
KEY = "go-key-12345"


class FakeGo(BaseHTTPRequestHandler):
    """Ведёт себя как настоящий Go: имя HTTP-библиотеки — 403, без заголовка сессии — 400, чужой ключ — 401 (сверено с opencode.ai 06.11.2026)."""
    posts, gets = [], []

    def log_message(self, *a):
        pass

    def reply(self, status, data):
        raw = json.dumps(data).encode()
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(raw)))
        self.end_headers()
        self.wfile.write(raw)

    def do_GET(self):
        FakeGo.gets.append(dict(self.headers))
        if self.headers.get("User-Agent", "").startswith("Python-urllib"):
            return self.reply(403, {"error": {"message": "generic client"}})
        self.reply(200, {"object": "list", "data": CATALOG})

    def do_POST(self):
        body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        FakeGo.posts.append((body, dict(self.headers)))
        if not self.headers.get("x-opencode-session"):
            return self.reply(400, {"type": "error", "error": {"type": "MissingSessionID", "message": "Request is missing x-opencode-session"}})
        if self.headers.get("Authorization") != "Bearer " + KEY:
            return self.reply(401, {"error": {"type": "authentication_error", "message": "Invalid credential"}})
        sse(self, delta("Ответ Go"), json.dumps({"choices": [], "usage": {"prompt_tokens": 7, "completion_tokens": 3}}), "[DONE]")


@pytest.fixture
def go(monkeypatch):
    FakeGo.posts, FakeGo.gets = [], []
    server = ThreadingHTTPServer(("127.0.0.1", 0), FakeGo)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    monkeypatch.setattr(rt, "GO_URL", "http://127.0.0.1:%d/v1" % server.server_port)
    monkeypatch.setattr(rt, "PAID_URL", "http://127.0.0.1:%d/paid/v1" % server.server_port)
    yield rt.GO_URL
    server.shutdown()


def go_chat(lab, row):
    return new_chat(lab, [seat("g", engine="own:" + row["id"], name=row["name"])])


def test_catalog_offers_only_paid_models_that_keep_data_private(lab, go):
    reply = act(lab, "go_catalog")
    assert [m["id"] for m in reply["catalog"]] == ["deepseek-v4-pro", "gpt-6-luna", "minimax-m3"]
    luna = reply["catalog"][1]
    assert luna["vision"] is True and luna["efforts"] == ["low", "high"] and luna["price_in"] == 0.1
    assert reply["catalog"][2]["efforts"] == [] and not FakeGo.gets[0]["User-Agent"].startswith("Python-urllib")


def test_connect_saves_models_and_answers_with_required_headers(lab, go):
    reply = act(lab, "go_connect", key=" " + KEY + "\n", models=["deepseek-v4-pro", "gpt-6-luna"])
    assert KEY not in json.dumps(reply, ensure_ascii=False)
    rows = reply["own_models"]
    assert [(r["model"], r["go"], r["has_key"]) for r in rows] == [("deepseek-v4-pro", True, True), ("gpt-6-luna", True, True)]
    entry = next(m for m in reply["models"] if m["engine"] == "own:" + rows[0]["id"])
    assert entry["side"] == "go" and entry["efforts"] == ["high", "max"] and entry["vision"] is False
    chat = new_chat(lab, [seat("g", engine="own:" + rows[0]["id"], name="DS", effort="max")])
    send(lab, chat, "привет")
    assert answers(done(lab, chat))["DS"] == "Ответ Go"
    body, headers = FakeGo.posts[0]
    assert body["model"] == "deepseek-v4-pro" and body["reasoning_effort"] == "max"
    assert body["stream_options"] == {"include_usage": True} and body["max_tokens"] == rt.GO_MAX_TOKENS
    assert headers["User-Agent"] == rt.USER_AGENT and headers["Authorization"] == "Bearer " + KEY
    assert re.fullmatch(r"ses_[0-9a-f]{32}", headers["x-opencode-session"]) and chat["id"] not in headers["x-opencode-session"]


def test_session_is_stable_inside_chat_and_differs_between_chats(lab, go):
    row = act(lab, "go_connect", key=KEY, models=["minimax-m3"])["own_models"][0]
    first, second = go_chat(lab, row), go_chat(lab, row)
    for chat in (first, first, second):
        send(lab, chat, "x")
        done(lab, chat)
    ids = [headers["x-opencode-session"] for _, headers in FakeGo.posts]
    assert ids[0] == ids[1] != ids[2]


def test_server_error_text_reaches_user_and_usage_is_counted(lab, go):
    calls = []
    lab.deps.record_usage = lambda *a: calls.append(a)
    row = act(lab, "go_connect", key="wrong-key-000", models=["minimax-m3"])["own_models"][0]
    chat = go_chat(lab, row)
    send(lab, chat, "x")
    text = json.dumps(done(lab, chat), ensure_ascii=False)
    assert "HTTP 401" in text and "Invalid credential" in text
    act(lab, "go_connect", key=KEY, models=["minimax-m3"])
    send(lab, chat, "x")
    done(lab, chat)
    assert calls[-1][3:] == (7, 3, True)


def test_go_counts_as_cloud_and_gets_redacted_text(lab, go):
    lab.deps.redact = lambda text: text.replace("секрет", "[скрыто]")
    row = act(lab, "go_connect", key=KEY, models=["minimax-m3"])["own_models"][0]
    chat = go_chat(lab, row)
    assert rt.OwnProvider(lab.s, types.SimpleNamespace(engine="own:" + row["id"])).cloud
    assert not rt.local_url("https://opencode.ai/inference/go/openai/v1", lab.deps.host_trusted)
    send(lab, chat, "мой секрет")
    done(lab, chat)
    assert "секрет" not in json.dumps(FakeGo.posts[0][0], ensure_ascii=False)


def test_reconnect_keeps_ids_replaces_key_and_drops_unticked(lab, go):
    local = act(lab, "own_save", name="Локальная", url="http://127.0.0.1:9/v1", key="local-key")["own_models"][0]["id"]
    rows = act(lab, "go_connect", key="old-key-0001", models=["deepseek-v4-pro", "minimax-m3"])["own_models"]
    keep = next(r for r in rows if r["model"] == "minimax-m3")
    drop = next(r for r in rows if r["model"] == "deepseek-v4-pro")
    after = act(lab, "go_connect", key=KEY, models=["minimax-m3", "gpt-6-luna"])["own_models"]
    ids = {r["model"]: r["id"] for r in after if r["go"]}
    assert ids["minimax-m3"] == keep["id"] and "deepseek-v4-pro" not in ids
    assert drop["id"] not in lab.s.own.keys and lab.s.own.keys[keep["id"]] == KEY and lab.s.own.keys[local] == "local-key"
    assert any(r["id"] == local for r in after)
    act(lab, "go_connect", models=["minimax-m3"])          # ключ уже сохранён: поле можно оставить пустым
    assert lab.s.own.keys[keep["id"]] == KEY
    assert [r["id"] for r in act(lab, "go_connect", models=[])["own_models"]] == [local]
    assert keep["id"] not in lab.s.own.keys


@pytest.mark.parametrize("key, models", [("", ["minimax-m3"]), (KEY, ["beam-free"]), (KEY, ["muse-spark-1.3-contributor"]), (KEY, ["нет-такой"]), (KEY, "minimax-m3"),
                                         ("ключ-кириллицей", ["minimax-m3"]), ("go key\r\nX: 1", ["minimax-m3"]), (KEY, ["minimax-m3", 5, None] * 30)])
def test_connect_refuses_bad_input_and_changes_nothing(lab, go, key, models):
    assert lab.s.handle("go_connect", {"key": key, "models": models}, SUPER)[0] == 400
    assert lab.s.own.public() == [] and lab.s.own.keys == {}


def test_blocked_models_stay_blocked_through_plain_form(lab, go):
    for model in ("beam-free", "muse-spark-1.3-contributor", ""):
        assert lab.s.handle("own_save", {"name": "x", "url": rt.GO_URL, "model": model, "key": KEY}, SUPER)[0] == 400
    assert act(lab, "own_save", name="Форма", url=rt.GO_URL, model="minimax-m3", key=KEY)["own_models"][0]["go"] is True


def test_connect_counts_against_model_limit(lab, go):
    for i in range(49):
        act(lab, "own_save", name="М%d" % i, url="http://127.0.0.1:9/v1")
    assert lab.s.handle("go_connect", {"key": KEY, "models": ["minimax-m3", "gpt-6-luna"]}, SUPER)[0] == 400
    assert len(lab.s.own.public()) == 49


def test_connect_needs_owner_and_password(lab):
    assert lab.s.required("go_connect", {}, "super") == "stepup" and lab.s.required("go_catalog", {}, "super") == "super"


def test_subscription_is_for_owner_only(lab, go):
    row = act(lab, "go_connect", key=KEY, models=["minimax-m3"])["own_models"][0]
    local = act(lab, "own_save", name="Локальная", url="http://127.0.0.1:9/v1")["own_models"][-1]
    engine = "own:" + row["id"]
    assert engine in [m["engine"] for m in lab.s.model_list(SUPER, refresh=False)]
    seen = [m["engine"] for m in lab.s.model_list(ADMIN, refresh=False)]
    assert engine not in seen and "own:" + local["id"] in seen
    assert lab.s.is_allowed_engine(SUPER)(engine) and not lab.s.is_allowed_engine(ADMIN)(engine) and lab.s.is_allowed_engine(ADMIN)("own:" + local["id"])
    chat = act(lab, "chat_create", ADMIN, participants=[seat("a")])["chat"]
    assert lab.s.handle("chat_update", {"id": chat["id"], "participants": [seat("g", engine=engine)]}, ADMIN)[0] in (403, 404)


def test_catalog_failure_is_reported(lab, monkeypatch):
    monkeypatch.setattr(rt, "GO_URL", "http://127.0.0.1:9/v1")
    assert lab.s.handle("go_catalog", {}, SUPER)[0] == 502


def test_other_own_models_get_no_go_fields(lab, llm_server):
    mid = act(lab, "own_save", name="М", url=llm_server)["own_models"][0]["id"]
    chat = new_chat(lab, [seat("m", engine="own:" + mid, name="М")])
    send(lab, chat, "x")
    done(lab, chat)
    assert not {"max_tokens", "stream_options"} & set(FakeLlm.seen[0][0])
    assert next(m for m in lab.s.model_list(SUPER, refresh=False) if m["engine"] == "own:" + mid)["side"] == "own"


def test_probe_introduces_itself_so_go_does_not_refuse_it(lab, go):
    assert act(lab, "own_probe", url=go)["ok"] is True


# ---- оплата по токенам ------------------------------------------------------------------------------------------------
def test_paid_plan_is_separate_group_with_same_headers(lab, go):
    reply = act(lab, "go_connect", plan="paid", key=KEY, models=["minimax-m3"])
    row = reply["own_models"][0]
    assert row["plan"] == "paid" and row["go"] is True and row["url"] == rt.PAID_URL
    assert next(m for m in reply["models"] if m["engine"] == "own:" + row["id"])["side"] == "paid"
    chat = go_chat(lab, row)
    send(lab, chat, "x")
    assert answers(done(lab, chat))[row["name"]] == "Ответ Go"
    body, headers = FakeGo.posts[0]
    assert headers["x-opencode-session"] and headers["User-Agent"] == rt.USER_AGENT and body["max_tokens"] == rt.GO_MAX_TOKENS and body["stream_options"]


def test_plans_do_not_touch_each_other_and_share_key(lab, go):
    first = act(lab, "go_connect", key=KEY, models=["minimax-m3"])["own_models"][0]
    rows = act(lab, "go_connect", plan="paid", models=["gpt-6-luna"])["own_models"]            # ключ берётся от Go
    paid = next(r for r in rows if r["plan"] == "paid")
    assert len(rows) == 2 and lab.s.own.keys[paid["id"]] == KEY
    after = act(lab, "go_connect", plan="paid", models=[])["own_models"]
    assert [r["id"] for r in after] == [first["id"]] and lab.s.own.keys[first["id"]] == KEY


def test_same_model_in_both_plans_keeps_two_rows(lab, go):
    act(lab, "go_connect", key=KEY, models=["minimax-m3"])
    assert act(lab, "go_catalog", plan="paid")["connected"] == []
    rows = act(lab, "go_connect", plan="paid", models=["minimax-m3"])["own_models"]
    assert sorted(r["plan"] for r in rows) == ["go", "paid"] and rows[0]["id"] != rows[1]["id"]
    assert act(lab, "go_catalog", plan="paid")["connected"] == ["minimax-m3"]


@pytest.mark.parametrize("action", ["go_catalog", "go_connect"])
def test_unknown_plan_is_refused(lab, go, action):
    assert lab.s.handle(action, {"plan": "другой", "key": KEY, "models": []}, SUPER)[0] == 400


def test_paid_plan_is_owner_only_and_cloud(lab, go):
    row = act(lab, "go_connect", plan="paid", key=KEY, models=["minimax-m3"])["own_models"][0]
    assert not lab.s.is_allowed_engine(ADMIN)("own:" + row["id"])
    assert "own:" + row["id"] not in [m["engine"] for m in lab.s.model_list(ADMIN, refresh=False)]
    assert rt.OwnProvider(lab.s, types.SimpleNamespace(engine="own:" + row["id"])).cloud


def test_paid_form_blocks_free_models_too(lab, go):
    assert lab.s.handle("own_save", {"name": "x", "url": rt.PAID_URL, "model": "beam-free", "key": KEY}, SUPER)[0] == 400


def test_real_addresses():
    assert rt.opencode_plan("https://opencode.ai/inference/go/openai/v1") == "go" and rt.opencode_plan("https://opencode.ai/inference/openai/v1") == "paid"
    assert rt.opencode_plan("https://api.example.com/v1") == ""
