"""Квоты чатов, ограниченный список сводок и запись threads.json без блокировки на всё время.

Одна роль user растила threads.json и /api/state всем ролям: 200 000 чатов делали опрос неработоспособным, 500 сообщений давали 2 ГБ.
"""
import itertools
import json
import os
import shutil
import subprocess
import sys
import tempfile
import threading
import time
from pathlib import Path

import pytest

from _bastion import SUPER_PW, start_hub
from conftest import USER_PW, Client, _spawn, free_port, wait_port

ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT))
os.environ.setdefault("BLACKFOX_DATA", tempfile.mkdtemp(prefix="bf-quota-"))

import chat_quota                               # noqa: E402
import hub_server as hs                         # noqa: E402

MIB = 1024 * 1024
WIDE = "я" * 100_000                            # 400 КБ по учёту: символ вне ASCII считается как 4 байта
OPEN_LIMITS = dict(chat_quota.DEFAULTS, chats_per_min=0, messages_per_min=0)
COUNT = itertools.count()


@pytest.fixture(scope="module")
def hub(tmp_path_factory):
    own = start_hub(tmp_path_factory, "quota")
    yield own
    own["proc"].kill()
    own["proc"].wait(10)


@pytest.fixture
def limits(hub):
    """Задать квоты на один тест. Частота по умолчанию выключена: окно общее на адрес 127.0.0.1."""
    def apply(**kw):
        st, r = hub["super"].call("/api/settings", {"chat_limits": dict(OPEN_LIMITS, **kw)})
        assert st == 200, r
    apply()
    yield apply
    apply()


def fresh_user(hub, name):
    return hub["login"](USER_PW, "user", "u%d" % next(COUNT))


def new_chat(who, title="чат", **body):
    st, r = who.call("/api/threads/create", dict(body, title=title))
    assert st == 200, r
    return r["thread"]["id"]


def room(who, title="комната"):
    return new_chat(who, title, visibility="shared", llm_enabled=False)


def send(who, tid, text):
    return who.call("/api/messages/send", {"thread_id": tid, "content": text})


def titles(state):
    return [t["title"] for t in state["threads"]]


# ---- число чатов

def test_chats_per_owner_refused_with_text(hub, limits):
    who = fresh_user(hub, "счёт-чатов")
    limits(chats_per_owner=2)
    new_chat(who)
    new_chat(who)
    st, r = who.call("/api/threads/create", {"title": "лишний"})
    assert st == 429 and "предел" in r["error"] and "chats_per_owner" in r["error"]
    assert "лишний" not in titles(who.call("/api/state")[1])
    other = fresh_user(hub, "другой-владелец")
    assert other.call("/api/threads/create", {"title": "свой"})[0] == 200


def test_chats_total_refused_and_nothing_removed(hub, limits):
    who = fresh_user(hub, "общий-счёт")
    tid = new_chat(who, "был")
    limits(chats_total=1)
    st, r = who.call("/api/threads/create", {"title": "лишний"})
    assert st == 429 and "chats_total" in r["error"]
    assert who.call("/api/threads/" + tid)[0] == 200


def test_super_admin_gets_no_creation_quota(hub, limits):
    limits(chats_per_owner=1, chats_total=1, chat_mb=1, owner_mb=1, total_mb=1, chats_per_min=1, messages_per_min=1)
    for _ in range(3):
        tid = room(hub["super"])
        for _ in range(3):
            st, r = send(hub["super"], tid, WIDE * 10)
            assert st == 200, r


@pytest.mark.parametrize("role", ["super_admin", "dev_admin"])
def test_exempt_roles_in_code(role, monkeypatch):
    tight = dict(chats_per_owner=1, chats_total=1, chat_mb=1, owner_mb=1, total_mb=1, chats_per_min=1, messages_per_min=1)
    monkeypatch.setitem(hs.config.settings, "chat_limits", tight)
    for _ in range(3):
        assert hs.chat_refusal(role, "u", "1.1.1.1", 10 * MIB) is None
        assert hs.message_refusal("t", role, "u", "1.1.1.1", 10 * MIB) is None
        assert hs.volume_refusal("t", role, "u", 10 * MIB) is None
    assert hs.message_refusal("t", "admin", "u", "1.1.1.2", 10 * MIB)[0] == 413          # администратор не освобождён


