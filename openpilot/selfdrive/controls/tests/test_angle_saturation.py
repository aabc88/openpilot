from types import SimpleNamespace

import pytest

from openpilot.selfdrive.controls.lib.latcontrol_angle import LatControlAngle


@pytest.mark.parametrize("limited", [False, True])
@pytest.mark.parametrize("curvature_limited", [False, True])
def test_saturation_respects_controller_output_limit(limited, curvature_limited):
  controller = LatControlAngle(SimpleNamespace(steerLimitTimer=0.4), None)
  state = SimpleNamespace(vEgo=15.0, steeringAngleDeg=0.0, steeringPressed=False)
  model = SimpleNamespace(get_steer_from_curvature=lambda *_args: 0.2)
  params = SimpleNamespace(roll=0.0, angleOffsetDeg=0.0)
  for _ in range(50):
    _, _, status = controller.update(True, state, model, params, limited, 0.01, None, curvature_limited)
  assert status.saturated == (not limited)

  for _ in range(50):
    _, _, status = controller.update(False, state, model, params, False, 0.01, None, False)
  assert not status.saturated
  assert controller.sat_count == 0.0


def test_saturation_hysteresis_suppresses_boundary_flicker_and_recovers_cleanly():
  controller = LatControlAngle(SimpleNamespace(steerLimitTimer=0.4), None)
  state = SimpleNamespace(vEgo=15.0, steeringAngleDeg=0.0, steeringPressed=False)
  params = SimpleNamespace(roll=0.0, angleOffsetDeg=0.0)
  # 4 deg desired vs 0 deg actual -> above 3 deg threshold.
  model_sat = SimpleNamespace(get_steer_from_curvature=lambda *_args: 4.0 * 3.141592653589793 / 180.0)
  # 2.5 deg desired vs 0 deg actual -> below 3 deg threshold.
  model_ok = SimpleNamespace(get_steer_from_curvature=lambda *_args: 2.5 * 3.141592653589793 / 180.0)

  # Genuine sustained saturation reaches True right at steerLimitTimer (40 frames = 0.40s).
  for i in range(40):
    _, _, status = controller.update(True, state, model_sat, params, False, 0.01, None, False)
    assert status.saturated == (i == 39)

  # Alternating 1-4 frame dips below threshold (10-40ms bursts) must NOT flicker OFF.
  for cycle in range(8):
    for _ in range(1 + (cycle % 4)):
      _, _, status = controller.update(True, state, model_ok, params, False, 0.01, None, False)
      assert status.saturated
    for _ in range(4):
      _, _, status = controller.update(True, state, model_sat, params, False, 0.01, None, False)
      assert status.saturated

  # Sustained recovery clears cleanly after the 0.20s hysteresis band (20 frames).
  for i in range(20):
    _, _, status = controller.update(True, state, model_ok, params, False, 0.01, None, False)
    assert status.saturated == (i < 19)

  # Brief 1-4 frame re-saturation spike after clearing must NOT flicker back ON.
  for _ in range(4):
    _, _, status = controller.update(True, state, model_sat, params, False, 0.01, None, False)
    assert not status.saturated


def test_saturation_clears_immediately_on_override_inactive_or_low_speed():
  params = SimpleNamespace(roll=0.0, angleOffsetDeg=0.0)
  model_sat = SimpleNamespace(get_steer_from_curvature=lambda *_args: 5.0 * 3.141592653589793 / 180.0)

  for trigger in ("override", "inactive", "low_speed"):
    controller = LatControlAngle(SimpleNamespace(steerLimitTimer=0.4), None)
    state = SimpleNamespace(vEgo=15.0, steeringAngleDeg=0.0, steeringPressed=False)
    for _ in range(40):
      _, _, status = controller.update(True, state, model_sat, params, False, 0.01, None, False)
    assert status.saturated

    if trigger == "override":
      state.steeringPressed = True
      _, _, status = controller.update(True, state, model_sat, params, False, 0.01, None, False)
    elif trigger == "inactive":
      _, _, status = controller.update(False, state, model_sat, params, False, 0.01, None, False)
    else:
      state.vEgo = 4.5
      _, _, status = controller.update(True, state, model_sat, params, False, 0.01, None, False)
    assert not status.saturated
