"""Opt-in Windows acceptance check, confined to its own temporary edit window."""
import argparse
import ctypes
from ctypes import wintypes
import json
import os
from pathlib import Path
import threading
import time


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--python", required=True, help="Optional GUI environment's python.exe")
    parser.add_argument("--input-test", action="store_true", help="Create a test window and type sample text into it")
    args = parser.parse_args()
    if os.name != "nt":
        raise SystemExit("Windows required")
    os.environ["BLACKFOX_GUI_BACKEND"] = "human"
    os.environ["BLACKFOX_GUI_PYTHON"] = str(Path(args.python).resolve(strict=True))
    import node_agent as node
    if not args.input_test:
        started = time.perf_counter()
        result = node.run_gui_action("gui_screenshot")
        out = result.get("output", {})
        print(json.dumps({"ok": result["ok"], "width": out.get("width"), "height": out.get("height"),
                          "elapsed_ms": round((time.perf_counter() - started) * 1000), "error": result.get("error")}, ensure_ascii=True))
        return 0 if result["ok"] else 1

    u = ctypes.WinDLL("user32", use_last_error=True)
    u.SetProcessDPIAware()
    u.CreateWindowExW.argtypes = [wintypes.DWORD, wintypes.LPCWSTR, wintypes.LPCWSTR, wintypes.DWORD,
                                 ctypes.c_int, ctypes.c_int, ctypes.c_int, ctypes.c_int,
                                 wintypes.HWND, wintypes.HMENU, wintypes.HINSTANCE, ctypes.c_void_p]
    u.CreateWindowExW.restype = wintypes.HWND
    u.SetForegroundWindow.argtypes = [wintypes.HWND]
    u.GetForegroundWindow.restype = wintypes.HWND
    u.GetWindowTextW.argtypes = [wintypes.HWND, wintypes.LPWSTR, ctypes.c_int]
    u.ClientToScreen.argtypes = [wintypes.HWND, ctypes.POINTER(wintypes.POINT)]
    u.DestroyWindow.argtypes = [wintypes.HWND]
    u.DispatchMessageW.argtypes = [ctypes.POINTER(wintypes.MSG)]
    u.DispatchMessageW.restype = ctypes.c_ssize_t
    u.PeekMessageW.argtypes = [ctypes.POINTER(wintypes.MSG), wintypes.HWND, wintypes.UINT, wintypes.UINT, wintypes.UINT]
    prior = u.GetForegroundWindow()
    window = u.CreateWindowExW(0, "STATIC", "BlackFox GUI acceptance (temporary)", 0x10CF0000, 100, 100, 640, 260, None, None, None, None)
    edit = u.CreateWindowExW(0, "EDIT", "", 0x50800004, 20, 40, 580, 140, window, None, None, None)
    if not window or not edit:
        raise RuntimeError("Cannot create test window")
    results = []
    try:
        u.SetForegroundWindow(window)
        if u.GetForegroundWindow() != window:
            raise RuntimeError("Test window cannot get foreground; no input sent")
        os.environ["BLACKFOX_GUI_TARGET_HWND"] = str(window)
        point = wintypes.POINT(30, 50)
        u.ClientToScreen(window, ctypes.byref(point))
        sample = "BlackFox: Привет 😀"
        def work():
            for action, params in (("gui_move", {"x": point.x, "y": point.y}),
                                   ("gui_click", {"x": point.x, "y": point.y}),
                                   ("gui_type", {"text": sample}), ("gui_key", {"key": "LEFT"})):
                result = node.run_gui_action(action, params)
                results.append({"action": action, "ok": result["ok"], "error": result.get("error")})
                if not result["ok"]:
                    break
        worker = threading.Thread(target=work)
        worker.start()
        message = wintypes.MSG()
        deadline = time.monotonic() + 60
        while worker.is_alive() and time.monotonic() < deadline:
            while u.PeekMessageW(ctypes.byref(message), None, 0, 0, 1):
                u.TranslateMessage(ctypes.byref(message))
                u.DispatchMessageW(ctypes.byref(message))
            time.sleep(0.01)
        if worker.is_alive():
            raise RuntimeError("Acceptance timed out")
        text = ctypes.create_unicode_buffer(200)
        u.GetWindowTextW(edit, text, len(text))
        success = len(results) == 4 and all(r["ok"] for r in results) and text.value == sample
        print(json.dumps({"ok": success, "actions": results, "text_matched": text.value == sample}, ensure_ascii=True))
        return 0 if success else 1
    finally:
        os.environ.pop("BLACKFOX_GUI_TARGET_HWND", None)
        u.DestroyWindow(window)
        if prior:
            u.SetForegroundWindow(prior)


if __name__ == "__main__":
    raise SystemExit(main())