# ---- объём

def test_chat_volume_refused_data_kept_and_freed_by_delete(hub, limits):
    who = fresh_user(hub, "объём-чата")
    limits(chat_mb=1)
    tid = room(who)
    assert send(who, tid, WIDE)[0] == 200
    assert send(who, tid, WIDE)[0] == 200
    st, r = send(who, tid, WIDE)
    assert st == 413 and "Чат заполнен" in r["error"]
    thread = who.call("/api/threads/" + tid)[1]["thread"]
    assert len(thread["messages"]) == 2 and thread["messages"][0]["content"] == WIDE
    assert who.call("/api/messages/delete", {"thread_id": tid, "message_id": thread["messages"][0]["id"]})[0] == 200
    assert send(who, tid, WIDE)[0] == 200
    assert who.call("/api/threads/clear", {"thread_id": tid})[0] == 200
    assert send(who, tid, WIDE)[0] == 200


def test_emoji_cost_their_real_size(hub, limits):
    who = fresh_user(hub, "эмодзи")
    limits(chat_mb=1)
    tid = room(who)
    assert send(who, tid, "\U0001F600" * 100_000)[0] == 200
    assert send(who, tid, "\U0001F600" * 100_000)[0] == 200
    assert send(who, tid, "\U0001F600" * 100_000)[0] == 413


def test_owner_volume_spans_chats_and_counts_the_author(hub, limits):
    host, guest = fresh_user(hub, "хозяин-комнаты"), fresh_user(hub, "гость-комнаты")
    limits(owner_mb=1)
    tid = room(host)
    assert send(guest, tid, WIDE)[0] == 200
    assert send(guest, tid, WIDE)[0] == 200
    st, r = send(guest, room(guest), WIDE)
    assert st == 413 and "owner_mb" in r["error"]
    assert send(host, tid, WIDE)[0] == 200, "гость не тратит квоту владельца комнаты"


def test_deleting_a_chat_frees_the_owner_quota(hub, limits):
    who = fresh_user(hub, "удаление-чата")
    limits(owner_mb=1)
    tid = room(who)
    assert send(who, tid, WIDE)[0] == 200 and send(who, tid, WIDE)[0] == 200
    second = room(who)
    assert send(who, second, WIDE)[0] == 413
    assert who.call("/api/threads/delete", {"thread_id": tid})[0] == 200
    assert send(who, second, WIDE)[0] == 200


def test_total_volume_holds_when_owner_id_rotates(hub, limits):
    """id владельца выбирает клиент: смена id не снимает предел объёма."""
    one, two = fresh_user(hub, "первый-id"), fresh_user(hub, "второй-id")
    first, second = room(one), room(two)
    assert send(one, first, WIDE)[0] == 200
    limits(total_mb=1, owner_mb=0, chat_mb=0)
    st, r = send(two, second, "я" * 300_000)
    assert st == 413 and "total_mb" in r["error"]


def pipeline(text):
    return {"stages": [{"nodes": ["pc_primary"], "task": "этап"}, {"nodes": ["macbook"], "task": "этап"}], "common_plan": text}


def test_plan_counts_toward_the_chat(hub, limits):
    who = fresh_user(hub, "план-чата")
    limits(chat_mb=1)
    tid = new_chat(who, pipeline_plan=pipeline("я" * 100_000))
    assert who.call("/api/threads/meta", {"thread_id": tid, "pipeline_plan": pipeline("я" * 100_000)})[0] == 200
    st, r = who.call("/api/threads/meta", {"thread_id": tid, "pipeline_plan": pipeline("я" * 200_000)})
    assert st == 413 and "Чат заполнен" in r["error"]


