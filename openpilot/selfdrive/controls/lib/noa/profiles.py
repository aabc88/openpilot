"""Vehicle capability profiles for modular NOA/NOD sensor fusion.

Any openpilot car works out of the box with DEFAULT_NOA_PROFILE using standard
cereal messages (liveTracks, radarState, modelV2 roadEdges, carState, carrotMan).
Vehicles with validated OEM streams (such as KIA_K8_HEV_PE's 6-zone display icons
and stock lane geometry, or another car's optional raw-CAN plugin) opt in by
fingerprint without ever affecting or misparsing other cars.
"""
from __future__ import annotations

from dataclasses import dataclass, field
from typing import Callable, Dict, Optional, Tuple

from openpilot.selfdrive.controls.lib.noa.config import DEFAULT_NOA_CONFIG, NoaConfig


@dataclass(frozen=True)
class NoaVehicleProfile:
  name: str
  use_live_tracks: bool = True
  live_tracks_allowed_sources: Tuple[str, ...] = ("frontRadar", "corner235", "corner180", "corner430", "radar")
  use_radar_state_fallback: bool = True
  use_model_road_edges: bool = True
  use_stock_display_icons: bool = False
  stock_display_icon_max_age_ms: int = 350
  use_stock_lane_geometry: bool = False
  use_stock_navi_junction: bool = True
  prefer_carstate_vcruise_kph: bool = True
  # Optional fingerprint-gated raw CAN adapter factory (never enabled by default)
  raw_can_adapter_factory: Optional[Callable[[], object]] = None
  config: NoaConfig = field(default_factory=lambda: DEFAULT_NOA_CONFIG)


DEFAULT_NOA_PROFILE = NoaVehicleProfile(
  name="DEFAULT",
  use_live_tracks=True,
  use_radar_state_fallback=True,
  use_model_road_edges=True,
  # Safe on all brands: sensor_fusion checks stockDisplayIconMonoTime > 0 and
  # stockLaneGeometry.receivedMonoTime > 0, so non-ccNC vehicles skip them cleanly.
  use_stock_display_icons=True,
  use_stock_lane_geometry=True,
  use_stock_navi_junction=True,
  prefer_carstate_vcruise_kph=True,
)


_KIA_K8_PROFILE = NoaVehicleProfile(
  name="KIA_K8_HEV",
  use_live_tracks=True,
  live_tracks_allowed_sources=("frontRadar", "corner235"),
  use_radar_state_fallback=True,
  use_model_road_edges=True,
  use_stock_display_icons=True,       # CCNC_0x162 6-zone (FF/LF/RF/LR/RR) already decoded in carState
  use_stock_lane_geometry=True,       # CCNC_0x1B5 curvature already decoded in carState.stockLaneGeometry
  use_stock_navi_junction=True,       # 0x4BF/0x364 highway fork already decoded in carrotMan
  prefer_carstate_vcruise_kph=True,   # openpilot longitudinal stores set speed in carState.vCruise (km/h)
)

# Validated vehicle-specific profiles (opt-in by CarParams.carFingerprint)
NOA_VEHICLE_PROFILES: Dict[str, NoaVehicleProfile] = {
  "KIA_K8_HEV_1ST_GEN": _KIA_K8_PROFILE,
  "KIA_K8_HEV_PE": _KIA_K8_PROFILE,
}


def get_noa_vehicle_profile(car_fingerprint: str = "") -> NoaVehicleProfile:
  """Return the registered profile for car_fingerprint, or the universal DEFAULT profile."""
  if car_fingerprint and car_fingerprint in NOA_VEHICLE_PROFILES:
    return NOA_VEHICLE_PROFILES[car_fingerprint]
  return DEFAULT_NOA_PROFILE


def register_noa_vehicle_profile(fingerprint: str, profile: NoaVehicleProfile) -> None:
  """Register a vehicle profile dynamically (for additional vehicles or tests)."""
  NOA_VEHICLE_PROFILES[fingerprint] = profile
