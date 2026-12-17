from types import SimpleNamespace as NS

import pytest

from opendbc.car import Bus, structs
from opendbc.car.hyundai import carcontroller, hyundaicanfd
from opendbc.car.hyundai.values import CAR, HyundaiFlags


LKAS11_TEMPLATE = {
  "CF_Lkas_LdwsActivemode": 0,
  "CF_Lkas_LdwsSysState": 0,
  "CF_Lkas_SysWarning": 0,
  "CF_Lkas_LdwsLHWarning": 0,
  "CF_Lkas_LdwsRHWarning": 0,
  "CF_Lkas_HbaLamp": 0,
  "CF_Lkas_FcwBasReq": 0,
  "CF_Lkas_HbaSysState": 0,
  "CF_Lkas_FcwOpt": 0,
  "CF_Lkas_HbaOpt": 0,
  "CF_Lkas_FcwSysState": 0,
  "CF_Lkas_FcwCollisionWarning": 0,
  "CF_Lkas_FusionState": 0,
  "CF_Lkas_FcwOpt_USM": 0,
  "CF_Lkas_LdwsOpt_USM": 0,
}


def setup_controller(monkeypatch, *, canfd=False, settings=None):
  cfg = {"MaxAngleFrames": 89}
  if settings:
    cfg.update(settings)

  params = NS(get_int=lambda key: cfg.get(key, 0), get_bool=lambda key: False)
  monkeypatch.setattr(carcontroller, "Params", lambda: params)
  monkeypatch.setattr(hyundaicanfd, "Params", lambda: params)
  monkeypatch.setattr(hyundaicanfd, "create_lfahda_cluster", lambda *a, **kw: [])
  monkeypatch.setattr(hyundaicanfd, "create_lfa_icon_non_camera_scc", lambda *a, **kw: [])
  monkeypatch.setattr(carcontroller.CarController, "create_button_messages", lambda *a, **kw: [])

  if canfd:
    flags = int(HyundaiFlags.CANFD | HyundaiFlags.CAMERA_SCC)
    cp = structs.CarParams(carFingerprint=CAR.KIA_EV6, flags=flags, wheelbase=3.0, steerRatio=14.26)
    dbc = {Bus.pt: "hyundai_canfd_generated"}
  else:
    flags = int(HyundaiFlags.LEGACY | HyundaiFlags.CLUSTER_GEARS)
    cp = structs.CarParams(carFingerprint=CAR.HYUNDAI_GRANDEUR_IG, flags=flags, wheelbase=2.845, steerRatio=16.0)
    dbc = {Bus.pt: "hyundai_kia_generic"}

  controller = carcontroller.CarController(dbc, cp)
  cs = NS(
    out=structs.CarState(canValid=True, steeringPressed=False, steeringTorque=0, vEgoRaw=20.0),
    modelV2=NS(frameId=1, position=NS(yStd=[0.1] * 33)),
    is_metric=True,
    blinker_stalks=None,
    adrv_0x161=None,
    mdps=None,
    steer_touch_2af=None,
    lfa_alt={},
    lfa={},
    lkas11=dict(LKAS11_TEMPLATE),
    mdps12=None,
    clu11=None,
  )
  cc = structs.CarControl(enabled=True, latActive=True)
  return controller, cs, cc, cfg


def step(controller, cs, cc):
  return controller.update(cc.as_reader(), cs, (controller.frame + 1) * 10_000_000)


def advance_to_param_refresh(controller, cs, cc):
  while controller.frame % 50 != 0:
    step(controller, cs, cc)
  return step(controller, cs, cc)


def extract_tx_torque(messages, *, canfd):
  if canfd:
    data = next(dat for addr, dat, _ in messages if addr == 0x12A)
    return ((int.from_bytes(data, "little") >> 41) & 0x7FF) - 1024
  data = next(dat for addr, dat, _ in messages if addr == 0x340)
  return ((int.from_bytes(data, "little") >> 16) & 0x7FF) - 1024


