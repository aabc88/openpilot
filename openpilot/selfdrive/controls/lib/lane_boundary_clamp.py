"""Keep clearance from observed lane lines or road edges in model coordinates (+y is right)."""

from dataclasses import dataclass
from math import isfinite
from typing import NamedTuple

import numpy as np

from openpilot.selfdrive.controls.lib.lane_boundary_profiles import VEHICLE_PROFILES

MODEL_MAX_AGE_NS = 150_000_000
SETTINGS_INTERVAL_NS = 250_000_000
LANE_CHANGE_HOLD_NS = 2_000_000_000
MAX_EXTRA_LAT_ACCEL = 1.5  # m/s²
MAX_EXTRA_CURVATURE = 0.02  # 1/m
MAX_PATH_SHIFT = 0.50  # m; a boundary margin should not redirect the planned lane
PATH_FADE_START = 20.0  # m
MAX_LOOKAHEAD = 30.0  # m
OUTSIDE_TOLERANCE = 0.30  # m beyond the observed boundary
OEM_AGREE_M = 0.30
OEM_DISAGREE_M = 0.55
CONTEXT_CONFIRM_NS = 100_000_000
CONTEXT_LOOKAHEAD_M = 10.0


class Boundary(NamedTuple):
  x: np.ndarray
  limit_y: np.ndarray  # lateral path bound including the clearance margin
  margin: float


@dataclass
class LaneAgreement:
  """Track one painted line. Arm only after both sensors tracked the same boundary."""
  stamp: int = 0
  agree_since: int = 0
  last_agreed: int = 0
  agreed_stock_m: float = 0.
  agreed_model_m: float = 0.
  agreed_ahead: bool = False
  agreed_stock_ahead_m: float = 0.
  agreed_model_ahead_m: float = 0.
  disagree_since: int = 0

  def update(self, stamp, model_m, stock_m, *, model_ahead_m=None, stock_ahead_m=None):
    """Both distances are signed outwards on this side of the car."""
    if stamp < self.stamp or stamp - self.stamp > MODEL_MAX_AGE_NS:
      self.agree_since = self.last_agreed = self.disagree_since = 0
      self.agreed_ahead = False
    new_sample = stamp != self.stamp
    self.stamp = stamp
    has_ahead = (model_ahead_m is not None and stock_ahead_m is not None
                 and isfinite(model_ahead_m) and isfinite(stock_ahead_m))
    near_agree = abs(stock_m - model_m) <= OEM_AGREE_M
    ahead_agree = not has_ahead or abs(stock_ahead_m - model_ahead_m) <= OEM_AGREE_M
    if near_agree and ahead_agree:
      self.agree_since = self.agree_since or stamp
      if new_sample and stamp - self.agree_since >= 200_000_000:
        self.last_agreed = stamp
        self.agreed_stock_m, self.agreed_model_m = stock_m, model_m
        self.agreed_ahead = has_ahead
        if has_ahead:
          self.agreed_stock_ahead_m, self.agreed_model_ahead_m = stock_ahead_m, model_ahead_m
    else:
      self.agree_since = 0
    # At a split either sensor can switch markings. Only an inward jump of the model
    # against a still-tracked stock boundary is evidence for dropping the model line.
    armed = bool(self.last_agreed and (self.disagree_since or stamp - self.last_agreed <= 800_000_000))
    near_jump = (armed and stock_m - model_m >= OEM_DISAGREE_M
                 and self.agreed_model_m - model_m >= OEM_DISAGREE_M
                 and abs(stock_m - self.agreed_stock_m) <= OEM_AGREE_M
                 and not (has_ahead and abs(stock_ahead_m - model_ahead_m) <= OEM_AGREE_M))
    ahead_jump = (armed and has_ahead and self.agreed_ahead
                  and stock_ahead_m - model_ahead_m >= OEM_DISAGREE_M
                  and self.agreed_model_ahead_m - model_ahead_m >= OEM_DISAGREE_M
                  and abs(stock_ahead_m - self.agreed_stock_ahead_m) <= OEM_AGREE_M
                  and abs(stock_m - self.agreed_stock_m) <= OEM_AGREE_M)
    if not (near_jump or ahead_jump):
      self.disagree_since = 0
      return False
    if new_sample:
      self.disagree_since = self.disagree_since or stamp
    return bool(self.disagree_since and stamp - self.disagree_since >= CONTEXT_CONFIRM_NS)


def clamp_maneuver_active(model_meta, car_state, atc_active):
  # pycapnp exposes enum.raw, while replay tools can supply the integer or schema name.
  desire = getattr(model_meta, "desire", None)
  change = getattr(model_meta, "laneChangeState", None)
  return (bool(atc_active or car_state.leftBlinker or car_state.rightBlinker)
          or getattr(desire, "raw", desire) not in (0, "none")
          or getattr(change, "raw", change) not in (0, "off"))


