"""Low-level Windows SendInput implementation for mouse and keyboard."""

import ctypes
from ctypes import wintypes
import time
from typing import Tuple, Optional

# Load Win32 user32
user32 = ctypes.windll.user32
shcore = ctypes.windll.shcore

# Try enabling per-monitor DPI awareness
try:
    shcore.SetProcessDpiAwareness(2)
except Exception:
    try:
        user32.SetProcessDPIAware()
    except Exception:
        pass

# Constants for Mouse Events
MOUSEEVENTF_MOVE = 0x0001
MOUSEEVENTF_LEFTDOWN = 0x0002
MOUSEEVENTF_LEFTUP = 0x0004
MOUSEEVENTF_RIGHTDOWN = 0x0008
MOUSEEVENTF_RIGHTUP = 0x0010
MOUSEEVENTF_MIDDLEDOWN = 0x0020
MOUSEEVENTF_MIDDLEUP = 0x0040
MOUSEEVENTF_WHEEL = 0x0800
MOUSEEVENTF_ABSOLUTE = 0x8000
MOUSEEVENTF_VIRTUALDESK = 0x4000

# Constants for Keyboard Events
KEYEVENTF_EXTENDEDKEY = 0x0001
KEYEVENTF_KEYUP = 0x0002
KEYEVENTF_UNICODE = 0x0004
KEYEVENTF_SCANCODE = 0x0008

INPUT_MOUSE = 0
INPUT_KEYBOARD = 1
INPUT_HARDWARE = 2

# Virtual key map for common keys
VK_MAP = {
    'backspace': 0x08, 'tab': 0x09, 'clear': 0x0C, 'enter': 0x0D, 'return': 0x0D,
    'shift': 0x10, 'ctrl': 0x11, 'control': 0x11, 'alt': 0x12, 'pause': 0x13,
    'caps_lock': 0x14, 'esc': 0x1B, 'escape': 0x1B, 'space': 0x20,
    'page_up': 0x21, 'page_down': 0x22, 'end': 0x23, 'home': 0x24,
    'left': 0x25, 'up': 0x26, 'right': 0x27, 'down': 0x28,
    'print_screen': 0x2C, 'insert': 0x2D, 'delete': 0x2E,
    'win': 0x5B, 'windows': 0x5B, 'lwin': 0x5B, 'rwin': 0x5C,
    'f1': 0x70, 'f2': 0x71, 'f3': 0x72, 'f4': 0x73, 'f5': 0x74, 'f6': 0x75,
    'f7': 0x76, 'f8': 0x77, 'f9': 0x78, 'f10': 0x79, 'f11': 0x7A, 'f12': 0x7B,
    'num_lock': 0x90, 'scroll_lock': 0x91,
}

# Structures for SendInput
class MOUSEINPUT(ctypes.Structure):
    _fields_ = [
        ("dx", wintypes.LONG),
        ("dy", wintypes.LONG),
        ("mouseData", wintypes.DWORD),
        ("dwFlags", wintypes.DWORD),
        ("time", wintypes.DWORD),
        ("dwExtraInfo", ctypes.POINTER(wintypes.ULONG)),
    ]


class KEYBDINPUT(ctypes.Structure):
    _fields_ = [
        ("wVk", wintypes.WORD),
        ("wScan", wintypes.WORD),
        ("dwFlags", wintypes.DWORD),
        ("time", wintypes.DWORD),
        ("dwExtraInfo", ctypes.POINTER(wintypes.ULONG)),
    ]


class HARDWAREINPUT(ctypes.Structure):
    _fields_ = [
        ("uMsg", wintypes.DWORD),
        ("wParamL", wintypes.WORD),
        ("wParamH", wintypes.WORD),
    ]


class _INPUTunion(ctypes.Union):
    _fields_ = [
        ("mi", MOUSEINPUT),
        ("ki", KEYBDINPUT),
        ("hi", HARDWAREINPUT),
    ]


class INPUT(ctypes.Structure):
    _fields_ = [
        ("type", wintypes.DWORD),
        ("union", _INPUTunion),
    ]


# Point structure for GetCursorPos
class POINT(ctypes.Structure):
    _fields_ = [("x", wintypes.LONG), ("y", wintypes.LONG)]


user32.SendInput.argtypes = [wintypes.UINT, ctypes.POINTER(INPUT), ctypes.c_int]
user32.SendInput.restype = wintypes.UINT


def get_screen_size() -> Tuple[int, int]:
    """Return primary monitor width and height in pixels."""
    w = user32.GetSystemMetrics(0)  # SM_CXSCREEN
    h = user32.GetSystemMetrics(1)  # SM_CYSCREEN
    return w, h


