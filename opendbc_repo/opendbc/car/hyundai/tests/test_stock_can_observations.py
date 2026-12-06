from dataclasses import replace
from unittest.mock import Mock

import pytest

from opendbc.can import CANPacker
from opendbc.car import Bus, interfaces, structs
from opendbc.car.hyundai import carstate, hyundaicanfd
from opendbc.car.hyundai.interface import CarInterface
from opendbc.car.hyundai.values import CAR, HyundaiFlags
from opendbc.car.stock_can.profiles import HudLaneProfile, STOCK_CAN_PROFILES, StockCanProfile


def vehicle_interface(monkeypatch, vehicle, hda2=False, panda_count=1):
  params = Mock()
  params.get_int.return_value = 0
  params.get_bool.side_effect = lambda key: key == "ControlsReady"
  params.get.return_value = str({bus: {} for bus in range(4 * panda_count)})
  monkeypatch.setattr(carstate, "Params", lambda: params)
  monkeypatch.setattr(hyundaicanfd, "Params", lambda: params)
  monkeypatch.setattr(interfaces, "Params", lambda: params)
  monkeypatch.setattr(CarInterface, "CarController", Mock())
  flags = HyundaiFlags.CANFD | (HyundaiFlags.EV if vehicle == CAR.KIA_EV6 else HyundaiFlags.HYBRID)
  if hda2:
    flags |= HyundaiFlags.CANFD_HDA2
  cp = structs.CarParams(carFingerprint=vehicle, flags=int(flags), safetyConfigs=[{}] * panda_count)
  return CarInterface(cp)


@pytest.mark.parametrize("vehicle,hda2,panda_count", [(CAR.KIA_K8_HEV_PE, False, 1),
                                                     (CAR.KIA_K8_HEV_PE, True, 1),
                                                     (CAR.KIA_K8_HEV_PE, True, 2),
                                                     (CAR.KIA_K8_HEV_1ST_GEN, True, 1),
                                                     (CAR.KIA_EV6, False, 1)])
def test_observations_through_vehicle_receive_path(monkeypatch, vehicle, hda2, panda_count):
  ci = vehicle_interface(monkeypatch, vehicle, hda2, panda_count)
  camera = ci.can_parsers[Bus.cam]
  camera.controls_ready = True
  ci.CS.controls_ready_count = 121
  packer = CANPacker(camera.dbc_name)

  def icon(counter):
    return packer.make_can_msg("CCNC_0x162", camera.bus, {"COUNTER": counter, "LF_DETECT": 3, "LF_DETECT_DISTANCE": 12.3})

  # The normal discovery path waits for a verified camera frame.
  assert ci.update([1_000_000_000, [icon(1)]]).stockDisplayIconMonoTime == 0
  nav_bus = 4 * (panda_count - 1)
  stamp = 1_010_000_000
  # Physical bus 0, original PE frame from route 534/008.
  lanes = (0x1B5, bytes.fromhex("9c7dc5a3c08f0000cb18ebc423318800bd192bcb000000000000000000000000"), nav_bus)
  decoded = ci.update([(stamp, [icon(2), lanes, (0x4BA, bytes.fromhex("0d07f92f8c042060"), nav_bus),
                                (0x4DC, bytes.fromhex("8927f911ae032064"), nav_bus)])])
  assert not camera.message_states[0x162].ignore_counter
  with structs.CarState.from_bytes(decoded.to_bytes()) as state:
    if vehicle == CAR.KIA_K8_HEV_PE:
      assert state.stockDisplayIconMonoTime == stamp
      assert [(obj.zone, str(obj.kind), obj.forwardDm) for obj in state.stockDisplayIcons] == [(2, "car", 123)]
      assert [(c.sourceCanId, c.pathIndex, c.offsetAtRxM) for c in state.stockNaviCurves] == [(0x4BA, 8, 1805), (0x4DC, 9, 1929)]
      geometry = state.stockLaneGeometry
      assert geometry.receivedMonoTime == stamp and geometry.leftValid and geometry.rightValid
      assert geometry.leftPositionM == pytest.approx(-507 * .0039625)
      assert geometry.rightPositionM == pytest.approx(393 * .0039625)
    else:
      assert getattr(ci.CS, "stock_can", None) is None
      assert state.stockDisplayIconMonoTime == 0
      assert not state.stockDisplayIcons and not state.stockNaviCurves
      assert state.stockLaneGeometry.receivedMonoTime == 0

  empty = ci.update([])
  assert empty.stockDisplayIconMonoTime == 0 and not empty.stockDisplayIcons and not empty.stockNaviCurves
  assert empty.stockLaneGeometry.receivedMonoTime == 0


