"""Хаб запускается на любых старых данных.

Запись чужой формы не останавливает загрузку файла: она остаётся в файле как есть и попадает в журнал. Отказ запуска — только на файле, который не разобрать целиком.
Формы записей взяты из настоящих версий: threads.json и index.json ниже записаны кодом коммита 1281b5c.
"""
import copy
import json
import os
import shutil
import sys
import tempfile
import threading
import time
import tracemalloc
from pathlib import Path

import pytest

from _bastion import SUPER_PW, start_hub
from conftest import USER_PW, Client, _spawn, free_port, wait_port

ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT))
os.environ.setdefault("BLACKFOX_DATA", tempfile.mkdtemp(prefix="bf-old-"))

import chat_quota                               # noqa: E402
import code_manager                             # noqa: E402
import hub_files                                # noqa: E402
import hub_server as hs                         # noqa: E402
import security_store                           # noqa: E402
from security_store import SecurityStore        # noqa: E402

JUNK = ["строка", 5, None, True, [], ["x"], [1, [2]], {}, {"a": 1}]
ABSENT = object()
FILE_ID = "20dade991bd1"

# threads.json, записанный кодом 1281b5c: чат общей комнаты, файлы сообщения — id строками. Метки в текстах проверяют, что запись не потерялась.
THREADS_1281B5C = {"threads": [{
    "id": "6fbcad19f6", "title": "старый чат", "created_at": "2026-11-06T14:53:26", "updated_at": "2026-11-06T14:53:26", "mode": "single", "node": "pc_primary", "pinned": False,
    "owner_id": "c1", "owner_name": "Олег", "visibility": "shared", "llm_enabled": True, "plan": None, "no_roles": False, "skill": "default", "council": None,
    "messages": [
        {"role": "user", "content": "метка-1", "mode": "single", "node_key": "pc_primary", "task_id": "t1", "skill": "default", "id": "m1", "ts": "2026-11-06T14:53:26", "time": "14:53:26"},
        {"role": "assistant", "content": "метка-2", "reasoning": "", "status": "streaming", "task_id": "t1", "node_key": "pc_primary", "id": "m2", "ts": "2026-11-06T14:53:26", "time": "14:53:26"},
        {"role": "user", "content": "метка-3", "files": [FILE_ID], "mode": "human", "author": "Олег", "author_id": "c1", "id": "m3", "ts": "2026-11-06T14:53:26", "time": "14:53:26"},
        {"role": "user", "content": "метка-4", "files": [{"id": FILE_ID, "name": "doc.txt", "size": 21, "kind": "text", "chars": 11, "note": "", "ts": "2026-11-06T14:53:26", "owner_name": ""}],
         "id": "m4", "ts": "2026-11-06T14:53:26", "time": "14:53:26"},
    ]}], "saved_at": "2026-11-06T14:53:26"}
INDEX_1281B5C = {FILE_ID: {"id": FILE_ID, "name": "doc.txt", "ext": ".txt", "size": 21, "kind": "text", "chars": 11, "note": "", "thread_id": "6fbcad19f6", "owner_id": "", "owner_name": "",
                           "ts": "2026-11-06T14:53:26"}}
LABELS = ("метка-1", "метка-2", "метка-3", "метка-4")


def paths(value, prefix=()):
    """Все места значения: путь — ключи и индексы от корня."""
    yield prefix
    items = value.items() if isinstance(value, dict) else enumerate(value) if isinstance(value, list) else ()
    for key, item in items:
        yield from paths(item, prefix + (key,))


def replaced(value, path, junk):
    out = copy.deepcopy(value)
    node = out
    for key in path[:-1]:
        node = node[key]
    if junk is ABSENT:
        del node[path[-1]]
    else:
        node[path[-1]] = copy.deepcopy(junk)
    return out


def mutants(sample):
    """Каждое место значения: чужая форма и отсутствие поля. Старые версии не знали полей, появившихся позже."""
    for path in paths(sample):
        if path:
            for junk in JUNK + [ABSENT]:
                yield path, junk, replaced(sample, path, junk)


def thread_store(file, ledger=None):
    store = hs.ThreadStore.__new__(hs.ThreadStore)
    store.lock, store.threads, store.order, store._dirty = threading.RLock(), {}, [], False
    store.ledger = ledger or chat_quota.Ledger()
    store.load()
    return store


