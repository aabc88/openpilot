"""Distance-domain navigation curve speeds; no camera/bump or CAN policy."""
import math
from collections.abc import Sequence
from functools import lru_cache

import numpy as np


ROUTE_RESPONSE_SECONDS = 2.0
ROUTE_EXTRA_LEAD_SECONDS = 2.0
ROUTE_STEP_M = 10.0
POSITION_EPS_M = 1e-4
JUNCTION_ANGLE = math.radians(40.)
V_CURVE_LOOKUP_BP = [0., 1./800., 1./670., 1./560., 1./440., 1./360., 1./265., 1./190., 1./135., 1./85., 1./55., 1./30., 1./25.]
V_CRUVE_LOOKUP_VALS = [300, 150, 120, 110, 100, 90, 80, 70, 60, 50, 40, 15, 5]


def route_horizon(v_ego: float, deceleration: float) -> float:
  """Bound work while covering braking distance, the lead and geometry support."""
  v = max(0., v_ego) if math.isfinite(v_ego) else 0.
  a = max(.1, deceleration) if math.isfinite(deceleration) else 1.5
  distance = v * (ROUTE_RESPONSE_SECONDS + ROUTE_EXTRA_LEAD_SECONDS) + v * v / (2 * a) + 160.
  return float(min(max(distance, 300.), 800.))


def backward_route_speed(speeds: Sequence[float], step_m: float, deceleration: float) -> list[float]:
  """v² = next_v² + 2*a*distance; past bends never remain in this table."""
  if not len(speeds):
    return []
  a = max(.1, deceleration) if math.isfinite(deceleration) else 1.5
  result = [float(v) for v in speeds]
  for i in range(len(result) - 2, -1, -1):
    reachable = math.sqrt((result[i + 1] / 3.6) ** 2 + 2 * a * step_m) * 3.6
    result[i] = min(result[i], reachable)
  return result


