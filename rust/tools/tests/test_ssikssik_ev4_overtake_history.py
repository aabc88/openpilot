"""Offline Python reference cases for the deferred Rust EV4 traffic-history patch.

These tests check traffic evidence, not authorization to start a lane change.
They require neither generated cereal bindings nor vehicle parameters.
"""
import importlib.util
import sys
from pathlib import Path
from types import SimpleNamespace

import pytest

CONTROLS = Path(__file__).resolve().parents[3] / "openpilot/selfdrive/controls"
LEFT, RIGHT = 1, 2


@pytest.fixture
def scene(monkeypatch):
  # Avoid importing cereal just to obtain the three integer blinker constants.
  # Load a private module so neither the clock nor radar evidence leaks to other tests.
  spec = importlib.util.spec_from_file_location("ev4_history_reference", CONTROLS / "lib/desire_lib/ev4_overtake.py")
  module = importlib.util.module_from_spec(spec)
  with monkeypatch.context() as isolated:
    isolated.setitem(sys.modules, "openpilot.selfdrive.controls.lib.desire_lib.constants",
                     SimpleNamespace(BLINKER_NONE=0, BLINKER_LEFT=LEFT, BLINKER_RIGHT=RIGHT))
    spec.loader.exec_module(module)
  traffic = module.EV4OvertakeTraffic()
  car = SimpleNamespace(leftBlindspot=False, rightBlindspot=False, rightBlindspotOem=False,
                        tbtRearInputsAvailable=True, tbtRightRearBlocked=False)
  radar = SimpleNamespace(leadOne=None, leadLeft=None, leadRight=None)
  clock = SimpleNamespace(now=0.)
  module.time = SimpleNamespace(monotonic=lambda: clock.now)

  def tick(frame, *, valid=True, receipt=None):
    radar.mdMonoTime = 1_000_000_000 + frame * 50_000_000
    clock.now = radar.mdMonoTime * 1e-9 if receipt is None else receipt
    traffic.update(car, radar, valid)

  return traffic, car, radar, tick


def track(distance, speed=-2., track_id=1):
  return SimpleNamespace(dRel=distance, vRel=speed, radarTrackId=track_id, status=True, radar=True, dPath=3.)


@pytest.mark.parametrize(("margin", "changed"), [(0., False), (8., False), (8.01, True)])
def test_left_requires_new_approaching_lead_beyond_strict_range(scene, margin, changed):
  traffic, car, radar, tick = scene
  radar.leadOne = track(20.)
  tick(0)
  traffic.record_cancellation(LEFT)
  for frame in range(1, 22):
    radar.leadOne = track(20. + margin - .1 * (frame - 1), track_id=2)
    tick(frame)
    if frame < 21:
      assert not traffic.changed_since_cancel(car)
  assert traffic.changed_since_cancel(car) == changed
  car.leftBlindspot = True
  assert not traffic.changed_since_cancel(car)


@pytest.mark.parametrize("observed", [False, True])
def test_right_requires_a_pass_then_oem_blindspot_then_clear(scene, observed):
  traffic, car, radar, tick = scene
  tick(0)
  traffic.record_cancellation(RIGHT)
  for frame in range(1, 22):
    radar.leadRight = track(7. - .1 * (frame - 1))
    tick(frame)
  radar.leadRight = None
  car.rightBlindspotOem = observed
  tick(22)
  assert not traffic.changed_since_cancel(car)
  car.rightBlindspotOem = False
  tick(23)
  assert traffic.changed_since_cancel(car) == observed
  for name in ("rightBlindspot", "rightBlindspotOem", "tbtRearInputsAvailable", "tbtRightRearBlocked"):
    original = getattr(car, name)
    setattr(car, name, not original)
    assert not traffic.changed_since_cancel(car), name
    setattr(car, name, original)


def test_lost_closing_track_holds_for_two_seconds(scene):
  traffic, _, radar, tick = scene
  radar.leadRight = track(30., -4.)
  tick(0)
  tick(0)
  assert len(traffic.right.samples) == 1
  radar.leadRight = None
  for frame in range(1, 41):
    tick(frame)
    assert traffic.right_changed
  tick(41)
  assert not traffic.right_changed


@pytest.mark.parametrize("blind", ["leftBlindspot", "leftBlindspotOem", "leftBlindspotOnnx"])
def test_opening_requires_seven_seconds_and_blindspot_overrides_duplicate(scene, blind):
  traffic, car, radar, tick = scene
  for frame in range(141):
    radar.leadLeft = track(30. + .1 * frame, 1. + .015 * frame)
    tick(frame)
    if frame < 140:
      assert traffic.left_opening_margin(radar.leadLeft) == 0.
  assert traffic.left_opening_margin(radar.leadLeft) > 0.
  setattr(car, blind, True)
  tick(140)
  assert traffic.left_opening_margin(radar.leadLeft) == 0.


@pytest.mark.parametrize("mode", ["fault", "invalid", "gap", "rollback", "receipt_gap"])
def test_discontinuity_clears_cancellation_evidence(scene, mode):
  traffic, _, radar, tick = scene
  radar.leadRight = track(30.)
  tick(0)
  tick(1)
  traffic.record_cancellation(RIGHT)
  if mode == "fault":
    radar.radarErrors = SimpleNamespace(canError=True)
  tick({"gap": 6, "rollback": 0}.get(mode, 2), valid=mode != "invalid", receipt=1.3 if mode == "receipt_gap" else None)
  assert traffic.cancel_side == 0
  assert len(traffic.right.samples) <= 1
