"""Interpret recorded K8 navigation CAN as uncertain road geometry."""

from bisect import bisect_left, bisect_right
from collections import Counter, defaultdict
from datetime import datetime, timedelta, timezone
from math import isfinite
from typing import NamedTuple

from .stock_navi_ev4 import decode_ev4_tbt


K8_FINGERPRINT = "KIA_K8_HEV_1ST_GEN"
SUPPORTED_FINGERPRINTS = {K8_FINGERPRINT, "KIA_EV4", "KIA_PV5"}
POSITION, SEGMENT, STUB, CHILD_SEGMENT = 0x4B4, 0x4B9, 0x4BF, 0x4C1
NATIVE_ADDRESSES = {POSITION, SEGMENT, STUB, CHILD_SEGMENT}
WRAPPED_STUB, TBT = 0x09A, 0x2A3
TRANSPORT_ROLES = {
  (0x092, 16): "position", (0x363, 16): "position",
  (0x093, 24): "profile", (0x099, 24): "segment", (0x094, 32): "shortProfile",
  (0x098, 16): "ramp", (WRAPPED_STUB, 24): "stub", (0x364, 16): "roadInfo",
  (0x380, 24): "warning", (TBT, 24): "tbt", (TBT, 32): "camera",
}
TRANSPORT_ADDRESSES = {address for address, _ in TRANSPORT_ROLES}
OBSERVED_ADDRESSES = NATIVE_ADDRESSES | TRANSPORT_ADDRESSES
PARENT_PATH, CHILD_PATH = 8, 9
STUB_TYPES = {1, 73, 169}
PADDING = b"\xff" * 8
MAX_ITEMS = 240
NS = 1_000_000_000
MOTION_GAP_NS = 600_000_000
ROUTE_FRESH_NS = 2 * NS
COPY_WINDOW_NS = 200_000_000
PAIR_DISTANCE_M = 8.0
PAIR_MIN_NS, PAIR_MAX_NS = 320_000_000, 1_270_000_000
CHILD_MATCH_NS = 8 * NS
KST = timezone(timedelta(hours=9))


class _Frame(NamedTuple):
  ns: int
  address: int
  bits: int

  @property
  def offset(self):
    return self.bits & 8191

  @property
  def path(self):
    return (self.bits >> 13) & 63

  @property
  def state(self):
    return (self.bits >> 22) & 3

  @property
  def marker(self):
    return (self.bits >> 24) & 255

  @property
  def attributes(self):
    return (self.bits >> (48 if self.address == STUB else 32)) & 255


