"""Консоль вкладки «Терминал» (console_jobs.py + /api/console/*): задания к локальным узлам и облачным агентам.

Сквозные тесты идут на копии хаба (фикстура `hub`) с узлом-заглушкой — маленьким OpenAI-совместимым сервером
в этом же процессе. Общий хаб тестов меняют и другие файлы: свои узлы и настройки Sky возвращаем в finally.
"""
import http.server
import json
import sys
import threading
import time
import uuid
from pathlib import Path

import pytest

sys.path.insert(0, str(Path(__file__).resolve().parent.parent))
import console_jobs as cj  # noqa: E402
from conftest import ADMIN_PW, USER_PW, Client, _spawn, free_port, wait_port  # noqa: E402

SUPER_PW = "TestSuperAdmin1"


# ---- хранилище заданий (без хаба) ------------------------------------------------------

SPEC = {"target": "node:a", "side": "local", "name": "A", "avatar": "💻", "color": "#fff", "model": "m"}


def test_store_lifecycle_and_limits():
    st = cj.JobStore()
    a, b = st.create([SPEC, dict(SPEC, target="sky:b", side="cloud")], "u1", "Админ", "grp")
    assert a["status"] == "running" and a["group"] == b["group"] == "grp" and a["by"] == "Админ" and a["id"] != b["id"]
    assert set(a) == set(cj.PUBLIC) and not any(k.startswith("_") for k in a)
    assert st.running() == 2 and st.event(a["id"]) is not None
    assert st.progress(a["id"], "x" * 70000, "r" * 30000)
    cur = st.get([a["id"]])[0]
    assert len(cur["content"]) == cj.LIMITS["content"] and cur["content"].endswith("…")          # ответ — с начала
    assert len(cur["reasoning"]) == cj.LIMITS["reasoning"] and cur["reasoning"].startswith("…")  # рассуждения — хвост
    assert cur["first_token_ms"] is not None
    assert st.finish(a["id"], "done", content="готово", tokens_out="7", latency_ms=None, truncated=1)
    done = st.get([a["id"]])[0]
    assert done["status"] == "done" and done["content"] == "готово" and done["tokens_out"] == 7 and done["truncated"] is True
    assert done["latency_ms"] is not None and done["finished"]
    assert not st.progress(a["id"], "поздно") and not st.finish(a["id"], "error", error="поздно")  # завершённое не меняется
    assert st.get([a["id"]])[0]["content"] == "готово" and st.event(a["id"]) is None
    with pytest.raises(ValueError):
        st.finish(b["id"], "running")


def test_store_cancel_respects_owner():
    st = cj.JobStore()
    j = st.create([SPEC], "owner", "Я")[0]
    ev = st.event(j["id"])
    assert st.cancel([j["id"]], owner="someone-else") == 0 and not ev.is_set()
    assert st.cancel([j["id"], j["id"], "nope"], owner="owner") == 1 and ev.is_set()
    cur = st.get([j["id"]])[0]
    assert cur["status"] == "cancelled" and cur["error"] == "остановлено"
    assert st.cancel([j["id"]]) == 0                                       # уже остановлено
    assert not st.finish(j["id"], "done", content="поздний ответ")         # поток, получивший флаг, ничего не меняет
    assert st.get([j["id"]], owner="someone-else") == [] and st.get([j["id"]], owner="owner")


def test_store_running_cap_is_atomic():
    st = cj.JobStore(max_running=3)
    st.create([SPEC, SPEC], "u", "")
    with pytest.raises(cj.Busy):
        st.create([SPEC, SPEC], "u", "")
    assert len(st) == 2 and st.running() == 2                              # из пачки не создано ни одного
    assert len(st.create([SPEC], "u", "")) == 1


def test_store_ttl_cap_and_recent():
    now = [1000.0]
    st = cj.JobStore(max_jobs=5, ttl_s=60, clock=lambda: now[0])
    old = st.create([SPEC], "u", "")[0]
    keep_running = st.create([SPEC], "u", "")[0]
    st.finish(old["id"], "done")
    now[0] += 61
    assert st.get([old["id"]]) == [] and st.get([keep_running["id"]])     # завершённое старше TTL удалено, идущее — нет
    ids = []
    for i in range(6):
        j = st.create([dict(SPEC, name="n%d" % i)], "u" if i % 2 else "v", "")[0]
        st.finish(j["id"], "done")
        ids.append(j["id"])
    assert len(st) == 5 and st.get([keep_running["id"]])                  # сверх лимита уходят старые завершённые
    assert st.get([ids[0]]) == [] and st.get([ids[-1]])
    mine = st.recent("u", 2)
    assert [j["name"] for j in mine] == ["n3", "n5"]                        # свои, от старых к новым