def use_threads(store):
    """Всё, что читает записи: падение здесь закрыло бы опрос или чат всем ролям."""
    summaries = store.summaries()
    assert {s["id"] for s in summaries} == set(store.threads)
    json.dumps(summaries, ensure_ascii=False, default=str)
    for tid, t in list(store.threads.items()):
        assert hs.public_thread(t, "super_admin", "c1")
        store.history_for(tid, "pc_primary", 8)
        store.add_message(tid, {"role": "user", "content": "новое"})
        store.update_message(tid, t["messages"][-1]["id"], content="новое два")
        store.delete_message(tid, t["messages"][-1]["id"])
        events = [e for e in (hs.termfeed.event_from_message(t, m) for m in t["messages"]) if e]
        events.sort(key=lambda e: e.get("ts") or "")
        assert not {m.get("author_id") for m in t["messages"]} - {m.get("author_id") for m in t["messages"]}
        assert isinstance({m.get("author_ip") for m in t["messages"]}, set)
    store.window(lambda t: True, 0, 10)


def test_threads_matrix_every_place_every_form(tmp_path, monkeypatch):
    file = tmp_path / "threads.json"
    monkeypatch.setattr(hs, "THREADS_FILE", file)
    done = 0
    for path, junk, data in mutants(THREADS_1281B5C):
        file.write_text(json.dumps(data, ensure_ascii=False), encoding="utf-8")
        try:
            store = thread_store(file)
            use_threads(store)
            store.save()
            again = file.read_text(encoding="utf-8")
            json.loads(again)
        except Exception as e:
            pytest.fail("%r -> %r: %r" % (path, junk, e))
        done += 1
        for label in LABELS:                    # запись не теряется: что было в файле до загрузки, есть и после записи
            assert label not in json.dumps(data, ensure_ascii=False) or label in again, (path, junk)
    assert done > 500


def test_files_forms_that_old_code_wrote(tmp_path, monkeypatch, capfd):
    """Строка вместо словаря, строка вместо списка, число, null: чат живёт, запись остаётся как есть."""
    file = tmp_path / "threads.json"
    monkeypatch.setattr(hs, "THREADS_FILE", file)
    for files in ([FILE_ID], "0123456789ab", 5, None, {"a": 1}, [5, None, ["x"]], [{"owner_name": 5}]):
        data = copy.deepcopy(THREADS_1281B5C)
        data["threads"][0]["messages"][2]["files"] = files
        file.write_text(json.dumps(data), encoding="utf-8")
        store = thread_store(file)
        use_threads(store)
        kept = store.threads["6fbcad19f6"]["messages"][2]
        assert kept["files"] == files or files == [{"owner_name": 5}]
        shown = hs.public_thread(store.threads["6fbcad19f6"], "user", "c1")["messages"][2]
        assert isinstance(shown["files"], list) and all(isinstance(f, dict) for f in shown["files"])
    assert "оставлен как есть" not in capfd.readouterr().out, "проход не должен падать на этих формах"


def test_foreign_text_fields_get_safe_values(tmp_path, monkeypatch):
    file = tmp_path / "threads.json"
    monkeypatch.setattr(hs, "THREADS_FILE", file)
    data = old_threads()
    data["threads"][0].update(visibility=5, created_at=["x"], updated_at={"a": 1})
    file.write_text(json.dumps(data), encoding="utf-8")
    t = thread_store(file).threads["6fbcad19f6"]
    assert t["visibility"] == "private" and t["created_at"] == "" and t["updated_at"] == ""


def test_id_string_does_not_reach_the_model(tmp_path, monkeypatch):
    """Старый код не проверял права на id: чужой файл по такой записи не идёт в запрос к модели."""
    store = hub_files.FileStore(tmp_path / "files")
    meta = store.add("чужой.txt", "секрет владельца".encode("utf-8"), owner_id="другой")
    assert "секрет" not in hub_files.files_block(store, [meta["id"]])
    assert hub_files.files_block(store, "abc") == "" and hub_files.files_block(store, 5) == "" and hub_files.files_block(store, None) == ""
    assert "секрет" in hub_files.files_block(store, [{"id": meta["id"]}])
    assert "файл" in hub_files.files_block(store, [{"size": "много", "chars": "x", "kind": "image"}])
    assert "текст не извлечён" in hub_files.files_block(store, [{"id": 5, "chars": "x"}, {"id": ["x"]}])
    store.index[meta["id"]]["chars"] = "много"
    assert "секрет" in hub_files.files_block(store, [{"id": meta["id"]}])


