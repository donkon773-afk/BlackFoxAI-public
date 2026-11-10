"""Optional-venv checks; input is replaced by recorders."""
import sys
import pytest

pytestmark = pytest.mark.skipif(sys.platform != "win32", reason="Windows peripherals")


def test_unicode_uses_utf16_surrogate_pair_and_rejects_partial_send(monkeypatch):
    from integrations.gui_agent.core.input import win32_input as win
    events = []
    monkeypatch.setattr(win, "_send_input", lambda inputs: events.extend((i.union.ki.wScan, i.union.ki.dwFlags) for i in inputs))
    win.send_unicode_char("😀", hold_time_sec=0)
    assert events == [(0xD83D, 4), (0xD83D, 6), (0xDE00, 4), (0xDE00, 6)]
    monkeypatch.undo()
    monkeypatch.setattr(win.user32, "SendInput", lambda *a: 0)
    with pytest.raises(OSError):
        win.send_key_down(0x41)


def test_motion_stays_inside_primary_screen_even_with_overshoot(monkeypatch):
    from integrations.gui_agent.core.input import win32_input as win
    from integrations.gui_agent.core.input.mouse_kinematics import generate_human_path
    events = []
    monkeypatch.setattr(win, "get_screen_size", lambda: (100, 100))
    monkeypatch.setattr(win, "_send_input", lambda inputs: events.extend((i.union.mi.dx, i.union.mi.dy) for i in inputs))
    path, duration = generate_human_path((10, 10), (99, 99))
    assert path[-1][:2] == (99, 99) and duration > 0
    for x, y, _ in path:
        win.send_mouse_move_abs(x, y)
    win.send_mouse_move_abs(-40, 900)
    assert all(0 <= x <= 65535 and 0 <= y <= 65535 for x, y in events)


def test_key_modifiers_release_after_failure(monkeypatch):
    from integrations.gui_agent.core.input import keyboard_typer as keyboard
    events = []
    def down(vk):
        if vk == 0x41:
            raise OSError("injected")
        events.append(("down", vk))
    monkeypatch.setattr(keyboard, "send_key_down", down)
    monkeypatch.setattr(keyboard, "send_key_up", lambda vk: events.append(("up", vk)))
    with pytest.raises(OSError):
        keyboard.HumanKeyboard().hotkey("ctrl", "a")
    assert events == [("down", 0x11), ("up", 0x11)]