# ---- заглушка OpenAI-совместимого сервера ------------------------------------------------

class Stub:
    def __init__(self):
        self.payloads = []
        self.release = threading.Event()
        stub = self

        class Handler(http.server.BaseHTTPRequestHandler):
            def log_message(self, *args):
                pass

            def _send_json(self, obj, code=200):
                raw = json.dumps(obj, ensure_ascii=False).encode("utf-8")
                self.send_response(code)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(raw)))
                self.end_headers()
                self.wfile.write(raw)

            def do_GET(self):
                if self.path.startswith("/v1/models"):
                    return self._send_json({"data": [{"id": "stub-model"}]})
                self._send_json({"error": "nope"}, 404)

            def do_POST(self):
                p = json.loads(self.rfile.read(int(self.headers.get("Content-Length") or 0)) or b"{}")
                stub.payloads.append(p)
                text = " ".join(str(m.get("content") or "") for m in p.get("messages") or [] if m.get("role") == "user")
                if not p.get("stream"):                     # так отвечает «облако» (openai_compat в Sky)
                    return self._send_json({"model": p.get("model"), "usage": {"prompt_tokens": 11, "completion_tokens": 3},
                                            "choices": [{"message": {"role": "assistant", "content": "облако-ответ"}}]})
                self.send_response(200)
                self.send_header("Content-Type", "text/event-stream")
                self.end_headers()

                def chunk(delta, finish=None):
                    self.wfile.write(("data: " + json.dumps({"choices": [{"delta": delta, "finish_reason": finish}]}) + "\n\n").encode())
                    self.wfile.flush()
                try:
                    if "PARTIAL" in text:
                        chunk({"reasoning_content": "думаю"})
                        chunk({"content": "часть-1 "})
                        stub.release.wait(20)
                        chunk({"content": "часть-2"})
                    elif "SLOW" in text:
                        chunk({"content": "начало "})
                        for _ in range(150):
                            time.sleep(0.2)
                            chunk({"content": "."})
                    else:
                        chunk({"reasoning_content": "мысль"})
                        chunk({"content": "ответ-заглушки"})
                    chunk({}, "stop")
                    self.wfile.write(b"data: [DONE]\n\n")
                except OSError:
                    pass                                     # хаб оборвал запрос (отмена)

        self.server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        self.server.daemon_threads = True
        self.port = self.server.server_port
        threading.Thread(target=self.server.serve_forever, daemon=True).start()

    def endpoint(self):
        return "http://127.0.0.1:%d/v1/chat/completions" % self.port

    def close(self):
        self.release.set()
        self.server.shutdown()
        self.server.server_close()


@pytest.fixture(scope="module")
def stub():
    s = Stub()
    yield s
    s.close()


def add_node(admin, name, endpoint, **extra):
    st, r = admin.call("/api/node/add", {"name": name, "endpoint": endpoint, "model": "stub-model", "telemetry": {"type": "none"}})
    assert st == 200, r
    if extra:
        assert admin.call("/api/node/update", dict({"node_key": r["key"]}, **extra))[0] == 200
    return r["key"]


@pytest.fixture
def nodes(hub, stub):
    admin = hub["admin"]
    keys = {"stub": add_node(admin, "Console Stub", stub.endpoint()),
            "off": add_node(admin, "Console Off", stub.endpoint(), enabled=False)}
    yield keys
    for k in keys.values():
        admin.call("/api/node/delete", {"node_key": k})


def ask(client, targets, prompt="привет", **kw):
    return client.call("/api/console/ask", dict({"targets": targets, "prompt": prompt}, **kw))


def jobs(client, ids=None):
    st, r = client.call("/api/console/jobs" + ("?ids=" + ",".join(ids) if ids else ""))
    assert st == 200, r
    return r["jobs"]


def wait_jobs(client, ids, pred, timeout=30):
    end = time.time() + timeout
    last = []
    while time.time() < end:
        last = jobs(client, ids)
        if len(last) == len(ids) and pred(last):
            return last
        time.sleep(0.15)
    pytest.fail("задания не дошли до нужного состояния: %s" % json.dumps(last, ensure_ascii=False)[:1500])


def finished(js):
    return all(j["status"] != "running" for j in js)


# ---- роли и проверки ----------------------------------------------------------------------

