"""Distance-based preview of curves on the K8 stock navigation map horizon."""

from collections import deque
from math import isfinite, sqrt
from typing import NamedTuple

from openpilot.selfdrive.carrot.curve_speed import NO_LIMIT_KPH, TARGET_LAT_ACCEL
from openpilot.selfdrive.carrot.server.services.stock_navi_probe import COPY_WINDOW_NS, MOTION_GAP_NS, NS, PADDING, SEGMENT, STUB
from openpilot.selfdrive.carrot.stock_curve_forks import StockCurveForks
from openpilot.selfdrive.carrot.stock_navi_shadow import MAX_CANDIDATE_DISTANCE_M


ROAD, PROFILE, BRANCH_PROFILE = 0x4A3, 0x4BA, 0x4DC
CURVE_ADDRESSES = frozenset((ROAD, PROFILE, BRANCH_PROFILE, SEGMENT, STUB))
ROAD_TIMEOUT_NS = 2 * NS
ROUTE_TIMEOUT_NS = 90 * NS
PROFILE_TIMEOUT_NS = 240 * NS
MOTION_TIMEOUT_NS = 200_000_000
CLEAR_LINKS = (1, 2, 3, 5)
MAX_DECEL = 0.8
TARGET_LEAD_S = 3.0


class Motion(NamedTuple):
  ns: int
  speed: float
  distance: float


class Road(NamedTuple):
  ns: int
  link: int
  fork: int


class Profile(NamedTuple):
  ns: int
  received_at: float
  anchor: float
  span: int
  code: int
  matched_child: bool = False

  @property
  def valid(self):
    return 0 < self.code < 1023 and self.radius >= 25 and 10 <= self.span <= 500

  @property
  def radius(self):
    # Empirical K8 encoding: 511 is the centre code, with opposite sides for left/right.
    return 3.8 * abs(self.code - 511)


