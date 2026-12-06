"""Recently received stock-navigation PROSHORT curvature profiles and profile-calibrated tracking."""

from collections import deque
import math

from opendbc.can.dbc import DBC
from opendbc.can.parser import get_raw_value
from opendbc.car import structs as _car_structs
from opendbc.car.can_definitions import CanData
from opendbc.car.stock_can.profiles import NaviCurveProfile

_INVALID_GEARS = frozenset((
  _car_structs.CarState.GearShifter.reverse,
  _car_structs.CarState.GearShifter.park,
  _car_structs.CarState.GearShifter.unknown,
  "reverse", "park", "unknown",
))

MOTION_GAP_NS = 600_000_000
MAX_STORED_CURVES = 64
MAX_STORED_EXITS = 16
EXIT_LOOKAHEAD_M = 600.0
RAMP_FRWINFO_VALUES = (1, 2, 3, 4)
STUB_EXIT_BRANCH_TYPE = 0x49
NO_LIMIT_KPH = 250.0
PADDING_8 = b"\xff" * 8


class StockNaviCurves:
  def __init__(self, profile: NaviCurveProfile, dbc: DBC):
    self.profile = profile
    self.message = dbc.name_to_msg[profile.message]
    self._sigs = self.message.sigs
    self._msg_size = self.message.size
    self.addresses = frozenset(address for address, _ in profile.sources)
    self._sources = frozenset(profile.sources)
    self.last_frame: dict[tuple[int, int], tuple[int, bytes]] = {}
    self.latest: dict[tuple[int, int], dict[str, float | int]] = {}
    self.cleared: dict[tuple[int, int], tuple[int, int]] = {}
    self._events: deque[tuple[str, tuple[int, int], dict[str, float | int] | tuple[int, int]]] = deque(maxlen=64)
    self._version: int = 0

  def ingest_packet(self, timestamp: int, address: int, data: bytes, src: int, bus: int) -> None:
    if src == bus and address in self.addresses and len(data) == self._msg_size:
      self._read_profile(timestamp, address, data)

  def update(self, can_packets: list[tuple[int, list[CanData]]], bus: int) -> None:
    addrs = self.addresses
    size = self._msg_size
    for timestamp, frames in can_packets:
      for address, data, src in frames:
        if src == bus and address in addrs and len(data) == size:
          self._read_profile(timestamp, address, data)

  def _read_profile(self, timestamp: int, address: int, data: bytes) -> None:
    sigs = self._sigs
    path = get_raw_value(data, sigs["PROSHORT_PATH_INDEX"])
    source = (address, path)
    if get_raw_value(data, sigs["PROSHORT_PROFILE_TYPE"]) != 1 or source not in self._sources:
      return

    previous = self.last_frame.get(source)
    if timestamp <= 0 or (previous is not None and timestamp < previous[0]):
      return
    # Anchor the burst to its first copy. A later broadcast may report the same profile again.
    if previous is not None and data == previous[1] and timestamp - previous[0] <= self.profile.copy_window_ns:
      return
    self.last_frame[source] = (timestamp, data)

    offset = get_raw_value(data, sigs["PROSHORT_OFFSET"])
    span = self.profile.span_scale_m * get_raw_value(data, sigs["PROSHORT_DISTANCE"])
    code = get_raw_value(data, sigs["PROSHORT_VALUE_0"])
    signed_radius = self.profile.radius_scale_m * (code - self.profile.radius_center)
    if (offset > self.profile.max_offset_m or not self.profile.min_span_m <= span <= self.profile.max_span_m
        or not 0 < code < 1023 or signed_radius == 0 or abs(signed_radius) < self.profile.min_radius_m):
      if self.latest.pop(source, None) is not None:
        self._version += 1
      if offset <= self.profile.max_offset_m:
        self.cleared[source] = (timestamp, offset)
        self._events.append(("clear", source, (timestamp, offset)))
      return

    self.cleared.pop(source, None)
    sample = {
      "sourceCanId": address, "pathIndex": path, "receivedMonoTime": timestamp,
      "offsetAtRxM": offset, "spanM": span, "radiusCode": code,
      "curvatureInvM": 1.0 / signed_radius, "radiusM": abs(signed_radius),
    }
    self.latest[source] = sample
    self._version += 1
    self._events.append(("sample", source, sample))

  def drain_events(self) -> list[tuple[str, tuple[int, int], dict[str, float | int] | tuple[int, int]]]:
    events = list(self._events)
    self._events.clear()
    return events

  def samples(self, now_ns: int) -> list[dict[str, float | int]]:
    """Offset is the map offset at reception; neither profile identifies the driver's selected route."""
    return [self.latest[source] for source in self.profile.sources if source in self.latest
            and 0 <= now_ns - self.latest[source]["receivedMonoTime"] <= self.profile.max_age_ns]


