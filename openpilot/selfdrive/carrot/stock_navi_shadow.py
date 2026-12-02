"""Record tentative K8 navigation decisions from past CAN and motion only."""

from collections import deque
from math import isfinite
from typing import NamedTuple

from openpilot.selfdrive.carrot.server.services.stock_navi_probe import (
  CHILD_MATCH_NS, CHILD_SEGMENT, COPY_WINDOW_NS, MOTION_GAP_NS, NATIVE_ADDRESSES, NS,
  PADDING, PAIR_DISTANCE_M, PARENT_PATH, POSITION, ROUTE_FRESH_NS, SEGMENT, STUB,
  _Frame, _find_primary, _stub_row, _valid_frame,
)


MAX_OBSERVATIONS = 64
MAX_MOTION_SAMPLES = 128
MAX_CANDIDATE_DISTANCE_M = 2500
MAX_CANDIDATE_AGE_NS = 300 * NS
MOTION_STALE_NS = 200_000_000
PASSED_TOLERANCE_M = 5


class _Motion(NamedTuple):
  ns: int
  speed: float
  distance: float


class _Observation(NamedTuple):
  frame: _Frame
  anchor: float


class _Candidate(NamedTuple):
  observation: _Observation
  route_state: int | None
  alternatives: list[_Observation]


