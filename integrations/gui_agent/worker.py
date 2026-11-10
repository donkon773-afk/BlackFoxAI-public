"""One bounded GUI primitive over stdin/stdout. No network listener or LLM access.

The hub owns planning, permissions, confirmations, cancellation between steps and
verification screenshots. Optional third-party imports stay in this subprocess.
"""
import ctypes
from ctypes import wintypes
import json
import math
from pathlib import Path
import sys

ROOT = Path(__file__).resolve().parents[2]
if str(ROOT) not in sys.path:
    sys.path.insert(0, str(ROOT))

KEYS = frozenset(("ENTER", "TAB", "ESC", "UP", "DOWN", "LEFT", "RIGHT",
    "BACKSPACE", "DELETE", "SPACE", "F5", "CTRL+L", "CTRL+A", "CTRL+C",
    "CTRL+V", "CTRL+S", "CTRL+W", "CTRL+SHIFT+N", "CTRL+SHIFT+P", "ALT+F4"))


def ensure_desktop():
    """Fail closed for Session 0, lock screens, UAC and missing input desktops."""
    import os
    sid = wintypes.DWORD()
    if not ctypes.windll.kernel32.ProcessIdToSessionId(os.getpid(), ctypes.byref(sid)) or not sid.value:
        raise RuntimeError("Interactive Windows session required")
    u = ctypes.WinDLL("user32", use_last_error=True)
    # Optional foreground constraint for controlled acceptance tests/workflows.
    target = os.environ.get("BLACKFOX_GUI_TARGET_HWND")
    if target:
        u.GetForegroundWindow.restype = wintypes.HWND
        if u.GetForegroundWindow() != int(target):
            raise RuntimeError("Target window lost foreground; action stopped")
    u.OpenInputDesktop.argtypes = [wintypes.DWORD, wintypes.BOOL, wintypes.DWORD]
    u.OpenInputDesktop.restype = ctypes.c_void_p
    u.GetUserObjectInformationW.argtypes = [ctypes.c_void_p, ctypes.c_int, ctypes.c_void_p, wintypes.DWORD, ctypes.POINTER(wintypes.DWORD)]
    u.CloseDesktop.argtypes = [ctypes.c_void_p]
    desktop = u.OpenInputDesktop(0, False, 1)
    if not desktop:
        raise RuntimeError("Input desktop is unavailable")
    try:
        name, needed = ctypes.create_unicode_buffer(128), wintypes.DWORD()
        if not u.GetUserObjectInformationW(desktop, 2, name, ctypes.sizeof(name), ctypes.byref(needed)) or name.value.lower() != "default":
            raise RuntimeError("Secure or locked desktop; action stopped")
    finally:
        u.CloseDesktop(desktop)


def validate(action, args, width, height):
    if not isinstance(args, dict):
        raise ValueError("args must be an object")
    if not (1 <= width <= 16000 and 1 <= height <= 16000 and width * height <= 16_000_000):
        raise ValueError("Invalid screen dimensions")
    if action != "gui_screenshot" and any(key in args and args[key] != actual
            for key, actual in (("screen_width", width), ("screen_height", height))):
        raise ValueError("Desktop dimensions changed; request a fresh screenshot")
    def integer(name, low, high, default=None):
        value = args.get(name, default)
        if isinstance(value, bool) or not isinstance(value, (int, float)) or not math.isfinite(value) or int(value) != value or not low <= value <= high:
            raise ValueError("Invalid " + name)
        return int(value)
    if action == "gui_screenshot":
        return {}
    if action in ("gui_click", "gui_move", "gui_drag"):
        out = {"x": integer("x", 0, width - 1), "y": integer("y", 0, height - 1)}
        if action == "gui_click":
            out["clicks"] = integer("clicks", 1, 2, 1)
            out["button"] = args.get("button", "left")
            if out["button"] not in ("left", "right", "middle"):
                raise ValueError("Invalid mouse button")
        if action == "gui_drag":
            out.update(start_x=integer("start_x", 0, width - 1), start_y=integer("start_y", 0, height - 1))
        return out
    if action == "gui_scroll":
        return {"clicks": integer("clicks", -20, 20)}
    if action == "gui_type":
        text = args.get("text")
        if not isinstance(text, str) or not 1 <= len(text) <= 100 or any(ord(c) < 32 for c in text):
            raise ValueError("Human typing accepts 1..100 printable characters per step; use gui_key for Enter/Tab")
        return {"text": text}
    if action == "gui_key":
        key = args.get("key")
        if not isinstance(key, str) or key.upper() not in KEYS:
            raise ValueError("Unsupported key")
        return {"key": key.upper()}
    raise ValueError("Unsupported GUI action")


def execute(action, args):
    ensure_desktop()
    from integrations.gui_agent.core.input import win32_input as win
    width, height = win.get_screen_size()
    args = validate(action, args, width, height)
    # Recheck desktop on every input event, including long trajectories/typing.
    win.before_input = ensure_desktop
    if action == "gui_screenshot":
        from integrations.gui_agent.core.screen.capture import ScreenCapture
        from integrations.gui_agent.core.vision.preprocessor import ImagePreprocessor
        cap = ScreenCapture(target_fps=5)
        try:
            frame = cap.get_latest_frame()
            if frame is None:
                raise RuntimeError("Screen capture unavailable")
            h, w = frame.shape[:2]
            if (w, h) != (width, height):
                raise RuntimeError("Capture and input dimensions differ")
            return {"data_url": ImagePreprocessor.to_base64_data_url(frame), "width": w, "height": h, "backend": "dxcam"}
        finally:
            cap.stop()
    from integrations.gui_agent.core.input.mouse_kinematics import HumanMouse
    from integrations.gui_agent.core.input.keyboard_typer import HumanKeyboard
    mouse, keyboard = HumanMouse(), HumanKeyboard()
    if action == "gui_click":
        mouse.move_to(args["x"], args["y"])
        for _ in range(args["clicks"]):
            mouse.click(button=args["button"])
    elif action == "gui_move":
        mouse.move_to(args["x"], args["y"])
    elif action == "gui_drag":
        mouse.drag_and_drop(args["start_x"], args["start_y"], args["x"], args["y"])
    elif action == "gui_scroll":
        mouse.scroll(args["clicks"])
    elif action == "gui_type":
        keyboard.type_text(args["text"])
    elif action == "gui_key":
        keyboard.hotkey(*args["key"].lower().split("+"))
    return {"action": action[4:], "backend": "human", "characters": len(args["text"])} if action == "gui_type" else {"action": action[4:], "backend": "human"}


def main():
    try:
        request = json.loads(sys.stdin.buffer.read(64001).decode("utf-8"))
        result = {"ok": True, "output": execute(request["action"], request.get("args", {}))}
    except Exception as exc:
        # Never echo request text, screenshots, credentials, or exception payloads.
        result = {"ok": False, "error": "GUI worker failed: " + (str(exc) if type(exc) is RuntimeError else type(exc).__name__)}
    sys.stdout.write(json.dumps(result, ensure_ascii=True))


if __name__ == "__main__":
    main()
