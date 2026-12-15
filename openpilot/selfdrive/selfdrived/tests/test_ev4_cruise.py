import pytest

from openpilot.cereal import car, log
from openpilot.selfdrive.selfdrived.ev4_cruise import EV4CruiseGate

PARAMETER = 189 | 8192


class Status(dict):
  def __init__(self, *, timestamp=1., valid=True, **changes):
    panda = {'safetyModel': 'hyundaiCanfd', 'safetyParam': PARAMETER, 'alternativeExperience': 1, 'controlsAllowed': True}
    super().__init__(pandaStates=[log.PandaState(**(panda | changes))])
    self.logMonoTime = {'pandaStates': int(timestamp * 1e9)}
    self.valid = valid

  def all_checks(self, topics):
    assert topics == ['pandaStates']
    return self.valid


def gate(model='hyundaiCanfd', param=PARAMETER, experience=1):
  return EV4CruiseGate(car.CarParams(safetyConfigs=[{'safetyModel': model, 'safetyParam': param}], alternativeExperience=experience))


def press(policy, button='accelCruise', **changes):
  cs = car.CarState(gearShifter='drive', buttonEvents=[{'type': button, 'pressed': True}], **changes)
  assert policy.filter_events([], cs, Status(), 1.01, 1.01) == []
  return policy


def filter_request(policy, cs, status, *, now=1.1):
  events = [log.OnroadEvent(name=n) for n in ('buttonEnable', 'buttonCancel', 'pedalPressed', 'controlsMismatch')]
  result = policy.filter_events(events, cs, status, now, now)
  assert [str(e.name) for e in result if str(e.name) != 'buttonEnable'] == ['buttonCancel', 'pedalPressed', 'controlsMismatch']
  return any(e.name == log.OnroadEvent.EventName.buttonEnable for e in result)


@pytest.mark.parametrize('changes', [
  {'controlsAllowed': False}, {'safetyParam': 189}, {'safetyModel': 'hyundai'}, {'alternativeExperience': 0},
  {'safetyRxChecksInvalid': True}, {'heartbeatLost': True}, {'faults': ['relayMalfunction']},
  {'valid': False}, {'timestamp': 0.89}, {'timestamp': 1.11},
])
def test_automatic_engagement_requires_recent_matching_panda_permission(changes):
  cs = car.CarState(gearShifter='drive', activateCruise=1)
  assert not filter_request(gate(), cs, Status(**changes))
  assert cs.activateCruise == 1  # History consumes the edge, even if authority arrives later.


def test_pre_braking_grant_cannot_authorize_pedal_release():
  policy = gate()
  request = car.CarState(gearShifter='drive', activateCruise=1)
  assert filter_request(policy, request, Status())
  assert policy.filter_events([], car.CarState(gearShifter='drive', brakePressed=True), Status(), 1.02, 1.02) == []
  assert not filter_request(policy, request, Status())
  assert filter_request(policy, request, Status(timestamp=1.05))
  missing = Status()
  missing['pandaStates'].clear()
  assert not filter_request(gate(), request, missing)


@pytest.mark.parametrize('button,pressed,enabled,allowed', [
  ('accelCruise', False, True, True), ('decelCruise', False, True, True),
  ('accelCruise', True, True, False), ('decelCruise', False, False, False), ('gapAdjustCruise', False, True, False),
])
def test_only_physical_res_set_release_can_precede_panda_status(button, pressed, enabled, allowed):
  cs = car.CarState(gearShifter='drive', buttonEnable=enabled, buttonEvents=[{'type': button, 'pressed': pressed}])
  assert filter_request(press(gate(), button), cs, Status(controlsAllowed=False)) == allowed


def test_classic_pedal_interceptor_and_existing_canfd_modes_are_unchanged():
  assert filter_request(gate('hyundai'), car.CarState(), Status(controlsAllowed=False))
  assert filter_request(gate(param=189), car.CarState(), Status(controlsAllowed=False))


