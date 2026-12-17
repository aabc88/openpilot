"""Display-only lane position and stationary road geometry for screen 8."""

from __future__ import annotations

from dataclasses import dataclass
import math
from typing import TYPE_CHECKING

from cluster_config import YELLOW

if TYPE_CHECKING:
    from cluster_models import ClusterUiState
    from cluster_scene import ClusterScene, MeshStrip
    from cluster_stock_guidance import StockLanes


@dataclass(frozen=True, slots=True)
class RoadLines:
    scene_shift_x_m: float
    road_edges: tuple[MeshStrip, ...]
    lane_markings: tuple[MeshStrip, ...]


class StoppedRoadLines:
    # vEgo can fluctuate a few cm/s at rest. Use the measured value, never the
    # rounded speedometer, and don't delay the first moving frame.
    STOP_KPH = .18
    SETTLE_S = .35
    CHANGE_S = .60

    def __init__(self) -> None:
        self.reset()

    def reset(self) -> None:
        self._last = self._since = self._changed = None
        self._context = self._layout = self._pending = None
        self._lines: RoadLines | None = None

    def update(self, state: ClusterUiState, scene: ClusterScene, now: float, dark: bool) -> RoadLines | None:
        if not 0 <= state.speed_kph <= self.STOP_KPH or state.lane_change_phase == "changing":
            if self._last is not None:
                self.reset()
            return None

        context = (state.car_fingerprint, state.camera_view_mode, state.surround_view_active, dark)
        if context != self._context or self._last is None or not 0 <= now - self._last <= .4:
            self.reset()
            self._since = now
            self._context = context
        self._last = now
        if now - self._since < self.SETTLE_S:
            return None

        # Changes in position, width and curvature are noise at rest. New or
        # lost markings must persist before replacing the snapshot.
        layout = (
            tuple((i, line.style, line.color) for i, line in enumerate(state.lanes) if line.visible),
            state.left_road_edge_offset is not None, state.right_road_edge_offset is not None,
            bool(scene.lane_markings), bool(scene.road_edges),
        )
        if self._lines is not None:
            if layout == self._layout:
                self._pending = None
                return self._lines
            if layout != self._pending:
                self._pending, self._changed = layout, now
            if now - self._changed < self.CHANGE_S:
                return self._lines

        self._layout, self._pending = layout, None
        self._lines = RoadLines(scene.scene_shift_x_m, scene.road_edges, scene.lane_markings)
        return self._lines


class LaneHint:
    """Fill gaps in the HUD only. Never write a guess into StockLanes or the planner."""
    CONFIRM_S = .65
    HOLD_S = 2.

    def __init__(self) -> None:
        self.reset()

    def reset(self) -> None:
        self._total = self._shown = self._pending = 0
        self._last = self._seen = self._since = -math.inf

    def _candidate(self, state: ClusterUiState, total: int) -> int:
        if total == 1:
            return 1
        # The stock camera can still see a solid yellow centerline when
        # vision measures the opposing carriageway as more room on the left.
        for line in state.lanes:
            if line.visible and -.75 <= line.offset <= -.25 and line.color == YELLOW and line.style == "solid":
                return 1
        # These are margins outside the ego lane, not distances from the
        # vehicle center. Normalizing both sides helps on narrower roads.
        left, right = state.left_road_edge_distance_m, state.right_road_edge_distance_m
        width = state.lane_width_m if 2.4 <= state.lane_width_m <= 4.6 else 3.5
        have_left = left is not None and 0 <= left <= 20.
        have_right = right is not None and 0 <= right <= 20.
        lo, hi = 1 + int(state.extra_left_lane_visible), total - int(state.extra_right_lane_visible)
        if lo > hi:
            lo, hi = 1, total
        if lo == hi:
            return lo
        if have_left and have_right:
            if left + right < .5 * width:
                return 0
            slots = (total - 1) * left / (left + right)
        elif have_left:
            slots = left / width
        elif have_right:
            slots = total - 1 - right / width
        else:
            return 0
        # Allow some jitter around the midpoint between two lane numbers.
        if lo <= self._shown <= hi and abs(slots - (self._shown - 1)) < .7:
            return self._shown
        return min(hi, max(lo, 1 + math.floor(slots + .5)))

    def update(self, state: ClusterUiState, lanes: StockLanes | None, now: float | None) -> int:
        if now is None or (lanes is not None and not 1 <= lanes.total < 15):
            self.reset()
            return 0
        if lanes is None:
            # Hide immediately on missing CAN, but keep the previous position
            # across a single dropped frame. Do not advance its timestamp.
            self._pending = 0
            return 0
        if self._total != lanes.total or not 0 <= now - self._last <= .4:
            self.reset()
        self._last, self._total = now, lanes.total
        if 1 <= lanes.current <= lanes.total:
            self._shown, self._pending, self._seen = lanes.current, 0, now
            return 0  # The normal lane strip has priority.
        if self._shown and 0 <= state.speed_kph <= StoppedRoadLines.STOP_KPH:
            self._pending, self._seen = 0, now
            return self._shown
        candidate = self._candidate(state, lanes.total)
        if not candidate:
            self._pending = 0
            if now - self._seen > self.HOLD_S:
                self._shown = 0
            return self._shown
        self._seen = now
        if candidate != self._pending:
            self._pending, self._since = candidate, now
        if not self._shown or now - self._since >= self.CONFIRM_S:
            self._shown = candidate
        return self._shown
