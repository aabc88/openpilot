from types import SimpleNamespace

import pytest

from openpilot.cereal import car
from openpilot.selfdrive.selfdrived.ev4_route_notice import EV4RouteNotice, EventName
from openpilot.selfdrive.selfdrived.events import EVENTS, ET


@pytest.fixture
def approach():
  cs = car.CarState.new_message(canValid=True, vehicleNaviMainline=True, vehicleNaviTurnSource=1, vehicleNaviTurnInfo=4,
                                vehicleNaviTurnDistance=1987, vehicleNaviCurrentLane=3, vehicleNaviLaneCount=5,
                                vehicleNaviMappedLaneCount=5)
  nav = SimpleNamespace(externalRouteActive=False, vehicleNaviAtcActive=True, atcType='fork right prepare',
                        xTurnInfo=4, xDistToTurn=1987)
  return EV4RouteNotice(), cs, nav


@pytest.mark.parametrize('case', ['expected', 'disabled', 'external', 'already_near', 'no_lane', 'different_map', 'unconfirmed', 'hold'])
def test_preparation_notice_only_once_and_only_for_confirmed_approach(approach, case):
  notice, cs, nav = approach
  nav.externalRouteActive = case == 'external'
  cs.vehicleNaviForkLaneHold = case == 'hold'
  cs.vehicleNaviTurnDistanceUnconfirmed = case == 'unconfirmed'
  cs.vehicleNaviCurrentLane = {'no_lane': 0, 'already_near': 4}.get(case, 3)
  cs.vehicleNaviMappedLaneCount = 4 if case == 'different_map' else 5
  alerts = [notice.update(cs, nav, True, 0 if case == 'disabled' else 2000, i / 20.) for i in range(100)]
  assert list(filter(None, alerts)) == ([EventName.checkExitLane] if case == 'expected' else [])
  assert list(EVENTS[EventName.checkExitLane]) == [ET.WARNING]


@pytest.mark.parametrize('lane, count, limit, first', [
  (3, 5, 2000, 2500), (2, 5, 2000, 3000), (1, 6, 2000, 3500), (2, 4, 3400, 3500),
])
def test_manual_exit_reminder_scales_only_with_confirmed_lane_count(approach, lane, count, limit, first):
  notice, cs, nav = approach
  cs.vehicleNaviCurrentLane, cs.vehicleNaviLaneCount, cs.vehicleNaviMappedLaneCount = lane, count, count
  alerts = []
  for i in range(100):
    cs.vehicleNaviTurnDistance = nav.xDistToTurn = first + 20 - i
    if notice.update(cs, nav, True, limit, i / 20.) == EventName.checkExitLane:
      alerts.append(i)
  assert alerts == [30]
  assert nav.atcType == 'fork right prepare'


@pytest.mark.parametrize('case', ['expected', 'no_history', 'no_exit', 'too_far', 'external', 'invalid', 'gap', 'brief'])
def test_withdrawn_guidance_notice_never_infers_direction(approach, case):
  notice, cs, nav = approach
  if case != 'no_history':
    notice.update(cs, nav, True, 0, 0.)
  cs.vehicleNaviTurnDisplayType = 0x08
  cs.vehicleNaviTurnInfo = -1
  cs.vehicleNaviJunctionType, cs.vehicleNaviJunctionSide = 1, 0 if case == 'no_exit' else 2
  cs.vehicleNaviJunctionDistance = 600 if case == 'too_far' else 88
  nav.vehicleNaviAtcActive = False
  nav.externalRouteActive = case == 'external'
  nav.xDistToTurn, nav.xTurnInfo, nav.atcType = 0, -1, 'none'
  alerts = [notice.update(cs, nav, case != 'invalid', 0, i / 20. + (case == 'gap')) for i in range(1, 8 if case == 'brief' else 100)]
  assert list(filter(None, alerts)) == ([EventName.checkRouteGuidance] if case == 'expected' else [])
  assert list(EVENTS[EventName.checkRouteGuidance]) == [ET.WARNING]
  assert (nav.xTurnInfo, nav.atcType) == (-1, 'none')