@pytest.mark.parametrize("feature", ["display_icons", "navi_curves", "hud_lanes"])
def test_independent_features_on_another_fingerprint(monkeypatch, feature):
  # Synthetic profile; move the inputs to a different physical bus.
  if feature == "hud_lanes":
    profile_feature = HudLaneProfile(bus=0, message_name="CAM_0x362", dedicated_rx=True)
  else:
    source = getattr(STOCK_CAN_PROFILES[CAR.KIA_K8_HEV_PE], feature)
    options = {"bus": 0} if feature == "navi_curves" else {"bus": 0, "dedicated_rx": True}
    profile_feature = replace(source, **options)
  monkeypatch.setitem(STOCK_CAN_PROFILES, CAR.KIA_EV6, StockCanProfile(**{feature: profile_feature}))
  ci = vehicle_interface(monkeypatch, CAR.KIA_EV6, hda2=True, panda_count=2)
  assert ci.can_parsers[Bus.alt].bus == 4
  packer = CANPacker(ci.can_parsers[Bus.pt].dbc_name)
  lane = packer.make_can_msg("CAM_0x362", 4, {"LEFT_LANE_COLOR": 1})
  icon = packer.make_can_msg("CCNC_0x162", 4, {"COUNTER": 1, "LF_DETECT": 3})
  curve = (0x4BA, bytes.fromhex("0d07f92f8c042060"), 4)
  state = ci.update([(1_000_000_000, [icon, lane, curve])])
  assert bool(state.stockDisplayIcons) == (feature == "display_icons")
  assert bool(state.stockNaviCurves) == (feature == "navi_curves")
  hud_parser = ci.CS.stock_can.hud_lane_parser
  if feature == "hud_lanes":
    assert hud_parser.dat[0x362] == lane[1]
  else:
    assert hud_parser is None
  assert 0x162 not in ci.can_parsers[Bus.alt].addresses
  assert 0x362 not in ci.can_parsers[Bus.alt].addresses


def test_k8_pe_curve_tracker_integrates_through_car_interface_without_affecting_1st_gen(monkeypatch):
  pe = vehicle_interface(monkeypatch, CAR.KIA_K8_HEV_PE, hda2=False)
  gen1 = vehicle_interface(monkeypatch, CAR.KIA_K8_HEV_1ST_GEN, hda2=False)
  for ci in (pe, gen1):
    ci.CS.controls_ready_count = 122
    for cp in ci.can_parsers.values():
      if cp is not None:
        cp.controls_ready = True
  packer = CANPacker(pe.can_parsers[Bus.pt].dbc_name)
  bus = pe.can_parsers[Bus.pt].bus
  seg_raw = (8 << 13) | (1 << 22)
  seg_vals = {f"BYTE_{i + 1}": (seg_raw >> (i * 8)) & 0xFF for i in range(8)}
  def gear(cnt):
    return packer.make_can_msg("GEAR_SHIFTER", bus, {"GEAR": 4, "COUNTER": cnt % 16})  # D

  hda_msg = packer.make_can_msg("HDA_INFO_4A3", bus, {"LinkClass": 2, "Frwinfo": 0})
  seg_msg = packer.make_can_msg("NEW_MSG_4B9", bus, seg_vals)
  pos_msg = (0x4B4, (8 << 13).to_bytes(8, "little"), bus)
  curve_bits = 120 | (8 << 13) | (60 << 23) | (531 << 33) | (1 << 53)  # offset=120m, span=120m, code=531
  curve_msg = (0x4BA, curve_bits.to_bytes(8, "little"), bus)
  t0 = 10_000_000_000

  # First tick runs controls_ready_count 122 -> 123 (caches HDA/navi messages); second tick evaluates them.
  pe.update([(t0 - 10_000_000, [gear(0), hda_msg, pos_msg])])
  gen1.update([(t0 - 10_000_000, [gear(0), hda_msg, pos_msg])])
  pe_s0 = pe.update([(t0, [gear(1), hda_msg, seg_msg, pos_msg, curve_msg])])
  gen1_s0 = gen1.update([(t0, [gear(1), hda_msg, seg_msg, pos_msg, curve_msg])])
  assert pe_s0.vehicleNaviCurveCurvature == pytest.approx(1.0 / (3.8 * 20.0))
  assert gen1_s0.vehicleNaviCurveCurvature == pytest.approx(1.0 / (4.4 * 20.0))

  # 5 seconds later with 0x4B4 + 0x4A3 fresh and no new 0x4B9: PE stays active, 1st gen keeps upstream 2 s timeout.
  for i in range(1, 11):
    ti = t0 + i * 500_000_000
    pe_si = pe.update([(ti, [gear(i + 1), hda_msg, pos_msg])])
    gen1_si = gen1.update([(ti, [gear(i + 1), hda_msg, pos_msg])])
  assert pe_si.vehicleNaviCurveRouteState == 1 and pe_si.vehicleNaviCurveSpeed > 0.0
  assert gen1_si.vehicleNaviCurveRouteState == 3 and gen1_si.vehicleNaviCurveSpeed == 0.0


