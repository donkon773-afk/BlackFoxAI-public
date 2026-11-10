"""Bastion Э0b (H4, M2, L7): расширенные PROTECTED_SECTIONS.

admin не меняет и не сбрасывает security, synapse, devai_templates, mcp, sky, admin, connection, telemetry, tools —
403 на весь запрос. Супер-админ меняет sky/admin/connection/telemetry/tools через /api/settings; раздел security —
с повторным паролем; адрес облака и команда клиента Sky — с повторным паролем; synapse/devai_templates/mcp — только
своими маршрутами. admin.enabled=False больше не делает любой адрес «хостом».
"""
import os

import pytest

from _bastion import SUPER_PW, audit, start_hub

SECTIONS = {"chat_limits": {"chat_mb": 128}, "security": {"session_hours": 24}, "synapse": {"enabled": True}, "devai_templates": {"x": 1}, "mcp": {"enabled": True},
            "sky": {"enabled": True}, "admin": {"extra_ips": ["10.9.9.9"]}, "connection": {"tunnel_host": "evil.example"},
            "telemetry": {"agent_auto_update": False}, "tools": {"approve": "auto"},
            "memory": {"enabled": False}, "hub_context": {"enabled": False}, "runtime": {"profiles": {}}}


@pytest.fixture(scope="module")
def env(tmp_path_factory):
    hub = start_hub(tmp_path_factory, "protected_hub")
    try:
        yield hub
    finally:
        hub["proc"].kill()


@pytest.mark.parametrize("section", list(SECTIONS))
def test_admin_cannot_change_protected_section(env, section):
    st, before = env["super"].call("/api/settings")
    st, r = env["admin"].call("/api/settings", {section: SECTIONS[section], "llm": {"max_tokens": 777}})
    assert st == 403, r
    st, after = env["super"].call("/api/settings")
    assert after["settings"].get(section) == before["settings"].get(section)
    assert after["settings"]["llm"]["max_tokens"] == before["settings"]["llm"]["max_tokens"]   # весь запрос отвергнут


@pytest.mark.parametrize("section", list(SECTIONS))
def test_admin_cannot_reset_protected_section(env, section):
    st, r = env["admin"].call("/api/settings/reset", {"section": section})
    assert st == 403, r


def test_admin_keeps_unprotected_sections(env):
    st, r = env["admin"].call("/api/settings", {"llm": {"max_tokens": 1500}, "council": {"rounds": 1}})
    assert st == 200 and r["settings"]["llm"]["max_tokens"] == 1500, r


def test_super_changes_operational_sections_without_stepup(env):
    raw = env["super_raw"]
    st, r = raw.call("/api/settings", {"tools": {"max_steps": 9}, "telemetry": {"agent_auto_update_interval_s": 300},
                                       "admin": {"command_node": ""}, "connection": {"port": 8765}, "sky": {"max_calls": 5}})
    assert st == 200, r
    assert r["settings"]["tools"]["max_steps"] == 9 and r["settings"]["tools"]["gui_approve"] == "auto"
    st, r = raw.call("/api/settings/reset", {"section": "tools"})
    assert st == 200 and r["settings"]["tools"]["max_steps"] == 8, r
    for dedicated in ("security", "synapse", "mcp", "devai_templates"):
        st, r = raw.call("/api/settings/reset", {"section": dedicated})
        assert st == 403, (dedicated, r)


def test_security_via_settings_needs_stepup(env):
    raw = env["super_raw"]
    st, r = raw.call("/api/settings", {"security": {"session_hours": 48}})
    assert st == 403 and r["error"] == "stepup_required", r
    assert raw.call("/api/auth/stepup", {"password": SUPER_PW})[0] == 200
    st, r = raw.call("/api/settings", {"security": {"session_hours": 48}})
    assert st == 200 and r["settings"]["security"]["session_hours"] == 48, r
    st, r = raw.call("/api/settings", {"security": {"killswitch": {"active": False}}})
    assert st == 403, r
    for bad in ({"tls": {"enabled": True}}, {"bind": "8.8.8.8"}, {"lockout_fails": 10 ** 9}, {"session_hours": "x"},
                {"web": {"allowed_origins": ["javascript:alert(1)"]}}):
        st, r = raw.call("/api/settings", {"security": bad})
        assert st == 400, (bad, r)
    st, r = raw.call("/api/settings", {"security": {"web": {"allowed_origins": ["https://lab.example:5800"]}}})
    assert st == 200, r
    assert any(e["event"] == "security_settings" for e in audit(env))


def test_dedicated_sections_ignored_in_settings_even_for_super(env):
    st, before = env["super"].call("/api/settings")
    st, r = env["super"].call("/api/settings", {"synapse": {"upstream": "http://evil.example"}, "mcp": {"enabled": True}})
    assert st == 200, r
    assert r["settings"].get("synapse") == before["settings"].get("synapse")
    assert (r["settings"].get("mcp") or {}).get("enabled") == (before["settings"].get("mcp") or {}).get("enabled")


def test_admin_enabled_false_does_not_make_any_ip_host(tmp_path, monkeypatch):
    monkeypatch.setenv("BLACKFOX_DATA", str(tmp_path))
    import importlib.util
    from conftest import ROOT
    spec = importlib.util.spec_from_file_location("protected_hub_mod", ROOT / "hub_server.py")
    hs = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(hs)
    hs.config.settings["admin"]["enabled"] = False
    hs.config.settings["admin"]["extra_ips"] = ["10.20.30.40"]
    hs.config.settings["security"]["enabled"] = False
    # Э1 (ADR L6): роль по адресу — только loopback при выключенном входе; extra_ips и свои адреса машины роли не дают
    import email.message

    def role_of(ip):
        h = type("H", (), {"client_address": (ip, 1), "path": "/api/state", "headers": email.message.Message()})()
        h.headers["Host"] = "127.0.0.1"
        return hs.client_role(h)
    assert role_of("10.20.30.40") == "user" and role_of("100.64.1.2") == "user"
    assert role_of("127.0.0.1") == "super_admin"
    assert not hasattr(hs, "is_admin_ip")
    assert set(hs.ConfigStore.PROTECTED_SECTIONS) == set(SECTIONS)
    assert os.environ["BLACKFOX_DATA"] == str(tmp_path)
