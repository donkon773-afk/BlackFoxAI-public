"""Ревью Э0 и Bastion Э1: build/connect_antigravity.py — токен ящика Sky выпускает только супер-админ с повторным паролем.
Э1: сессии на диске хранятся как sha256, поэтому скрипт больше не берёт сессию браузера из secrets.json, а спрашивает
пароль супер-админа (без эха), входит, подтверждает step-up, берёт токен ящика и выходит. Вместо общего «setup failed»
объясняет, что делать. Э1: и при выключенном входе (окно §6.1) скрипт входит паролем — он идёт на имя тейлнета, а
собственный адрес машины хаба без сессии роли больше не даёт (прежняя ветка C10 без входа получала 403). Отказ хаба различается по error=stepup_required на 401 и на 403 (хаб Э0 отвечал 401,
после ревью C7 — 403). Сеть не нужна: запросы к хабу и проверка ящика подменены."""
import importlib.util
import io
import json
import sys
import urllib.error

import pytest

from conftest import ROOT


def load():
    spec = importlib.util.spec_from_file_location("connect_ag", ROOT / "build" / "connect_antigravity.py")
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


def prepare(tmp_path, enabled=True):
    data = tmp_path / "data"
    data.mkdir()
    (data / "config.json").write_text(json.dumps({"settings": {
        "sky": {"agents": [{"id": "antigravity", "provider": "desk"}]},
        "connection": {"tunnel_host": "hub.example.invalid"},
        "security": {"enabled": enabled, "tls": {"enabled": True}}}}), encoding="utf-8")
    return data


class FakeOpener:
    """Вместо HTTPS к хабу: запоминает запросы и отвечает. fail — {путь: (код, тело)} для отказов."""

    def __init__(self, fail=None):
        self.fail, self.calls = dict(fail or {}), []

    def open(self, req, timeout=0):
        path = req.full_url.split(":8765", 1)[1]
        self.calls.append((path, dict(req.header_items()), json.loads(req.data or b"{}")))
        if path in self.fail:
            code, body = self.fail[path]
            raise urllib.error.HTTPError(req.full_url, code, "x", {}, io.BytesIO(json.dumps(body).encode()))
        reply = {"/api/auth/login": {"token": "sess-1", "role": "super_admin"}, "/api/auth/stepup": {"stepup": True},
                 "/api/sky/desk/token": {"token": "skd_test"}, "/api/auth/logout": {"status": "ok"}}[path]
        return io.BytesIO(json.dumps(reply).encode())

    def paths(self):
        return [p for p, _, _ in self.calls]

    def headers_of(self, path):
        return next(h for p, h, _ in self.calls if p == path)


def wire(mod, monkeypatch, tmp_path, data, opener, password="Secret-pw-1"):
    asked = []
    monkeypatch.setattr(mod.urllib.request, "build_opener", lambda *a: opener)
    monkeypatch.setattr(mod, "DeskClient", lambda bridge: type("D", (), {"request": lambda self, route: {"agent": "antigravity"}})())
    monkeypatch.setattr(mod, "ask_password", lambda: asked.append(1) or password)
    monkeypatch.setattr(sys, "argv", ["connect_antigravity.py", "--data", str(data), "--mcp-config", str(tmp_path / "mcp.json")])
    return asked


def test_login_on_asks_password_logs_in_stepup_and_logs_out(tmp_path, monkeypatch, capsys):
    mod = load()
    data = prepare(tmp_path)
    opener = FakeOpener()
    asked = wire(mod, monkeypatch, tmp_path, data, opener)
    mod.main()
    assert asked == [1]
    assert opener.paths() == ["/api/auth/login", "/api/auth/stepup", "/api/sky/desk/token", "/api/auth/logout"], opener.paths()
    login_body = opener.calls[0][2]
    assert login_body["role"] == "super_admin" and login_body["password"] == "Secret-pw-1"
    assert opener.headers_of("/api/sky/desk/token").get("X-bf-auth") == "sess-1"
    assert opener.headers_of("/api/auth/logout").get("X-bf-auth") == "sess-1"
    assert (tmp_path / "mcp.json").exists()
    out = capsys.readouterr()
    assert "Secret-pw-1" not in out.out + out.err and "skd_test" not in out.out      # ни пароль, ни токен не печатаются