def test_foreign_records_stay_in_the_file(tmp_path, monkeypatch, capfd):
    file = tmp_path / "threads.json"
    monkeypatch.setattr(hs, "THREADS_FILE", file)
    data = copy.deepcopy(THREADS_1281B5C)
    good = data["threads"][0]
    good["messages"] += ["сообщение строкой", 7, {"role": "user"}, {"id": "x", "role": "user", "content": 5}]
    data["threads"] += ["чат строкой", 12, None, {"title": "без id"}, {"id": 5}, dict(good)]         # последний — повтор id
    file.write_text(json.dumps(data, ensure_ascii=False), encoding="utf-8")
    store = thread_store(file)
    assert list(store.threads) == ["6fbcad19f6"] and store._dirty
    assert len(store.threads["6fbcad19f6"]["messages"]) == 4
    assert "foreign_messages" not in hs.public_thread(store.threads["6fbcad19f6"], "super_admin", "c1")
    assert "отложен" in capfd.readouterr().out
    store.save()
    text = file.read_text(encoding="utf-8")
    assert "сообщение строкой" in text and "чат строкой" in text and "без id" in text
    second = thread_store(file)                 # отложенное не теряется и при следующей загрузке и не задваивается
    second.save()
    saved = json.loads(file.read_text(encoding="utf-8"))
    assert saved["foreign"].count("чат строкой") == 1 and len(saved["threads"][0]["foreign_messages"]) == 4


def test_failure_on_one_record_does_not_stop_the_file(tmp_path, monkeypatch, capfd):
    file = tmp_path / "threads.json"
    monkeypatch.setattr(hs, "THREADS_FILE", file)
    data = copy.deepcopy(THREADS_1281B5C)
    data["threads"].append(dict(data["threads"][0], id="второй", owner_name="ломает"))
    file.write_text(json.dumps(data, ensure_ascii=False), encoding="utf-8")
    real = hs.clip_name

    def broken(value):
        if value == "ломает":
            raise RuntimeError("сбой прохода")
        return real(value)
    monkeypatch.setattr(hs, "clip_name", broken)
    store = thread_store(file)
    assert set(store.threads) == {"6fbcad19f6", "второй"} and store.threads["второй"]["owner_name"] == "ломает"
    assert "оставлен как есть" in capfd.readouterr().out

    monkeypatch.setattr(hs, "clip_name", real)
    monkeypatch.setattr(hs.ThreadStore, "_recount", lambda self, t: (_ for _ in ()).throw(RuntimeError("сбой")) if t["id"] == "второй" else None)
    store = thread_store(file)
    assert list(store.threads) == ["6fbcad19f6"] and store.foreign[0]["id"] == "второй"


def test_unparsable_file_is_still_refused(tmp_path, monkeypatch):
    file = tmp_path / "threads.json"
    monkeypatch.setattr(hs, "THREADS_FILE", file)
    for text in ("{обрыв", "[]", "5", "null"):
        file.write_text(text, encoding="utf-8")
        with pytest.raises(RuntimeError):
            thread_store(file)
        assert file.read_text(encoding="utf-8") == text


def test_load_keeps_memory_close_to_file_size(tmp_path, monkeypatch):
    """read_text держал в памяти шесть размеров файла из символов вне BMP, и файл, с которым хаб работал, мог не прочитаться при перезапуске."""
    file = tmp_path / "threads.json"
    monkeypatch.setattr(hs, "THREADS_FILE", file)
    file.write_text(json.dumps({"threads": [{"id": "t", "messages": [{"id": "m", "role": "user", "content": "\U0001F600" * 1_000_000}]}]}, ensure_ascii=False), encoding="utf-8")
    tracemalloc.start()
    thread_store(file)
    peak = tracemalloc.get_traced_memory()[1]
    tracemalloc.stop()
    assert peak < 3.5 * file.stat().st_size


