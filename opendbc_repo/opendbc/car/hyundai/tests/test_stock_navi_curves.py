from dataclasses import replace

import pytest

from opendbc.can.dbc import DBC
from opendbc.car.hyundai.values import CAR
from opendbc.car.stock_can.navi_curves import StockNaviCurves
from opendbc.car.stock_can.profiles import get_stock_can_profile


# Raw bus-0 profiles from K8 routes 534 (main path) and 500 (alternative).
MAIN = bytes.fromhex("0d07f92f8c042060")
ALTERNATIVE = bytes.fromhex("8927f911ae032064")
TIME = 10_000_000_000
PROFILE = get_stock_can_profile(CAR.KIA_K8_HEV_1ST_GEN).navi_curves


@pytest.fixture
def reader():
  return StockNaviCurves(PROFILE, DBC("hyundai_canfd_generated"))


def with_field(data, start, width, value):
  bits = int.from_bytes(data, "little") & ~(((1 << width) - 1) << start)
  return (bits | (value << start)).to_bytes(8, "little")


def test_recorded_curves(reader):
  reader.update([(TIME, [(0x4DC, ALTERNATIVE, 4), (0x4BA, MAIN, 4)])], bus=4)
  main, alternative = reader.samples(TIME)
  assert main == {"sourceCanId": 0x4BA, "pathIndex": 8, "receivedMonoTime": TIME, "offsetAtRxM": 1805,
                  "spanM": 190, "radiusCode": 582, "curvatureInvM": pytest.approx(1 / 269.8), "radiusM": pytest.approx(269.8)}
  assert alternative == {"sourceCanId": 0x4DC, "pathIndex": 9, "receivedMonoTime": TIME, "offsetAtRxM": 1929,
                         "spanM": 70, "radiusCode": 471, "curvatureInvM": pytest.approx(-1 / 152), "radiusM": 152.0}


def test_curve_reception_clock_and_burst(reader):
  reader.update([(0, [(0x4BA, MAIN, 0)])], bus=0)
  assert reader.samples(0) == []
  assert reader.samples(TIME) == []
  reader.update([(TIME, [(0x4BA, MAIN, 0)]), (TIME + 50_000_000, [(0x4BA, MAIN, 0), (0x4DC, ALTERNATIVE, 0)])], bus=0)
  reader.update([(TIME - 1, [(0x4BA, with_field(MAIN, 0, 13, 12), 0)])], bus=0)
  assert [row["receivedMonoTime"] for row in reader.samples(TIME + 50_000_000)] == [TIME, TIME + 50_000_000]
  assert reader.samples(TIME - 1) == []
  assert [row["pathIndex"] for row in reader.samples(TIME + 2_000_000_001)] == [9]
  assert reader.samples(TIME + 2_050_000_001) == []


def test_later_broadcast_of_identical_curve_is_fresh(reader):
  for i in range(31):
    reader.update([(TIME + i * 100_000_000, [(0x4BA, MAIN, 0)])], bus=0)
  assert reader.samples(TIME + 3_000_000_000)[0]["receivedMonoTime"] == TIME + 3_000_000_000


def test_wrong_sources_do_not_create_or_refresh_curves(reader):
  wrong_frames = [(0x4BA, MAIN, 0), (0x4DC, ALTERNATIVE, 128), (0x098, MAIN, 2),
                  (0x4BA, MAIN[:7], 2), (0x4BA, MAIN + b"\0", 2), (0x4DC, MAIN, 2),
                  (0x4BA, ALTERNATIVE, 2), (0x4BA, b"\xff" * 8, 2), (0x4BA, with_field(MAIN, 53, 5, 16), 2)]
  reader.update([(TIME, wrong_frames)], bus=2)
  assert reader.samples(TIME) == []
  reader.update([(TIME, [(0x4BA, MAIN, 2)])], bus=2)
  reader.update([(TIME + 1, wrong_frames)], bus=2)
  assert reader.samples(TIME + 1)[0]["receivedMonoTime"] == TIME


@pytest.mark.parametrize("start,width,value", [(0, 13, 8191), (0, 13, 2501), (23, 10, 0), (23, 10, 1023),
                                              (33, 10, 0), (33, 10, 511), (33, 10, 515), (33, 10, 1023)])
def test_unusable_profile_clears_only_its_source(reader, start, width, value):
  reader.update([(TIME, [(0x4BA, MAIN, 0), (0x4DC, ALTERNATIVE, 0), (0x4BA, with_field(MAIN, start, width, value), 0)])], bus=0)
  assert [row["pathIndex"] for row in reader.samples(TIME)] == [9]


def test_other_dbc_layout_sources_and_calibration():
  profile = replace(PROFILE, message="CANFD_NAVI_PROSHORT_094", bus=2, sources=((0x094, 12),),
                    radius_center=500, radius_scale_m=-2.5, span_scale_m=1, max_age_ns=15_000_000)
  reader = StockNaviCurves(profile, DBC("hyundai_canfd_generated"))
  wrapped = bytes(8) + with_field(MAIN, 13, 6, 12) + bytes(16)
  reader.update([(TIME, [(0x4BA, MAIN, 2), (0x094, wrapped, 2)])], profile.bus)
  curve, = reader.samples(TIME + 15_000_000)
  assert curve == {"sourceCanId": 0x094, "pathIndex": 12, "receivedMonoTime": TIME, "offsetAtRxM": 1805,
                   "spanM": 95, "radiusCode": 582, "curvatureInvM": pytest.approx(-1 / 205), "radiusM": 205.}
  assert not reader.samples(TIME + 15_000_001)


def test_multiplexed_paths_are_independent_and_keep_configured_order():
  profile = replace(PROFILE, sources=((0x4BA, 9), (0x4BA, 8)))
  reader = StockNaviCurves(profile, DBC("hyundai_canfd_generated"))

  def receive(t, raw):
    reader.update([(t, [(0x4BA, raw, profile.bus)])], profile.bus)

  receive(TIME, MAIN)
  receive(TIME + 1, ALTERNATIVE)
  receive(TIME + 2, MAIN)  # identical first path, even with the second path interleaved
  receive(TIME + 3, with_field(MAIN, 13, 6, 7))  # unregistered path
  assert [(r["pathIndex"], r["receivedMonoTime"]) for r in reader.samples(TIME + 3)] == [(9, TIME + 1), (8, TIME)]
  assert [r["pathIndex"] for r in reader.samples(TIME + profile.max_age_ns + 1)] == [9]
  receive(TIME + profile.max_age_ns + 2, MAIN)
  receive(TIME + profile.max_age_ns + 3, with_field(ALTERNATIVE, 33, 10, 511))
  assert [r["pathIndex"] for r in reader.samples(TIME + profile.max_age_ns + 3)] == [8]
