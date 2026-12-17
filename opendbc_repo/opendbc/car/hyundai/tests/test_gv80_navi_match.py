"""GV80 순정내비 매치: 0x4B4 차로 수, 톨게이트, 0x4B5 단독 TBT 회전 폴백.

새 기능이 아니라 기존 표준 vNAVI 필드(vehicleNaviMappedLaneCount,
vehicleNaviTurnInfo)에 GV80 CAN 신호를 연결하는 매치 층만 검증한다.
분기(0x49/0x01)는 회전 안내로 승격하지 않는다.
"""
from types import SimpleNamespace

from opendbc.car.hyundai.carstate import CarState, LEGACY_NAVI_SEGMENT_4B5_MSG


def _state(gv80=True):
  state = CarState.__new__(CarState)
  state.gv80_navi = gv80
  state.totalDistance = 0.0
  state.vehicleNaviLaneHorizon = []
  state.vehicleNaviTbtTurnEvents = []
  state.vehicleNaviGv80TollgateTarget = None
  state.vehicleNaviRouteState = 1
  state.vehicleNaviRoutePathIndex = 8
  state.vehicleNaviRouteResetTimestamp = 0
  state.hda_info_4a3 = None
  return state


def _ret(**kwargs):
  ret = SimpleNamespace(vehicleNaviTurnInfo=-1, vehicleNaviTurnDistance=0.0,
                        vehicleNaviTurnSource=0, vehicleNaviMappedLaneCount=0,
                        vehicleNaviAvailable=False)
  for key, value in kwargs.items():
    setattr(ret, key, value)
  return ret


def _frame(offset, path, btype, rattr, angle_deg):
  header = offset | (path << 13)
  angle_raw = round(angle_deg / 1.40625) & 0xff
  return bytes([header & 0xff, (header >> 8) & 0xff, (header >> 16) & 0xff,
                btype, rattr, angle_raw, 0, 0])


def _parser(frames):
  values = {f'BYTE_{n}': [frame[n - 1] for frame in frames] for n in range(1, 9)}
  timestamps = [(i + 1) * 100_000_000 for i in range(len(frames))]
  return SimpleNamespace(
    message_states={0x4B5: SimpleNamespace(size=8, timestamps=timestamps)},
    vl_all={LEGACY_NAVI_SEGMENT_4B5_MSG: values},
    _last_update_nanos=len(frames) * 100_000_000,
  )


def test_lane_horizon_current_and_expiry():
  state = _state()
  state._gv80_update_lane_horizon(0.0, 3)
  state._gv80_update_lane_horizon(1000.0, 2)
  assert state._gv80_current_road_lanes() == 3
  state.totalDistance = 1000.0
  assert state._gv80_current_road_lanes() == 2
  state.totalDistance = 1000.0 + 15001.0
  assert state._gv80_current_road_lanes() == 0
  state._gv80_update_lane_horizon(state.totalDistance, 7)  # invalid count ignored
  assert state._gv80_current_road_lanes() == 0


def test_lane_count_fallback_output():
  state = _state()
  state._gv80_update_lane_horizon(0.0, 4)
  ret = _ret()
  state._update_gv80_navi_match_output(ret, link_class=5, hda_fresh=True)
  assert ret.vehicleNaviMappedLaneCount == 4
  ret = _ret(vehicleNaviMappedLaneCount=2)  # existing value wins
  state._update_gv80_navi_match_output(ret, link_class=5, hda_fresh=True)
  assert ret.vehicleNaviMappedLaneCount == 2


def test_tollgate_from_target_and_toll_exist():
  state = _state()
  state.vehicleNaviGv80TollgateTarget = 300.0
  ret = _ret()
  state._update_gv80_navi_match_output(ret, link_class=1, hda_fresh=True)
  assert (ret.vehicleNaviTurnInfo, ret.vehicleNaviTurnDistance) == (6, 300.0)

  state = _state()
  state.hda_info_4a3 = {'TollExist': 1}
  ret = _ret()
  state._update_gv80_navi_match_output(ret, link_class=1, hda_fresh=True)
  assert (ret.vehicleNaviTurnInfo, ret.vehicleNaviTurnDistance) == (6, 40.0)


def test_toll_exist_does_not_rearm_right_after_passing():
  # 2026-12-16 실측: TollExist가 유지·깜빡이면 지날 때마다 새 40m 목표가 생겨 1분에 6회 카운트다운.
  state = _state()
  state.hda_info_4a3 = {'TollExist': 1}
  ret = _ret()
  state._update_gv80_navi_match_output(ret, link_class=1, hda_fresh=True)
  assert (ret.vehicleNaviTurnInfo, ret.vehicleNaviTurnDistance) == (6, 40.0)

  # 목표(40m)를 15m 넘게 지나면 해제되고, 신호가 남아 있어도 500m 동안 다시 무장하지 않는다.
  for distance in (56.0, 200.0, 400.0, 555.0):
    state.totalDistance = distance
    ret = _ret()
    state._update_gv80_navi_match_output(ret, link_class=1, hda_fresh=True)
    assert ret.vehicleNaviTurnInfo == -1

  # 쿨다운이 끝나면 다시 정상 예고
  state.totalDistance = 557.0
  ret = _ret()
  state._update_gv80_navi_match_output(ret, link_class=1, hda_fresh=True)
  assert (ret.vehicleNaviTurnInfo, ret.vehicleNaviTurnDistance) == (6, 40.0)


