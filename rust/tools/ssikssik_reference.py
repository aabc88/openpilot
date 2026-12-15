"""Offline Python reference for the fixed EV4 comparison. One contiguous window per invocation."""
import argparse
import sys
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch  # noqa: TID251 - standalone replay has no pytest dependency

from openpilot.cereal import log

# Python equivalents of the test settings in ssikssik_ev4.json. This harness
# never loads a vehicle Params store or accepts live Bluetooth commands.
SETTINGS = {
  "LaneChangeBsd": 1, "LaneLineCheck": 1, "BlinkerLatchedTurn": 30, "CanfdBlinkerKick": 1, "AutoBlinkerControl": 2,
  "AutoOvertakeEnabled": 1, "AutoOvertakeReturnEnabled": 1, "AutoOvertakeMinSpeed": 50, "AutoOvertakeSpeedDropPct": 10,
  "AutoOvertakeMaxDropPct": 40, "AutoOvertakeFastSpeedDiff": 7, "AutoOvertakeSlowTime": 5, "AutoOvertakeCooldown": 10,
  "VehicleNaviJunctionAssist": 1, "KeepRightLaneTime": 30, "AtcPreLaneChange": 1, "AtcPreLaneChangeDistance": 2000,
  "AtcCityPreLaneChangeDistance": 500,
}


class ReplayParams:
  def get(self, key, *args, **kwargs):
    return str(SETTINGS.get(key, 0)).encode()

  def get_bool(self, key, *args, **kwargs):
    return bool(SETTINGS.get(key, 0))

  def get_int(self, key, *args, **kwargs):
    return int(SETTINGS.get(key, 0))

  def get_float(self, key, *args, **kwargs):
    return float(SETTINGS.get(key, 0))


def number(value):
  return int(getattr(value, "raw", value))


def rows(paths):
  # This tool runs in a standalone interpreter. Never unload extension
  # modules imported with desire_helper (NumPy cannot be re-initialized).
  sys.modules.setdefault("openpilot.common.params", SimpleNamespace(Params=ReplayParams, ParamKeyType=None))
  from openpilot.selfdrive.controls.lib import desire_helper as dh
  from openpilot.selfdrive.controls.lib.desire_lib import ev4_overtake

  now = 0
  clock = SimpleNamespace(monotonic=lambda: now * 1e-9, time=lambda: now * 1e-9, monotonic_ns=lambda: now,
                          CLOCK_MONOTONIC=1, clock_gettime_ns=lambda clock: now)
  latest = {}
  left_until = right_until = 0
  required = {"carState", "carControl", "radarState", "carrotMan"}

  def fresh(name):
    event = latest[name]
    return event.valid and 0 <= now - event.logMonoTime < 350_000_000

  # The traffic history reads its own time module. Host processing speed
  # must not reset or extend the 200 ms interval between radar samples.
  with (patch.object(dh, "Params", ReplayParams), patch.object(dh, "read_json", lambda path, default: default),
        patch.object(dh, "time", clock), patch.object(ev4_overtake, "time", clock)):
    helper = dh.DesireHelper(fingerprint="KIA_EV4", boundary_indicator_supported=True)
    ev4 = False
    for path in paths:
      for event in log.Event.read_multiple_bytes(path.read_bytes()):
        kind = event.which()
        if kind == "carParams":
          if event.carParams.carFingerprint != "KIA_EV4":
            raise ValueError("expected KIA_EV4 input")
          ev4 = True
          continue
        if event.logMonoTime < now:
          raise ValueError("expected ordered events in one contiguous window")
        if kind in required:
          latest[kind] = event
        if kind != "modelV2" or not required.issubset(latest):
          continue
        if not ev4:
          raise ValueError("missing EV4 carParams before first model frame")
        model = event.modelV2
        if len(model.meta.desireState) < 5 or len(model.laneLines) < 4 or len(model.roadEdges) < 2:
          raise ValueError("incomplete model frame")
        now = event.logMonoTime
        cs = latest["carState"].carState.as_builder()
        cc = latest["carControl"].carControl
        if cc.leftBlinker:
          left_until = now + 1_000_000_000
        if cc.rightBlinker:
          right_until = now + 1_000_000_000
        if now <= left_until:
          cs.leftBlinker = False
        if now <= right_until:
          cs.rightBlinker = False
        valid = event.valid and fresh("carState") and fresh("carControl")
        assistant = valid and fresh("radarState")
        helper.update(cs.as_reader(), model, cc.latActive, model.meta.desireState[3] + model.meta.desireState[4],
                      latest["carrotMan"].carrotMan, latest["radarState"].radarState, indicator_valid=valid,
                      assistant_valid=assistant, atc_valid=assistant and fresh("carrotMan"))
        yield (now, number(helper.lane_change_state), number(helper.lane_change_direction), number(helper.desire),
               number(helper.auto_turn_signal), number(helper.blinker_hold_direction), int(cc.latActive))


if __name__ == "__main__":
  parser = argparse.ArgumentParser(description=__doc__)
  parser.add_argument("segments", nargs="+", type=Path)
  for row in rows(parser.parse_args().segments):
    print(*row)
