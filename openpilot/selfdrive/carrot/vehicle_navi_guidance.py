"""Priority, display labels and turn mapping for stock navigation."""
import time

STOCK_ROUNDABOUT_GUIDANCE = {
  0x43: ("right", {"ko": "회전교차로 출구", "en": "Roundabout exit", "zh": "环岛出口"}),
  0x60: ("", {"ko": "회전교차로 진입", "en": "Enter roundabout", "zh": "进入环岛"}),
  0x69: ("", {"ko": "회전교차로 진입", "en": "Enter roundabout", "zh": "进入环岛"}),
}
ROUNDABOUT_GUIDANCE = {
  **STOCK_ROUNDABOUT_GUIDANCE,
  0x44: ("right", {"ko": "회전교차로 우측 연결로", "en": "Roundabout right bypass", "zh": "环岛右侧连接道"}),
  0x45: ("left", {"ko": "회전교차로 좌측 방향 출구", "en": "Roundabout exit to the left", "zh": "环岛左侧出口"}),
  0x66: ("", {"ko": "회전교차로 통과", "en": "Continue through roundabout", "zh": "通过环岛"}),
}


class VehicleNaviGuidance:
  def _vehicle_navi_tbt_label(self, display_type, turn_info):
    lang = getattr(self, "lang", "en")
    if display_type in (0x47, 0x0D) and turn_info == 1:
      labels = {"ko": "좌측 방향", "en": "Slight left", "zh": "向左前方"}
      return labels.get(lang, labels["en"])
    if display_type in (0xA4, 0x11, 0x51, 0x93, 0x95) or (display_type == 0x2C and turn_info in (2, 4)):
      labels = {"ko": "우측 출구", "en": "Right exit", "zh": "右侧出口"}
      return labels.get(lang, labels["en"])
    if display_type == 0xA1:
      labels = {"ko": "고속도로 진입", "en": "Highway entry", "zh": "进入高速"}
      return labels.get(lang, labels["en"])
    by_turn = {
      1: {"ko": "좌회전", "en": "Left turn", "zh": "左转"},
      2: {"ko": "우회전", "en": "Right turn", "zh": "右转"},
      3: {"ko": "좌측 분기", "en": "Left fork", "zh": "左侧分岔"},
      4: {"ko": "우측 분기", "en": "Right fork", "zh": "右侧分岔"},
      6: {"ko": "톨게이트", "en": "Tollgate", "zh": "收费站"},
      7: {"ko": "유턴", "en": "U-turn", "zh": "掉头"},
      8: {"ko": "목적지", "en": "Destination", "zh": "目的地"},
    }
    entry = by_turn.get(int(turn_info))
    return entry.get(lang, entry["en"]) if entry is not None else ""

  @staticmethod
  def _vehicle_navi_tbt_maneuver(display_type, turn_info):
    if display_type in (0x47, 0x0D) and turn_info == 1:
      return "turn", "slight left"
    if display_type in (0xA4, 0x11, 0x51, 0x93, 0x95) or (display_type == 0x2C and turn_info in (2, 4)):
      return "off ramp", "right"
    if display_type == 0xA1:
      return "on ramp", "right"
    return {
      1: ("turn", "left"),
      2: ("turn", "right"),
      3: ("fork", "left"),
      4: ("fork", "right"),
      6: ("notification", "straight"),
      7: ("turn", "uturn"),
      8: ("arrive", "straight"),
    }.get(int(turn_info), ("invalid", ""))

  def _apply_vehicle_navi_tbt(self, CS, delta_dist=0.0):
    self.vehicle_navi_guidance = None
    if (not getattr(self, "vehicleNaviRouteDrive", False) or self.external_navigation_active
        or self.xTurnInfo >= 0 or getattr(self, "nGoPosDist", 0) > 0 or CS is None):
      self.vehicle_navi_tbt_hold = None
      self.vehicle_navi_tbt_display_type = 0
      if getattr(self, "vehicle_navi_tbt_active", False):
        if not self.external_navigation_active and self.xTurnInfo < 0:
          self.szTBTMainText = ""
        self.vehicle_navi_tbt_active = False
      return
    turn_info = int(getattr(CS, "vehicleNaviTurnInfo", -1))
    turn_dist = float(getattr(CS, "vehicleNaviTurnDistance", 0.0))
    display_type = int(getattr(CS, "vehicleNaviTurnDisplayType", 0))
    source = int(getattr(CS, "vehicleNaviTurnSource", 0))
    horizon_turn = source in (2, 3)
    if source == 3 and not (getattr(self, "vehicleNaviForkAtc", False) and turn_info in (3, 4) and
                            0 < turn_dist <= 2000 and CS.canValid and not CS.canTimeout and str(CS.gearShifter) == "drive" and
                            CS.vEgo >= 15 / 3.6 and CS.vehicleNaviCurveRoadAllowed and CS.vehicleNaviCurveRouteActive and
                            CS.vehicleNaviCurveRouteState == 1 and display_type == 0):
      turn_info = -1
    if horizon_turn:
      # ADASIS owns its bounded intersection hold and route-reset lifecycle.
      # Never extend an old explicit TBT across this source transition.
      self.vehicle_navi_tbt_hold = None
    now = time.monotonic()

    # Hyundai/Kia 0x2A3 often switches to the next far maneuver (or straight/waypoint) at 0..20 m before the
    # intersection apex, whereas external nav holds turn left/right through -50 m past the turn point.
    # Keep a bounded hold (-35 m / 8 s) for close city turns (1/2) unless route cancels/reroutes/arrives/times out.
    cancel_display_types = (0x00, 0x02, 0x03, 0x08, 0x09)
    hold = getattr(self, "vehicle_navi_tbt_hold", None)
    if hold is not None:
      stock_roundabout_near = turn_info == 10 and display_type in STOCK_ROUNDABOUT_GUIDANCE and turn_dist <= 60.0
      advanced_same_route = (
        display_type not in cancel_display_types and
        (turn_info != hold["turn_info"] or turn_dist > max(45.0, hold["dist_m"] + 40.0))
      )
      if advanced_same_route and not stock_roundabout_near:
        hold["dist_m"] -= max(0.0, float(delta_dist))
        if hold["dist_m"] > -35.0 and now < hold["expires"]:
          self.xTurnInfo = hold["turn_info"]
          self.xDistToTurn = hold["dist_m"]
          self.vehicle_navi_tbt_display_type = hold["display_type"]
          self.szTBTMainText = self._vehicle_navi_tbt_label(hold["display_type"], hold["turn_info"])
          self.vehicle_navi_tbt_active = True
          return
      self.vehicle_navi_tbt_hold = None

    if 1 <= turn_info <= 8 and (turn_dist >= 0.0 or (horizon_turn and turn_info in (1, 2) and -35.0 < turn_dist < 0.0)):
      self.xTurnInfo = turn_info
      self.xDistToTurn = turn_dist
      self.vehicle_navi_tbt_display_type = display_type
      self.szTBTMainText = self._vehicle_navi_tbt_label(display_type, turn_info)
      self.vehicle_navi_tbt_active = True
      if not horizon_turn and turn_info in (1, 2) and turn_dist <= 35.0:
        if (turn_dist <= 0.0 and hold is not None
            and hold["turn_info"] == turn_info and hold["display_type"] == display_type):
          # Do not re-arm dist_m=0 / expires=+8s while CAN stays stuck at 0 m (e.g. CarPlay 66 m 0 m hold in 3a2).
          # Keep counting down from 0 m so switching to a new maneuver afterwards releases immediately.
          hold["dist_m"] = min(0.0, hold["dist_m"]) - max(0.0, float(delta_dist))
          self.vehicle_navi_tbt_hold = hold
        else:
          self.vehicle_navi_tbt_hold = {
            "turn_info": turn_info,
            "display_type": display_type,
            "dist_m": turn_dist,
            "expires": now + 8.0,
          }
    else:
      if getattr(self, "vehicle_navi_tbt_active", False):
        self.szTBTMainText = ""
        self.vehicle_navi_tbt_active = False
      self.vehicle_navi_tbt_display_type = 0
      if turn_info == 9 and turn_dist >= 0.0:
        self.vehicle_navi_guidance = ("continue", "straight", turn_dist, "")
      elif turn_info == 10 and turn_dist >= 0.0 and display_type in ROUNDABOUT_GUIDANCE:
        modifier, labels = ROUNDABOUT_GUIDANCE[display_type]
        self.vehicle_navi_guidance = ("roundabout", modifier, turn_dist, labels.get(self.lang, labels["en"]))
