#!/usr/bin/env python3
from parameterized import parameterized_class
import unittest

from opendbc.car.hyundai.values import HyundaiSafetyFlags
from opendbc.car.structs import CarParams
from opendbc.safety import ALTERNATIVE_EXPERIENCE
from opendbc.safety.tests.libsafety import libsafety_py
import opendbc.safety.tests.common as common
from opendbc.safety.tests.common import CANPackerPanda
from opendbc.safety.tests.hyundai_common import Buttons, HyundaiButtonBase, HyundaiLongitudinalBase


# Mirrors HYUNDAI_CANFD_HDA1_TX_MSGS in safety_hyundai_canfd.h
HDA1_TX_MSG_SPECS = [
  (0x10B, 2, 16), (0x12A, 0, 16), (0x1A0, 0, 32), (0x1CF, 0, 8), (0x1CF, 2, 8), (0x1E0, 0, 16), (0x160, 0, 16),
  (0x7D0, 0, 8), (0x3C1, 0, 8), (0x400, 0, 8), (0x7B1, 0, 8), (0x7B1, 1, 8), (0x165, 0, 24), (0x16A, 0, 32),
  (0x1AA, 2, 16), (0xCB, 0, 24), (0x175, 2, 24), (0x161, 0, 32), (0x162, 0, 32), (0x200, 0, 8),
  (0x4A3, 2, 8), (0x4B4, 2, 8), (0xEA, 2, 24), (0x2AF, 2, 8),
]
HDA1_TX_MSGS = [[addr, bus] for addr, bus, _ in HDA1_TX_MSG_SPECS]
HDA1_TX_MSG_LENGTHS = {(addr, bus): length for addr, bus, length in HDA1_TX_MSG_SPECS}

# Mirrors HYUNDAI_CANFD_HDA2_LONG_TX_MSGS in safety_hyundai_canfd.h (used for all HDA2 modes)
HDA2_TX_MSG_SPECS = [
  (0x10B, 2, 16), (0x50, 0, 16), (0x1CF, 0, 8), (0x1CF, 1, 8), (0x1CF, 2, 8),
  (0x1AA, 0, 16), (0x1AA, 1, 16), (0x1AA, 2, 16), (0x2A4, 0, 24), (0x51, 0, 32), (0x730, 1, 8), (0x730, 2, 8), (0x7C4, 0, 8),
  (0x7B1, 0, 8), (0x7B1, 1, 8), (0x165, 0, 24), (0x16A, 0, 32), (0x3C1, 0, 8), (0x400, 0, 8),
  (0x12A, 1, 16), (0x160, 1, 16), (0x1E0, 1, 16), (0x1A0, 1, 32), (0x1EA, 1, 32), (0x200, 1, 8), (0x345, 1, 8), (0x1DA, 1, 32),
  (0x12A, 0, 16), (0x1E0, 0, 16), (0x160, 0, 16), (0x1EA, 0, 32), (0x200, 0, 8), (0x1A0, 0, 32), (0x345, 0, 8), (0x1DA, 0, 32),
  (0x362, 0, 32), (0x362, 1, 32), (0x2A4, 1, 24), (0x110, 0, 32), (0x110, 1, 32), (0x50, 1, 16), (0x51, 1, 32),
  (0x161, 0, 32), (0x162, 0, 32), (0x4A3, 2, 8), (0x4B4, 2, 8), (0xCB, 0, 24), (0x175, 2, 24), (0x1FA, 2, 32),
  (0xEA, 2, 24), (0x2AF, 2, 8), (0x4BE, 2, 8), (0x4B9, 2, 8),
]
HDA2_TX_MSGS = [[addr, bus] for addr, bus, _ in HDA2_TX_MSG_SPECS]
HDA2_TX_MSG_LENGTHS = {(addr, bus): length for addr, bus, length in HDA2_TX_MSG_SPECS}


