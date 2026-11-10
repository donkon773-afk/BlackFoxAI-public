"""«Агент ПК»: тег узла в блоке run → правильный узел.

Регрессия: команда «открой браузер на узле X» уходила на хаб, потому что узел
брался только из тега модели, без запасного варианта «узел текущего чата»,
а pc_primary (endpoint 127.0.0.1) выполняется локально — GUI открывался на хосте.
"""
import os

os.environ.setdefault("BLACKFOX_DATA", os.path.join(os.path.dirname(__file__), "_tmpdata", "routing"))
os.makedirs(os.environ["BLACKFOX_DATA"], exist_ok=True)

import hub_server as h


def _nodes():
    return {
        "pc_primary": {"name": "Рабочая станция RTX 3060", "exec_enabled": True, "enabled": True},
        "laptop_3070": {"name": "Ноутбук RTX 3070", "exec_enabled": True, "enabled": True},
        "macbook": {"name": "MacBook Pro", "exec_enabled": True, "enabled": True},
    }


def test_exact_key_wins(monkeypatch):
    monkeypatch.setattr(h.config, "nodes", _nodes())
    assert h.resolve_node_ref("laptop_3070", "pc_primary") == "laptop_3070"


def test_empty_tag_falls_back_to_chat_node_not_host(monkeypatch):
    monkeypatch.setattr(h.config, "nodes", _nodes())
    # ключевое свойство фикса: без тега — узел чата, а не хаб
    assert h.resolve_node_ref("", "laptop_3070") == "laptop_3070"


def test_empty_tag_no_chat_node_is_unresolved(monkeypatch):
    monkeypatch.setattr(h.config, "nodes", _nodes())
    assert h.resolve_node_ref("", "") == ""


def test_resolve_by_name_and_loose_key(monkeypatch):
    monkeypatch.setattr(h.config, "nodes", _nodes())
    assert h.resolve_node_ref("Ноутбук RTX 3070", "pc_primary") == "laptop_3070"
    assert h.resolve_node_ref("LAPTOP-3070", "pc_primary") == "laptop_3070"
    assert h.resolve_node_ref("MacBook Pro", "") == "macbook"


def test_unknown_name_is_not_guessed(monkeypatch):
    monkeypatch.setattr(h.config, "nodes", _nodes())
    # чужое имя не должно молча уехать на узел чата — лучше явная ошибка
    assert h.resolve_node_ref("нет такого", "laptop_3070") == ""


def test_parse_tool_calls_keeps_tag(monkeypatch):
    calls = h.parse_tool_calls("текст\n```run:powershell@laptop_3070\nGet-Date\n```\nещё")
    assert calls == [{"shell": "powershell", "node": "laptop_3070", "command": "Get-Date"}]


def test_parse_tool_calls_untagged_has_empty_node():
    calls = h.parse_tool_calls("```run:powershell\nGet-Date\n```")
    assert calls and calls[0]["node"] == ""


def test_tor_note_off_by_default(monkeypatch):
    monkeypatch.setattr(h.config, "nodes", _nodes())
    monkeypatch.setitem(h.config.settings, "tools", {"approve": "confirm"})
    assert "TOR" not in h.tools_system_prompt("pc_primary")


def test_tor_note_present_when_enabled(monkeypatch):
    monkeypatch.setattr(h.config, "nodes", _nodes())
    monkeypatch.setitem(h.config.settings, "tools", {"approve": "confirm", "tor": {"enabled": True, "proxy": "127.0.0.1:9150"}})
    p = h.tools_system_prompt("pc_primary")
    assert "TOR" in p and "--socks5-hostname 127.0.0.1:9150" in p


def test_current_node_named_in_prompt(monkeypatch):
    monkeypatch.setattr(h.config, "nodes", _nodes())
    monkeypatch.setitem(h.config.settings, "tools", {"approve": "confirm"})
    assert "laptop_3070 — Ноутбук RTX 3070" in h.tools_system_prompt("laptop_3070")


def test_redact_hides_tools_from_non_admin(monkeypatch):
    monkeypatch.setitem(h.config.settings, "tools", {"approve": "confirm", "tor": {"enabled": True, "proxy": "127.0.0.1:9150"}})
    user_view = h.redact_settings(h.config.settings, "user")
    assert "tools" not in user_view                      # рядовой пользователь не видит конфиг Агента ПК/Tor
    admin_view = h.redact_settings(h.config.settings, "admin")
    assert admin_view.get("tools", {}).get("tor", {}).get("enabled") is True