def old_threads():
    return copy.deepcopy(THREADS_1281B5C)


# ---- secrets.json

def old_secrets():
    return {"passwords": {"admin": {"algo": "pbkdf2_sha256", "iterations": 1000, "salt": "Cpdr0/VvfXZhhRRIfdsDHw==", "hash": "ddMLGborxrED9JB9RQuPXRDVaPkN0UDLaI6ppNeYu/g=", "set_at": "2026-11-06T14:53:26"}},
            "agent_secret": "", "sessions": {"a" * 43: {"role": "user", "ip": "100.1.2.3", "name": "Олег", "ua": "ua", "client_id": "", "created": "2026-11-06T14:53:26", "last": "2026-11-06T14:53:26",
                                                        "expires": time.time() + 3600},
                                                  "b" * 64: {"role": "admin", "ip": "100.1.2.4", "name": "новая", "ua": "ua", "client_id": "c", "created": "2026-11-06T14:53:26", "last": "2026-11-06T14:53:26",
                                                             "expires": time.time() + 3600, "created_ts": time.time(), "last_ts": time.time(), "csrf": "x"}},
            "install_tokens": {"tok": {"created": "2026-11-06T14:53:26", "expires": time.time() + 3600, "uses_left": 1, "note": "", "by_ip": "", "used_by": []}},
            "bans": {"злой": {"id": "злой", "name": "", "reason": "", "by": "super_admin", "at": "2026-11-06T14:53:26", "ips": ["100.9.9.9"]}},
            "pair_codes": {"ABCD-EFGH": {"created": "2026-11-06T14:53:26", "expires": time.time() + 3600, "note": "", "by_ip": ""}},
            "device_ips": {"c1": {"ips": ["100.1.1.1"]}}, "ip_clients": {"100.1.2.3": {"cids": ["c2"]}}, "created_at": "2026-11-06T14:53:26"}


def use_security(store):
    store.needs_setup()
    store.check_password("пароль")
    assert isinstance(store.bans(), list)
    store.is_banned("злой", "100.9.9.9")
    store.is_banned("c", "100.1.1.1")
    store.ips_of("c1")
    store.pair_codes()
    store.install_tokens()
    store.install_token_valid("tok")
    store.use_pair_code("ABCD-EFGH")
    store.agent_secret()
    store.synapse_key()
    store.sessions()
    store.session("нет такого")
    store.purge_sessions()
    token = store.create_session("user", "100.1.2.3", name="имя", client_id="c3")
    assert store.session(token)
    store.save()


def test_secrets_matrix_every_place_every_form(tmp_path, monkeypatch):
    monkeypatch.setattr(security_store, "_restrict_permissions", lambda path: None)          # права файла здесь ни при чём, а icacls на каждое сохранение — минута теста
    file = tmp_path / "secrets.json"
    sample = old_secrets()
    done = 0
    for path, junk, data in mutants(sample):
        file.write_text(json.dumps(data, ensure_ascii=False), encoding="utf-8")
        try:
            use_security(SecurityStore(tmp_path))
            json.loads(file.read_text(encoding="utf-8"))
        except Exception as e:
            pytest.fail("%r -> %r: %r" % (path, junk, e))
        done += 1
    assert done > 150


def test_foreign_ban_stays_a_ban(tmp_path):
    data = old_secrets()
    data["bans"] = {"строкой": "причина", "адресом": {"ips": "100.5.5.5"}, "списком": {"ips": ["100.6.6.6", 5]}, "дата-числом": {"at": 5}, "дата-строкой": {"at": "2026"}}
    (tmp_path / "secrets.json").write_text(json.dumps(data, ensure_ascii=False), encoding="utf-8")
    store = SecurityStore(tmp_path)
    assert store.is_banned("строкой") and store.is_banned("адресом") and store.is_banned("", "100.6.6.6")
    assert store.data["bans"]["строкой"]["foreign"] == "причина" and store.data["bans"]["адресом"]["foreign_ips"] == "100.5.5.5"
    assert {b["id"] for b in store.bans()} == set(data["bans"])


