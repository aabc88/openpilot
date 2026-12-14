import pytest

from openpilot.cereal import car, log
from openpilot.selfdrive.locationd.lagd import retrieve_initial_lag


def cached_delay(**changes):
  cp = car.CarParams.new_message(carFingerprint="KIA_EV4")
  event = log.Event.new_message(valid=changes.pop("valid", True))
  delay = event.init("liveDelay")
  for key, value in ({"status": "estimated", "validBlocks": 5, "lateralDelayEstimate": 0.25} | changes).items():
    setattr(delay, key, value)
  params = {"LiveDelay": event.to_bytes(), "CarParamsPrevRoute": cp.to_bytes()}

  class Cache:
    get = params.get
    remove = params.pop

  return retrieve_initial_lag(Cache(), cp), "LiveDelay" in params


def test_after_smoothing_python_cache_is_preserved():
  assert cached_delay() == ((0.25, 5), True)


@pytest.mark.parametrize("changes", [
  {"valid": False}, {"validBlocks": -1}, {"validBlocks": 51}, {"status": "invalid"},
  {"lateralDelayEstimate": float("nan")}, {"lateralDelayEstimate": 2.0}, {"fromControlsTarget": True},
])
def test_invalid_or_pre_smoothing_cache_is_rejected(changes):
  assert cached_delay(**changes) == (None, False)