def _read_events(events, *, include_2a3):
  frames, motion = [], []
  wrapped_stubs, tbt_packets = [], []
  transport = Counter()
  last_wrapped = {}
  fingerprints = set()
  wall_offsets = []
  first_ns = last_ns = None
  for event in events:
    ns, service = int(event.logMonoTime), event.which()
    if ns < 0:
      continue
    # rlog can prepend cached metadata from before the first selected segment.
    if service in ("can", "carState"):
      first_ns = ns if first_ns is None else min(first_ns, ns)
      last_ns = ns if last_ns is None else max(last_ns, ns)
    valid = getattr(event, "valid", True)
    if service == "carParams" and valid:
      fingerprint = str(event.carParams.carFingerprint)
      if fingerprint:
        fingerprints.add(fingerprint)
    elif service == "clocks" and valid:
      # Ignore a boot clock before UTC has been initialized.
      wall = int(event.clocks.wallTimeNanos)
      if 1_577_836_800 * NS <= wall < 4_102_444_800 * NS:
        wall_offsets.append(wall - ns)
    elif service == "carState":
      state = event.carState
      speed = float(state.vEgo)
      gear = str(state.gearShifter)
      # A reversed or unknown speed cannot build a forward road horizon.
      known = valid and state.canValid and isfinite(speed) and 0 <= speed <= 100
      motion.append((ns, speed if known and gear not in {"reverse", "unknown"} else None))
    elif service == "can" and valid:
      for msg in event.can:
        address = msg.address
        if address not in OBSERVED_ADDRESSES:
          continue
        bus = msg.src
        if bus not in (0, 1, 2):
          continue
        payload = bytes(msg.dat)
        size = len(payload)
        if address == TBT:
          if include_2a3 and size <= 64:
            transport[address, bus, size] += 1
            if bus == 0 and size == 24:
              tbt_packets.append((ns, payload))
        elif address in TRANSPORT_ADDRESSES and 0 < size <= 64:
          transport[address, bus, size] += 1
          if address == WRAPPED_STUB and size == 24:
            # EV4's wrapper places the eight common STUB bytes at offset eight.
            bits = int.from_bytes(payload[8:16], "little")
            frame = _Frame(ns, STUB, bits)
            previous = last_wrapped.get(bus)
            last_wrapped[bus] = frame
            if frame.offset != 8191 and (previous is None or bits != previous.bits or ns - previous.ns > COPY_WINDOW_NS):
              wrapped_stubs.append((bus, frame))
        if bus != 0 or address not in NATIVE_ADDRESSES:
          continue
        if size != 8 or payload == PADDING:
          continue
        frame = _Frame(ns, address, int.from_bytes(payload, "little"))
        if _valid_frame(frame):
          frames.append(frame)

  fingerprint = next(iter(fingerprints)) if len(fingerprints) == 1 else None
  wall_offset = None
  if len(wall_offsets) >= 2 and max(wall_offsets) - min(wall_offsets) <= 250_000_000:
    wall_offset = (min(wall_offsets) + max(wall_offsets)) // 2
  transport_rows = [
    {"address": f"0x{address:03X}", "bus": bus, "dlc": size, "count": count,
     "role": TRANSPORT_ROLES.get((address, size), "observed")}
    for (address, bus, size), count in sorted(transport.items())
  ]
  return (sorted(frames, key=lambda frame: frame.ns), motion, fingerprint, first_ns, last_ns, wall_offset,
          transport_rows, wrapped_stubs, tbt_packets)


def _valid_frame(frame):
  if frame.offset == 8191:
    return False
  if frame.address == POSITION:
    return frame.path in (PARENT_PATH, PARENT_PATH + 32)
  if frame.address == SEGMENT:
    return (frame.path == PARENT_PATH and frame.state in (0, 1)) or (frame.path == 0 and frame.state == 2)
  if frame.address == CHILD_SEGMENT:
    return frame.path == CHILD_PATH and frame.state in (0, 1)
  return frame.path == PARENT_PATH and frame.marker in STUB_TYPES


class _DistanceTrack:
  def __init__(self, motion):
    self.times = []
    self.points = []
    self.spans = []
    self.bounds = []
    self.last_observation_ns = max((ns for ns, _ in motion), default=None)
    previous = None
    position = 0.0
    for ns, speed in sorted(dict(motion).items()):
      if speed is None:
        previous = None
        continue
      if previous is None or ns - previous[0] > MOTION_GAP_NS:
        self.bounds.append([len(self.times), len(self.times) + 1])
      else:
        position += (previous[1] + speed) * (ns - previous[0]) / (2 * NS)
        self.bounds[-1][1] += 1
      self.times.append(ns)
      self.points.append(position)
      self.spans.append(len(self.bounds) - 1)
      previous = (ns, speed)

  def at(self, ns):
    right = bisect_left(self.times, ns)
    if right < len(self.times) and self.times[right] == ns:
      return self.points[right], self.spans[right]
    left = right - 1
    if left < 0 or right == len(self.times) or self.spans[left] != self.spans[right]:
      return None
    t = (ns - self.times[left]) / (self.times[right] - self.times[left])
    return self.points[left] + t * (self.points[right] - self.points[left]), self.spans[left]

  def when(self, position, span, earliest_ns):
    start, end = self.bounds[span]
    earliest = bisect_left(self.times, earliest_ns, start, end)
    next_index = bisect_left(self.points, position, earliest, end)
    if next_index >= end:
      return None
    if self.points[next_index] == position or next_index == start:
      # The caller knows its own interpolated position at reception.
      return self.times[next_index]
    before = next_index - 1
    t = (position - self.points[before]) / (self.points[next_index] - self.points[before])
    return round(self.times[before] + t * (self.times[next_index] - self.times[before]))