def test_setting_without_data_passes_in_a_full_chat(hub, limits):
    who = fresh_user(hub, "настройка-полного")
    tid = room(who)
    for _ in range(3):
        assert send(who, tid, WIDE)[0] == 200
    limits(chat_mb=1)
    assert who.call("/api/threads/meta", {"thread_id": tid, "pinned": True})[0] == 200
    assert who.call("/api/threads/" + tid)[1]["thread"]["pinned"] is True
    assert who.call("/api/threads/delete", {"thread_id": tid})[0] == 200           # закреплённая комната стояла бы первой в списке других тестов


def test_new_chat_with_heavy_plan_counts_toward_the_owner(hub, limits):
    who = fresh_user(hub, "план-владельца")
    limits(owner_mb=1)
    new_chat(who, pipeline_plan=pipeline("я" * 200_000))
    st, r = who.call("/api/threads/create", {"title": "ещё", "pipeline_plan": pipeline("я" * 200_000)})
    assert st == 413 and "owner_mb" in r["error"]


# ---- частота

def test_rate_limits_chats_and_messages(hub, limits):
    who = fresh_user(hub, "частота")
    tid = room(who)
    limits(chats_per_min=1, messages_per_min=1)
    got = [who.call("/api/threads/create", {"title": "ч"}) for _ in range(3)]
    refused = [r for st, r in got if st == 429]
    assert refused and "в минуту" in refused[0]["error"] and refused[0]["retry_after"] >= 1
    got = [send(who, tid, "т") for _ in range(3)]
    refused = [r for st, r in got if st == 429]
    assert refused and "сообщений в минуту" in refused[0]["error"]


def test_rate_window_slides():
    now = [100.0]
    rate = chat_quota.Rate(clock=lambda: now[0])
    assert rate.wait("k", 2) == 0 and rate.wait("k", 2) == 0
    assert rate.wait("k", 2) > 0
    assert rate.wait("другой", 2) == 0
    now[0] += 61
    assert rate.wait("k", 2) == 0
    assert rate.wait("k", 0) == 0, "0 снимает предел"


def test_rate_keys_do_not_grow_without_bound():
    now = [0.0]
    rate = chat_quota.Rate(clock=lambda: now[0])
    rate.MAX_KEYS = 10
    for i in range(10):
        rate.wait(i, 5)
    now[0] += 120
    rate.wait("новый", 5)
    assert len(rate.hits) == 1


def test_execute_refused_leaves_no_empty_chat(hub, limits):
    who = fresh_user(hub, "выполнение")
    new_chat(who)
    before = who.call("/api/threads")[1]["threads_total"]
    limits(chats_per_owner=1)
    st, r = who.call("/api/execute", {"prompt": "вопрос"})
    assert st == 429 and r["status"] == "error" and "chats_per_owner" in r["message"] and "chats_per_owner" in r["error"]
    assert who.call("/api/threads")[1]["threads_total"] == before


def test_execute_and_steer_into_a_full_chat(hub, limits):
    who = fresh_user(hub, "полный-чат")
    tid = room(who)
    assert send(who, tid, WIDE)[0] == 200 and send(who, tid, WIDE)[0] == 200
    limits(chat_mb=1)
    assert who.call("/api/threads/meta", {"thread_id": tid, "llm_enabled": True})[0] == 200
    st, r = who.call("/api/execute", {"prompt": WIDE, "thread_id": tid})
    assert st == 413 and r["status"] == "error" and "Чат заполнен" in r["message"]
    st, r = who.call("/api/task/steer", {"thread_id": tid, "text": WIDE})
    assert st == 413 and r["status"] == "error" and "Чат заполнен" in r["message"]


