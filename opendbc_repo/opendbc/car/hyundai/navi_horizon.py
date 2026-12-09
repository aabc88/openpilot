import math

from opendbc.car.common.conversions import Conversions as CV
from opendbc.car.hyundai.navi_defs import (
  VEHICLE_NAVI_MAX_EVENT_DISTANCE,
  VEHICLE_NAVI_CONTROLLED_ACCESS_LINK_CLASSES,
  CANFD_NAVI_STUB_MSG,
  LEGACY_NAVI_PROSHORT_4B7_MSG,
  LEGACY_NAVI_RAMP_4B0_MSG,
  VEHICLE_NAVI_MAX_CURVES,
  VEHICLE_NAVI_CURVE_MAX_STORED_SPEED,
  VEHICLE_NAVI_CURVE_MAX_DISTANCE,
  VEHICLE_NAVI_CURVE_RADIUS_SCALE,
  VEHICLE_NAVI_CURVE_DISTANCE_FACTOR,
  VEHICLE_NAVI_CURVE_SHORT_SPOT_MAX_DISTANCE,
  VEHICLE_NAVI_CURVE_SHORT_SPOT_MAX_SPEED,
  VEHICLE_NAVI_CURVE_LOOKUP_BP,
  VEHICLE_NAVI_CURVE_LOOKUP_VALS,
  VEHICLE_NAVI_CURVE_ALLOWED_LINK_CLASSES,
  VEHICLE_NAVI_RAMP_FRWINFO_VALUES,
  VEHICLE_NAVI_RAMP_HOLD_NS,
  VEHICLE_NAVI_RAMP_TBT_JUNCTION_TOLERANCE,
  VEHICLE_NAVI_RAMP_TBT_HOLD_POSITION_TOLERANCE,
  VEHICLE_NAVI_RAMP_TBT_MAX_DISTANCE,
  VEHICLE_NAVI_RAMP_PROMOTE_TBT_NEAR_M,
  VEHICLE_NAVI_RAMP_PROMOTE_WINDOW_M,
  VEHICLE_NAVI_RAMP_ENTRY_NEAR_M,
  VEHICLE_NAVI_RAMP_TBT_ONLY_MAX_DISTANCE,
  VEHICLE_NAVI_RAMP_TBT_ONLY_START_BEFORE_M,
  VEHICLE_NAVI_RAMP_TBT_ONLY_START_AFTER_M,
  VEHICLE_NAVI_RAMP_TBT_ONLY_PASSED_EXIT_M,
  VEHICLE_NAVI_RAMP_ENTRY_YAW_RAD_S,
  VEHICLE_NAVI_RAMP_PROMOTED_TIMEOUT_NS,
  VEHICLE_NAVI_HDA_TIMEOUT_NS,
  VEHICLE_NAVI_STUB_EXIT_BRANCH_TYPE,
  VEHICLE_NAVI_STUB_MERGE_BRANCH_TYPE,
  VEHICLE_NAVI_JUNCTION_MAX_DISTANCE,
  VEHICLE_NAVI_MAX_JUNCTIONS,
  EV4_SECTION_DISTANCE_SCALE,
)


