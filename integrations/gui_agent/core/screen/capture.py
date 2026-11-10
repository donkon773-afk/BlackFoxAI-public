"""High-performance screen capture using WinRT DirectX GPU duplication with fallback."""

import time
import logging
from typing import Optional, Tuple
import numpy as np
import dxcam
from integrations.gui_agent.config import CONFIG

logger = logging.getLogger("ScreenCapture")


class ScreenCapture:
    """Thread-safe, hardware-accelerated screen capture manager."""

    def __init__(self, target_fps: float = 5.0):
        self.target_fps = target_fps
        self.frame_interval = 1.0 / target_fps
        self.camera: Optional[dxcam.DXCamera] = None
        self.is_started = False
        self._last_frame: Optional[np.ndarray] = None
        self._last_grab_time: float = 0.0
        self._init_camera()
        if self.camera is None:
            raise RuntimeError("No available capture backend")

    def _init_camera(self):
        """Initialize DXCam with WinRT or fallback."""
        try:
            # Use WinRT backend which works reliably on multi-GPU laptops and Windows 10/11
            self.camera = dxcam.create(backend="winrt")
            self.camera.start(target_fps=int(self.target_fps), video_mode=True)
            self.is_started = True
            logger.info("DXCam initialized with WinRT GPU backend.")
        except Exception as e:
            logger.warning(f"Failed to initialize WinRT backend: {e}. Trying default backend...")
            try:
                self.camera = dxcam.create()
                self.camera.start(target_fps=int(self.target_fps), video_mode=True)
                self.is_started = True
                logger.info("DXCam initialized with default DXGI backend.")
            except Exception as e2:
                logger.error(f"DXCam completely failed to initialize: {e2}")
                self.camera = None

    def get_latest_frame(self) -> Optional[np.ndarray]:
        """
        Grab the newest frame from the GPU buffer in RGB format.
        Takes < 8ms on modern systems.
        """
        if not self.camera or not self.is_started:
            return None

        frame = self.camera.get_latest_frame()
        if frame is not None:
            self._last_frame = frame
        return self._last_frame

    def get_frame_at_5fps(self) -> Tuple[Optional[np.ndarray], bool]:
        """
        Polls for frame synchronized to the 5 FPS schedule (every ~200ms).
        Returns:
            (frame, is_new_5fps_tick)
        """
        now = time.perf_counter()
        elapsed = now - self._last_grab_time
        if elapsed >= self.frame_interval:
            self._last_grab_time = now
            frame = self.get_latest_frame()
            return frame, True
        return self._last_frame, False

    def get_resolution(self) -> Tuple[int, int]:
        """Return (width, height) of the captured screen."""
        frame = self.get_latest_frame()
        if frame is not None:
            h, w = frame.shape[:2]
            return w, h
        # Default fallback
        return CONFIG.screen.max_resolution_width, CONFIG.screen.max_resolution_height

    def stop(self):
        """Stop capture background thread and release resources."""
        if self.camera and self.is_started:
            try:
                self.camera.stop()
            except Exception:
                pass
            try:
                self.camera.release()
            except Exception:
                pass
            self.is_started = False
            logger.info("Screen capture stopped and released.")

    def __del__(self):
        self.stop()
