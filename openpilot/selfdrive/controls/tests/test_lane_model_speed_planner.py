"""Exercise the production planner's mode routing without the native MPC/IPC backend."""

import ast
from pathlib import Path
from types import SimpleNamespace

import numpy as np
import pytest

from openpilot.selfdrive.controls.lib.lane_boundary_clamp import LaneBoundaryClamp, clamp_maneuver_active
from openpilot.selfdrive.controls.lib.lane_boundary_profiles import ClampProfile, VEHICLE_PROFILES
from openpilot.selfdrive.controls.lib.lane_model_speed import LaneModelSpeedGuard
from opendbc.car.lateral_geometry import LateralGeometry


class StubMpc:
  def reset(self, x0):
    self.x_sol = np.zeros((33, 4))
    self.u_sol = np.zeros((32, 1))
    self.solution_status = 0
    self.cost = 0.0

  def set_weights(self, *args):
    pass

  def run(self, x0, p, y, heading, yaw_rate):
    self.input_speed = p[:, 0].copy()
    self.input_geometry = p[:, 1].copy()
    self.input_y = y.copy()
    self.input_heading = heading.copy()
    self.input_yaw_rate = yaw_rate.copy()


class StubLanePlanner:
  def __init__(self):
    self.debugText = ''

  def parse_model(self, md):
    pass

  def get_d_path(self, cs, speed, t, path, curve_speed):
    return path, self.lanefull_mode


def make_planner(cp=None, *, settings=None, now_ns=lambda: 1_000_000_000):
  # Compile the complete, unchanged production class. Only the numerical MPC,
  # lane geometry, Params and IPC imports are substituted for routing tests.
  source = Path(__file__).parents[1] / 'lib/lateral_planner.py'
  tree = ast.parse(source.read_text(encoding='utf8'))
  values = {} if settings is None else settings
  params = SimpleNamespace(get=values.get, get_int=lambda key: int(values.get(key, 1)), get_float=lambda key: float(values.get(key, 1.0)))
  namespace = {
    'np': np,
    'DT_MDL': 0.05,
    'TRAJECTORY_SIZE': 33,
    'MIN_SPEED': 1.0,
    'LAT_MPC_N': 32,
    'Params': lambda: params,
    'LateralMpc': StubMpc,
    'LanePlanner': StubLanePlanner,
    'LaneBoundaryClamp': LaneBoundaryClamp,
    'clamp_maneuver_active': clamp_maneuver_active,
    'LaneModelSpeedGuard': LaneModelSpeedGuard,
    'LateralGeometry': LateralGeometry,
    'time': SimpleNamespace(monotonic=lambda: now_ns() / 1e9, monotonic_ns=now_ns),
    'log': SimpleNamespace(Desire=SimpleNamespace(none=0)),
  }
  names = {'LateralPlanner', 'smooth_moving_avg', 'yaw_from_path_no_scipy'}
  exec(
    compile(ast.Module(body=[n for n in tree.body if isinstance(n, (ast.ClassDef, ast.FunctionDef)) and n.name in names],
                       type_ignores=[]), str(source), 'exec'),
    namespace,
  )
  cp = cp or SimpleNamespace(carFingerprint='', wheelbase=2.7, centerToFront=1.1, mass=1800, tireStiffnessFront=110000, tireStiffnessRear=100000)
  return namespace['LateralPlanner'](cp)


def inputs(speed=30.0, start=30.0, end=30.0, lane_speed=1):
  model = SimpleNamespace(
    position=SimpleNamespace(x=np.linspace(0, 300, 33), y=np.zeros(33), z=np.zeros(33), t=np.linspace(0, 10, 33)),
    orientation=SimpleNamespace(x=np.zeros(33), z=np.zeros(33)),
    orientationRate=SimpleNamespace(z=np.zeros(33)),
    velocity=SimpleNamespace(x=np.linspace(start, end, 33), y=np.zeros(33), z=np.zeros(33)),
    acceleration=SimpleNamespace(x=np.zeros(33)),
    meta=SimpleNamespace(desire=0, laneWidthLeft=3.5, laneWidthRight=3.5),
  )
  return {
    'modelV2': model,
    'carState': SimpleNamespace(vEgo=speed, useLaneLineSpeed=lane_speed),
    'controlsState': SimpleNamespace(curvature=0.0),
    'liveParameters': SimpleNamespace(centerToFrontRatio=0.0),
    'carrotMan': SimpleNamespace(vTurnSpeed=200),
  }


def update(planner, sm):
  planner.update(sm, SimpleNamespace(atc_active=False))
  return planner.lanelines_active


def test_actual_planner_immediately_routes_mismatched_speed_to_laneless():
  planner = make_planner()
  for _ in range(21):
    update(planner, inputs())
  assert planner.lanelines_active
  assert not update(planner, inputs(29.04, 9.93, 12.09))
  # The fix changes eligibility, not model geometry, MPC speed or actuator limits.
  assert planner.v_plan[0] == 9.93
  for _ in range(20):
    assert not update(planner, inputs())
  assert update(planner, inputs())


