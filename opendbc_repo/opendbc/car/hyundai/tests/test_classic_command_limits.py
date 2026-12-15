from types import SimpleNamespace

import pytest

from opendbc.car.hyundai.values import CAR, CarControllerParams, HyundaiFlags


@pytest.mark.parametrize("flags,expected", [
  (0, (384, 3, 7)),
  (HyundaiFlags.ALT_LIMITS, (270, 2, 3)),
  (HyundaiFlags.ALT_LIMITS_2, (170, 2, 3)),
  (HyundaiFlags.ALT_LIMITS | HyundaiFlags.ALT_LIMITS_2, (170, 2, 3)),
])
def test_classic_command_limits(flags, expected):
  params = CarControllerParams(SimpleNamespace(flags=flags, carFingerprint=CAR.HYUNDAI_SONATA))
  assert (params.STEER_MAX, params.STEER_DELTA_UP, params.STEER_DELTA_DOWN) == expected
  assert (params.ACCEL_MIN, params.ACCEL_MAX) == (-3.5, 2.0)
  for custom, result in [((512, 10, 10), expected), ((160, 1, 2), (160, 1, 2))]:
    params.STEER_MAX, params.STEER_DELTA_UP, params.STEER_DELTA_DOWN = custom
    params.apply_classic_limits(flags)
    assert (params.STEER_MAX, params.STEER_DELTA_UP, params.STEER_DELTA_DOWN) == result


def test_separate_profiles():
  small = CarControllerParams(SimpleNamespace(flags=HyundaiFlags.ALT_LIMITS, carFingerprint=CAR.KIA_FORTE))
  assert small.STEER_MAX == 255
  ev4 = CarControllerParams(SimpleNamespace(flags=HyundaiFlags.CANFD, carFingerprint=CAR.KIA_EV4))
  ev4.apply_classic_limits(HyundaiFlags.CANFD | HyundaiFlags.ALT_LIMITS_2)
  assert (ev4.STEER_MAX, ev4.STEER_DELTA_UP, ev4.STEER_DELTA_DOWN) == (270, 2, 3)
  ray = CarControllerParams(SimpleNamespace(flags=HyundaiFlags.PEDAL_INTERCEPTOR, carFingerprint=CAR.KIA_RAY_EV))
  for params in (ev4, ray):
    assert (params.ACCEL_MIN, params.ACCEL_MAX) == (-4.0, 2.5)


@pytest.mark.parametrize("substitute,expected", [(-4., -350), (-0.4, -40), (3., 200)])
def test_camera_scc_cruise_substitution_respects_both_wire_fields(substitute, expected):
  from opendbc.can import CANPacker
  from opendbc.car.hyundai.hyundaican import create_acc_commands_scc

  state = SimpleNamespace(out=SimpleNamespace(cruiseState=SimpleNamespace(available=True), brakeHoldActive=False, brakePressed=False),
                          paddle_button_prev=0, softHoldActive=0, scc11=None, scc12={}, scc14=None, fca11=None)
  jerk = SimpleNamespace(ssikssik_cruise=2, ssikssik_cruise_accel=substitute)
  hud = SimpleNamespace(leadDistance=0, leadRelSpeed=0)
  [(address, data, bus)] = create_acc_commands_scc(CANPacker("hyundai_kia_generic"), True, 0, jerk, 1, hud, 70, False, False, False, state, 1)
  assert (address, bus) == (0x421, 0)
  for bit in (24, 37):
    assert ((int.from_bytes(data, "little") >> bit) & 0x7ff) - 1023 == expected
