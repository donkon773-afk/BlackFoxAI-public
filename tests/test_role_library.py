"""Тесты библиотеки промпт-ролей: просмотр, создание, редактирование и удаление ролей без активации на узлах.

Проверяет:
- Права доступа: только администраторы могут сохранять и удалять роли в библиотеке.
- Валидацию полей (имя роли и текст системного промпта обязательны).
- CRUD операции: добавление, обновление по id, атомарное сохранение в data/roles_custom.json.
- Привязку ролей к конкретным узлам и нормализацию имен узлов.
- Переопределение встроенных ролей и возврат исходной встроенной роли при удалении кастомной.
"""
import json


def test_role_library_auth(hub):
    """Обычный пользователь и аноним не могут сохранять или удалять роли."""
    # user -> 403
    st, r = hub["user"].call("/api/role/save", {"name": "Взлом", "prompt": "Тест"})
    assert st == 403, r

    st, r = hub["user"].call("/api/role/delete", {"id": "any_role"})
    assert st == 403, r

    # anon -> 401/403
    st, r = hub["anon"].call("/api/role/save", {"name": "Взлом", "prompt": "Тест"})
    assert st in (401, 403), r

    st, r = hub["anon"].call("/api/role/delete", {"id": "any_role"})
    assert st in (401, 403), r


def test_role_library_validation(hub):
    """Валидация обязательных параметров."""
    admin = hub["admin"]

    # Нет prompt -> 400
    st, r = admin.call("/api/role/save", {"name": "Только имя"})
    assert st == 400, r
    assert "обязательны" in r.get("error", "")

    # Нет name -> 400
    st, r = admin.call("/api/role/save", {"prompt": "Только промпт"})
    assert st == 400, r

    # Пустое удаление -> 400
    st, r = admin.call("/api/role/delete", {})
    assert st == 400, r

    # Несуществующая роль -> 404
    st, r = admin.call("/api/role/delete", {"id": "nonexistent_role_12345"})
    assert st == 404, r


def test_role_library_crud_and_persistence(hub):
    """Создание, редактирование и удаление ролей с проверкой персистентности."""
    admin = hub["admin"]
    custom_json = hub["data"] / "roles_custom.json"

    # 1. Создание новой кастомной роли
    st, r = admin.call("/api/role/save", {
        "name": "Тестовый Помощник",
        "tag": "QA",
        "avatar": "🧪",
        "description": "Роль для автоматических тестов",
        "model": "qwen35-4b",
        "fallback_model": "qwen35-2b",
        "nodes": ["DESKTOP-TEST", "Node Alpha"],
        "prompt": "Ты тестовый помощник. Отвечай кратко и проверяй факты."
    })
    assert st == 200, r
    role = r["role"]
    assert role["name"] == "Тестовый Помощник"
    assert role["tag"] == "QA"
    assert role["avatar"] == "🧪"
    assert "desktoptest" in role["nodes"]
    assert "nodealpha" in role["nodes"]
    role_id = role["id"]
    assert role_id

    # Проверяем, что роль присутствует в role_library в ответе и в /api/settings
    lib = r["role_library"]
    found = next((x for x in lib if x["id"] == role_id), None)
    assert found is not None
    assert found["builtin"] is False
    assert found["prompt"] == "Ты тестовый помощник. Отвечай кратко и проверяй факты."

    st, s_res = admin.call("/api/settings")
    assert st == 200
    lib_settings = s_res.get("role_library") or []
    assert any(x["id"] == role_id for x in lib_settings)

    # Проверяем файл data/roles_custom.json
    assert custom_json.exists()
    disk_data = json.loads(custom_json.read_text(encoding="utf-8"))
    assert any(x.get("id") == role_id for x in disk_data.get("roles", []))

    # 2. Редактирование роли (изменение промпта и описания) без изменения ID
    st, r_up = admin.call("/api/role/save", {
        "id": role_id,
        "name": "Тестовый Помощник v2",
        "tag": "QA2",
        "avatar": "🔬",
        "description": "Обновленное описание роли",
        "prompt": "Новый полный текст системного промпта."
    })
    assert st == 200, r_up
    assert r_up["role"]["id"] == role_id
    assert r_up["role"]["prompt"] == "Новый полный текст системного промпта."

    disk_data = json.loads(custom_json.read_text(encoding="utf-8"))
    disk_role = next(x for x in disk_data["roles"] if x["id"] == role_id)
    assert disk_role["prompt"] == "Новый полный текст системного промпта."
    assert disk_role["name"] == "Тестовый Помощник v2"

    # 3. Удаление роли
    st, r_del = admin.call("/api/role/delete", {"id": role_id})
    assert st == 200, r_del
    lib_after = r_del["role_library"]
    assert not any(x["id"] == role_id for x in lib_after)

    disk_data = json.loads(custom_json.read_text(encoding="utf-8"))
    assert not any(x["id"] == role_id for x in disk_data.get("roles", []))

    # Повторное удаление -> 404
    st, _ = admin.call("/api/role/delete", {"id": role_id})
    assert st == 404


def test_role_library_override_builtin(hub):
    """Пользовательская роль может временно переопределять встроенную по id."""
    admin = hub["admin"]

    # Исходная встроенная роль coder
    st, s_res = admin.call("/api/settings")
    lib = s_res["role_library"]
    orig_coder = next(x for x in lib if x["id"] == "coder")
    assert orig_coder["builtin"] is True
    orig_prompt = orig_coder["prompt"]

    # Сохраняем кастомный coder
    st, r = admin.call("/api/role/save", {
        "id": "coder",
        "name": "Мой Программист",
        "tag": "MYCODE",
        "avatar": "💻",
        "prompt": "Мой кастомный промпт программиста."
    })
    assert st == 200, r
    lib = r["role_library"]
    cur_coder = next(x for x in lib if x["id"] == "coder")
    assert cur_coder["builtin"] is False
    assert cur_coder["prompt"] == "Мой кастомный промпт программиста."
    assert cur_coder["name"] == "Мой Программист"

    # Удаляем кастомную роль
    st, r_del = admin.call("/api/role/delete", {"id": "coder"})
    assert st == 200, r_del
    lib_restored = r_del["role_library"]
    restored_coder = next(x for x in lib_restored if x["id"] == "coder")
    assert restored_coder["builtin"] is True
    assert restored_coder["prompt"] == orig_prompt