def test_secrets_json_sessions_are_not_used(tmp_path, monkeypatch):
    """Э1: даже если рядом лежит secrets.json со старой сессией, её токен в запрос не идёт — только своя сессия скрипта."""
    mod = load()
    data = prepare(tmp_path)
    (data / "secrets.json").write_text(json.dumps({"sessions": {"old-plain-token": {"role": "super_admin", "expires": 9e12,
                                                                                   "stepup_until": 9e12}}}), encoding="utf-8")
    opener = FakeOpener()
    wire(mod, monkeypatch, tmp_path, data, opener)
    mod.main()
    assert all(h.get("X-bf-auth") in (None, "sess-1") for _, h, _ in opener.calls)


@pytest.mark.parametrize("fail, needle", [
    ({"/api/auth/login": (401, {"error": "Неверный пароль супер-админа"})}, "не принял пароль"),
    ({"/api/auth/login": (429, {"error": "Слишком много неудачных попыток"})}, "заблокировал"),
    ({"/api/auth/stepup": (403, {"error": "Неверный пароль супер-админа"})}, "повторный пароль"),
])
def test_explains_login_and_stepup_refusals(tmp_path, monkeypatch, fail, needle):
    mod = load()
    data = prepare(tmp_path)
    wire(mod, monkeypatch, tmp_path, data, FakeOpener(fail=fail))
    with pytest.raises(mod.SetupError, match=needle):
        mod.main()
    assert not (tmp_path / "mcp.json").exists()


def test_empty_password_refused(tmp_path, monkeypatch):
    mod = load()
    data = prepare(tmp_path)
    opener = FakeOpener()
    wire(mod, monkeypatch, tmp_path, data, opener, password="")
    with pytest.raises(mod.SetupError, match="пароль"):
        mod.main()
    assert opener.calls == []


def test_login_off_still_logs_in_with_stepup(tmp_path, monkeypatch, capsys):
    """Э1, окно §6.1 (вход ещё выключен): машина хаба по имени тейлнета — не loopback, роли без входа нет. Скрипт всё равно
    входит паролем, подтверждает step-up, берёт токен с сессией и выходит — настройка проходит."""
    mod = load()
    data = prepare(tmp_path, enabled=False)
    opener = FakeOpener()
    asked = wire(mod, monkeypatch, tmp_path, data, opener)
    mod.main()
    assert asked == [1] and opener.paths() == ["/api/auth/login", "/api/auth/stepup", "/api/sky/desk/token", "/api/auth/logout"]
    assert opener.headers_of("/api/sky/desk/token").get("X-bf-auth") == "sess-1"
    cfg = json.loads((tmp_path / "mcp.json").read_text(encoding="utf-8"))
    assert "blackfox-sky" in cfg["mcpServers"]
    assert json.loads((data / "sky" / "antigravity-mcp.json").read_text(encoding="utf-8"))["desk_token"] == "skd_test"
    assert "skd_test" not in capsys.readouterr().out                    # токен не печатается


@pytest.mark.parametrize("enabled, code, error, needle", [
    (True, 403, "stepup_required", "повторный пароль"),           # хаб после C7
    (True, 401, "stepup_required", "повторный пароль"),           # хаб Э0 до C7
    (False, 403, "stepup_required", "повторный пароль"),
    (True, 401, "Требуется вход", "сессия супер-админа истекла"),
    (True, 403, "Доступно только супер-админу", "только супер-админ"),
    (False, 403, "Доступно только супер-админу", "только супер-админ"),
])
def test_hub_refusal_told_by_error_not_code(tmp_path, monkeypatch, enabled, code, error, needle):
    mod = load()
    data = prepare(tmp_path, enabled=enabled)
    opener = FakeOpener(fail={"/api/sky/desk/token": (code, {"error": error})})
    wire(mod, monkeypatch, tmp_path, data, opener)
    with pytest.raises(mod.SetupError, match=needle) as err:
        mod.main()
    assert "машине хаба" not in str(err.value)                     # прежняя подсказка C10 (скрипт и так на ней) убрана
    assert not (tmp_path / "mcp.json").exists()
    assert opener.paths()[-1] == "/api/auth/logout"                # сессия скрипта закрыта и при отказе
