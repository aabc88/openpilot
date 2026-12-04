"""Short K8 lead restart preview, subordinate to the normal stop and follow plan."""

import math


MAX_SPEED = 5.0 / 3.6
MAX_ACCEL = 0.60
MAX_EXTRA_ACCEL = 0.20
PREVIEW_SECONDS = 0.20
MAX_RADAR_AGE = 0.15
MAX_PLAN_AGE = 0.10
STOPPED_SPEED = 0.12
STOP_OBSERVATION_SECONDS = 0.25
RESTART_SECONDS = 3.00
# Standstill restart only needs a small buffer. The car is already stopped and
# the lead is pulling away, so the gap only grows from here. Capping the
# stop-distance contribution keeps min_range near ~2 m instead of ~5 m, so a
# restart can fire from a close (4 m) stop. 2 m still leaves ~7x the distance
# needed to stop again from the projected restart speed (0.65 s response +
# 2.4 m/s^2 comfort brake), and the lead-pulling-away + 0.25 m opening gates
# below still require the gap to actually be growing.
RESTART_STOP_DISTANCE_MAX = 2.0
BRAKING_RESPONSE_SECONDS = 0.65
MIN_LEAD_SPEED = 0.35
MIN_OPENING_SPEED = 0.15
MIN_OPENING_DISTANCE = 0.25
RANGE_NOISE = 0.04


def forward_speed(v_ego, standstill):
  return 0.0 if standstill and -0.02 <= v_ego < 0.0 else v_ego


def unobstructed_lead(radar):
  lead, other = radar.leadOne, radar.leadTwo
  if not (lead.status and lead.radar and lead.radarTrackId >= 0
          and all(map(math.isfinite, (lead.dRel, lead.vLead, lead.vRel, lead.aLeadK)))
          and lead.dRel > 0.0 and not getattr(getattr(radar, 'leadCutInRisk', None), 'status', False)):
    return False
  return not other.status or (other.radar and other.radarTrackId == lead.radarTrackId) or (
    math.isfinite(other.dRel) and other.dRel > lead.dRel + 2.0
  )


def lead_pulling_away(lead):
  return lead.vLead >= MIN_LEAD_SPEED and lead.vRel >= MIN_OPENING_SPEED and lead.aLeadK >= -0.25


class LeadRestart:
  def __init__(self):
    self.reset()

  def reset(self):
    self.track_id = -1
    self.last_distance = 0.0
    self._last_radar_time = 0.0
    self._stopped_since = 0.0
    self._stop_distance = 0.0
    self._stop_observed = False
    self._release_time = None
    self._brake_released = False

  def update(self, radar, *, now, radar_time, enabled, should_stop, stopped, v_ego, brake_released):
    v_ego = forward_speed(v_ego, stopped)
    if not (enabled and 0.0 <= v_ego < MAX_SPEED and radar_time > 0.0
            and 0.0 <= now - radar_time <= MAX_RADAR_AGE and unobstructed_lead(radar)):
      self.reset()
      return False

    lead = radar.leadOne
    radar_dt = radar_time - self._last_radar_time
    if self.track_id != lead.radarTrackId or radar_dt < 0.0 or radar_dt > MAX_RADAR_AGE:
      self.reset()
      self.track_id = lead.radarTrackId
      self.last_distance = lead.dRel
      self._last_radar_time = radar_time
      radar_dt = 0.0

    quiet = stopped and v_ego <= STOPPED_SPEED and abs(lead.vLead) <= 0.30 and abs(lead.vRel) <= 0.30
    if should_stop and self._release_time is not None:
      self.reset()
      return False

    if radar_dt > 0.0:
      change = lead.dRel - self.last_distance
      if change < -RANGE_NOISE or change > 0.25 + 4.0 * radar_dt:
        self.reset()
        return False
      self.last_distance = lead.dRel
      self._last_radar_time = radar_time

    if should_stop:
      if self._stop_observed:
        return False
      if quiet:
        if self._stopped_since == 0.0:
          self._stopped_since = radar_time
          self._stop_distance = lead.dRel
        elif abs(lead.dRel - self._stop_distance) > 0.10:
          self._stopped_since = radar_time
          self._stop_distance = lead.dRel
          self._stop_observed = False
        elif radar_time - self._stopped_since >= STOP_OBSERVATION_SECONDS - 1e-6:
          self._stop_observed = True
      else:
        self._stopped_since = 0.0
      return False

    if not self._stop_observed:
      self.reset()
      return False
    if self._release_time is None:
      self._release_time = now
    if (now - self._release_time > RESTART_SECONDS or lead.aLeadK < -0.25
        or lead.vRel < 0.0 or (self._brake_released and not brake_released)):
      self.reset()
      return False
    self._brake_released = brake_released
    if not lead_pulling_away(lead):
      if self.last_distance - self._stop_distance >= MIN_OPENING_DISTANCE:
        self.reset()
      return False
    return brake_released and self.last_distance - self._stop_distance >= MIN_OPENING_DISTANCE