def test_execute_rate_refused_before_a_chat_appears(hub, limits):
    who = fresh_user(hub, "частота-выполнения")
    tid = room(who)
    limits(messages_per_min=1)
    assert 429 in [send(who, tid, "т")[0] for _ in range(3)]
    before = who.call("/api/threads")[1]["threads_total"]
    st, r = who.call("/api/execute", {"prompt": "вопрос"})
    assert st == 429 and r["status"] == "error"
    assert who.call("/api/threads")[1]["threads_total"] == before


# ---- список сводок

def test_state_and_threads_are_bounded_with_hidden_count(hub, limits):
    who = fresh_user(hub, "список")
    for i in range(5):
        new_chat(who, "т%d" % i)
    total = who.call("/api/threads")[1]["threads_total"]
    limits(list_size=3)
    for state in (who.call("/api/state")[1], who.call("/api/threads")[1]):
        assert len(state["threads"]) == 3 and state["threads_total"] == total and state["threads_hidden"] == total - 3
    assert titles(who.call("/api/threads")[1]) == ["т4", "т3", "т2"]
    rest = who.call("/api/threads?offset=3&limit=2")[1]
    assert titles(rest) == ["т1", "т0"] and rest["threads_hidden"] == total - 5
    assert len(who.call("/api/threads?limit=100")[1]["threads"]) == 3, "limit не выше list_size"
    assert who.call("/api/threads?offset=x")[0] == 400 and who.call("/api/threads?limit=-1")[0] == 400
    assert who.call("/api/threads?offset=999999")[1]["threads"] == []


def test_pinned_chat_stays_on_the_first_page(hub, limits):
    who = fresh_user(hub, "закреплённый")
    tid = new_chat(who, "важный")
    assert who.call("/api/threads/meta", {"thread_id": tid, "pinned": True})[0] == 200
    for i in range(3):
        new_chat(who, "новый%d" % i)
    limits(list_size=2)
    assert titles(who.call("/api/threads")[1])[0] == "важный"


def test_delete_answers_with_a_bounded_list(hub, limits):
    who = fresh_user(hub, "удаление")
    ids = [new_chat(who) for _ in range(4)]
    limits(list_size=2)
    st, r = who.call("/api/threads/delete", {"thread_id": ids[0]})
    assert st == 200 and len(r["threads"]) == 2 and r["threads_hidden"] >= 1


def test_only_page_summaries_are_built(monkeypatch):
    store = hs.ThreadStore.__new__(hs.ThreadStore)
    store.lock, store.threads, store.order, store._dirty = threading.RLock(), {}, [], False
    store.ledger = chat_quota.Ledger()
    for i in range(2000):
        store.threads[str(i)] = {"id": str(i), "title": "t", "created_at": "", "updated_at": "", "messages": [], "visibility": "shared"}
        store.order.append(str(i))
    monkeypatch.setattr(hs, "threads", store)
    monkeypatch.setitem(hs.config.settings, "chat_limits", dict(chat_quota.DEFAULTS, list_size=5))
    seen = []
    real = hs.public_thread
    monkeypatch.setattr(hs, "public_thread", lambda *a, **k: seen.append(1) or real(*a, **k))
    page = hs.thread_page("user", "u")
    assert len(page["threads"]) == 5 and page["threads_hidden"] == 1995 and len(seen) == 5
    assert len(hs._mcp_threads(limit=3)["threads"]) == 3


def test_summaries_budget_counts_only_the_page(monkeypatch):
    """Бюджет тяжёлых полей считается по странице: чужие чаты вне её не съедают его."""
    store = hs.ThreadStore.__new__(hs.ThreadStore)
    store.lock, store.threads, store.order, store._dirty = threading.RLock(), {}, [], False
    for i in range(3):
        store.threads[str(i)] = {"id": str(i), "title": "t", "created_at": "", "updated_at": "", "messages": [], "plan": {"a": 1}}
        store.order.append(str(i))
    assert [s["id"] for s in store.summaries(["2", "0"])] == ["2", "0"]
    assert [s["id"] for s in store.summaries(["нет", "1"])] == ["1"]


# ---- настройки