@pytest.mark.parametrize("canfd, expected_org, expected_sat", [
  (False, 384, 384),
  (True, 270, 512),
])
def test_custom_steer_max_passthrough_clamp_and_zero_restore(monkeypatch, canfd, expected_org, expected_sat):
  # Classic CAN keeps Panda safety cap (384) via apply_classic_limits; CAN-FD allows up to HYUNDAI_CUSTOM_STEER_MAX (512).
  controller, cs, cc, cfg = setup_controller(monkeypatch, canfd=canfd, settings={"CustomSteerMax": 250})
  assert controller.steerMaxOrg == expected_org

  # Lower CustomSteerMax passes through on both classic CAN and CAN-FD.
  step(controller, cs, cc)
  assert controller.params.STEER_MAX == 250

  # CustomSteerMax=30000 clamps to 512 (never overflows 11-bit CAN packing),
  # and classic CAN apply_classic_limits further keeps STEER_MAX at 384.
  cfg["CustomSteerMax"] = 30000
  cfg["CustomSteerDeltaUp"] = 10
  cc.actuators.torque = 1.0
  advance_to_param_refresh(controller, cs, cc)
  assert controller.params.STEER_MAX == expected_sat

  # Ramp to full positive saturation and verify CAN value and actuatorsOutput stay bounded.
  ramp_steps = 140 if not canfd else 60
  for _ in range(ramp_steps):
    actuators, messages = step(controller, cs, cc)
  tx_torque = extract_tx_torque(messages, canfd=canfd)
  assert tx_torque == expected_sat
  assert actuators.torqueOutputCan == expected_sat
  assert actuators.torque == pytest.approx(1.0)

  # Resetting CustomSteerMax=0 restores steerMaxOrg.
  cfg["CustomSteerMax"] = 0
  advance_to_param_refresh(controller, cs, cc)
  assert controller.params.STEER_MAX == expected_org


@pytest.mark.parametrize("canfd", [False, True])
@pytest.mark.parametrize("model_desire", [0, 3, 4])
def test_custom_steer_delta_clamps_to_10_for_normal_and_lane_change(monkeypatch, canfd, model_desire):
  controller, cs, cc, _ = setup_controller(
    monkeypatch,
    canfd=canfd,
    settings={
      "CustomSteerDeltaUp": 50,
      "CustomSteerDeltaDown": 50,
      "CustomSteerDeltaUpLC": 49,
      "CustomSteerDeltaDownLC": 49,
    },
  )
  cc.hudControl.modelDesire = model_desire
  cc.latActive = False
  # Prime classic CAN lkas11_active on frame 0 and load params on frame 0.
  step(controller, cs, cc)
  assert controller.steerDeltaUp == 10
  assert controller.steerDeltaDown == 10
  assert controller.steerDeltaUpLC == 10
  assert controller.steerDeltaDownLC == 10
  expected_up = 10 if canfd else 3
  expected_down = 10 if canfd else 7
  assert controller.params.STEER_DELTA_UP == expected_up
  assert controller.params.STEER_DELTA_DOWN == expected_down

  # Rapid recovery from 0 -> -45 counts must step by at most expected_up counts/frame.
  cc.latActive = True
  cc.actuators.torque = -45.0 / controller.params.STEER_MAX
  expected_sequence = [-10, -20, -30, -40, -45, -45] if canfd else [-3, -6, -9, -12, -15, -18]
  prev_tx = 0
  prev_act = 0.0
  for expected in expected_sequence:
    actuators, messages = step(controller, cs, cc)
    tx_torque = extract_tx_torque(messages, canfd=canfd)
    act_counts = actuators.torque * controller.params.STEER_MAX
    assert tx_torque == expected
    assert actuators.torqueOutputCan == expected
    assert act_counts == pytest.approx(expected, abs=1e-3)
    assert abs(tx_torque - prev_tx) <= expected_up
    assert abs(act_counts - prev_act) <= expected_up + 1e-3
    prev_tx = tx_torque
    prev_act = act_counts


