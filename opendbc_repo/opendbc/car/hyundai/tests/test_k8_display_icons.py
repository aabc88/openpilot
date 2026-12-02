import math

import pytest

from opendbc.can import CANParser
from opendbc.car import structs
from opendbc.car.hyundai.k8_display_icons import K8DisplayIcons, MAX_AGE_NS, MESSAGE, k8_display_icon_kind


# Unmodified camera-bus frames from 50e segment 012 and 018.
RIGHT = bytes.fromhex("c521672164000000c4080000000000000005041d0000000085ba030000000000")
LEFT = bytes.fromhex("8f17bf413c000000c0ff00000000832f1d00000018fa0b000000000000000000")


def publish(publisher, parser, now):
  state = structs.CarState()
  publisher.publish(state, parser, now)
  return state


def objects(state):
  return [(row.zone, row.code, str(row.kind), row.forwardDm, row.lateralDm) for row in state.k8DisplayIcons]


@pytest.mark.parametrize(("payload", "expected"), [
  (RIGHT, [(0, 4, "car", 70, 0), (3, 5, "truck", 32, 29), (5, 5, "truck", 212, 29)]),
  (LEFT, [(2, 3, "car", 380, 29), (4, 3, "car", 250, 11)]),
])
def test_recorded_icon_positions_and_freshness(payload, expected):
  parser = CANParser("hyundai_canfd_generated", [(MESSAGE, math.nan)], 2)
  publisher = K8DisplayIcons()
  stamp = 1_000_000_000
  parser.update([(stamp, [(0x162, payload, 0)])])
  assert not objects(publish(publisher, parser, stamp))
  parser.update([(stamp, [(0x162, payload, 2)])])
  first = publish(publisher, parser, stamp)
  assert first.k8DisplayIconMonoTime == stamp
  assert objects(first) == expected
  assert not publish(publisher, parser, stamp - 1).k8DisplayIconMonoTime
  repeated = publish(publisher, parser, stamp + MAX_AGE_NS)
  assert repeated.k8DisplayIconMonoTime == stamp
  assert repeated.k8DisplayIconAgeMs == 100
  assert objects(repeated) == expected
  broken = bytes([payload[0] ^ 1]) + payload[1:]
  parser.update([(stamp + MAX_AGE_NS + 1, [(0x162, broken, 2)])])
  expired = publish(publisher, parser, stamp + MAX_AGE_NS + 1)
  assert expired.k8DisplayIconMonoTime == 0 and not objects(expired)


def test_box_cone_and_empty_codes_depend_on_zone():
  assert k8_display_icon_kind(1, 3) == k8_display_icon_kind(1, 4) == "cone"
  assert k8_display_icon_kind(4, 3) == "car"
  assert k8_display_icon_kind(5, 5) == "truck"
  assert k8_display_icon_kind(1, 5) is None
  assert k8_display_icon_kind(5, 15) is None
  assert k8_display_icon_kind(0, 0) is None
  assert k8_display_icon_kind(1, 1) == "unknown"


def test_valid_zero_longitudinal_position_remains_zero():
  parser = CANParser("hyundai_canfd_generated", [(MESSAGE, math.nan)], 2)
  parser.update([(1_000_000_000, [(0x162, RIGHT, 2)])])
  # Isolate the post-parser edge case: a positive icon alongside the bumper.
  parser.vl[MESSAGE]["RF_DETECT_DISTANCE"] = 0.0
  assert (3, 5, "truck", 0, 29) in objects(publish(K8DisplayIcons(), parser, 1_000_000_000))
