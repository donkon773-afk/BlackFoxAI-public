"""Чаты пользователей, приватность веток, роль супер-админа и баны (B18–B20).

Проверяется серверная сторона: изоляция приватных веток от других пользователей,
общие комнаты с перепиской между людьми и подключаемой моделью, права
супер-админа и блокировка забаненного участника. Живой хаб не используется —
фикстура поднимает отдельную копию на свободном порту с пустой data/.
"""


def _ids(threads):
    return {t["id"] for t in threads}


# ---------------------------------------------------------------------------
# Приватные ветки (B19)
# ---------------------------------------------------------------------------
def test_private_thread_hidden_from_other_user(hub):
    st, r = hub["user"].call("/api/threads/create", {"title": "Личное", "visibility": "private"})
    assert st == 200, r
    tid = r["thread"]["id"]
    assert r["thread"]["visibility"] == "private"

    st, r = hub["user2"].call("/api/threads")
    assert st == 200 and tid not in _ids(r["threads"]), "чужая личная ветка попала в список"

    st, r = hub["user2"].call("/api/threads/" + tid)
    assert st == 403, r

    st, r = hub["user"].call("/api/threads/" + tid)
    assert st == 200 and r["thread"]["is_owner"] is True


def test_owner_sees_own_thread_in_list(hub):
    st, r = hub["user"].call("/api/threads/create", {"title": "Моя ветка"})
    tid = r["thread"]["id"]
    st, r = hub["user"].call("/api/threads")
    assert tid in _ids(r["threads"])


def test_foreign_thread_cannot_be_renamed_or_deleted(hub):
    st, r = hub["user"].call("/api/threads/create", {"title": "Не трогать"})
    tid = r["thread"]["id"]
    assert hub["user2"].call("/api/threads/rename", {"thread_id": tid, "title": "взлом"})[0] == 403
    assert hub["user2"].call("/api/threads/meta", {"thread_id": tid, "pinned": True})[0] == 403
    assert hub["user2"].call("/api/threads/clear", {"thread_id": tid})[0] == 403
    assert hub["user2"].call("/api/threads/delete", {"thread_id": tid})[0] == 403
    st, r = hub["user"].call("/api/threads/" + tid)
    assert r["thread"]["title"] == "Не трогать"


def test_execute_in_foreign_private_thread_denied(hub):
    st, r = hub["user"].call("/api/threads/create", {"title": "Чужая"})
    tid = r["thread"]["id"]
    st, r = hub["user2"].call("/api/execute", {"thread_id": tid, "prompt": "привет"})
    assert st == 403, r


def test_cancel_checks_thread_and_rejects_empty(hub):
    st, r = hub["user"].call("/api/threads/create", {"title": "Остановка"})
    tid = r["thread"]["id"]
    assert hub["user2"].call("/api/cancel", {})[0] == 400, "пустой запрос останавливал задачи всех"
    assert hub["user2"].call("/api/cancel", {"thread_id": tid})[0] == 403
    assert hub["user2"].call("/api/cancel", {"task_id": "нет-такой"})[0] == 200, "неизвестная задача — пустая операция"
    assert hub["user"].call("/api/cancel", {"thread_id": tid})[0] == 200


# ---------------------------------------------------------------------------
# Общие комнаты (B18)
# ---------------------------------------------------------------------------
def test_shared_room_visible_to_everyone(hub):
    st, r = hub["user"].call("/api/threads/create", {"title": "Комната", "visibility": "shared", "llm_enabled": False})
    assert st == 200 and r["thread"]["visibility"] == "shared"
    tid = r["thread"]["id"]
    for who in ("user2", "admin"):
        st, r = hub[who].call("/api/threads")
        assert tid in _ids(r["threads"]), f"{who} не видит общую комнату"


def test_room_message_exchange_between_users(hub):
    tid = hub["user"].call("/api/threads/create", {"title": "Переписка", "visibility": "shared", "llm_enabled": False})[1]["thread"]["id"]
    st, r = hub["user"].call("/api/messages/send", {"thread_id": tid, "content": "Привет всем"})
    assert st == 200, r
    st, r = hub["user2"].call("/api/messages/send", {"thread_id": tid, "content": "И тебе привет"})
    assert st == 200, r

    st, r = hub["user2"].call("/api/threads/" + tid)
    texts = [m["content"] for m in r["thread"]["messages"]]
    assert texts == ["Привет всем", "И тебе привет"]
    assert all(m.get("mode") == "human" for m in r["thread"]["messages"])
    # идентификаторы авторов обычному участнику не раскрываются
    assert all("author_id" not in m for m in r["thread"]["messages"])