class StockNaviShadow:
  """Produce bounded log evidence. Even a paired result represents road geometry."""

  def __init__(self):
    self.reset()

  def reset(self):
    self._motion = deque(maxlen=MAX_MOTION_SAMPLES)
    self._pending = deque()
    self._latest = {}
    self._route = None
    self._position = None
    self._children = deque(maxlen=MAX_OBSERVATIONS)
    self._candidates = deque(maxlen=MAX_OBSERVATIONS)
    self._last_can_ns = None

  def update_motion(self, ns, speed, valid):
    previous = self._motion[-1] if self._motion else None
    if ns >= 0 and previous is not None and ns < previous.ns:
      return
    if ns < 0 or not valid or not isfinite(speed) or not -0.01 <= speed <= 100:
      self.reset()
      return
    # K8 reports small negative vEgo estimates while stopped in Drive.
    speed = max(0.0, speed)
    if previous is not None and ns == previous.ns:
      return
    if previous is not None and ns - previous.ns > MOTION_GAP_NS:
      self.reset()
      previous = None
    distance = previous.distance + (speed + previous.speed) * (ns - previous.ns) / (2 * NS) if previous else 0.0
    self._motion.append(_Motion(ns, speed, distance))
    while self._pending and self._pending[0].ns <= ns:
      self._consume(self._pending.popleft())

  def update_frame(self, ns, address, bus, data):
    if (ns < 0 or bus != 0 or address not in NATIVE_ADDRESSES or len(data) != 8 or data == PADDING
        or self._last_can_ns is not None and ns < self._last_can_ns):
      return
    frame = _Frame(ns, address, int.from_bytes(data, "little"))
    if not _valid_frame(frame):
      return
    if self._motion and ns <= self._motion[-1].ns:
      self._consume(frame)
    else:
      if len(self._pending) >= MAX_OBSERVATIONS:
        self.reset()
      self._pending.append(frame)
    self._last_can_ns = ns

  def _distance_at(self, ns):
    if not self._motion or ns < self._motion[0].ns:
      return None
    next_sample = self._motion[-1]
    for sample in reversed(self._motion):
      if sample.ns == ns:
        return sample.distance
      if sample.ns < ns:
        fraction = (ns - sample.ns) / (next_sample.ns - sample.ns)
        return sample.distance + fraction * (next_sample.distance - sample.distance)
      next_sample = sample
    return None

  def _consume(self, frame):
    distance = self._distance_at(frame.ns)
    if distance is None:
      return
    previous = self._latest.get(frame.address)
    copied = previous is not None and previous.bits == frame.bits and frame.ns - previous.ns <= COPY_WINDOW_NS
    self._latest[frame.address] = frame
    if frame.address == SEGMENT:
      if not copied and (frame.state == 2 or self._route is not None and frame.state != self._route.state):
        self._candidates.clear()
        self._children.clear()
      self._route = frame
      return
    if frame.address == POSITION:
      self._position = frame
      return
    if copied or frame.offset > MAX_CANDIDATE_DISTANCE_M:
      return

    observation = _Observation(frame, distance + frame.offset)
    if frame.address == CHILD_SEGMENT:
      self._children.append(observation)
    elif frame.marker == 169:
      route_state = self._route.state if self._route_is_fresh(frame.ns) else None
      self._candidates.append(_Candidate(observation, route_state, []))
    else:
      primaries = [(item.observation.frame.ns, item.observation.anchor, item) for item in self._candidates]
      pair = _find_primary(primaries, frame.ns, observation.anchor)
      if pair is not None:
        alternatives = pair[1].alternatives
        if len(alternatives) < 3:
          alternatives.append(observation)

  def _route_is_fresh(self, ns):
    return self._route is not None and self._route.path == PARENT_PATH and 0 <= ns - self._route.ns <= ROUTE_FRESH_NS

  def _child_row(self, observation, now_ns):
    if observation.frame.marker != 73:
      return None
    for child in reversed(self._children):
      if (child.frame.ns <= now_ns and abs(child.frame.ns - observation.frame.ns) <= CHILD_MATCH_NS
          and child.frame.attributes == observation.frame.attributes
          and abs(child.anchor - observation.anchor) <= PAIR_DISTANCE_M):
        return {"offsetM": child.frame.offset, "attributes": child.frame.attributes,
                "residualM": round(abs(child.anchor - observation.anchor), 2),
                "ageS": round((now_ns - child.frame.ns) / NS, 3)}
    return None

  def _candidate_row(self, candidate, now_ns, distance):
    observation = candidate.observation
    remaining = max(0.0, observation.anchor - distance)
    alternatives = [
      _stub_row(alternate.frame, {
        "ageS": round((now_ns - alternate.frame.ns) / NS, 3),
        "residualM": round(abs(alternate.anchor - observation.anchor), 2),
        "child": self._child_row(alternate, now_ns),
      })
      for alternate in candidate.alternatives if alternate.frame.ns <= now_ns
    ]
    return _stub_row(observation.frame, {
      "ageS": round((now_ns - observation.frame.ns) / NS, 3),
      "remainingM": round(remaining, 1),
      "routeStateAtReception": candidate.route_state,
      "uncertainty": "road_geometry_only",
      "alternatives": alternatives,
    })

  def snapshot(self, now_ns):
    route = self._route if self._route is not None and self._route.ns <= now_ns else None
    result = {"timestampNs": now_ns, "status": "no_motion", "routeState": route.state if route else None,
              "routeAgeS": round((now_ns - route.ns) / NS, 3) if route else None, "candidate": None,
              "nearestStub": None, "candidateCount": 0, "otherTurns": [], "positionLaneCode": None}
    if not self._motion or not 0 <= now_ns - self._motion[-1].ns <= MOTION_STALE_NS:
      return result
    latest = self._motion[-1]
    distance = latest.distance + latest.speed * (now_ns - latest.ns) / NS
    observations = [
      item for item in self._candidates
      if 0 <= now_ns - item.observation.frame.ns <= MAX_CANDIDATE_AGE_NS
      and item.observation.anchor >= distance - PASSED_TOLERANCE_M
    ]
    observations.sort(key=lambda item: (item.observation.anchor, -item.observation.frame.ns))
    turns = [item for item in observations if (item.observation.frame.bits >> 40) & 255]
    nearest = observations[0] if observations else None
    candidate = turns[0] if turns else nearest
    row = self._candidate_row(candidate, now_ns, distance) if candidate else None
    position = self._position
    if position is not None and 0 <= now_ns - position.ns <= ROUTE_FRESH_NS:
      result["positionLaneCode"] = (position.bits >> 59) & 7
    result.update(candidate=row,
                  nearestStub=self._candidate_row(nearest, now_ns, distance) if nearest and nearest != candidate else None,
                  candidateCount=len(observations),
                  otherTurns=[self._candidate_row(item, now_ns, distance) for item in turns[1:3]])
    result["status"] = self._status(route, now_ns, row)
    return result

  def _status(self, route, now_ns, row):
    if route is None:
      return "route_unknown"
    if route.state == 2:
      return "route_reset"
    if route.state != 1:
      return "route_inactive"
    if not self._route_is_fresh(now_ns):
      return "route_stale"
    if row is None:
      return "no_candidate"
    if row["direction"] == "straight":
      return "straight"
    if row["routeStateAtReception"] != 1 or row["routeBit"] != 1:
      return "candidate_without_route"
    matched = [alt for alt in row["alternatives"] if alt["marker"] == 73 and alt["routeBit"] == 1 and alt["child"] is not None]
    return "ready" if len(matched) == 1 else "unpaired"
