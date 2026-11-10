"""Три роли — user / admin / super_admin — с отдельным паролем супер-админа.

Bastion Э1: пароль администратора сам по себе никогда не повышается до супер-админа. Прежняя форма первичной
настройки {admin_password} (её шлёт эта копия) задаёт этим паролем и владельца (super_admin), и администратора —
поэтому до смены пароля супер-админа он открывает полный доступ. Когда свой пароль супер-админа задан, роли
расходятся: admin управляет
кластером (узлы/модели/настройки), но не видит чужие личные чаты и не банит;
super_admin — то же плюс полный обзор чатов, баны, пароли, TLS, журнал.

Каждый тест здесь поднимает свою изолированную копию хаба (не переиспользует
сессионную фикстуру `hub` из conftest, чтобы свободно менять пароли).
"""
import pytest

from conftest import ADMIN_PW, USER_PW, Client, _spawn, free_port, wait_port


@pytest.fixture()
def fresh_hub(tmp_path):
    """Отдельный хаб с только что заданными паролями admin/user (без super_admin)."""
    data = tmp_path / "hubdata"
    data.mkdir()
    port = free_port()
    proc = _spawn(["hub_server.py", str(port)], {"BLACKFOX_DATA": str(data)}, data / "hub.log")
    assert wait_port(port), (data / "hub.log").read_text(encoding="utf-8")
    c = Client(f"http://127.0.0.1:{port}")
    st, r = c.call("/api/auth/setup", {"admin_password": ADMIN_PW, "user_password": USER_PW})
    assert st == 200, r
    try:
        yield {"base": c.base, "setup_token": r["token"], "setup_role": r["role"]}
    finally:
        proc.kill()


def login(base, pw, role, cid):
    who = Client(base, cid=cid)
    st, r = who.call("/api/auth/login", {"password": pw, "role": role})
    if st == 200:
        who.token = r["token"]
        who.password = pw          # повторный пароль (step-up) клиент даёт сам, как интерфейс
    return who, st, r


# ---------------------------------------------------------------------------
# До разделения: настройка прежней формой задала один пароль владельцу и администратору (Э1: без повышения admin)
# ---------------------------------------------------------------------------
def test_setup_grants_super_admin_by_default(fresh_hub):
    # без отдельного пароля супер-админа первичная настройка сразу даёт полный доступ
    assert fresh_hub["setup_role"] == "super_admin"


def test_admin_password_aliases_to_super_admin_before_split(fresh_hub):
    who, st, r = login(fresh_hub["base"], ADMIN_PW, "admin", "dev-admin-alias")
    assert st == 200 and r["role"] == "super_admin"
    st, r = who.call("/api/state")
    assert r["you"]["is_super_admin"] is True and r["you"]["role"] == "super_admin"


def test_generic_login_without_role_resolves_super_admin(fresh_hub):
    who, st, r = login(fresh_hub["base"], ADMIN_PW, "", "dev-generic")
    assert st == 200 and r["role"] == "super_admin"


# ---------------------------------------------------------------------------
# После того как задан отдельный пароль супер-админа — роли расходятся
# ---------------------------------------------------------------------------
SUPER_PW = "TestSuperAdmin1"


def _split_roles(fresh_hub):
    """Задаёт отдельный пароль супер-админа тем же токеном, что выдала setup."""
    root = Client(fresh_hub["base"], token=fresh_hub["setup_token"], cid="dev-root")
    st, r = root.call("/api/auth/password", {"which": "super_admin", "new_password": SUPER_PW, "current_password": ADMIN_PW})
    assert st == 200, r
    return root


def test_admin_password_no_longer_opens_super_admin_after_split(fresh_hub):
    _split_roles(fresh_hub)
    who, st, r = login(fresh_hub["base"], ADMIN_PW, "admin", "dev-admin-2")
    assert st == 200 and r["role"] == "admin"          # уже не super_admin
    st, r = who.call("/api/state")
    assert r["you"]["role"] == "admin" and r["you"]["is_admin"] is True and r["you"]["is_super_admin"] is False


def test_admin_password_rejected_for_explicit_super_admin_role(fresh_hub):
    _split_roles(fresh_hub)
    who, st, r = login(fresh_hub["base"], ADMIN_PW, "super_admin", "dev-admin-3")
    assert st == 401, r