def restart_target(base_accel, next_accel, max_accel, *, lead_distance, v_ego, stop_distance,
                   t_follow, comfort_brake, danger_factor):
  values = (base_accel, next_accel, max_accel, lead_distance, v_ego, stop_distance, t_follow, comfort_brake, danger_factor)
  if (not all(map(math.isfinite, values)) or base_accel <= 0.0 or not 0.0 <= v_ego < MAX_SPEED
      or stop_distance <= 0.0 or t_follow < 0.0 or comfort_brake <= 0.0 or not 0.0 < danger_factor <= 1.0):
    return 0.0, 0.0
  target = min(next_accel, max_accel, MAX_ACCEL, base_accel + MAX_EXTRA_ACCEL)
  if target <= base_accel:
    return 0.0, 0.0

  # Reserve space even if the lead stops in place. Keep the MPC's existing
  # danger margin at the projected speed and cover travel until braking.
  # The stop-distance term is capped for a standstill restart: the full
  # 6 m following distance would demand a ~5 m gap and block every close
  # city stop (a 4 m stop could never fire). At v_ego ~ 0 with the lead
  # pulling away, ~2 m is the closest safe buffer (see RESTART_STOP_DISTANCE_MAX).
  stop_distance = min(stop_distance, RESTART_STOP_DISTANCE_MAX)
  seconds = BRAKING_RESPONSE_SECONDS
  projected_speed = v_ego + target * seconds
  travel = v_ego * seconds + 0.5 * target * seconds ** 2
  min_range = travel + danger_factor * (stop_distance + t_follow * projected_speed) + projected_speed ** 2 / (2.0 * comfort_brake)
  return (target, min_range) if lead_distance >= min_range else (0.0, min_range)


def restart_command(output_accel, plan, car_state, radar, radar_valid, plan_age):
  published_target = getattr(plan, 'k8LeadRestartAccel', 0.0)
  if not 0.0 < published_target <= MAX_ACCEL + 1e-6:
    return output_accel
  target = min(published_target, MAX_ACCEL)
  if not (0.0 < plan.aTarget < target
          and 0.0 < output_accel < target and radar_valid and 0.0 <= plan_age <= MAX_PLAN_AGE
          and plan.allowThrottle and not plan.fcw and not plan.shouldStop
          and getattr(car_state, 'k8ServiceBrakeReleased', False) and not car_state.brakeHoldActive
          and car_state.canValid and not car_state.parkingBrake and not car_state.brakePressed and not car_state.gasPressed
          and car_state.gearShifter == 'drive' and not car_state.cruiseState.standstill
          and 0.0 <= forward_speed(car_state.vEgo, car_state.standstill) < MAX_SPEED and unobstructed_lead(radar)):
    return output_accel
  lead = radar.leadOne
  if (lead.radarTrackId != plan.k8LeadRestartTrackId or not 0.0 < plan.k8LeadRestartMinRange <= lead.dRel
      or not lead_pulling_away(lead)):
    return output_accel
  return min(target, output_accel + min(MAX_EXTRA_ACCEL, target - plan.aTarget))
