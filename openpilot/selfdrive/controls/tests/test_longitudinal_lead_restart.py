import ast
from pathlib import Path
from types import SimpleNamespace

import numpy as np
import pytest

from openpilot.selfdrive.controls.lib.longitudinal_lead_restart import (
  LeadRestart, MAX_SPEED, PREVIEW_SECONDS, RANGE_NOISE, forward_speed, restart_command, restart_target,
)


def radar_state(*, distance=5.5, speed=0.0, relative_speed=None, acceleration=0.0,
                track=41, measured=True, cut_in=False, competing_lead=False):
  return SimpleNamespace(
    leadOne=SimpleNamespace(status=True, radar=measured, radarTrackId=track, dRel=distance,
                            vLead=speed, vRel=speed if relative_speed is None else relative_speed, aLeadK=acceleration),
    leadTwo=SimpleNamespace(status=competing_lead, radar=True, radarTrackId=42, dRel=distance - 0.5),
    leadCutInRisk=SimpleNamespace(status=cut_in),
  )


def update(restart, now, radar, *, radar_time=None, enabled=True, should_stop=False,
           stopped=True, v_ego=0.0, brake_released=True):
  return restart.update(
    radar, now=now, radar_time=now if radar_time is None else radar_time, enabled=enabled,
    should_stop=should_stop, stopped=stopped, v_ego=v_ego, brake_released=brake_released,
  )


def hold_behind_lead(restart):
  for index in range(7):
    assert not update(restart, 1.0 + index * 0.05, radar_state(), should_stop=True, brake_released=False)


def depart(restart, *, brake_released=True, v_ego=0.0):
  hold_behind_lead(restart)
  outcomes = []
  for index in range(1, 11):
    elapsed = index * 0.05
    lead = radar_state(distance=5.5 + elapsed * 1.0, speed=1.0)
    outcomes.append(update(restart, 1.30 + elapsed, lead, brake_released=brake_released, v_ego=v_ego))
  return outcomes


def test_tracks_a_genuine_stop_then_waits_for_range_increase_and_brake_release():
  restart = LeadRestart()
  assert not any(depart(restart, brake_released=False))
  assert update(restart, 1.85, radar_state(distance=6.05, speed=1.0))

  restart = LeadRestart()
  outcomes = depart(restart)
  assert not any(outcomes[:4])
  assert outcomes[-1]


def test_tiny_negative_speed_during_reported_standstill_is_measurement_jitter():
  assert depart(LeadRestart(), v_ego=-0.001)[-1]


def test_stationary_samples_are_required_and_duplicate_radar_does_not_extend_history():
  restart = LeadRestart()
  for index in range(7):
    assert not update(restart, 1.0 + index * 0.05, radar_state(), radar_time=1.0, should_stop=True)
  for index in range(10):
    lead = radar_state(distance=5.8 + index * 0.05, speed=1.0)
    assert not update(restart, 1.35 + index * 0.05, lead)


def test_slow_departure_keeps_the_confirmed_stop_anchor_until_normal_stop_releases():
  restart = LeadRestart()
  hold_behind_lead(restart)
  for index in range(1, 13):
    elapsed = 0.05 * index
    silent_departure = radar_state(distance=5.5 + elapsed * 0.25, speed=0.25)
    assert not update(restart, 1.30 + elapsed, silent_departure, should_stop=True, brake_released=False)
  assert update(restart, 1.95, radar_state(distance=5.77, speed=0.4))


@pytest.mark.parametrize('lead_changes', [
  {'track': 42},
  {'measured': False},
  {'cut_in': True},
  {'competing_lead': True},
  {'distance': 5.65, 'relative_speed': -0.25},
  {'speed': 0.0, 'acceleration': -1.0},
])
def test_unsafe_lead_update_immediately_clears_departure_evidence(lead_changes):
  restart = LeadRestart()
  assert depart(restart)[-1]
  changed = radar_state(**({'distance': 6.05, 'speed': 1.0} | lead_changes))
  assert not update(restart, 1.85, changed)
  assert not update(restart, 1.90, radar_state(distance=6.1, speed=1.0))


