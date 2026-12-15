from opendbc.car import structs
from opendbc.car.hyundai.values import HyundaiSafetyFlags
from opendbc.safety import ALTERNATIVE_EXPERIENCE


def get_alternative_experience(disengage_on_accelerator: bool) -> int:
  """Keep Panda and selfdrived accelerator-disengage policy in sync."""
  alternative_experience = ALTERNATIVE_EXPERIENCE.DEFAULT
  if not disengage_on_accelerator:
    alternative_experience |= ALTERNATIVE_EXPERIENCE.DISABLE_DISENGAGE_ON_GAS
  return alternative_experience


def ev4_brake_resume_enabled(cp, mode) -> bool:
  # Match the Rust startup parser. No opt-in from missing or malformed settings.
  return (cp.carFingerprint == "KIA_EV4" and str(mode).strip() in ("1", "2", "3") and
          any(cfg.safetyModel == structs.CarParams.SafetyModel.hyundaiCanfd and
              cfg.safetyParam & HyundaiSafetyFlags.CANFD_EV4_ALT2 for cfg in cp.safetyConfigs))
