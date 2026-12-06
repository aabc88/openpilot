"""Vehicle-agnostic data types for modular NOA/NOD sensing, planning, and guidance."""
from __future__ import annotations

from dataclasses import dataclass, field
from enum import Enum
from typing import List, Tuple


class NoaState(Enum):
  OFF = "OFF"
  CRUISE_KEEP = "CRUISE_KEEP"
  PRE_BLINK_CHECK = "PRE_BLINK_CHECK"
  EXECUTE_LANE_CHANGE = "EXECUTE_LANE_CHANGE"
  RAMP_DECEL_EXIT = "RAMP_DECEL_EXIT"
  CITY_TURN_APPROACH = "CITY_TURN_APPROACH"
  CITY_TURN_EXEC = "CITY_TURN_EXEC"
  SAFETY_HOLD_DECEL = "SAFETY_HOLD_DECEL"
  GRACEFUL_EXIT = "GRACEFUL_EXIT"


@dataclass(frozen=True)
class NoaTrack:
  """Normalized multi-sensor object track.

  Coordinate convention (matches openpilot radarState / liveTracks):
    - long_dist_m: +forward, -rear
    - lat_dist_m : +left, -right
    - rel_speed_ms: v_obj - v_ego (+faster/approaching from rear, -slower/approaching from front)
    - lat_speed_ms: +moving left, -moving right
  """
  track_id: int
  source: str               # "live:frontRadar" | "live:corner235" | "radar_state:*" | "stock_icon_z*" | "raw_can"
  long_dist_m: float
  lat_dist_m: float
  rel_speed_ms: float
  lat_speed_ms: float = 0.0
  updated_s: float = 0.0


@dataclass(frozen=True)
class NoaSideClearance:
  """Lateral clearance to road edge / guardrail / wall on one side."""
  clearance_m: float = 80.0
  confirm_frames: int = 0
  blocked: bool = False
  is_stale: bool = True
  source: str = "none"      # "none" | "model_road_edge" | "raw_freespace"


@dataclass
class NoaSensorSnapshot:
  """Vehicle-agnostic fused sensor snapshot consumed by NoaNodPlanner."""
  left_clearance: NoaSideClearance = field(default_factory=NoaSideClearance)
  right_clearance: NoaSideClearance = field(default_factory=NoaSideClearance)
  fwd_tracks: List[NoaTrack] = field(default_factory=list)
  rear_left_tracks: List[NoaTrack] = field(default_factory=list)
  rear_right_tracks: List[NoaTrack] = field(default_factory=list)
  lane_curvature_inv_m: float = 0.0
  lane_curvature_valid: bool = False
  oem_ramp_active: bool = False
  oem_ramp_dist_m: float = 0.0
  oem_school_zone_active: bool = False
  oem_speed_bump_active: bool = False
  active_sources: Tuple[str, ...] = ()


@dataclass
class NoaInputs:
  now_s: float
  v_ego_ms: float
  v_cruise_set_ms: float
  lat_active: bool
  steering_pressed: bool
  left_blinker: bool
  right_blinker: bool
  left_blindspot: bool
  right_blindspot: bool
  lane_change_state: str          # "off" | "preLaneChange" | "laneChangeStarting" | "laneChangeFinishing"
  manual_lane_change_active: bool
  # Road & navigation context
  road_cate: int                  # 0=highway, 1=expressway, >=2=arterial/city
  oem_highway: bool
  nav_active: bool
  dist_to_turn_m: float           # <= 0 means no active TBT/junction
  turn_type: str                  # "none" | "left" | "right" | "exit_right" | "exit_left" | "fork_left" | "fork_right"
  e2e_stop_active: bool
  # Primary forward lead
  lead_present: bool
  lead_dist_m: float
  lead_v_ms: float
  # Lane line restrictions
  left_line_solid: bool = False
  right_line_solid: bool = False
  left_line_yellow: bool = False
  right_line_yellow: bool = False
  # Direct driver stalk override (distinguishes physical driver tap from NOA-owned blinker kick)
  driver_blinker_override: bool = False
  # Single-lane-change completion feedback from driving model
  lane_change_prob: float = 0.0
  lane_crossed_since_s: float = -1.0
  # Fused universal + optional vehicle-profile sensors
  sensors: NoaSensorSnapshot = field(default_factory=NoaSensorSnapshot)


@dataclass(frozen=True)
class NoaOutput:
  mode: str                       # "OFF" | "HIGHWAY_NOA" | "CITY_NOD" | "GRACEFUL_EXIT"
  state: NoaState
  desire: str                     # "none" | "laneChangeLeft" | "laneChangeRight" | "turnLeft" | "turnRight"
  blinker_req: str                # "none" | "left" | "right"
  v_target_ms: float
  speed_limit_active: bool        # True ONLY when NOA actively requests a speed reduction / exit ramp
  dry_run: bool
  reason: str
  debug_summary: str = ""
  intent: str = ""                # "keep" | "ramp_exit" | "overtake" | "overtake_return" | "city_prepare_lane" | "city_turn"