def test_settings_validated_and_only_super_admin_changes_them(hub):
    assert hub["admin"].call("/api/settings", {"chat_limits": {"chat_mb": 1}})[0] == 403
    for bad in ({"chat_mb": "много"}, {"chat_mb": -1}, {"chat_mb": True}, {"неизвестное": 1}, {"list_size": 0}, "строка"):
        assert hub["super"].call("/api/settings", {"chat_limits": bad})[0] == 400, bad


def test_registry_describes_limits(hub):
    st, r = hub["super"].call("/api/settings/registry", {"action": "list"})
    assert st == 200
    field = next(f for f in r["fields"] if f["path"] == "chat_limits.chat_mb")
    assert field["minimum"] == 0 and field["editable"] and field["apply"] == "next_request"


@pytest.mark.parametrize("section", [None, "строка", 5, {"chat_mb": "много", "list_size": 0, "owner_mb": -1, "total_mb": True}])
def test_hand_edited_limits_fall_back_to_defaults(section):
    assert chat_quota.read_limits(section) == chat_quota.DEFAULTS


def test_zero_lifts_a_limit():
    limits = dict(chat_quota.DEFAULTS, chat_mb=0, owner_mb=0, total_mb=0, chats_total=0, chats_per_owner=0)
    ledger = chat_quota.Ledger()
    assert chat_quota.refuse_volume(limits, ledger, "t", "u", 10 ** 12) is None
    assert chat_quota.refuse_chat(limits, ledger, "u", 10 ** 9) is None


def test_defaults_leave_room_for_ordinary_work():
    """Год живого чата с моделью: 50 сообщений в день по 4000 знаков кириллицы на 20 чатов не упирается ни в один предел."""
    d = chat_quota.DEFAULTS
    day = chat_quota.size_of("я" * 4000) * 50
    assert day * 365 / 20 < d["chat_mb"] * MIB and day * 365 < d["owner_mb"] * MIB
    assert d["messages_per_min"] >= 60 and d["chats_per_min"] >= 30 and d["list_size"] >= 500


# ---- учёт

def ledger_parts(ledger):
    return {tid: sum(v.values()) for tid, v in ledger.chats.items() if sum(v.values())}, +ledger.spent, ledger.total, +ledger.owned


def test_ledger_matches_records_after_every_kind_of_change(tmp_path, monkeypatch):
    monkeypatch.setattr(hs, "THREADS_FILE", tmp_path / "threads.json")
    store = hs.ThreadStore.__new__(hs.ThreadStore)
    store.lock, store.threads, store.order, store._dirty = threading.RLock(), {}, [], False
    store.ledger = chat_quota.Ledger()

    def same():
        """Счётчики после правки равны подсчёту с нуля: и в памяти, и после записи и загрузки."""
        store.save()
        fresh = hs.ThreadStore.__new__(hs.ThreadStore)
        fresh.lock, fresh.threads, fresh.order, fresh._dirty = threading.RLock(), {}, [], False
        fresh.ledger = chat_quota.Ledger()
        fresh.load()
        assert ledger_parts(store.ledger) == ledger_parts(fresh.ledger)

    a, b = store.create(owner_id="o1"), store.create(owner_id="o2", aml={"x": "текст"})
    same()
    keep = store.add_message(a["id"], {"role": "user", "content": "раз", "author_id": "гость"})
    gone = store.add_message(a["id"], {"role": "assistant", "content": "два"})
    same()
    store.update_message(a["id"], gone["id"], content="длиннее " * 100, status="done")
    same()
    store.add_message(b["id"], {"role": "user", "content": "три"})
    store.set_meta(a["id"], plan={"stages": ["x" * 500]})
    same()
    store.delete_message(a["id"], gone["id"])
    same()
    store.set_meta(b["id"], owner_id="o3")
    same()
    store.clear(b["id"])
    same()
    third = store.create(owner_id="o1")
    store.add_message(third["id"], {"role": "user", "content": "четыре"})
    store.delete(third["id"])
    same()
    assert store.ledger.owned["o1"] == 1 and store.ledger.owned["o3"] == 1 and not store.ledger.owned["o2"]
    assert keep["id"] and store.ledger.spent["гость"] > 0