def test_foreign_secrets_stay_in_the_file(tmp_path, capfd):
    data = old_secrets()
    data["sessions"]["плохая"] = "строка-сессии"
    data["sessions"]["со строкой"] = {"role": "user", "expires": "завтра"}
    data["passwords"] = "строка-паролей"
    data["agent_secret"] = 12345
    file = tmp_path / "secrets.json"
    file.write_text(json.dumps(data, ensure_ascii=False), encoding="utf-8")
    store = SecurityStore(tmp_path)
    assert store.needs_setup() and store.data["passwords"] == {}          # режим первичной настройки: код только из консоли, чужие пароли не появляются
    assert store.agent_secret() == "" and store.data["foreign"]["keys"]["agent_secret"] == 12345
    text = file.read_text(encoding="utf-8")
    assert "строка-паролей" in text and "строка-сессии" in text and "завтра" in text
    log = capfd.readouterr().out
    assert "отложена" in log and "строка-паролей" not in log and "строка-сессии" not in log


def test_foreign_password_record_gives_setup_mode(tmp_path):
    data = old_secrets()
    data["passwords"] = {"super_admin": "строка"}
    (tmp_path / "secrets.json").write_text(json.dumps(data, ensure_ascii=False), encoding="utf-8")
    store = SecurityStore(tmp_path)
    assert store.needs_setup() and store.data["foreign"]["passwords"]["super_admin"] == "строка"


def test_failed_session_pass_does_not_stop_the_load(tmp_path, monkeypatch, capfd):
    (tmp_path / "secrets.json").write_text(json.dumps(old_secrets(), ensure_ascii=False), encoding="utf-8")

    def broken(value):
        raise RuntimeError("сбой прохода")
    monkeypatch.setattr(security_store, "clip_name", broken)
    store = SecurityStore(tmp_path)
    assert store.data["bans"] and "_trim_sessions" in capfd.readouterr().out


def test_old_session_keeps_working(tmp_path):
    data = old_secrets()
    token = "открытый-токен"
    data["sessions"] = {token: {"role": "user", "ip": "100.1.2.3", "name": "Олег", "ua": "ua", "client_id": "", "created": "2026", "last": "2026", "expires": time.time() + 3600}}
    (tmp_path / "secrets.json").write_text(json.dumps(data, ensure_ascii=False), encoding="utf-8")
    assert SecurityStore(tmp_path).session(token)


# ---- files/index.json

def use_files(store):
    assert isinstance(store.list(), list)
    meta = store.get(FILE_ID)
    store.path(FILE_ID)
    if meta:
        hs.can_view_file(meta, "user", "c1")
    store.text(FILE_ID)
    store.image_data_url(FILE_ID)
    hub_files.files_block(store, [{"id": FILE_ID}])
    meta = store.add("new.txt", b"data")
    store.delete(meta["id"])


def test_file_index_matrix_every_place_every_form(tmp_path):
    root = tmp_path / "files"
    root.mkdir()
    done = 0
    for path, junk, data in mutants(INDEX_1281B5C):
        (root / "index.json").write_text(json.dumps(data, ensure_ascii=False), encoding="utf-8")
        try:
            use_files(hub_files.FileStore(root))
        except Exception as e:
            pytest.fail("%r -> %r: %r" % (path, junk, e))
        done += 1
    assert done >= 100


def test_file_dates_of_any_form_sort(tmp_path):
    root = tmp_path / "files"
    root.mkdir()
    index = {"a": dict(INDEX_1281B5C[FILE_ID], id="a", ts=5), "b": dict(INDEX_1281B5C[FILE_ID], id="b"), "c": {k: v for k, v in INDEX_1281B5C[FILE_ID].items() if k != "ts"} | {"id": "c"}}
    (root / "index.json").write_text(json.dumps(index), encoding="utf-8")
    assert len(hub_files.FileStore(root).list()) == 3


def test_foreign_file_record_stays_in_the_index(tmp_path, capfd):
    root = tmp_path / "files"
    root.mkdir()
    (root / "index.json").write_text(json.dumps(dict(INDEX_1281B5C, строкой="запись-строка", числом=5, пусто=None, безext={"id": "x"})), encoding="utf-8")
    store = hub_files.FileStore(root)
    assert [m["id"] for m in store.list()] == [FILE_ID] and store.get("строкой") is None
    assert "чужой формы" in capfd.readouterr().out
    meta = store.add("new.txt", b"data")
    saved = json.loads((root / "index.json").read_text(encoding="utf-8"))
    assert saved["строкой"] == "запись-строка" and saved["числом"] == 5 and "пусто" in saved and saved["безext"] == {"id": "x"} and meta["id"] in saved


