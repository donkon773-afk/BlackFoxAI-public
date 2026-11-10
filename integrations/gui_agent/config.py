"""Peripheral settings, independent of provider credentials and web servers."""
from types import SimpleNamespace

CONFIG = SimpleNamespace(
    mouse=SimpleNamespace(min_duration=0.15, max_duration=0.85, fitts_a=0.08,
        fitts_b=0.07, update_hz=120, overshoot_prob=0.65, overshoot_scale=7.0,
        jitter_std=0.6, click_hold_min=0.040, click_hold_max=0.085,
        pre_click_pause=0.035, post_click_pause=0.045),
    keyboard=SimpleNamespace(char_delay_mean=0.038, char_delay_std=0.010,
        space_pause_mean=0.070, punctuation_pause_mean=0.090, key_hold_time=0.020),
    screen=SimpleNamespace(max_resolution_width=1920, max_resolution_height=1080),
)