def test_cached_lane_geometry_and_navi_curves_reuse_and_expiry(monkeypatch):
  ci = vehicle_interface(monkeypatch, CAR.KIA_K8_HEV_PE, hda2=False)
  t0 = 10_000_000_000
  lanes = (0x1B5, bytes.fromhex("9c7dc5a3c08f0000cb18ebc423318800bd192bcb000000000000000000000000"), 0)
  curve = (0x4BA, bytes.fromhex("0d07f92f8c042060"), 0)
  s0 = ci.update([(t0, [lanes, curve])])
  # Subsequent frames with no new CAN frames must reuse cached readers identically until max_age_ns.
  s1 = ci.update([(t0 + 50_000_000, [])])
  assert s1.stockLaneGeometry.receivedMonoTime == t0
  assert s1.stockLaneGeometry.leftPositionM == pytest.approx(s0.stockLaneGeometry.leftPositionM)
  assert s1.stockLaneGeometry.rightPositionM == pytest.approx(s0.stockLaneGeometry.rightPositionM)
  assert [(c.sourceCanId, c.offsetAtRxM) for c in s1.stockNaviCurves] == [(0x4BA, 1805)]
  # Backwards timestamp must not leak cached stale/future values.
  s_back = ci.update([(t0 - 1, [])])
  assert s_back.stockLaneGeometry.receivedMonoTime == 0
  assert not s_back.stockNaviCurves
  # Expiry past max_age_ns must clear both cached outputs.
  lane_age = STOCK_CAN_PROFILES[CAR.KIA_K8_HEV_PE].lane_geometry.max_age_ns
  curve_age = STOCK_CAN_PROFILES[CAR.KIA_K8_HEV_PE].navi_curves.max_age_ns
  assert ci.update([(t0 + lane_age + 1, [])]).stockLaneGeometry.receivedMonoTime == 0
  assert not ci.update([(t0 + curve_age + 1, [])]).stockNaviCurves


def test_k8_pe_all_roads_curve_tracking_respects_ej_params_without_affecting_1st_gen(monkeypatch):
  pe = vehicle_interface(monkeypatch, CAR.KIA_K8_HEV_PE, hda2=False)
  gen1 = vehicle_interface(monkeypatch, CAR.KIA_K8_HEV_1ST_GEN, hda2=False)
  param_values = {"StockNaviCurveEnable": "1", "StockNaviCurveAllRoads": "1"}
  for ci in (pe, gen1):
    ci.CS.controls_ready_count = 122
    ci.CS.op_params.get.side_effect = lambda key, default=None: param_values.get(key, default)
    for cp in ci.can_parsers.values():
      if cp is not None:
        cp.controls_ready = True
  packer = CANPacker(pe.can_parsers[Bus.pt].dbc_name)
  bus = pe.can_parsers[Bus.pt].bus
  seg_raw = (8 << 13) | (0 << 22)  # MPP
  seg_vals = {f"BYTE_{i + 1}": (seg_raw >> (i * 8)) & 0xFF for i in range(8)}

  def gear(cnt):
    return packer.make_can_msg("GEAR_SHIFTER", bus, {"GEAR": 4, "COUNTER": cnt % 16})

  hda_local = packer.make_can_msg("HDA_INFO_4A3", bus, {"LinkClass": 5, "Frwinfo": 0})
  seg_msg = packer.make_can_msg("NEW_MSG_4B9", bus, seg_vals)
  pos_msg = (0x4B4, (8 << 13).to_bytes(8, "little"), bus)
  curve_bits = 120 | (8 << 13) | (30 << 23) | (540 << 33) | (1 << 53)  # R = 3.8 * 29 = 110.2 m
  curve_msg = (0x4BA, curve_bits.to_bytes(8, "little"), bus)
  t0 = 10_000_000_000

  pe.update([(t0 - 10_000_000, [gear(0), hda_local, pos_msg])])
  gen1.update([(t0 - 10_000_000, [gear(0), hda_local, pos_msg])])
  pe_s0 = pe.update([(t0, [gear(1), hda_local, seg_msg, pos_msg, curve_msg])])
  gen1_s0 = gen1.update([(t0, [gear(1), hda_local, seg_msg, pos_msg, curve_msg])])

  assert pe_s0.vehicleNaviCurveRoadAllowed is False
  assert pe_s0.vehicleNaviCurveSpeed == pytest.approx((1.9 * 110.2) ** 0.5 * 3.6)
  assert gen1_s0.vehicleNaviCurveRoadAllowed is False
  assert gen1_s0.vehicleNaviCurveSpeed == 0.0

  # Turning StockNaviCurveAllRoads OFF restricts PE back to highway/IC-JC after param refresh.
  param_values["StockNaviCurveAllRoads"] = "0"
  t1 = t0 + 1_100_000_000
  pe_s1 = pe.update([(t1, [gear(2), hda_local, pos_msg])])
  assert pe_s1.vehicleNaviCurveSpeed == 0.0