# ---- config.json и «Код»

def test_config_matrix_every_section(tmp_path, monkeypatch):
    file = tmp_path / "config.json"
    monkeypatch.setattr(hs, "CONFIG_FILE", file)
    sample = {"nodes": {"pc_primary": {"name": "ПК", "endpoint": "http://127.0.0.1:1/v1", "telemetry": {"type": "none"}}, "свой": {"name": "узел", "endpoint": "http://x"}},
              "settings": {"security": {"enabled": False, "network": {"peer_filter": "audit"}}, "connection": {"port": 8765}, "pipeline": [{"node": "a"}], "skills": [{"id": "s1", "name": "n"}],
                           "sky": {"enabled": False}, "tools": {"max_steps": 5}, "files": {"max_mb": 5}, "chat_limits": {"chat_mb": 5}, "memory": {}, "cognitive": {}}}
    for path, junk, data in mutants(sample):
        file.write_text(json.dumps(data, ensure_ascii=False), encoding="utf-8")
        try:
            store = hs.ConfigStore()
            json.dumps(store.nodes_public(), default=str)
            assert isinstance(store.settings["security"]["network"], dict) and isinstance(store.settings["connection"], dict)
            store.save()
            hs.ConfigStore()
        except Exception as e:
            pytest.fail("%r -> %r: %r" % (path, junk, e))


def test_foreign_config_value_stays_in_the_file(tmp_path, monkeypatch, capfd):
    file = tmp_path / "config.json"
    monkeypatch.setattr(hs, "CONFIG_FILE", file)
    file.write_text(json.dumps({"nodes": {"строкой": "узел-строка"}, "settings": {"security": "защита-строкой", "connection": {"port": 1}, "skills": ["навык-строкой"],
                                                                                  "pipeline": ["этап-строкой", {"node": "a"}]}}, ensure_ascii=False), encoding="utf-8")
    store = hs.ConfigStore()
    assert isinstance(store.settings["security"], dict) and store.settings["connection"]["port"] == 1 and store.settings["pipeline"] == [{"node": "a"}]
    assert "чужой формы" in capfd.readouterr().out
    store.save()
    text = file.read_text(encoding="utf-8")
    assert "защита-строкой" in text and "узел-строка" in text and "навык-строкой" in text and "этап-строкой" in text
    hs.ConfigStore().save()
    assert "защита-строкой" in file.read_text(encoding="utf-8")


def test_code_stores_keep_foreign_records(tmp_path):
    root = tmp_path / "code"
    root.mkdir()
    (root / "workspaces.json").write_text(json.dumps(["папка-строкой", {"id": 5}, None]), encoding="utf-8")
    (root / "sessions.json").write_text(json.dumps(["сессия-строкой", 7, {"id": "s", "worktree": 5}]), encoding="utf-8")
    manager = code_manager.CodeManager(tmp_path)
    assert manager.workspaces == [] and manager.sessions == {}
    manager._save()
    assert "папка-строкой" in (root / "workspaces.json").read_text(encoding="utf-8")
    assert "сессия-строкой" in (root / "sessions.json").read_text(encoding="utf-8")


# ---- настоящий запуск копии хаба

@pytest.fixture(scope="module")
def template(tmp_path_factory):
    hub = start_hub(tmp_path_factory, "old-data")
    hub["proc"].kill()
    hub["proc"].wait(10)
    return hub["data"]


def with_files(files):
    data = old_threads()
    data["threads"][0]["messages"][2]["files"] = files
    return data


def write_json(path, data):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(data, ensure_ascii=False), encoding="utf-8")