def test_payer_never_breaks_on_foreign_ids():
    store = hs.ThreadStore.__new__(hs.ThreadStore)
    assert store._payer({"owner_id": ["x"]}) == "" and store._payer({"owner_id": "o"}, {"author_id": {"a": 1}}) == ""
    assert store._payer({"owner_id": "o"}, {"author_id": ""}) == "o" and store._payer({"owner_id": "o"}, {"author_id": "a"}) == "a"


def test_size_of_handles_deep_and_wide_values():
    deep = []
    for _ in range(100_000):
        deep = [deep]
    assert chat_quota.size_of(deep) > 100_000
    assert chat_quota.text_size("abc") == 3 and chat_quota.text_size("яя") == 8


def test_quota_survives_restart(tmp_path):
    """Счётчики собираются при загрузке: перезапуск не обнуляет занятое."""
    hub = start_hub(_Factory(tmp_path), "restart")
    try:
        who = hub["login"](USER_PW, "user", "after-restart")
        tid = room(who)
        assert send(who, tid, WIDE)[0] == 200 and send(who, tid, WIDE)[0] == 200
        assert hub["super"].call("/api/settings", {"chat_limits": dict(OPEN_LIMITS, chat_mb=1)})[0] == 200
        deadline = time.time() + 8
        file = Path(hub["data"]) / "threads.json"
        while time.time() < deadline and not (file.exists() and tid in file.read_text(encoding="utf-8")):
            time.sleep(0.2)
    finally:
        hub["proc"].kill()
        hub["proc"].wait(10)
    port = free_port()
    proc = _spawn(["hub_server.py", str(port)], {"BLACKFOX_DATA": str(hub["data"])}, Path(hub["data"]) / "again.log")
    try:
        assert wait_port(port)
        who = Client("http://127.0.0.1:%d" % port, cid="after-restart")
        st, r = who.call("/api/auth/login", {"password": USER_PW, "role": "user", "name": "after-restart"})
        assert st == 200, r
        who.token = r["token"]
        assert send(who, tid, WIDE)[0] == 413
    finally:
        proc.kill()
        proc.wait(10)


class _Factory:
    """tmp_path_factory на одну папку: start_hub просит mktemp."""

    def __init__(self, root):
        self.root = root

    def mktemp(self, name):
        path = self.root / name
        path.mkdir()
        return path


# ---- запись threads.json

def filled_store(tmp_path, monkeypatch, messages=300):
    monkeypatch.setattr(hs, "THREADS_FILE", tmp_path / "threads.json")
    store = hs.ThreadStore.__new__(hs.ThreadStore)
    store.lock, store.threads, store.order, store._dirty = threading.RLock(), {}, [], True
    store.ledger = chat_quota.Ledger()
    t = store.create(owner_id="o", title="большой")
    for i in range(messages):
        store.add_message(t["id"], {"role": "user", "content": "сообщение %d" % i})
    return store, t


def test_save_does_not_hold_the_lock_for_the_whole_write(tmp_path, monkeypatch):
    store, t = filled_store(tmp_path, monkeypatch)
    real = store._write

    class Slow:
        """Файл, в который пишут медленно: весь сброс длится заметно дольше доли секунды."""

        def __init__(self, f):
            self.f = f

        def write(self, text):
            time.sleep(0.002)
            return self.f.write(text)

    monkeypatch.setattr(store, "_write", lambda f, ids, foreign: real(Slow(f), ids, foreign))
    worker = threading.Thread(target=store.save)
    worker.start()
    worst = 0.0
    while worker.is_alive():
        start = time.perf_counter()
        with store.lock:
            pass
        worst = max(worst, time.perf_counter() - start)
        time.sleep(0.001)
    worker.join()
    assert worst < 0.1, "поток стоял на threads.lock %.2f с" % worst
    assert len(json.loads((tmp_path / "threads.json").read_text(encoding="utf-8"))["threads"][0]["messages"]) == 300


