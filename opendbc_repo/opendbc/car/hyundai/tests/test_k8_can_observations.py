from unittest.mock import Mock

import pytest

from opendbc.can import CANPacker
from opendbc.car import Bus, structs
from opendbc.car.hyundai import carstate, hyundaicanfd
from opendbc.car.hyundai.interface import CarInterface
from opendbc.car.hyundai.values import CAR, HyundaiFlags


@pytest.mark.parametrize("vehicle,hda2,panda_count", [(CAR.KIA_K8_HEV_1ST_GEN, False, 1),
                                                       (CAR.KIA_K8_HEV_1ST_GEN, True, 1),
                                                       (CAR.KIA_K8_HEV_1ST_GEN, True, 2),
                                                       (CAR.KIA_EV6, False, 1)])
def test_observations_through_vehicle_receive_path(monkeypatch, vehicle, hda2, panda_count):
  params = Mock()
  params.get_int.return_value = 0
  params.get_bool.side_effect = lambda key: key == "ControlsReady"
  params.get.return_value = str({bus: {} for bus in range(4 * panda_count)})
  monkeypatch.setattr(carstate, "Params", lambda: params)
  monkeypatch.setattr(hyundaicanfd, "Params", lambda: params)
  flags = HyundaiFlags.CANFD | (HyundaiFlags.HYBRID if vehicle == CAR.KIA_K8_HEV_1ST_GEN else HyundaiFlags.EV)
  if hda2:
    flags |= HyundaiFlags.CANFD_HDA2
  cp = structs.CarParams(carFingerprint=vehicle, flags=int(flags), safetyConfigs=[{}] * panda_count)
  # Exercise the public receive entry point without starting a transmit controller.
  ci = CarInterface.__new__(CarInterface)
  ci.CS = carstate.CarState(cp)
  ci.can_parsers = ci.CS.get_can_parsers(cp)
  ci.v_ego_cluster_seen = False
  camera = ci.can_parsers[Bus.cam]
  camera.controls_ready = True
  ci.CS.controls_ready_count = 121
  packer = CANPacker(camera.dbc_name)

  def icon(counter):
    return packer.make_can_msg("CCNC_0x162", camera.bus, {"COUNTER": counter, "LF_DETECT": 3, "LF_DETECT_DISTANCE": 12.3})

  # The normal discovery path waits for a verified camera frame.
  assert ci.update([1_000_000_000, [icon(1)]]).k8DisplayIconMonoTime == 0
  nav_bus = 4 * (panda_count - 1)
  stamp = 1_010_000_000
  decoded = ci.update([(stamp, [icon(2), (0x4BA, bytes.fromhex("0d07f92f8c042060"), nav_bus),
                                (0x4DC, bytes.fromhex("8927f911ae032064"), nav_bus)])])
  assert not camera.message_states[0x162].ignore_counter
  with structs.CarState.from_bytes(decoded.to_bytes()) as state:
    if vehicle == CAR.KIA_K8_HEV_1ST_GEN:
      assert state.k8DisplayIconMonoTime == stamp
      assert [(obj.zone, str(obj.kind), obj.forwardDm) for obj in state.k8DisplayIcons] == [(2, "car", 123)]
      assert [(c.sourceCanId, c.pathIndex, c.offsetAtRxM) for c in state.k8NaviCurves] == [(0x4BA, 8, 1805), (0x4DC, 9, 1929)]
    else:
      assert state.k8DisplayIconMonoTime == 0
      assert not state.k8DisplayIcons and not state.k8NaviCurves

  empty = ci.update([])
  assert empty.k8DisplayIconMonoTime == 0 and not empty.k8DisplayIcons and not empty.k8NaviCurves