def run_on(template, tmp_path, change):
    """Копия хаба на данных с правкой. -> что он ответил. Старт, вход ролей, опрос, список, открытие чатов, журнал терминала."""
    data = tmp_path / "data"
    shutil.copytree(template, data, ignore=shutil.ignore_patterns("hub.log"))
    (data / "files").mkdir(exist_ok=True)
    change(data)
    port = free_port()
    proc = _spawn(["hub_server.py", str(port)], {"BLACKFOX_DATA": str(data)}, data / "hub.log")
    try:
        assert wait_port(port), (data / "hub.log").read_text(encoding="utf-8", errors="replace")[-2000:]
        base = "http://127.0.0.1:%d" % port
        out = {}
        for role, pw in (("super_admin", SUPER_PW), ("user", USER_PW)):
            who = Client(base, cid="c1" if role == "user" else "sup")
            st, r = who.call("/api/auth/login", {"password": pw, "role": role, "name": role})
            assert st == 200, r
            who.token = r["token"]
            st, state = who.call("/api/state")
            assert st == 200, state
            st, listed = who.call("/api/threads")
            assert st == 200, listed
            assert role == "user" or who.call("/api/terminal")[0] == 200
            for t in state["threads"]:
                st, opened = who.call("/api/threads/" + t["id"])
                assert st == 200, opened
                assert all(isinstance(f, dict) for m in opened["thread"]["messages"] for f in m.get("files", []))
                assert who.call("/api/threads/participants", {"thread_id": t["id"]})[0] == 200
            out[role] = state
        assert proc.poll() is None
        return out
    finally:
        proc.kill()
        proc.wait(10)


def test_real_hub_starts_on_threads_written_by_1281b5c(template, tmp_path):
    def change(data):
        write_json(data / "threads.json", old_threads())
        write_json(data / "files" / "index.json", INDEX_1281B5C)
        (data / "files" / (FILE_ID + ".txt")).write_text("текст файла", encoding="utf-8")
    got = run_on(template, tmp_path, change)
    assert [t["id"] for t in got["super_admin"]["threads"]] == ["6fbcad19f6"]
    assert got["user"]["threads"][0]["count"] == 4


@pytest.mark.parametrize("files", [["0123456789ab"], "abc", 5, None, {"a": 1}, [5, None, ["x"]]], ids=["ids", "str", "num", "null", "dict", "mixed"])
def test_real_hub_starts_on_any_files_form(template, tmp_path, files):
    run_on(template, tmp_path, lambda data: write_json(data / "threads.json", with_files(files)))


def foreign_threads(data):
    sample = old_threads()
    sample["threads"][0]["messages"] += ["строка", 5, None]
    sample["threads"] += ["чат строкой", 5, None, {"id": 5}, {"id": "no-messages", "messages": "строка"}, {"id": "bare"}]
    write_json(data / "threads.json", sample)


def foreign_secrets(data):
    sample = json.loads((data / "secrets.json").read_text(encoding="utf-8"))
    sample["sessions"]["плохая"] = "строка"
    sample["sessions"]["со строкой"] = {"role": "user", "expires": "завтра", "last_ts": "вчера"}
    sample["bans"] = {"строкой": "причина", "адресом": {"ips": 5}}
    sample["install_tokens"] = {"x": 5}
    sample["pair_codes"] = "строка"
    sample["ip_clients"] = {"100.1.1.1": "строка"}
    sample["device_ips"] = {"c": "строка"}
    write_json(data / "secrets.json", sample)


def foreign_index(data):
    write_json(data / "files" / "index.json", dict(INDEX_1281B5C, строкой="строка", числом=5, пусто=None))


def foreign_config(data):
    sample = json.loads((data / "config.json").read_text(encoding="utf-8")) if (data / "config.json").exists() else {}
    sample.setdefault("settings", {}).update(pipeline=5, skills="строка", tools="строка", cognitive=5, chat_limits="строка", files=None)
    sample.setdefault("nodes", {})["строкой"] = "узел"
    write_json(data / "config.json", sample)


def foreign_others(data):
    write_json(data / "usage.json", {"hours": "строка", "days": {"a": 5}})
    write_json(data / "code" / "workspaces.json", ["строка", 5])
    write_json(data / "code" / "sessions.json", ["строка", {"id": 5}])
    write_json(data / "sky" / "requests.json", {"requests": ["строка", 5]})
    write_json(data / "lockout.json", {"login": "строка"})


@pytest.mark.parametrize("change", [foreign_threads, foreign_secrets, foreign_index, foreign_config, foreign_others], ids=lambda f: f.__name__)
def test_real_hub_starts_on_foreign_records(template, tmp_path, change):
    run_on(template, tmp_path, change)
