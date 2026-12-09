"""Offline A/B replay of stock fork observations through CarrotServ and DesireHelper.

From a built openpilot checkout, pass consecutive K8 PE rlog.zst files in drive order:
  python -m tools.carrot_navi_lab.fork_atc_replay --output result.csv SEGMENT...
Use --at-ns with a logMonoTime landmark to score [-45, +20] seconds after warming
the CAN parser on earlier segments. --pre-lane enables the optional early move in
both runs. This is a stock-navigation-only experiment with recorded driver inputs,
model, radar, lateral engagement and vTurn. It cannot predict a changed trajectory.
"""
import argparse
import csv
import json
import math
import time
from collections import defaultdict
from contextlib import ExitStack
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch

import zstandard

from opendbc.car.hyundai import carstate, hyundaicanfd
from opendbc.car.hyundai.interface import CarInterface
from opendbc.car.hyundai.values import CAR
from openpilot.cereal import log
from openpilot.selfdrive.carrot import carrot_serv
from openpilot.selfdrive.controls.lib import desire_helper


def fork_input(cs, observation, *, explicit_seen=False, external=False):
  """Copy a valid, forward fork into a private replay frame. Never mutate the recorded state."""
  if (observation is None or explicit_seen or external or not cs.canValid or cs.canTimeout
      or str(cs.gearShifter) != "drive" or not math.isfinite(cs.vEgo) or cs.vEgo < 15 / 3.6
      or cs.vehicleNaviTurnSource == 1 or cs.vehicleNaviTurnInfo > 0):
    return cs
  direction = {"left": 3, "right": 4}.get(observation.side)
  distance = observation.distance
  if direction is None or not math.isfinite(distance) or not 0 < distance <= 2500:
    return cs
  frame = cs.as_builder()
  frame.vehicleNaviTurnSource = 2
  frame.vehicleNaviTurnInfo = direction
  frame.vehicleNaviTurnDistance = float(distance)
  frame.vehicleNaviTurnDisplayType = 0  # Geometry has no explicit exit icon.
  return frame.as_reader()


class ReplayParams:
  """Parameter reads and writes stay local to this replay."""

  def __init__(self, values):
    self.values = values.copy()

  def get(self, key, *args, **kwargs):
    return str(self.values.get(key, 0))

  def get_int(self, key):
    return int(float(self.get(key)))

  def get_float(self, key):
    return float(self.get(key))

  def get_bool(self, key):
    return bool(self.get_int(key))

  def put(self, key, value):
    self.values[key] = value

  put_bool = put_int = put_nonblocking = put


def receiver(cp):
  # PE recordings previously carried the pre-facelift fingerprint. Only the
  # replay copy is changed. No controller, sendcan socket or hardware is opened.
  if cp.carFingerprint not in (CAR.KIA_K8_HEV_1ST_GEN.value, CAR.KIA_K8_HEV_PE.value):
    raise ValueError("Expected a K8 Hybrid PE recording")
  cp.carFingerprint = CAR.KIA_K8_HEV_PE.value
  ci = CarInterface.__new__(CarInterface)
  ci.CP, ci.frame, ci.v_ego_cluster_seen = cp, 0, False
  ci.CS = carstate.CarState(cp)
  ci.can_parsers = ci.CS.get_can_parsers(cp)
  for parser in ci.can_parsers.values():
    parser.controls_ready = True
  return ci


class Inputs(dict):
  def __init__(self):
    super().__init__()
    self.valid, self.alive, self.updated = (defaultdict(bool) for _ in range(3))
    self.alive['carState'] = self.alive['selfdriveState'] = True


class Trial:
  def __init__(self):
    self.nav = carrot_serv.CarrotServ()
    self.nav._update_gps = lambda *_: 0.
    self.nav._read_ramp_status = self.nav._read_turn_status = lambda: None
    self.dh = desire_helper.DesireHelper()
    self.dh.bluetooth_commands.read = lambda **_: None
    self.sm = Inputs()
    self.cm = None
    self.last = 0

  def send(self, name, msg):
    if name == 'carrotMan':
      self.cm = msg.carrotMan

  def step(self, state, obs, seen, events, now, can_ts, odo):
    model = events['modelV2']
    ctrl = events['carControl'].carControl
    md = model.modelV2
    valid = state.canValid and not state.canTimeout and 0 <= now - can_ts < 350_000_000
    if self.cm is None or model.logMonoTime - self.last >= 85_000_000:
      self.last = model.logMonoTime
      self.sm['carState'] = fork_input(state, obs if valid else None, explicit_seen=seen)
      self.sm.valid['carState'] = valid
      self.sm['selfdriveState'] = SimpleNamespace(distanceTraveled=odo)
      vturn = float(events['carrotMan'].carrotMan.vTurnSpeed) or 250.
      self.nav.update_navi('', self.sm, self, vturn, [], [], 250., 'gpsLocationExternal')

    def fresh(key):
      return events[key].valid and 0 <= now - events[key].logMonoTime < 350_000_000

    ok = valid and model.valid and fresh('carControl')
    desires = md.meta.desireState
    prob = desires[log.Desire.laneChangeLeft] + desires[log.Desire.laneChangeRight]
    self.dh.update(state, md, ctrl.latActive, prob, self.cm, events['radarState'].radarState,
                   indicator_valid=ok, indicator_curvature=ctrl.actuators.curvature,
                   atc_valid=ok and fresh('radarState') and 0 <= now - self.last < 350_000_000)
    return (self.cm.atcType, self.cm.desiredSpeed, self.cm.desiredSource, self.dh.lane_change_state,
            self.dh.lane_change_direction, self.dh.auto_turn_signal)


