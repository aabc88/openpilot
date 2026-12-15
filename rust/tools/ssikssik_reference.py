"""Offline Python reference for the fixed EV4 comparison. One contiguous window per invocation."""
import argparse
import sys
from contextlib import contextmanager, ExitStack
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


@contextmanager
def comparison_policy(helper, traffic, policy):
  """Isolate policy choices in the offline reference. The default is unchanged."""
  if policy not in ("original", "full-hold", "guarded"):
    raise ValueError("unknown comparison policy")
  with ExitStack() as stack:
    if policy != "original":
      stack.enter_context(patch.object(traffic, "changed_since_cancel", lambda self, cs: False))
    if policy == "guarded":
      original = helper._ev4_return_would_catch_up

      def blocked(self, distance, relative, v_ego, obj=None):
        # Require both the current Python check and the existing Rust gap.
        return (distance + min(relative, 0.) * 10. < max(25., v_ego * 2.75) or
                original(self, distance, relative, v_ego, obj))

      stack.enter_context(patch.object(traffic, "left_opening_margin", lambda self, obj: 0.))
      stack.enter_context(patch.object(helper, "_ev4_return_would_catch_up", blocked))
    yield


def segment_events(path):
  if path.suffix != ".zst":
    yield from log.Event.read_multiple_bytes(path.read_bytes())
    return
  from rust.tools.ssikssik_ev4_receipts import read_segment

  with path.open("rb") as stream:
    data, complete = read_segment(stream)
  if not complete:
    raise ValueError("truncated rlog")
  # Publications from distinct processes can interleave within one rlog.
  topics = {"carParams", "carState", "carControl", "radarState", "carrotMan", "modelV2"}
  events = (e for e in log.Event.read_multiple_bytes(bytes(data)) if e.which() in topics)
  yield from sorted(events, key=lambda e: e.logMonoTime)


def rows(paths, policy="original"):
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
  with (comparison_policy(dh.DesireHelper, ev4_overtake.EV4OvertakeTraffic, policy),
        patch.object(dh, "Params", ReplayParams), patch.object(dh, "read_json", lambda path, default: default),
        patch.object(dh, "time", clock), patch.object(ev4_overtake, "time", clock)):
    helper = dh.DesireHelper(fingerprint="KIA_EV4", boundary_indicator_supported=True)
    ev4 = False
    for path in paths:
      for event in segment_events(path):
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
  parser.add_argument("--policy", choices=("original", "full-hold", "guarded"), default="original",
                      help="diagnostic only, compare the full cancellation wait and optionally both gap checks")
  args = parser.parse_args()
  for row in rows(args.segments, args.policy):
    print(*row)