def _points(line):
  if line is None:
    return None
  try:
    x, y = np.asarray(line.x, dtype=float), np.asarray(line.y, dtype=float)
  except (AttributeError, TypeError, ValueError, OverflowError):
    return None
  if (x.ndim != 1 or x.shape != y.shape or x.size < 2 or not np.isfinite(x).all()
      or not np.isfinite(y).all() or not (np.diff(x) > 0).all()):
    return None
  return x, y


def _toggle(params, key):
  raw = params.get(key)
  if raw in (None, False, "0", b"0"):
    return False
  if raw in (True, "1", b"1"):
    return True
  raise ValueError(key)


def _tuning_value(params, key, fallback, lower, upper):
  raw = params.get(key)
  value = float(fallback if raw is None else raw)
  if not value.is_integer() or not lower <= value <= upper:
    raise ValueError(key)
  return value


def _width_confidence(left, right, speed):
  if left is None or right is None:
    return 1.0
  # Use the stock lane planner's width test only where both observed lines overlap.
  x = np.array([0.0, 1.5, 3.0]) * (speed + 7)
  within = (x >= max(left[0][0], right[0][0])) & (x <= min(left[0][-1], right[0][-1]))
  if not within.any():
    return 1.0
  widths = np.interp(x[within], *right) - np.interp(x[within], *left)
  return float(np.interp(widths.max(), [4.5, 6.0], [1.0, 0.0])) if widths.min() > 0 else 0.0


