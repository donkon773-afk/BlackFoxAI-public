"""Fast perceptual frame difference calculator to skip redundant VLM calls."""

import cv2
import numpy as np
from typing import Optional


class FrameDiffDetector:
    """Calculates visual difference between consecutive frames in < 1ms."""

    def __init__(self, thumbnail_size: tuple[int, int] = (160, 90)):
        self.thumbnail_size = thumbnail_size
        self._prev_thumb: Optional[np.ndarray] = None

    def calculate_diff(self, frame: np.ndarray) -> float:
        """
        Calculate normalized mean absolute difference between current frame and previous frame.
        Returns:
            diff_ratio in [0.0, 1.0].
            0.0 = completely identical, 1.0 = completely different.
        """
        if frame is None:
            return 0.0

        # Downscale to small thumbnail for sub-millisecond diffing
        small = cv2.resize(frame, self.thumbnail_size, interpolation=cv2.INTER_AREA)
        # Convert to grayscale
        if len(small.shape) == 3:
            gray = cv2.cvtColor(small, cv2.COLOR_RGB2GRAY)
        else:
            gray = small

        if self._prev_thumb is None:
            self._prev_thumb = gray
            return 1.0  # First frame is always considered changed

        diff = cv2.absdiff(gray, self._prev_thumb)
        diff_score = float(np.mean(diff)) / 255.0
        self._prev_thumb = gray
        return diff_score

    def reset(self):
        """Reset history."""
        self._prev_thumb = None
