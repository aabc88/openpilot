from dataclasses import replace
import math
from types import SimpleNamespace

import pytest

from opendbc.can.dbc import DBC
from opendbc.car.hyundai.values import CAR
from opendbc.car.stock_can.navi_curves import StockNaviCurves, StockNaviCurveTracker
from opendbc.car.stock_can.profiles import get_stock_can_profile


# Raw bus-0 profiles from K8 routes 534 (main path) and 500 (alternative).
MAIN = bytes.fromhex("0d07f92f8c042060")
ALTERNATIVE = bytes.fromhex("8927f911ae032064")
TIME = 10_000_000_000
PROFILE = get_stock_can_profile(CAR.KIA_K8_HEV_PE).navi_curves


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


def _seg_frame(calc_route, *, path=8, offset=0):
  bits = (offset & 0x1FFF) | ((path & 0x3F) << 13) | ((calc_route & 0x3) << 22)
  return 0x4B9, bits.to_bytes(8, "little"), 0


def _pos_frame(*, path=8, offset=0):
  bits = (offset & 0x1FFF) | ((path & 0x3F) << 13)
  return 0x4B4, bits.to_bytes(8, "little"), 0


def _stub_exit_frame(offset, turn_angle_raw, *, path=8):
  bits = (offset & 0x1FFF) | ((path & 0x3F) << 13) | (0x49 << 24) | ((turn_angle_raw & 0xFF) << 40)
  return 0x4BF, bits.to_bytes(8, "little"), 0


