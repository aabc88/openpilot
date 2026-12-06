from dataclasses import replace
from types import SimpleNamespace

import pytest

from openpilot.cereal import log
from opendbc.can import CANPacker, CANParser
from opendbc.can.parser import get_raw_value
from opendbc.car import structs
from opendbc.car.hyundai import hyundaicanfd
from opendbc.car.stock_can.profiles import HudLaneProfile, STOCK_CAN_PROFILES, get_stock_can_profile
from opendbc.car.hyundai.values import CAR, HyundaiFlags


T = 10_000_000_000
DBC = 'hyundai_canfd_generated'
# Original camera and display frames from K8 534/6. Both lane samples have white paint and high confidence.
STOCK = bytes.fromhex('29f8054000000000c1fff2c80300004000000000000020204033110012010000')
LEFT_DASH = bytes.fromhex('aaf0ce0f1010113380333002a50100000000fe01150100002d00000000000000')
RIGHT_DASH = bytes.fromhex('b68430101001113341331f027802000000005902d50100000000000000000000')


@pytest.fixture
def hud(monkeypatch):
  keys = {'CcncClusterDisplay': 1}
  monkeypatch.setattr(hyundaicanfd, 'Params', lambda: SimpleNamespace(get_int=lambda key: keys.get(key, 0), get=lambda key: '0'))
  hyundaicanfd.create_ccnc_messages.__dict__.clear()
  camera = CANParser(DBC, [('ADRV_0x161', 20)], 2)
  camera.update([(T, [(0x161, STOCK, 2)])])
  lane = CANParser(DBC, [('CAM_0x362', 20)], 1)
  output = CANPacker(DBC)
  state = SimpleNamespace(
    cp=CANParser(DBC, [], 0), cp_alt=lane, cp_cam=camera, cam_0x362=lane.vl[0x362], adrv_0x161=camera.vl[0x161],
    stock_can=SimpleNamespace(hud_lane_parser=lane),
    out=structs.CarState(canValid=True), modelV2=log.ModelDataV2.new_message(), trailer_connected=False,
    lfahda_cluster=None, cruise_buttons_msg=None, adrv_0x200=None, adrv_0x1ea=None, ccnc_0x162=None,
    is_metric=True, paddle_button_prev=0, softHoldActive=0,
  )
  # Register a synthetic hud_lanes profile on a test fingerprint so the generic
  # HudLaneProfile path stays fully tested while K8 PE keeps solid lines by default.
  base_pe = get_stock_can_profile(CAR.KIA_K8_HEV_PE)
  synthetic_car = 'TEST_HUD_DASHED_CAR'
  monkeypatch.setitem(STOCK_CAN_PROFILES, synthetic_car, replace(base_pe, hud_lanes=HudLaneProfile(bus=1, message_name='CAM_0x362')))
  cp = SimpleNamespace(flags=HyundaiFlags.CAMERA_SCC, carFingerprint=synthetic_car, notCar=False)
  can = SimpleNamespace(ECAN=0, CAM=2, ACAN=1)
  control = structs.CarControl(enabled=True, latActive=True)
  control.hudControl.leftLaneVisible = control.hudControl.rightLaneVisible = True

  def receive(data=LEFT_DASH, stamp=T, bus=None):
    lane.update([(stamp, [(0x362, data, lane.bus if bus is None else bus)])])
    if 0x362 in lane.dat:
      values = lane.vl[0x362]
      state.out.leftLaneLine = int(10 * values['LEFT_LANE_COLOR'] + values['LEFT_LANE_TYPE'])
      state.out.rightLaneLine = int(10 * values['RIGHT_LANE_COLOR'] + values['RIGHT_LANE_TYPE'])
      state.out.laneLineInfoMonoTime = lane.ts_nanos[0x362]['LEFT_LANE_TYPE']

  def send(now=T, frame=5):
    packet, = hyundaicanfd.create_ccnc_messages(
      cp, output, can, frame, control, state, control.hudControl, 0, False, False, 0, False, 0, 0, now_nanos=now)
    address, data, bus = packet
    assert address == 0x161 and bus == can.ECAN
    assert int.from_bytes(data[:2], 'little') == hyundaicanfd.hkg_can_fd_checksum(address, None, bytearray(data))
    sigs = output.dbc.addr_to_msg[address].sigs
    return tuple(get_raw_value(data, sigs[name]) for name in ('LANELINE_LEFT', 'LANELINE_RIGHT'))

  yield SimpleNamespace(receive=receive, send=send, state=state, control=control, can=can, cp=cp, lane=lane, keys=keys)
  hyundaicanfd.create_ccnc_messages.__dict__.clear()


@pytest.mark.parametrize('vehicle,data,expected', [
  (CAR.KIA_K8_HEV_1ST_GEN, LEFT_DASH, (2, 2)),
  (CAR.KIA_K8_HEV_1ST_GEN, RIGHT_DASH, (2, 2)),
  (CAR.KIA_K8_HEV_PE, LEFT_DASH, (2, 2)),
  (CAR.KIA_K8_HEV_PE, RIGHT_DASH, (2, 2)),
  ('TEST_HUD_DASHED_CAR', LEFT_DASH, (8, 2)),
  ('TEST_HUD_DASHED_CAR', RIGHT_DASH, (2, 8)),
])
def test_recorded_sides_and_legacy_switch(hud, data, expected, vehicle):
  hud.cp.carFingerprint = vehicle
  hud.receive(data)
  assert hud.send() == expected
  if vehicle == CAR.KIA_K8_HEV_PE:
    hud.state.modelV2.meta.laneChangeAvailableLeft = True
    assert hud.send() == (6, 2)
    hud.state.modelV2.meta.laneChangeAvailableLeft = False
  hud.keys['CcncClusterDisplay'] = 0
  assert hud.send(frame=100) == (2, 2)