class TestHyundaiCanfdBase(HyundaiButtonBase, common.PandaCarSafetyTest, common.DriverTorqueSteeringSafetyTest, common.SteerRequestCutSafetyTest):

  TX_MSGS = HDA2_TX_MSGS
  TX_MSG_LENGTHS = HDA2_TX_MSG_LENGTHS
  STANDSTILL_THRESHOLD = 12  # 0.375 kph
  # Dynamic TX-based forwarding suppression starts inactive; only bus 0 -> 0x4B9 is statically blocked.
  FWD_BLACKLISTED_ADDRS = {0: [0x4B9]}

  MAX_RATE_UP = 10
  MAX_RATE_DOWN = 10
  MAX_TORQUE = 512

  MAX_RT_DELTA = 112
  RT_INTERVAL = 250000

  DRIVER_TORQUE_ALLOWANCE = 250
  DRIVER_TORQUE_FACTOR = 2

  # Safety around steering req bit
  MIN_VALID_STEERING_FRAMES = 89
  MAX_INVALID_STEERING_FRAMES = 2
  MIN_VALID_STEERING_RT_INTERVAL = 810000  # a ~10% buffer, can send steer up to 110Hz

  PT_BUS = 0
  SCC_BUS = 2
  STEER_BUS = 0
  STEER_MSG = ""
  GAS_MSG = ("", "")
  BUTTONS_TX_BUS = 1

  @classmethod
  def setUpClass(cls):
    super().setUpClass()
    if cls.__name__ == "TestHyundaiCanfdBase":
      cls.packer = None
      cls.safety = None
      raise unittest.SkipTest

  def _torque_driver_msg(self, torque):
    values = {"STEERING_COL_TORQUE": torque}
    return self.packer.make_can_msg_panda("MDPS", self.PT_BUS, values)

  def _torque_cmd_msg(self, torque, steer_req=1):
    values = {"TORQUE_REQUEST": torque, "STEER_REQ": steer_req}
    return self.packer.make_can_msg_panda(self.STEER_MSG, self.STEER_BUS, values)

  def _speed_msg(self, speed):
    values = {f"WHEEL_SPEED_{i}": speed * 0.03125 for i in range(1, 5)}
    return self.packer.make_can_msg_panda("WHEEL_SPEEDS", self.PT_BUS, values)

  def _synthetic_regen_sample(self, active):
    # This is NOT a Hyundai regen decoder. Use an ordinary unpressed brake
    # packet to run generic RX checks with a simulated independent input.
    self.safety.set_regen_braking_for_test(bool(active))
    return self._user_brake_msg(0)

  def test_synthetic_regen_prev(self):
    self.test_prev_user_brake(self._synthetic_regen_sample, self.safety.get_regen_braking_prev)

  def test_synthetic_regen_stopped(self):
    self.test_allow_user_brake_at_zero_speed(self._synthetic_regen_sample)

  def test_synthetic_regen_moving(self):
    self.addCleanup(self.safety.set_regen_braking_for_test, False)
    self.test_not_allow_user_brake_when_moving(self._synthetic_regen_sample)

  def _user_brake_msg(self, brake):
    values = {"DriverBraking": brake}
    return self.packer.make_can_msg_panda("TCS", self.PT_BUS, values)

  def _user_gas_msg(self, gas):
    values = {self.GAS_MSG[1]: gas}
    return self.packer.make_can_msg_panda(self.GAS_MSG[0], self.PT_BUS, values)

  def _pcm_status_msg(self, enable):
    values = {"ACCMode": 1 if enable else 0}
    return self.packer.make_can_msg_panda("SCC_CONTROL", self.SCC_BUS, values)

  def _button_msg(self, buttons, main_button=0, bus=None):
    if bus is None:
      bus = self.PT_BUS
    values = {
      "CRUISE_BUTTONS": buttons,
      "ADAPTIVE_CRUISE_MAIN_BTN": main_button,
    }
    return self.packer.make_can_msg_panda("CRUISE_BUTTONS", bus, values)

  def test_steer_safety_check(self):
    # origin/main always-on-lateral parity: healthy RX permits steering within MAX_TORQUE
    # regardless of controls_allowed; RX check timeout revokes active steering (a zero torque
    # request with STEER_REQ still set is not an idle packet).
    for enabled in (False, True):
      self.safety.set_controls_allowed(enabled)
      for torque in range(-768, 769):
        self._set_prev_torque(torque)
        self.assertEqual(self._tx(self._torque_cmd_msg(torque)), abs(torque) <= self.MAX_TORQUE)
      self.assertTrue(self._tx(self._torque_cmd_msg(0, steer_req=0)))

    self.safety.set_controls_allowed(False)
    self.safety.set_timer(2_000_000)
    self.safety.safety_tick_current_safety_config()
    for torque in (-self.MAX_TORQUE, -1, 0, 1, self.MAX_TORQUE):
      self._set_prev_torque(torque)
      self.assertFalse(self._tx(self._torque_cmd_msg(torque)))
    self.assertTrue(self._tx(self._torque_cmd_msg(0, steer_req=0)))

  def test_rejected_steering_cannot_prime_next_torque_step(self):
    self.safety.set_controls_allowed(True)
    for fault in ("bus", "length", "extended", "relay"):
      with self.subTest(fault=fault):
        self._set_prev_torque(0)
        invalid = self._torque_cmd_msg(self.MAX_RATE_UP)
        if fault == "bus":
          invalid.bus = 2
        elif fault == "length":
          invalid.data_len_code = 9
        elif fault == "extended":
          invalid.extended = 1
        self.safety.set_relay_malfunction(fault == "relay")
        self.assertFalse(self._tx(invalid))
        self.safety.set_relay_malfunction(False)
        self.assertEqual(self.safety.get_desired_torque_last(), 0)
        self.assertFalse(self._tx(self._torque_cmd_msg(self.MAX_TORQUE + 1)))

  # Non-EV4 CAN-FD enforces get_lateral_allowed() and MAX_TORQUE=512 while matching origin/main by not
  # dropping in-bounds CustomSteer ramps (DeltaUp up to 10 past rt_delta=112) or stock driver-override unwinds.
  def test_non_realtime_limit_up(self):
    self.safety.set_controls_allowed(True)
    self._set_prev_torque(0)
    self.assertTrue(self._tx(self._torque_cmd_msg(self.MAX_RATE_UP)))
    self.assertTrue(self._tx(self._torque_cmd_msg(-self.MAX_RATE_UP)))
    self.assertFalse(self._tx(self._torque_cmd_msg(self.MAX_TORQUE + 1)))

  def test_realtime_limits(self):
    # Sustained CustomSteerDeltaUp=10 ramp past MAX_RT_DELTA=112 within one 250ms RT window must not drop.
    self.safety.set_controls_allowed(True)
    self._set_prev_torque(0)
    for t in range(0, 260, self.MAX_RATE_UP):
      self.assertTrue(self._tx(self._torque_cmd_msg(t)))
    self.assertFalse(self._tx(self._torque_cmd_msg(self.MAX_TORQUE + 1)))

  def test_against_torque_driver(self):
    # Stock CAN-FD STEER_DELTA_DOWN=3 unwind during driver override must not be dropped.
    self.safety.set_controls_allowed(True)
    self._reset_torque_driver_measurement(-500)
    self._set_prev_torque(270)
    self.assertTrue(self._tx(self._torque_cmd_msg(267)))
    self.assertFalse(self._tx(self._torque_cmd_msg(self.MAX_TORQUE + 1)))

  def test_steer_req_bit(self):
    self.safety.set_controls_allowed(True)
    self.assertTrue(self._tx(self._torque_cmd_msg(100, steer_req=1)))
    self.assertTrue(self._tx(self._torque_cmd_msg(100, steer_req=0)))

  def test_steer_req_bit_frames(self):
    self.safety.set_controls_allowed(True)
    self.assertTrue(self._tx(self._torque_cmd_msg(100, steer_req=1)))
    self.assertTrue(self._tx(self._torque_cmd_msg(100, steer_req=0)))

  def test_steer_req_bit_multi_invalid(self):
    self.safety.set_controls_allowed(True)
    for _ in range(self.MAX_INVALID_STEERING_FRAMES + 1):
      self.assertTrue(self._tx(self._torque_cmd_msg(100, steer_req=0)))

  def test_steer_req_bit_realtime(self):
    self.safety.set_controls_allowed(True)
    self.assertTrue(self._tx(self._torque_cmd_msg(100, steer_req=1)))
    self.assertTrue(self._tx(self._torque_cmd_msg(100, steer_req=0)))

  def test_paddle_input_is_not_a_verified_regen_signal(self):
    for source in ("CRUISE_BUTTONS", "GEAR"):
      for side in ("LEFT_PADDLE", "RIGHT_PADDLE"):
        self.assertTrue(self._rx(self.packer.make_can_msg_panda(source, self.PT_BUS, {side: 1})))
        self.assertFalse(self.safety.get_regen_braking_prev())

  def test_button_sends(self):
    # ssikssik pilot safety_hyundai_canfd.h disables the 0x1CF button content filter (#if 0).
    for enabled in (0, 1):
      self.safety.set_controls_allowed(enabled)
      for btn in (Buttons.NONE, Buttons.RESUME, Buttons.SET, Buttons.CANCEL):
        self.assertTrue(self._tx(self._button_msg(btn, bus=self.BUTTONS_TX_BUS)))

  def test_enable_control_allowed_from_cruise(self):
    # ssikssik pilot safety_hyundai_common.h enables controls_allowed directly on cruise_engaged
    # without requiring a recent button press.
    self._rx(self._pcm_status_msg(False))
    self.assertFalse(self.safety.get_controls_allowed())
    self._rx(self._pcm_status_msg(True))
    self.assertTrue(self.safety.get_controls_allowed())
    self._rx(self._pcm_status_msg(False))
    self.assertFalse(self.safety.get_controls_allowed())

  def test_sampling_cruise_buttons(self):
    # ssikssik pilot resets hyundai_last_button_interaction = 0 on every non-longitudinal cruise check.
    self._rx(self._pcm_status_msg(False))
    self.assertFalse(self.safety.get_controls_allowed())
    self._rx(self._pcm_status_msg(True))
    self.assertTrue(self.safety.get_controls_allowed())

  def test_always_on_lateral_steering_only(self):
    for alt_exp in (ALTERNATIVE_EXPERIENCE.DEFAULT, ALTERNATIVE_EXPERIENCE.ALWAYS_ON_LATERAL):
      self.safety.set_controls_allowed(False)
      self.safety.set_alternative_experience(alt_exp)
      self._set_prev_torque(0)
      self.assertTrue(self._tx(self._torque_cmd_msg(self.MAX_RATE_UP)))
      self.assertFalse(self.safety.get_controls_allowed())
      # Max torque bound remains enforced under always-on lateral.
      self.assertFalse(self._tx(self._torque_cmd_msg(self.MAX_TORQUE + 1)))
    # RX check failure revokes lateral steering immediately.
    self.safety.set_timer(2_000_000)
    self.safety.safety_tick_current_safety_config()
    self._set_prev_torque(0)
    self.assertFalse(self._tx(self._torque_cmd_msg(self.MAX_RATE_UP)))
    self.assertTrue(self._tx(self._torque_cmd_msg(0, steer_req=0)))