@pytest.mark.parametrize('veto', [
  {'enabled': False},
  {'should_stop': True},
  {'brake_released': False},
  {'radar_time': 1.5},
  {'stopped': False, 'v_ego': 5.1 / 3.6},
  {'stopped': False, 'v_ego': -0.1},
])
def test_controls_radar_and_speed_vetoes_prevent_launch_assist(veto):
  restart = LeadRestart()
  assert depart(restart)[-1]
  assert not update(restart, 1.85, radar_state(distance=6.05, speed=1.0), **veto)


def test_creeping_without_completing_launch_cannot_extend_departure_window():
  restart = LeadRestart()
  assert depart(restart)[-1]
  # RESTART_SECONDS is 3.0 s from release (t=1.35), so the window ends at 4.35.
  for index in range(11, 62):
    elapsed = index * 0.05
    ready = update(restart, 1.30 + elapsed, radar_state(distance=5.5 + elapsed, speed=1.0))
  assert not ready
  assert not update(restart, 4.45, radar_state(distance=8.60, speed=1.0))


def target(base=0.35, future=0.9, ceiling=1.0, *, distance=6.0):
  return restart_target(base, future, ceiling, lead_distance=distance, v_ego=0.15,
                        stop_distance=5.3, t_follow=0.88, comfort_brake=2.4, danger_factor=0.8)


@pytest.mark.parametrize(('base', 'future', 'ceiling', 'expected'), [
  (0.35, 0.9, 1.0, 0.55),
  (0.5, 0.9, 1.0, 0.6),
  (0.35, 0.9, 0.45, 0.45),
  (0.35, 0.4, 1.0, 0.4),
])
def test_target_is_bounded_by_the_existing_future_plan_and_acceleration_limits(base, future, ceiling, expected):
  accel, min_range = target(base, future, ceiling)
  assert accel == pytest.approx(expected)
  # stop_distance is capped at RESTART_STOP_DISTANCE_MAX (2.0 m) for a
  # standstill restart, so min_range sits near ~2.1-2.3 m, not near 5.3 m.
  assert 1.8 < min_range < 2.6


@pytest.mark.parametrize(('base', 'future', 'ceiling', 'distance'), [
  (-0.1, 0.9, 1.0, 6.0),
  (0.0, 0.9, 1.0, 6.0),
  (0.3, 0.2, 1.0, 6.0),
  (0.3, 0.9, 0.2, 6.0),
  (0.7, 0.9, 1.0, 6.0),
  # 4.1 m is now allowed (min_range is ~2.2 m after the stop-distance cap),
  # so the too-close case uses 1.5 m, which is still below min_range.
  (0.3, 0.9, 1.0, 1.5),
  (0.3, float('nan'), 1.0, 6.0),
  (0.3, 0.9, 1.0, float('nan')),
])
def test_target_cannot_raise_a_nonpositive_plan_or_spend_the_braking_reserve(base, future, ceiling, distance):
  accel, _ = target(base, future, ceiling, distance=distance)
  assert accel == 0.0


def test_close_stop_behind_lead_can_restart():
  # Regression: route 00000535 seg 12 stopped 4.0 m behind the lead and the
  # restart never fired because min_range was ~5 m (stop_distance 6.0 m).
  # With the stop-distance cap, min_range is ~2.2 m, so a 4.0 m gap fires.
  accel, min_range = target(0.3, 0.9, 1.0, distance=4.0)
  assert accel == pytest.approx(0.5)
  assert min_range < 4.0


