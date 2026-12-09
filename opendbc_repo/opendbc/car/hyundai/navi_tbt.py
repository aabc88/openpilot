from opendbc.car.hyundai.navi_defs import (
  VEHICLE_NAVI_CONTROLLED_ACCESS_LINK_CLASSES,
  CANFD_NAVI_TBT_MSG,
  VEHICLE_NAVI_TBT_TIMEOUT_NS,
  VEHICLE_NAVI_TBT_STOCK_KM_BIAS_M,
  VEHICLE_NAVI_TBT_STOCK_100M_BIAS_M,
  VEHICLE_NAVI_TBT_STOCK_100M_LAG_S,
  VEHICLE_NAVI_TBT_STOCK_100M_MIN_BIAS_M,
  VEHICLE_NAVI_TBT_STOCK_10M_BIAS_M,
  VEHICLE_NAVI_TBT_CARPLAY_STALE_MIN_M,
  VEHICLE_NAVI_TBT_CARPLAY_TRANSITION_DISTANCE_M,
  VEHICLE_NAVI_TBT_CARPLAY_TRANSITION_CONFIRM_NS,
  VEHICLE_NAVI_TBT_INACTIVE_TYPES,
  VEHICLE_NAVI_STOCK_ROUNDABOUT_TYPES,
  VEHICLE_NAVI_ROUNDABOUT_LINK_CLASS,
  VEHICLE_NAVI_ROUNDABOUT_ENTRY_MAX_M,
  VEHICLE_NAVI_ROUNDABOUT_EXIT_MAX_M,
  VEHICLE_NAVI_ROUNDABOUT_NEW_TURN_JUMP_M,
)


