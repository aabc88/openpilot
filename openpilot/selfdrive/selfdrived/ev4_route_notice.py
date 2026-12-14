"""Display-only notices. Never infer an exit direction from a road junction."""

from openpilot.cereal import log
from openpilot.selfdrive.controls.lib.desire_lib.lane_estimator import freeway_prep_distance

EventName = log.OnroadEvent.EventName


class EV4RouteNotice:
  def __init__(self):
    self.candidate = None
    self.since = 0.
    self.last = -1e9
    self.last_guidance = -1e9
    self.shown = False

  def update(self, cs, nav, valid, prep_distance, now):
    candidate = None
    if not valid or nav.externalRouteActive or not cs.canValid or not 0 <= now - self.last <= .25:
      self.last_guidance = -1e9
    if valid and cs.canValid and cs.vehicleNaviMainline and cs.vehicleNaviTurnSource == 1 and not nav.externalRouteActive:
      distance = cs.vehicleNaviTurnDistance
      lane, count = cs.vehicleNaviCurrentLane, cs.vehicleNaviLaneCount
      if cs.vehicleNaviTurnInfo > 0 and distance > 0:
        self.last_guidance = now
      # Only extend the manual reminder on a confirmed multi-lane approach.
      # Keep the automatic start distance, direction and driver veto separate.
      if (nav.vehicleNaviAtcActive and nav.atcType == 'fork right prepare' and nav.xTurnInfo == cs.vehicleNaviTurnInfo == 4 and
          not cs.vehicleNaviTurnDistanceUnconfirmed and abs(nav.xDistToTurn - distance) <= 30 and
          1 <= lane <= count - 2 and count == cs.vehicleNaviMappedLaneCount < 15 and not cs.vehicleNaviForkLaneHold and
          500 < distance <= freeway_prep_distance(count - lane, prep_distance)):
        candidate = EventName.checkExitLane
      # The head unit can explicitly withdraw guidance (0x08) as an exit
      # approaches. Keep the stale direction out of both steering and speech.
      elif (0 <= now - self.last_guidance <= 3. and cs.vehicleNaviTurnDisplayType == 0x08 and cs.vehicleNaviTurnInfo < 0 and nav.xDistToTurn <= 0 and
            cs.vehicleNaviJunctionType == 1 and cs.vehicleNaviJunctionSide in (1, 2) and 0 < cs.vehicleNaviJunctionDistance <= 250):
        candidate = EventName.checkRouteGuidance

    if candidate != self.candidate or not 0 <= now - self.last <= .25:
      self.candidate = candidate
      self.since = now
      self.shown = False
    self.last = now
    if candidate is not None and not self.shown and now - self.since >= .5:
      self.shown = True
      return candidate
    return None