def test_message_send_rejected_outside_room(hub):
    tid = hub["user"].call("/api/threads/create", {"title": "Личная"})[1]["thread"]["id"]
    st, r = hub["user"].call("/api/messages/send", {"thread_id": tid, "content": "текст"})
    assert st == 400, r


def test_message_send_denied_for_outsider_of_private_thread(hub):
    tid = hub["user"].call("/api/threads/create", {"title": "Личная-2"})[1]["thread"]["id"]
    assert hub["user2"].call("/api/messages/send", {"thread_id": tid, "content": "подсяду"})[0] == 403


def test_room_without_llm_refuses_execute(hub):
    tid = hub["user"].call("/api/threads/create", {"title": "Без модели", "visibility": "shared", "llm_enabled": False})[1]["thread"]["id"]
    st, r = hub["user2"].call("/api/execute", {"thread_id": tid, "prompt": "вопрос"})
    assert st == 409, r
    # владелец подключает модель — запрос уже не отбивается по этой причине
    assert hub["user"].call("/api/threads/meta", {"thread_id": tid, "llm_enabled": True})[0] == 200
    st, r = hub["user2"].call("/api/execute", {"thread_id": tid, "prompt": "вопрос"})
    assert st != 409, r


def test_only_owner_toggles_room_llm(hub):
    tid = hub["user"].call("/api/threads/create", {"title": "Комната-2", "visibility": "shared", "llm_enabled": False})[1]["thread"]["id"]
    assert hub["user2"].call("/api/threads/meta", {"thread_id": tid, "llm_enabled": True})[0] == 403
    assert hub["admin"].call("/api/threads/meta", {"thread_id": tid, "llm_enabled": True})[0] == 200


def test_participants_list(hub):
    tid = hub["user"].call("/api/threads/create", {"title": "Кто здесь", "visibility": "shared", "llm_enabled": False})[1]["thread"]["id"]
    hub["user"].call("/api/messages/send", {"thread_id": tid, "content": "раз"})
    hub["user2"].call("/api/messages/send", {"thread_id": tid, "content": "два"})
    st, r = hub["user2"].call("/api/threads/participants", {"thread_id": tid})
    assert st == 200 and len(r["participants"]) == 2
    assert all("id" not in p for p in r["participants"]), "участникам не показываем чужие идентификаторы"
    st, r = hub["admin"].call("/api/threads/participants", {"thread_id": tid})
    assert all("id" in p and "banned" in p for p in r["participants"]), "супер-админу нужны id для бана"


# ---------------------------------------------------------------------------
# Роль супер-админа (B20)
# ---------------------------------------------------------------------------
def test_super_admin_role_reported(hub):
    st, r = hub["admin"].call("/api/state")
    assert r["you"]["role"] == "super_admin" and r["you"]["is_super_admin"] is True
    st, r = hub["user"].call("/api/state")
    assert r["you"]["role"] == "user" and r["you"]["is_super_admin"] is False


def test_super_admin_sees_and_moderates_private_threads(hub):
    tid = hub["user"].call("/api/threads/create", {"title": "Секрет"})[1]["thread"]["id"]
    hub["user"].call("/api/messages/send", {"thread_id": tid, "content": "не видно"})
    st, r = hub["admin"].call("/api/threads")
    assert tid in _ids(r["threads"])
    st, r = hub["admin"].call("/api/threads/" + tid)
    assert st == 200 and r["thread"]["can_manage"] is True
    # просмотр чужого личного чата фиксируется в журнале безопасности
    st, r = hub["admin"].call("/api/security/audit", {"limit": 50})
    assert any(e.get("event") == "thread_supervised" for e in r["events"]), r


def test_user_cannot_use_admin_routes(hub):
    assert hub["user"].call("/api/admin/bans", {})[0] == 403
    assert hub["user"].call("/api/admin/ban", {"client_id": "dev-admin"})[0] == 403


