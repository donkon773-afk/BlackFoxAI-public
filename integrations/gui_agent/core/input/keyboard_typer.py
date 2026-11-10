"""Human-like fast keyboard typing engine with natural cadence and full Unicode support."""

import random
import time
from typing import List, Union
from integrations.gui_agent.config import CONFIG
from integrations.gui_agent.core.input.win32_input import (
    send_unicode_char,
    send_key_down,
    send_key_up,
    get_vk_code,
)


class HumanKeyboard:
    """Keyboard controller typing faster than humans (~130-170 WPM) with natural cadence."""

    def __init__(self):
        self.config = CONFIG.keyboard

    def type_text(self, text: str):
        """
        Type a string with natural, human-like cadence, faster than normal human typing.
        Supports Russian, English, numbers, symbols, spaces, newlines.
        """
        for char in text:
            if char == '\n':
                self.press_key('enter')
                time.sleep(random.uniform(0.08, 0.15))
                continue
            if char == '\t':
                self.press_key('tab')
                time.sleep(random.uniform(0.05, 0.10))
                continue

            # Key press duration
            hold_time = max(0.010, random.gauss(self.config.key_hold_time, 0.004))
            send_unicode_char(char, hold_time_sec=min(0.030, hold_time))

            # Determine inter-keystroke pause based on character type
            if char == ' ':
                pause = max(0.035, random.gauss(self.config.space_pause_mean, 0.015))
            elif char in '.,;:!?-':
                pause = max(0.045, random.gauss(self.config.punctuation_pause_mean, 0.020))
            else:
                pause = max(0.018, random.gauss(self.config.char_delay_mean, self.config.char_delay_std))

            time.sleep(min(0.080, pause))

    def press_key(self, key_name: str):
        """Press and release a single key (e.g. 'enter', 'esc', 'backspace')."""
        vk = get_vk_code(key_name)
        if vk is not None:
            send_key_down(vk)
            time.sleep(max(0.015, random.gauss(self.config.key_hold_time, 0.003)))
            send_key_up(vk)
        else:
            # Fallback to unicode
            send_unicode_char(key_name)

    def hotkey(self, *keys: str):
        """
        Execute a key combination (e.g., hotkey('win', 'r') or hotkey('ctrl', 'c')).
        Simulates natural sequential key press and release in reverse order.
        """
        vk_codes = []
        for k in keys:
            vk = get_vk_code(k)
            if vk is not None:
                vk_codes.append(vk)

        if not vk_codes:
            return

        pressed = []
        try:
            for vk in vk_codes:
                send_key_down(vk)
                pressed.append(vk)
                time.sleep(0.015)
            time.sleep(0.035)
        finally:
            for vk in reversed(pressed):
                send_key_up(vk)