def _curve_frame(address, offset, span_m, code, *, path=8):
  bits = (offset & 0x1FFF) | ((path & 0x3F) << 13) | (((span_m // 2) & 0x3FF) << 23) | ((code & 0x3FF) << 33) | (1 << 53)
  return address, bits.to_bytes(8, "little"), 0


def _tracker_state(*, v_ego=20.0, road_allowed=True, frw_info=0, left_blinker=False, right_blinker=False,
                   can_valid=True, gear="drive", jtype=0, jside=0, jdist=0.0):
  return SimpleNamespace(
    vEgo=v_ego, canValid=can_valid, gearShifter=gear,
    leftBlinker=left_blinker, rightBlinker=right_blinker,
    vehicleNaviCurveRoadAllowed=road_allowed,
    vehicleNaviCurveRouteState=3, vehicleNaviCurveRouteActive=False,
    vehicleNaviFrwInfo=frw_info,
    vehicleNaviJunctionType=jtype, vehicleNaviJunctionSide=jside, vehicleNaviJunctionDistance=jdist,
    vehicleNaviCurveDistance=0.0, vehicleNaviCurveSpeed=0.0,
    vehicleNaviCurveTargetSpeed=0.0, vehicleNaviCurveCurvature=0.0, vehicleNaviCurveIsRamp=False,
  )


def test_tracker_holds_full_curve_span_and_survives_sparse_segment_with_position_heartbeat():
  dbc = DBC("hyundai_canfd_generated")
  reader = StockNaviCurves(PROFILE, dbc)
  tracker = StockNaviCurveTracker(PROFILE)

  # Route active (state=1) + sharp left curve R=3.8*20=76m at offset=100m, span=120m.
  t = TIME
  frames = [_seg_frame(1), _pos_frame(path=40), _curve_frame(0x4BA, 100, 120, 531, path=8)]
  reader.update([(t, frames)], bus=0)
  st = _tracker_state(v_ego=20.0)
  tracker.update(st, reader, [(t, frames)], 0, t)
  expected_kph = math.sqrt(1.9 * 76.0) * 3.6
  assert st.vehicleNaviCurveRouteState == 1 and st.vehicleNaviCurveRouteActive is True
  assert st.vehicleNaviCurveDistance == pytest.approx(100.0)
  assert st.vehicleNaviCurveSpeed == pytest.approx(expected_kph)
  assert st.vehicleNaviCurveCurvature == pytest.approx(1.0 / 76.0)
  assert st.vehicleNaviCurveIsRamp is False

  # Drive 10 s (200 m) with 0x4B4 heartbeat at 2 Hz and NO further 0x4B9 segment frames.
  # Curve starts at 100 m and spans 120 m -> ends at 220 m.
  for i in range(1, 21):
    t = TIME + i * 500_000_000
    beat = [_pos_frame(path=8 if i % 2 == 0 else 40)]
    reader.update([(t, beat)], bus=0)
    st = _tracker_state(v_ego=20.0)
    tracker.update(st, reader, [(t, beat)], 0, t)
  # At 200 m (inside [100, 220] m span): distance holds at 0.0 and speed stays active!
  assert st.vehicleNaviCurveRouteState == 1
  assert st.vehicleNaviCurveDistance == 0.0
  assert st.vehicleNaviCurveSpeed == pytest.approx(expected_kph)

  # Drive past 220 m (to 230 m) -> curve expires cleanly after exiting span.
  for i in range(21, 24):
    t = TIME + i * 500_000_000
    beat = [_pos_frame(path=8)]
    reader.update([(t, beat)], bus=0)
    st = _tracker_state(v_ego=20.0)
    tracker.update(st, reader, [(t, beat)], 0, t)
  assert st.vehicleNaviCurveSpeed == 0.0

  # Position heartbeat timeout (>2s) revokes sparse route authority cleanly.
  t_stale = t + 2_100_000_000
  st_stale = _tracker_state(v_ego=20.0)
  tracker.update(st_stale, reader, [(t_stale, [])], 0, t_stale)
  assert st_stale.vehicleNaviCurveRouteState == 3
  assert st_stale.vehicleNaviCurveRouteActive is False


def test_tracker_ramp_0x4dc_requires_frwinfo_matching_exit_and_single_blinker():
  dbc = DBC("hyundai_canfd_generated")
  reader = StockNaviCurves(PROFILE, dbc)
  tracker = StockNaviCurveTracker(PROFILE)

  # Route MPP (state=0), right exit stub at 200 m (+10 raw angle -> right=2), 0x4DC path=9 sharp ramp R=76m.
  t = TIME
  init_frames = [
    _seg_frame(0), _pos_frame(),
    _stub_exit_frame(200, 10),
    _curve_frame(0x4DC, 220, 140, 491, path=9),
  ]
  reader.update([(t, init_frames)], bus=0)

  # 1. Straight driving (no blinker) -> 0x4DC must stay suppressed!
  st = _tracker_state(v_ego=20.0, frw_info=2)
  tracker.update(st, reader, [(t, init_frames)], 0, t)
  assert st.vehicleNaviCurveSpeed == 0.0 and st.vehicleNaviCurveIsRamp is False
  assert st.vehicleNaviJunctionType == 1 and st.vehicleNaviJunctionSide == 2

  # 2. Hazard lights, left blinker, Frwinfo=0, or ramp toggle disabled -> suppressed!
  for kw in (
    dict(frw_info=2, left_blinker=True, right_blinker=True),
    dict(frw_info=2, left_blinker=True, right_blinker=False),
    dict(frw_info=0, left_blinker=False, right_blinker=True),
  ):
    t += 100_000_000
    st = _tracker_state(v_ego=20.0, **kw)
    tracker.update(st, reader, [(t, [_pos_frame()])], 0, t)
    assert st.vehicleNaviCurveSpeed == 0.0 and st.vehicleNaviCurveIsRamp is False

  t += 100_000_000
  st_disabled = _tracker_state(v_ego=20.0, frw_info=2, right_blinker=True)
  tracker.update(st_disabled, reader, [(t, [_pos_frame()])], 0, t, ramp_control_enabled=False)
  assert st_disabled.vehicleNaviCurveSpeed == 0.0

  # 3. Single right blinker matching right exit + Frwinfo=2 -> 0x4DC ramp arms cleanly!
  t += 100_000_000
  st_armed = _tracker_state(v_ego=20.0, frw_info=2, right_blinker=True)
  tracker.update(st_armed, reader, [(t, [_pos_frame()])], 0, t, ramp_control_enabled=True)
  assert st_armed.vehicleNaviCurveIsRamp is True
  assert st_armed.vehicleNaviCurveSpeed == pytest.approx(math.sqrt(1.9 * 76.0) * 3.6)
  assert st_armed.vehicleNaviCurveCurvature == pytest.approx(-1.0 / 76.0)


@pytest.mark.parametrize("fault", ["recalc", "straight_replace", "road_blocked", "motion_gap", "reverse", "can_invalid"])
def test_tracker_safety_resets_and_invalidation(fault):
  dbc = DBC("hyundai_canfd_generated")
  reader = StockNaviCurves(PROFILE, dbc)
  tracker = StockNaviCurveTracker(PROFILE)

  t = TIME
  init_frames = [_seg_frame(1), _pos_frame(), _curve_frame(0x4BA, 120, 80, 531, path=8)]
  reader.update([(t, init_frames)], bus=0)
  st = _tracker_state(v_ego=20.0)
  tracker.update(st, reader, [(t, init_frames)], 0, t)
  assert st.vehicleNaviCurveSpeed > 0.0

  t2 = t + (700_000_000 if fault == "motion_gap" else 100_000_000)
  frames2 = [_pos_frame()]
  st2_kw = dict(v_ego=20.0)
  if fault == "recalc":
    frames2.append(_seg_frame(2, path=0))
  elif fault == "straight_replace":
    frames2.append(_curve_frame(0x4BA, 118, 80, 511, path=8))
  elif fault == "road_blocked":
    st2_kw["road_allowed"] = False
  elif fault == "reverse":
    st2_kw["gear"] = "reverse"
  elif fault == "can_invalid":
    st2_kw["can_valid"] = False

  reader.update([(t2, frames2)], bus=0)
  st2 = _tracker_state(**st2_kw)
  tracker.update(st2, reader, [(t2, frames2)], 0, t2)
  assert st2.vehicleNaviCurveSpeed == 0.0
  assert st2.vehicleNaviCurveTargetSpeed == 0.0


def test_tracker_start_dist_prioritizes_curve_inside_window(reader):
  tracker = StockNaviCurveTracker(PROFILE)
  t0 = 1_000_000_000
  # Two main curves: milder curve at 120 m (inside 200 m window), sharper curve at 280 m (outside window).
  frames = [
    _pos_frame(offset=0, path=8),
    _seg_frame(1, path=8),
    _curve_frame(0x4BA, 120, 60, 545, path=8),  # R ~ 129 m
    _curve_frame(0x4BA, 280, 80, 522, path=8),  # R ~ 42 m
  ]
  reader.update([(t0, frames)], 0)
  st = _tracker_state(v_ego=25.0)
  tracker.update(st, reader, [(t0, frames)], 0, t0, start_dist=200.0)
  assert st.vehicleNaviCurveDistance == pytest.approx(120.0, abs=1.0)
  # Once the car advances 100 m (near curve at 20 m, sharp curve now at 180 m <= 200 m), both are eligible.
  for i in range(1, 9):
    ti = t0 + i * 500_000_000
    st2 = _tracker_state(v_ego=25.0)
    tracker.update(st2, reader, [(ti, [_pos_frame(offset=int(12.5 * i), path=8)])], 0, ti, start_dist=200.0)
  assert st2.vehicleNaviCurveSpeed > 0.0


def test_tracker_all_roads_allows_main_curves_while_keeping_ramp_and_stub_highway_only(reader):
  tracker = StockNaviCurveTracker(PROFILE)
  t0 = TIME
  frames = [
    _seg_frame(0, path=8),
    _pos_frame(offset=0, path=8),
    _stub_exit_frame(180, +10),
    _curve_frame(0x4BA, 120, 60, 540, path=8),  # main curve R = 3.8 * 29 = 110.2 m
    _curve_frame(0x4DC, 150, 80, 491, path=9),  # sharper ramp R = 3.8 * 20 = 76.0 m
  ]
  reader.update([(t0, frames)], bus=0)

  # Local road (road_allowed=False) with all_roads=False -> blocked
  st_blocked = _tracker_state(v_ego=20.0, road_allowed=False, frw_info=2, right_blinker=True)
  tracker.update(st_blocked, reader, [(t0, frames)], 0, t0, ramp_control_enabled=True, all_roads=False)
  assert st_blocked.vehicleNaviCurveSpeed == 0.0
  assert st_blocked.vehicleNaviJunctionType == 0

  # Same local road with all_roads=True -> main curve active, but STUB junction badge & branch ramp remain highway-only
  t1 = t0 + 100_000_000
  st_local = _tracker_state(v_ego=20.0, road_allowed=False, frw_info=2, right_blinker=True)
  tracker.update(st_local, reader, [(t1, [_pos_frame(offset=2, path=8)])], 0, t1, ramp_control_enabled=True, all_roads=True)
  assert st_local.vehicleNaviCurveIsRamp is False
  assert st_local.vehicleNaviCurveSpeed == pytest.approx(math.sqrt(1.9 * 110.2) * 3.6)
  assert st_local.vehicleNaviJunctionType == 0

  # Route recalc still clears geometry even when all_roads=True
  t2 = t1 + 100_000_000
  st_recalc = _tracker_state(v_ego=20.0, road_allowed=False)
  tracker.update(st_recalc, reader, [(t2, [_pos_frame(offset=4, path=8), _seg_frame(2, path=0)])], 0, t2, all_roads=True)
  assert st_recalc.vehicleNaviCurveSpeed == 0.0
  assert st_recalc.vehicleNaviCurveRouteState == 2