class StockNaviCurveTracker:
  """Track profile-calibrated stock-navigation curves along the odometer across each curve's full span."""

  def __init__(self, profile: NaviCurveProfile):
    self.profile = profile
    self._seg_addr = profile.segment_address
    self._pos_addr = profile.position_address
    self._stub_addr = profile.stub_address
    self.context_addresses = frozenset(a for a in (self._seg_addr, self._pos_addr, self._stub_addr) if a is not None)
    self._last_ingested: dict[tuple[int, int], int] = {}
    self._last_cleared: dict[tuple[int, int], int] = {}
    self._last_stub: tuple[int, bytes] | None = None
    self._route_state: int | None = None
    self._prev_external_route_state: int | None = None
    self._route_ns: int = 0
    self._reset_ns: int = 0
    self._position_ns: int = 0
    self._reset_motion()

  def _reset_motion(self) -> None:
    self._last_motion_ns: int = 0
    self._last_speed: float = 0.0
    self._odometer: float = 0.0
    self._main_curves: list[dict[str, float | int]] = []
    self._ramp_curves: list[dict[str, float | int]] = []
    self._exits: list[dict[str, float | int]] = []

  def _clear_geometry(self) -> None:
    self._main_curves.clear()
    self._ramp_curves.clear()
    self._exits.clear()

  def _update_motion(self, now_ns: int, state) -> bool:
    speed = float(getattr(state, "vEgo", 0.0))
    gear = getattr(state, "gearShifter", "unknown")
    valid = bool(getattr(state, "canValid", False)) and math.isfinite(speed) and -0.01 <= speed <= 100.0
    if now_ns <= 0 or not valid or gear in _INVALID_GEARS:
      self._reset_motion()
      return False
    if self._last_motion_ns > 0:
      dt_ns = now_ns - self._last_motion_ns
      if dt_ns < 0 or dt_ns > MOTION_GAP_NS:
        self._reset_motion()
      elif dt_ns > 0:
        self._odometer += 0.5 * (max(0.0, speed) + self._last_speed) * (dt_ns * 1e-9)
    self._last_motion_ns = now_ns
    self._last_speed = max(0.0, speed)
    return True

  def _anchor_at(self, rx_ns: int, now_ns: int, offset_m: float) -> float:
    lag_s = max(0.0, (now_ns - rx_ns) * 1e-9)
    return self._odometer - self._last_speed * lag_s + offset_m

  def ingest_context_packet(self, stamp: int, address: int, data: bytes, src: int, bus: int, now_ns: int) -> None:
    if src != bus or len(data) != 8 or not 0 < stamp <= now_ns or data == PADDING_8:
      return
    profile = self.profile
    if address == self._pos_addr:
      bits = int.from_bytes(data, "little")
      offset, path = bits & 8191, (bits >> 13) & 63
      if offset != 8191 and (path & 31) == profile.main_path:
        self._position_ns = max(self._position_ns, stamp)
    elif address == self._seg_addr:
      bits = int.from_bytes(data, "little")
      offset, path, calc_route = bits & 8191, (bits >> 13) & 63, (bits >> 22) & 3
      if offset == 8191:
        return
      if calc_route in (0, 1) and path == profile.main_path:
        if self._route_state != calc_route:
          self._clear_geometry()
        self._route_state = calc_route
        self._route_ns = max(self._route_ns, stamp)
      elif calc_route in (2, 3):
        self._route_state = calc_route
        self._route_ns = max(self._route_ns, stamp)
        self._reset_ns = max(self._reset_ns, stamp)
        self._clear_geometry()
    elif address == self._stub_addr:
      prev = self._last_stub
      if prev is not None and stamp < prev[0]:
        return
      if prev is not None and data == prev[1] and stamp - prev[0] <= profile.copy_window_ns:
        return
      self._last_stub = (stamp, data)
      if stamp <= self._reset_ns:
        return
      bits = int.from_bytes(data, "little")
      offset, path, btype = bits & 8191, (bits >> 13) & 63, (bits >> 24) & 0xFF
      if offset <= profile.max_offset_m and path == profile.main_path and btype == STUB_EXIT_BRANCH_TYPE:
        raw_angle = data[5] - 256 if data[5] >= 128 else data[5]
        side = 2 if raw_angle > 0 else (1 if raw_angle < 0 else 0)
        start = self._anchor_at(stamp, now_ns, float(offset))
        self._add_exit(start, side, stamp)

  def _update_context_frames(self, batches, bus: int, now_ns: int) -> None:
    addrs = self.context_addresses
    if not addrs:
      return
    for stamp, frames in batches:
      if not 0 < stamp <= now_ns:
        continue
      for address, data, src in frames:
        if address in addrs:
          self.ingest_context_packet(stamp, address, data, src, bus, now_ns)

  def _add_exit(self, start: float, side: int, stamp: int) -> None:
    nearby = [e for e in self._exits if abs(e["start"] - start) <= 50.0]
    if nearby:
      nearest = min(nearby, key=lambda e: abs(e["start"] - start))
      nearest["start"] = start
      nearest["end"] = max(nearest["end"], start + 30.0)
      nearest["side"] = side or nearest["side"]
      nearest["ns"] = stamp
      return
    self._exits.append({"start": start, "end": start + 30.0, "side": side, "ns": stamp})
    self._exits.sort(key=lambda e: e["start"])
    del self._exits[MAX_STORED_EXITS:]

  @staticmethod
  def _add_curve(target_list: list[dict[str, float | int]], curve: dict[str, float | int]) -> None:
    nearest = min(target_list, key=lambda item: abs(item["start"] - curve["start"]), default=None)
    if nearest is not None and abs(nearest["start"] - curve["start"]) <= 3.0:
      nearest.update(curve)
    else:
      target_list.append(curve)
    target_list.sort(key=lambda item: item["start"])
    del target_list[MAX_STORED_CURVES:]

  @staticmethod
  def _clear_outputs(state) -> None:
    state.vehicleNaviCurveDistance = 0.0
    state.vehicleNaviCurveSpeed = 0.0
    state.vehicleNaviCurveTargetSpeed = 0.0
    state.vehicleNaviCurveCurvature = 0.0
    state.vehicleNaviCurveIsRamp = False

  def prepare_motion(self, now_ns: int, state) -> bool:
    self._clear_outputs(state)
    return self._update_motion(now_ns, state)

  def update(self, state, curves: StockNaviCurves, batches, bus: int, now_ns: int, *,
             ramp_control_enabled: bool = True, speed_factor: float = 1.0,
             lower_limit: float = 30.0, decel_rate: float = 1.2, ctrl_end: float = 3.0,
             start_dist: float = 0.0, all_roads: bool = False) -> None:
    motion_ok = self.prepare_motion(now_ns, state)
    self._update_context_frames(batches, bus, now_ns)
    self.finish_update(
      state, curves, now_ns, motion_ok,
      ramp_control_enabled=ramp_control_enabled,
      speed_factor=speed_factor,
      lower_limit=lower_limit,
      decel_rate=decel_rate,
      ctrl_end=ctrl_end,
      start_dist=start_dist,
      all_roads=all_roads,
    )

  def finish_update(self, state, curves: StockNaviCurves, now_ns: int, motion_ok: bool, *,
                    ramp_control_enabled: bool = True, speed_factor: float = 1.0,
                    lower_limit: float = 30.0, decel_rate: float = 1.2, ctrl_end: float = 3.0,
                    start_dist: float = 0.0, all_roads: bool = False) -> None:
    profile = self.profile

    # Resolve route state: sparse segment profiles keep authority while the position heartbeat is fresh.
    if profile.segment_address is not None:
      pos_ok = (profile.position_address is None or
                (self._position_ns > 0 and 0 <= now_ns - self._position_ns <= profile.position_timeout_ns))
      route_fresh = self._route_ns > 0 and 0 <= now_ns - self._route_ns <= profile.route_timeout_ns
      if self._route_state in (0, 1) and not (route_fresh and pos_ok):
        self._route_state = 3
        self._clear_geometry()
      route_state = self._route_state if self._route_state is not None else 3
      state.vehicleNaviCurveRouteState = route_state
      state.vehicleNaviCurveRouteActive = route_state == 1
    else:
      route_state = int(getattr(state, "vehicleNaviCurveRouteState", 3))
      if route_state not in (0, 1) or (self._prev_external_route_state is not None and route_state != self._prev_external_route_state):
        self._clear_geometry()
      self._prev_external_route_state = route_state

    # Always drain queued curve events so stale events never replay after motion resumes.
    queued_events = curves.drain_events() if curves._events else ()
    if not motion_ok:
      return

    # Process queued sample and invalidation events in exact reception order.
    for kind, source, payload in queued_events:
      path = source[1]
      if kind == "clear":
        clear_ns, clear_offset = payload
        if clear_ns <= self._reset_ns or clear_ns <= self._last_cleared.get(source, 0) or clear_ns > now_ns:
          continue
        self._last_cleared[source] = clear_ns
        anchor = self._anchor_at(clear_ns, now_ns, float(clear_offset))
        target_list = self._main_curves if path == profile.main_path else (
          self._ramp_curves if path in profile.ramp_paths else None)
        if target_list is not None:
          target_list[:] = [c for c in target_list if abs(c["start"] - anchor) > 3.0]
        continue

      sample = payload
      rx_ns = int(sample["receivedMonoTime"])
      if rx_ns <= self._reset_ns or rx_ns <= self._last_ingested.get(source, 0) or rx_ns > now_ns:
        continue
      if now_ns - rx_ns > profile.max_age_ns:
        continue
      self._last_ingested[source] = rx_ns
      radius = float(sample["radiusM"])
      if not math.isfinite(radius) or radius < profile.min_radius_m:
        continue
      start = self._anchor_at(rx_ns, now_ns, float(sample["offsetAtRxM"]))
      span = float(sample["spanM"])
      ref_speed = min(NO_LIMIT_KPH, max(5.0, math.sqrt(profile.target_lat_accel * radius) * 3.6))
      entry = {
        "start": start,
        "end": start + span,
        "span": span,
        "curvature": float(sample["curvatureInvM"]),
        "speed": ref_speed,
        "ns": rx_ns,
      }
      if path == profile.main_path:
        self._add_curve(self._main_curves, entry)
      elif path in profile.ramp_paths:
        self._add_curve(self._ramp_curves, entry)

    if not self._main_curves and not self._ramp_curves and not self._exits:
      return

    # Prune passed and timed-out geometry; retain each curve through its full [start, end] span.
    odo = self._odometer
    timeout = profile.profile_timeout_ns
    if self._main_curves and any(c["end"] < odo or not 0 <= now_ns - c["ns"] <= timeout for c in self._main_curves):
      self._main_curves = [c for c in self._main_curves if c["end"] >= odo and 0 <= now_ns - c["ns"] <= timeout]
    if self._ramp_curves and any(c["end"] < odo or not 0 <= now_ns - c["ns"] <= timeout for c in self._ramp_curves):
      self._ramp_curves = [c for c in self._ramp_curves if c["end"] >= odo and 0 <= now_ns - c["ns"] <= timeout]
    if self._exits and any(e["end"] < odo or not 0 <= now_ns - e["ns"] <= timeout for e in self._exits):
      self._exits = [e for e in self._exits if e["end"] >= odo and 0 <= now_ns - e["ns"] <= timeout]

    highway_road_allowed = bool(getattr(state, "vehicleNaviCurveRoadAllowed", False))
    if not (highway_road_allowed or all_roads) or route_state not in (0, 1):
      return

    # Supply nearby STUB exit direction and branch-ramp arming only on highway/IC-JC roads.
    ramp_armed = False
    if highway_road_allowed:
      nearby_exits = [e for e in self._exits if e["start"] - odo <= EXIT_LOOKAHEAD_M] if self._exits else None
      if nearby_exits and (int(getattr(state, "vehicleNaviJunctionType", 0)) == 0 or
                           (int(getattr(state, "vehicleNaviJunctionType", 0)) == 1 and int(getattr(state, "vehicleNaviJunctionSide", 0)) == 0)):
        best_exit = min(nearby_exits, key=lambda e: max(0.0, e["start"] - odo))
        state.vehicleNaviJunctionType = 1
        state.vehicleNaviJunctionSide = int(best_exit["side"])
        state.vehicleNaviJunctionDistance = max(0.0, best_exit["start"] - odo)

      if self._ramp_curves and ramp_control_enabled:
        left_blinker = bool(getattr(state, "leftBlinker", False))
        right_blinker = bool(getattr(state, "rightBlinker", False))
        if left_blinker != right_blinker:
          frw_info = int(getattr(state, "vehicleNaviFrwInfo", 0))
          if frw_info in RAMP_FRWINFO_VALUES:
            blinker_side = 1 if left_blinker else 2
            expected_exit_side = 0
            if (int(getattr(state, "vehicleNaviJunctionType", 0)) == 1 and
                float(getattr(state, "vehicleNaviJunctionDistance", EXIT_LOOKAHEAD_M + 1.0)) <= EXIT_LOOKAHEAD_M and
                int(getattr(state, "vehicleNaviJunctionSide", 0)) in (1, 2)):
              expected_exit_side = int(state.vehicleNaviJunctionSide)
            elif nearby_exits:
              expected_exit_side = int(next((e["side"] for e in nearby_exits if e["side"] in (1, 2)), 0))
            ramp_armed = expected_exit_side in (1, 2) and blinker_side == expected_exit_side

    if not self._main_curves and not ramp_armed:
      return

    factor = min(2.0, max(0.5, float(speed_factor))) if math.isfinite(speed_factor) else 1.0
    floor = max(5.0, float(lower_limit)) if math.isfinite(lower_limit) else 30.0
    decel = max(0.01, float(decel_rate)) if math.isfinite(decel_rate) else 1.2
    lead_s = max(0.0, float(ctrl_end)) if math.isfinite(ctrl_end) else 3.0
    window_m = max(0.0, float(start_dist)) if math.isfinite(start_dist) else 0.0

    best_in_window = None
    best_any = None
    groups = ((self._main_curves, False), (self._ramp_curves, True)) if ramp_armed else ((self._main_curves, False),)
    for group, is_ramp in groups:
      for curve in group:
        spd = curve["speed"]
        if spd >= NO_LIMIT_KPH:
          continue
        distance = max(0.0, float(curve["start"]) - odo)
        target_speed = max(floor, float(spd) * factor)
        safe_ms = target_speed / 3.6
        decel_distance = max(0.0, distance - safe_ms * lead_s)
        preview_speed = math.sqrt(safe_ms * safe_ms + 2.0 * decel * decel_distance) * 3.6
        if window_m > 0.0 and distance <= window_m:
          if best_in_window is None or preview_speed < best_in_window[0]:
            best_in_window = (preview_speed, distance, target_speed, curve, is_ramp)
        if best_any is None or preview_speed < best_any[0]:
          best_any = (preview_speed, distance, target_speed, curve, is_ramp)

    best = best_in_window if best_in_window is not None else best_any
    if best is not None:
      _, distance, target_speed, curve, is_ramp = best
      state.vehicleNaviCurveDistance = distance
      state.vehicleNaviCurveSpeed = float(curve["speed"])
      state.vehicleNaviCurveTargetSpeed = target_speed
      state.vehicleNaviCurveCurvature = float(curve["curvature"])
      state.vehicleNaviCurveIsRamp = is_ramp
