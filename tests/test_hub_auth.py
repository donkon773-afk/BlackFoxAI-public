"""Роли по паролю, парные коды, ключи установки (B3)."""
from conftest import ADMIN_PW, USER_PW


def test_role_specific_login(hub):
    c = hub["anon"]
    st, r = c.call("/api/auth/login", {"password": ADMIN_PW, "role": "user"})
    assert st == 401, r                       # пароль администратора не подходит для роли user
    st, r = c.call("/api/auth/login", {"password": USER_PW, "role": "admin"})
    assert st == 401, r
    st, r = c.call("/api/auth/login", {"password": USER_PW})
    assert st == 200 and r["role"] == "user"   # без role — как раньше, любая из двух


def test_status_reflects_session(hub):
    st, r = hub["user"].call("/api/auth/status", {})
    assert r["authenticated"] and r["role"] == "user"
    st, r = hub["anon"].call("/api/auth/status", {})
    assert not r["authenticated"]


def test_admin_routes_denied_for_user(hub):
    st, r = hub["user"].call("/api/security/pair_code", {})
    assert st == 403
    st, r = hub["user"].call("/api/settings", {"llm": {"max_tokens": 1}})
    assert st == 403


def test_pair_code_single_use(hub):
    st, r = hub["admin"].call("/api/security/pair_code", {})
    assert st == 200 and len(r["code"]) == 9 and r["link"].startswith("blackfox://pair?")
    body = {"code": r["code"], "hostname": "test-node", "agent_port": 8766, "platform": "Windows"}
    st1, r1 = hub["anon"].call("/api/node/pair", body)
    assert st1 == 200 and r1.get("secret") and r1.get("key"), r1
    st2, r2 = hub["anon"].call("/api/node/pair", body)
    assert st2 == 403                          # второй раз — отказ
    st3, r3 = hub["anon"].call("/api/node/pair", {"code": "AAAA-BBBB", "hostname": "x", "agent_port": 1})
    assert st3 == 403


def test_install_token_required_when_protected(hub):
    st, r = hub["anon"].call("/install-agent.ps1", raw=True)
    assert st == 403
    st, r = hub["admin"].call("/api/security/install_token", {"action": "issue"})
    assert st == 200 and r.get("token")
    st, body = hub["anon"].call("/install-agent.ps1", headers={"X-Install-Token": r["token"]}, raw=True)
    assert st == 200 and b"node_agent" in body


def test_installer_self_registers_and_keeps_window(hub):
    """Установщик: без `exit` (под iex закрывал окно), валидный PowerShell, с рабочим парным кодом."""
    import re
    import subprocess
    import tempfile
    st, r = hub["admin"].call("/api/security/install_token", {"action": "issue"})
    st, body = hub["anon"].call("/install-agent.ps1", headers={"X-Install-Token": r["token"]}, raw=True)
    assert st == 200
    text = body.decode("utf-8-sig")
    assert not re.search(r"(?m)^\s*[^#\n]*\bexit\b", text), "exit под iex закрывает окно PowerShell"
    assert "%PAIR%" not in text and "%HUB%" not in text
    assert "-Encoding ASCII" not in text              # путь профиля с кириллицей ломался в start-agent.vbs
    code = re.search(r'\$Pair = "([A-Z2-9]{4}-[A-Z2-9]{4})"', text).group(1)
    with tempfile.NamedTemporaryFile("wb", suffix=".ps1", delete=False) as f:
        f.write(body)
    ps = ("$e=$null; [System.Management.Automation.Language.Parser]::ParseFile('%s',[ref]$null,[ref]$e) | Out-Null; "
          "$e | ForEach-Object { $_.Message }; exit $e.Count" % f.name)
    res = subprocess.run(["powershell", "-NoProfile", "-NonInteractive", "-Command", ps], capture_output=True, text=True, timeout=60)
    assert res.returncode == 0, res.stdout + res.stderr
    st, p = hub["anon"].call("/api/node/pair", {"code": code, "hostname": "laptop-test", "agent_port": 8766, "platform": "Windows"})
    assert st == 200 and p.get("key"), p


def test_custom_roles_from_data_file(hub):
    """data/roles_custom.json подхватывается без перезапуска; роли без prompt не попадают в библиотеку."""
    import json
    path = hub["data"] / "roles_custom.json"
    path.write_text(json.dumps({"roles": [
        {"id": "r1", "name": "Своя роль", "tag": "MINE", "prompt": "Ты — тест.", "nodes": ["DESKTOP-FUFHNVP"], "model": "qwen35-2b"},
        {"id": "emb", "name": "Эмбеддинги", "prompt": None}]}, ensure_ascii=False), encoding="utf-8")
    try:
        st, s = hub["admin"].call("/api/settings")
        lib = s["role_library"]
        mine = [r for r in lib if r["id"] == "r1"]
        assert st == 200 and mine and mine[0]["nodes"] == ["desktopfufhnvp"] and mine[0]["model"] == "qwen35-2b"
        assert not any(r["id"] == "emb" for r in lib)
        assert sum(1 for r in lib if r.get("builtin")) >= 10
        path.write_text("{broken", encoding="utf-8")          # битый файл не ломает настройки
        st, s = hub["admin"].call("/api/settings")
        assert st == 200 and s["role_library"] and not any(r["id"] == "r1" for r in s["role_library"])
    finally:
        path.unlink(missing_ok=True)