def test_dedicated_super_admin_password_works(fresh_hub):
    _split_roles(fresh_hub)
    who, st, r = login(fresh_hub["base"], SUPER_PW, "super_admin", "dev-super")
    assert st == 200 and r["role"] == "super_admin"
    st, r = who.call("/api/state")
    assert r["you"]["is_super_admin"] is True


def test_generic_login_after_split_prefers_super_admin_password(fresh_hub):
    _split_roles(fresh_hub)
    who, st, r = login(fresh_hub["base"], SUPER_PW, "", "dev-super-generic")
    assert st == 200 and r["role"] == "super_admin"
    who2, st2, r2 = login(fresh_hub["base"], ADMIN_PW, "", "dev-admin-generic")
    assert st2 == 200 and r2["role"] == "admin"


# ---------------------------------------------------------------------------
# Что умеет admin-tier, а что — только super_admin
# ---------------------------------------------------------------------------
def test_admin_manages_cluster_but_not_moderation(fresh_hub):
    _split_roles(fresh_hub)
    admin, st, r = login(fresh_hub["base"], ADMIN_PW, "admin", "dev-admin-4")
    assert st == 200

    # управление кластером доступно admin-tier
    assert admin.call("/api/settings", {})[0] == 200
    st, r = admin.call("/api/state")
    assert st == 200 and r["settings"] is not None

    # модерация и охрана периметра — только super_admin
    assert admin.call("/api/admin/bans", {})[0] == 403
    assert admin.call("/api/admin/ban", {"client_id": "someone"})[0] == 403
    assert admin.call("/api/auth/sessions", {})[0] == 403
    assert admin.call("/api/auth/revoke", {"all": True})[0] == 403
    assert admin.call("/api/security/audit", {"limit": 10})[0] == 403
    assert admin.call("/api/security/update", {"enabled": True})[0] == 403
    assert admin.call("/api/security/agent_secret", {})[0] == 403
    assert admin.call("/api/auth/password", {"which": "user", "new_password": "hacked1"})[0] == 403


def test_admin_does_not_see_others_private_chats(fresh_hub):
    _split_roles(fresh_hub)
    user, st, _ = login(fresh_hub["base"], USER_PW, "user", "dev-user-priv")
    assert st == 200
    st, r = user.call("/api/threads/create", {"title": "Тайное"})
    tid = r["thread"]["id"]

    admin, st, _ = login(fresh_hub["base"], ADMIN_PW, "admin", "dev-admin-5")
    assert st == 200
    st, r = admin.call("/api/threads")
    assert tid not in {t["id"] for t in r["threads"]}, "admin-tier не должен видеть чужие личные чаты"
    st, r = admin.call("/api/threads/" + tid)
    assert st == 403, r


def test_super_admin_still_sees_everything_after_split(fresh_hub):
    _split_roles(fresh_hub)
    user, st, _ = login(fresh_hub["base"], USER_PW, "user", "dev-user-priv-2")
    st, r = user.call("/api/threads/create", {"title": "Тоже тайное"})
    tid = r["thread"]["id"]

    sup, st, _ = login(fresh_hub["base"], SUPER_PW, "super_admin", "dev-super-2")
    assert st == 200
    st, r = sup.call("/api/threads/" + tid)
    assert st == 200 and r["thread"]["can_manage"] is True
    assert sup.call("/api/admin/bans", {})[0] == 200


# ---------------------------------------------------------------------------
# Смена пароля супер-админа требует текущего пароля именно супер-админа
# ---------------------------------------------------------------------------
def test_password_change_requires_super_admin_current_password(fresh_hub):
    _split_roles(fresh_hub)
    admin, st, _ = login(fresh_hub["base"], ADMIN_PW, "admin", "dev-admin-6")
    # маршрут вообще недоступен admin-tier (гейт на уровне роута)
    st, r = admin.call("/api/auth/password", {"which": "user", "new_password": "whatever1", "current_password": ADMIN_PW})
    assert st == 403, r

    sup, st, _ = login(fresh_hub["base"], SUPER_PW, "super_admin", "dev-super-3")
    st, r = sup.call("/api/auth/password", {"which": "user", "new_password": "whatever1", "current_password": ADMIN_PW})
    assert st == 403, r          # текущий пароль должен быть именно супер-админским, не администраторским
    st, r = sup.call("/api/auth/password", {"which": "user", "new_password": "whatever1", "current_password": SUPER_PW})
    assert st == 200, r
