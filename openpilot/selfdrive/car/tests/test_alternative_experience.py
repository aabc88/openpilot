from opendbc.safety import ALTERNATIVE_EXPERIENCE
from openpilot.selfdrive.car.alternative_experience import get_alternative_experience


def test_disengage_on_accelerator_enabled_uses_default_safety_behavior():
  assert get_alternative_experience(True) == ALTERNATIVE_EXPERIENCE.DEFAULT


def test_disengage_on_accelerator_disabled_keeps_lateral_controls_allowed():
  assert get_alternative_experience(False) == ALTERNATIVE_EXPERIENCE.DISABLE_DISENGAGE_ON_GAS


def test_brake_resume_is_opt_in_for_ev4_alt2_only():
  from openpilot.cereal import car
  from openpilot.selfdrive.car.alternative_experience import ev4_brake_resume_enabled

  def allowed(setting, fingerprint="KIA_EV4", model="hyundaiCanfd", param=189 | 8192):
    cp = car.CarParams(carFingerprint=fingerprint, safetyConfigs=[{"safetyModel": model, "safetyParam": param}])
    return ev4_brake_resume_enabled(cp, setting)

  for setting in [None, 0, -1, 4, "", "1abc", True]:
    assert not allowed(setting)
  for setting in [1, 2, 3]:
    assert allowed(setting) and allowed(str(setting))
    assert not allowed(setting, param=189)
    assert not allowed(setting, model="hyundai")
    assert not allowed(setting, fingerprint="KIA_EV6")