def _timing(ns, first_ns, wall_offset):
  kst = datetime.fromtimestamp((ns + wall_offset) / NS, KST).isoformat(timespec="milliseconds") if wall_offset is not None else None
  return {"seconds": round((ns - first_ns) / NS, 3), "kst": kst}


def _direction(angle):
  if angle == 0:
    return "straight"
  return "left" if angle < 0 else "right"


def _stub_row(frame, evidence):
  unit = (frame.bits >> 40) & 255
  angle = (unit - 256 if unit >= 128 else unit) * 1.40625
  return {**evidence, "marker": frame.marker, "path": frame.path, "angleDeg": angle, "direction": _direction(angle),
          "offsetM": frame.offset, "routeBit": (frame.bits >> 35) & 1, "laneFowRaw": frame.attributes}


def _timeline(frames, track, first_ns, last_ns, wall_offset):
  lanes, states, children, stubs = [], [], [], []
  latest_packets = {}
  current_state = None
  state_time = None
  last_lane = None
  last_lane_time = None
  last_lane_span = None
  stops = []
  epoch = 0
  for frame in frames:
    ns, address, bits = frame
    previous = latest_packets.get(address)
    latest_packets[address] = (ns, bits)
    copied = previous is not None and bits == previous[1] and ns - previous[0] <= COPY_WINDOW_NS
    if address == SEGMENT:
      new_state = (frame.path, frame.state)
      if not copied and (frame.state == 2 or current_state is not None and new_state != current_state):
        stops.append(ns)
        epoch += 1
      if not copied and new_state != current_state:
        states.append({**_timing(ns, first_ns, wall_offset), "path": frame.path, "state": frame.state, "offsetM": frame.offset})
      current_state, state_time = new_state, ns
    elif address == POSITION:
      code = (bits >> 59) & 7
      context = track.at(ns)
      span = context[1] if context is not None else None
      if code != last_lane or span != last_lane_span or last_lane_time is None or ns - last_lane_time > ROUTE_FRESH_NS:
        lanes.append({**_timing(ns, first_ns, wall_offset), "code": code})
      last_lane, last_lane_time, last_lane_span = code, ns, span
    elif not copied:
      context = track.at(ns)
      anchor, span = (context[0] + frame.offset, context[1]) if context is not None else (None, None)
      route_state = current_state[1] if current_state is not None and current_state[0] == frame.path and ns - state_time <= ROUTE_FRESH_NS else None
      evidence = (frame, epoch, span, anchor, route_state)
      (children if address == CHILD_SEGMENT else stubs).append(evidence)

  children_by_epoch = defaultdict(list)
  children_rows = []
  for frame, epoch, span, anchor, _ in children:
    children_by_epoch[(epoch, span)].append((frame, anchor))
    children_rows.append({**_timing(frame.ns, first_ns, wall_offset), "path": frame.path, "state": frame.state,
                          "offsetM": frame.offset, "attributes": frame.attributes})
  candidates, unpaired = [], []
  primaries_by_epoch = defaultdict(list)
  end_odo = track.at(last_ns) if last_ns is not None else None
  if (end_odo is None and track.times and track.times[-1] == track.last_observation_ns
      and last_ns - track.times[-1] <= 200_000_000):
    end_odo = (track.points[-1], track.spans[-1])
  for frame, epoch, span, anchor, route_state in stubs:
    row = _stub_row(frame, _timing(frame.ns, first_ns, wall_offset))
    key = (epoch, span)
    if frame.marker == 169:
      target = None
      if anchor is not None:
        target = frame.ns if frame.offset == 0 else track.when(anchor, span, frame.ns)
      cutoff = stops[epoch] if epoch < len(stops) else None
      if cutoff is not None and target is not None and target >= cutoff:
        target = None
      remaining = None
      if cutoff is None and end_odo is not None and span == end_odo[1] and anchor is not None:
        remaining = round(max(0.0, anchor - end_odo[0]), 1)
      row.update(anchorM=round(anchor, 1) if anchor is not None else None, routeState=route_state,
                 estimatedSeconds=round((target - first_ns) / NS, 3) if target is not None else None,
                 estimatedRemainingM=remaining, uncertainty="road_geometry_only", quality="unpaired", alternatives=[])
      candidates.append(row)
      if anchor is not None:
        primaries_by_epoch[key].append((frame.ns, anchor, row))
      continue
    row.update(residualM=None, path9Match=None)
    pair = _find_primary(primaries_by_epoch[key], frame.ns, anchor) if anchor is not None else None
    if pair is None:
      unpaired.append(row)
      continue
    residual, primary = pair
    if len(primary["alternatives"]) >= len(STUB_TYPES):
      unpaired.append(row)
      continue
    if frame.marker == 73:
      row["path9Match"] = _matches_child(children_by_epoch[key], frame, anchor)
    row["residualM"] = round(residual, 2)
    primary["quality"] = "paired"
    primary["alternatives"].append(row)
  return lanes, states, children_rows, candidates, unpaired