def command(output=0.29, *, plan_changes=None, state_changes=None, lead_changes=None, radar_valid=True, plan_age=0.05):
  plan = SimpleNamespace(aTarget=0.35, k8LeadRestartAccel=0.5, k8LeadRestartTrackId=41, k8LeadRestartMinRange=4.7,
                         allowThrottle=True, fcw=False, shouldStop=False)
  car_state = SimpleNamespace(k8ServiceBrakeReleased=True, brakeHoldActive=False, canValid=True, parkingBrake=False,
                              brakePressed=False, gasPressed=False, gearShifter='drive', vEgo=0.1, standstill=False,
                              cruiseState=SimpleNamespace(standstill=False))
  for name, value in (plan_changes or {}).items():
    setattr(plan, name, value)
  for name, value in (state_changes or {}).items():
    setattr(car_state, name, value)
  lead = radar_state(**({'speed': 1.0} | (lead_changes or {})))
  return restart_command(output, plan, car_state, lead, radar_valid, plan_age)


def test_valid_command_adds_only_the_planned_bonus_to_the_existing_positive_output():
  assert command() == pytest.approx(0.44)
  assert command(output=0.45) == pytest.approx(0.5)
  assert command(state_changes={'vEgo': -0.001, 'standstill': True}) == pytest.approx(0.44)
  assert command(output=0.53, plan_changes={'k8LeadRestartAccel': float(np.float32(0.60))}) == pytest.approx(0.60)


@pytest.mark.parametrize('veto', [
  {'output': -0.3},
  {'output': 0.0},
  {'output': 0.6},
  {'plan_changes': {'k8LeadRestartAccel': 0.0}},
  {'plan_changes': {'shouldStop': True}},
  {'plan_changes': {'fcw': True}},
  {'plan_changes': {'allowThrottle': False}},
  {'plan_changes': {'k8LeadRestartMinRange': float('nan')}},
  {'plan_changes': {'k8LeadRestartMinRange': 0.0}},
  {'state_changes': {'k8ServiceBrakeReleased': False}},
  {'state_changes': {'canValid': False}},
  {'state_changes': {'brakePressed': True}},
  {'state_changes': {'vEgo': -0.001, 'standstill': False}},
  {'state_changes': {'vEgo': -0.05, 'standstill': True}},
  {'lead_changes': {'cut_in': True}},
  {'lead_changes': {'track': 42}},
  {'lead_changes': {'distance': 4.6}},
  {'lead_changes': {'relative_speed': -0.1}},
  {'radar_valid': False},
  {'plan_age': 0.2},
])
def test_controller_keeps_its_baseline_when_any_launch_condition_changes(veto):
  assert command(**veto) == veto.get('output', 0.29)


