from types import SimpleNamespace

import pytest

from opendbc.car import structs
from tools.carrot_navi_lab.fork_atc_replay import fork_input


def state(**kwargs):
  defaults = dict(canValid=True, gearShifter='drive', vEgo=20., vehicleNaviTurnInfo=-1, vehicleNaviTurnSource=2)
  return structs.CarState.new_message(**(defaults | kwargs)).as_reader()


@pytest.mark.parametrize(('side', 'turn'), [('left', 3), ('right', 4)])
def test_private_fork_copy(side, turn):
  recorded = state()
  trial = fork_input(recorded, SimpleNamespace(side=side, distance=148.75))
  assert (trial.vehicleNaviTurnInfo, trial.vehicleNaviTurnDistance, trial.vehicleNaviTurnDisplayType) == (turn, 148.75, 0)
  assert recorded.vehicleNaviTurnInfo == -1 and recorded.vehicleNaviTurnDistance == 0


@pytest.mark.parametrize('distance', [0, -1, 2501, float('inf'), float('nan')])
def test_reject_invalid_distance(distance):
  recorded = state()
  assert fork_input(recorded, SimpleNamespace(side='right', distance=distance)) is recorded


@pytest.mark.parametrize('changes', [
  dict(canValid=False), dict(canTimeout=True), dict(gearShifter='park'), dict(vEgo=3.),
  dict(vEgo=float('nan')), dict(vehicleNaviTurnSource=1), dict(vehicleNaviTurnInfo=2),
])
def test_reject_invalid_or_busy_state(changes):
  recorded = state(**changes)
  assert fork_input(recorded, SimpleNamespace(side='right', distance=180.)) is recorded


def test_no_guess_or_priority_override():
  recorded = state()
  obs = SimpleNamespace(side='left', distance=100.)
  assert fork_input(recorded, None) is recorded
  assert fork_input(recorded, SimpleNamespace(side='unknown', distance=100.)) is recorded
  assert fork_input(recorded, obs, explicit_seen=True) is recorded
  assert fork_input(recorded, obs, external=True) is recorded