# ---------------------------------------------------------------------------
# Баны
# ---------------------------------------------------------------------------
def test_ban_blocks_user_and_unban_restores(hub):
    from conftest import Client, USER_PW

    victim = Client(hub["anon"].base, cid="dev-victim")
    st, r = victim.call("/api/auth/login", {"password": USER_PW, "role": "user", "name": "Жертва"})
    victim.token = r["token"]
    assert victim.call("/api/state")[0] == 200

    st, r = hub["admin"].call("/api/admin/ban", {"client_id": "dev-victim", "name": "Жертва", "reason": "спам"})
    assert st == 200 and any(b["id"] == "dev-victim" for b in r["bans"])

    st, r = victim.call("/api/state")
    assert st in (401, 403), r          # сессия закрыта, а новый вход отклоняется
    st, r = victim.call("/api/auth/login", {"password": USER_PW, "role": "user"})
    assert st == 403 and r.get("banned") is True
    # ADR L6: при бане и неверном пароле ответ одинаковый — без пароля о бане не узнать (оракула бана нет)
    stranger = Client(hub["anon"].base, cid="dev-stranger")
    assert victim.call("/api/auth/login", {"password": "wrong-pw-1", "role": "user"}) == \
        stranger.call("/api/auth/login", {"password": "wrong-pw-1", "role": "user"})

    assert hub["admin"].call("/api/admin/unban", {"client_id": "dev-victim"})[0] == 200
    st, r = victim.call("/api/auth/login", {"password": USER_PW, "role": "user"})
    assert st == 200, r


def test_ban_self_rejected(hub):
    st, r = hub["admin"].call("/api/admin/ban", {"client_id": "dev-admin"})
    assert st == 400, r


def test_ban_covers_device_address_not_loopback(tmp_path):
    """B20 critic: смена X-BF-Client-Id и повторный вход по общему паролю обходили бан — теперь бан держит и адрес устройства."""
    from security_store import SecurityStore

    s = SecurityStore(tmp_path)
    s.create_session("user", "100.64.0.7", client_id="dev-victim")
    s.create_session("user", "127.0.0.1", client_id="dev-victim")
    rec = s.ban("dev-victim", ips=["100.64.0.9", "::1"])
    assert rec["ips"] == ["100.64.0.7", "100.64.0.9"], "loopback в бан не попадает — иначе закрылся бы хаб с этой машины"
    assert s.is_banned("dev-new-id", "100.64.0.7") and s.is_banned("", "100.64.0.9")
    assert not s.is_banned("dev-new-id", "127.0.0.1") and not s.is_banned("dev-new-id", "100.64.0.8")
    assert s.unban("dev-victim") and not s.is_banned("dev-new-id", "100.64.0.7")


def test_device_ban_survives_logout_and_restart(tmp_path):
    """B20 critic 02.10: после выхода и перезапуска хаба адрес участника терялся — бан выходил с ips=[]."""
    from security_store import SecurityStore

    s = SecurityStore(tmp_path)
    tok = s.create_session("user", "100.64.0.7", client_id="dev-victim")
    s.revoke(tok)                                   # участник вышел
    s2 = SecurityStore(tmp_path)                    # хаб перезапущен
    assert s2.ban("dev-victim")["ips"] == ["100.64.0.7"]
    assert s2.is_banned("dev-new-id", "100.64.0.7")
    s2.create_session("super_admin", "100.64.0.50", client_id="dev-boss")
    assert "100.64.0.50" not in s2.data["ip_clients"], "адрес супер-админа не запоминается для бана"


def test_device_ban_not_evicted_by_client_id_churn(tmp_path):
    """B20 critic 02.10 (2): 500 входов с новыми client_id вытесняли запись жертвы — бан снова выходил с ips=[]."""
    from security_store import SecurityStore

    s = SecurityStore(tmp_path)
    s.revoke(s.create_session("user", "100.64.0.7", client_id="dev-victim"))
    for i in range(SecurityStore.IP_CIDS_MAX + 50):
        s.revoke(s.create_session("user", "100.64.0.7", client_id=f"new-{i}"))
    s2 = SecurityStore(tmp_path)
    assert s2.ban("dev-victim")["ips"] == ["100.64.0.7"]
    assert s2.is_banned("new-device", "100.64.0.7")