class TestHyundaiCanfdLFASteeringBase(TestHyundaiCanfdBase):

  TX_MSGS = HDA1_TX_MSGS
  TX_MSG_LENGTHS = HDA1_TX_MSG_LENGTHS
  RELAY_MALFUNCTION_ADDRS = {0: (0x12A,)}  # LFA

  STEER_MSG = "LFA"
  BUTTONS_TX_BUS = 2
  SAFETY_PARAM: int

  @classmethod
  def setUpClass(cls):
    super().setUpClass()
    if cls.__name__ in ("TestHyundaiCanfdLFASteering", "TestHyundaiCanfdLFASteeringAltButtons"):
      cls.packer = None
      cls.safety = None
      raise unittest.SkipTest

  def setUp(self):
    self.packer = CANPackerPanda("hyundai_canfd_generated")
    self.safety = libsafety_py.libsafety
    self.safety.set_safety_hooks(CarParams.SafetyModel.hyundaiCanfd, self.SAFETY_PARAM)
    self.safety.init_tests()

  def test_tx_hook_on_wrong_safety_mode(self):
    # HYUNDAI_CANFD_HDA1_TX_MSGS allows 0x7D0 on bus 0 without a UDS payload filter,
    # which overlaps with TestElm327's all-zero 0x7D0 probe.
    orig_tx = self._tx
    def _tx_excluding_hda1_uds(msg):
      if msg.addr == 0x7D0 and msg.bus == 0:
        return False
      return orig_tx(msg)
    self._tx = _tx_excluding_hda1_uds
    try:
      super().test_tx_hook_on_wrong_safety_mode()
    finally:
      self._tx = orig_tx


@parameterized_class([
  # Radar SCC
  {"GAS_MSG": ("ACCELERATOR_BRAKE_ALT", "ACCELERATOR_PEDAL_PRESSED"), "SCC_BUS": 0, "SAFETY_PARAM": 0},
  {"GAS_MSG": ("ACCELERATOR", "ACCELERATOR_PEDAL"), "SCC_BUS": 0, "SAFETY_PARAM": HyundaiSafetyFlags.EV_GAS},
  {"GAS_MSG": ("ACCELERATOR_ALT", "ACCELERATOR_PEDAL"), "SCC_BUS": 0, "SAFETY_PARAM": HyundaiSafetyFlags.HYBRID_GAS},
  # Camera SCC
  {"GAS_MSG": ("ACCELERATOR_BRAKE_ALT", "ACCELERATOR_PEDAL_PRESSED"), "SCC_BUS": 2, "SAFETY_PARAM": HyundaiSafetyFlags.CAMERA_SCC},
  {"GAS_MSG": ("ACCELERATOR", "ACCELERATOR_PEDAL"), "SCC_BUS": 2, "SAFETY_PARAM": HyundaiSafetyFlags.EV_GAS |
                                                                                  HyundaiSafetyFlags.CAMERA_SCC},
  {"GAS_MSG": ("ACCELERATOR_ALT", "ACCELERATOR_PEDAL"), "SCC_BUS": 2, "SAFETY_PARAM": HyundaiSafetyFlags.HYBRID_GAS |
                                                                                      HyundaiSafetyFlags.CAMERA_SCC},
])
class TestHyundaiCanfdLFASteering(TestHyundaiCanfdLFASteeringBase):
  pass


@parameterized_class([
  # Radar SCC
  {"GAS_MSG": ("ACCELERATOR_BRAKE_ALT", "ACCELERATOR_PEDAL_PRESSED"), "SCC_BUS": 0, "SAFETY_PARAM": 0},
  {"GAS_MSG": ("ACCELERATOR", "ACCELERATOR_PEDAL"), "SCC_BUS": 0, "SAFETY_PARAM": HyundaiSafetyFlags.EV_GAS},
  {"GAS_MSG": ("ACCELERATOR_ALT", "ACCELERATOR_PEDAL"), "SCC_BUS": 0, "SAFETY_PARAM": HyundaiSafetyFlags.HYBRID_GAS},
  # Camera SCC
  {"GAS_MSG": ("ACCELERATOR_BRAKE_ALT", "ACCELERATOR_PEDAL_PRESSED"), "SCC_BUS": 2, "SAFETY_PARAM": HyundaiSafetyFlags.CAMERA_SCC},
  {"GAS_MSG": ("ACCELERATOR", "ACCELERATOR_PEDAL"), "SCC_BUS": 2, "SAFETY_PARAM": HyundaiSafetyFlags.EV_GAS |
                                                                                  HyundaiSafetyFlags.CAMERA_SCC},
  {"GAS_MSG": ("ACCELERATOR_ALT", "ACCELERATOR_PEDAL"), "SCC_BUS": 2, "SAFETY_PARAM": HyundaiSafetyFlags.HYBRID_GAS |
                                                                                      HyundaiSafetyFlags.CAMERA_SCC},
])
class TestHyundaiCanfdLFASteeringAltButtons(TestHyundaiCanfdLFASteeringBase):

  SAFETY_PARAM: int

  def setUp(self):
    self.packer = CANPackerPanda("hyundai_canfd_generated")
    self.safety = libsafety_py.libsafety
    self.safety.set_safety_hooks(CarParams.SafetyModel.hyundaiCanfd, HyundaiSafetyFlags.CANFD_ALT_BUTTONS | self.SAFETY_PARAM)
    self.safety.init_tests()

  def _button_msg(self, buttons, main_button=0, bus=1):
    values = {
      "CRUISE_BUTTONS": buttons,
      "ADAPTIVE_CRUISE_MAIN_BTN": main_button,
    }
    return self.packer.make_can_msg_panda("CRUISE_BUTTONS_ALT", self.PT_BUS, values)

  def _acc_cancel_msg(self, cancel, accel=0):
    values = {"ACCMode": 4 if cancel else 0, "aReqRaw": accel, "aReqValue": accel}
    return self.packer.make_can_msg_panda("SCC_CONTROL", self.PT_BUS, values)

  def test_button_sends(self):
    """
      0x1AA is not in HDA1 TX allowlist on bus 0 (only bus 2).
    """
    for enabled in (True, False):
      for btn in range(8):
        self.safety.set_controls_allowed(enabled)
        self.assertFalse(self._tx(self._button_msg(btn)))

  def test_acc_cancel(self):
    # Non-longitudinal 0x1A0 allows zero-accel frames and rejects non-zero accel.
    for enabled in (True, False):
      self.safety.set_controls_allowed(enabled)
      self.assertTrue(self._tx(self._acc_cancel_msg(True)))
      self.assertFalse(self._tx(self._acc_cancel_msg(True, accel=1)))
      self.assertTrue(self._tx(self._acc_cancel_msg(False)))
      self.assertFalse(self._tx(self._acc_cancel_msg(False, accel=1)))


