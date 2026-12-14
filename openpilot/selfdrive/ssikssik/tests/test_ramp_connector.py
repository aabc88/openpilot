from types import SimpleNamespace

import pytest

from openpilot.selfdrive.ssikssik import ssikssik_serv
from openpilot.selfdrive.ssikssik.tests.test_waze_mapbox_navigation import navigation as navigation_fixture

navigation = navigation_fixture


@pytest.fixture
def ramp(navigation, monkeypatch):
  serv, sm, values, update = navigation
  values.update(VehicleNaviRouteDrive=1, VehicleNaviCurveControl=1, VehicleNaviRampCurveControl=1,
                VehicleNaviCurveMppControl=1, VehicleNaviCurveSpeedFactor=120, VehicleNaviCurveCtrlEnd=5,
                AutoTurnControlHighwaySpeed=80)
  sm.alive['navInstruction'] = sm.valid['navInstruction'] = False
  cs = sm['carState']
  cs.vEgo = 20.
  cs.vEgoCluster = 76 / 3.6
  cs.canValid = cs.vehicleNaviControlledAccessRoad = cs.vehicleNaviCurveRoadAllowed = True
  cs.vehicleNaviMainline = True
  cs.vehicleNaviTurnInfo, cs.vehicleNaviTurnDisplayType, cs.vehicleNaviTurnSource = 4, 0x42, 1
  cs.vehicleNaviJunctionType = 1
  cs.vehicleNaviCurveIsRamp = True
  cs.vehicleNaviCurveSpeed, cs.vehicleNaviCurveCurvature = 63.87, 0.004
  clock = SimpleNamespace(now=100.)
  monkeypatch.setattr(ssikssik_serv, 'time', SimpleNamespace(monotonic=lambda: clock.now))
  monkeypatch.setattr(ssikssik_serv, 'read_ramp_status', lambda: None)

  def step(distance, dt=.05, delta=1.):
    clock.now += dt
    sm['selfdriveState'].distanceTraveled += delta
    cs.vehicleNaviTurnDistance = distance
    return update()[0]

  return serv, sm, cs, values, step


def test_right_fork_distance_reset_holds_the_outgoing_ramp_limit_only(ramp):
  serv, sm, cs, values, step = ramp
  assert step(9).desiredSpeed == 76
  cs.vehicleNaviCurveSpeed = 71.4
  msg = step(656)
  assert (msg.xTurnInfo, msg.xDistToTurn, msg.atcType) == (4, 656, 'fork right prepare')
  assert (msg.desiredSource, msg.desiredSpeed) == ('hda_ramp', 76)
  cs.vehicleNaviCurveRouteState, cs.vehicleNaviCurveSpeed = 2, 92.4
  assert step(631, 1., 20.).desiredSpeed == 76
  cs.vehicleNaviMainline = False
  cs.vehicleNaviJunctionType = 2
  cs.vehicleNaviCurveRouteState = 0
  cs.vehicleNaviCurveIsRamp = False
  cs.vehicleNaviCurveSpeed = cs.vehicleNaviCurveCurvature = 0.
  for distance in range(611, 450, -20):
    msg = step(distance, 1., 20.)
    assert (msg.desiredSource, msg.desiredSpeed) == ('hda_ramp', 76)
    assert msg.activeCarrot == 6
  # A closer, sharper path-8 curve can always ask for a lower speed.
  cs.vehicleNaviCurveSpeed, cs.vehicleNaviCurveCurvature, cs.vehicleNaviCurveDistance = 44.2, .01, 57.
  msg = step(430)
  assert (msg.desiredSource, msg.desiredSpeed) == ('hda_curve', 53)
  assert serv.atc_post_exit_hold is None and serv.atc_post_exit_arm is None