def test_console_requires_admin(hub, nodes):
    user, anon = hub["user"], hub["anon"]
    assert ask(user, ["node:" + nodes["stub"]])[0] == 403
    assert user.call("/api/console/cancel", {"ids": ["j1"]})[0] == 403
    assert user.call("/api/console/jobs")[0] == 403
    assert anon.call("/api/console/jobs")[0] == 401
    assert ask(anon, ["node:" + nodes["stub"]])[0] == 401


def test_ask_validation(hub, nodes):
    admin, t = hub["admin"], ["node:" + nodes["stub"]]
    bad = [
        ask(admin, []), ask(admin, "node:x"), ask(admin, [5]), ask(admin, ["node:%d" % i for i in range(25)]),
        ask(admin, t, prompt=""), ask(admin, t, prompt="   "), ask(admin, t, prompt="x" * 20001), ask(admin, t, prompt=None),
        ask(admin, t, system="s" * 4001), ask(admin, t, system=5),
        ask(admin, t, max_tokens=15), ask(admin, t, max_tokens=8001), ask(admin, t, max_tokens="100"), ask(admin, t, max_tokens=True),
        ask(admin, t, group="x" * 41), ask(admin, t, group="<b>"),
    ]
    assert [s for s, _ in bad] == [400] * len(bad), bad
    for target in ("node:no-such-node", "sky:no_such_agent", "bogus", "sky:", ""):
        st, r = ask(admin, [target])
        assert st == 400 and "неизвестная цель" in r["error"], (target, r)
    # почтовый ящик и доска NeuroLaB отвечают не сразу — консоль их не ждёт
    for agent in ("antigravity", "neurolab"):
        st, r = ask(admin, ["sky:" + agent])
        assert st == 400 and "Sky" in r["error"], r
    assert admin.call("/api/console/cancel", {"ids": []})[0] == 400
    assert admin.call("/api/console/cancel", {"ids": "j1,j2"})[1] == {"cancelled": 0}


def test_disabled_node_is_error_job(hub, nodes):
    st, r = ask(hub["admin"], ["node:" + nodes["off"]])
    assert st == 200 and r["jobs"][0]["status"] == "error"
    j = jobs(hub["admin"], [r["jobs"][0]["id"]])[0]
    assert j["status"] == "error" and "выключен" in j["error"] and j["side"] == "local" and j["finished"]


def test_stub_node_streams_and_finishes(hub, nodes, stub):
    admin = hub["admin"]
    stub.release.clear()
    marker = "PARTIAL-" + uuid.uuid4().hex[:8]
    st, r = ask(admin, ["node:" + nodes["stub"]], prompt=marker, system="Ты — тестовый узел.", max_tokens=321, group="g-test")
    assert st == 200 and r["group"] == "g-test" and r["jobs"][0]["target"] == "node:" + nodes["stub"], r
    jid = r["jobs"][0]["id"]
    # потоковый ответ виден до завершения
    part = wait_jobs(admin, [jid], lambda js: js[0]["content"] == "часть-1")[0]
    assert part["status"] == "running" and part["reasoning"] == "думаю" and part["first_token_ms"] is not None
    stub.release.set()
    j = wait_jobs(admin, [jid], finished)[0]
    assert j["status"] == "done" and j["content"] == "часть-1 часть-2" and j["reasoning"] == "думаю", j
    assert j["name"] == "Console Stub" and j["model"] == "stub-model" and j["by"] == "Админ" and j["side"] == "local"
    assert j["latency_ms"] >= 0 and j["tokens_out"] >= 2 and j["created"] and j["finished"]
    sent = next(p for p in stub.payloads if marker in json.dumps(p, ensure_ascii=False))
    assert sent["stream"] is True and sent["max_tokens"] == 321
    assert [m["role"] for m in sent["messages"]] == ["system", "user"] and sent["messages"][0]["content"].endswith("Ты — тестовый узел.")
    assert "BlackFox AI Workstation" in sent["messages"][0]["content"]
    # без ids — последние свои задания
    assert jid in [x["id"] for x in jobs(admin)]
    # журнал: кто и кому, но без текста запроса
    events = admin.call("/api/security/audit", {"limit": 300})[1]["events"]
    asks = [e for e in events if e["event"] == "console_ask"]
    assert asks and any(nodes["stub"] in e["detail"] for e in asks)
    assert marker not in json.dumps(events, ensure_ascii=False)