def _find_primary(primaries, ns, anchor):
  best = None
  for seen, point, row in reversed(primaries):
    age = ns - seen
    if age > PAIR_MAX_NS:
      break
    residual = abs(anchor - point)
    if age >= PAIR_MIN_NS and residual <= PAIR_DISTANCE_M and (best is None or residual < best[0]):
      best = (residual, row)
  return best


def _matches_child(children, alternative, anchor):
  for frame, point in children:
    if point is not None and frame.attributes == alternative.attributes and abs(frame.ns - alternative.ns) <= CHILD_MATCH_NS:
      if abs(point - anchor) <= PAIR_DISTANCE_M:
        return True
  return None


def _tbt_rows(packets, first_ns, wall_offset):
  rows = []
  last = None
  last_ns = None
  for ns, payload in sorted(packets, key=lambda packet: packet[0]):
    decoded = decode_ev4_tbt(payload)
    if decoded is not None and (decoded != last or ns - last_ns > ROUTE_FRESH_NS):
      rows.append({**_timing(ns, first_ns, wall_offset), **decoded})
    last, last_ns = decoded, ns
  return rows


def probe_stock_navi(events, *, max_items=180, include_2a3=True):
  """Return bounded JSON records from a finite iterable of cereal log events.

  Times are relative to the first CAN or carState event. Estimates use forward
  vehicle speed only across observed, continuous motion. A matched fork is
  still map geometry and cannot confirm the screen's maneuver or lane choice.
  """
  limit = max(1, min(MAX_ITEMS, int(max_items)))
  (frames, motion, fingerprint, first_ns, last_ns, wall_offset,
   transport, wrapped_stubs, tbt_packets) = _read_events(events, include_2a3=include_2a3)
  supported = fingerprint in SUPPORTED_FINGERPRINTS
  collections = (
    _timeline(frames, _DistanceTrack(motion), first_ns, last_ns, wall_offset)
    if fingerprint == K8_FINGERPRINT and first_ns is not None else ([], [], [], [], [])
  )
  wrapped_rows = [
    _stub_row(frame, {**_timing(frame.ns, first_ns, wall_offset), "bus": bus})
    for bus, frame in sorted(wrapped_stubs, key=lambda entry: entry[1].ns) if supported
  ]
  keys = ("laneChanges", "routeStates", "contexts", "candidates", "unpairedAlternatives", "wrappedStubs", "ev4Tbt")
  collections = (*collections, wrapped_rows, _tbt_rows(tbt_packets, first_ns, wall_offset) if supported else [])
  counts = {key: len(rows) for key, rows in zip(keys, collections, strict=True)}
  return {
    "supported": supported, "vehicleFingerprint": fingerprint,
    "durationSeconds": round((last_ns - first_ns) / NS, 3) if first_ns is not None else 0.0,
    "transport": transport,
    **{key: rows[:limit] for key, rows in zip(keys, collections, strict=True)},
    "counts": counts, "truncated": any(n > limit for n in counts.values()),
  }
