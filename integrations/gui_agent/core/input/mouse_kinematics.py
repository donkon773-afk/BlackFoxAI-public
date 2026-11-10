"""Human-like mouse movement kinematics engine using Bézier curves and Fitts's Law."""

import math
import random
import time
from typing import Tuple, List, Optional
from integrations.gui_agent.config import CONFIG
from integrations.gui_agent.core.input.win32_input import (
    get_cursor_position,
    send_mouse_move_abs,
    send_mouse_down,
    send_mouse_up,
    send_mouse_wheel,
)


def _minimum_jerk(t: float) -> float:
    """
    Biological minimum-jerk trajectory function.
    t in [0, 1] -> u in [0, 1].
    First and second derivatives are zero at boundaries (smooth start and stop).
    """
    t = max(0.0, min(1.0, t))
    return 10.0 * (t ** 3) - 15.0 * (t ** 4) + 6.0 * (t ** 5)


def _cubic_bezier(p0: Tuple[float, float], p1: Tuple[float, float],
                  p2: Tuple[float, float], p3: Tuple[float, float],
                  t: float) -> Tuple[float, float]:
    """Calculate point along cubic Bézier curve at parameter t in [0, 1]."""
    u = 1.0 - t
    tt = t * t
    uu = u * u
    uuu = uu * u
    ttt = tt * t

    x = uuu * p0[0] + 3.0 * uu * t * p1[0] + 3.0 * u * tt * p2[0] + ttt * p3[0]
    y = uuu * p0[1] + 3.0 * uu * t * p1[1] + 3.0 * u * tt * p2[1] + ttt * p3[1]
    return x, y


def generate_human_path(
    start: Tuple[int, int],
    end: Tuple[int, int],
    duration: Optional[float] = None,
    target_width: float = 35.0,
) -> Tuple[List[Tuple[int, int, float]], float]:
    """
    Generate a series of (x, y, timestamp) waypoints from start to end that mimic
    a human arm/wrist movement.

    Returns:
        waypoints: List of (x, y, target_time_offset)
        total_duration: Movement duration in seconds
    """
    x0, y0 = float(start[0]), float(start[1])
    x3, y3 = float(end[0]), float(end[1])

    dx = x3 - x0
    dy = y3 - y0
    distance = math.hypot(dx, dy)

    # If already at target or virtually there
    if distance < 3.0:
        return [(int(x3), int(y3), 0.0)], 0.01

    # 1. Fitts's Law duration calculation
    if duration is None:
        cfg = CONFIG.mouse
        # Index of difficulty: ID = log2(1 + D/W)
        id_fitts = math.log2(1.0 + distance / max(10.0, target_width))
        calc_duration = cfg.fitts_a + cfg.fitts_b * id_fitts
        # Add random natural variance (+/- 10%)
        calc_duration *= random.uniform(0.92, 1.10)
        duration = max(cfg.min_duration, min(cfg.max_duration, calc_duration))

    # 2. Check for micro-overshoot and corrective submovement
    has_overshoot = (random.random() < CONFIG.mouse.overshoot_prob) and (distance > 60.0)
    actual_end_x, actual_end_y = x3, y3

    if has_overshoot:
        angle = math.atan2(dy, dx)
        overshoot_len = min(distance * 0.08, CONFIG.mouse.overshoot_scale) * random.uniform(0.6, 1.2)
        # Shift primary movement end slightly past target
        primary_end_x = x3 + math.cos(angle) * overshoot_len
        primary_end_y = y3 + math.sin(angle) * overshoot_len
        primary_duration = duration * random.uniform(0.78, 0.85)
        correction_duration = duration - primary_duration
    else:
        primary_end_x, primary_end_y = x3, y3
        primary_duration = duration
        correction_duration = 0.0

    # 3. Bézier Control points with human curvature
    angle = math.atan2(dy, dx)
    # Perpendicular unit vector
    perp_x = -math.sin(angle)
    perp_y = math.cos(angle)

    # Curvature deviations
    dev_scale = distance * 0.18
    dev1 = random.gauss(0, dev_scale)
    dev2 = random.gauss(0, dev_scale * 0.75)

    p0 = (x0, y0)
    p1 = (x0 + dx * 0.33 + perp_x * dev1, y0 + dy * 0.33 + perp_y * dev1)
    p2 = (x0 + dx * 0.67 + perp_x * dev2, y0 + dy * 0.67 + perp_y * dev2)
    p3 = (primary_end_x, primary_end_y)

    # 4. Generate points at update_hz frequency
    hz = CONFIG.mouse.update_hz
    num_steps = max(5, int(primary_duration * hz))
    waypoints: List[Tuple[int, int, float]] = []

    for i in range(num_steps + 1):
        t_linear = i / float(num_steps)
        t_eased = _minimum_jerk(t_linear)
        bx, by = _cubic_bezier(p0, p1, p2, p3, t_eased)

        # Subtle Gaussian motor tremor (sub-pixel or near pixel)
        jitter = random.gauss(0, CONFIG.mouse.jitter_std)
        # Jitter is smaller near the end of movement
        damping = 1.0 - (0.5 * t_linear)
        bx += jitter * damping
        by += jitter * damping

        t_offset = primary_duration * t_linear
        waypoints.append((int(round(bx)), int(round(by)), t_offset))

    # 5. Append corrective submovement if overshoot was triggered
    if has_overshoot:
        corr_steps = max(4, int(correction_duration * hz))
        start_corr_x, start_corr_y = waypoints[-1][0], waypoints[-1][1]
        for j in range(1, corr_steps + 1):
            ct_linear = j / float(corr_steps)
            ct_eased = _minimum_jerk(ct_linear)
            cx = start_corr_x + (actual_end_x - start_corr_x) * ct_eased
            cy = start_corr_y + (actual_end_y - start_corr_y) * ct_eased
            t_offset = primary_duration + correction_duration * ct_linear
            waypoints.append((int(round(cx)), int(round(cy)), t_offset))

    # Ensure last waypoint is exactly the target
    waypoints[-1] = (int(actual_end_x), int(actual_end_y), duration)
    return waypoints, duration