def test_cancel_running_job(hub, nodes):
    admin = hub["admin"]
    st, r = ask(admin, ["node:" + nodes["stub"]], prompt="SLOW please")
    jid = r["jobs"][0]["id"]
    wait_jobs(admin, [jid], lambda js: js[0]["content"].startswith("начало"))
    st, r = admin.call("/api/console/cancel", {"ids": [jid]})
    assert st == 200 and r == {"cancelled": 1}
    j = jobs(admin, [jid])[0]
    assert j["status"] == "cancelled" and j["content"].startswith("начало") and j["finished"]
    time.sleep(1.0)
    assert jobs(admin, [jid])[0]["status"] == "cancelled"                  # поздний ответ потока статус не меняет
    assert admin.call("/api/console/cancel", {"ids": [jid]})[1] == {"cancelled": 0}


def test_group_of_independent_targets(hub, nodes):
    admin = hub["admin"]
    st, r = ask(admin, ["node:" + nodes["stub"], "node:" + nodes["off"], "sky:gpt_api", "node:" + nodes["stub"]], prompt="всем")
    assert st == 200 and len(r["jobs"]) == 3                               # повтор цели — одно задание
    ids = [x["id"] for x in r["jobs"]]
    js = wait_jobs(admin, ids, finished)
    assert len({j["group"] for j in js}) == 1
    by_target = {j["target"]: j for j in js}
    assert by_target["node:" + nodes["stub"]]["status"] == "done" and by_target["node:" + nodes["stub"]]["content"] == "ответ-заглушки"
    assert by_target["node:" + nodes["off"]]["status"] == "error"
    assert by_target["sky:gpt_api"]["status"] == "error" and by_target["sky:gpt_api"]["side"] == "cloud"


def test_running_cap_429(hub, nodes):
    admin = hub["admin"]
    ids = []
    try:
        for i in range(cj.MAX_RUNNING):
            st, r = ask(admin, ["node:" + nodes["stub"]], prompt="SLOW %d" % i)
            assert st == 200, r
            ids.append(r["jobs"][0]["id"])
        st, r = ask(admin, ["node:" + nodes["stub"]], prompt="SLOW лишний")
        assert st == 429 and "одновременно" in r["error"], r
    finally:
        admin.call("/api/console/cancel", {"ids": ids})
    assert all(j["status"] == "cancelled" for j in jobs(admin, ids))
    assert ask(admin, ["node:" + nodes["off"]])[0] == 200                  # места освободились


# ---- облако (Sky) -------------------------------------------------------------------------

def sky_settings(admin):
    st, r = admin.call("/api/sky/status")
    assert st == 200, r
    return r["settings"]


def test_sky_targets_follow_sky_rules(hub, stub):
    admin = hub["admin"]
    original = sky_settings(admin)
    assert original["enabled"] is False
    try:
        st, r = ask(admin, ["sky:gpt_api"])
        j = jobs(admin, [r["jobs"][0]["id"]])[0]
        assert j["status"] == "error" and "облако выключено" in j["error"]
        agents = original["agents"] + [{"id": "console_stub", "name": "Облако-заглушка", "provider": "openai_compat", "enabled": True,
                                        "model": "stub-cloud", "base_url": "http://127.0.0.1:%d/v1" % stub.port, "max_tokens": 4000}]
        st, r = admin.call("/api/settings", {"sky": {"enabled": True, "agents": agents}})
        assert st == 200, r
        st, r = ask(admin, ["sky:gpt_api"])
        assert "нейросеть не подключена" in jobs(admin, [r["jobs"][0]["id"]])[0]["error"]
        # готовый агент: запрос уходит через вычистку секретов Sky; max_tokens облака — из карточки агента
        secret = "sk-ant-" + uuid.uuid4().hex + "abcdef"
        marker = "CLOUD-" + uuid.uuid4().hex[:8]
        st, r = ask(admin, ["sky:console_stub"], prompt="%s ключ %s" % (marker, secret), system="свой системный token=%s" % secret, max_tokens=500)
        assert st == 200, r
        j = wait_jobs(admin, [r["jobs"][0]["id"]], finished)[0]
        assert j["status"] == "done" and j["content"] == "облако-ответ" and j["side"] == "cloud", j
        assert j["tokens_in"] == 11 and j["tokens_out"] == 3 and "скрыто секретов" in j["note"]
        sent = next(p for p in stub.payloads if marker in json.dumps(p, ensure_ascii=False))
        assert secret not in json.dumps(sent, ensure_ascii=False) and sent["max_tokens"] == 4000
        assert sent["messages"][0]["role"] == "system" and "свой системный" in sent["messages"][0]["content"]
        assert "BlackFox AI Workstation" in sent["messages"][0]["content"]
        ledger = admin.call("/api/sky/ledger")[1]["entries"]
        assert any(e.get("agent") == "console_stub" and e.get("origin") == "console" and e.get("user") == "Админ" for e in ledger)
        # выключили облако целиком — даже готовый агент не вызывается
        assert admin.call("/api/settings", {"sky": {"enabled": False}})[0] == 200
        st, r = ask(admin, ["sky:console_stub"])
        assert "облако выключено" in jobs(admin, [r["jobs"][0]["id"]])[0]["error"]
    finally:
        assert admin.call("/api/settings", {"sky": original})[0] == 200
    assert sky_settings(admin)["agents"] == original["agents"]