class LaneBoundaryClamp:
  """One instance per planner/control loop. Times use the same monotonic nanosecond clock."""

  @classmethod
  def for_vehicle(cls, fingerprint, params):
    return cls(fingerprint, params) if fingerprint in VEHICLE_PROFILES else None

  def __init__(self, fingerprint, params):
    self.profile = VEHICLE_PROFILES.get(fingerprint)
    self.params = params
    self.enabled = False
    self.min_lane = self.min_edge = self.gain = 0.0
    self.reset()

  def reset(self):
    self._next_read_ns = self._hold_until_ns = self._last_now_ns = self._last_model_ns = 0
    self._clear_tracking()

  def _clear_tracking(self):
    self._geometry_ns = 0
    self._context_check_ns = 0
    self._position = self._left = self._right = None
    self._line_visible = [False, False]
    self._agreements = [LaneAgreement(), LaneAgreement()]
    self._yield_lane = [False, False]
    self._reset_steering()

  def _reset_steering(self):
    self._last_steer_ns = 0
    self._violating = False
    self._curvature = 0.0

  def _read_settings(self, now_ns):
    if now_ns < self._next_read_ns:
      return
    self._next_read_ns = now_ns + SETTINGS_INTERVAL_NS
    try:
      self.enabled = _toggle(self.params, "ClampEnable")
      if self.enabled:
        lane, edge, gain = self.profile.lane_cm, self.profile.edge_cm, self.profile.steer_gain_tenths
        if _toggle(self.params, "ClampCustomTuning"):
          lane = _tuning_value(self.params, "ClampMinDistLane", lane, 60, 200)
          edge = _tuning_value(self.params, "ClampMinDistEdge", edge, 40, 180)
          gain = _tuning_value(self.params, "ClampSteerGain", gain, 0, 20)
        if self.min_lane != lane * 0.01 or self.min_edge != edge * 0.01:
          self._geometry_ns = 0
        self.min_lane, self.min_edge, self.gain = lane * 0.01, edge * 0.01, gain * 0.1
    except Exception:
      # Params can fail if parameter registration and the running process are from different builds.
      self.enabled = False

  def _boundary(self, md, side, lane, prob):
    sign = 1 if side == 0 else -1
    self._line_visible[side] = prob >= 0.3 if self._line_visible[side] else prob > 0.5
    if self._line_visible[side] and lane is not None and not self._yield_lane[side]:
      return Boundary(lane[0], lane[1] + sign * self.min_lane, self.min_lane)

    edges, stds = getattr(md, "roadEdges", ()), getattr(md, "roadEdgeStds", ())
    if len(stds) > side and len(edges) > side:
      std = float(stds[side])
      if 0 <= std < 0.5:
        edge = _points(edges[side])
        if edge is not None:
          return Boundary(edge[0], edge[1] + sign * (self.min_edge + 0.4 * std), self.min_edge)
    return None

  def _update_context(self, lanes, car_state, model_ns, now_ns, new_frame):
    observation = getattr(car_state, 'stockLaneGeometry', None)
    stamp = getattr(observation, 'receivedMonoTime', 0)
    fresh = (isinstance(stamp, int) and stamp > 0 and 0 <= now_ns - stamp <= MODEL_MAX_AGE_NS
             and abs(stamp - model_ns) <= MODEL_MAX_AGE_NS)
    for side, prefix in enumerate(('left', 'right')):
      if not new_frame and not self._yield_lane[side]:
        continue
      lane = lanes[side]
      stock_pos = getattr(observation, prefix + 'PositionM', None)
      if (fresh and lane is not None and lane[0][0] <= 0.0 <= lane[0][-1] and getattr(observation, prefix + 'Valid', False)
          and isinstance(stock_pos, (int, float)) and isfinite(stock_pos) and (stock_pos < 0 if side == 0 else stock_pos > 0)):
        outward = -1 if side == 0 else 1
        model_ahead = stock_ahead = None
        if getattr(observation, prefix + 'ShapeValid', False) and lane[0][-1] >= CONTEXT_LOOKAHEAD_M:
          stock_hdg = getattr(observation, prefix + 'HeadingRad', None)
          stock_curv = getattr(observation, prefix + 'CurvatureInvM', None)
          if (isinstance(stock_hdg, (int, float)) and isinstance(stock_curv, (int, float))
              and isfinite(stock_hdg) and isfinite(stock_curv)):
            x = CONTEXT_LOOKAHEAD_M
            stock_ahead = outward * (stock_pos + stock_hdg * x + 0.5 * stock_curv * x * x)
            model_ahead = outward * float(np.interp(x, *lane))
        conflict = self._agreements[side].update(
          stamp, outward * float(np.interp(0., *lane)), outward * stock_pos,
          model_ahead_m=model_ahead, stock_ahead_m=stock_ahead,
        )
      else:
        if self._agreements[side].stamp:
          self._agreements[side] = LaneAgreement()
        conflict = False
      occupied = getattr(car_state, prefix + 'Blindspot', False)
      self._yield_lane[side] = not occupied and conflict

  def _update_bounds(self, md, v_ego, car_state, model_ns, now_ns, new_frame):
    lines = getattr(md, "laneLines", ())
    probs = getattr(md, "laneLineProbs", ())
    stds = getattr(md, "laneLineStds", ())
    lanes = [None, None]
    confidence = [0.0, 0.0]
    for side, lane_idx in enumerate((1, 2)):
      if lane_idx < min(len(lines), len(probs), len(stds)):
        prob, std = float(probs[lane_idx]), float(stds[lane_idx])
        if 0.3 <= prob <= 1 and 0 <= std < 0.3:
          lanes[side] = _points(lines[lane_idx])
          if lanes[side] is not None:
            confidence[side] = prob * min(1.0, (0.3 - std) / 0.15)
    width = _width_confidence(*lanes, v_ego)
    if self.profile.check_boundary_context and self._position is not None:
      reliable = [lane if conf * width > .5 else None for lane, conf in zip(lanes, confidence, strict=True)]
      self._update_context(reliable, car_state, model_ns, now_ns, new_frame)
    self._left = self._boundary(md, 0, lanes[0], width * confidence[0])
    self._right = self._boundary(md, 1, lanes[1], width * confidence[1])

  def _prepare(self, md, v_ego, active, lane_changing, model_time_ns, now_ns, car_state):
    if self.profile is None:
      return 0.0
    if now_ns < self._last_now_ns:
      self.reset()
      return 0.0
    self._last_now_ns = now_ns
    self._read_settings(now_ns)
    if lane_changing:
      self._hold_until_ns = now_ns + LANE_CHANGE_HOLD_NS
    if (not self.enabled or not active or now_ns < self._hold_until_ns
        or not isfinite(v_ego) or v_ego * 3.6 <= 5.0 or model_time_ns <= 0
        or not 0 <= now_ns - model_time_ns <= MODEL_MAX_AGE_NS or model_time_ns < self._last_model_ns):
      self._clear_tracking()
      return 0.0

    new_frame = model_time_ns != self._geometry_ns
    # Between model frames the control loop may receive a blind-spot warning or lose a fresh observation.
    # Recheck an active exception immediately. New exceptions require a distinct model frame.
    if new_frame or (any(self._yield_lane) and self._context_check_ns != now_ns):
      if self._last_model_ns and model_time_ns - self._last_model_ns > MODEL_MAX_AGE_NS:
        self._clear_tracking()
      self._last_model_ns = self._geometry_ns = model_time_ns
      self._context_check_ns = now_ns
      self._position = _points(getattr(md, "position", None))
      try:
        self._update_bounds(md, v_ego, car_state, model_time_ns, now_ns, new_frame)
      except (AttributeError, TypeError, ValueError, IndexError, OverflowError):
        self._left = self._right = None
    if self._position is None:
      self._clear_tracking()
      return 0.0
    if self._left is None and self._right is None:
      self._reset_steering()
      return 0.0
    return min((v_ego * 3.6 - 5.0) / 5.0, 1.0)

  def _displacement(self, x, y):
    # A one-sided observation supplies only its own bound. Outside its measured x range it is unknown.
    lo = -np.inf if self._left is None else np.interp(x, self._left.x, self._left.limit_y, left=-np.inf, right=-np.inf)
    hi = np.inf if self._right is None else np.interp(x, self._right.x, self._right.limit_y, left=np.inf, right=np.inf)
    left_y = lo - self._left.margin if self._left is not None else lo
    right_y = hi + self._right.margin if self._right is not None else hi
    # A line can follow a different fork from the model. Once the path leaves the observed
    # corridor, taper to zero instead of pulling the path laterally across the other branch.
    outside = np.maximum(left_y - y, y - right_y)
    trust = np.where(left_y < right_y, np.clip(1.0 - outside / OUTSIDE_TOLERANCE, 0.0, 1.0), 0.0)
    target = np.clip(y, lo, hi)
    overlap = lo > hi
    if np.any(overlap):
      # Requested clearances overlap in narrow lanes. Aim midway between the bounds there.
      midpoint = np.zeros_like(target)
      np.add(0.5 * lo, 0.5 * hi, out=midpoint, where=overlap)
      target = np.where(overlap, midpoint, target)
    return target - y, trust

  def apply_path(self, md, path_xyz, v_ego, *, active, lane_changing, model_time_ns, now_ns, car_state=None):
    strength = self._prepare(md, v_ego, active, lane_changing, model_time_ns, now_ns, car_state)
    if not strength or path_xyz.ndim != 2 or path_xyz.shape[1] < 2 or not np.isfinite(path_xyz).all():
      return path_xyz
    x = path_xyz[:, 0]
    shift, trust = self._displacement(x, path_xyz[:, 1])
    # Anchor the current vehicle position. For small angles, lateral travel is at most κ·x²/2.
    # The measured short-range corridor is useful to the MPC; taper before the long-horizon fork predictions.
    curvature_bound = min(MAX_EXTRA_LAT_ACCEL / v_ego**2, MAX_EXTRA_CURVATURE)
    shift_limit = np.minimum(0.5 * curvature_bound * np.maximum(x, 0.0)**2, MAX_PATH_SHIFT)
    horizon = np.interp(x, [PATH_FADE_START, MAX_LOOKAHEAD], [1.0, 0.0])
    shift = np.clip(shift, -shift_limit, shift_limit) * trust * horizon
    if not np.any(shift):
      return path_xyz
    result = path_xyz.astype(float, copy=True)
    result[:, 1] += strength * shift
    return result

  def curvature_offset(self, md, v_ego, *, active, lane_changing, model_time_ns, now_ns, car_state=None):
    strength = self._prepare(md, v_ego, active, lane_changing, model_time_ns, now_ns, car_state)
    if not strength or self.gain <= 0.0:
      self._reset_steering()
      return 0.0
    lookahead = min(max(v_ego, 5.0), MAX_LOOKAHEAD)
    path_y = np.interp(lookahead, *self._position, left=np.nan, right=np.nan)
    if not isfinite(path_y) or not any(b is not None and b.x[0] <= lookahead <= b.x[-1] for b in (self._left, self._right)):
      self._reset_steering()
      return 0.0
    shift, trust = self._displacement(lookahead, path_y)
    if not trust:
      self._reset_steering()
      return 0.0
    shift = float(shift * trust)
    self._violating = abs(shift) >= 0.10 if self._violating else abs(shift) > 0.20
    # Pure pursuit curvature in 1/m. Bound extra lateral acceleration and slew independently.
    limit = min(MAX_EXTRA_LAT_ACCEL / v_ego**2, MAX_EXTRA_CURVATURE)
    desired = float(np.clip(2 * shift * strength * self.gain / lookahead**2, -limit, limit)) if self._violating else 0.0
    # Release the old line's residual offset immediately; the road-edge fallback can still request clearance.
    if self._yield_lane[0]:
      self._curvature = min(self._curvature, max(desired, 0.0))
    if self._yield_lane[1]:
      self._curvature = max(self._curvature, min(desired, 0.0))
    dt = min((now_ns - self._last_steer_ns) * 1e-9, 0.1) if self._last_steer_ns else 0.0
    self._last_steer_ns = now_ns
    self._curvature = float(np.clip(desired, self._curvature - 0.01 * dt, self._curvature + 0.01 * dt))
    self._curvature = min(max(self._curvature, -limit), limit)
    return self._curvature