class HumanMouse:
    """High-level mouse controller with human-like physical kinematics."""

    def __init__(self):
        self.config = CONFIG.mouse

    def get_position(self) -> Tuple[int, int]:
        """Get current mouse position."""
        return get_cursor_position()

    def move_to(
        self,
        target_x: int,
        target_y: int,
        duration: Optional[float] = None,
        humanize: bool = True,
        target_width: float = 35.0,
    ):
        """
        Move the mouse smoothly to (target_x, target_y) using human-like motion.
        """
        curr_x, curr_y = self.get_position()
        if curr_x == target_x and curr_y == target_y:
            return

        if not humanize:
            send_mouse_move_abs(target_x, target_y)
            return

        waypoints, total_duration = generate_human_path(
            (curr_x, curr_y),
            (target_x, target_y),
            duration=duration,
            target_width=target_width,
        )

        start_time = time.perf_counter()
        for wx, wy, t_target in waypoints:
            elapsed = time.perf_counter() - start_time
            sleep_time = t_target - elapsed
            if sleep_time > 0.001:
                time.sleep(sleep_time)
            send_mouse_move_abs(wx, wy)

        # Micro-hesitation upon reaching target (visual acquisition delay)
        time.sleep(random.uniform(self.config.pre_click_pause * 0.5, self.config.pre_click_pause))

    def click(self, x: Optional[int] = None, y: Optional[int] = None, button: str = "left"):
        """
        Move to (x, y) if specified and perform a natural human click.
        """
        if x is not None and y is not None:
            self.move_to(x, y)

        time.sleep(random.uniform(self.config.pre_click_pause, self.config.pre_click_pause * 1.5))
        send_mouse_down(button)
        # Natural click hold duration
        hold = random.uniform(self.config.click_hold_min, self.config.click_hold_max)
        try:
            time.sleep(hold)
        finally:
            send_mouse_up(button)
        time.sleep(random.uniform(self.config.post_click_pause, self.config.post_click_pause * 1.5))

    def double_click(self, x: Optional[int] = None, y: Optional[int] = None):
        """Perform a natural double click."""
        if x is not None and y is not None:
            self.move_to(x, y)

        self.click(button="left")
        # Inter-click delay in human double-click is 60-110ms
        time.sleep(random.uniform(0.065, 0.110))
        self.click(button="left")

    def right_click(self, x: Optional[int] = None, y: Optional[int] = None):
        """Perform a natural right click."""
        self.click(x, y, button="right")

    def drag_and_drop(
        self,
        start_x: int,
        start_y: int,
        end_x: int,
        end_y: int,
        duration: Optional[float] = None,
    ):
        """
        Human-like drag and drop from (start_x, start_y) to (end_x, end_y).
        """
        self.move_to(start_x, start_y)
        time.sleep(self.config.pre_click_pause)
        send_mouse_down("left")
        try:
            time.sleep(0.06)
            self.move_to(end_x, end_y, duration=duration if duration else 0.65)
            time.sleep(0.05)
        finally:
            send_mouse_up("left")
        time.sleep(self.config.post_click_pause)

    def scroll(self, clicks: int):
        """
        Human-like stepped mouse scrolling.
        """
        sign = 1 if clicks > 0 else -1
        total = abs(clicks)
        for _ in range(total):
            send_mouse_wheel(sign)
            # Natural notch wheel interval: 30-70ms
            time.sleep(random.uniform(0.035, 0.070))