def test_old_device_memory_migrated_and_churn_audited(tmp_path):
    """B20 critic 02.10 (3): старая device_ips переносится, а не стирается; переполнение адреса — в журнале."""
    import json
    from security_store import SecurityStore

    s = SecurityStore(tmp_path)
    s.create_session("user", "100.64.0.3", client_id="seed")
    data = json.loads(s.path.read_text(encoding="utf-8"))
    data.pop("ip_clients", None)
    data["device_ips"] = {"old-victim": {"ips": ["100.64.0.7", "127.0.0.1"]}}
    s.path.write_text(json.dumps(data), encoding="utf-8")
    s2 = SecurityStore(tmp_path)
    assert "device_ips" not in s2.data and s2.ban("old-victim")["ips"] == ["100.64.0.7"]
    for i in range(SecurityStore.IP_CIDS_MAX + 2):
        s2.create_session("user", "100.64.0.8", client_id=f"churn-{i}")
    log = s2.audit_path.read_text(encoding="utf-8")
    assert log.count("client_id_churn") == 1 and "100.64.0.8" in log


def test_ban_by_explicit_device_address(hub):
    st, r = hub["admin"].call("/api/admin/ban", {"client_id": "dev-late", "reason": "поздний на переполненном адресе"})
    assert st == 200 and "warning" in r and r["ban"]["ips"] == [], "адрес неизвестен — хаб предупреждает"
    assert hub["admin"].call("/api/admin/ban", {"ip": "127.0.0.1"})[0] == 400, "loopback не банится"
    assert hub["admin"].call("/api/admin/ban", {"ip": "не-адрес"})[0] == 400
    st, r = hub["admin"].call("/api/admin/ban", {"ip": "100.64.0.99", "reason": "по адресу"})
    assert st == 200 and r["ban"]["id"] == "ip:100.64.0.99" and r["ban"]["ips"] == ["100.64.0.99"] and "warning" not in r
    for cid in ("dev-late", "ip:100.64.0.99"):
        assert hub["admin"].call("/api/admin/unban", {"client_id": cid})[0] == 200


def test_secrets_acl_uses_token_sid_not_username(tmp_path, monkeypatch):
    """B24 (критика 02.10): под чужим USERNAME secrets.json получал права чужого имени и хаб терял к нему доступ."""
    import os
    import pytest
    if os.name != "nt":
        pytest.skip("icacls — Windows")
    from security_store import SecurityStore
    monkeypatch.setenv("USERNAME", "SYSTEM")        # существующая чужая учётная запись: icacls выполнится и отрежет нас
    s = SecurityStore(tmp_path)
    s.create_session("user", "100.64.0.3", client_id="x")
    assert SecurityStore(tmp_path).data["sessions"], "хаб читает свой secrets.json после ограничения прав"


def test_author_address_only_for_super_admin_and_in_participants(hub):
    """B20 critic 02.10: поздний участник переполненного адреса банится по адресу из своих сообщений —
    адрес автора виден только супер-админу (в «Участниках» с ban_ids), остальным не отдаётся."""
    tid = hub["user"].call("/api/threads/create", {"title": "Адреса", "visibility": "shared", "llm_enabled": False})[1]["thread"]["id"]
    assert hub["user"].call("/api/messages/send", {"thread_id": tid, "content": "я тут"})[0] == 200
    st, r = hub["user2"].call("/api/threads/" + tid)
    assert st == 200 and all("author_ip" not in m for m in r["thread"]["messages"]), "адрес автора не раскрывается участникам"
    st, r = hub["admin"].call("/api/threads/" + tid)
    assert [m.get("author_ip") for m in r["thread"]["messages"]] == ["127.0.0.1"], "хаб сохраняет адрес отправителя"
    st, r = hub["admin"].call("/api/threads/participants", {"thread_id": tid})
    [p] = r["participants"]
    assert p["ips"] == [] and p["ban_ids"] == [] and p["ips_banned"] == [] and not p["banned"], "loopback не предлагается для бана"
    st, r = hub["user2"].call("/api/threads/participants", {"thread_id": tid})
    assert all("ips" not in p and "id" not in p for p in r["participants"])