class NaviHorizon:
  def _clear_vehicle_navi_curves(self):
    self.vehicleNaviCurves = []
    self.vehicleNaviRampCurves = []
    self.vehicleNaviJunctions = []
    self.vehicleNaviExitPoints = []
    self.vehicleNaviPassedExit = None
    self.vehicleNaviRampHoldSide = 0
    self.vehicleNaviRampHoldUntilNanos = 0
    self.vehicleNaviRampHoldTbtPosition = None
    self.vehicleNaviRampHoldTbtAnchor = None
    self.vehicleNaviRampHandoff = None
    self.vehicleNaviTbtExitNearOdom = None

  @staticmethod
  def _decode_hyundai_navi_curvature(value):
    """Decode Hyundai CAN-FD PROSHORT ptype=1 10-bit radius code: R ~= 3.8 * |v0 - 511| m (+left / -right)."""
    value = int(value)
    if not 0 <= value < 1023 or value == 511:
      return None
    coded = value - 511
    radius = abs(coded) * VEHICLE_NAVI_CURVE_RADIUS_SCALE
    return (1.0 / radius) if coded > 0 else (-1.0 / radius)

  @staticmethod
  def _decode_vehicle_navi_curve(values):
    if int(values.get("PROSHORT_PROFILE_TYPE", 0)) != 1:
      return None
    offset = int(values.get("PROSHORT_OFFSET", 8191))
    path_index = int(values.get("PROSHORT_PATH_INDEX", 63))
    distance = int(values.get("PROSHORT_DISTANCE", 1023))
    raw_curvature = int(values.get("PROSHORT_VALUE_0", 1023))
    if not 0 <= offset <= VEHICLE_NAVI_CURVE_MAX_DISTANCE or path_index in (0, 63):
      return None
    curvature = NaviHorizon._decode_hyundai_navi_curvature(raw_curvature)
    if curvature is None:
      return None
    return {
      "offset": offset,
      "path_index": path_index,
      "span": distance * VEHICLE_NAVI_CURVE_DISTANCE_FACTOR if 0 <= distance < 1023 else 0.0,
      "curvature": curvature,
      "raw_curvature": raw_curvature,
    }

  @staticmethod
  def _vehicle_navi_curve_reference_speed(curvature):
    abs_curv = abs(curvature)
    if abs_curv < 1e-7:
      return 250.0
    bp = VEHICLE_NAVI_CURVE_LOOKUP_BP
    vals = VEHICLE_NAVI_CURVE_LOOKUP_VALS
    if abs_curv >= bp[-1]:
      return vals[-1]
    for i in range(1, len(bp)):
      if abs_curv <= bp[i]:
        t = (abs_curv - bp[i - 1]) / (bp[i] - bp[i - 1])
        speed = vals[i - 1] + t * (vals[i] - vals[i - 1])
        return min(250.0, max(5.0, speed))
    return min(250.0, max(5.0, vals[-1]))

  def _add_vehicle_navi_curve(self, target_list, curve, *, is_ramp=False):
    target = self.totalDistance + curve["offset"]
    reference_speed = self._vehicle_navi_curve_reference_speed(curve["curvature"])
    # Straight / ultra-gentle highway samples (R >= 800 m, ref >= 150 km/h) never constrain speed;
    # storing them clogged the 64-slot buffer and evicted distant IC/JC loop ramps on arrival (000003a8 Dunnae IC).
    if reference_speed >= VEHICLE_NAVI_CURVE_MAX_STORED_SPEED:
      return
    # Ignore isolated sub-10 m turn-node discontinuities on main road, while keeping dense 10 m (dist=5) ramp samples on 0x098.
    short_spot = not is_ramp and 0.0 < curve["span"] < VEHICLE_NAVI_CURVE_SHORT_SPOT_MAX_DISTANCE
    if short_spot and reference_speed <= VEHICLE_NAVI_CURVE_SHORT_SPOT_MAX_SPEED:
      return
    nearest = min(target_list, key=lambda item: abs(item["target"] - target), default=None)
    if nearest is not None and abs(nearest["target"] - target) <= 2.0:
      nearest.update(target=target, span=curve["span"], curvature=curve["curvature"], speed=reference_speed)
    else:
      target_list.append({
        "target": target,
        "span": curve["span"],
        "curvature": curve["curvature"],
        "speed": reference_speed,
      })
    target_list.sort(key=lambda item: item["target"])
    while len(target_list) > VEHICLE_NAVI_MAX_CURVES:
      # Evict the gentlest (highest reference speed, farthest on ties) entry so sharp upcoming ramps are never dropped.
      drop_idx = max(range(len(target_list)), key=lambda i: (target_list[i]["speed"], target_list[i]["target"]))
      target_list.pop(drop_idx)

  @staticmethod
  def _decode_vehicle_navi_junction_zone(values):
    if int(values.get("PROSHORT_PROFILE_TYPE", 31)) != 16:
      return None
    v0 = int(values.get("PROSHORT_VALUE_0", 1023))
    if v0 not in (1, 2):
      return None
    offset = int(values.get("PROSHORT_OFFSET", 8191))
    if not 0 <= offset <= VEHICLE_NAVI_JUNCTION_MAX_DISTANCE:
      return None
    distance = int(values.get("PROSHORT_DISTANCE", 0))
    v1 = int(values.get("PROSHORT_VALUE_1", 0))
    return {
      "offset": offset,
      "path_index": int(values.get("PROSHORT_PATH_INDEX", 63)),
      "type": v0,
      "length": float(max(0, distance)) if 0 <= distance < 1023 else 0.0,
      "lane": (v1 >> 1) if 0 <= v1 < 1023 and (v1 >> 1) <= 255 else 0,
      "side": 0,
      "source": "taper",
    }

  @staticmethod
  def _decode_vehicle_navi_stub(values):
    offset = int(values.get("STUB_OFFSET", 8191))
    if not 0 <= offset <= VEHICLE_NAVI_JUNCTION_MAX_DISTANCE:
      return None
    btype = int(values.get("STUB_BRANCH_TYPE", 0xff))
    if btype not in (VEHICLE_NAVI_STUB_EXIT_BRANCH_TYPE, VEHICLE_NAVI_STUB_MERGE_BRANCH_TYPE):
      return None
    path_index = int(values.get("STUB_PATH_INDEX", 63))
    if path_index in (0, 63):
      return None
    turn_angle = float(values.get("STUB_TURN_ANGLE", 0.0))
    jtype = 1 if btype == VEHICLE_NAVI_STUB_EXIT_BRANCH_TYPE else 2
    if turn_angle > 0.0:
      side = 2
    elif turn_angle < 0.0:
      side = 1
    else:
      side = 0
    return {
      "offset": offset,
      "path_index": path_index,
      "type": jtype,
      "length": 0.0,
      "lane": 0,
      "side": side,
      "source": "stub",
    }

  def _record_vehicle_navi_exit_point(self, junction):
    # Keep raw exit branch points (stubs) and exit tapers with their own positions. The merged junction list
    # below folds a stub into a nearby taper and drops the branch position, so the earlier-exit lane-change
    # guard could not tell where an earlier exit actually leaves (Manjong JCT).
    if junction["type"] != 1:
      return
    source = 1 if junction["source"] == "stub" else 2
    position = self.totalDistance + junction["offset"]
    if not hasattr(self, "vehicleNaviExitPoints"):
      self.vehicleNaviExitPoints = []
    for point in self.vehicleNaviExitPoints:
      if point["source"] == source and abs(point["position"] - position) < 60.0:
        point["position"] = position
        point["length"] = junction["length"]
        if junction["side"] in (1, 2):
          point["side"] = junction["side"]
        return
    self.vehicleNaviExitPoints.append({"source": source, "side": junction["side"], "position": position,
                                       "length": junction["length"]})
    self.vehicleNaviExitPoints.sort(key=lambda item: item["position"])
    del self.vehicleNaviExitPoints[VEHICLE_NAVI_MAX_JUNCTIONS:]

  def _add_vehicle_navi_junction(self, junction):
    self._record_vehicle_navi_exit_point(junction)
    target = self.totalDistance + junction["offset"]
    length = junction["length"]
    end = target + max(30.0 if junction["source"] == "stub" else 0.0, length)
    jtype = junction["type"]
    if junction["source"] == "stub":
      nearby_tapers = [j for j in self.vehicleNaviJunctions
                       if j["type"] == jtype and j["source"] == "taper" and abs(j["start"] - target) <= 350.0]
      if nearby_tapers:
        nearest_taper = min(nearby_tapers, key=lambda j: abs(j["start"] - target))
        if junction["side"] in (1, 2):
          nearest_taper["side"] = junction["side"]
        return
      nearby_stubs = [j for j in self.vehicleNaviJunctions
                      if j["type"] == jtype and j["source"] == "stub" and abs(j["start"] - target) <= 50.0]
      if nearby_stubs:
        nearby_stubs[0].update(start=target, end=end, side=junction["side"] or nearby_stubs[0]["side"])
        return
    else:
      nearby_stubs = [j for j in self.vehicleNaviJunctions
                      if j["type"] == jtype and j["source"] == "stub" and abs(j["start"] - target) <= 350.0]
      inherited_side = next((j["side"] for j in sorted(nearby_stubs, key=lambda item: abs(item["start"] - target))
                             if j["side"] in (1, 2)), 0)
      if nearby_stubs:
        stub_set = set(map(id, nearby_stubs))
        self.vehicleNaviJunctions = [j for j in self.vehicleNaviJunctions if id(j) not in stub_set]
      nearby_tapers = [j for j in self.vehicleNaviJunctions
                       if j["type"] == jtype and j["source"] == "taper" and abs(j["start"] - target) <= 50.0]
      if nearby_tapers:
        nearby_tapers[0].update(
          start=target,
          end=max(nearby_tapers[0]["end"], end),
          lane=junction["lane"] or nearby_tapers[0]["lane"],
          side=inherited_side or nearby_tapers[0]["side"],
        )
        return
      junction = {**junction, "side": inherited_side or junction["side"]}

    self.vehicleNaviJunctions.append({
      "start": target,
      "end": end,
      "type": jtype,
      "side": junction["side"],
      "lane": junction["lane"],
      "source": junction["source"],
    })
    self.vehicleNaviJunctions.sort(key=lambda item: item["start"])
    del self.vehicleNaviJunctions[VEHICLE_NAVI_MAX_JUNCTIONS:]

  def _apply_vehicle_navi_curve_segment(self, segment, timestamp):
    self.vehicleNaviCurveSegmentTimestamp = timestamp
    route = segment["calculated_route"]
    path_index = segment["path_index"]
    if path_index in (0, 63) and route in (0, 1):
      route = 3
    if route == 1:
      if self.vehicleNaviCurveRouteState != 1 or self.vehicleNaviCurvePathIndex != path_index:
        self._clear_vehicle_navi_curves()
      self.vehicleNaviCurveRouteState = 1
      self.vehicleNaviCurveRouteActive = True
      self.vehicleNaviCurvePathIndex = path_index
    elif route == 0:
      if self.vehicleNaviCurveRouteState != 0 or self.vehicleNaviCurvePathIndex != path_index:
        self._clear_vehicle_navi_curves()
      self.vehicleNaviCurveRouteState = 0
      self.vehicleNaviCurveRouteActive = False
      self.vehicleNaviCurvePathIndex = path_index
    elif route == 2:
      promoted = self._vehicle_navi_ramp_curves_for_taken_exit(timestamp)
      self.vehicleNaviRouteResetTimestamp = timestamp
      self.vehicleNaviCurveRouteState = 2
      self.vehicleNaviCurveRouteActive = False
      self.vehicleNaviCurvePathIndex = None
      self._clear_vehicle_navi_curves()
      if promoted:
        self.vehicleNaviPromotedCurves = promoted
        self.vehicleNaviPromotedAt = (timestamp, self.totalDistance)
    else:
      self.vehicleNaviRouteResetTimestamp = timestamp
      self.vehicleNaviCurveRouteState = 3
      self.vehicleNaviCurveRouteActive = False
      self.vehicleNaviCurvePathIndex = None
      self._clear_vehicle_navi_curves()
      self.vehicleNaviPromotedCurves = []

  def _vehicle_navi_ramp_handoff_active(self, timestamp):
    handoff = getattr(self, "vehicleNaviRampHandoff", None)
    return (handoff is not None and 0 <= timestamp - handoff[0] <= VEHICLE_NAVI_RAMP_HOLD_NS and
            0 <= self.totalDistance - handoff[1] <= VEHICLE_NAVI_RAMP_PROMOTE_WINDOW_M)

  def _vehicle_navi_ramp_curves_for_taken_exit(self, timestamp):
    # Promote the armed ramp profile only when the car is demonstrably taking that exit: the ramp preview is armed
    # for a side (TBT exit or matching blinker) and the TBT exit itself was counted down to the diverge point.
    armed = self.vehicleNaviRampHoldSide in (1, 2) and (timestamp <= 0 or timestamp <= self.vehicleNaviRampHoldUntilNanos)
    near = getattr(self, "vehicleNaviTbtExitNearOdom", None)
    near_armed_exit = armed and near is not None and 0.0 <= self.totalDistance - near <= VEHICLE_NAVI_RAMP_PROMOTE_WINDOW_M
    if not (near_armed_exit or self._vehicle_navi_ramp_handoff_active(timestamp)):
      return []
    return [dict(curve) for curve in self.vehicleNaviRampCurves
            if curve["target"] + curve.get("span", 0.0) >= self.totalDistance]

  @staticmethod
  def _decode_ev4_navi_section(values):
    """EV4 0x094 section announcement -> (offset m, length m, limit kph, path index), else None."""
    if int(values.get("PROSHORT_PROFILE_TYPE", 31)) != 16 or int(values.get("PROSHORT_VALUE_0", 1023)) != 0:
      return None
    value_1 = int(values.get("PROSHORT_VALUE_1", 0))
    speed_code = value_1 >> 5
    offset = int(values.get("PROSHORT_OFFSET", 8191))
    length = int(values.get("PROSHORT_DISTANCE", 0)) * EV4_SECTION_DISTANCE_SCALE
    if value_1 & 0x1f or not 7 < speed_code <= 31:  # 35..150 km/h
      return None
    if not 0 < offset <= VEHICLE_NAVI_MAX_EVENT_DISTANCE or length <= 0:
      return None
    return offset, length, (speed_code - 1) * 5, int(values.get("PROSHORT_PATH_INDEX", 0))

  def _consume_vehicle_navi_proshort_values(self, values, timestamp, *, allow_ev4_section=False):
    if timestamp <= self.vehicleNaviRouteResetTimestamp:
      return
    ptype = int(values.get("PROSHORT_PROFILE_TYPE", 0))
    if ptype == 1:
      curve = self._decode_vehicle_navi_curve(values)
      if curve is not None:
        path_matches = self.vehicleNaviCurvePathIndex is None or curve["path_index"] == self.vehicleNaviCurvePathIndex
        if path_matches:
          self._add_vehicle_navi_curve(self.vehicleNaviCurves, curve, is_ramp=False)
    elif ptype == 16:
      junction = self._decode_vehicle_navi_junction_zone(values)
      if junction is not None:
        path_matches = self.vehicleNaviCurvePathIndex is None or junction["path_index"] == self.vehicleNaviCurvePathIndex
        if path_matches:
          self._add_vehicle_navi_junction(junction)
      elif allow_ev4_section and self.canfd_wrapped_navi_full:
        section = self._decode_ev4_navi_section(values)
        if section is not None:
          accepted = self._vehicle_navi_profile_allowed("camera", {"path_index": section[3]})
          self._log_ev4_section_notice(section, timestamp, accepted)
          if accepted:
            self._latch_ev4_navi_section(section)

  def _consume_vehicle_navi_proshort(self, cp):
    if self.navi_proshort_094 is not None and self.navi_proshort_msg in cp.ts_nanos:
      timestamp = self._vehicle_navi_curve_timestamp(cp, self.navi_proshort_msg)
      if timestamp > self.vehicleNaviProshortTimestamp:
        self.vehicleNaviProshortTimestamp = timestamp
        self._consume_vehicle_navi_proshort_values(self.navi_proshort_094, timestamp, allow_ev4_section=True)

    # Alternate 8-byte PROSHORT address (0x4B7, e.g., GV80): same bit layout as 0x4BA/0x094.
    if (self._is_alt_legacy_navi_arch() and
        len(cp.dat.get(0x4B7, b"")) == 8 and self.navi_proshort_4b7 is not None and
        LEGACY_NAVI_PROSHORT_4B7_MSG in cp.ts_nanos):
      timestamp_4b7 = self._vehicle_navi_curve_timestamp(cp, LEGACY_NAVI_PROSHORT_4B7_MSG)
      if timestamp_4b7 > self.vehicleNaviProshort4b7Timestamp:
        self.vehicleNaviProshort4b7Timestamp = timestamp_4b7
        self._consume_vehicle_navi_proshort_values(self.navi_proshort_4b7, timestamp_4b7, allow_ev4_section=False)

  def _consume_vehicle_navi_ramp_and_stub(self, cp):
    if self.navi_ramp_msg is not None and self.navi_ramp_098 is not None and self.navi_ramp_msg in cp.ts_nanos:
      timestamp = self._vehicle_navi_curve_timestamp(cp, self.navi_ramp_msg)
      if timestamp > self.vehicleNaviRampTimestamp:
        self.vehicleNaviRampTimestamp = timestamp
        if timestamp > self.vehicleNaviRouteResetTimestamp:
          curve = self._decode_vehicle_navi_curve(self.navi_ramp_098)
          if curve is not None and curve["path_index"] == 9 and self.vehicleNaviCurvePathIndex == 8:
            self._add_vehicle_navi_curve(self.vehicleNaviRampCurves, curve, is_ramp=True)

    # Alternate 8-byte ramp PROSHORT address (0x4B0, path=9, e.g., GV80): same layout as 0x098.
    if (self._is_alt_legacy_navi_arch() and
        len(cp.dat.get(0x4B0, b"")) == 8 and self.navi_ramp_4b0 is not None and
        LEGACY_NAVI_RAMP_4B0_MSG in cp.ts_nanos):
      timestamp_4b0 = self._vehicle_navi_curve_timestamp(cp, LEGACY_NAVI_RAMP_4B0_MSG)
      if timestamp_4b0 > self.vehicleNaviRamp4b0Timestamp:
        self.vehicleNaviRamp4b0Timestamp = timestamp_4b0
        if timestamp_4b0 > self.vehicleNaviRouteResetTimestamp:
          curve = self._decode_vehicle_navi_curve(self.navi_ramp_4b0)
          if curve is not None and curve["path_index"] == 9 and self.vehicleNaviCurvePathIndex == 8:
            self._add_vehicle_navi_curve(self.vehicleNaviRampCurves, curve, is_ramp=True)

    if self.navi_stub_09a is not None:
      # A navigation burst can end in MPP/empty padding. vl contains only that
      # last frame; consume every accepted receipt without promoting MPP to TBT.
      latest = self.vehicleNaviStubTimestamp
      for timestamp, values in self._vehicle_navi_stub_batch(cp, self.navi_stub_msg):
        if timestamp <= max(self.vehicleNaviStubTimestamp, self.vehicleNaviRouteResetTimestamp):
          continue
        latest = max(latest, timestamp)
        stub = self._decode_vehicle_navi_stub(values)
        if stub is not None and (self.vehicleNaviCurvePathIndex is None or stub["path_index"] == self.vehicleNaviCurvePathIndex):
          self._add_vehicle_navi_junction(stub)
      self.vehicleNaviStubTimestamp = latest

  @staticmethod
  def _vehicle_navi_stub_batch(cp, name):
    address, size = (0x09A, 24) if name == CANFD_NAVI_STUB_MSG else (0x4BF, 8)
    state = cp.message_states.get(address)
    values = cp.vl_all.get(name, {})
    count = len(values.get("STUB_OFFSET", ()))
    # Parser timestamps and vl_all contain only accepted frames, in the same
    # order. Do not align a truncated timestamp ring with a larger value batch.
    if state is None or state.size != size or count == 0 or count > len(state.timestamps):
      return
    if any(len(v) != count for v in values.values()):
      return
    now = cp._last_update_nanos
    for i, timestamp in enumerate(list(state.timestamps)[-count:]):
      if timestamp > 0 and 0 <= now - timestamp <= VEHICLE_NAVI_HDA_TIMEOUT_NS:
        yield timestamp, {key: samples[i] for key, samples in values.items()}

  def _vehicle_navi_hda_state(self, cp):
    if self.hda_info_4a3 is None or self.hda_info_msg not in cp.ts_nanos:
      return 0, 0, False
    ts = self._vehicle_navi_curve_timestamp(cp, self.hda_info_msg)
    now = getattr(cp, "_last_update_nanos", ts)
    if ts <= 0 or not (0 <= now - ts <= VEHICLE_NAVI_HDA_TIMEOUT_NS):
      return 0, 0, False
    return int(self.hda_info_4a3.get("LinkClass", 0)), int(self.hda_info_4a3.get("Frwinfo", 0)), True

  def _update_vehicle_navi_junction_output(self, ret, link_class, frw_info, hda_fresh):
    self.vehicleNaviExitPoints = [p for p in getattr(self, "vehicleNaviExitPoints", [])
                                  if p["position"] + p["length"] >= self.totalDistance - 60.0]
    ret.vehicleNaviExitPoints = [{"source": p["source"], "side": p["side"], "distance": float(p["position"] - self.totalDistance),
                                  "length": float(p["length"])} for p in self.vehicleNaviExitPoints]
    passed_exits = [j for j in self.vehicleNaviJunctions
                    if j["end"] < self.totalDistance and j["type"] == 1 and j["side"] in (1, 2)]
    if passed_exits:
      last = max(passed_exits, key=lambda j: j["end"])
      self.vehicleNaviPassedExit = (last["side"], last["end"])
    self.vehicleNaviJunctions = [j for j in self.vehicleNaviJunctions if j["end"] >= self.totalDistance]
    road_ok = hda_fresh and link_class in VEHICLE_NAVI_CURVE_ALLOWED_LINK_CLASSES
    if road_ok and self.vehicleNaviCurveRouteState in (0, 1):
      candidates = [j for j in self.vehicleNaviJunctions if j["start"] - self.totalDistance <= 600.0]
      if candidates:
        best = min(candidates, key=lambda j: (max(0.0, j["start"] - self.totalDistance), 0 if j["source"] == "taper" else 1))
        ret.vehicleNaviJunctionType = best["type"]
        ret.vehicleNaviJunctionSide = best["side"]
        ret.vehicleNaviJunctionDistance = float(max(0.0, best["start"] - self.totalDistance))
        ret.vehicleNaviJunctionLane = best["lane"]
        return
    if hda_fresh and link_class in VEHICLE_NAVI_CONTROLLED_ACCESS_LINK_CLASSES and frw_info in VEHICLE_NAVI_RAMP_FRWINFO_VALUES:
      ret.vehicleNaviJunctionType = 1
      ret.vehicleNaviJunctionSide = 0
      ret.vehicleNaviJunctionDistance = 500.0
      ret.vehicleNaviJunctionLane = 0

  def _update_vehicle_navi_curve_output(self, ret, link_class, frw_info, hda_fresh, now_ns=0, *, tbt_pending=False):
    self.vehicleNaviCurves = [
      curve for curve in self.vehicleNaviCurves if curve["target"] + curve.get("span", 0.0) >= self.totalDistance
    ]
    self.vehicleNaviRampCurves = [
      curve for curve in self.vehicleNaviRampCurves if curve["target"] + curve.get("span", 0.0) >= self.totalDistance
    ]
    self.vehicleNaviPromotedCurves = [
      curve for curve in getattr(self, "vehicleNaviPromotedCurves", [])
      if curve["target"] + curve.get("span", 0.0) >= self.totalDistance
    ]
    curve_road_allowed = hda_fresh and link_class in VEHICLE_NAVI_CURVE_ALLOWED_LINK_CLASSES
    ret.vehicleNaviCurveRoadAllowed = curve_road_allowed
    ret.vehicleNaviCurveRouteActive = self.vehicleNaviCurveRouteActive
    ret.vehicleNaviCurveRouteState = self.vehicleNaviCurveRouteState
    ret.vehicleNaviFrwInfo = frw_info if curve_road_allowed else 0
    promoted_at = getattr(self, "vehicleNaviPromotedAt", None)
    if (not curve_road_allowed or not self.vehicleNaviRampCurveControl or
        (promoted_at is not None and (now_ns - promoted_at[0] > VEHICLE_NAVI_RAMP_PROMOTED_TIMEOUT_NS or
                                     self.totalDistance - promoted_at[1] > VEHICLE_NAVI_RAMP_PROMOTE_WINDOW_M))):
      self.vehicleNaviPromotedCurves = []
    if not curve_road_allowed or self.vehicleNaviCurveRouteState not in (0, 1):
      self.vehicleNaviRampHoldSide = 0
      self.vehicleNaviRampHoldUntilNanos = 0
      self.vehicleNaviRampHandoff = None
      if curve_road_allowed and self.vehicleNaviCurveRouteState == 2 and self.vehicleNaviPromotedCurves:
        # Between the exit's horizon reset and the new path's 0x099/0x094, the promoted ramp profile is all we know.
        self._emit_vehicle_navi_curve(ret, [(curve, True) for curve in self.vehicleNaviPromotedCurves])
      return

    candidates_raw = [(curve, False) for curve in self.vehicleNaviCurves]
    candidates_raw.extend((curve, True) for curve in self.vehicleNaviPromotedCurves)
    left_blinker = bool(getattr(ret, "leftBlinker", False))
    right_blinker = bool(getattr(ret, "rightBlinker", False))
    both_blinkers = left_blinker and right_blinker
    single_blinker = left_blinker != right_blinker
    blinker_side = 1 if left_blinker else (2 if right_blinker else 0)
    upcoming_exits = [j for j in self.vehicleNaviJunctions
                      if j["type"] == 1 and j["end"] >= self.totalDistance and j["start"] - self.totalDistance <= 600.0]
    expected_exit = next((j for j in upcoming_exits if j["side"] in (1, 2)), None)
    expected_exit_side = expected_exit["side"] if expected_exit is not None else 0

    tbt_turn_info = int(getattr(ret, "vehicleNaviTurnInfo", 0))
    tbt_turn_dist = float(getattr(ret, "vehicleNaviTurnDistance", 0.0))
    tbt_exit_side = 1 if tbt_turn_info == 3 else (2 if tbt_turn_info == 4 else 0)
    tbt_has_guidance = tbt_turn_info > 0
    # FrwInfo alone cannot identify the exit associated with a short TBT prompt.
    tbt_matches_exit = (
      expected_exit is not None and tbt_exit_side == expected_exit_side and
      0 <= tbt_turn_dist <= VEHICLE_NAVI_RAMP_TBT_MAX_DISTANCE and
      abs(tbt_turn_dist - max(0.0, expected_exit["start"] - self.totalDistance)) <= VEHICLE_NAVI_RAMP_TBT_JUNCTION_TOLERANCE
    )
    if not tbt_matches_exit and expected_exit is None and tbt_exit_side in (1, 2):
      # No lane zone/stub for this exit: accept the TBT exit when the MPP ramp profile starts at its diverge.
      tbt_point = self.totalDistance + tbt_turn_dist
      ramp_starts_at_tbt = any(tbt_point - VEHICLE_NAVI_RAMP_TBT_ONLY_START_BEFORE_M <= curve["target"] <=
                               tbt_point + VEHICLE_NAVI_RAMP_TBT_ONLY_START_AFTER_M for curve in self.vehicleNaviRampCurves)
      # The junction list is pruned after this runs, so an exit ending in this very frame is still in it.
      passed = [(j["side"], j["end"]) for j in self.vehicleNaviJunctions
                if j["type"] == 1 and j["side"] in (1, 2) and j["end"] < self.totalDistance]
      if getattr(self, "vehicleNaviPassedExit", None) is not None:
        passed.append(self.vehicleNaviPassedExit)
      other_side_exit_just_passed = any(side != tbt_exit_side and
                                        self.totalDistance - end <= VEHICLE_NAVI_RAMP_TBT_ONLY_PASSED_EXIT_M
                                        for side, end in passed)
      tbt_matches_exit = (self.vehicleNaviCurveRouteState == 0 and frw_info in VEHICLE_NAVI_RAMP_FRWINFO_VALUES and
                          0 <= tbt_turn_dist <= VEHICLE_NAVI_RAMP_TBT_ONLY_MAX_DISTANCE and ramp_starts_at_tbt and
                          not other_side_exit_just_passed)
    # Suppress highway lane-change blinker false triggers when active 0x2A3 TBT is guiding straight (9) or elsewhere.
    tbt_suppresses_blinker = tbt_pending or (tbt_has_guidance and not tbt_matches_exit)

    in_ramp_zone = frw_info in VEHICLE_NAVI_RAMP_FRWINFO_VALUES
    # On the EV4 mainline a matching blinker can also be a lane change. Wait
    # for a ramp link before using the blinker alone to admit a ramp profile.
    on_ramp = link_class in (2, 3)
    blinker_matches_exit = ((on_ramp or not self.canfd_wrapped_navi_full) and not tbt_suppresses_blinker and single_blinker and
                            expected_exit_side in (1, 2) and blinker_side == expected_exit_side)

    # Compare odometer-relative turn points so the countdown alone cannot invalidate the hold.
    tbt_position = self.totalDistance + tbt_turn_dist
    tbt_anchor = (self.vehicleNaviTbtAnchorKey, self.vehicleNaviTbtAnchorOdom) if self.vehicleNaviTbtAnchorKey is not None else None
    same_held_tbt_exit = (
      self.vehicleNaviRampHoldTbtPosition is not None and
      tbt_exit_side == self.vehicleNaviRampHoldSide and
      (abs(tbt_position - self.vehicleNaviRampHoldTbtPosition) <= VEHICLE_NAVI_RAMP_TBT_HOLD_POSITION_TOLERANCE or
       (tbt_anchor is not None and tbt_anchor == self.vehicleNaviRampHoldTbtAnchor))
    )

    manual_hold_left_ramp = self.canfd_wrapped_navi_full and not on_ramp and self.vehicleNaviRampHoldTbtPosition is None
    if not self.vehicleNaviRampCurveControl or both_blinkers or manual_hold_left_ramp:
      self.vehicleNaviRampHoldSide = 0
      self.vehicleNaviRampHoldUntilNanos = 0
      self.vehicleNaviRampHandoff = None
    elif self.vehicleNaviRampHoldSide in (1, 2):
      if (single_blinker and blinker_side != self.vehicleNaviRampHoldSide and not same_held_tbt_exit) or (
          expected_exit_side in (1, 2) and expected_exit_side != self.vehicleNaviRampHoldSide):
        self.vehicleNaviRampHoldSide = 0
        self.vehicleNaviRampHoldUntilNanos = 0
        self.vehicleNaviRampHandoff = None

    direct_arm = bool(self.vehicleNaviRampCurveControl and not both_blinkers and in_ramp_zone and
                      (tbt_matches_exit or blinker_matches_exit))
    if direct_arm:
      if not same_held_tbt_exit:
        self.vehicleNaviRampHandoff = None
        self.vehicleNaviTbtExitNearOdom = None
      self.vehicleNaviRampHoldTbtPosition = tbt_position if tbt_matches_exit else None
      self.vehicleNaviRampHoldTbtAnchor = tbt_anchor if tbt_matches_exit else None
      self.vehicleNaviRampHoldSide = tbt_exit_side if tbt_matches_exit else blinker_side
      self.vehicleNaviRampHoldUntilNanos = (now_ns + VEHICLE_NAVI_RAMP_HOLD_NS) if now_ns > 0 else 0
      ramp_armed = True
    else:
      hold_active = bool(self.vehicleNaviRampCurveControl and self.vehicleNaviRampHoldSide in (1, 2) and
                         now_ns > 0 and now_ns <= self.vehicleNaviRampHoldUntilNanos)
      if not hold_active and not self._vehicle_navi_ramp_handoff_active(now_ns):
        self.vehicleNaviRampHoldSide = 0
        self.vehicleNaviRampHoldUntilNanos = 0
        self.vehicleNaviRampHandoff = None
      ramp_armed = hold_active

    # Some loop connectors still report LinkClass 1. A near countdown to the
    # same armed exit, followed by yaw toward it as the fork warning clears,
    # bridges the time until the next horizon arrives.
    yaw = float(getattr(ret, "yawRate", 0.0))
    turning_toward_exit = yaw * (1.0 if tbt_exit_side == 1 else -1.0) >= VEHICLE_NAVI_RAMP_ENTRY_YAW_RAD_S
    if ramp_armed and same_held_tbt_exit and 0 <= tbt_turn_dist <= VEHICLE_NAVI_RAMP_PROMOTE_TBT_NEAR_M:
      self.vehicleNaviTbtExitNearOdom = self.totalDistance
    if (self.canfd_wrapped_navi_full and ramp_armed and same_held_tbt_exit and
        0 <= tbt_turn_dist <= VEHICLE_NAVI_RAMP_ENTRY_NEAR_M and
        (on_ramp or (not in_ramp_zone and turning_toward_exit)) and self.vehicleNaviRampHandoff is None):
      self.vehicleNaviRampHandoff = (now_ns, self.totalDistance)
    if ramp_armed or self._vehicle_navi_ramp_handoff_active(now_ns):
      candidates_raw.extend((curve, True) for curve in self.vehicleNaviRampCurves)
    self._emit_vehicle_navi_curve(ret, candidates_raw)

  def _emit_vehicle_navi_curve(self, ret, candidates_raw):
    candidates = []
    for curve, is_ramp in candidates_raw:
      if curve["speed"] >= 250.0:
        continue
      distance = max(0.0, curve["target"] - self.totalDistance)
      target_speed = max(self.vehicleNaviCurveLowerLimit, curve["speed"] * self.vehicleNaviCurveSpeedFactor)
      safe_speed = target_speed / CV.MS_TO_KPH
      decel_distance = max(0.0, distance - safe_speed * self.vehicleNaviCurveControlEnd)
      preview_speed = math.sqrt(safe_speed ** 2 + 2.0 * self.vehicleNaviCurveDecelRate * decel_distance) * CV.MS_TO_KPH
      candidates.append((preview_speed, distance, target_speed, curve, is_ramp))

    if candidates:
      _, distance, target_speed, curve, is_ramp = min(candidates, key=lambda item: item[0])
      ret.vehicleNaviCurveDistance = distance
      ret.vehicleNaviCurveSpeed = curve["speed"]
      ret.vehicleNaviCurveTargetSpeed = target_speed
      ret.vehicleNaviCurveCurvature = curve["curvature"]
      ret.vehicleNaviCurveIsRamp = is_ramp