def replay(paths, output, at_ns=None, pre_lane=False):
  defaults = json.loads((Path(carrot_serv.__file__).parents[1] / 'carrot_settings.json').read_text(encoding='utf8'))
  settings = {p['name']: p['default'] for p in defaults['params'] if 'default' in p}
  settings.update(VehicleNaviRouteDrive=1, VehicleNaviAtcSeparateSettings=1, VehicleNaviAtcMode=2,
                  VehicleNaviAtcPreLaneChange=int(pre_lane), VehicleNaviAtcMapChange=0, VehicleNaviCanControl=1,
                  VehicleNaviCurveControl=0, AutoTurnControl=0, IsMetric=1)
  rx = ReplayParams(dict(HyundaiCameraSCC=2, VehicleNaviCanControl=1, VehicleSpeedCameraDistanceTime=60,
                         AutoNaviSpeedDecelRate=120, ControlsReady=1, VehicleNaviForkShadow=1, VehicleNaviRouteDrive=1,
                         VehicleNaviAtcSeparateSettings=1, VehicleNaviJunctionAssist=1, FingerPrints="{0: {}, 1: {}, 2: {}}"))
  writer = csv.writer(output)
  fields = ('atc', 'speed_kph', 'source', 'lane_state', 'lane_direction', 'auto_signal')
  writer.writerow(['mono_ns', 'relative_s', 'speed_kph', 'fork_side', 'distance_m', 'left_line', 'right_line',
                   'lat_active', 'long_active'] + [prefix + key for prefix in ('base_', 'trial_') for key in fields])
  ci = state = None
  seen = False
  latest = {}
  can_ts = now = count = 0
  with ExitStack() as ctx:
    for module in (carstate, hyundaicanfd):
      ctx.enter_context(patch.object(module, 'Params', lambda *_: rx))
    for module in (carrot_serv, desire_helper):
      ctx.enter_context(patch.object(module, 'Params', lambda *_: ReplayParams(settings)))
    ctx.enter_context(patch.object(time, 'monotonic', lambda: now * 1e-9))
    base, trial = Trial(), Trial()
    for path in paths:
      with path.open('rb') as raw, zstandard.ZstdDecompressor().stream_reader(raw) as stream:
        blob = stream.read()
      if ci is None:
        cp = next((m.carParams.as_builder() for m in log.Event.read_multiple_bytes(blob) if m.which() == 'carParams'), None)
        if cp is None:
          raise ValueError("First segment is missing carParams")
        ci = receiver(cp)
      for event in log.Event.read_multiple_bytes(blob):
        kind, stamp = event.which(), event.logMonoTime
        if at_ns is not None and stamp > at_ns + 20_000_000_000:
          return count
        if kind == 'can':
          if not event.valid:
            state = None
            continue
          if stamp < can_ts:
            raise ValueError("CAN time moved backwards. Check segment order.")
          can_ts = stamp
          packets = [(x.address, bytes(x.dat), x.src) for x in event.can]
          state = ci.update([(stamp, packets)])
          seen |= state.vehicleNaviTurnSource == 1
        if kind in ('modelV2', 'carControl', 'radarState', 'carrotMan'):
          latest[kind] = event
        if kind != 'modelV2' or len(latest) < 4 or state is None or (at_ns is not None and stamp < at_ns - 45_000_000_000):
          continue
        now = max(now, can_ts, *(msg.logMonoTime for msg in latest.values()))
        odo = ci.CS.totalDistance
        candidate = ci.CS.navi_fork.reported
        obs = SimpleNamespace(side=candidate[1], distance=candidate[0] - odo) if candidate else None
        args = (seen, latest, now, can_ts, odo)
        original = base.step(state.as_reader(), None, *args)
        result = trial.step(state.as_reader(), obs, *args)
        ctrl = latest['carControl'].carControl
        writer.writerow([stamp, round((stamp - at_ns) * 1e-9, 3) if at_ns is not None else '', round(state.vEgo * 3.6, 1),
                         obs.side if obs else '', round(obs.distance, 1) if obs else '', state.leftLaneLine, state.rightLaneLine,
                         ctrl.latActive, ctrl.longActive, *original, *result])
        count += 1
  return count


if __name__ == '__main__':
  parser = argparse.ArgumentParser(description=__doc__)
  parser.add_argument('segments', type=Path, nargs='+')
  parser.add_argument('--output', type=Path, required=True)
  parser.add_argument('--at-ns', type=int)
  parser.add_argument('--pre-lane', action='store_true')
  args = parser.parse_args()
  with args.output.open('x', encoding='utf-8-sig', newline='') as out:
    ticks = replay(args.segments, out, args.at_ns, args.pre_lane)
  if not ticks:
    parser.error('No paired frames. Check the time range and required rlog streams.')
  print(f'{ticks} paired frames written to {args.output}')
