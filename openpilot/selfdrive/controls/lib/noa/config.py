"""Configurable, zero-hardcoding parameters for universal NOA/NOD planning."""
from __future__ import annotations

from dataclasses import dataclass
from typing import Tuple


@dataclass(frozen=True)
class NoaConfig:
  """All distance, speed, safety-guard, and kinematic limits for NOA/NOD.

  Defaults reflect conservative comfort/safety baselines; vehicle profiles or
  user tuning may override any field cleanly without touching planner logic.
  """
  # Highway NOA proactive lane-change & smooth ramp deceleration
  hwy_proactive_dist_m: float = 1200.0
  hwy_final_lane_dist_m: float = 500.0
  hwy_ramp_decel_dist_m: float = 600.0
  hwy_ramp_target_kph: float = 58.0
  hwy_overtake_min_exit_dist_m: float = 1500.0

  # City / arterial NOD (experimental)
  city_proactive_dist_m: float = 300.0
  city_decel_dist_m: float = 250.0
  city_turn_target_kph: float = 28.0
  city_turn_exec_dist_m: float = 45.0
  city_turn_exec_speed_kph: float = 22.0
  city_turn_hold_speed_kph: float = 15.0

  # Proactive lane-change pacing & overtake triggers
  pre_blink_s: float = 1.3
  lane_change_cooldown_s: float = 6.0
  max_lane_changes_per_maneuver: int = 2
  city_max_lane_changes_per_maneuver: int = 1
  maneuver_reset_dist_jump_m: float = 150.0
  min_overtake_speed_kph: float = 65.0
  overtake_lead_speed_diff_kph: float = 12.0
  overtake_lead_min_dist_m: float = 18.0
  overtake_lead_max_dist_m: float = 65.0
  overtake_adj_flow_margin_kph: float = 5.0
  overtake_sharp_curve_inv_m: float = 0.004

  # Post-overtake automatic return to cruising lane (right lane / lane 2)
  overtake_return_min_wait_s: float = 5.0        # min wait after overtake finish if passed car seen on right
  overtake_return_unseen_wait_s: float = 8.0     # min wait if passed car was not explicitly tracked on right
  overtake_return_max_window_s: float = 45.0     # disarm pending return if right lane stays busy too long
  overtake_return_rear_clear_m: float = 22.0     # extra rear-right gap before moving back in front of passed car
  overtake_return_fwd_clear_m: float = 45.0      # min forward-right clear gap before returning
  overtake_return_fwd_slow_check_m: float = 75.0 # lookahead to avoid merging back behind another slow vehicle
  overtake_return_fwd_speed_margin_kph: float = 8.0
  overtake_return_passed_lat_min_m: float = 1.3
  overtake_return_passed_lat_max_m: float = 5.2
  overtake_return_passed_long_min_m: float = -22.0
  overtake_return_passed_long_max_m: float = 35.0
  overtake_return_confirm_frames: int = 25       # ~1.25 s continuous clear right lane before pre-blinking

  # Smooth kinematic speed profile & rate limits
  comfort_accel_ms2: float = 0.90
  comfort_decel_ms2: float = 0.85
  smooth_hwy_decel_ms2: float = 0.65
  smooth_city_decel_ms2: float = 0.70
  safety_decel_ms2: float = 2.50
  ramp_hold_min_speed_kph: float = 55.0
  ramp_hold_drop_ms: float = 2.0
  oem_slow_zone_speed_kph: float = 30.0

  # Side & multi-object radar safety guards
  side_edge_min_clearance_m: float = 2.8      # >= ~0.8 lane width to confirm an adjacent drivable lane
  side_edge_confirm_frames: int = 3
  side_edge_stale_s: float = 0.50
  side_edge_ema_approach: float = 0.55
  side_edge_ema_recede: float = 0.20

  rear_ttc_base_s: float = 4.5
  rear_ttc_high_speed_s: float = 5.5
  rear_high_speed_kph: float = 95.0
  rear_safe_dist_m: float = 18.0
  rear_near_front_m: float = 10.0
  rear_max_check_dist_m: float = 100.0
  rear_closing_min_ms: float = 0.5
  rear_lane_lat_min_m: float = 1.3
  rear_lane_lat_max_m: float = 5.3

  fwd_adj_clear_dist_m: float = 35.0
  fwd_adj_near_dist_m: float = 15.0
  fwd_adj_closing_ms: float = -2.0
  fwd_adj_lat_min_m: float = 1.5
  fwd_adj_lat_max_m: float = 5.0
  fwd_flow_lookahead_m: float = 120.0
  fwd_flow_lat_min_m: float = 1.6
  fwd_flow_lat_max_m: float = 5.2

  # Cut-in early deceleration & direct yvRel fusion thresholds
  cut_in_min_dist_m: float = 5.0
  cut_in_max_dist_m: float = 45.0
  cut_in_lat_min_m: float = 1.2
  cut_in_lat_max_m: float = 3.2
  cut_in_lat_speed_ms: float = 0.70
  cut_in_rel_speed_ms: float = -1.5
  cut_in_confirm_frames: int = 4
  direct_yvrel_max_yaw_offset_ms: float = 0.35
  direct_yvrel_blend_weight: float = 0.65

  # Context classification defaults (zero hardcoded vehicle literals)
  highway_speed_limit_kph: int = 90
  highway_road_name_tokens: Tuple[str, ...] = ("고속", "도시고속", "순환로", "자동차전용", "EXPRESSWAY", "HIGHWAY")
  dashed_lane_type_codes: Tuple[int, ...] = (0, 5)
  yellow_lane_color_code: int = 2
  cruise_unset_kph: float = 250.0
  track_stale_s: float = 0.50
  oem_event_hold_s: float = 8.0
  lane_geom_stale_s: float = 0.50
  graceful_exit_clear_frames: int = 3
  graceful_exit_speed_tol_ms: float = 0.5
  graceful_exit_trigger_diff_ms: float = 1.5

  # Single-lane-change completion detection (model crossing + prob + hard cap)
  lc_exec_max_s: float = 4.5
  lc_exec_min_s: float = 1.5
  lc_post_cross_finish_s: float = 0.85
  lc_prob_peak_thresh: float = 0.10
  lc_prob_finish_thresh: float = 0.02

  @property
  def hwy_ramp_target_ms(self) -> float:
    return self.hwy_ramp_target_kph / 3.6

  @property
  def city_turn_target_ms(self) -> float:
    return self.city_turn_target_kph / 3.6

  @property
  def min_overtake_speed_ms(self) -> float:
    return self.min_overtake_speed_kph / 3.6

  @property
  def overtake_lead_speed_diff_ms(self) -> float:
    return self.overtake_lead_speed_diff_kph / 3.6

  @property
  def overtake_adj_flow_margin_ms(self) -> float:
    return self.overtake_adj_flow_margin_kph / 3.6

  @property
  def overtake_return_fwd_speed_margin_ms(self) -> float:
    return self.overtake_return_fwd_speed_margin_kph / 3.6

  @property
  def rear_high_speed_ms(self) -> float:
    return self.rear_high_speed_kph / 3.6


DEFAULT_NOA_CONFIG = NoaConfig()
