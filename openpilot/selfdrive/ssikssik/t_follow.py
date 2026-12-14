T_FOLLOW_RISE_RATE = 0.30  # seconds of time gap per second
T_FOLLOW_DECEL_RISE_RATE = 0.60
T_FOLLOW_DECEL_EXTRA_THRESHOLD = 0.02

# One preset for all gap-button positions. Zero (also the missing-param value)
# keeps the original times. The web preview uses the same integer centiseconds.
BASE_GAPS_CS = (110, 120, 140, 160)
GAP_PRESETS_CS = {
  key: tuple(base * percent // 100 for base in BASE_GAPS_CS)
  for key, percent in ((-2, 50), (-1, 70), (0, 100), (1, 120))
}
# The EV4 previously used independent time gaps. Applying the common scale
# to all four positions must not shorten those gaps, even on a saved preset.
EV4_MIN_GAPS_CS = (70, 100, 120, 160)
EV4_GAP_PRESETS_CS = {
  key: tuple(max(gap, minimum) for gap, minimum in zip(gaps, EV4_MIN_GAPS_CS, strict=True))
  for key, gaps in GAP_PRESETS_CS.items()
}
EV4_MIN_DECEL_BOOST_PCT = 20


def read_gap_times_cs(params, *, is_ev4=False):
  try:
    preset = params.get("TFollowPreset", return_default=True)
  except Exception:  # Older Params builds do not register the preset.
    return BASE_GAPS_CS
  presets = EV4_GAP_PRESETS_CS if is_ev4 else GAP_PRESETS_CS
  return presets.get(preset, BASE_GAPS_CS) if type(preset) is int else BASE_GAPS_CS


def decel_boost_factor(value: float, *, is_ev4: bool = False) -> float:
  return (max(EV4_MIN_DECEL_BOOST_PCT, value) if is_ev4 else value) / 100.


def get_t_follow_mode_factor(accel_comfort_factor: float) -> float:
  """Invert a comfort-mode reduction into the intended following-time increase."""
  return float(2.0 - accel_comfort_factor)


def get_speed_t_follow_factor(setting: int, speed_kph: float) -> float:
  """10 means unchanged; 20 means twice the selected TF at 100 km/h."""
  factor_at_100 = min(30, max(10, setting)) * 0.1
  return 1.0 + (factor_at_100 - 1.0) * max(0.0, speed_kph) / 100.0


def get_t_follow_mode_max(configured_max: float, mode_factor: float, decel_extra: float) -> float:
  """The caller supplies the speed-scaled maximum, including any held baseline."""
  return float(configured_max * max(1.0, mode_factor) + max(0.0, decel_extra))


def ramp_t_follow(target: float, current: float, decel_extra: float, dt: float) -> float:
  """Apply increases progressively while keeping gap reductions immediate."""
  if target <= current:
    return float(target)

  rise_rate = T_FOLLOW_DECEL_RISE_RATE if decel_extra > T_FOLLOW_DECEL_EXTRA_THRESHOLD else T_FOLLOW_RISE_RATE
  return float(min(target, current + rise_rate * dt))


MODE_T_FOLLOW_RELEASE_RATE = 0.05  # mode multiplier per second (Safe -> Normal in 4 s)


def ramp_mode_t_follow_factor(target: float, current: float, dt: float) -> float:
  """Release only the mode margin slowly; explicit driver gap changes still apply."""
  return float(max(target, current - MODE_T_FOLLOW_RELEASE_RATE * dt))
