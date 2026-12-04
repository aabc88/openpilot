from dataclasses import replace

import pytest

from opendbc.can import CANDefine, CANParser
from opendbc.can.packer import CANPacker
from opendbc.car import structs
from opendbc.car.hyundai.values import CAR
from opendbc.car.stock_can.display_icons import StockDisplayIcons
from opendbc.car.stock_can.profiles import get_stock_can_profile


DBC = "hyundai_canfd_generated"
PROFILE = get_stock_can_profile(CAR.KIA_K8_HEV_1ST_GEN).display_icons
STAMP = 1_000_000_000
# Original camera-bus frames from K8 route 50e, segments 12 and 18.
RIGHT = bytes.fromhex("c521672164000000c4080000000000000005041d0000000085ba030000000000")
LEFT = bytes.fromhex("8f17bf413c000000c0ff00000000832f1d00000018fa0b000000000000000000")


@pytest.fixture
def receiver():
  parser = CANParser(DBC, [], PROFILE.bus)
  parser._add_message(PROFILE.message)
  return parser, StockDisplayIcons(PROFILE, parser.dbc, CANDefine(DBC).dv[PROFILE.message])


def publish(receiver, now):
  parser, publisher = receiver
  state = structs.CarState()
  publisher.publish(state, parser, now)
  return state


def objects(state):
  return [(row.zone, row.code, str(row.kind), row.forwardDm, row.lateralDm) for row in state.stockDisplayIcons]


@pytest.mark.parametrize(("payload", "expected"), [
  (RIGHT, [(0, 4, "car", 70, 0), (3, 5, "truck", 32, 29), (5, 5, "truck", 212, 29)]),
  (LEFT, [(2, 3, "car", 380, 29), (4, 3, "car", 250, 11)]),
])
def test_stock_frames_and_expiry(receiver, payload, expected):
  parser, _ = receiver
  parser.update([(STAMP, [(0x162, payload, 0)])])
  assert publish(receiver, STAMP).stockDisplayIconMonoTime == 0
  parser.update([(STAMP, [(0x162, payload, 2)])])
  assert objects(publish(receiver, STAMP)) == expected
  assert publish(receiver, STAMP - 1).stockDisplayIconMonoTime == 0
  repeated = publish(receiver, STAMP + PROFILE.max_age_ns)
  assert repeated.stockDisplayIconMonoTime == STAMP
  assert repeated.stockDisplayIconAgeMs == 100
  assert objects(repeated) == expected

  # A damaged frame must not refresh the previous observation.
  broken = bytes([payload[0] ^ 1]) + payload[1:]
  parser.update([(STAMP + PROFILE.max_age_ns + 1, [(0x162, broken, 2)])])
  expired = publish(receiver, STAMP + PROFILE.max_age_ns + 1)
  assert expired.stockDisplayIconMonoTime == 0 and not objects(expired)


def test_zone_specific_shapes_and_clearing(receiver):
  parser, _ = receiver
  packer = CANPacker(DBC)
  codes = {"FF_DETECT": 1, "FF_DETECT_ALT": 3, "LF_DETECT": 7, "RF_DETECT": 9, "LR_DETECT": 12, "RR_DETECT": 15}
  parser.update([(STAMP, [packer.make_can_msg(PROFILE.message, 2, codes)])])
  assert objects(publish(receiver, STAMP)) == [
    (0, 1, "unknown", 0, 0), (1, 3, "cone", 0, 0), (2, 7, "person", 0, 0),
    (3, 9, "bicycle", 0, 0), (4, 12, "motorcycle", 0, 0),
  ]
  # Distinguish an observed empty scene from an absent or stale frame.
  parser.update([(STAMP, [packer.make_can_msg(PROFILE.message, 2, {})])])
  for now in (STAMP, STAMP + 10_000_000):
    empty = publish(receiver, now)
    assert empty.stockDisplayIconMonoTime == STAMP and not objects(empty)


def test_another_slot_layout_and_timeout():
  # A display compatible with ccNC can expose fewer slots on a different bus.
  profile = replace(PROFILE, bus=0, slots=((5, "RF_DETECT", "RF_DETECT_DISTANCE", "RF_DETECT_LATERAL"),),
                    max_age_ns=12_000_000)
  parser = CANParser(DBC, [(profile.message, 20)], profile.bus)
  receiver = parser, StockDisplayIcons(profile, parser.dbc, CANDefine(DBC).dv[profile.message])
  parser.update([(STAMP, [(0x162, RIGHT, 0)])])
  assert objects(publish(receiver, STAMP + 12_000_000)) == [(5, 5, "truck", 32, 29)]
  assert publish(receiver, STAMP + 12_000_001).stockDisplayIconMonoTime == 0


def test_port_specific_dbc_enum_labels():
  profile = replace(PROFILE, kind_overrides=(("PassengerVehicle", "car"), ("HEAVY_GOODS_VEHICLE", "truck")))
  parser = CANParser(DBC, [(profile.message, 20)], profile.bus)
  definitions = CANDefine(DBC).dv[profile.message]
  definitions["FF_DETECT"][4] = "PassengerVehicle"
  definitions["RF_DETECT"][5] = "HEAVY_GOODS_VEHICLE"
  receiver = parser, StockDisplayIcons(profile, parser.dbc, definitions)
  parser.update([(STAMP, [(0x162, RIGHT, profile.bus)])])
  assert objects(publish(receiver, STAMP)) == [(0, 4, "car", 70, 0), (3, 5, "truck", 32, 29), (5, 5, "truck", 212, 29)]