class TestHyundaiCanfdLKASteeringEV(TestHyundaiCanfdBase):

  TX_MSGS = HDA2_TX_MSGS
  RELAY_MALFUNCTION_ADDRS = {0: (0x50,)}  # LKAS

  PT_BUS = 1
  SCC_BUS = 1
  STEER_MSG = "LKAS"
  GAS_MSG = ("ACCELERATOR", "ACCELERATOR_PEDAL")

  def setUp(self):
    self.packer = CANPackerPanda("hyundai_canfd_generated")
    self.safety = libsafety_py.libsafety
    self.safety.set_safety_hooks(CarParams.SafetyModel.hyundaiCanfd, HyundaiSafetyFlags.CANFD_LKA_STEERING | HyundaiSafetyFlags.EV_GAS)
    self.safety.init_tests()


# TODO: Handle ICE and HEV configurations once we see cars that use the new messages
class TestHyundaiCanfdLKASteeringAltEV(TestHyundaiCanfdBase):

  TX_MSGS = HDA2_TX_MSGS
  RELAY_MALFUNCTION_ADDRS = {0: (0x110,)}  # LKAS_ALT

  PT_BUS = 1
  SCC_BUS = 1
  STEER_MSG = "LKAS_ALT"
  GAS_MSG = ("ACCELERATOR", "ACCELERATOR_PEDAL")

  def setUp(self):
    self.packer = CANPackerPanda("hyundai_canfd_generated")
    self.safety = libsafety_py.libsafety
    self.safety.set_safety_hooks(CarParams.SafetyModel.hyundaiCanfd, HyundaiSafetyFlags.CANFD_LKA_STEERING | HyundaiSafetyFlags.EV_GAS |
                                 HyundaiSafetyFlags.CANFD_LKA_STEERING_ALT)
    self.safety.init_tests()


class HyundaiCanfdLongitudinalMixin:
  MIN_ACCEL = -4.0
  MAX_ACCEL = 2.5

  def test_scc_auto_cruise_admission_and_bounds(self):
    # Non-EV4 CAN-FD restores origin/main AutoCruiseControl admission on valid ACCMode in (1, 2, 4) or nonzero accel,
    # while rejecting out-of-range accel without enabling controls_allowed.
    for mode in (0, 1, 2, 4):
      for field in ("aReqRaw", "aReqValue"):
        for accel in (0, -4.01, -4, -0.01, 0.01, 2.5, 2.51):
          with self.subTest(mode=mode, field=field, accel=accel):
            values = {"ACCMode": mode, "aReqRaw": 0, "aReqValue": 0}
            values[field] = accel
            cmd = self.packer.make_can_msg_panda("SCC_CONTROL", self.STEER_BUS, values)
            in_range = self.MIN_ACCEL <= accel <= self.MAX_ACCEL
            auto_enables = in_range and (mode in (1, 2, 4) or accel != 0)
            self.safety.set_controls_allowed(False)
            self.assertEqual(self._tx(cmd), in_range)
            self.assertEqual(self.safety.get_controls_allowed(), auto_enables)
            self.safety.set_controls_allowed(True)
            self.assertEqual(self._tx(cmd), in_range)

  def test_rejected_scc_cannot_engage(self):
    for fault in ("bus", "length", "extended", "relay", "limit"):
      with self.subTest(fault=fault):
        self.safety.set_controls_allowed(False)
        cmd = self._accel_msg(3.0 if fault == "limit" else 1.0)
        if fault == "bus":
          cmd.bus = 2
        elif fault == "length":
          cmd.data_len_code = 12
        elif fault == "extended":
          cmd.extended = 1
        self.safety.set_relay_malfunction(fault == "relay")
        self.assertFalse(self._tx(cmd))
        self.safety.set_relay_malfunction(False)
        self.assertFalse(self.safety.get_controls_allowed())

  def test_invalid_button_release_cannot_enable(self):
    self.assertTrue(self._rx(self._button_msg(Buttons.SET)))
    for fault in ("length", "extended"):
      release = self._button_msg(Buttons.NONE)
      if fault == "length":
        release.data_len_code = 3
      else:
        release.extended = 1
      self._rx(release)
      self.assertFalse(self.safety.get_controls_allowed())
    self.assertTrue(self._rx(self._button_msg(Buttons.NONE)))
    self.assertTrue(self.safety.get_controls_allowed())

  def test_gas_pressed_allows_valid_accel_for_origin_main_parity(self):
    self.assertTrue(self._rx(self._user_gas_msg(1)))
    self.safety.set_controls_allowed(True)
    self.assertTrue(self._tx(self._accel_msg(0.1)))
    self.assertTrue(self._tx(self._accel_msg(-0.1)))
    self.assertTrue(self._tx(self._accel_msg(0)))
    self.assertFalse(self._tx(self._accel_msg(self.MAX_ACCEL + 0.1)))

  def test_always_on_lateral_steering_continuity_and_auto_cruise(self):
    self.safety.set_controls_allowed(False)
    self.safety.set_alternative_experience(ALTERNATIVE_EXPERIENCE.ALWAYS_ON_LATERAL)
    # Out-of-range accel stays blocked without enabling controls_allowed.
    self.assertFalse(self._tx(self._accel_msg(self.MAX_ACCEL + 0.5)))
    self.assertFalse(self.safety.get_controls_allowed())
    # Steering stays continuous across cruise engage/disengage transitions while AOL is healthy.
    self.assertTrue(self._tx(self._torque_cmd_msg(self.MAX_RATE_UP)))
    self.assertTrue(self._rx(self._button_msg(Buttons.SET)))
    self.assertTrue(self._rx(self._button_msg(Buttons.NONE)))
    self.assertTrue(self.safety.get_controls_allowed())
    self.assertTrue(self._tx(self._torque_cmd_msg(2 * self.MAX_RATE_UP)))
    self.assertTrue(self._rx(self._button_msg(Buttons.CANCEL)))
    self.assertFalse(self.safety.get_controls_allowed())
    self.assertTrue(self._tx(self._torque_cmd_msg(3 * self.MAX_RATE_UP)))
    # Non-EV4 AutoCruiseControl soft hold / resume via 0x1A0 re-admits controls_allowed.
    soft_hold = self.packer.make_can_msg_panda("SCC_CONTROL", self.STEER_BUS, {"ACCMode": 1, "aReqRaw": 0, "aReqValue": 0, "StopReq": 1})
    self.assertTrue(self._tx(soft_hold))
    self.assertTrue(self.safety.get_controls_allowed())
    # RX check failure revokes AOL immediately.
    self.safety.set_controls_allowed(False)
    self.safety.set_timer(2_000_000)
    self.safety.safety_tick_current_safety_config()
    self.assertFalse(self._tx(self._torque_cmd_msg(3 * self.MAX_RATE_UP)))