@pytest.mark.parametrize('changes', [
  {'gearShifter': 'reverse'}, {'gearShifter': 'park'}, {'brakePressed': True}, {'regenBraking': True}, {'activateCruise': -1},
])
def test_physical_button_release_cannot_override_inhibit(changes):
  cs = car.CarState(**({'gearShifter': 'drive', 'buttonEnable': True, 'buttonEvents': [{'type': 'accelCruise'}]} | changes))
  assert not filter_request(press(gate()), cs, Status())


def test_physical_release_obeys_disengage_on_gas():
  cs = car.CarState(gearShifter='drive', gasPressed=True, buttonEnable=True, buttonEvents=[{'type': 'decelCruise'}])
  assert not filter_request(press(gate(experience=0), 'decelCruise'), cs, Status(alternativeExperience=0))
  assert filter_request(press(gate(), 'decelCruise'), cs, Status(controlsAllowed=False))


@pytest.mark.parametrize('changes', [
  {'safetyModel': 'hyundai'}, {'safetyParam': 189}, {'safetyRxChecksInvalid': True}, {'heartbeatLost': True},
  {'valid': False}, {'timestamp': 0.89},
])
def test_physical_release_still_requires_matching_healthy_panda(changes):
  cs = car.CarState(gearShifter='drive', buttonEnable=True, buttonEvents=[{'type': 'accelCruise'}])
  assert not filter_request(press(gate()), cs, Status(**changes))


@pytest.mark.parametrize('interrupt', [
  {'brakePressed': True}, {'activateCruise': -1}, {'buttonEvents': [{'type': 'cancel', 'pressed': True}]},
  {'buttonEvents': [{'type': 'mainCruise', 'pressed': True}]},
])
def test_inhibit_discards_pending_press(interrupt):
  policy = press(gate())
  policy.filter_events([], car.CarState(gearShifter='drive', **interrupt), Status(), 1.05, 1.05)
  cs = car.CarState(gearShifter='drive', buttonEnable=True, buttonEvents=[{'type': 'accelCruise'}])
  assert not filter_request(policy, cs, Status(timestamp=1.06))


def test_switch_without_neutral_drops_both_releases():
  policy = press(gate())
  switch = [{'type': 'accelCruise'}, {'type': 'decelCruise', 'pressed': True}]
  assert not filter_request(policy, car.CarState(gearShifter='drive', buttonEnable=True, buttonEvents=switch), Status())
  cs = car.CarState(gearShifter='drive', buttonEnable=True, buttonEvents=[{'type': 'decelCruise'}])
  assert not filter_request(policy, cs, Status(timestamp=1.12), now=1.17)


def test_invalid_can_breaks_button_cycle_and_discards_old_grant():
  policy = press(gate())
  policy.invalidate(1.05)
  cs = car.CarState(gearShifter='drive', buttonEnable=True, buttonEvents=[{'type': 'accelCruise'}])
  assert not filter_request(policy, cs, Status(timestamp=1.06))
  assert not filter_request(policy, car.CarState(gearShifter='drive', activateCruise=1), Status())


@pytest.mark.parametrize('changes,allowed', [
  ({'faultStatus': 'faultTemp', 'faults': ['interruptRateCan1']}, True),
  ({'faultStatus': 'faultPerm', 'faults': ['interruptRateCan1']}, False),
  ({'faults': ['interruptRateCan2', 'relayMalfunction']}, False),
  ({'faults': ['interruptRateCan1'], 'canState0': {'errorPassive': True}}, False),
  ({'canState1': {'busOff': True}}, False),
  ({'canState2': {'errorPassive': True}}, False),
])
def test_latched_rate_flag_is_distinct_from_a_live_bus_fault(changes, allowed):
  cs = car.CarState(gearShifter='drive', buttonEnable=True, buttonEvents=[{'type': 'accelCruise'}])
  assert filter_request(press(gate()), cs, Status(controlsAllowed=False, **changes)) == allowed
