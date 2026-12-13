"""Read-only turn guidance for the external display. Never promote a junction to a route."""
from __future__ import annotations

from dataclasses import dataclass
from functools import lru_cache
import math


@dataclass(frozen=True, slots=True)
class StockTurn:
    info: int
    distance_m: float
    display_type: int = 0
    path_fresh: bool = False


def stock_turn(car_state, *, valid: bool, age: float, path_fresh: bool) -> StockTurn | None:
    if (not valid or not 0 <= age <= .30 or not getattr(car_state, "canValid", False)
            or getattr(car_state, "canTimeout", False)):
        return None
    source = getattr(car_state, "vehicleNaviTurnSource", 0)
    info = getattr(car_state, "vehicleNaviTurnInfo", -1)
    if source in (2, 3):
        # ADASIS city turns and selected branches both need a calculated route.
        # vehicleNaviActive can drop between unrelated camera/bump announcements.
        if (not getattr(car_state, "vehicleNaviCurveRouteActive", False)
                or getattr(car_state, "vehicleNaviCurveRouteState", 0) != 1
                or info not in ((1, 2) if source == 2 else (3, 4))):
            return None
    elif source != 1 or info not in (1, 2, 3, 4, 6, 7, 8, 9, 10):
        return None
    distance = getattr(car_state, "vehicleNaviTurnDistance", None)
    # The controller may retain a turn for 35 m past the node. Don't show a passed turn.
    if distance is None or not math.isfinite(distance) or distance <= 0:
        return None
    display_type = getattr(car_state, "vehicleNaviTurnDisplayType", 0) if source == 1 else 0
    return StockTurn(info, distance, display_type, path_fresh)


@lru_cache(maxsize=64)
def turn_label(info: int, display_type: int, korean: bool) -> str:
    # Keep explicit HU icons consistent with the Carrot routing labels.
    from openpilot.selfdrive.carrot.vehicle_navi_guidance import ROUNDABOUT_GUIDANCE, VehicleNaviGuidance
    if info == 9:
        return "직진" if korean else "Straight"
    language = "ko" if korean else "en"
    if info == 10:
        item = ROUNDABOUT_GUIDANCE.get(display_type)
        return item[1][language] if item else ("회전교차로" if korean else "Roundabout")
    labels = VehicleNaviGuidance()
    labels.lang = language
    return labels._vehicle_navi_tbt_label(display_type, info)