@lru_cache(maxsize=16)
def _curve_windows(count):
  # Only the sampling grid is shared. Recompute geometry at every position.
  indices = np.arange(count - 2)
  spans = np.minimum(4, (count - 1 - indices) // 2)
  return spans, indices + spans, indices + 2 * spans


def route_curvatures(points: np.ndarray, *, smooth_junctions: bool = False) -> np.ndarray:
  """Forward 80 m curvature, with bounded relaxation of isolated small kinks.

  Full 160 m forward context must support relaxation, with the local bend
  concentrated in 30 m. Absolute heading variation avoids cancelling S bends;
  20 degrees of total turn disables relaxation. Never halve a curvature more
  than once. Sparse map vertices are not proof of road error.
  The forward window releases a bend once it is behind the current position.
  """
  if len(points) < 3:
    return np.empty(0)
  half_span, middle, end = _curve_windows(len(points))
  midpoints = points[middle]
  v1 = midpoints - points[:-2]
  v2 = points[end] - midpoints
  cross = v1[:, 0] * v2[:, 1] - v1[:, 1] * v2[:, 0]
  len1, len2 = np.linalg.norm(v1, axis=1), np.linalg.norm(v2, axis=1)
  denominator = len1 * len2 * np.linalg.norm(v1 + v2, axis=1)
  raw = np.divide(2 * np.abs(cross), denominator, out=np.zeros(len(cross)), where=denominator > 1e-6)
  # Unequal chords at sharp corners made the previous estimate conservative.
  # Keep that bound; only the explicitly qualified gentle-kink path may relax it.
  old_denominator = len1 * len1 * len2
  raw = np.maximum(raw, np.divide(np.abs(cross), old_denominator, out=np.zeros(len(cross)), where=old_denominator > 1e-6))
  chords = points[2:] - points[:-2]
  heading = np.arctan2(chords[:, 1], chords[:, 0])
  changes = np.abs(np.diff(heading))
  if np.any(changes > math.pi):
    changes = np.abs(np.diff(np.unwrap(heading)))
  variation = np.empty(len(heading))
  variation[0] = 0.
  np.cumsum(changes, out=variation[1:])
  local_turn = np.maximum(variation[end - 2] - variation,
                          np.abs(np.arctan2(cross, np.sum(v1 * v2, axis=1))))
  result = raw.copy()
  supported = max(0, len(points) - 16)
  turn = variation[14:14 + supported] - variation[:supported]
  weight = np.clip((math.radians(20) - turn) / math.radians(10), 0., 1.)
  # A sustained gentle arc must not be mistaken for one sparse angular vertex,
  # especially as the route sender trims already-travelled coordinates.
  local = variation[6:6 + supported] - variation[:supported]
  swings = variation[3:] - variation[:-3]
  concentrated = np.maximum.reduce([swings[j:j + supported] for j in range(4)])
  weight *= concentrated >= .85 * local
  relaxed = np.maximum(raw[:supported] * .5, np.minimum(raw[:supported], turn / 140.))
  result[:supported] += weight * (relaxed - raw[:supported])
  # A reversal can have collinear endpoints (zero cross product), yet is a
  # genuine U-turn. Do not let either estimator turn it into a straight.
  bound = np.maximum(raw, local_turn / (2 * half_span * ROUTE_STEP_M))
  if smooth_junctions:
    weight = np.clip((local_turn - math.radians(45)) / math.radians(15), 0., 1.)
    return result + weight * (bound - result)
  return np.where(local_turn >= math.radians(60), bound, result)


class RouteGeometry:
  """Cache the received lon/lat polyline, not a resampled whole-trip speed map."""

  def __init__(self, coordinates):
    self.coordinates = coordinates  # Replaced, never mutated by RouteSource.
    ll = np.asarray(coordinates, dtype=float)
    if ll.ndim != 2 or ll.shape[1] != 2 or len(ll) < 2 or not np.isfinite(ll).all():
      raise ValueError('invalid route coordinates')
    self.origin = ll[0]
    self.scale = np.array([40008000 / 360 * math.cos(math.radians(ll[0, 1])), 40008000 / 360])
    self.xy = (ll - self.origin) * self.scale
    segments = np.diff(self.xy, axis=0)
    lengths = np.linalg.norm(segments, axis=1)
    self.distance = np.r_[0., np.cumsum(lengths)]
    valid = np.flatnonzero(lengths > 1e-6)
    headings = np.unwrap(np.arctan2(segments[valid, 1], segments[valid, 0]))
    self.turn_at = self.distance[valid[1:]]
    changes = np.diff(headings)
    self.turn_sum = np.r_[0., np.cumsum(np.abs(changes))]
    self.signed_turn_sum = np.r_[0., np.cumsum(changes)]
    self.sharp_turns = self.turn_at[np.abs(changes) >= math.radians(20)]
    junction = np.abs(changes) > JUNCTION_ANGLE
    self.junctions = self.turn_at[junction]
    self.junction_angles = changes[junction]

  def _junction_turn(self, start, first, span, *, centred=False):
    """Strongest real vertex consistent with the net change over this span."""
    # A centred short chord sees only its forward half. Exclude the
    # endpoint where the outgoing leg has zero length.
    end = start + (span / 2. - POSITION_EPS_M if centred else span + POSITION_EPS_M)
    lo, hi = np.searchsorted(self.junctions, [start - POSITION_EPS_M, end])
    if lo == hi:
      return 0.
    stop = np.searchsorted(self.turn_at, start + span + POSITION_EPS_M)
    net = self.signed_turn_sum[stop] - self.signed_turn_sum[first]
    turn = float(np.max(self.junction_angles[lo:hi] * np.sign(net)))
    return min(abs(net), turn) if turn > JUNCTION_ANGLE and abs(net) > JUNCTION_ANGLE else 0.

  def extra_lead_mask(self, positions: np.ndarray) -> np.ndarray:
    """Use original vertices: resampling one kink can manufacture several curved samples."""
    # Match the 80 m curvature window. A sharp corner can be a single vertex.
    # Otherwise require same-direction support on both sides of the central 20 m.
    left, inner_left, inner_right, right = np.searchsorted(
      self.turn_at, positions[None, :] + np.array([-40. - POSITION_EPS_M, -10., 10., 40. + POSITION_EPS_M])[:, None])
    heading = self.signed_turn_sum
    net = heading[right] - heading[left]
    direction = np.sign(net)
    support = np.minimum((heading[inner_left] - heading[left]) * direction,
                         (heading[right] - heading[inner_right]) * direction)
    sustained = (np.abs(net) >= math.radians(6)) & (support >= .15 * np.abs(net))
    # Opposite sharp turns can cancel in the net heading of a short S bend.
    first, last = np.searchsorted(self.sharp_turns, [positions - 40. - POSITION_EPS_M, positions + 40. + POSITION_EPS_M])
    return (last > first) | (np.abs(net) >= math.radians(20)) | sustained

  def position(self, index: int, point) -> float:
    xy = (np.asarray(point) - self.origin) * self.scale
    at = self.distance[index] + np.linalg.norm(xy - self.xy[index])
    return float(min(max(at, self.distance[index]), self.distance[index + 1]))

  def speeds(self, at: float, horizon: float, road_limit: float):
    count = int(min(horizon, self.distance[-1] - at) // ROUTE_STEP_M) + 1
    offsets = np.arange(count, dtype=float) * ROUTE_STEP_M
    sample_at = at + offsets
    points = np.column_stack([np.interp(sample_at, self.distance, self.xy[:, axis]) for axis in (0, 1)])
    # The three-point estimate describes its middle support point, not the
    # start of its 80 m window. Keep the position of a curve separate from
    # the braking distance calculated below. Extra context is bounded and is
    # used only for geometry, never as additional speed-planning distance.
    context_at = np.arange(at - 40., min(at + horizon + 160., self.distance[-1]) + 1e-6, ROUTE_STEP_M)
    context = np.column_stack([np.interp(context_at, self.distance, self.xy[:, axis]) for axis in (0, 1)])
    forward = route_curvatures(context)
    centers = context_at[_curve_windows(len(context))[1]]
    curvature = np.interp(sample_at[:max(0, count - 2)], centers, forward) if len(forward) else np.empty(0)
    # At the beginning of a trimmed route there is no past support. Use the
    # supported one-sided estimate rather than inventing travelled geometry.
    unsupported = sample_at[:len(curvature)] < 40.
    if np.any(unsupported):
      fallback = route_curvatures(points)
      curvature[unsupported] = fallback[unsupported]
    # A centred window still contains the bend just passed. Use original
    # vertices to release it once the next 80 m are straight; resampled chords
    # would retain up to one extra sample of the already travelled turn.
    positions = sample_at[:len(curvature)]
    # An 80 m window can flatten a compact multi-vertex city turn. Add a
    # centred 40 m estimate only for large chord-heading changes (30..45 deg
    # fade). Gentle map kinks and broad curves keep the existing estimator.
    # Require real support on both sides; do not extrapolate route endpoints.
    before = np.column_stack([np.interp(positions - 20., self.distance, self.xy[:, axis]) for axis in (0, 1)])
    after = np.column_stack([np.interp(positions + 20., self.distance, self.xy[:, axis]) for axis in (0, 1)])
    v1, v2 = points[:len(curvature)] - before, after - points[:len(curvature)]
    cross = v1[:, 0] * v2[:, 1] - v1[:, 1] * v2[:, 0]
    angle = np.abs(np.arctan2(cross, np.sum(v1 * v2, axis=1)))
    if np.any(angle > math.radians(30)):
      denominator = np.linalg.norm(v1, axis=1) * np.linalg.norm(v2, axis=1) * np.linalg.norm(v1 + v2, axis=1)
      tight = np.divide(2 * np.abs(cross), denominator, out=np.zeros(len(cross)), where=denominator > 1e-6)
      weight = np.clip((angle - math.radians(30)) / math.radians(15), 0., 1.)
      weight *= (positions >= 20.) & (positions + 20. <= self.distance[-1])
      curvature += weight * np.maximum(0., tight - curvature)
    begin = np.searchsorted(self.turn_at, positions - POSITION_EPS_M)
    end = np.searchsorted(self.turn_at, positions + 80., side='right')
    confirmed = np.zeros(len(positions), dtype=bool)
    # Align sharp vertices throughout the first 80 m of support. A sender
    # trimming past coordinates must not change the approach. The first
    # 40 m use forward chords, then the short chord is centred.
    if len(positions) and len(self.junctions):
      lo, hi = np.searchsorted(self.junctions, [at - POSITION_EPS_M, at + 120. + POSITION_EPS_M])
      if hi > lo:
        for i, pos in enumerate(positions[:int(80. / ROUTE_STEP_M) + 1]):
          centred = offsets[i] >= 40.
          turn = self._junction_turn(pos, begin[i], 40., centred=centred)
          curvature[i] = max(curvature[i], turn / 40.)
          if not centred and pos + 80. <= sample_at[-1] + POSITION_EPS_M and self._junction_turn(pos, begin[i], 80.):
            confirmed[i] = True
    if np.any(confirmed):
      # The one-sided estimate uses overlapping 20 m headings. Fade in
      # their variation bound before 60 degrees to avoid a second step.
      fallback = route_curvatures(points, smooth_junctions=True)
      curvature[confirmed] = np.maximum(curvature[confirmed], fallback[confirmed])
    curvature = np.where(self.turn_sum[end] - self.turn_sum[begin] > 1e-5, curvature, 0.)
    speeds = np.interp(curvature, V_CURVE_LOOKUP_BP, V_CRUVE_LOOKUP_VALS)
    # A confirmed junction can require less than the road speed. Fade
    # its road floor to zero instead of dropping it at radius 50 m.
    road_floor = np.where(confirmed, road_limit * np.maximum(0., 1. - curvature / .02), road_limit)
    speeds = np.where(curvature < .02, np.maximum(speeds, road_floor), speeds)
    return points - points[0], offsets, speeds

  def constraints(self, at, offsets, speeds, road_limit):
    """Add exact short-chord entry positions without moving the display grid."""
    distances = offsets[:len(speeds)]
    if not len(distances) or not len(self.junctions):
      return distances, speeds
    # The last forward-only sample (30 m) reaches 40 m ahead. Blend
    # into centred support over one 80 m window, independently of grid phase.
    last = distances[-1]
    lo, hi = np.searchsorted(self.junctions, [at + 20., at + last + 40.])
    vertices = self.junctions[lo:hi]
    if not len(vertices):
      return distances, speeds
    gap = vertices - at
    forward_end = 40. - ROUTE_STEP_M + 40.
    lead = 40. - 20. * np.clip((gap - forward_end) / 80., 0., 1.)
    starts = np.clip(gap - lead, 0., last)
    left, right = np.searchsorted(self.turn_at, [at + starts - POSITION_EPS_M, at + starts + 40. + POSITION_EPS_M])
    net = self.signed_turn_sum[right] - self.signed_turn_sum[left]
    angles = np.minimum(np.abs(net), self.junction_angles[lo:hi] * np.sign(net))
    valid = angles > JUNCTION_ANGLE
    # At the planning edge only the remaining chord provides support.
    support = np.clip((at + last + 40. - vertices[valid]) / 20., 0., 1.)
    # Bring curvature and its slope to zero at the outer boundary.
    k = angles[valid] * support**2 / 40.
    limits = np.interp(k, V_CURVE_LOOKUP_BP, V_CRUVE_LOOKUP_VALS)
    limits = np.maximum(limits, road_limit * np.maximum(0., 1. - k / .02))
    return np.r_[distances, starts[valid]], np.r_[speeds, limits]


def route_turn_speed_preview(speeds: Sequence[float], step_m: float, v_ego: float,
                             deceleration: float = 1.5, *, extra_lead_mask: np.ndarray | None = None,
                             distances: np.ndarray | None = None) -> float:
  """Current ceiling from spatial curve targets and speed-dependent response.

  Use RAW targets, not an already braked profile. For each constraint, reserve
  response time bounded by the remaining speed-reduction time (up to 4 s).
  The extra 2 s can consume at most half the distance still available
  before the original curve-speed plateau. Keep the original release point.
  Invert distance = (approach_speed² - target_speed²)/(2*a) + approach_speed*T.
  The allowance vanishes when ego speed reaches target, instead of dragging
  a low-speed plateau upstream by a fixed ego_speed*5 s. The target itself
  is a lower bound: a response reserve must never demand a slower curve speed.
  All intervening constraints participate, including the current curve.
  """
  if not len(speeds):
    return 300.0
  if not math.isfinite(step_m) or step_m <= 0:
    return float(speeds[0])
  a = max(.1, deceleration) if math.isfinite(deceleration) else 1.5
  v = max(0., v_ego) if math.isfinite(v_ego) else 0.
  targets = np.asarray(speeds, dtype=float) / 3.6
  extra = ROUTE_EXTRA_LEAD_SECONDS if extra_lead_mask is None else ROUTE_EXTRA_LEAD_SECONDS * extra_lead_mask
  response = np.clip((v - targets) / a, 0., ROUTE_RESPONSE_SECONDS + extra)
  distance = np.arange(len(targets)) * step_m if distances is None else distances
  ceilings = np.sqrt(targets ** 2 + (a * response) ** 2 + 2 * a * distance) - a * response
  # Invert both limits on the extra lead: speed * extra time, and half
  # the remaining approach distance. The smaller advance gives the higher
  # ceiling. At d <= target * base the advance is zero.
  base = np.minimum(response, ROUTE_RESPONSE_SECONDS)
  remaining = distance - .5 * np.maximum(distance - targets * base, 0.)
  near = np.sqrt(targets ** 2 + (a * base) ** 2 + 2 * a * remaining) - a * base
  ceilings = np.maximum(targets, np.maximum(ceilings, near))
  return float(np.min(ceilings) * 3.6)