def test_original_deceleration_and_explicit_laneless_remain_effective():
  planner = make_planner()
  for _ in range(30):
    assert not update(planner, inputs(lane_speed=0))
  for _ in range(30):
    update(planner, inputs())
  assert planner.lanelines_active
  assert not update(planner, inputs(30, 30, 15))


def test_missing_model_speed_cannot_reuse_lane_mode_eligibility():
  planner = make_planner()
  for _ in range(21):
    update(planner, inputs())
  sm = inputs()
  sm['modelV2'].velocity.x = []
  assert not update(planner, sm)
  for _ in range(20):
    assert not update(planner, inputs())
  assert update(planner, inputs())


@pytest.mark.parametrize('fingerprint,enabled,expected_y', [
  ('KIA_K8_HEV_1ST_GEN', True, None), ('KIA_K8_HEV_1ST_GEN', False, None),
  ('KIA_K8_HEV_PE', True, .25), ('TEST_SEDAN', True, .40),
  ('KIA_K8_HEV_PE', False, None), ('UNREGISTERED', True, None),
])
def test_planner_clamps_after_path_offset_and_passes_consistent_mpc_heading(monkeypatch, fingerprint, enabled, expected_y):
  monkeypatch.setitem(VEHICLE_PROFILES, 'TEST_SEDAN', ClampProfile(lane_cm=120, edge_cm=95, steer_gain_tenths=8))
  # The unshifted y=0.15 path clears this straight right boundary. Adding
  # PathOffset moves it to 0.50 m, inside both registered lane margins.
  cp = SimpleNamespace(carFingerprint=fingerprint, wheelbase=2.7, centerToFront=1.1, mass=1800, tireStiffnessFront=110000, tireStiffnessRear=100000)
  now = 1_000_000_000
  planner = make_planner(cp, settings={'PathOffset': 35, 'ClampEnable': enabled}, now_ns=lambda: now)

  class PlannerMessages(dict):
    def all_checks(self, services):
      return all(service in self for service in services)

  sm = PlannerMessages(inputs(speed=16., start=16., end=16.))
  sm['carControl'] = SimpleNamespace(latActive=True)
  cs, md = sm['carState'], sm['modelV2']
  cs.canValid, cs.steeringPressed, cs.leftBlinker, cs.rightBlinker = True, False, False, False
  md.meta.laneChangeState = 0
  x = np.arange(33) * 3.
  md.position.x, md.position.y = x, np.full(33, .15)
  right = SimpleNamespace(x=[0., 96.], y=[1.60, 1.60])
  md.laneLines, md.laneLineProbs, md.laneLineStds = [None, None, right, None], [0., 0., 1., 0.], [1., 1., .05, 1.]
  sm.logMonoTime = {}
  for _ in range(25):
    sm.logMonoTime['modelV2'] = now
    update(planner, sm)
    now += 50_000_000
  assert planner.lanelines_active
  mpc = planner.lat_mpc
  if expected_y is not None:
    assert mpc.input_y[0] == pytest.approx(.50)  # Current position anchored.
    assert mpc.input_y[x == 18].item() == pytest.approx(expected_y)
    assert np.allclose(mpc.input_y[x >= 30], .50)
    assert np.any(mpc.input_heading < -1e-4) and np.any(mpc.input_heading > 1e-4)
    assert np.any(np.abs(mpc.input_yaw_rate) > 1e-4)
    yaw = planner.update.__globals__['yaw_from_path_no_scipy']
    expected_heading, expected_rate = yaw(np.column_stack((x, mpc.input_y, np.zeros_like(x))), mpc.input_speed)
    np.testing.assert_allclose(mpc.input_heading, expected_heading)
    np.testing.assert_allclose(mpc.input_yaw_rate, expected_rate)
  else:
    np.testing.assert_allclose(mpc.input_y, .50)
    np.testing.assert_allclose(mpc.input_heading, 0., atol=1e-8)
  # Both driver takeover and a lane-change indication remove the path addition.
  for control_input in ('steeringPressed', 'rightBlinker'):
    setattr(cs, control_input, True)
    sm.logMonoTime['modelV2'] = now
    update(planner, sm)
    np.testing.assert_allclose(mpc.input_y, .50)
    np.testing.assert_allclose(mpc.input_heading, 0., atol=1e-8)
    setattr(cs, control_input, False)
    now += 50_000_000
    if control_input == 'steeringPressed' and expected_y is not None:
      sm.logMonoTime['modelV2'] = now
      update(planner, sm)
      assert mpc.input_y[x == 18].item() == pytest.approx(expected_y)
      now += 50_000_000
