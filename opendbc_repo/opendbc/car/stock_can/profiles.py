"""Stock camera CAN layouts. Opt in only after verifying the vehicle and bus."""
from dataclasses import dataclass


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
  lane_geometry: LaneGeometryProfile | None = None


STOCK_CAN_PROFILES: dict[str, StockCanProfile] = {
  "KIA_K8_HEV_PE": StockCanProfile(
    lane_geometry=LaneGeometryProfile(bus=0, message="CCNC_0x1B5", counter_signal="COUNTER", quality_signals=("LEFT_QUAL", "RIGHT_QUAL"),
                                      position_signals=("LEFT_POSITION", "RIGHT_POSITION"), valid_qualities=(2, 3),
                                      saturation_m=511 * 0.0039625,
                                      heading_signals=("LEFT_HEADING", "RIGHT_HEADING"),
                                      curvature_signals=("LEFT_CURVATURE", "RIGHT_CURVATURE")),
  ),
}


def get_stock_can_profile(fingerprint: str) -> StockCanProfile | None:
  return STOCK_CAN_PROFILES.get(fingerprint)
