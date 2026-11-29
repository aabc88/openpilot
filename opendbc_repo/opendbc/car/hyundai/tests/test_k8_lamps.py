import math

import pytest

from opendbc.can import CANParser
from opendbc.car.hyundai.k8_lamps import K8_LAMP_MAX_AGE_NS, K8_STOP_LAMP_MSG, read_k8_rear_lamps


@pytest.fixture
def parser():
  return CANParser("hyundai_canfd_generated", [("BLINKERS", math.nan), (K8_STOP_LAMP_MSG, math.nan)], 0)


@pytest.mark.parametrize(("raw", "expected"), [
  ("f221004000000049", (True, False, False)),
  ("de94004000000061", (False, True, False)),
  ("a0a5004000000068", (True, True, False)),
  ("cfb5004000000054", (False, False, False)),
])
def test_k8_lamp_phase_matches_recorded_blinker_frames(parser, raw, expected):
  parser.update([(1_000_000_000, [(0x413, bytes.fromhex(raw), 0)])])
  assert read_k8_rear_lamps(parser) == expected


def test_k8_stop_light_uses_the_dedicated_bus_and_expires(parser):
  start = 1_000_000_000
  on = bytes.fromhex("66801400000c0000")
  parser.update([(start, [(0x412, on, 1)])])
  assert read_k8_rear_lamps(parser) is None

  parser.update([(start, [(0x412, on, 0)])])
  assert read_k8_rear_lamps(parser) == (False, False, True)

  parser.update([(start + K8_LAMP_MAX_AGE_NS + 1, [(0x175, bytes(24), 0)])])
  assert read_k8_rear_lamps(parser) is None

  parser.update([(start + 1_000_000_000, [(0x412, bytes.fromhex("6680140000040000"), 0)])])
  assert read_k8_rear_lamps(parser) is None