def test_toll_cooldown_does_not_block_4b8_tollgate_preview():
  state = _state()
  state.vehicleNaviGv80TollCooldownUntil = 1000.0
  state.vehicleNaviGv80TollgateTarget = 300.0  # 0x4B8 kind=8 실제 거리 예고
  ret = _ret()
  state._update_gv80_navi_match_output(ret, link_class=1, hda_fresh=True)
  assert (ret.vehicleNaviTurnInfo, ret.vehicleNaviTurnDistance) == (6, 300.0)


def test_explicit_tbt_is_never_overwritten():
  state = _state()
  state.vehicleNaviGv80TollgateTarget = 100.0
  state._gv80_add_tbt_turn(2, 200.0, 90.0)
  ret = _ret(vehicleNaviTurnInfo=3, vehicleNaviTurnDistance=500.0, vehicleNaviTurnSource=1)
  state._update_gv80_navi_match_output(ret, link_class=5, hda_fresh=True)
  assert (ret.vehicleNaviTurnInfo, ret.vehicleNaviTurnDistance) == (3, 500.0)
  # Explicit TBT pending (source=1, no turn yet) also blocks the fallback.
  ret = _ret(vehicleNaviTurnSource=1)
  state._update_gv80_navi_match_output(ret, link_class=5, hda_fresh=True)
  assert ret.vehicleNaviTurnInfo == -1


def test_tbt_turn_double_lock_and_mainline_suppression():
  state = _state()
  state._gv80_add_tbt_turn(1, 250.0, -90.0)
  ret = _ret()
  state._update_gv80_navi_match_output(ret, link_class=5, hda_fresh=True)
  assert (ret.vehicleNaviTurnInfo, ret.vehicleNaviTurnDistance, ret.vehicleNaviTurnSource) == (1, 250.0, 1)

  state.vehicleNaviRouteState = 2  # guidance off: second lock closed
  ret = _ret()
  state._update_gv80_navi_match_output(ret, link_class=5, hda_fresh=True)
  assert ret.vehicleNaviTurnInfo == -1

  state.vehicleNaviRouteState = 1
  ret = _ret()
  state._update_gv80_navi_match_output(ret, link_class=1, hda_fresh=True)  # freeway mainline
  assert ret.vehicleNaviTurnInfo == -1


def test_consume_tbt_turn_frames():
  state = _state()
  frames = [
    _frame(300, 8, 0xa9, 0x08, -90.0),   # left turn, calc bit set
    _frame(500, 8, 0xa9, 0x00, 90.0),    # calc bit clear: first lock closed
    _frame(700, 8, 0x49, 0x08, 45.0),    # branch: junction only, never a turn
    _frame(900, 8, 0xa9, 0x08, 10.0),    # angle too small
    _frame(1100, 9, 0xa9, 0x08, 90.0),   # wrong path
  ]
  state._gv80_consume_tbt_turn_frames(_parser(frames), 0, 500_000_000, 8)
  assert [(ev['type'], ev['target']) for ev in state.vehicleNaviTbtTurnEvents] == [(1, 300.0)]


def test_non_gv80_is_untouched():
  state = _state(gv80=False)
  state._gv80_update_lane_horizon(0.0, 3)
  state.vehicleNaviGv80TollgateTarget = 100.0
  ret = _ret()
  state._update_gv80_navi_match_output(ret, link_class=5, hda_fresh=True)
  assert ret.vehicleNaviTurnInfo == -1 and ret.vehicleNaviMappedLaneCount == 0


def test_unconfirmed_road_and_passed_turn_do_not_publish_a_turn():
  state = _state()
  state._gv80_add_tbt_turn(2, 100., 90.)
  ret = _ret()
  state._update_gv80_navi_match_output(ret, link_class=0, hda_fresh=False)
  assert ret.vehicleNaviTurnInfo == -1
  state.totalDistance = 104.
  state._update_gv80_navi_match_output(ret, link_class=5, hda_fresh=True)
  assert ret.vehicleNaviTurnInfo == -1


def test_new_path_does_not_reuse_a_previous_turn_or_toll():
  state = _state()
  state.vehicleNaviRoutePathIndex = 8
  state.vehicleNaviGv80TollgateTarget = 120.
  state._gv80_add_tbt_turn(2, 100., 90.)
  state._gv80_consume_tbt_turn_frames(_parser([_frame(500, 9, 0xa9, 8, -90)]), 0, 100_000_000, 9)
  ret = _ret()
  state._update_gv80_navi_match_output(ret, link_class=5, hda_fresh=True)
  assert (ret.vehicleNaviTurnInfo, ret.vehicleNaviTurnDistance) == (1, 500.)


def test_invalid_road_class_never_queues_a_turn():
  state = _state()
  state._gv80_consume_tbt_turn_frames(_parser([_frame(100, 8, 0xa9, 15, -90)]), 0, 100_000_000, 8)
  assert not state.vehicleNaviTbtTurnEvents