@pytest.fixture
def planner_restart():
  # Run the production planner hook without instantiating the native MPC solver.
  path = Path(__file__).resolve().parents[1] / 'lib' / 'longitudinal_planner.py'
  tree = ast.parse(path.read_text(encoding='utf-8'))
  planner = next(node for node in tree.body if isinstance(node, ast.ClassDef) and node.name == 'LongitudinalPlanner')
  method = next(node for node in planner.body if isinstance(node, ast.FunctionDef) and node.name == 'update_k8_lead_restart')
  ns = {'np': np, 'MAX_SPEED': MAX_SPEED, 'PREVIEW_SECONDS': PREVIEW_SECONDS, 'RANGE_NOISE': RANGE_NOISE,
        'forward_speed': forward_speed, 'restart_target': restart_target, 'CONTROL_N_T_IDX': np.linspace(0.0, 0.6, 7)}
  exec(compile(ast.Module(body=[method], type_ignores=[]), str(path), 'exec'), ns)

  class SubMaster(dict):
    checks_ok = True

    def all_checks(self, service_list):
      return self.checks_ok and all(service in self.logMonoTime for service in service_list)

  sm = SubMaster(carState=SimpleNamespace(canValid=True, gearShifter='drive', brakePressed=False, gasPressed=False,
                                          parkingBrake=False, brakeHoldActive=False, standstill=True, vEgo=0.0,
                                          k8ServiceBrakeReleased=False),
                 carControl=SimpleNamespace(longActive=True), radarState=radar_state())
  carrot = SimpleNamespace(soft_hold_active=False, lane_change_active=False, atc_active=False,
                           prepare_control_active=False, start_decision=None, stop_distance=5.3, comfort_brake=2.4)
  mpc = SimpleNamespace(mode='acc', solution_status=0, crash_cnt=0, source='lead0', predicted_danger_margin=1.0,
                        t_follow=0.88, lead_danger_factor=0.8)
  state = SimpleNamespace(allow_throttle=True, mpc=mpc, k8_lead_restart=LeadRestart(),
                          params=SimpleNamespace(get_bool=lambda key: key == 'K8LeadRestart'),
                          output_should_stop=True, output_a_target=0.35, output_a_target_base=0.35,
                          a_desired_trajectory=np.array([0.0, 0.1, 0.22, 0.35, 0.43, 0.55, 0.59]))

  def step(now, *, blocked=False):
    sm.logMonoTime = dict.fromkeys(('carState', 'carControl', 'controlsState', 'radarState', 'modelV2'), round(now * 1e9))
    ns['update_k8_lead_restart'](state, sm, carrot, action_t=0.30, max_accel=1.0, blocked=blocked)
    return state.k8_restart_target

  for index in range(7):
    assert step(1.0 + index * 0.05) == 0.0
  state.output_should_stop = False
  sm['carState'].k8ServiceBrakeReleased = True
  for index in range(1, 10):
    elapsed = index * 0.05
    sm['radarState'] = radar_state(distance=5.5 + elapsed, speed=1.0)
    step(1.30 + elapsed)

  sm['radarState'] = radar_state(distance=6.0, speed=1.0)
  return step, state, sm, carrot


def test_planner_supplies_a_separate_restart_target_without_modifying_its_base_plan(planner_restart):
  step, state, _, _ = planner_restart
  trajectory = state.a_desired_trajectory.copy()
  assert step(1.80) == pytest.approx(0.55)
  assert state.k8_restart_min_range == pytest.approx(6.0 - RANGE_NOISE)
  assert state.output_a_target == state.output_a_target_base == 0.35
  assert not state.output_should_stop
  np.testing.assert_array_equal(state.a_desired_trajectory, trajectory)


@pytest.mark.parametrize(('cruise_speed', 'expected'), [(0.5, 0.0), (12.0, 0.55)])
def test_planner_cruise_source_requires_speed_headroom_and_same_departing_lead(planner_restart, cruise_speed, expected):
  step, state, _, carrot = planner_restart
  state.mpc.source = 'cruise'
  carrot.v_cruise = cruise_speed
  assert step(1.80) == pytest.approx(expected)


@pytest.mark.parametrize('veto', ['disabled', 'blocked', 'stale', 'signal_hold', 'cut_in',
                                  'different_lead_source', 'solver_risk', 'slowing_plan', 'baseline_brakes'])
def test_planner_withholds_restart_target_when_base_plan_has_priority(planner_restart, veto):
  step, state, sm, carrot = planner_restart
  if veto == 'disabled':
    state.params.get_bool = lambda _: False
  elif veto == 'stale':
    sm.checks_ok = False
  elif veto == 'signal_hold':
    carrot.start_decision = SimpleNamespace(hold=True)
  elif veto == 'cut_in':
    sm['radarState'].leadCutInRisk.status = True
  elif veto == 'different_lead_source':
    state.mpc.source = 'lead1'
  elif veto == 'solver_risk':
    state.mpc.predicted_danger_margin = -0.1
  elif veto == 'slowing_plan':
    state.a_desired_trajectory[4] = 0.26
  elif veto == 'baseline_brakes':
    state.output_a_target = -0.4

  baseline = state.output_a_target
  assert step(1.80, blocked=(veto == 'blocked')) == 0.0
  assert state.output_a_target == baseline
