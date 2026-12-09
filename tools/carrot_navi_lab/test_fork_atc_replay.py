import time

import pytest

from opendbc.car import structs
from openpilot.cereal import log
from tools.carrot_navi_lab.fork_atc_replay import ReplayParams, Trial, carrot_serv, desire_helper


@pytest.mark.parametrize(('turn', 'expected'), [(3, 'fork left'), (4, 'fork right')])
def test_trial_uses_the_production_fork_source(monkeypatch, turn, expected):
  params = dict(VehicleNaviRouteDrive=1, VehicleNaviAtcSeparateSettings=1, VehicleNaviAtcMode=2,
                AutoNaviSpeedDecelRate=120, VehicleNaviAtcTurnEnd=6, IsMetric=1)
  for module in (carrot_serv, desire_helper):
    monkeypatch.setattr(module, 'Params', lambda *_: ReplayParams(params))
  state = structs.CarState.new_message(canValid=True, gearShifter='drive', speedLimit=40, vEgo=18.,
                                      vehicleNaviTurnInfo=turn, vehicleNaviTurnSource=3, vehicleNaviTurnDistance=120.,
                                      vehicleNaviCurveRouteState=1, vehicleNaviCurveRouteActive=True, vehicleNaviCurveRoadAllowed=True)
  ts = 15_000_000_000
  monkeypatch.setattr(time, "monotonic", lambda: ts * 1e-9)
  messages = {}
  for kind in ('modelV2', 'carControl', 'radarState', 'carrotMan'):
    msg = log.Event.new_message(logMonoTime=ts, valid=True)
    msg.init(kind)
    messages[kind] = msg
  md = messages['modelV2'].modelV2
  md.meta.desireState = [0.] * 8
  md.orientationRate.z = [0.] * 33
  md.laneLines = [{'x': list(range(33)), 'y': [y] * 33} for y in (-5.4, -1.8, 1.8, 5.4)]
  md.roadEdges = [{'x': list(range(33)), 'y': [y] * 33} for y in (-8., 8.)]
  md.laneLineProbs = [1.] * 4
  messages['carControl'].carControl.latActive = True
  state.tbtRearInputsAvailable = True
  state.tbtRightRearBlocked = False
  state.leftLaneLine = 11
  for enabled in (0, 1):
    params['VehicleNaviForkAtc'] = enabled
    trial = Trial()
    states = []

    def advance(ticks):
      nonlocal ts
      for _ in range(ticks):
        ts += 50_000_000
        for msg in messages.values():
          msg.logMonoTime = ts
        state.laneLineInfoMonoTime = ts - 10_000_000
        trial.step(state.as_reader(), messages, ts, ts, 100.)
        states.append((trial.dh.lane_change_state, trial.dh.auto_turn_signal))

    state.rightLaneLine = 11
    state.rightBlindspot = False
    state.vehicleNaviTurnDistance = 300.
    advance(30)
    state.vehicleNaviTurnDistance = 120.
    advance(12)
    assert trial.cm.atcType == (expected if enabled else 'none')
    assert trial.cm.vehicleNaviAtcActive == bool(enabled)
    assert state.vehicleNaviTurnSource == 3
    assert all(signal == log.LaneChangeDirection.none for _, signal in states)
    if turn == 4:
      state.rightLaneLine = 10
      state.rightBlindspot = True
      advance(18)
      assert all(signal == log.LaneChangeDirection.none and phase != log.LaneChangeState.laneChangeStarting
                 for phase, signal in states)
      state.rightBlindspot = False
      states.clear()
      advance(60)
      assert ((log.LaneChangeState.laneChangeStarting, log.LaneChangeDirection.right) in states) == bool(enabled)
