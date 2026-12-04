"""Keep clearance from observed lane lines or road edges in model coordinates (+y is right)."""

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


class Boundary(NamedTuple):
  x: np.ndarray
  limit_y: np.ndarray  # lateral path bound including the clearance margin
  margin: float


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
    self._geometry_ns = self._last_steer_ns = 0
    self._position = self._left = self._right = None
    self._line_visible = [False, False]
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
    if self._line_visible[side] and lane is not None:
      return Boundary(lane[0], lane[1] + sign * self.min_lane, self.min_lane)

    edges, stds = getattr(md, "roadEdges", ()), getattr(md, "roadEdgeStds", ())
    if len(stds) > side and len(edges) > side:
      std = float(stds[side])
      if 0 <= std < 0.5:
        edge = _points(edges[side])
        if edge is not None:
          return Boundary(edge[0], edge[1] + sign * (self.min_edge + 0.4 * std), self.min_edge)
    return None

  def _update_bounds(self, md, v_ego):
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
    self._left = self._boundary(md, 0, lanes[0], width * confidence[0])
    self._right = self._boundary(md, 1, lanes[1], width * confidence[1])

  def _prepare(self, md, v_ego, active, lane_changing, model_time_ns, now_ns):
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

    if model_time_ns != self._geometry_ns:
      if self._last_model_ns and model_time_ns - self._last_model_ns > MODEL_MAX_AGE_NS:
        self._clear_tracking()
      self._last_model_ns = self._geometry_ns = model_time_ns
      self._position = _points(getattr(md, "position", None))
      try:
        self._update_bounds(md, v_ego)
      except (AttributeError, TypeError, ValueError, IndexError, OverflowError):
        self._left = self._right = None
    if self._position is None or (self._left is None and self._right is None):
      self._clear_tracking()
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

  def apply_path(self, md, path_xyz, v_ego, *, active, lane_changing, model_time_ns, now_ns):
    strength = self._prepare(md, v_ego, active, lane_changing, model_time_ns, now_ns)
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

  def curvature_offset(self, md, v_ego, *, active, lane_changing, model_time_ns, now_ns):
    strength = self._prepare(md, v_ego, active, lane_changing, model_time_ns, now_ns)
    if not strength or self.gain <= 0.0:
      self._last_steer_ns = 0
      self._curvature = 0.0
      self._violating = False
      return 0.0
    lookahead = min(max(v_ego, 5.0), MAX_LOOKAHEAD)
    path_y = np.interp(lookahead, *self._position, left=np.nan, right=np.nan)
    if not isfinite(path_y) or not any(b is not None and b.x[0] <= lookahead <= b.x[-1] for b in (self._left, self._right)):
      self._clear_tracking()
      return 0.0
    shift, trust = self._displacement(lookahead, path_y)
    if not trust:
      self._clear_tracking()
      return 0.0
    shift = float(shift * trust)
    self._violating = abs(shift) >= 0.10 if self._violating else abs(shift) > 0.20
    # Pure pursuit curvature in 1/m. Bound extra lateral acceleration and slew independently.
    limit = min(MAX_EXTRA_LAT_ACCEL / v_ego**2, MAX_EXTRA_CURVATURE)
    desired = float(np.clip(2 * shift * strength * self.gain / lookahead**2, -limit, limit)) if self._violating else 0.0
    dt = min((now_ns - self._last_steer_ns) * 1e-9, 0.1) if self._last_steer_ns else 0.0
    self._last_steer_ns = now_ns
    self._curvature = float(np.clip(desired, self._curvature - 0.01 * dt, self._curvature + 0.01 * dt))
    self._curvature = min(max(self._curvature, -limit), limit)
    return self._curvature