def get_cursor_position() -> Tuple[int, int]:
    """Return current cursor position (x, y) on screen."""
    pt = POINT()
    user32.GetCursorPos(ctypes.byref(pt))
    return int(pt.x), int(pt.y)


def _send_input(inputs: list[INPUT]) -> int:
    """Send an array of input events to Windows."""
    n = len(inputs)
    arr = (INPUT * n)(*inputs)
    hook = globals().get("before_input")
    if hook:
        hook()
    sent = user32.SendInput(n, arr, ctypes.sizeof(INPUT))
    if sent != n:
        raise OSError("Windows rejected input events")
    return sent


def send_mouse_move_abs(x: int, y: int):
    """
    Move mouse immediately to absolute pixel coordinate (x, y).
    Uses MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_MOVE.
    """
    screen_w, screen_h = get_screen_size()
    # Normalize coordinate to 0..65535 range required by SendInput
    x = max(0, min(screen_w - 1, x))
    y = max(0, min(screen_h - 1, y))
    nx = int(x * 65535 / max(1, screen_w - 1))
    ny = int(y * 65535 / max(1, screen_h - 1))

    inp = INPUT()
    inp.type = INPUT_MOUSE
    inp.union.mi.dx = nx
    inp.union.mi.dy = ny
    inp.union.mi.mouseData = 0
    inp.union.mi.dwFlags = MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE
    inp.union.mi.time = 0
    inp.union.mi.dwExtraInfo = None

    _send_input([inp])


def send_mouse_down(button: str = "left"):
    """Press down mouse button ('left', 'right', 'middle')."""
    inp = INPUT()
    inp.type = INPUT_MOUSE
    flags = MOUSEEVENTF_LEFTDOWN
    if button == "right":
        flags = MOUSEEVENTF_RIGHTDOWN
    elif button == "middle":
        flags = MOUSEEVENTF_MIDDLEDOWN
    inp.union.mi.dwFlags = flags
    _send_input([inp])


def send_mouse_up(button: str = "left"):
    """Release mouse button ('left', 'right', 'middle')."""
    inp = INPUT()
    inp.type = INPUT_MOUSE
    flags = MOUSEEVENTF_LEFTUP
    if button == "right":
        flags = MOUSEEVENTF_RIGHTUP
    elif button == "middle":
        flags = MOUSEEVENTF_MIDDLEUP
    inp.union.mi.dwFlags = flags
    _send_input([inp])


def send_mouse_wheel(clicks: int):
    """
    Scroll mouse wheel.
    Positive value scrolls up (away from user), negative scrolls down.
    Standard click delta is 120.
    """
    inp = INPUT()
    inp.type = INPUT_MOUSE
    inp.union.mi.dwFlags = MOUSEEVENTF_WHEEL
    inp.union.mi.mouseData = int(clicks * 120)
    _send_input([inp])


def send_unicode_char(char: str, hold_time_sec: float = 0.020):
    """
    Send a Unicode character (Russian, English, emoji, symbols).
    Works independently of current OS keyboard layout.
    """
    encoded = char.encode("utf-16-le")
    for offset in range(0, len(encoded), 2):
        code = int.from_bytes(encoded[offset:offset + 2], "little")
        down, up = INPUT(), INPUT()
        down.type = up.type = INPUT_KEYBOARD
        down.union.ki.wScan = up.union.ki.wScan = code
        down.union.ki.dwFlags = KEYEVENTF_UNICODE
        up.union.ki.dwFlags = KEYEVENTF_UNICODE | KEYEVENTF_KEYUP
        # Submit matching down/up together; never leave a Unicode key held.
        _send_input([down, up])
    if hold_time_sec > 0:
        time.sleep(hold_time_sec)


def send_key_down(vk_code: int):
    """Press down a virtual key by VK code."""
    inp = INPUT()
    inp.type = INPUT_KEYBOARD
    inp.union.ki.wVk = vk_code
    inp.union.ki.wScan = 0
    inp.union.ki.dwFlags = 0
    _send_input([inp])


def send_key_up(vk_code: int):
    """Release a virtual key by VK code."""
    inp = INPUT()
    inp.type = INPUT_KEYBOARD
    inp.union.ki.wVk = vk_code
    inp.union.ki.wScan = 0
    inp.union.ki.dwFlags = KEYEVENTF_KEYUP
    _send_input([inp])


def get_vk_code(key_name: str) -> Optional[int]:
    """Resolve key name into Win32 VK code."""
    k = key_name.strip().lower()
    if k in VK_MAP:
        return VK_MAP[k]
    # Single alphanumeric character A-Z, 0-9
    if len(k) == 1:
        c = ord(k.upper())
        if (0x30 <= c <= 0x39) or (0x41 <= c <= 0x5A):
            return c
    return None