@pytest.mark.parametrize('field, value', [
  ('vehicleNaviCurveRouteState', 1), ('vehicleNaviCurveRouteState', 2), ('vehicleNaviCurveRouteActive', True),
  ('vehicleNaviCurveDistance', 75.), ('vehicleNaviCurveIsRamp', False), ('vehicleNaviCurveCurvature', 0.),
  ('vehicleNaviJunctionType', 0), ('vehicleNaviJunctionType', 2), ('vehicleNaviJunctionSide', 1),
  ('vehicleNaviTurnSource', 0), ('vehicleNaviIsolatedRightFork', True),
  ('vehicleNaviTurnSource', 2), ('vehicleNaviTurnInfo', 2), ('vehicleNaviTurnInfo', 9),
  ('vehicleNaviTurnDisplayType', 0x41), ('vehicleNaviCurveRoadAllowed', False), ('canValid', False),
  ('vehicleNaviTurnDistanceUnconfirmed', True), ('gasPressed', True), ('brakePressed', True),
  ('cruiseCancelState', True), ('vEgo', 10.), ('vEgoCluster', float('inf')),
])
def test_unconfirmed_or_unrelated_approach_never_arms(ramp, field, value):
  serv, _, cs, _, step = ramp
  setattr(cs, field, value)
  step(14)
  assert serv.ramp_connector is None


@pytest.mark.parametrize('distance, gap', [(90, .1), (201, .1), (1200, .1), (650, 1.6), (650, -.2)])
def test_small_distance_correction_far_fork_and_stale_arm_do_not_hold(ramp, distance, gap):
  serv, _, cs, _, step = ramp
  step(14)
  step(0)
  step(distance, gap)
  assert serv.ramp_connector is None


@pytest.mark.parametrize('field, value', [
  ('gasPressed', True), ('brakePressed', True), ('cruiseCancelState', True), ('canValid', False),
  ('vehicleNaviTurnDisplayType', 8), ('vehicleNaviTurnDisplayType', 9), ('vehicleNaviTurnDisplayType', 0x41),
  ('vehicleNaviTurnInfo', 3), ('vehicleNaviTurnInfo', 9), ('vehicleNaviTurnDistanceUnconfirmed', True),
  ('vehicleNaviCurveRouteActive', True), ('vehicleNaviCurveRouteState', 3), ('vehicleNaviCurveRoadAllowed', False),
])
def test_connector_release_cannot_revive_on_resumed_guidance(ramp, field, value):
  serv, _, cs, _, step = ramp
  step(12)
  step(650)
  assert serv.ramp_connector is not None
  original = getattr(cs, field)
  setattr(cs, field, value)
  step(649)
  assert serv.ramp_connector is None
  setattr(cs, field, original)
  step(648)
  assert serv.ramp_connector is None


@pytest.mark.parametrize('setting', ['VehicleNaviRouteDrive', 'AutoTurnControl', 'VehicleNaviCurveMppControl',
                                     'VehicleNaviRampCurveControl'])
def test_setting_off_revokes_connector(ramp, setting):
  serv, _, _, values, step = ramp
  step(12)
  step(650)
  values[setting] = 0
  step(649)
  assert serv.ramp_connector is None


@pytest.mark.parametrize('reason', ['mainline', 'time', 'distance', 'odometer', 'jump', 'gap', 'steering', 'mapbox', 'invalid'])
def test_connector_bounds_and_cancellation(ramp, reason):
  serv, sm, cs, values, step = ramp
  step(12)
  step(650)
  assert serv.ramp_connector is not None
  if reason == 'mainline':
    for i in range(4):
      step(630 - i * 20, 1., 20.)
  elif reason == 'time':
    cs.vehicleNaviMainline = cs.vehicleNaviControlledAccessRoad = False
    for i in range(11):
      step(633 - i * 17, 1., 17.)
  elif reason == 'distance':
    cs.vehicleNaviMainline = cs.vehicleNaviControlledAccessRoad = False
    for i in range(10):
      step(627 - i * 23, 1., 23.)
  elif reason == 'odometer':
    step(640, delta=-1.)
  elif reason == 'jump':
    step(900)
  elif reason == 'gap':
    step(640, 1.6)
  elif reason == 'steering':
    cs.steeringPressed, cs.steeringTorque = True, 300
    step(640)
  elif reason == 'mapbox':
    sm.valid['navInstruction'] = sm.alive['navInstruction'] = True
    step(640)
  elif reason == 'invalid':
    sm.valid['carState'] = False
    step(640)
  assert serv.ramp_connector is None


def test_no_downward_speed_step_at_distance_reset(ramp):
  serv, _, cs, _, step = ramp
  step(12)
  cs.vEgo, cs.vEgoCluster = 80 / 3.6, 84 / 3.6
  cs.vehicleNaviCurveSpeed = 92.4
  msg = step(650)
  assert msg.desiredSpeed == 84


