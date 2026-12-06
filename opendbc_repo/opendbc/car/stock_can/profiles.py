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
  main_path: int = 8
  ramp_paths: tuple[int, ...] = (9,)
  segment_address: int | None = None  # optional 8-byte ADASIS SEGMENT address for sparse route tracking
  position_address: int | None = None  # optional 8-byte ADASIS POSITION heartbeat validating sparse route
  stub_address: int | None = None  # optional 8-byte ADASIS STUB address for exit direction
  route_timeout_ns: int = 240_000_000_000
  position_timeout_ns: int = 2_000_000_000
  profile_timeout_ns: int = 240_000_000_000
  target_lat_accel: float = 1.9
  apply_to_curve_control: bool = True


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
class LaneGeometryProfile:
  bus: int
  message: str
  counter_signal: str
  quality_signals: tuple[str, str]  # left, right
  position_signals: tuple[str, str]  # left, right in metres
  valid_qualities: tuple[int, ...]
  saturation_m: float  # clipped value is excluded, even when quality is high
  positive_right: bool = True
  max_age_ns: int = 150_000_000
  heading_signals: tuple[str, str] | None = None  # optional left, right dy/dx in radians
  curvature_signals: tuple[str, str] | None = None  # optional left, right d2y/dx2 in 1/m
  heading_saturation_rad: float = 511 * 0.000976563
  curvature_saturation_inv_m: float = 32767 * 1e-6


@dataclass(frozen=True, kw_only=True)
class StockCanProfile:
  display_icons: DisplayIconProfile | None = None
  navi_curves: NaviCurveProfile | None = None
  hud_lanes: HudLaneProfile | None = None
  lane_geometry: LaneGeometryProfile | None = None


CCNC_DISPLAY_ICONS = DisplayIconProfile(bus=2, message="CCNC_0x162", slots=(
  (0, "FF_DETECT", "FF_DISTANCE", "FF_LATERAL"),
  (1, "FF_DETECT_ALT", "FF_DISTANCE_ALT", "FF_LATERAL_ALT"),
  (2, "LF_DETECT", "LF_DETECT_DISTANCE", "LF_DETECT_LATERAL"),
  (3, "RF_DETECT", "RF_DETECT_DISTANCE", "RF_DETECT_LATERAL"),
  (4, "LR_DETECT", "LR_DETECT_DISTANCE", "LR_DETECT_LATERAL"),
  (5, "RR_DETECT", "RR_DETECT_DISTANCE", "RR_DETECT_LATERAL"),
))

# Add one entry per validated vehicle. Omit features that the car does not support.
STOCK_CAN_PROFILES: dict[str, StockCanProfile] = {
  # The 2026 PE logs were recorded with the 2023 K8 selected manually.
  # hud_lanes is intentionally omitted: K8 PE's stock camera only sends 0/2 in 0x161,
  # and in-vehicle testing confirmed non-DBC dashed codes 8/10 hide the lane on the PE HUD.
  "KIA_K8_HEV_PE": StockCanProfile(
    display_icons=CCNC_DISPLAY_ICONS,
    navi_curves=NaviCurveProfile(bus=0, message="NEW_MSG_4BA", sources=((0x4BA, 8), (0x4DC, 9)),
                                span_scale_m=2, radius_center=511, radius_scale_m=3.8,
                                max_offset_m=2500, min_span_m=10, max_span_m=500, min_radius_m=25,
                                segment_address=0x4B9, position_address=0x4B4, stub_address=0x4BF),
    lane_geometry=LaneGeometryProfile(bus=0, message="CCNC_0x1B5", counter_signal="COUNTER", quality_signals=("LEFT_QUAL", "RIGHT_QUAL"),
                                      position_signals=("LEFT_POSITION", "RIGHT_POSITION"), valid_qualities=(2, 3),
                                      saturation_m=511 * 0.0039625,
                                      heading_signals=("LEFT_HEADING", "RIGHT_HEADING"),
                                      curvature_signals=("LEFT_CURVATURE", "RIGHT_CURVATURE")),
  ),
}


def get_stock_can_profile(fingerprint: str) -> StockCanProfile | None:
  return STOCK_CAN_PROFILES.get(fingerprint)