# ---- роли admin / super_admin на отдельной копии хаба ---------------------------------------

@pytest.fixture(scope="module")
def tier_hub(tmp_path_factory, stub):
    """Отдельный хаб с паролем супер-админа: admin и super_admin — разные роли (общий хаб тестов не трогаем)."""
    data = tmp_path_factory.mktemp("tierhub")
    port = free_port()
    proc = _spawn(["hub_server.py", str(port)], {"BLACKFOX_DATA": str(data)}, data / "hub.log")
    try:
        assert wait_port(port), (data / "hub.log").read_text(encoding="utf-8")
        base = "http://127.0.0.1:%d" % port
        st, r = Client(base).call("/api/auth/setup", {"admin_password": ADMIN_PW, "user_password": USER_PW})
        assert st == 200, r
        root = Client(base, token=r["token"], cid="tier-root")
        st, r = root.call("/api/auth/password", {"which": "super_admin", "new_password": SUPER_PW, "current_password": ADMIN_PW})
        assert st == 200, r

        def login(pw, role, cid, name):
            who = Client(base, cid=cid)
            st, r = who.call("/api/auth/login", {"password": pw, "role": role, "name": name})
            assert st == 200 and r["role"] == role, r
            who.token = r["token"]
            who.password = pw          # повторный пароль (step-up) клиент даёт сам, как интерфейс
            return who
        sup = login(SUPER_PW, "super_admin", "tier-super", "Супер")
        yield {"base": base, "data": data, "super": sup, "admin": login(ADMIN_PW, "admin", "tier-admin", "Админ-2"),
               "user": login(USER_PW, "user", "tier-user", "Юзер"), "node": add_node(sup, "Tier Stub", stub.endpoint())}
    finally:
        proc.kill()


def test_jobs_visibility_between_admins(tier_hub):
    sup, admin, node = tier_hub["super"], tier_hub["admin"], "node:" + tier_hub["node"]
    st, r = ask(admin, [node], prompt="SLOW от админа")
    assert st == 200, r
    mine = r["jobs"][0]["id"]
    st, r = ask(sup, [node], prompt="SLOW от супер-админа")
    theirs = r["jobs"][0]["id"]
    try:
        wait_jobs(sup, [mine, theirs], lambda js: all(j["content"] for j in js))
        assert jobs(admin, [theirs]) == []                                 # чужое задание admin не видит
        assert [j["id"] for j in jobs(admin, [mine, theirs])] == [mine]
        assert theirs not in [j["id"] for j in jobs(admin)] and mine not in [j["id"] for j in jobs(sup)]
        assert jobs(sup, [mine])[0]["by"] == "Админ-2"                     # супер-админ видит задания всех по id
        assert admin.call("/api/console/cancel", {"ids": [theirs]})[1] == {"cancelled": 0}
        assert jobs(sup, [theirs])[0]["status"] == "running"
        assert sup.call("/api/console/cancel", {"ids": [mine]})[1] == {"cancelled": 1}   # супер-админ может остановить чужое
        assert sup.call("/api/console/cancel", {"ids": [theirs]})[1] == {"cancelled": 1}
    finally:
        sup.call("/api/console/cancel", {"ids": [mine, theirs]})
    assert ask(tier_hub["user"], [node])[0] == 403


def test_ttl_counts_from_finish_not_creation():
    # ревью 01.11: долгое задание удалялось сразу после завершения — срок хранения считался от создания
    now = [1000.0]
    st = cj.JobStore(ttl_s=60, clock=lambda: now[0])
    a, b = st.create([SPEC, dict(SPEC, target="node:b")], "u1", "А", "g")
    now[0] += 3600                                   # задания шли час — дольше срока хранения
    assert st.finish(a["id"], "done", content="ok")
    assert st.cancel([b["id"]]) == 1
    st.create([dict(SPEC, target="node:c")], "u1", "А", "g")   # create() чистит устаревшие
    got = {j["id"]: j["status"] for j in st.get([a["id"], b["id"]])}
    assert got == {a["id"]: "done", b["id"]: "cancelled"}
    now[0] += 61
    st.create([dict(SPEC, target="node:d")], "u1", "А", "g")
    assert st.get([a["id"], b["id"]]) == []