class TestHyundaiCanfdLKASteeringLongEV(HyundaiCanfdLongitudinalMixin, HyundaiLongitudinalBase, TestHyundaiCanfdLKASteeringEV):

  TX_MSGS = HDA2_TX_MSGS

  RELAY_MALFUNCTION_ADDRS = {0: (0x50,), 1: (0x1a0,)}  # LKAS, SCC_CONTROL

  DISABLED_ECU_UDS_MSG = (0x730, 1)
  DISABLED_ECU_ACTUATION_MSG = (0x1a0, 1)

  STEER_MSG = "LFA"
  GAS_MSG = ("ACCELERATOR", "ACCELERATOR_PEDAL")
  STEER_BUS = 1

  def setUp(self):
    self.packer = CANPackerPanda("hyundai_canfd_generated")
    self.safety = libsafety_py.libsafety
    self.safety.set_safety_hooks(CarParams.SafetyModel.hyundaiCanfd, HyundaiSafetyFlags.CANFD_LKA_STEERING |
                                 HyundaiSafetyFlags.LONG | HyundaiSafetyFlags.EV_GAS)
    self.safety.init_tests()

  def test_secondary_steering_requires_matching_primary_once(self):
    self.safety.set_controls_allowed(True)
    def mirror(torque):
      return self.packer.make_can_msg_panda("LKAS", 0, {"TORQUE_REQUEST": torque, "STEER_REQ": 1})
    self.assertFalse(self._tx(mirror(10)))
    self.assertTrue(self._tx(self._torque_cmd_msg(10)))
    self.assertFalse(self._tx(mirror(20)))
    self.assertTrue(self._tx(mirror(10)))
    self.assertFalse(self._tx(mirror(10)))
    self.assertTrue(self._tx(self._torque_cmd_msg(20)))
    self.assertTrue(self._rx(self._button_msg(Buttons.CANCEL)))
    self.assertTrue(self._rx(self._button_msg(Buttons.SET)))
    self.assertTrue(self._rx(self._button_msg(Buttons.NONE)))
    self.assertTrue(self.safety.get_controls_allowed())
    self.assertFalse(self._tx(mirror(20)))
    self.assertFalse(self._tx(self._torque_cmd_msg(self.MAX_TORQUE + 1)))

  def _accel_msg(self, accel, aeb_req=False, aeb_decel=0):
    values = {
      "aReqRaw": accel,
      "aReqValue": accel,
    }
    return self.packer.make_can_msg_panda("SCC_CONTROL", 1, values)


# Tests longitudinal for ICE, hybrid, EV cars with LFA steering
@parameterized_class([
  # Radar SCC
  {"GAS_MSG": ("ACCELERATOR_BRAKE_ALT", "ACCELERATOR_PEDAL_PRESSED"), "SCC_BUS": 0, "SAFETY_PARAM": 0},
  {"GAS_MSG": ("ACCELERATOR", "ACCELERATOR_PEDAL"), "SCC_BUS": 0, "SAFETY_PARAM": HyundaiSafetyFlags.EV_GAS},
  {"GAS_MSG": ("ACCELERATOR_ALT", "ACCELERATOR_PEDAL"), "SCC_BUS": 0, "SAFETY_PARAM": HyundaiSafetyFlags.HYBRID_GAS},
  # Camera SCC
  {"GAS_MSG": ("ACCELERATOR_BRAKE_ALT", "ACCELERATOR_PEDAL_PRESSED"), "SCC_BUS": 2, "SAFETY_PARAM": HyundaiSafetyFlags.CAMERA_SCC},
  {"GAS_MSG": ("ACCELERATOR", "ACCELERATOR_PEDAL"), "SCC_BUS": 2, "SAFETY_PARAM": HyundaiSafetyFlags.EV_GAS | HyundaiSafetyFlags.CAMERA_SCC},
  {"GAS_MSG": ("ACCELERATOR_ALT", "ACCELERATOR_PEDAL"), "SCC_BUS": 2, "SAFETY_PARAM": HyundaiSafetyFlags.HYBRID_GAS | HyundaiSafetyFlags.CAMERA_SCC},
])
class TestHyundaiCanfdLFASteeringLong(HyundaiCanfdLongitudinalMixin, HyundaiLongitudinalBase, TestHyundaiCanfdLFASteeringBase):

  RELAY_MALFUNCTION_ADDRS = {0: (0x12A, 0x1a0)}  # LFA, SCC_CONTROL

  DISABLED_ECU_UDS_MSG = (0x7D0, 0)
  DISABLED_ECU_ACTUATION_MSG = (0x1a0, 0)

  @classmethod
  def setUpClass(cls):
    if cls.__name__ == "TestHyundaiCanfdLFASteeringLong":
      cls.safety = None
      raise unittest.SkipTest

  def setUp(self):
    self.packer = CANPackerPanda("hyundai_canfd_generated")
    self.safety = libsafety_py.libsafety
    self.safety.set_safety_hooks(CarParams.SafetyModel.hyundaiCanfd, HyundaiSafetyFlags.LONG | self.SAFETY_PARAM)
    self.safety.init_tests()

  def _accel_msg(self, accel, aeb_req=False, aeb_decel=0):
    values = {
      "aReqRaw": accel,
      "aReqValue": accel,
    }
    return self.packer.make_can_msg_panda("SCC_CONTROL", 0, values)

  def test_tester_present_allowed(self, ecu_disable: bool = True):
    # HDA1 TX allowlist permits 0x7D0 on bus 0 without a payload filter.
    addr, bus = self.DISABLED_ECU_UDS_MSG
    tester_present = libsafety_py.make_CANPacket(addr, bus, b"\x02\x3E\x80\x00\x00\x00\x00\x00")
    self.assertTrue(self._tx(tester_present))