class NaviTbt:
  @staticmethod
  def _decode_vehicle_navi_tbt(values, link_class=0):
    """Decode Hyundai/Kia CAN-FD 0x2A3 (HU_CLU_PE_02) TBT into Carrot xTurnInfo (1..8) and meters."""
    display_type = int(values.get("TBT_DISPLAY_TYPE", 0))
    side_street = int(values.get("TBT_SIDE_STREET", 0))
    is_carplay_tbt = side_street == 0xFFFF
    direction = int(values.get("TBT_DIRECTION", 0))
    raw_dist = int(values.get("TBT_DISTANCE_TURN_POINT", 0xFFFF))
    scale = int(values.get("TBT_SCALE", 0))
    dec = int(values.get("TBT_DIST_DECIMAL", 0))
    next_raw = int(values.get("TBT_NEXT_DISTANCE", 0xFFFF))
    next_scale = int(values.get("TBT_NEXT_SCALE", 0xF))
    next_dec = int(values.get("TBT_NEXT_DIST_DECIMAL", 0))

    # 0x08=compass(no route), 0x09=recalculating, 0x03=arrived, 0x02=off-route/unmapped
    if display_type in VEHICLE_NAVI_TBT_INACTIVE_TYPES or raw_dist == 0xFFFF or scale not in (0, 1):
      return None

    if scale == 1:
      if dec > 9:
        return None
      dist_m = raw_dist * 1000.0 + dec * 100.0
      step_m = 100.0
    else:
      dist_m = float(raw_dist)
      if is_carplay_tbt:
        step_m = 5.0
      else:
        step_m = 100.0 if raw_dist >= 300 else (10.0 if raw_dist >= 10 else 5.0)

    if next_raw == 0xFFFF or next_scale not in (0, 1) or (next_scale == 1 and next_dec > 9):
      next_dist_m = 0.0
    elif next_scale == 1:
      next_dist_m = next_raw * 1000.0 + next_dec * 100.0
    else:
      next_dist_m = float(next_raw)

    # Verified EV4/ccNC 0x2A3 TBT_DISPLAY_TYPE -> Carrot xTurnInfo mapping (fail-closed on unknown codes).
    # Verified straight/underpass/overpass/waypoint/highway-continuation codes emit turn_info=9
    # (straight NOO guidance only; ATC steering/decel stays completely off, no false TG/turn icons).
    # In CarPlay TMap projection (TBT_SIDE_STREET == 0xFFFF), 0x41 means straight continuation (NOT left fork),
    # so we emit turn_info=9, and 0x93/0x95 are right IC/JC exit/curved ramps (turn_info=4).
    if display_type == 0x46:  # city turn left
      turn_info = 1
    elif display_type == 0x47:  # slight left / left branch
      turn_info = 3 if link_class in VEHICLE_NAVI_CONTROLLED_ACCESS_LINK_CLASSES else 1
    elif not is_carplay_tbt and display_type in VEHICLE_NAVI_STOCK_ROUNDABOUT_TYPES:
      turn_info = 10
    elif is_carplay_tbt and display_type in (0x44, 0x45, 0x66):
      # TMap roundabout guidance: right bypass, left exit, or traverse. Publish
      # the maneuver for navigation without arming ordinary turn/fork control.
      turn_info = 10
    elif display_type in (0x43, 0x63):  # city turn right (0x63: compound right-then-left, verified 000003a8 seg7)
      turn_info = 2
    elif display_type == 0x51 or (display_type == 0x2C and direction == 0x0C):
      # Stock-navi overpass right side-road exit (0x51 far -> 0x2C dir=0x0C close, verified 000003a6 seg2..7):
      # fork right on controlled-access roads, city slight-right branch on surface roads (same pattern as 0x47).
      turn_info = 4 if link_class in VEHICLE_NAVI_CONTROLLED_ACCESS_LINK_CLASSES else 2
    elif display_type == 0x41:  # CarPlay TMap straight continuation vs stock-navi highway fork left
      turn_info = 9 if is_carplay_tbt else 3
    elif display_type == 0x42:  # highway JC/IC fork right; on surface roads CarPlay TMap uses 0x42 for slight right
      turn_info = 2 if (is_carplay_tbt and link_class not in VEHICLE_NAVI_CONTROLLED_ACCESS_LINK_CLASSES) else 4
    elif display_type in (0x93, 0x95, 0xA1, 0xA4, 0x11):  # highway JC/IC fork right, entry/exit/loop ramp right
      turn_info = 4
    elif display_type == 0x0D:  # close-range highway/ramp branch graphic (direction = 7.5 deg steps clockwise)
      # TBT_BAR_GRAPH_LEVEL is a distance progress bar (0..15), NOT fork side: 000003a6 seg43 sent
      # dir=0x2D (-22.5 deg, left fork after 0x47) with bar_level=3, which previously flipped left -> right.
      if direction == 0x00:
        turn_info = 3
      elif 0x20 <= direction <= 0x2F:  # left-side branch (verified 0x2A=-45 deg, 0x2D=-22.5 deg after 0x47)
        turn_info = 3 if link_class in VEHICLE_NAVI_CONTROLLED_ACCESS_LINK_CLASSES else 1
      elif direction == 0x03:  # right-side branch (+22.5 deg after 0x42/0xA1/0x30)
        turn_info = 4
      else:
        turn_info = 9
    elif display_type in (0xB2, 0x30):  # tollgate (TG)
      turn_info = 6
    elif display_type == 0x48:  # U-turn (Carrot xTurnInfo=7: straight + stop-speed, no left-turn steering)
      # On a freeway/IC/JC link a 0x48 is a ~180 deg loop connector, never a stop-and-turn U-turn: 0000039c (11/30
      # 21:55) braked to a 1 km/h target and 7 km/h actual on an IC ramp. Keep NOO guidance and let curve control
      # (vNAVI 0x094/0x098, vision) set the loop speed.
      turn_info = 9 if link_class in VEHICLE_NAVI_CONTROLLED_ACCESS_LINK_CLASSES else 7
    elif display_type in (0x70, 0x72):  # destination approach (Carrot xTurnInfo=8: arrive)
      turn_info = 8
    elif display_type in (0x2C, 0x2E, 0x4C, 0x54, 0x58, 0x5B, 0x73, 0x77, 0xB7):
      # Stock-navi straight / underpass / overpass / tunnel / waypoint / highway continuation:
      # keep ATC completely off while exposing straight NOO guidance (same as CarPlay 0x41).
      turn_info = 9
    else:
      return None

    return {
      "turn_info": turn_info,
      "dist_m": dist_m,
      "step_m": step_m,
      "next_dist_m": next_dist_m,
      "display_type": display_type,
      "carplay": is_carplay_tbt,
    }

  @staticmethod
  def _stock_vehicle_navi_tbt_bias(raw_dist, v_ego):
    """Expected true-minus-displayed distance right after a stock-navi 0x2A3 value steps down."""
    if raw_dist >= 1000.0:
      return VEHICLE_NAVI_TBT_STOCK_KM_BIAS_M
    if raw_dist >= 300.0:
      return max(VEHICLE_NAVI_TBT_STOCK_100M_MIN_BIAS_M,
                 VEHICLE_NAVI_TBT_STOCK_100M_BIAS_M - VEHICLE_NAVI_TBT_STOCK_100M_LAG_S * max(0.0, v_ego))
    if raw_dist >= 10.0:
      return VEHICLE_NAVI_TBT_STOCK_10M_BIAS_M
    return 0.0

  def _vehicle_navi_carplay_tbt_pending(self, values, timestamp):
    display_type = int(values.get("TBT_DISPLAY_TYPE", 0))
    distance = int(values.get("TBT_DISTANCE_TURN_POINT", 0xFFFF))
    key = (display_type, distance) if (
      int(values.get("TBT_SIDE_STREET", 0)) == 0xFFFF and int(values.get("TBT_SCALE", 0)) == 0 and
      display_type not in VEHICLE_NAVI_TBT_INACTIVE_TYPES and 0 <= distance <= VEHICLE_NAVI_TBT_CARPLAY_TRANSITION_DISTANCE_M
    ) else None

    previous = self.vehicleNaviCarPlayTbtKey
    if key != previous:
      # A reused short distance belongs to the previous icon until the distance changes or
      # another CAN frame confirms it. Track unknown icons too: they can precede a known turn.
      reused_distance = (key is not None and previous is not None and key[1] == previous[1] and
                         0 < timestamp - self.vehicleNaviCarPlayTbtTimestamp <= VEHICLE_NAVI_TBT_TIMEOUT_NS)
      self.vehicleNaviCarPlayTbtConfirmAfter = timestamp + VEHICLE_NAVI_TBT_CARPLAY_TRANSITION_CONFIRM_NS if reused_distance else 0
      self.vehicleNaviCarPlayTbtKey = key
    self.vehicleNaviCarPlayTbtTimestamp = timestamp
    return key is not None and timestamp < self.vehicleNaviCarPlayTbtConfirmAfter

  def _update_vehicle_navi_tbt(self, cp, ret, link_class):
    # Other CAN-FD models can carry the same ECAN TBT protocol. Keep its
    # optional receiver separate from their existing 32-byte camera DBC.
    dedicated = getattr(self, "vehicle_navi_tbt_parser", None)
    if dedicated is not None:
      cp = dedicated
      navi_tbt = cp.vl[CANFD_NAVI_TBT_MSG]
    else:
      navi_tbt = getattr(self, "navi_tbt_2a3", None)
    if navi_tbt is None or CANFD_NAVI_TBT_MSG not in cp.ts_nanos:
      self.vehicleNaviTbtAnchorKey = None
      self.vehicleNaviCarPlayTbtKey = None
      return False
    dat = cp.dat.get(0x2A3, b"")
    if len(dat) != 24 or dat[3:8] != b"\x00\x00\x00\x00\x00" or dat[22:24] != b"\x00\x00":
      self.vehicleNaviTbtAnchorKey = None
      self.vehicleNaviCarPlayTbtKey = None
      return False
    ts = self._vehicle_navi_message_timestamp(cp, CANFD_NAVI_TBT_MSG)
    now = getattr(cp, "_last_update_nanos", ts)
    if ts <= 0 or not (0 <= now - ts <= VEHICLE_NAVI_TBT_TIMEOUT_NS):
      self.vehicleNaviTbtAnchorKey = None
      self.vehicleNaviCarPlayTbtKey = None
      return False
    pending = self._vehicle_navi_carplay_tbt_pending(navi_tbt, ts)
    ret.vehicleNaviTurnSource = 1  # Explicit TBT owns even unknown/cancel/pending icons.
    decoded = self._decode_vehicle_navi_tbt(navi_tbt, link_class)
    if decoded is not None and decoded["display_type"] in VEHICLE_NAVI_STOCK_ROUNDABOUT_TYPES and not self.canfd_wrapped_navi_full:
      decoded = None
    if pending or decoded is None:
      self.vehicleNaviTbtAnchorKey = None
      # Keep the raw icon available to CarrotServ's existing hold for a prior city turn.
      ret.vehicleNaviTurnDisplayType = int(navi_tbt.get("TBT_DISPLAY_TYPE", 0))
      return pending
    raw_dist = decoded["dist_m"]
    previous = self.vehicleNaviTbtAnchorKey
    if previous is not None and previous[3] != decoded["carplay"]:
      previous = None
    if not decoded["carplay"] and decoded["display_type"] == 0x43 and previous is not None and previous[0] == 10:
      # EV4 000003ac: stock guidance switches from 0x60/0x69 to a short 0x43 at the roundabout entry.
      # Keep the same exit guidance through the link-class transition. A distance jump starts a new turn.
      entering = (previous[1] in VEHICLE_NAVI_STOCK_ROUNDABOUT_TYPES and
                  previous[2] <= VEHICLE_NAVI_ROUNDABOUT_ENTRY_MAX_M and link_class == VEHICLE_NAVI_ROUNDABOUT_LINK_CLASS)
      exiting = previous[1] == 0x43 and raw_dist < previous[2] + VEHICLE_NAVI_ROUNDABOUT_NEW_TURN_JUMP_M
      if raw_dist <= VEHICLE_NAVI_ROUNDABOUT_EXIT_MAX_M and (entering or exiting):
        decoded["turn_info"] = 10
    key = (decoded["turn_info"], decoded["display_type"], int(round(raw_dist)), decoded["carplay"])
    if key != previous:
      # Only a genuine step-down of the same maneuver marks a rounding boundary; a fresh or changed maneuver
      # (or CarPlay's 1 m countdown) is anchored at the displayed value.
      stepped_down = previous is not None and previous[:2] == key[:2] and previous[2] > key[2]
      bias = 0.0
      if stepped_down and not decoded["carplay"] and self.canfd_wrapped_navi_full:
        bias = self._stock_vehicle_navi_tbt_bias(raw_dist, float(getattr(ret, "vEgo", 0.0)))
      self.vehicleNaviTbtAnchorKey = key
      self.vehicleNaviTbtAnchorDist = raw_dist + bias
      self.vehicleNaviTbtAnchorOdom = self.totalDistance
    traveled = max(0.0, self.totalDistance - self.vehicleNaviTbtAnchorOdom)
    floor_dist = max(0.0, raw_dist - decoded["step_m"])
    if decoded["carplay"] and traveled > max(VEHICLE_NAVI_TBT_CARPLAY_STALE_MIN_M, 2.0 * decoded["step_m"]):
      floor_dist = 0.0  # frozen CarPlay distance: the displayed value no longer bounds the real one
    interp_dist = max(floor_dist, self.vehicleNaviTbtAnchorDist - traveled)
    ret.vehicleNaviTurnInfo = decoded["turn_info"]
    ret.vehicleNaviTurnDistance = float(interp_dist)
    ret.vehicleNaviTurnNextDistance = float(decoded["next_dist_m"])
    ret.vehicleNaviTurnDisplayType = decoded["display_type"]
    ret.vehicleNaviAvailable = True
    return False
