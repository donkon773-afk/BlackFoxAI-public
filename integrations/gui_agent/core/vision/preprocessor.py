"""Image preprocessing and coordinate normalization for VLM."""

import base64
from typing import Tuple
import cv2
import numpy as np


class ImagePreprocessor:
    """Prepares screen frames for VLM inference and handles coordinate conversions."""

    @staticmethod
    def to_jpeg_bytes(frame: np.ndarray, quality: int = 75) -> bytes:
        """Encode RGB/BGR frame to JPEG bytes with specified quality."""
        # OpenCV imencode expects BGR
        if len(frame.shape) == 3 and frame.shape[2] == 3:
            bgr = cv2.cvtColor(frame, cv2.COLOR_RGB2BGR)
        else:
            bgr = frame
        success, buffer = cv2.imencode('.jpg', bgr, [int(cv2.IMWRITE_JPEG_QUALITY), quality])
        if not success:
            raise RuntimeError("Failed to encode image to JPEG")
        return buffer.tobytes()

    @staticmethod
    def to_base64_data_url(frame: np.ndarray, quality: int = 75) -> str:
        """Convert frame into standard base64 data URL string for VLM payload."""
        jpeg_bytes = ImagePreprocessor.to_jpeg_bytes(frame, quality=quality)
        b64_str = base64.b64encode(jpeg_bytes).decode('utf-8')
        return f"data:image/jpeg;base64,{b64_str}"

    @staticmethod
    def norm_to_pixel(nx: float, ny: float, width: int, height: int) -> Tuple[int, int]:
        """
        Convert normalized coordinate (0..1000) to actual screen pixel (x, y).
        Standard for modern VLMs (Gemini, UI-TARS, etc.).
        """
        # If coordinates are given in 0..1 float format:
        if 0.0 <= nx <= 1.0 and 0.0 <= ny <= 1.0:
            px = int(round(nx * (width - 1)))
            py = int(round(ny * (height - 1)))
            return px, py

        # If coordinates are given in 0..1000 format:
        px = int(round((nx / 1000.0) * (width - 1)))
        py = int(round((ny / 1000.0) * (height - 1)))
        return max(0, min(width - 1, px)), max(0, min(height - 1, py))

    @staticmethod
    def pixel_to_norm(px: int, py: int, width: int, height: int) -> Tuple[int, int]:
        """Convert screen pixel (x, y) to normalized (0..1000) coordinate."""
        nx = int(round((px / max(1, width - 1)) * 1000.0))
        ny = int(round((py / max(1, height - 1)) * 1000.0))
        return nx, ny
