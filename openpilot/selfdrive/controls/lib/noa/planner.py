"""Universal, config-driven NOA/NOD state-machine planner (zero vehicle hardcoding).

Works on any openpilot vehicle via NoaConfig + NoaSensorSnapshot:
1. Automatic road-mode selection: highway/expressway (NOA) vs city/arterial (NOD).
2. Proactive lane positioning (exit/fork, slow-lead overtake, and optional
   post-overtake automatic return to the right cruising lane) with pre-blinker,
   single-lane-change crossing detection, cooldown enforcement, and bounded
   lane changes per maneuver.
3. Smooth kinematic deceleration profile v(d) = sqrt(v_end^2 + 2*a*d) — only
   asserts speed_limit_active when deceleration is genuinely requested.
4. 5-layer side safety guard (BSD, solid/yellow line, road-edge/freespace clearance,
   rear/side TTC, front adjacent 35 m clearance) without false warning spam on
   optional maneuvers or solid-shoulder approach.
5. Immediate yield on driver steering override, manual blinker, or manual lane change.
"""
from __future__ import annotations

import math
from typing import List, Optional, Tuple

from openpilot.selfdrive.controls.lib.noa.config import DEFAULT_NOA_CONFIG, NoaConfig
from openpilot.selfdrive.controls.lib.noa.types import (
    NoaInputs,
    NoaOutput,
    NoaState,
    NoaTrack,
)


