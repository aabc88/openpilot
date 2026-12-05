from dataclasses import replace

import pytest

from opendbc.can import CANPacker
from opendbc.car.hyundai.values import CAR
from opendbc.car.hyundai.tests.test_stock_can_observations import vehicle_interface
from opendbc.car.stock_can.profiles import STOCK_CAN_PROFILES, StockCanProfile


STAMP = 1_000_000_000
PROFILE = STOCK_CAN_PROFILES[CAR.KIA_K8_HEV_PE].lane_geometry
# PE route 534/008. Quality 3 on both, left at signed raw -511, right at +366.
CLIPPED = bytes.fromhex("b09a9223c0af1f00001b4911c32dc01fa41e4ef3000000000000000000000000")


def test_received_length_crc_and_age(monkeypatch):
  ci = vehicle_interface(monkeypatch, CAR.KIA_K8_HEV_PE)

  def read(stamp, frames):
    return ci.update([(stamp, frames)]).stockLaneGeometry

  assert not read(STAMP, [(0x1B5, CLIPPED, 2)]).receivedMonoTime
  assert not read(STAMP, [(0x1B5, CLIPPED[:16], 0)]).receivedMonoTime
  assert not read(0, [(0x1B5, CLIPPED, 0)]).receivedMonoTime
  broken = bytes([CLIPPED[0] ^ 1]) + CLIPPED[1:]
  assert not read(STAMP, [(0x1B5, broken, 0)]).receivedMonoTime
  result = read(STAMP, [(0x1B5, CLIPPED, 0)])
  assert result.receivedMonoTime == STAMP
  assert result.leftQuality == result.rightQuality == 3
  assert not result.leftValid and result.leftPositionM == 0
  assert result.rightValid and result.rightPositionM == pytest.approx(366 * .0039625)
  assert not read(STAMP - 1, []).receivedMonoTime
  assert read(STAMP + PROFILE.max_age_ns, []).receivedMonoTime == STAMP
  assert not read(STAMP + PROFILE.max_age_ns + 1, [(0x1B5, broken, 0)]).receivedMonoTime
  assert not read(STAMP - 1, [(0x1B5, CLIPPED, 0)]).receivedMonoTime


def test_stuck_counter_does_not_extend_age_or_block_recovery(monkeypatch):
  ci = vehicle_interface(monkeypatch, CAR.KIA_K8_HEV_PE)
  packer = CANPacker(ci.CS.stock_can.lane_geometry.parser.dbc_name)

  def frame(counter, left):
    return packer.make_can_msg(PROFILE.message, 0, {
      "COUNTER": counter, "LEFT_QUAL": 3, "LEFT_POSITION": left, "RIGHT_QUAL": 3, "RIGHT_POSITION": 1.55,
    })

  first = frame(255, -1.55)
  duplicate = frame(255, -1.05)
  geometry = ci.update([(STAMP, [first]), (STAMP + 50_000_000, [duplicate])]).stockLaneGeometry
  assert geometry.receivedMonoTime == STAMP and geometry.leftPositionM == pytest.approx(-1.55, abs=.002)
  assert ci.update([(STAMP + 80_000_000, [])]).stockLaneGeometry.receivedMonoTime == STAMP
  for delta in (160_000_000, 320_000_000):
    assert not ci.update([(STAMP + delta, [first])]).stockLaneGeometry.receivedMonoTime
  recovered = ci.update([(STAMP + 400_000_000, [frame(0, -1.35)])]).stockLaneGeometry
  assert recovered.receivedMonoTime == STAMP + 400_000_000 and recovered.leftValid
  # Dropped intermediate frames do not disarm the independent receiver.
  for n in range(1, 9):
    stamp = STAMP + 400_000_000 + n * 100_000_000
    assert ci.update([(stamp, [frame(2 * n, -1.3)])]).stockLaneGeometry.receivedMonoTime == stamp


@pytest.mark.parametrize("lq,lp,rq,rp,valid", [
  (2, -1.5, 3, 1.6, (True, True)), (1, -1.5, 7, 1.7, (False, False)),
  (3, 0.15, 2, 1.4, (False, True)), (3, -1.5, 3, -0.1, (True, False)),
  (3, -2.2, 0, 0.0, (False, False)), (3, 0, 3, PROFILE.saturation_m, (False, False)),
])
def test_quality_and_range_independent_on_other_profile(monkeypatch, lq, lp, rq, rp, valid):
  # Generic opt-in on another bus and an opposite DBC sign convention.
  prof = replace(PROFILE, bus=1, positive_right=False)
  monkeypatch.setitem(STOCK_CAN_PROFILES, CAR.KIA_EV6, StockCanProfile(lane_geometry=prof))
  ci = vehicle_interface(monkeypatch, CAR.KIA_EV6)
  parser = ci.CS.stock_can.lane_geometry.parser
  assert all(0x1B5 not in p.addresses for p in ci.can_parsers.values() if p is not None)
  frame = CANPacker(parser.dbc_name).make_can_msg(prof.message, 1, {
    "LEFT_QUAL": lq, "RIGHT_QUAL": rq, "LEFT_POSITION": -lp, "RIGHT_POSITION": -rp,
  })
  geometry = ci.update([(STAMP, [frame])]).stockLaneGeometry
  assert geometry.receivedMonoTime == STAMP
  assert (geometry.leftQuality, geometry.rightQuality) == (lq, rq)
  assert (geometry.leftValid, geometry.rightValid) == valid
  assert geometry.leftPositionM == pytest.approx(lp if valid[0] else 0, abs=.002)
  assert geometry.rightPositionM == pytest.approx(rp if valid[1] else 0, abs=.002)