def test_change_during_write_is_not_lost(tmp_path, monkeypatch):
    store, t = filled_store(tmp_path, monkeypatch, messages=3)
    real = store._write

    def racing(f, ids, foreign):
        real(f, ids, foreign)
        store.add_message(t["id"], {"role": "user", "content": "во время записи"})

    monkeypatch.setattr(store, "_write", racing)
    store.save()
    assert store._dirty, "правка во время записи осталась бы только в памяти"
    monkeypatch.setattr(store, "_write", real)
    store.save()
    assert "во время записи" in (tmp_path / "threads.json").read_text(encoding="utf-8") and not store._dirty


def test_chat_deleted_during_write_does_not_break_it(tmp_path, monkeypatch):
    store, t = filled_store(tmp_path, monkeypatch, messages=3)
    other = store.create(owner_id="o", title="второй")
    real = store._write

    def racing(f, ids, foreign):
        store.delete(other["id"])
        real(f, ids, foreign)

    monkeypatch.setattr(store, "_write", racing)
    store.save()
    saved = json.loads((tmp_path / "threads.json").read_text(encoding="utf-8"))
    assert [x["id"] for x in saved["threads"]] == [t["id"]]


def test_saved_file_is_the_same_data(tmp_path, monkeypatch):
    store, t = filled_store(tmp_path, monkeypatch, messages=5)
    store.foreign = ["чужая запись"]
    store.save()
    saved = json.loads((tmp_path / "threads.json").read_text(encoding="utf-8"))
    assert saved["threads"][0] == store.threads[t["id"]] and saved["foreign"] == ["чужая запись"] and saved["saved_at"]


def test_failed_save_is_reported_and_retried(tmp_path, monkeypatch):
    store, _ = filled_store(tmp_path, monkeypatch, messages=1)
    (tmp_path / "threads.tmp").mkdir()
    with pytest.raises(OSError):
        store.save()
    assert store._dirty and store.save_error.split(":")[0] in ("PermissionError", "IsADirectoryError")
    (tmp_path / "threads.tmp").rmdir()
    store.save()
    assert not store._dirty and store.save_error == ""


def test_failed_save_is_seen_by_admins_only(tmp_path):
    hub = start_hub(_Factory(tmp_path), "savefail")
    try:
        data = Path(hub["data"])
        (data / "threads.tmp").mkdir()
        new_chat(hub["user"], "не на диске")
        deadline = time.time() + 8
        state = {}
        while time.time() < deadline and not state.get("threads_save_error"):
            time.sleep(0.2)
            state = hub["super"].call("/api/state")[1]
        assert "Error" in state["threads_save_error"]
        assert "threads_save_error" not in hub["user"].call("/api/state")[1]
        log = (data / "hub.log").read_text(encoding="utf-8", errors="replace")
        assert "threads save failed: PermissionError" in log or "threads save failed: IsADirectoryError" in log
        (data / "threads.tmp").rmdir()
        deadline = time.time() + 8
        while time.time() < deadline and state.get("threads_save_error"):
            time.sleep(0.2)
            state = hub["super"].call("/api/state")[1]
        assert not state.get("threads_save_error") and "не на диске" in (data / "threads.json").read_text(encoding="utf-8")
    finally:
        hub["proc"].kill()
        hub["proc"].wait(10)


# ---- интерфейс