def test_driver_torque_override_boundary_oscillation_bounded_classic_can(monkeypatch):
  # Reproduces Grandeur IG Seg 10 / Seg 14 pattern where driver torque oscillates across the
  # driver torque allowance boundary while excessive CustomSteerDelta* (50/50/49/49) is configured.
  controller, cs, cc, _ = setup_controller(
    monkeypatch,
    canfd=False,
    settings={
      "CustomSteerMax": 409,
      "CustomSteerDeltaUp": 50,
      "CustomSteerDeltaDown": 50,
      "CustomSteerDeltaUpLC": 49,
      "CustomSteerDeltaDownLC": 49,
    },
  )
  # Frame 0 primes lkas11_active and loads custom params.
  cc.actuators.torque = 1.0
  actuators, _ = step(controller, cs, cc)
  prev_counts = actuators.torqueOutputCan

  # Ramp up torque so override boundary actively cuts and releases torque (classic rate up <= 3).
  for _ in range(90):
    actuators, messages = step(controller, cs, cc)
    tx_torque = extract_tx_torque(messages, canfd=False)
    assert abs(tx_torque - prev_counts) <= 7
    prev_counts = tx_torque
  assert prev_counts >= 250

  # Alternate driver torque opposing/releasing steering around the allowance boundary,
  # plus rapid sign flips and lane-change desire toggles.
  driver_torques = [-320, -50, -350, 0, -280, -10, -400, 100, -300, 0] * 3
  for idx, drv_trq in enumerate(driver_torques):
    cs.out.steeringTorque = drv_trq
    cc.hudControl.modelDesire = (0, 3, 4)[idx % 3]
    cc.actuators.torque = 1.0 if idx % 5 != 0 else -1.0
    actuators, messages = step(controller, cs, cc)
    tx_torque = extract_tx_torque(messages, canfd=False)
    act_counts = actuators.torque * controller.params.STEER_MAX
    assert tx_torque == actuators.torqueOutputCan
    assert act_counts == pytest.approx(tx_torque, abs=1e-3)
    assert abs(tx_torque - prev_counts) <= 7
    assert abs(act_counts - prev_counts) <= 7.0 + 1e-3
    prev_counts = tx_torque


@pytest.mark.parametrize("canfd, org_up, org_down", [
  (False, 3, 7),
  (True, 2, 3),
])
def test_custom_steer_delta_normal_values_and_zero_restore(monkeypatch, canfd, org_up, org_down):
  controller, cs, cc, cfg = setup_controller(
    monkeypatch,
    canfd=canfd,
    settings={
      "CustomSteerDeltaUp": 2 if not canfd else 3,
      "CustomSteerDeltaDown": 5 if not canfd else 7,
      "CustomSteerDeltaUpLC": 4,
      "CustomSteerDeltaDownLC": 8,
    },
  )
  assert controller.steerDeltaUpOrg == org_up
  assert controller.steerDeltaDownOrg == org_down

  # Normal in-bounds values remain unchanged.
  step(controller, cs, cc)
  base_up = 2 if not canfd else 3
  base_down = 5 if not canfd else 7
  assert controller.steerDeltaUp == base_up
  assert controller.steerDeltaDown == base_down
  assert controller.steerDeltaUpLC == 4
  assert controller.steerDeltaDownLC == 8
  assert controller.params.STEER_DELTA_UP == base_up
  assert controller.params.STEER_DELTA_DOWN == base_down

  cc.hudControl.modelDesire = 3
  step(controller, cs, cc)
  assert controller.params.STEER_DELTA_UP == (3 if not canfd else 4)
  assert controller.params.STEER_DELTA_DOWN == (7 if not canfd else 8)

  # Resetting CustomSteerDelta* to 0 restores steerDeltaUpOrg / steerDeltaDownOrg
  # and LC deltas fall back to steerDeltaUp / steerDeltaDown.
  cfg.update(
    CustomSteerDeltaUp=0,
    CustomSteerDeltaDown=0,
    CustomSteerDeltaUpLC=0,
    CustomSteerDeltaDownLC=0,
  )
  advance_to_param_refresh(controller, cs, cc)
  assert controller.steerDeltaUp == org_up
  assert controller.steerDeltaDown == org_down
  assert controller.steerDeltaUpLC == org_up
  assert controller.steerDeltaDownLC == org_down
  assert controller.params.STEER_DELTA_UP == org_up
  assert controller.params.STEER_DELTA_DOWN == org_down
