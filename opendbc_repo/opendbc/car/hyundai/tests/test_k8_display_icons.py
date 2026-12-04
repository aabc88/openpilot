import pytest

from opendbc.can import CANDefine, CANParser
from opendbc.can.packer import CANPacker
from opendbc.car import structs
from opendbc.car.hyundai.k8_display_icons import K8DisplayIcons, MAX_AGE_NS, MESSAGE


DBC = "hyundai_canfd_generated"
STAMP = 1_000_000_000
# Original camera-bus frames from K8 route 50e, segments 12 and 18.
RIGHT = bytes.fromhex("c521672164000000c4080000000000000005041d0000000085ba030000000000")
LEFT = bytes.fromhex("8f17bf413c000000c0ff00000000832f1d00000018fa0b000000000000000000")


@pytest.fixture
def receiver():
  parser = CANParser(DBC, [], 2)
  parser._add_message(MESSAGE)
  return parser, K8DisplayIcons(CANDefine(DBC).dv[MESSAGE])


def publish(receiver, now):
  parser, publisher = receiver
  state = structs.CarState()
  publisher.publish(state, parser, now)
  return state


def objects(state):
  return [(row.zone, row.code, str(row.kind), row.forwardDm, row.lateralDm) for row in state.k8DisplayIcons]


@pytest.mark.parametrize(("payload", "expected"), [
  (RIGHT, [(0, 4, "car", 70, 0), (3, 5, "truck", 32, 29), (5, 5, "truck", 212, 29)]),
  (LEFT, [(2, 3, "car", 380, 29), (4, 3, "car", 250, 11)]),
])
def test_stock_frames_and_expiry(receiver, payload, expected):
  parser, _ = receiver
  parser.update([(STAMP, [(0x162, payload, 0)])])
  assert publish(receiver, STAMP).k8DisplayIconMonoTime == 0
  parser.update([(STAMP, [(0x162, payload, 2)])])
  assert objects(publish(receiver, STAMP)) == expected
  assert publish(receiver, STAMP - 1).k8DisplayIconMonoTime == 0
  repeated = publish(receiver, STAMP + MAX_AGE_NS)
  assert repeated.k8DisplayIconMonoTime == STAMP
  assert repeated.k8DisplayIconAgeMs == 100
  assert objects(repeated) == expected

  # A damaged frame must not refresh the previous observation.
  broken = bytes([payload[0] ^ 1]) + payload[1:]
  parser.update([(STAMP + MAX_AGE_NS + 1, [(0x162, broken, 2)])])
  expired = publish(receiver, STAMP + MAX_AGE_NS + 1)
  assert expired.k8DisplayIconMonoTime == 0 and not objects(expired)


def test_zone_specific_shapes_and_clearing(receiver):
  parser, _ = receiver
  packer = CANPacker(DBC)
  codes = {"FF_DETECT": 1, "FF_DETECT_ALT": 3, "LF_DETECT": 7, "RF_DETECT": 9, "LR_DETECT": 12, "RR_DETECT": 15}
  parser.update([(STAMP, [packer.make_can_msg(MESSAGE, 2, codes)])])
  assert objects(publish(receiver, STAMP)) == [
    (0, 1, "unknown", 0, 0), (1, 3, "cone", 0, 0), (2, 7, "person", 0, 0),
    (3, 9, "bicycle", 0, 0), (4, 12, "motorcycle", 0, 0),
  ]
  # Distinguish an observed empty scene from an absent or stale frame.
  parser.update([(STAMP, [packer.make_can_msg(MESSAGE, 2, {})])])
  for now in (STAMP, STAMP + 10_000_000):
    empty = publish(receiver, now)
    assert empty.k8DisplayIconMonoTime == STAMP and not objects(empty)