UI = r"""
const fs = require('node:fs'), vm = require('node:vm'), assert = require('node:assert/strict');
const app = fs.readFileSync('web/app.js', 'utf8');
const piece = app.slice(app.indexOf('const Threads = {'), app.indexOf('// ', app.indexOf('const Threads = {') + 4000) > 0 ? app.indexOf('\n};', app.indexOf('const Threads = {')) + 3 : 0);
const nodes = [];
const element = () => ({ className: '', style: {}, children: [], classList: { toggle() {}, add() {} }, value: '', appendChild(c) { this.children.push(c); }, querySelectorAll: () => [], focus() {}, set innerHTML(v) { this._html = v; this.children = []; }, get innerHTML() { return this._html; } });
const list = element(), toasts = [], requests = [];
const State = { threads: [], currentThreadId: null };
const replies = [];
const ctx = vm.createContext({ State, console, Set, localStorage: { getItem: () => null },
  document: { querySelectorAll: () => [], createElement: element }, $: (id) => id === 'threadList' ? list : element(),
  Lab: { kindOk: () => true, on: false }, UI: { toast: (m, k) => toasts.push([m, k]), showTab() {} }, esc: String, fmtDate: String, MODE_LABEL: {}, Chat: { mode: 'single' },
  api: async (path) => { requests.push(path); const r = replies.shift(); if (r instanceof Error) throw r; return r; } });
vm.runInContext(piece + '\nthis.Threads = Threads;', ctx);
const Threads = ctx.Threads;
const chat = (id) => ({ id, title: id, count: 0, is_owner: true });
const button = () => list.children.find(c => /Показать ещё/.test(c.textContent || ''));
(async () => {
  Threads.absorb({ threads: [chat('a'), chat('b')], threads_total: 5 });
  Threads.render();
  assert.equal(button().textContent, 'Показать ещё (3)');
  replies.push({ threads: [chat('c'), chat('d')], threads_total: 5 });
  await button().onclick();
  assert.equal(requests[0], '/api/threads?offset=2');
  assert.deepEqual(State.threads.map(t => t.id), ['a', 'b', 'c', 'd']);
  assert.equal(button().textContent, 'Показать ещё (1)');
  Threads.absorb({ threads: [chat('n'), chat('a'), chat('b')], threads_total: 6 });
  assert.deepEqual(State.threads.map(t => t.id), ['n', 'a', 'b', 'c', 'd'], 'опрос не сбрасывает догруженные');
  Threads.absorb({ threads: [chat('c'), chat('a')], threads_total: 6 });
  assert.deepEqual(State.threads.map(t => t.id), ['c', 'a', 'd'], 'свежий чат не задваивается');
  Threads.absorb({ threads: [chat('a')] });
  assert.equal(Threads.total, 1);
  Threads.older = []; State.threads = [chat('a')]; Threads.render();
  assert.equal(button(), undefined, 'без скрытых чатов кнопки нет');
  replies.push(Object.assign(new Error('Слишком часто'), { status: 429 }));
  Threads.total = 5; await Threads.more();
  assert.deepEqual(toasts.pop(), ['Слишком часто', 'err']);
  replies.push(Object.assign(new Error('У вас уже 2000 чатов, это предел'), { status: 429 }));
  ctx.$ = ctx.$; await Threads.create();
  assert.equal(toasts.pop()[0], 'У вас уже 2000 чатов, это предел');
})().catch(e => { console.error(e); process.exit(1); });
"""


@pytest.mark.skipif(not shutil.which("node"), reason="Node required for frontend regression")
def test_list_shows_the_rest_on_demand_and_refusals_are_visible():
    run = subprocess.run([shutil.which("node"), "-e", UI], cwd=ROOT, capture_output=True, text=True, encoding="utf-8", timeout=20)
    assert run.returncode == 0, run.stderr


def test_poll_keeps_an_open_chat_beyond_the_page():
    app = (ROOT / "web" / "app.js").read_text(encoding="utf-8")
    assert "Threads.absorb(s);" in app and "State.threads = s.threads;" not in app and "State.threads = r.threads;" not in app
    assert "const parked = !cur && Threads.total > State.threads.length && State.thread?.id === State.currentThreadId && Lab.kindOk(State.thread);" in app
    assert "if (parked) Chat.loadThread();" in app and 's.threads_save_error' in app