class NoaNodPlanner:
  """Vehicle-agnostic NOA/NOD single state-machine planner driven by NoaConfig."""

  def __init__(self, config: NoaConfig = DEFAULT_NOA_CONFIG) -> None:
    self.cfg = config
    self.state: NoaState = NoaState.OFF
    self._last_t: float = 0.0
    self._v_target_ms: float = 0.0
    self._pre_blink_start_s: float = 0.0
    self._lc_exec_start_s: float = -1.0
    self._lc_peak_prob: float = 0.0
    self._pending_dir: str = "none"
    self._pending_intent: str = "none"
    self._active_blinker_dir: str = "none"
    self._last_lc_finish_s: float = -100.0
    self._prev_lc_state: str = "off"
    self._maneuver_lc_count: int = 0
    self._last_maneuver_dist: float = 0.0
    self._graceful_clear_frames: int = 0
    self._cut_in_confirm_cnt: int = 0
    self._was_active: bool = False
    # Post-overtake return-to-right-lane state
    self._pending_overtake_return: bool = False
    self._overtake_return_armed_s: float = -100.0
    self._overtake_passed_seen: bool = False
    self._overtake_return_clear_frames: int = 0

  @staticmethod
  def _smooth_decel_speed(v_end_ms: float, dist_m: float, decel_ms2: float) -> float:
    """Kinematic constant-deceleration curve v(d) = sqrt(v_end^2 + 2*a*d)."""
    d = max(0.0, dist_m)
    return math.sqrt(v_end_ms * v_end_ms + 2.0 * decel_ms2 * d)

  def _rate_limit_speed(self, target_ms: float, dt: float, emergency: bool = False) -> float:
    if self._v_target_ms <= 0.1 or dt <= 0.0:
      self._v_target_ms = target_ms
      return target_ms
    max_up = self.cfg.comfort_accel_ms2 * dt
    max_dn = (self.cfg.safety_decel_ms2 if emergency else self.cfg.comfort_decel_ms2) * dt
    if target_ms > self._v_target_ms + max_up:
      self._v_target_ms += max_up
    elif target_ms < self._v_target_ms - max_dn:
      self._v_target_ms -= max_dn
    else:
      self._v_target_ms = target_ms
    return max(0.0, self._v_target_ms)

  def _disarm_overtake_return(self) -> None:
    self._pending_overtake_return = False
    self._overtake_passed_seen = False
    self._overtake_return_clear_frames = 0

  def _detect_cut_in_decel(self, inp: NoaInputs) -> Optional[float]:
    """Early deceleration when an adjacent-lane vehicle persistently cuts in."""
    cfg = self.cfg
    best_v: Optional[float] = None
    for trk in inp.sensors.fwd_tracks:
      if cfg.cut_in_min_dist_m <= trk.long_dist_m <= cfg.cut_in_max_dist_m:
        if cfg.cut_in_lat_min_m <= abs(trk.lat_dist_m) <= cfg.cut_in_lat_max_m:
          moving_in = (
              (trk.lat_dist_m > 0.0 and trk.lat_speed_ms < -cfg.cut_in_lat_speed_ms)
              or (trk.lat_dist_m < 0.0 and trk.lat_speed_ms > cfg.cut_in_lat_speed_ms)
          )
          if moving_in and trk.rel_speed_ms < cfg.cut_in_rel_speed_ms:
            trk_v = max(0.0, inp.v_ego_ms + trk.rel_speed_ms)
            cand = min(inp.v_cruise_set_ms, trk_v)
            if best_v is None or cand < best_v:
              best_v = cand
    if best_v is not None:
      self._cut_in_confirm_cnt = min(20, self._cut_in_confirm_cnt + 1)
      if self._cut_in_confirm_cnt >= cfg.cut_in_confirm_frames:
        return best_v
    else:
      self._cut_in_confirm_cnt = 0
    return None

  def _check_adjacent_lane_flow_ok_for_overtake(self, inp: NoaInputs, direction: str) -> bool:
    """Confirm the target adjacent lane ahead is actually flowing faster than leadOne."""
    cfg = self.cfg
    sign = 1.0 if direction == "left" else -1.0
    for trk in inp.sensors.fwd_tracks:
      lat_side = trk.lat_dist_m * sign
      if cfg.fwd_flow_lat_min_m <= lat_side <= cfg.fwd_flow_lat_max_m and 0.0 <= trk.long_dist_m <= cfg.fwd_flow_lookahead_m:
        trk_v = inp.v_ego_ms + trk.rel_speed_ms
        if trk_v < inp.lead_v_ms + cfg.overtake_adj_flow_margin_ms:
          return False
    return True

  def _check_side_safety(
      self,
      inp: NoaInputs,
      direction: str,
      allow_city_turn_yellow: bool = False,
  ) -> Tuple[bool, str]:
    """5-layer safety guard: BSD + lane lines + road-edge/freespace + rear TTC + fwd adjacent."""
    cfg = self.cfg
    is_left = direction == "left"
    sign = 1.0 if is_left else -1.0

    # 1. OEM blind-spot warning
    if (is_left and inp.left_blindspot) or (not is_left and inp.right_blindspot):
      return False, "bsd_blocked"

    # 2. Solid / yellow lane marking guard
    if is_left:
      if inp.left_line_yellow and not allow_city_turn_yellow:
        return False, "yellow_line_blocked"
      if inp.left_line_solid and not allow_city_turn_yellow:
        return False, "solid_line_blocked"
    else:
      if inp.right_line_yellow and not allow_city_turn_yellow:
        return False, "yellow_line_blocked"
      if inp.right_line_solid and not allow_city_turn_yellow:
        return False, "solid_line_blocked"

    # 3. Physical side road-edge / guardrail / freespace clearance (only enforced when a real source is active)
    clr = inp.sensors.left_clearance if is_left else inp.sensors.right_clearance
    if clr.source != "none":
      if clr.is_stale:
        return False, f"side_clearance_stale({clr.source})"
      if clr.blocked:
        return False, f"wall_blocked({clr.clearance_m:.1f}m)"

    # 4. Rear / side approaching vehicle guard (from liveTracks, stockDisplayIcons LR/RR, radarState, or CAN plugin)
    rear_tracks: List[NoaTrack] = (
        inp.sensors.rear_left_tracks if is_left else inp.sensors.rear_right_tracks
    )
    ttc_limit = cfg.rear_ttc_high_speed_s if inp.v_ego_ms >= cfg.rear_high_speed_ms else cfg.rear_ttc_base_s
    for trk in rear_tracks:
      if not (cfg.rear_lane_lat_min_m <= abs(trk.lat_dist_m) <= cfg.rear_lane_lat_max_m):
        continue
      if -cfg.rear_safe_dist_m <= trk.long_dist_m <= cfg.rear_near_front_m:
        return False, f"rear_near({trk.long_dist_m:.1f}m)"
      if -cfg.rear_max_check_dist_m <= trk.long_dist_m < -cfg.rear_safe_dist_m and trk.rel_speed_ms > cfg.rear_closing_min_ms:
        ttc = abs(trk.long_dist_m) / trk.rel_speed_ms
        if ttc < ttc_limit:
          return False, f"rear_fast_ttc({ttc:.1f}s)"

    # 5. Forward adjacent lane clearance (35 m lookahead)
    for trk in inp.sensors.fwd_tracks:
      lat_side = trk.lat_dist_m * sign
      if cfg.fwd_adj_lat_min_m <= lat_side <= cfg.fwd_adj_lat_max_m and 0.0 <= trk.long_dist_m <= cfg.fwd_adj_clear_dist_m:
        if trk.long_dist_m < cfg.fwd_adj_near_dist_m or trk.rel_speed_ms < cfg.fwd_adj_closing_ms:
          return False, f"fwd_adj_near({trk.long_dist_m:.1f}m)"

    return True, "safe"

  def _right_side_has_vehicle(self, inp: NoaInputs) -> bool:
    """Detect the overtaken vehicle (or any right-adjacent car) alongside ego."""
    cfg = self.cfg
    if inp.right_blindspot:
      return True
    for trk in inp.sensors.rear_right_tracks:
      if (
          -cfg.overtake_return_passed_lat_max_m <= trk.lat_dist_m <= -cfg.overtake_return_passed_lat_min_m
          and cfg.overtake_return_passed_long_min_m <= trk.long_dist_m <= cfg.overtake_return_passed_long_max_m
      ):
        return True
    for trk in inp.sensors.fwd_tracks:
      if (
          -cfg.overtake_return_passed_lat_max_m <= trk.lat_dist_m <= -cfg.overtake_return_passed_lat_min_m
          and 0.0 <= trk.long_dist_m <= cfg.overtake_return_passed_long_max_m
      ):
        return True
    return False

  def _check_overtake_return_ready(self, inp: NoaInputs) -> bool:
    """Verify right lane is continuously clear with generous margins before returning."""
    cfg = self.cfg
    elapsed = inp.now_s - self._overtake_return_armed_s
    if elapsed > cfg.overtake_return_max_window_s:
      self._disarm_overtake_return()
      return False

    # Already committed to pre-blink or execution: keep intent alive while safety check runs per-tick
    if self._pending_intent == "overtake_return" and self._pending_dir == "right":
      return True

    if self._right_side_has_vehicle(inp):
      self._overtake_passed_seen = True
      self._overtake_return_clear_frames = 0
      return False

    min_wait = cfg.overtake_return_min_wait_s if self._overtake_passed_seen else cfg.overtake_return_unseen_wait_s
    if elapsed < min_wait:
      self._overtake_return_clear_frames = 0
      return False

    # Base 5-layer right safety check
    safe, _ = self._check_side_safety(inp, "right", allow_city_turn_yellow=False)
    if not safe:
      self._overtake_return_clear_frames = 0
      return False

    # Extra rear-right buffer so we never cut tightly in front of the passed vehicle
    for trk in inp.sensors.rear_right_tracks:
      if (
          cfg.rear_lane_lat_min_m <= abs(trk.lat_dist_m) <= cfg.rear_lane_lat_max_m
          and trk.long_dist_m >= -cfg.overtake_return_rear_clear_m
      ):
        self._overtake_return_clear_frames = 0
        return False

    # Extra forward-right buffer to prevent ping-ponging directly behind another slow vehicle
    for trk in inp.sensors.fwd_tracks:
      lat_right = -trk.lat_dist_m
      if cfg.fwd_adj_lat_min_m <= lat_right <= cfg.fwd_flow_lat_max_m and 0.0 <= trk.long_dist_m <= cfg.overtake_return_fwd_slow_check_m:
        if trk.long_dist_m < cfg.overtake_return_fwd_clear_m:
          self._overtake_return_clear_frames = 0
          return False
        trk_v = inp.v_ego_ms + trk.rel_speed_ms
        if trk_v < (inp.v_cruise_set_ms - cfg.overtake_return_fwd_speed_margin_ms):
          self._overtake_return_clear_frames = 0
          return False

    self._overtake_return_clear_frames = min(100, self._overtake_return_clear_frames + 1)
    return self._overtake_return_clear_frames >= cfg.overtake_return_confirm_frames

  def _determine_intent(
      self,
      inp: NoaInputs,
      is_highway: bool,
      *,
      overtake_return_enabled: bool = True,
  ) -> Tuple[str, str]:
    """Select (intent, direction): route compliance -> smooth overtake -> post-overtake return."""
    cfg = self.cfg
    t_type = inp.turn_type
    dist = inp.dist_to_turn_m

    if dist > self._last_maneuver_dist + cfg.maneuver_reset_dist_jump_m or dist <= 0.0:
      self._maneuver_lc_count = 0
    self._last_maneuver_dist = dist

    in_cooldown = (inp.now_s - self._last_lc_finish_s) < cfg.lane_change_cooldown_s

    if is_highway:
      if inp.nav_active and dist > 0.0:
        if dist <= cfg.hwy_overtake_min_exit_dist_m:
          self._disarm_overtake_return()
        if t_type in ("exit_right", "fork_right", "right") and dist <= cfg.hwy_proactive_dist_m:
          if not in_cooldown and self._maneuver_lc_count < cfg.max_lane_changes_per_maneuver:
            return "ramp_exit", "right"
          return "ramp_hold", "none"
        if t_type in ("exit_left", "fork_left", "left") and dist <= cfg.hwy_proactive_dist_m:
          if not in_cooldown and self._maneuver_lc_count < cfg.max_lane_changes_per_maneuver:
            return "ramp_exit", "left"
          return "ramp_hold", "none"

      far_from_exit = (not inp.nav_active) or (dist <= 0.0) or (dist > cfg.hwy_overtake_min_exit_dist_m)
      sharp_curve = (
          inp.sensors.lane_curvature_valid
          and abs(inp.sensors.lane_curvature_inv_m) > cfg.overtake_sharp_curve_inv_m
      )

      # Post-overtake automatic return to cruising lane (right lane / lane 2)
      if not overtake_return_enabled:
        self._disarm_overtake_return()
      elif self._pending_overtake_return:
        if (
            far_from_exit
            and not sharp_curve
            and not inp.sensors.oem_ramp_active
            and not in_cooldown
            and inp.v_ego_ms >= cfg.min_overtake_speed_ms
            and self._check_overtake_return_ready(inp)
        ):
          return "overtake_return", "right"
        # While still passing or waiting to return, don't chain another left overtake
        if self._pending_overtake_return:
          return "keep", "none"

      # Smooth overtake: far from any exit, not in a sharp curve, speed sufficient, lead clearly slower than cruise
      if (
          far_from_exit
          and not sharp_curve
          and not inp.sensors.oem_ramp_active
          and not in_cooldown
          and inp.v_ego_ms >= cfg.min_overtake_speed_ms
          and inp.lead_present
          and cfg.overtake_lead_min_dist_m <= inp.lead_dist_m <= cfg.overtake_lead_max_dist_m
          and (inp.v_cruise_set_ms - inp.lead_v_ms) >= cfg.overtake_lead_speed_diff_ms
      ):
        if self._check_adjacent_lane_flow_ok_for_overtake(inp, "left"):
          return "overtake", "left"
    else:
      self._disarm_overtake_return()
      if inp.nav_active and dist > 0.0 and t_type in ("left", "right", "exit_right", "exit_left"):
        direction = "left" if "left" in t_type else "right"
        if dist <= cfg.city_turn_exec_dist_m:
          return "city_turn", direction
        if dist <= cfg.city_proactive_dist_m:
          if not in_cooldown and self._maneuver_lc_count < cfg.city_max_lane_changes_per_maneuver:
            return "city_prepare_lane", direction
          return "city_approach", "none"

    return "keep", "none"

  def _complete_lane_change(self, now_s: float) -> None:
    finished_intent = self._pending_intent
    finished_dir = self._pending_dir
    self._last_lc_finish_s = now_s
    if finished_intent in ("ramp_exit", "city_prepare_lane"):
      self._maneuver_lc_count += 1
    if finished_intent == "overtake" and finished_dir == "left":
      self._pending_overtake_return = True
      self._overtake_return_armed_s = now_s
      self._overtake_passed_seen = False
      self._overtake_return_clear_frames = 0
    elif finished_intent != "none":
      self._disarm_overtake_return()
    self._lc_exec_start_s = -1.0
    self._lc_peak_prob = 0.0
    self._pending_dir = "none"
    self._pending_intent = "none"
    self._active_blinker_dir = "none"

  def update(
      self,
      inp: NoaInputs,
      *,
      noa_enabled: bool,
      nod_experimental_enabled: bool,
      dry_run: bool = False,
      hybrid_nav_map: bool = False,
      overtake_return_enabled: bool = True,
  ) -> NoaOutput:
    cfg = self.cfg
    dt = max(0.0, min(0.2, inp.now_s - self._last_t)) if self._last_t > 0.0 else 0.05
    self._last_t = inp.now_s

    # Detect lane-change completion via DesireHelper lane_change_state transition
    if self._prev_lc_state in ("laneChangeStarting", "laneChangeFinishing") and inp.lane_change_state == "off":
      self._complete_lane_change(inp.now_s)
    self._prev_lc_state = inp.lane_change_state

    is_highway = (inp.road_cate <= 1) or inp.oem_highway
    allowed_here = (is_highway and noa_enabled) or ((not is_highway) and nod_experimental_enabled)
    mode_name = "HIGHWAY_NOA" if is_highway else "CITY_NOD"

    # Toggle OFF or ineligible road / lat inactive -> GRACEFUL_EXIT
    if not allowed_here or not inp.lat_active:
      self._disarm_overtake_return()
      if self._was_active and (
          self._graceful_clear_frames > 0
          or inp.lane_change_state in ("laneChangeStarting", "laneChangeFinishing")
          or (self._v_target_ms > 0.1 and abs(self._v_target_ms - inp.v_cruise_set_ms) > cfg.graceful_exit_trigger_diff_ms)
      ):
        if self._graceful_clear_frames == 0:
          self._graceful_clear_frames = cfg.graceful_exit_clear_frames
        else:
          self._graceful_clear_frames = max(0, self._graceful_clear_frames - 1)
        v_out = self._rate_limit_speed(inp.v_cruise_set_ms, dt, emergency=False)
        self.state = NoaState.GRACEFUL_EXIT
        self._active_blinker_dir = "none"
        if (
            self._graceful_clear_frames == 0
            and inp.lane_change_state == "off"
            and abs(v_out - inp.v_cruise_set_ms) <= cfg.graceful_exit_speed_tol_ms
        ):
          self._was_active = False
          self.state = NoaState.OFF
        return NoaOutput(
            mode="GRACEFUL_EXIT",
            state=self.state,
            desire="none",
            blinker_req="none",
            v_target_ms=v_out,
            speed_limit_active=(v_out < inp.v_cruise_set_ms - cfg.graceful_exit_speed_tol_ms),
            dry_run=dry_run,
            reason="graceful_exit_ramping",
            debug_summary=f"NOA:EXIT v={v_out * 3.6:.0f}",
            intent="exit",
        )

      self._was_active = False
      self.state = NoaState.OFF
      self._pending_dir = "none"
      self._pending_intent = "none"
      self._active_blinker_dir = "none"
      self._lc_exec_start_s = -1.0
      self._lc_peak_prob = 0.0
      self._v_target_ms = inp.v_cruise_set_ms
      return NoaOutput(
          mode="OFF",
          state=NoaState.OFF,
          desire="none",
          blinker_req="none",
          v_target_ms=inp.v_cruise_set_ms,
          speed_limit_active=False,
          dry_run=dry_run,
          reason="road_or_toggle_inactive",
          intent="off",
      )

    self._was_active = True

    # Immediate yield on manual steering, manual blinker/stalk, or manual lane change
    manual_blinker = (
        inp.driver_blinker_override
        or (inp.left_blinker and self._active_blinker_dir != "left")
        or (inp.right_blinker and self._active_blinker_dir != "right")
    )
    if inp.steering_pressed or manual_blinker or inp.manual_lane_change_active:
      self.state = NoaState.CRUISE_KEEP
      self._pending_dir = "none"
      self._pending_intent = "none"
      self._active_blinker_dir = "none"
      self._lc_exec_start_s = -1.0
      self._lc_peak_prob = 0.0
      self._disarm_overtake_return()
      v_out = self._rate_limit_speed(inp.v_cruise_set_ms, dt)
      reason = (
          "driver_steering_override"
          if inp.steering_pressed
          else ("driver_manual_lane_change" if inp.manual_lane_change_active else "driver_blinker_override")
      )
      return NoaOutput(
          mode=mode_name,
          state=self.state,
          desire="none",
          blinker_req="none",
          v_target_ms=v_out,
          speed_limit_active=False,
          dry_run=dry_run,
          reason=reason,
          debug_summary=f"{mode_name}:DRIVER_YIELD",
          intent="driver_yield",
      )

    # Compute smooth desired speed & track whether an explicit slowdown is requested
    desired_v = inp.v_cruise_set_ms
    decel_requested = False

    cut_in_v = self._detect_cut_in_decel(inp)
    if cut_in_v is not None and cut_in_v < desired_v - 0.3:
      desired_v = cut_in_v
      decel_requested = True

    if inp.sensors.oem_ramp_active and 0.0 < inp.sensors.oem_ramp_dist_m <= cfg.hwy_ramp_decel_dist_m:
      oem_ramp_v = self._smooth_decel_speed(
          cfg.hwy_ramp_target_ms, inp.sensors.oem_ramp_dist_m, cfg.smooth_hwy_decel_ms2,
      )
      if oem_ramp_v < desired_v - 0.3:
        desired_v = oem_ramp_v
        decel_requested = True

    if inp.sensors.oem_school_zone_active or inp.sensors.oem_speed_bump_active:
      slow_v = cfg.oem_slow_zone_speed_kph / 3.6
      if slow_v < desired_v - 0.3:
        desired_v = slow_v
        decel_requested = True

    intent, direction = self._determine_intent(
        inp, is_highway=is_highway, overtake_return_enabled=overtake_return_enabled,
    )

    if is_highway and inp.nav_active and 0.0 < inp.dist_to_turn_m <= cfg.hwy_ramp_decel_dist_m:
      if inp.turn_type in ("exit_right", "exit_left", "fork_right", "fork_left", "right", "left"):
        ramp_v = self._smooth_decel_speed(cfg.hwy_ramp_target_ms, inp.dist_to_turn_m, cfg.smooth_hwy_decel_ms2)
        if ramp_v < desired_v - 0.3:
          desired_v = ramp_v
          decel_requested = True

    if (not is_highway) and inp.nav_active and 0.0 < inp.dist_to_turn_m <= cfg.city_decel_dist_m:
      if inp.turn_type in ("left", "right", "exit_left", "exit_right"):
        city_v = self._smooth_decel_speed(cfg.city_turn_target_ms, inp.dist_to_turn_m, cfg.smooth_city_decel_ms2)
        if city_v < desired_v - 0.3:
          desired_v = city_v
          decel_requested = True

    # City red-light stop
    if (not is_highway) and inp.e2e_stop_active:
      self.state = NoaState.SAFETY_HOLD_DECEL
      self._active_blinker_dir = "none"
      v_out = self._rate_limit_speed(0.0, dt, emergency=True)
      return NoaOutput(
          mode=mode_name,
          state=self.state,
          desire="none",
          blinker_req="none",
          v_target_ms=v_out,
          speed_limit_active=True,
          dry_run=dry_run,
          reason="e2e_traffic_light_stop",
          debug_summary=f"{mode_name}:RED_STOP",
          intent="red_stop",
      )

    # City intersection turn execution
    if intent == "city_turn" and direction in ("left", "right"):
      safe, reason = self._check_side_safety(inp, direction, allow_city_turn_yellow=True)
      if not safe:
        self.state = NoaState.SAFETY_HOLD_DECEL
        self._active_blinker_dir = "none" if dry_run else direction
        v_out = self._rate_limit_speed(min(desired_v, cfg.city_turn_hold_speed_kph / 3.6), dt, emergency=True)
        return NoaOutput(
            mode=mode_name,
            state=self.state,
            desire="none",
            blinker_req="none" if dry_run else direction,
            v_target_ms=v_out,
            speed_limit_active=True,
            dry_run=dry_run,
            reason=f"city_turn_hold:{reason}",
            debug_summary=f"{mode_name}:HOLD({reason})",
            intent="city_turn",
        )
      self.state = NoaState.CITY_TURN_EXEC
      self._active_blinker_dir = "none" if dry_run else direction
      v_out = self._rate_limit_speed(min(desired_v, cfg.city_turn_exec_speed_kph / 3.6), dt)
      raw_desire = "none" if hybrid_nav_map else ("turnLeft" if direction == "left" else "turnRight")
      return NoaOutput(
          mode=mode_name,
          state=self.state,
          desire="none" if dry_run else raw_desire,
          blinker_req="none" if dry_run else direction,
          v_target_ms=v_out,
          speed_limit_active=True,
          dry_run=dry_run,
          reason="city_turn_hybrid_nav_map" if hybrid_nav_map else "city_turn_exec",
          debug_summary=f"{mode_name}:{'HYB_' if hybrid_nav_map else ''}{'DRY_' if dry_run else ''}TURN_{direction.upper()}",
          intent="city_turn",
      )

    # Lane-change maneuvers (highway proactive exit / overtake / post-overtake return / city lane prep)
    if intent in ("ramp_exit", "overtake", "overtake_return", "city_prepare_lane") and direction in ("left", "right"):
      safe, reason = self._check_side_safety(inp, direction, allow_city_turn_yellow=False)
      already_committed = (self._pending_intent == intent and self._pending_dir == direction)
      if not safe:
        self._pending_dir = "none"
        self._pending_intent = "none"
        self._lc_exec_start_s = -1.0
        self._lc_peak_prob = 0.0
        self._active_blinker_dir = "none"
        if intent == "overtake_return":
          self._overtake_return_clear_frames = 0

        # Calm wait (no SAFETY_HOLD_DECEL or bsdWarning spam!) when:
        # (a) optional overtake / overtake_return is blocked BEFORE committing to pre-blink, or
        # (b) ramp_exit is waiting for an exit gore to open beside a solid line or guardrail.
        structural_block = (
            ("wall_blocked" in reason)
            or ("solid_line_blocked" in reason)
            or ("yellow_line_blocked" in reason)
        )
        if not already_committed and intent in ("overtake", "overtake_return"):
          self.state = NoaState.CRUISE_KEEP
          v_out = self._rate_limit_speed(desired_v, dt)
          return NoaOutput(
              mode=mode_name,
              state=self.state,
              desire="none",
              blinker_req="none",
              v_target_ms=v_out,
              speed_limit_active=decel_requested,
              dry_run=dry_run,
              reason=f"{intent}_wait:{reason}",
              debug_summary=f"{mode_name}:WAIT({reason})",
              intent=intent,
          )
        if not already_committed and intent == "ramp_exit" and structural_block:
          self.state = NoaState.RAMP_DECEL_EXIT
          v_out = self._rate_limit_speed(desired_v, dt)
          return NoaOutput(
              mode=mode_name,
              state=self.state,
              desire="none",
              blinker_req="none",
              v_target_ms=v_out,
              speed_limit_active=decel_requested,
              dry_run=dry_run,
              reason=f"ramp_exit_wait:{reason}",
              debug_summary=f"{mode_name}:RAMP_WAIT({reason})",
              intent=intent,
          )

        self.state = NoaState.SAFETY_HOLD_DECEL
        traffic_block = ("bsd_blocked" in reason) or ("rear_" in reason) or ("fwd_adj_near" in reason)
        near_exit_gap_wait = (
            intent == "ramp_exit"
            and traffic_block
            and 0.0 < inp.dist_to_turn_m <= cfg.hwy_final_lane_dist_m
        )
        hold_v = (
            min(desired_v, max(inp.v_ego_ms - cfg.ramp_hold_drop_ms, cfg.ramp_hold_min_speed_kph / 3.6))
            if near_exit_gap_wait
            else desired_v
        )
        v_out = self._rate_limit_speed(hold_v, dt)
        return NoaOutput(
            mode=mode_name,
            state=self.state,
            desire="none",
            blinker_req="none",
            v_target_ms=v_out,
            speed_limit_active=(decel_requested or near_exit_gap_wait),
            dry_run=dry_run,
            reason=f"{intent}_hold:{reason}",
            debug_summary=f"{mode_name}:HOLD({reason})",
            intent=intent,
        )

      if self._pending_dir != direction or self._pending_intent != intent:
        self._pending_dir = direction
        self._pending_intent = intent
        self._pre_blink_start_s = inp.now_s
        self._lc_exec_start_s = -1.0
        self._lc_peak_prob = 0.0

      elapsed = inp.now_s - self._pre_blink_start_s
      v_out = self._rate_limit_speed(desired_v, dt)
      if elapsed < cfg.pre_blink_s:
        self.state = NoaState.PRE_BLINK_CHECK
        self._active_blinker_dir = "none" if dry_run else direction
        return NoaOutput(
            mode=mode_name,
            state=self.state,
            desire="none",
            blinker_req="none" if dry_run else direction,
            v_target_ms=v_out,
            speed_limit_active=decel_requested,
            dry_run=dry_run,
            reason=f"{intent}_pre_blink({elapsed:.1f}s)",
            debug_summary=f"{mode_name}:{'DRY_' if dry_run else ''}PRE_{direction.upper()}",
            intent=intent,
        )

      if self._lc_exec_start_s < 0.0:
        self._lc_exec_start_s = inp.now_s
        self._lc_peak_prob = 0.0

      self._lc_peak_prob = max(self._lc_peak_prob, inp.lane_change_prob)
      exec_elapsed = inp.now_s - self._lc_exec_start_s
      crossed_done = (
          exec_elapsed >= cfg.lc_exec_min_s
          and inp.lane_crossed_since_s >= cfg.lc_post_cross_finish_s
      )
      prob_done = (
          exec_elapsed >= cfg.lc_exec_min_s
          and self._lc_peak_prob >= cfg.lc_prob_peak_thresh
          and inp.lane_change_prob < cfg.lc_prob_finish_thresh
      )
      timeout_done = (inp.lane_change_state == "off" and exec_elapsed >= cfg.lc_exec_max_s)

      if crossed_done or prob_done or timeout_done:
        done_reason = (
            f"{intent}_completed_crossed"
            if crossed_done
            else (f"{intent}_completed_prob" if prob_done else f"{intent}_completed_cooldown")
        )
        self._complete_lane_change(inp.now_s)
        self.state = NoaState.CRUISE_KEEP
        return NoaOutput(
            mode=mode_name,
            state=self.state,
            desire="none",
            blinker_req="none",
            v_target_ms=v_out,
            speed_limit_active=decel_requested,
            dry_run=dry_run,
            reason=done_reason,
            debug_summary=f"{mode_name}:COOLDOWN",
            intent=intent,
        )

      self.state = NoaState.EXECUTE_LANE_CHANGE
      self._active_blinker_dir = "none" if dry_run else direction
      raw_desire = "laneChangeLeft" if direction == "left" else "laneChangeRight"
      return NoaOutput(
          mode=mode_name,
          state=self.state,
          desire="none" if dry_run else raw_desire,
          blinker_req="none" if dry_run else direction,
          v_target_ms=v_out,
          speed_limit_active=decel_requested,
          dry_run=dry_run,
          reason=f"{intent}_exec",
          debug_summary=f"{mode_name}:{'DRY_' if dry_run else ''}LC_{direction.upper()}",
          intent=intent,
      )

    # Cruise keep / ramp approach / city approach
    self._pending_dir = "none"
    self._pending_intent = "none"
    self._active_blinker_dir = "none"
    self._lc_exec_start_s = -1.0
    self._lc_peak_prob = 0.0
    if intent == "ramp_hold":
      self.state = NoaState.RAMP_DECEL_EXIT
    elif intent == "city_approach":
      self.state = NoaState.CITY_TURN_APPROACH
    else:
      self.state = NoaState.CRUISE_KEEP

    v_out = self._rate_limit_speed(desired_v, dt)
    return NoaOutput(
        mode=mode_name,
        state=self.state,
        desire="none",
        blinker_req="none",
        v_target_ms=v_out,
        speed_limit_active=decel_requested,
        dry_run=dry_run,
        reason=f"keep:{intent}",
        debug_summary=f"{mode_name}:{self.state.value} v={v_out * 3.6:.0f}",
        intent=intent,
    )
