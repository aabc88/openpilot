"""Select stock CAN features by CarParams.carFingerprint. Bus numbers are physical
channels of the vehicle Panda, independent of harness routing and Panda count.
"""

from dataclasses import dataclass


@dataclass(frozen=True, kw_only=True)
class DisplayIconProfile:
  bus: int
  message: str
  slots: tuple[tuple[int, str, str, str], ...]  # zone, icon enum, longitudinal metres, lateral metres
  max_age_ns: int = 100_000_000
  kind_overrides: tuple[tuple[str, str], ...] = ()  # exact DBC label, StockDisplayIcon.Kind name
  # Use a separate RX-only parser if the vehicle interface does not already decode this input.
  dedicated_rx: bool = False


@dataclass(frozen=True, kw_only=True)
class NaviCurveProfile:
  bus: int
  message: str  # existing PROSHORT layout
  sources: tuple[tuple[int, int], ...]  # CAN address, expected path index
  span_scale_m: int
  radius_center: int
  radius_scale_m: float  # signed metres per code, positive radius means left
  max_offset_m: int
  min_span_m: int
  max_span_m: int
  min_radius_m: float
  copy_window_ns: int = 200_000_000
  max_age_ns: int = 2_000_000_000


@dataclass(frozen=True, kw_only=True)
class HudLaneProfile:
  message_name: str
  bus: int
  max_age_ns: int = 150_000_000
  dashed_types: tuple[int, ...] = (0, 5)
  paint_colors: tuple[int, ...] = (1, 2, 3)
  confidence_levels: tuple[int, ...] = (2, 3)
  dashed_styles: tuple[tuple[int, int], ...] = ((2, 8), (6, 10))  # normal -> dashed ccNC display code
  dedicated_rx: bool = False


@dataclass(frozen=True, kw_only=True)
class StockCanProfile:
  display_icons: DisplayIconProfile | None = None
  navi_curves: NaviCurveProfile | None = None
  hud_lanes: HudLaneProfile | None = None


CCNC_DISPLAY_ICONS = DisplayIconProfile(bus=2, message="CCNC_0x162", slots=(
  (0, "FF_DETECT", "FF_DISTANCE", "FF_LATERAL"),
  (1, "FF_DETECT_ALT", "FF_DISTANCE_ALT", "FF_LATERAL_ALT"),
  (2, "LF_DETECT", "LF_DETECT_DISTANCE", "LF_DETECT_LATERAL"),
  (3, "RF_DETECT", "RF_DETECT_DISTANCE", "RF_DETECT_LATERAL"),
  (4, "LR_DETECT", "LR_DETECT_DISTANCE", "LR_DETECT_LATERAL"),
  (5, "RR_DETECT", "RR_DETECT_DISTANCE", "RR_DETECT_LATERAL"),
))

K8_HYBRID_STOCK_CAN = StockCanProfile(
  display_icons=CCNC_DISPLAY_ICONS,
  navi_curves=NaviCurveProfile(bus=0, message="NEW_MSG_4BA", sources=((0x4BA, 8), (0x4DC, 9)),
                              span_scale_m=2, radius_center=511, radius_scale_m=3.8,
                              max_offset_m=2500, min_span_m=10, max_span_m=500, min_radius_m=25),
  hud_lanes=HudLaneProfile(bus=1, message_name="CAM_0x362"),
)

# Add one entry per validated vehicle. Omit features that the car does not support.
STOCK_CAN_PROFILES: dict[str, StockCanProfile] = {
  "KIA_K8_HEV_1ST_GEN": K8_HYBRID_STOCK_CAN,
  "KIA_K8_HEV_PE": K8_HYBRID_STOCK_CAN,
}


def get_stock_can_profile(fingerprint: str) -> StockCanProfile | None:
  return STOCK_CAN_PROFILES.get(fingerprint)