@pytest.mark.parametrize('age,expected', [(0, 8), (150_000_000, 8), (150_000_001, 2), (-1, 2)])
def test_controller_time_expires_a_stopped_source(hud, age, expected):
  hud.receive()
  assert hud.send(T + age) == (expected, 2)


def test_failed_crc_does_not_extend_a_previous_sample(hud):
  hud.receive()
  damaged = bytes([LEFT_DASH[0] ^ 1]) + LEFT_DASH[1:]
  hud.receive(damaged, stamp=T + 100_000_000)
  assert hud.send(T + 150_000_001) == (2, 2)


@pytest.mark.parametrize('fault', ['crc', 'echo', 'no_sample', 'invalid_can', 'other_car', 'trailer', 'low_confidence',
                                   'missing_paint', 'reserved_paint', 'road_edge', 'undecided'])
def test_untrusted_lane_does_not_draw_a_dash(hud, fault):
  data = LEFT_DASH
  if fault == 'crc':
    data = bytes([data[0] ^ 1]) + data[1:]
  elif fault in ('low_confidence', 'missing_paint', 'reserved_paint', 'road_edge', 'undecided'):
    _, data, _ = CANPacker(DBC).make_can_msg('CAM_0x362', 1, {
      'LEFT_LANE_LINE': 1 if fault == 'low_confidence' else 3,
      'LEFT_LANE_COLOR': 0 if fault == 'missing_paint' else 4 if fault == 'reserved_paint' else 1,
      'LEFT_LANE_TYPE': {'road_edge': 3, 'undecided': 2}.get(fault, 0),
    })
  if fault != 'no_sample':
    hud.receive(data, bus=129 if fault == 'echo' else 1)
  if fault == 'invalid_can':
    hud.state.out.canValid = False
  if fault == 'other_car':
    hud.cp.carFingerprint = CAR.KIA_EV6
  if fault == 'trailer':
    hud.state.trailer_connected = True
  assert hud.send() == (2, 2)


def test_green_dash_and_warning_priority(hud):
  hud.receive(LEFT_DASH)
  hud.state.modelV2.meta.laneChangeAvailableLeft = True
  assert hud.send() == (10, 2)
  hud.state.out.leftBlindspot = True
  assert hud.send() == (4, 2)
  hud.control.hudControl.leftLaneDepart = True
  assert hud.send(frame=55) == (1, 2)


def test_mixed_double_lines_and_hidden_lane(hud):
  _, data, _ = CANPacker(DBC).make_can_msg('CAM_0x362', 1, {
    'LEFT_LANE_LINE': 2, 'LEFT_LANE_COLOR': 1, 'LEFT_LANE_TYPE': 4,
    'RIGHT_LANE_LINE': 2, 'RIGHT_LANE_COLOR': 3, 'RIGHT_LANE_TYPE': 5,
  })
  hud.receive(data)
  assert hud.send() == (2, 8)
  hud.control.hudControl.rightLaneVisible = False
  assert hud.send() == (2, 14)


def test_physical_lane_bus_with_swapped_roles_and_second_panda(hud):
  hud.can.CAM, hud.can.ECAN, hud.can.ACAN = 6, 5, 4
  hud.state.cp_cam.bus = 6
  hud.state.cp, hud.state.cp_alt = hud.lane, CANParser(DBC, [], 4)
  hud.lane.bus = 5
  hud.receive(RIGHT_DASH)
  assert hud.send() == (2, 8)


@pytest.mark.parametrize("bus", [0, 2])
@pytest.mark.parametrize("vehicle", [CAR.KIA_EV6, CAR.KIA_EV4])
def test_alternate_profile_selects_another_source_and_style(hud, monkeypatch, bus, vehicle):
  # Synthetic profile, registered only in this test.
  source = "CAM_0x2a4"
  lane_profile = HudLaneProfile(message_name=source, bus=bus, max_age_ns=10_000_000, dashed_types=(5,),
                                paint_colors=(3,), confidence_levels=(2,), dashed_styles=((2, 10), (4, 8)))
  base = get_stock_can_profile(hud.cp.carFingerprint)
  hud.cp.carFingerprint = vehicle
  monkeypatch.setitem(STOCK_CAN_PROFILES, vehicle, replace(base, hud_lanes=lane_profile))
  hud.receive(LEFT_DASH)  # This otherwise valid observation is on the wrong source.
  assert hud.send() == (2, 2)
  parser = hud.state.cp if bus == 0 else hud.state.cp_cam
  hud.state.stock_can.hud_lane_parser = parser
  parser._add_message(source, 20)
  packet = CANPacker(DBC).make_can_msg(source, bus, {
    "LEFT_LANE_COLOR": 3, "LEFT_LANE_LINE": 2, "LEFT_LANE_TYPE": 5,
    "RIGHT_LANE_COLOR": 1, "RIGHT_LANE_LINE": 3, "RIGHT_LANE_TYPE": 0,
  })
  parser.update([(T, [packet])])
  assert hud.send(T + 10_000_000) == (10, 2)
  assert hud.send(T + 10_000_001) == (2, 2)
  hud.state.out.leftBlindspot = True
  assert hud.send() == (4, 2)
