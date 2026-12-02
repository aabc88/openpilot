"""Bounded K8 right-exit speed preview. This module emits no CAN requests."""

from collections import deque
from math import isfinite, sqrt
from typing import NamedTuple

from openpilot.selfdrive.carrot.server.services.stock_navi_probe import MOTION_GAP_NS, NS, PADDING, SEGMENT
from openpilot.selfdrive.carrot.stock_navi_shadow import PASSED_TOLERANCE_M


ROAD, PROFILE = 0x4A3, 0x4BA
RAMP_ADDRESSES = frozenset((ROAD, PROFILE, SEGMENT))
MOTION_TIMEOUT_NS = 200_000_000
ROAD_TIMEOUT_NS = 2 * NS
PROFILE_TIMEOUT_NS = 240 * NS
ROUTE_TIMEOUT_S = 90
FORK_TIMEOUT_S = 150
FORK_LOOKAHEAD_M = 500
EXIT_MATCH_M = 60  # A taper start and the gore are distinct map anchors.
ENTRY_MATCH_M = 40
ENTRY_CONFIRM_M = 90
RAMP_LOOKAHEAD_M = 210
RAMP_HOLD_NS = 18 * NS
CAMERA_HOLD_NS = 600_000_000

# EV4's existing CAN curve speed table, restricted to observed K8 ramp radii.
CURVE_RADII = (360, 265, 190, 135, 85, 55)
CURVE_SPEEDS = (90, 80, 70, 60, 50, 40)
PREVIEW_RADII = (800, 670, 560, 440, *CURVE_RADII, 30, 25)
PREVIEW_SPEEDS = (150, 120, 110, 100, *CURVE_SPEEDS, 15, 5)
PREVIEW_MAX_DISTANCE_M = 500
PREVIEW_DECEL_LIMIT = 0.8  # m/s² used for the approach envelope, not a brake command
PREVIEW_TARGET_LEAD_S = 3.0  # EV4 preview reaches the target before the curve
PREVIEW_LINKS = (1, 2, 3)


class Motion(NamedTuple):
  ns: int
  speed: float
  distance: float


class Profile(NamedTuple):
  ns: int
  anchor: float
  span: float
  code: int


class Road(NamedTuple):
  ns: int
  link: int
  fork: int