def _ev4_approach(cs, values):
  values['CarName'] = 'KIA_EV4'
  cs.vehicleNaviExitPoints = [{'side': 2, 'distance': 21.}, {'side': 2, 'distance': 1369.}]


@pytest.mark.parametrize('early_frames', [0, 1, 2])
def test_ev4_ramp_profile_can_advance_before_the_distance_reset(ramp, early_frames):
  serv, _, cs, values, step = ramp
  _ev4_approach(cs, values)
  assert step(9).desiredSpeed == 76
  cs.vehicleNaviCurveSpeed, cs.vehicleNaviCurveDistance = 71.36, 2.28
  for _ in range(early_frames):
    msg = step(9)
    assert (msg.xDistToTurn, msg.desiredSpeed) == (9, 76)
  msg = step(655)
  assert (msg.xDistToTurn, msg.desiredSpeed, msg.desiredSource) == (655, 76, 'hda_ramp')
  assert step(635, 1., 20.).desiredSpeed == 76
  cs.vehicleNaviCurveSpeed = 52.
  assert step(634).desiredSpeed == 62
  cs.brakePressed = True
  step(633)
  assert serv.ramp_connector is None


@pytest.mark.parametrize('reason', ['other_car', 'unknown_car', 'second_exit', 'wrong_side', 'no_exit', 'far_exit',
                                    'next_turn', 'too_early', 'far_curve', 'distance_increase', 'stale', 'clock', 'odometer'])
def test_ramp_speed_rise_still_applies_without_a_single_fresh_ev4_exit(ramp, reason):
  _, _, cs, values, step = ramp
  _ev4_approach(cs, values)
  if reason == 'other_car':
    values['CarName'] = 'KIA_EV6'
  if reason == 'unknown_car':
    values.pop('CarName')
  if reason == 'second_exit':
    cs.vehicleNaviExitPoints[1].distance = 150.
  if reason == 'wrong_side':
    cs.vehicleNaviExitPoints[0].side = 1
  if reason == 'no_exit':
    cs.vehicleNaviExitPoints = []
  if reason == 'far_exit':
    cs.vehicleNaviExitPoints[0].distance = 99.
  if reason == 'next_turn':
    cs.vehicleNaviTurnNextDistance = 110.
  distance = 40 if reason == 'too_early' else 9
  assert step(distance).desiredSpeed == 76
  cs.vehicleNaviCurveSpeed = 71.36
  cs.vehicleNaviCurveDistance = 30. if reason == 'far_curve' else 2.
  dt = {'clock': -.1, 'stale': .3}.get(reason, .05)
  assert step(distance + int(reason == 'distance_increase'), dt, 10. if reason == 'odometer' else 1.).desiredSpeed == 85
  assert step(655).desiredSpeed == 85


@pytest.mark.parametrize('release', ['time', 'reset_late', 'rollback', 'slower', 'driver', 'cluster', 'nearby', 'second_exit', 'second_at_reset'])
def test_ev4_ramp_skew_is_short_and_cannot_initiate_braking(ramp, release):
  serv, _, cs, values, step = ramp
  _ev4_approach(cs, values)
  assert step(9).desiredSpeed == 76
  cs.vehicleNaviCurveSpeed, cs.vehicleNaviCurveDistance = 71.36, 2.
  assert step(9).desiredSpeed == 76
  if release == 'time':
    for _ in range(6):
      msg = step(9)
    assert msg.desiredSpeed == 85
  elif release == 'reset_late':
    assert step(655, .3).desiredSpeed == 85
  elif release == 'rollback':
    assert step(8, -.01).desiredSpeed == 85
    assert step(655).desiredSpeed == 85
  elif release == 'slower':
    cs.vehicleNaviCurveSpeed = 52.
    assert step(8).desiredSpeed == 62
  elif release == 'driver':
    cs.gasPressed = True
    step(8)
    assert serv.ramp_connector is None
  elif release == 'cluster':
    cs.vEgoCluster = 81. / 3.6
    assert step(8).desiredSpeed == 81
    assert step(655).desiredSpeed == 81
  elif release == 'nearby':
    step(140)
    assert serv.ramp_connector is None
  elif release in ('second_exit', 'second_at_reset'):
    cs.vehicleNaviExitPoints[1].distance = 125.
    if release == 'second_exit':
      assert step(8).desiredSpeed == 85
    assert step(655).desiredSpeed == 85