class StockNaviCurve:
  def __init__(self):
    self._missed_ns = None
    self._reset()

  def _reset(self):
    self._missed_at = None
    self._motion = deque(maxlen=128)
    self._pending = deque(maxlen=32)
    self._last_frame = {}
    self._copies = {}
    self._road = None
    self._route = None
    self._route_ns = None
    self._refresh_since = None
    self._parents = []
    self._children = []
    self._forks = StockCurveForks()
    self._entered_fork = None

  def update_motion(self, ns, speed, valid):
    previous = self._motion[-1] if self._motion else None
    if ns < 0 or not valid or not isfinite(speed) or not -0.01 <= speed <= 100:
      self._reset()
      return
    if previous is not None and ns <= previous.ns:
      return
    if previous is not None and ns - previous.ns > MOTION_GAP_NS:
      self._reset()
      previous = None
    speed = max(0., speed)
    distance = previous.distance + (speed + previous.speed) * (ns - previous.ns) / (2 * NS) if previous else 0.
    self._motion.append(Motion(ns, speed, distance))
    # A reported source horizon is bounded in time and distance. Once past
    # both the split and its data, a new announcement can start a fresh horizon.
    if self._missed_ns is not None and (ns - self._missed_ns > PROFILE_TIMEOUT_NS
        or (self._missed_at is not None and distance - self._missed_at > MAX_CANDIDATE_DISTANCE_M)):
      self._missed_ns = None
      self._parents.clear()
      self._children.clear()
    if previous is not None and self._forks.crossed(previous.distance, distance, self._entered_fork):
      self._missed_ns, self._missed_at = ns, distance
      self._parents.clear()
    while self._pending and self._pending[0][0] <= ns:
      self._consume(*self._pending.popleft())

  def update_frame(self, ns, address, bus, data):
    if ns < 0 or bus != 0 or address not in CURVE_ADDRESSES or len(data) != 8 or data == PADDING:
      return
    previous = self._last_frame.get(address)
    if previous is not None and ns < previous:
      return
    self._last_frame[address] = ns
    if self._motion and ns <= self._motion[-1].ns:
      self._consume(ns, address, data)
    elif len(self._pending) < self._pending.maxlen:
      self._pending.append((ns, address, data))
      if len(self._pending) > 1 and self._pending[-2][0] > ns:
        self._pending = deque(sorted(self._pending, key=lambda frame: frame[0]), maxlen=self._pending.maxlen)
    else:
      self._reset()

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

  def _clear_road(self, ns):
    road = self._road
    return road and road.link in CLEAR_LINKS and not road.fork and 0 <= ns - road.ns <= ROAD_TIMEOUT_NS

  def _clear_route(self, ns):
    if self._refresh_since is not None:
      return False
    return self._route is None or (self._route in ((8, 0), (8, 1)) and 0 <= ns - self._route_ns <= ROUTE_TIMEOUT_NS)

  def _update_route(self, ns, key):
    previous = self._route
    if key == (0, 2):
      self._parents.clear()
      if self._refresh_since is None:
        self._refresh_since = ns
      return
    valid = key in ((8, 0), (8, 1))
    fresh = self._route_ns is not None and ns - self._route_ns <= ROUTE_TIMEOUT_NS
    if not valid or key != previous or self._refresh_since is not None or not fresh:
      self._parents.clear()
      if (not valid or key != previous or not fresh or self._refresh_since is None
          or ns - self._refresh_since > ROAD_TIMEOUT_NS):
        self._children.clear()
    if valid and ((previous is not None and key != previous) or self._refresh_since is not None):
      self._missed_ns = None
      self._entered_fork = None
    # Keep split positions across brief horizon refreshes. A new path cannot establish
    # geometry on the far side of a split while we are physically approaching it.
    self._route, self._route_ns, self._refresh_since = key, ns, None

  def _consume(self, ns, address, data):
    distance = self._distance_at(ns)
    if distance is None:
      return
    if address == STUB:
      self._forks.update(ns, distance, data)
      return
    if address == ROAD:
      road = Road(ns, data[0] & 7, data[0] >> 3 & 7)
      previous, self._road = self._road, road
      fresh = previous is not None and 0 <= ns - previous.ns <= ROAD_TIMEOUT_NS
      if not self._clear_road(ns) or not fresh or (previous.link, previous.fork) != (road.link, road.fork):
        self._parents.clear()
      if not fresh:
        self._children.clear()
      if fresh and (road.link, road.fork) == (2, 0) and (previous.link, previous.fork) in ((0, 1), (1, 2)):
        near = self._forks.nearest_within(distance, 40)
        if near is not None:
          self._entered_fork = near
          self._missed_ns = None
      return

    bits = int.from_bytes(data, 'little')
    offset, path = bits & 8191, bits >> 13 & 63
    if address == SEGMENT:
      if offset != 8191 and path in (0, 8):
        self._update_route(ns, (path, bits >> 22 & 3))
      return
    if offset > MAX_CANDIDATE_DISTANCE_M or bits >> 53 & 31 != 1 or not self._clear_route(ns):
      return
    is_parent = address == PROFILE and path == 8
    if not is_parent and not (address == BRANCH_PROFILE and path == 9 and self._route is not None):
      return
    # Three identical packets are commonly broadcast in a burst; motion between
    # copies must not create a second map station or refresh the source lifetime.
    previous = self._copies.get(address)
    self._copies[address] = ns, data
    if previous and previous[1] == data and ns - previous[0] <= COPY_WINDOW_NS:
      return
    span, code = (bits >> 23 & 1023) * 2, bits >> 33 & 1023
    row = Profile(ns, distance, distance + offset, span, code)
    rows = self._parents if is_parent else self._children
    rows[:] = [p for p in rows if abs(p.anchor - row.anchor) > 3 and ns - p.ns <= PROFILE_TIMEOUT_NS]
    if not is_parent and not row.valid:
      return
    if is_parent:
      if self._missed_ns is not None or not self._clear_road(ns):
        return
      if (self._road.link == 2 and self._route is not None and offset <= 500 and 30 <= row.radius <= 120 and 80 <= span <= 500
          and any(0 < ns - c.ns <= PROFILE_TIMEOUT_NS and (c.code, c.span) == (code, span)
                  and abs(c.anchor - row.anchor) <= 35 for c in self._children)):
        row = row._replace(matched_child=True)
    rows.append(row)
    if len(rows) > 96:
      del rows[0]

  @staticmethod
  def _adjacent(first, second):
    # Offset and span are in metres. Allow for rounding and receipt-time drift,
    # but do not bridge overlapping alternatives or a gap between unrelated rows.
    return (second.anchor - first.anchor >= 5 and abs(second.anchor - (first.anchor + first.span)) <= 8
            and (first.code - 511) * (second.code - 511) > 0 and .5 <= second.radius / first.radius <= 2)

  def speed_cap(self, now_ns, *, enabled, sensitivity, decel_rate, minimum_kph, speed_ratio):
    if (not enabled or self._missed_ns is not None or not self._motion or not self._clear_route(now_ns) or not self._clear_road(now_ns)
        or not 0 <= now_ns - self._motion[-1].ns <= MOTION_TIMEOUT_NS
        or not all(isfinite(x) for x in (sensitivity, decel_rate, minimum_kph, speed_ratio))
        or sensitivity <= 0 or not 0 < decel_rate <= 4 or not 0 < minimum_kph < NO_LIMIT_KPH):
      return None
    sample = self._motion[-1]
    distance = sample.distance + sample.speed * (now_ns - sample.ns) / NS
    rows = sorted((p for p in self._parents if 0 <= now_ns - p.ns <= PROFILE_TIMEOUT_NS), key=lambda p: p.anchor)
    # A conflicting knot inside an interval invalidates that local stretch. Keep
    # malformed/straight reports in station order so a pair cannot skip over one.
    conflicts = set()
    covering = None
    for row in rows:
      if covering and covering.anchor + covering.span > row.anchor + 8:
        conflicts.update((covering, row))
      if 10 <= row.span <= 500 and (covering is None or row.anchor + row.span > covering.anchor + covering.span):
        covering = row
    confirmed = {p for p in rows if p.matched_child and p not in conflicts}
    usable_end = {p: self._forks.limit_end(now_ns, p.received_at, p.anchor, p.anchor + p.span) for p in rows}
    for first, second in zip(rows, rows[1:]):
      if (first.valid and second.valid and first not in conflicts and second not in conflicts
          and usable_end[first] == first.anchor + first.span and usable_end[second] is not None and self._adjacent(first, second)):
        confirmed.update((first, second))
    ratio = speed_ratio if .5 < speed_ratio <= 1.2 else 1.
    lateral = TARGET_LAT_ACCEL / min(3., max(.5, sensitivity))
    floor = max(5., minimum_kph) * ratio / 3.6
    cap = NO_LIMIT_KPH
    for row in confirmed:
      end = usable_end[row]
      if end is None or distance >= end:
        continue
      target = max(floor, sqrt(lateral * row.radius))
      runway = max(0., row.anchor - distance - TARGET_LEAD_S * target)
      cap = min(cap, 3.6 / ratio * sqrt(target**2 + 2 * min(MAX_DECEL, decel_rate) * runway))
    return cap if cap < NO_LIMIT_KPH else None