class StockNaviRamp:
  """Combine route geometry, a live road hint, and independent driver/path intent."""

  def __init__(self):
    self.reset()

  def reset(self):
    self._motion = deque(maxlen=128)
    self._pending = deque(maxlen=32)
    self._last_frame = {}
    self._road = None
    self._route_key = None
    self._exits = deque(maxlen=16)
    self._curves = deque(maxlen=64)
    self._preview_curves = deque(maxlen=96)
    self._preview_route_ns = None
    self._clear_preview_fork()
    self._clear_intent()

  def _clear_intent(self):
    self._exit = None
    self._entered = None
    self._last_camera_ns = None

  def _clear_preview_fork(self):
    self._preview_fork = None
    self._preview_entered_fork = None
    self.preview_missed_fork = False

  def _reset_motion(self):
    # An invalid motion sample does not establish a new navigation route.
    missed_fork = self.preview_missed_fork
    self.reset()
    self.preview_missed_fork = missed_fork

  def update_motion(self, ns, speed_mps, valid):
    previous = self._motion[-1] if self._motion else None
    if ns < 0 or not valid or not isfinite(speed_mps) or not -0.01 <= speed_mps <= 100:
      self._reset_motion()
      return
    if previous is not None and ns <= previous.ns:
      return
    if previous is not None and ns - previous.ns > MOTION_GAP_NS:
      self._reset_motion()
      previous = None
    speed = max(0., speed_mps)
    distance = previous.distance + (speed + previous.speed) * (ns - previous.ns) / (2 * NS) if previous else 0.
    self._motion.append(Motion(ns, speed, distance))
    while self._pending and self._pending[0][0] <= ns:
      self._consume(*self._pending.popleft())

  def update_frame(self, ns, address, bus, data):
    if ns < 0 or bus != 0 or address not in RAMP_ADDRESSES or len(data) != 8 or data == PADDING:
      return
    previous = self._last_frame.get(address)
    if previous is not None and ns < previous:
      return
    self._last_frame[address] = ns
    if self._motion and ns <= self._motion[-1].ns:
      self._consume(ns, address, data)
    elif len(self._pending) < self._pending.maxlen:
      self._pending.append((ns, address, data))
    else:
      self._reset_motion()

  def _distance_at(self, ns):
    if not self._motion or ns < self._motion[0].ns:
      return None
    following = self._motion[-1]
    for sample in reversed(self._motion):
      if sample.ns == ns:
        return sample.distance
      if sample.ns < ns:
        return sample.distance + (following.distance - sample.distance) * (ns - sample.ns) / (following.ns - sample.ns)
      following = sample
    return None

  def _consume(self, ns, address, data):
    distance = self._distance_at(ns)
    if distance is None:
      return
    if address == ROAD:
      road = Road(ns, data[0] & 7, data[0] >> 3 & 7)
      previous = self._road
      self._road = road
      if road.fork or road.link not in PREVIEW_LINKS or (
        previous is not None and (previous.fork or previous.link != road.link or ns - previous.ns > ROAD_TIMEOUT_NS)
      ):
        # Avoid carrying a pre-fork profile through a road/path transition.
        self._preview_curves.clear()
      if (self._preview_fork is not None and road.link == 2 and previous is not None
          and (previous.link, previous.fork) in ((0, 1), (1, 2)) and ns - previous.ns <= ROAD_TIMEOUT_NS
          and abs(distance - self._preview_fork) <= ENTRY_MATCH_M):
        self._preview_entered_fork = self._preview_fork
        self._preview_fork = None
      if road.link == 2 and previous and previous.link == 1 and previous.fork == 2 and ns - previous.ns <= ROAD_TIMEOUT_NS:
        if self._exit is not None and abs(distance - self._exit) <= ENTRY_MATCH_M:
          self._entered = ns
      elif road.link != 2:
        self._entered = self._last_camera_ns = None
      return

    bits = int.from_bytes(data, 'little')
    offset, path = bits & 8191, bits >> 13 & 63
    if address == SEGMENT:
      key = (path, bits >> 22 & 3)
      if offset == 8191 or key not in ((8, 0), (8, 1), (0, 2)):
        if offset != 8191 and path in (0, 8):
          self._preview_route_ns = None
          self._preview_curves.clear()
        return
      if key != self._route_key:
        self._clear_intent()
        self._exits.clear()
        self._curves.clear()
        self._preview_curves.clear()
        self._route_key = key
      if key != (8, 1):
        self._clear_preview_fork()
      self._preview_route_ns = ns if key == (8, 1) else None
      return
    if self._route_key != (8, 1) or path != 8 or not 0 <= offset <= 2500:
      return
    kind, code = bits >> 53 & 31, bits >> 33 & 1023
    span = (bits >> 23 & 1023) * 2
    row = Profile(ns, distance + offset, span, code)
    if kind == 16 and code == 1 and 10 <= span <= 250:
      self._remember(self._exits, row)
    elif kind == 1 and 10 <= span <= 250 and 55 <= 3.8 * (511 - code) <= 300:
      self._remember(self._curves, row)
    if (not self.preview_missed_fork and kind == 1 and 10 <= span <= 250 and 0 < code < 1023 and 25 <= 3.8 * abs(code - 511) < 800
        and self._preview_route_ns is not None and 0 <= ns - self._preview_route_ns <= ROUTE_TIMEOUT_S * NS
        and self._road is not None and self._road.link in PREVIEW_LINKS and not self._road.fork
        and 0 <= ns - self._road.ns <= ROAD_TIMEOUT_NS):
      self._remember(self._preview_curves, row)

  @staticmethod
  def _remember(rows, row):
    for i, old in enumerate(rows):
      if old.code == row.code and abs(old.anchor - row.anchor) <= 3:
        rows[i] = row
        return
    rows.append(row)

  @staticmethod
  def _paired_fork(candidate):
    if (not candidate or candidate['marker'] != 169 or candidate['path'] != 8 or candidate['direction'] != 'right'
        or not 4. <= candidate['angleDeg'] <= 45. or candidate['routeBit'] != 1 or candidate['routeStateAtReception'] != 1
        or not 0 <= candidate['ageS'] <= FORK_TIMEOUT_S or not 0 <= candidate['remainingM'] <= FORK_LOOKAHEAD_M):
      return False
    alternatives = candidate['alternatives']
    return len(alternatives) == 1 and (alternatives[0]['marker'] == 73 and alternatives[0]['routeBit'] == 1
                                       and alternatives[0]['direction'] == 'straight' and alternatives[0]['child'] is not None)

  def _match_exit(self, now_ns, distance, shadow):
    starts = [r.anchor for r in self._exits if 0 <= now_ns - r.ns <= PROFILE_TIMEOUT_NS]
    forks = [distance + row['remainingM'] for row in (shadow['candidate'], *shadow['otherTurns']) if self._paired_fork(row)]
    matches = [fork for fork in forks if any(abs(fork - start) <= EXIT_MATCH_M for start in starts)]
    if not matches or max(matches) - min(matches) > 15:
      return None
    return min(matches)

  @staticmethod
  def _curve_kph(radius, radii=CURVE_RADII, speeds=CURVE_SPEEDS):
    if radius >= radii[0]:
      return speeds[0]
    for i, lower in enumerate(radii[1:], start=1):
      if radius >= lower:
        # The source table is linear in curvature, not radius.
        fraction = (1 / radius - 1 / radii[i - 1]) / (1 / lower - 1 / radii[i - 1])
        return speeds[i - 1] + fraction * (speeds[i] - speeds[i - 1])
    return speeds[-1]

  def _track_preview_fork(self, distance, shadow):
    # Path 8 can contain both branches. Keep the nearest fork position after its
    # stubs expire so an unchanged route heartbeat cannot reintroduce its curves.
    if self._preview_fork is not None and distance > self._preview_fork + PASSED_TOLERANCE_M:
      self._preview_curves.clear()
      self.preview_missed_fork = True
      return
    for row in (shadow.get('candidate'), shadow.get('nearestStub'), *shadow.get('otherTurns', ())):
      if not (row and row['path'] == 8 and row['alternatives'] and 0 <= row['remainingM'] <= PREVIEW_MAX_DISTANCE_M):
        continue
      anchor = distance + row['remainingM']
      if self._preview_entered_fork is not None and abs(anchor - self._preview_entered_fork) <= PASSED_TOLERANCE_M:
        continue
      if self._preview_fork is None or anchor < self._preview_fork:
        self._preview_fork = anchor

  def preview_speed_cap(self, now_ns, shadow, *, enabled, decel_rate, minimum_kph):
    """EV4-style distance envelope for K8 on the current route, outside unresolved forks."""
    if (self.preview_missed_fork or self._route_key != (8, 1) or not self._motion
        or not 0 <= now_ns - self._motion[-1].ns <= MOTION_TIMEOUT_NS):
      return None
    sample = self._motion[-1]
    distance = sample.distance + sample.speed * (now_ns - sample.ns) / NS
    self._track_preview_fork(distance, shadow)
    road = self._road
    if not (enabled and not self.preview_missed_fork and isfinite(decel_rate) and 0. < decel_rate <= 4.
            and isfinite(minimum_kph) and 0. < minimum_kph < 250.
            and self._preview_route_ns is not None and 0 <= now_ns - self._preview_route_ns <= ROUTE_TIMEOUT_S * NS
            and road is not None and road.link in PREVIEW_LINKS and not road.fork
            and 0 <= now_ns - road.ns <= ROAD_TIMEOUT_NS):
      return None
    outer = distance + PREVIEW_MAX_DISTANCE_M
    if self._preview_fork is not None:
      outer = min(outer, self._preview_fork)
    nearby = [r for r in self._preview_curves if 0 <= now_ns - r.ns <= PROFILE_TIMEOUT_NS
              and distance <= r.anchor + r.span and r.anchor <= outer
              and (self._preview_fork is None or r.anchor + r.span <= self._preview_fork)]
    decel_rate = min(decel_rate, PREVIEW_DECEL_LIMIT)
    caps = []
    for row in nearby:
      radius = 3.8 * abs(row.code - 511)
      # Tight bends and short map knots need nearby evidence of the same sign.
      # Repeated copies and isolated corner nodes do not count as a second point.
      if (row.span < 40 or radius < 135) and not any(
        5 <= abs(row.anchor - other.anchor) <= 100 and (row.code - 511) * (other.code - 511) > 0
        and .5 <= abs(other.code - 511) / abs(row.code - 511) <= 2 for other in nearby
      ):
        continue
      target = max(minimum_kph, self._curve_kph(radius, PREVIEW_RADII, PREVIEW_SPEEDS)) / 3.6
      braking_distance = max(0., row.anchor - distance - PREVIEW_TARGET_LEAD_S * target)
      caps.append(3.6 * sqrt(target**2 + 2 * decel_rate * braking_distance))
    result = min(caps, default=250.)
    return result if result < 250. else None

  def _curve_cap(self, now_ns, distance, decel_rate):
    nearby = [(r, 3.8 * (511 - r.code)) for r in self._curves if 0 <= now_ns - r.ns <= PROFILE_TIMEOUT_NS
              and self._exit + 12 <= r.anchor <= self._exit + RAMP_LOOKAHEAD_M]
    available = []
    for row, radius in nearby:
      if distance > row.anchor + row.span:
        continue
      # Adjacent right-curvature samples guard against an isolated erroneous radius.
      if not any(5 <= abs(row.anchor - other.anchor) <= 48 and .5 <= other_radius / radius <= 2
                 for other, other_radius in nearby):
        continue
      target = self._curve_kph(radius) / 3.6
      distance_to_brake = max(0., row.anchor - distance - 2 * target)
      available.append(3.6 * sqrt(target**2 + 2 * decel_rate * distance_to_brake))
    return min(available, default=None)

  def speed_cap(self, now_ns, shadow, *, enabled, manual_right, manual_left, camera_right, ego_kph, decel_rate):
    if not enabled:
      self._clear_intent()
      return None
    route_age = shadow.get('routeAgeS')
    if self._route_key != (8, 1) or shadow.get('routeState') != 1 or route_age is None or not 0 <= route_age <= ROUTE_TIMEOUT_S:
      self._clear_intent()
      return None
    road = self._road
    if (manual_left or not isfinite(ego_kph) or not isfinite(decel_rate) or not 0. < decel_rate <= 4.
        or not self._motion or not 0 <= now_ns - self._motion[-1].ns <= MOTION_TIMEOUT_NS
        or road is None or not 0 <= now_ns - road.ns <= ROAD_TIMEOUT_NS):
      self._clear_intent()
      return None

    sample = self._motion[-1]
    distance = sample.distance + sample.speed * (now_ns - sample.ns) / NS
    if road.link == 1 and road.fork == 2:
      match = self._match_exit(now_ns, distance, shadow)
      if match is None or (self._exit is not None and abs(match - self._exit) > 15):
        self._clear_intent()
        return None
      self._exit = match
      if not manual_right:
        return None
    elif (road.link == 2 and self._exit is not None and self._entered is not None
          and 0 <= now_ns - self._entered <= RAMP_HOLD_NS and -ENTRY_MATCH_M <= distance - self._exit <= RAMP_LOOKAHEAD_M):
      if distance < self._exit:
        return None
      if camera_right and (distance - self._exit <= ENTRY_CONFIRM_M or self._last_camera_ns is not None):
        self._last_camera_ns = now_ns
      if self._last_camera_ns is None or now_ns - self._last_camera_ns > CAMERA_HOLD_NS:
        return None
    else:
      self._clear_intent()
      return None
    return self._curve_cap(now_ns, distance, decel_rate)
