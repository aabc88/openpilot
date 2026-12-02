"""Regression tests for the isolated K8 ramp speed gate."""

from math import nan

import pytest

from openpilot.selfdrive.carrot.stock_navi_ramp import CURVE_RADIUS_SCALE, PROFILE, ROAD, SEGMENT, StockNaviRamp


SECOND = 1_000_000_000


def test_curve_radius_scale_matches_upstream_decoder():
  """ej 램프의 반경 스케일은 upstream 커브 디코더와 같아야 한다.

  upstream carstate.py의 VEHICLE_NAVI_CURVE_RADIUS_SCALE(3.8)과 동기화됨.
  둘 중 하나만 바꾸면 같은 CAN 곡률 코드에 서로 다른 목표 속도가 나와
  중재자(arbitrator)가 두 시스템을 오가며 속도가 튀게 된다.
  스케일을 바꿀 때는 carstate.py 값과 함께 바꿀 것.
  """
  assert CURVE_RADIUS_SCALE == 3.8


def wire(offset, *, path=8, kind=0, span=0, code=0, state=0):
  bits = offset | (path << 13) | (state << 22) | (span << 23) | (code << 33) | (kind << 53)
  return bits.to_bytes(8, 'little')


def road(link, fork=0):
  return bytes([link | (fork << 3)]) + bytes(7)


def snapshot(remaining=80, *, angle=18.28, route=1, age=0., alternative='straight', child=True):
  alt = {'marker': 73, 'routeBit': 1, 'direction': alternative, 'child': {'offsetM': 80} if child else None}
  candidate = {'marker': 169, 'path': 8, 'direction': 'right', 'angleDeg': angle, 'routeBit': 1,
               'routeStateAtReception': 1, 'ageS': 1., 'remainingM': remaining, 'alternatives': [alt]}
  return {'routeState': route, 'routeAgeS': age, 'candidate': candidate, 'otherTurns': []}


def cap(ramp, now, shadow, **conditions):
  defaults = {'enabled': True, 'manual_right': True, 'manual_left': False, 'camera_right': False,
              'ego_kph': 72., 'decel_rate': .8}
  return ramp.speed_cap(now, shadow, **(defaults | conditions))


@pytest.fixture
def ramp():
  policy = StockNaviRamp()
  policy.update_motion(0, 20, True)
  policy.update_frame(0, SEGMENT, 0, wire(0, state=1))
  policy.update_frame(0, ROAD, 0, road(1, 2))
  policy.update_frame(0, PROFILE, 0, wire(44, kind=16, span=19, code=1))
  policy.update_frame(0, PROFILE, 0, wire(110, kind=1, span=25, code=487))
  policy.update_frame(0, PROFILE, 0, wire(125, kind=1, span=25, code=488))
  return policy


def test_requires_enabled_and_physical_right_on_mainline(ramp):
  assert cap(ramp, 0, {}, enabled=False) is None
  assert cap(ramp, 0, snapshot(), manual_right=False, camera_right=True) is None
  assert cap(ramp, 0, snapshot(), manual_left=True) is None
  assert 50 < cap(ramp, 0, snapshot()) < 75


def test_slowdown_cap_falls_on_confirmed_approach_before_ramp_entry(ramp):
  far = cap(ramp, 0, snapshot())
  for step in range(1, 16):
    now = step * SECOND // 10
    ramp.update_motion(now, 20, True)
    ramp.update_frame(now, ROAD, 0, road(1, 2))
  approach = snapshot(50)
  near = cap(ramp, now, approach)
  assert 40 < near < far < 72
  assert cap(ramp, now, approach, manual_right=False, camera_right=True) is None


@pytest.mark.parametrize('patch', [{'angle': 2.8}, {'remaining': 160}, {'route': 0}, {'age': 91},
                                  {'alternative': 'left'}, {'child': False}])
def test_rejects_mismatched_or_stale_route(ramp, patch):
  assert cap(ramp, 0, snapshot(**patch)) is None


def test_requires_fresh_bus_zero_road_and_motion(ramp):
  for step in range(1, 11):
    ramp.update_motion(step * SECOND // 4, 20., True)
  now = 5 * SECOND // 2
  ramp.update_frame(now, ROAD, 1, road(1, 2))
  assert cap(ramp, now, snapshot(30)) is None
  ramp.update_frame(now, ROAD, 0, road(1, 2))
  assert cap(ramp, now, snapshot(30)) is not None
  assert cap(ramp, now + SECOND // 3, snapshot(24)) is None
  ramp.update_motion(now, nan, False)
  assert cap(ramp, now, snapshot(30)) is None


def test_camera_requires_both_fork_transition_and_gore_passed(ramp):
  for step in range(1, 40):
    now = step * SECOND // 10
    ramp.update_motion(now, 20., True)
    ramp.update_frame(now, ROAD, 0, road(2) if step >= 36 else road(1, 2))
    assert cap(ramp, now, snapshot(80 - 2 * step), manual_right=False, camera_right=True) is None
  now = 4 * SECOND
  ramp.update_motion(now, 20., True)
  ramp.update_frame(now, ROAD, 0, road(2))
  assert cap(ramp, now, snapshot(0), manual_right=False, camera_right=False) is None
  assert cap(ramp, now, snapshot(0), manual_right=False, camera_right=True) is not None
  for step in range(41, 48):
    now = step * SECOND // 10
    ramp.update_motion(now, 20., True)
    ramp.update_frame(now, ROAD, 0, road(2))
  assert cap(ramp, now, snapshot(0), manual_right=False, camera_right=False) is None
  assert cap(ramp, now, snapshot(0), enabled=False) is None
  assert cap(ramp, now, snapshot(0), manual_right=False, camera_right=True) is None


@pytest.mark.parametrize('state,path', [(0, 8), (2, 0)])
def test_explicit_epoch_change_clears_previous_geometry_even_while_off(ramp, state, path):
  assert cap(ramp, 0, snapshot()) is not None
  ramp.update_frame(0, SEGMENT, 0, wire(0, path=path, state=state))
  assert cap(ramp, 0, {}, enabled=False) is None
  ramp.update_frame(0, SEGMENT, 0, wire(0, state=1))
  assert cap(ramp, 0, snapshot()) is None


def test_rejects_isolated_curve_from_other_path(ramp):
  ramp.update_frame(0, SEGMENT, 0, wire(0, state=0))
  ramp.update_frame(0, SEGMENT, 0, wire(0, state=1))
  ramp.update_frame(0, PROFILE, 0, wire(44, kind=16, span=19, code=1))
  ramp.update_frame(0, PROFILE, 0, wire(110, kind=1, span=25, code=487))
  ramp.update_frame(0, PROFILE, 0, wire(125, path=9, kind=1, span=25, code=488))
  assert cap(ramp, 0, snapshot()) is None