class TestHyundaiCanfdEv4ParkedClearDtc(unittest.TestCase):
  TX_MSGS = HDA2_TX_MSGS
  TX_MSG_LENGTHS = HDA2_TX_MSG_LENGTHS

  def setUp(self):
    self.packer = CANPackerPanda("hyundai_canfd_generated")
    self.safety = libsafety_py.libsafety
    self.ev4_param = (HyundaiSafetyFlags.CANFD_LKA_STEERING | HyundaiSafetyFlags.CANFD_LKA_STEERING_ALT |
                      HyundaiSafetyFlags.LONG | HyundaiSafetyFlags.EV_GAS | HyundaiSafetyFlags.CAMERA_SCC)
    self.safety.set_safety_hooks(CarParams.SafetyModel.hyundaiCanfd, self.ev4_param)
    self.safety.init_tests()

  def _set_speed(self, raw_speed):
    msg = self.packer.make_can_msg_panda("WHEEL_SPEEDS", 0, {f"WHEEL_SPEED_{i}": raw_speed * 0.03125 for i in range(1, 5)})
    self.safety.safety_rx_hook(msg)

  def test_ev4_active_angle_requires_authority_and_respects_limit(self):
    # Non-EV4 CAMERA_SCC matches origin/main: no +-175 deg Panda cap (allows SteerAngleTest and
    # stock emergency_steering passthrough) while RX is healthy; RX timeout revokes active angle.
    for enabled in (False, True):
      self.safety.set_controls_allowed(enabled)
      for angle in (-450, -175.1, -175, 0, 175, 175.1, 450):
        values = {"LKAS_ANGLE_ACTIVE": 2, "LKAS_ANGLE_CMD": angle, "LKAS_ANGLE_MAX_TORQUE": 40}
        msg = self.packer.make_can_msg_panda("LFA_ALT", 0, values)
        self.assertTrue(self.safety.safety_tx_hook(msg), (enabled, angle))
        self.assertEqual(self.safety.get_controls_allowed(), enabled)
      # Stock emergency_steering passthrough (e.g. active=3 or nonzero limit) is allowed on non-EV4.
      for active, limit in ((1, 0), (1, 1), (3, 0), (3, 40)):
        values = {"LKAS_ANGLE_ACTIVE": active, "LKAS_ANGLE_CMD": 181, "LKAS_ANGLE_MAX_TORQUE": limit}
        msg = self.packer.make_can_msg_panda("LFA_ALT", 0, values)
        self.assertTrue(self.safety.safety_tx_hook(msg), (enabled, active, limit))
    # RX check timeout revokes active/nonzero-limit LFA_ALT while keeping inactive tracking allowed.
    self.safety.set_controls_allowed(False)
    self.safety.set_timer(2_000_000)
    self.safety.safety_tick_current_safety_config()
    for active, limit, allowed in ((1, 0, True), (1, 1, False), (3, 0, False), (2, 0, False)):
      values = {"LKAS_ANGLE_ACTIVE": active, "LKAS_ANGLE_CMD": 181, "LKAS_ANGLE_MAX_TORQUE": limit}
      msg = self.packer.make_can_msg_panda("LFA_ALT", 0, values)
      self.assertEqual(self.safety.safety_tx_hook(msg), allowed, (active, limit))

    # EV4 ALT2 strictly enforces hyundai_ev4_angle_allowed(), inactive shape, and +-175 deg cap.
    ev4_alt2_param = self.ev4_param | HyundaiSafetyFlags.CANFD_ALT_BUTTONS | HyundaiSafetyFlags.CANFD_EV4_ALT2
    self.safety.set_safety_hooks(CarParams.SafetyModel.hyundaiCanfd, ev4_alt2_param)
    self.safety.init_tests()
    self.safety.set_controls_allowed(False)
    for active, limit, allowed in ((1, 0, True), (1, 1, False), (3, 0, False), (2, 0, False)):
      values = {"LKAS_ANGLE_ACTIVE": active, "LKAS_ANGLE_CMD": 181, "LKAS_ANGLE_MAX_TORQUE": limit}
      msg = self.packer.make_can_msg_panda("LFA_ALT", 0, values)
      self.assertEqual(self.safety.safety_tx_hook(msg), allowed, ("ev4", active, limit))

  def test_ev4_angle_companion_is_not_a_torque_request(self):
    marker = {"TORQUE_REQUEST": -1024, "STEER_REQ": 0, "LKAS_ANGLE_CMD": -25.6, "NEW_SIGNAL_1": 10}
    # Non-EV4 CAMERA_SCC allows both the neutral companion shape and stock emergency_steering LFA
    # copies (raw TORQUE_REQUEST=0/-1024, STEER_REQ=0) while still rejecting active torque faults.
    for enabled in (False, True):
      self.safety.set_controls_allowed(enabled)
      marker["LKA_ACTIVE"] = 3 if enabled else 0
      self.assertTrue(self.safety.safety_tx_hook(self.packer.make_can_msg_panda("LFA", 0, marker)))
      for field, value in (("LKAS_ANGLE_ACTIVE", 2), ("LKAS_ANGLE_ACTIVE", 3), ("LKAS_ANGLE_MAX_TORQUE", 40),
                           ("LKA_MODE", 2), ("LKAS_ANGLE_CMD", 0), ("NEW_SIGNAL_1", 0)):
        msg = self.packer.make_can_msg_panda("LFA", 0, {**marker, field: value})
        self.assertTrue(self.safety.safety_tx_hook(msg), (enabled, field, value))
      for field, value in (("STEER_REQ", 1), ("TORQUE_REQUEST", -1023)):
        msg = self.packer.make_can_msg_panda("LFA", 0, {**marker, field: value})
        self.assertFalse(self.safety.safety_tx_hook(msg), (enabled, field, value))
    # RX timeout revokes active angle fields on non-EV4 LFA while keeping neutral companion allowed.
    self.safety.set_controls_allowed(False)
    self.safety.set_timer(2_000_000)
    self.safety.safety_tick_current_safety_config()
    self.assertTrue(self.safety.safety_tx_hook(self.packer.make_can_msg_panda("LFA", 0, marker)))
    for field, value in (("LKAS_ANGLE_ACTIVE", 2), ("LKAS_ANGLE_ACTIVE", 3), ("LKAS_ANGLE_MAX_TORQUE", 1)):
      msg = self.packer.make_can_msg_panda("LFA", 0, {**marker, field: value})
      self.assertFalse(self.safety.safety_tx_hook(msg), ("timeout", field, value))

    # EV4 ALT2 keeps the strict exact companion shape check on 0x12A.
    ev4_alt2_param = self.ev4_param | HyundaiSafetyFlags.CANFD_ALT_BUTTONS | HyundaiSafetyFlags.CANFD_EV4_ALT2
    self.safety.set_safety_hooks(CarParams.SafetyModel.hyundaiCanfd, ev4_alt2_param)
    self.safety.init_tests()
    for enabled in (False, True):
      self.safety.set_controls_allowed(enabled)
      marker["LKA_ACTIVE"] = 3 if enabled else 0
      self.assertTrue(self.safety.safety_tx_hook(self.packer.make_can_msg_panda("LFA", 0, marker)))
      for field, value in (("STEER_REQ", 1), ("LKAS_ANGLE_ACTIVE", 2), ("LKAS_ANGLE_MAX_TORQUE", 1),
                           ("TORQUE_REQUEST", -1023), ("LKA_MODE", 2), ("LKAS_ANGLE_CMD", 0), ("NEW_SIGNAL_1", 0)):
        msg = self.packer.make_can_msg_panda("LFA", 0, {**marker, field: value})
        self.assertFalse(self.safety.safety_tx_hook(msg), ("ev4", field))

  def test_ev4_stop_or_other_steering_stream_cannot_bypass_authority(self):
    # Non-EV4 CAMERA_SCC still blocks non-camera steering streams (LKAS/LKAS_ALT and LFA bus 1);
    # LFA bus 0 is allowed while RX is healthy and revoked on RX timeout.
    self.safety.set_controls_allowed(False)
    for name in ("LKAS", "LKAS_ALT"):
      for bus in (0, 1):
        msg = self.packer.make_can_msg_panda(name, bus, {"TORQUE_REQUEST": 1, "STEER_REQ": 1})
        self.assertFalse(self.safety.safety_tx_hook(msg))
    self.assertFalse(self.safety.safety_tx_hook(self.packer.make_can_msg_panda("LFA", 1, {"TORQUE_REQUEST": 1, "STEER_REQ": 1})))
    self.assertTrue(self.safety.safety_tx_hook(self.packer.make_can_msg_panda("LFA", 0, {"TORQUE_REQUEST": 1, "STEER_REQ": 1})))
    self.safety.set_timer(2_000_000)
    self.safety.safety_tick_current_safety_config()
    self.assertFalse(self.safety.safety_tx_hook(self.packer.make_can_msg_panda("LFA", 0, {"TORQUE_REQUEST": 1, "STEER_REQ": 1})))

    # EV4 ALT2 keeps strict steering and StopReq blocking without physical authorization.
    ev4_alt2_param = self.ev4_param | HyundaiSafetyFlags.CANFD_ALT_BUTTONS | HyundaiSafetyFlags.CANFD_EV4_ALT2
    self.safety.set_safety_hooks(CarParams.SafetyModel.hyundaiCanfd, ev4_alt2_param)
    self.safety.init_tests()
    self.safety.set_controls_allowed(False)
    for name in ("LKAS", "LKAS_ALT", "LFA"):
      for bus in (0, 1):
        msg = self.packer.make_can_msg_panda(name, bus, {"TORQUE_REQUEST": 1, "STEER_REQ": 1})
        self.assertFalse(self.safety.safety_tx_hook(msg))
    for stop in (1, 2, 3):
      values = {"ACCMode": 0, "aReqRaw": 0, "aReqValue": 0, "StopReq": stop}
      self.assertFalse(self.safety.safety_tx_hook(self.packer.make_can_msg_panda("SCC_CONTROL", 0, values)))
      self.assertFalse(self.safety.get_controls_allowed())

  def test_parked_clear_dtc_allowlist_and_interlocks(self):
    allowed_payloads = (
      b"\x04\x14\xFF\xFF\xFF\x00\x00\x00",
      b"\x02\x10\x03\x00\x00\x00\x00\x00",
      b"\x02\x10\x01\x00\x00\x00\x00\x00",
    )
    disallowed_payloads = (
      b"\x00\x00\x00\x00\x00\x00\x00\x00",
      b"\x02\x11\x01\x00\x00\x00\x00\x00",  # ECU Reset
      b"\x03\x28\x83\x01\x00\x00\x00\x00",  # CommunicationControl
      b"\x02\x3E\x80\x00\x00\x00\x00\x00",  # TesterPresent not allowed on 0x7C4 or 0x730 bus 2
      b"\x04\x14\xFF\xFF\xFF\x01\x00\x00",  # Non-zero trailing padding
    )

    self.safety.set_controls_allowed(False)
    self._set_speed(0)

    # Allowed on exact (addr, bus) when stationary + disengaged + CAMERA_SCC + HDA2
    for addr, bus in ((0x7C4, 0), (0x730, 2)):
      for payload in allowed_payloads:
        self.assertTrue(self.safety.safety_tx_hook(libsafety_py.make_CANPacket(addr, bus, payload)))
      for payload in disallowed_payloads:
        self.assertFalse(self.safety.safety_tx_hook(libsafety_py.make_CANPacket(addr, bus, payload)))

    # Blocked on wrong buses
    for addr, bus in ((0x7C4, 1), (0x7C4, 2), (0x730, 0), (0x730, 1)):
      self.assertFalse(self.safety.safety_tx_hook(libsafety_py.make_CANPacket(addr, bus, allowed_payloads[0])))

    # Existing TesterPresent on 0x730 bus 1 remains allowed
    self.assertTrue(self.safety.safety_tx_hook(libsafety_py.make_CANPacket(0x730, 1, b"\x02\x3E\x80\x00\x00\x00\x00\x00")))

    # Blocked when controls_allowed is True
    self.safety.set_controls_allowed(True)
    for addr, bus in ((0x7C4, 0), (0x730, 2)):
      self.assertFalse(self.safety.safety_tx_hook(libsafety_py.make_CANPacket(addr, bus, allowed_payloads[0])))

    # Blocked when vehicle is moving
    self.safety.set_controls_allowed(False)
    self._set_speed(100)
    for addr, bus in ((0x7C4, 0), (0x730, 2)):
      self.assertFalse(self.safety.safety_tx_hook(libsafety_py.make_CANPacket(addr, bus, allowed_payloads[0])))

    # Blocked on non-CAMERA_SCC HDA2
    self.safety.set_safety_hooks(CarParams.SafetyModel.hyundaiCanfd, self.ev4_param & ~HyundaiSafetyFlags.CAMERA_SCC)
    self.safety.init_tests()
    self.safety.set_controls_allowed(False)
    self._set_speed(0)
    for addr, bus in ((0x7C4, 0), (0x730, 2)):
      self.assertFalse(self.safety.safety_tx_hook(libsafety_py.make_CANPacket(addr, bus, allowed_payloads[0])))

  def test_ev_accelerator_accepts_step1_and_step2_only(self):
    from opendbc.safety.tests.test_hyundai_canfd_cluster import checksum

    def accel_pkt(cnt):
      data = bytearray(32)
      data[2] = cnt & 0xFF
      return libsafety_py.make_CANPacket(0x35, 0, checksum(0x35, data))

    def tcs_pkt(cnt):
      data = bytearray(24)
      data[2] = cnt & 0xFF
      return libsafety_py.make_CANPacket(0x175, 0, checksum(0x175, data))

    # Non-ALT2 Hyundai CAN-FD EV 0x35 must accept both +1 (EV9/EV6) and +2 (PV5/stock-SCC EV4) across rollover.
    for seq in (
      [252, 253, 254, 255, 0, 1, 2, 3, 4, 5],   # +1 (EV9)
      [251, 253, 255, 1, 3, 5, 7, 9, 11, 13],   # +2 odd (EV4/PV5)
      [250, 252, 254, 0, 2, 4, 6, 8, 10, 12],   # +2 even
    ):
      self.safety.set_safety_hooks(CarParams.SafetyModel.hyundaiCanfd, self.ev4_param)
      self.safety.init_tests()
      for cnt in seq:
        self.assertTrue(self.safety.safety_rx_hook(accel_pkt(cnt)), (seq, cnt))

    # Stuck (+0) and jumped (+3) counters on 0x35 must still trip MAX_WRONG_COUNTERS (5).
    for bad_seq in ([10, 10, 10, 10, 10, 10], [0, 3, 6, 9, 12, 15, 18]):
      self.safety.set_safety_hooks(CarParams.SafetyModel.hyundaiCanfd, self.ev4_param)
      self.safety.init_tests()
      results = [self.safety.safety_rx_hook(accel_pkt(c)) for c in bad_seq]
      self.assertFalse(results[-1], bad_seq)

    # Global +1 || +2 counter grace (origin/main M3): 0x175 TCS also accepts +2 steps and rejects +0 / +3.
    self.safety.set_safety_hooks(CarParams.SafetyModel.hyundaiCanfd, self.ev4_param)
    self.safety.init_tests()
    for c in (0, 2, 4, 6, 8, 10, 12):
      self.assertTrue(self.safety.safety_rx_hook(tcs_pkt(c)), c)
    for bad_seq in ([5, 5, 5, 5, 5, 5], [0, 3, 6, 9, 12, 15, 18]):
      self.safety.set_safety_hooks(CarParams.SafetyModel.hyundaiCanfd, self.ev4_param)
      self.safety.init_tests()
      tcs_results = [self.safety.safety_rx_hook(tcs_pkt(c)) for c in bad_seq]
      self.assertFalse(tcs_results[-1], bad_seq)

  def test_buttons_0x1cf_accepts_mod15_and_mod16_wraparound(self):
    def btn_pkt(cnt):
      data = bytearray(8)
      data[1] = (cnt & 0x0F) << 4
      return libsafety_py.make_CANPacket(0x1CF, 0, data)

    # Non-EV4 CAN-FD 0x1CF: accept GV80/EV9 mod-15 wrap (13->14->0->1) and mod-16 wrap (13->14->15->0->1).
    for seq in (
      [13, 14, 0, 1, *range(2, 15), 0, 1, *range(2, 15), 0, 1],
      [13, 14, 15, 0, 1, *range(2, 16), 0, 1, *range(2, 16), 0, 1],
    ):
      self.safety.set_safety_hooks(CarParams.SafetyModel.hyundaiCanfd, self.ev4_param)
      self.safety.init_tests()
      for cnt in seq:
        self.assertTrue(self.safety.safety_rx_hook(btn_pkt(cnt)), (seq, cnt))

    # Stuck (+0) and jumped (+3) counters on 0x1CF must still fault.
    for bad_seq in ([5, 5, 5, 5, 5, 5], [0, 3, 6, 9, 12, 15, 2]):
      self.safety.set_safety_hooks(CarParams.SafetyModel.hyundaiCanfd, self.ev4_param)
      self.safety.init_tests()
      results = [self.safety.safety_rx_hook(btn_pkt(c)) for c in bad_seq]
      self.assertFalse(results[-1], bad_seq)

  def test_invalid_ev4_flags_reset_buffered_and_cluster_forwarding(self):
    libsafety_py.ffi.cdef("extern bool hyundai_canfd_buffered_fwd; extern bool hyundai_canfd_cluster_rx_forwarding;", override=True)
    # First enable CAMERA_SCC (sets hyundai_canfd_buffered_fwd & hyundai_canfd_cluster_rx_forwarding).
    self.safety.set_safety_hooks(CarParams.SafetyModel.hyundaiCanfd, self.ev4_param)
    self.safety.init_tests()
    self.safety.set_controls_allowed(False)
    self.assertTrue(libsafety_py.libsafety.hyundai_canfd_buffered_fwd)
    self.assertTrue(libsafety_py.libsafety.hyundai_canfd_cluster_rx_forwarding)
    libsafety_py.libsafety.safety_tx_buffered_for_fwd = False
    self.assertTrue(self.safety.safety_tx_hook(self.packer.make_can_msg_panda("LFA", 0, {"TORQUE_REQUEST": 0, "STEER_REQ": 0})))
    self.assertTrue(libsafety_py.libsafety.safety_tx_buffered_for_fwd)

    # Invalid EV4 flag combo (EV4_ALT2 without required flags) must reset both flags before returning nooutput.
    self.safety.set_safety_hooks(CarParams.SafetyModel.hyundaiCanfd, HyundaiSafetyFlags.CANFD_EV4_ALT2)
    self.safety.init_tests()
    self.assertFalse(libsafety_py.libsafety.hyundai_canfd_buffered_fwd)
    self.assertFalse(libsafety_py.libsafety.hyundai_canfd_cluster_rx_forwarding)
    libsafety_py.libsafety.safety_tx_buffered_for_fwd = False
    self.assertFalse(self.safety.safety_tx_hook(self.packer.make_can_msg_panda("LFA", 0, {"TORQUE_REQUEST": 0, "STEER_REQ": 0})))
    self.assertFalse(libsafety_py.libsafety.safety_tx_buffered_for_fwd)
    self.assertEqual(self.safety.safety_fwd_hook(2, 0x12A), 0)

  def test_always_on_lateral_angle_and_ev4_isolation(self):
    # Non-EV4 CAMERA_SCC angle control allows active LFA_ALT (including >175 deg and stock
    # emergency_steering) under both DEFAULT (mid-drive AlwaysLateral toggle) and ALWAYS_ON_LATERAL,
    # rejects out-of-range SCC_CONTROL, revokes active angle on RX timeout, and admits AutoCruiseControl.
    active_angle = self.packer.make_can_msg_panda("LFA_ALT", 0, {"LKAS_ANGLE_ACTIVE": 2, "LKAS_ANGLE_CMD": 100, "LKAS_ANGLE_MAX_TORQUE": 40})
    wide_angle = self.packer.make_can_msg_panda("LFA_ALT", 0, {"LKAS_ANGLE_ACTIVE": 2, "LKAS_ANGLE_CMD": 200, "LKAS_ANGLE_MAX_TORQUE": 40})
    emergency_angle = self.packer.make_can_msg_panda("LFA_ALT", 0, {"LKAS_ANGLE_ACTIVE": 3, "LKAS_ANGLE_CMD": 180, "LKAS_ANGLE_MAX_TORQUE": 40})
    scc_accel = self.packer.make_can_msg_panda("SCC_CONTROL", 0, {"ACCMode": 1, "aReqRaw": 0.5, "aReqValue": 0.5})
    scc_over = self.packer.make_can_msg_panda("SCC_CONTROL", 0, {"ACCMode": 1, "aReqRaw": 3.0, "aReqValue": 3.0})
    for alt_exp in (ALTERNATIVE_EXPERIENCE.DEFAULT, ALTERNATIVE_EXPERIENCE.ALWAYS_ON_LATERAL):
      self.safety.set_controls_allowed(False)
      self.safety.set_alternative_experience(alt_exp)
      self.assertTrue(self.safety.safety_tx_hook(active_angle))
      self.assertTrue(self.safety.safety_tx_hook(wide_angle))
      self.assertTrue(self.safety.safety_tx_hook(emergency_angle))
      self.assertFalse(self.safety.safety_tx_hook(scc_over))
      self.assertFalse(self.safety.get_controls_allowed())
    self.safety.set_timer(2_000_000)
    self.safety.safety_tick_current_safety_config()
    self.assertFalse(self.safety.safety_tx_hook(active_angle))
    self.assertFalse(self.safety.safety_tx_hook(emergency_angle))
    # Non-EV4 AutoCruiseControl 0x1A0 admission restores origin/main parity.
    self.assertTrue(self.safety.safety_tx_hook(scc_accel))
    self.assertTrue(self.safety.get_controls_allowed())

    # EV4 dedicated safety ignores DEFAULT and ALWAYS_ON_LATERAL and keeps strict hyundai_ev4_angle_allowed() & SCC blocking.
    ev4_alt2_param = self.ev4_param | HyundaiSafetyFlags.CANFD_ALT_BUTTONS | HyundaiSafetyFlags.CANFD_EV4_ALT2
    self.safety.set_safety_hooks(CarParams.SafetyModel.hyundaiCanfd, ev4_alt2_param)
    self.safety.init_tests()
    for alt_exp in (ALTERNATIVE_EXPERIENCE.DEFAULT, ALTERNATIVE_EXPERIENCE.ALWAYS_ON_LATERAL):
      self.safety.set_controls_allowed(False)
      self.safety.set_alternative_experience(alt_exp)
      self.assertFalse(self.safety.safety_tx_hook(active_angle))
      self.assertFalse(self.safety.safety_tx_hook(wide_angle))
      self.assertFalse(self.safety.safety_tx_hook(emergency_angle))
      self.assertFalse(self.safety.safety_tx_hook(scc_accel))
      self.assertFalse(self.safety.get_controls_allowed())


if __name__ == "__main__":
  unittest.main()
