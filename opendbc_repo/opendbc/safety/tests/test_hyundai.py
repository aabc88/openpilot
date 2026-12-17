#!/usr/bin/env python3
import random
import unittest

from opendbc.car.hyundai.values import HyundaiSafetyFlags
from opendbc.car.structs import CarParams
from opendbc.safety import ALTERNATIVE_EXPERIENCE
from opendbc.safety.tests.libsafety import libsafety_py
import opendbc.safety.tests.common as common
from opendbc.safety.tests.common import CANPackerPanda
from opendbc.safety.tests.hyundai_common import Buttons, HyundaiButtonBase, HyundaiLongitudinalBase


# 4 bit checkusm used in some hyundai messages
# lives outside the can packer because we never send this msg
def checksum(msg):
  addr, dat, bus = msg

  chksum = 0
  if addr == 0x386:
    for i, b in enumerate(dat):
      for j in range(8):
        # exclude checksum and counter bits
        if (i != 1 or j < 6) and (i != 3 or j < 6) and (i != 5 or j < 6) and (i != 7 or j < 6):
          bit = (b >> j) & 1
        else:
          bit = 0
        chksum += bit
    chksum = (chksum ^ 9) & 0xF
    ret = bytearray(dat)
    ret[5] |= (chksum & 0x3) << 6
    ret[7] |= (chksum & 0xc) << 4
  else:
    for i, b in enumerate(dat):
      if addr in [0x260, 0x421] and i == 7:
        b &= 0x0F if addr == 0x421 else 0xF0
      elif addr == 0x394 and i == 6:
        b &= 0xF0
      elif addr == 0x394 and i == 7:
        continue
      chksum += sum(divmod(b, 16))
    chksum = (16 - chksum) % 16
    ret = bytearray(dat)
    ret[6 if addr == 0x394 else 7] |= chksum << (4 if addr == 0x421 else 0)

  return addr, ret, bus


class TestHyundaiSafety(HyundaiButtonBase, common.PandaCarSafetyTest, common.DriverTorqueSteeringSafetyTest, common.SteerRequestCutSafetyTest):
  TX_MSGS = [[0x251, 2], [0x340, 0], [0x4F1, 0], [0x485, 0]]
  SHARED_HUD_MSGS = frozenset({(0x485, 0)})  # LFAHDA_MFC
  STANDSTILL_THRESHOLD = 12  # 0.375 kph
  RELAY_MALFUNCTION_ADDRS = {0: (0x340,)}  # LKAS11
  FWD_BLACKLISTED_ADDRS = {2: [0x340, 0x485]}

  MAX_RATE_UP = 3
  MAX_RATE_DOWN = 7
  MAX_TORQUE = 384
  MAX_RT_DELTA = 112
  RT_INTERVAL = 250000
  DRIVER_TORQUE_ALLOWANCE = 50
  DRIVER_TORQUE_FACTOR = 2

  # Safety around steering req bit
  MIN_VALID_STEERING_FRAMES = 89
  MAX_INVALID_STEERING_FRAMES = 2
  MIN_VALID_STEERING_RT_INTERVAL = 810000  # a ~10% buffer, can send steer up to 110Hz

  cnt_gas = 0
  cnt_speed = 0
  cnt_brake = 0
  cnt_cruise = 0
  cnt_button = 0

  def setUp(self):
    self.packer = CANPackerPanda("hyundai_kia_generic")
    self.safety = libsafety_py.libsafety
    self.safety.set_safety_hooks(CarParams.SafetyModel.hyundai, 0)
    self.safety.init_tests()

  def _button_msg(self, buttons, main_button=0, bus=0):
    values = {"CF_Clu_CruiseSwState": buttons, "CF_Clu_CruiseSwMain": main_button, "CF_Clu_AliveCnt1": self.cnt_button}
    self.__class__.cnt_button += 1
    return self.packer.make_can_msg_panda("CLU11", bus, values)

  def _user_gas_msg(self, gas):
    values = {"CF_Ems_AclAct": gas, "AliveCounter": self.cnt_gas % 4}
    self.__class__.cnt_gas += 1
    return self.packer.make_can_msg_panda("EMS16", 0, values, fix_checksum=checksum)

  def _user_brake_msg(self, brake):
    values = {"DriverOverride": 2 if brake else random.choice((0, 1, 3)),
              "AliveCounterTCS": self.cnt_brake % 8}
    self.__class__.cnt_brake += 1
    return self.packer.make_can_msg_panda("TCS13", 0, values, fix_checksum=checksum)

  def _speed_msg(self, speed):
    # panda safety doesn't scale, so undo the scaling
    values = {"WHL_SPD_%s" % s: speed * 0.03125 for s in ["FL", "FR", "RL", "RR"]}
    values["WHL_SPD_AliveCounter_LSB"] = (self.cnt_speed % 16) & 0x3
    values["WHL_SPD_AliveCounter_MSB"] = (self.cnt_speed % 16) >> 2
    self.__class__.cnt_speed += 1
    return self.packer.make_can_msg_panda("WHL_SPD11", 0, values, fix_checksum=checksum)

  def _pcm_status_msg(self, enable):
    values = {"ACCMode": enable, "CR_VSM_Alive": self.cnt_cruise % 16}
    self.__class__.cnt_cruise += 1
    return self.packer.make_can_msg_panda("SCC12", self.SCC_BUS, values, fix_checksum=checksum)

  def _torque_driver_msg(self, torque):
    values = {"CR_Mdps_StrColTq": torque}
    return self.packer.make_can_msg_panda("MDPS12", 0, values)

  def _torque_cmd_msg(self, torque, steer_req=1):
    values = {"CR_Lkas_StrToqReq": torque, "CF_Lkas_ActToi": steer_req}
    return self.packer.make_can_msg_panda("LKAS11", 0, values)

  def _prime_forwarding(self):
    self.assertTrue(self._tx(self._torque_cmd_msg(0, steer_req=0)))
    self.assertTrue(self._tx(common.make_msg(0, 0x485)))

  def test_button_sends(self):
    """
      Only RES, SET and CANCEL buttons are allowed:
      - RES and SET allowed only while controls allowed (never while disengaged)
      - CANCEL allowed while cruise is enabled
    """
    self.safety.set_controls_allowed(0)
    self.safety.set_cruise_engaged_prev(False)
    for btn in range(8):
      self.assertFalse(self._tx(self._button_msg(btn, bus=self.BUTTONS_TX_BUS)), btn)

    self.safety.set_controls_allowed(1)
    for btn in range(8):
      expected = btn in (Buttons.RESUME, Buttons.SET)
      self.assertEqual(expected, self._tx(self._button_msg(btn, bus=self.BUTTONS_TX_BUS)), btn)

    for enabled in (True, False):
      self._rx(self._pcm_status_msg(enabled))
      self.assertEqual(enabled, self._tx(self._button_msg(Buttons.CANCEL, bus=self.BUTTONS_TX_BUS)))

  def test_always_on_lateral_steering_only(self):
    self.safety.set_controls_allowed(False)
    self.safety.set_cruise_engaged_prev(False)
    self.safety.set_alternative_experience(ALTERNATIVE_EXPERIENCE.ALWAYS_ON_LATERAL)
    self._set_prev_torque(0)
    self.assertTrue(self._tx(self._torque_cmd_msg(self.MAX_RATE_UP)))
    self.assertFalse(self.safety.get_controls_allowed())
    self.assertFalse(self._tx(self._torque_cmd_msg(self.MAX_TORQUE + 1)))
    self._set_prev_torque(0)
    self.assertFalse(self._tx(self._torque_cmd_msg(self.MAX_RATE_UP + 1)))
    # Non-longitudinal cruise buttons remain strictly blocked when !controls_allowed.
    if [0x421, 0] not in self.TX_MSGS:
      self.assertFalse(self._tx(self._button_msg(Buttons.RESUME, bus=self.BUTTONS_TX_BUS)))
      self.assertFalse(self._tx(self._button_msg(Buttons.SET, bus=self.BUTTONS_TX_BUS)))
    # RX check failure revokes ALWAYS_ON_LATERAL immediately.
    self.safety.set_timer(2_000_000)
    self.safety.safety_tick_current_safety_config()
    self._set_prev_torque(0)
    self.assertFalse(self._tx(self._torque_cmd_msg(self.MAX_RATE_UP)))
    self.assertTrue(self._tx(self._torque_cmd_msg(0, steer_req=0)))

  def test_mdps_camera_feedback_only(self):
    def send(data, bus=2):
      msg = bytearray(data)
      msg[3] = 0
      msg[3] = sum(msg) % 256
      return self._tx(common.make_msg(bus, 0x251, dat=bytes(msg)))

    self.safety.set_timer(1_000_000)
    stock = bytes.fromhex("472436c100386880")
    feedback = bytes.fromhex("4714370000386880")
    self.assertFalse(send(feedback))
    self.assertTrue(self._rx(common.make_msg(0, 0x251, dat=stock)))
    self.assertFalse(send(stock))
    self.assertFalse(send(feedback, 0))
    self.assertFalse(self._tx(common.make_msg(2, 0x251, dat=feedback)))
    for i in (0, 1, 4, 5, 6, 7):
      changed = bytearray(feedback)
      changed[i] ^= 1
      self.assertFalse(send(changed))
    self.safety.set_timer(1_039_999)
    self.assertTrue(send(feedback))
    self.safety.set_timer(1_040_000)
    self.assertFalse(send(feedback))
    self.assertEqual(-1, self.safety.safety_fwd_hook(0, 0x251))
    self.safety.set_timer(1_239_999)
    self.assertEqual(2, self.safety.safety_fwd_hook(0, 0x251))

  def test_classic_hud_bus_and_length(self):
    for bus in range(4):
      for length in (0, 4, 7, 8, 12):
        self.assertEqual(bus == 0 and length == 8, self._tx(common.make_msg(bus, 0x485, length)), (bus, length))

  def test_non_classic_frames_rejected(self):
    for flag in ("fd", "extended"):
      msg = common.make_msg(0, 0x485)
      setattr(msg[0], flag, 1)
      self.assertFalse(self._tx(msg))

  def test_rejected_steering_cannot_change_forwarding(self):
    start = 1_000_000
    self.safety.set_timer(start)
    self.safety.set_controls_allowed(False)
    self.assertTrue(self._tx(self._torque_cmd_msg(0, steer_req=0)))
    self.safety.set_timer(start + 100_000)
    self.assertFalse(self._tx(self._torque_cmd_msg(1)))
    self.assertEqual(-1, self.safety.safety_fwd_hook(2, 0x340))
    for bus, length in ((1, 8), (2, 8), (0, 7)):
      self.assertFalse(self._tx(common.make_msg(bus, 0x340, length)))
    self.safety.set_timer(start + 200_000)
    self.assertEqual(0, self.safety.safety_fwd_hook(2, 0x340))

  def test_classic_radar_option(self):
    # FRT_RADAR11 has two bytes and is only sent with radar-based longitudinal.
    for bus in range(3):
      for length in (2, 8):
        expected = length == 2 and bus == 0 and [0x4A2, 0] in self.TX_MSGS
        self.assertEqual(expected, self._tx(common.make_msg(bus, 0x4A2, length)), (bus, length))

  def test_fwd_hook(self):
    # Classic CAN suppresses stock messages while replacement messages are fresh.
    # At time zero even unused timers look fresh. Start beyond the longest window.
    now = 1_000_000
    self.safety.set_timer(now)
    for addr in self.FWD_BLACKLISTED_ADDRS[2]:
      self.assertEqual(0, self.safety.safety_fwd_hook(2, addr), hex(addr))
    self._prime_forwarding()
    super().test_fwd_hook()

    for timeout, addresses in ((200_000, (0x340, 0x485)), (400_000, (0x420, 0x421, 0x389)), (800_000, (0x50A,))):
      for elapsed in (timeout - 1, timeout):
        self.safety.set_timer(now + elapsed)
        for addr in addresses:
          blocked = addr in self.FWD_BLACKLISTED_ADDRS[2] and elapsed < timeout
          self.assertEqual(-1 if blocked else 0, self.safety.safety_fwd_hook(2, addr), (addr, elapsed))


class TestHyundaiSafetyAltLimits(TestHyundaiSafety):
  MAX_RATE_UP = 2
  MAX_RATE_DOWN = 3
  MAX_TORQUE = 270

  def setUp(self):
    self.packer = CANPackerPanda("hyundai_kia_generic")
    self.safety = libsafety_py.libsafety
    self.safety.set_safety_hooks(CarParams.SafetyModel.hyundai, HyundaiSafetyFlags.ALT_LIMITS)
    self.safety.init_tests()


class TestHyundaiSafetyAltLimits2(TestHyundaiSafety):
  MAX_RATE_UP = 2
  MAX_RATE_DOWN = 3
  MAX_TORQUE = 170

  def setUp(self):
    self.packer = CANPackerPanda("hyundai_kia_generic")
    self.safety = libsafety_py.libsafety
    self.safety.set_safety_hooks(CarParams.SafetyModel.hyundai, HyundaiSafetyFlags.ALT_LIMITS_2)
    self.safety.init_tests()


class TestHyundaiSafetyCameraSCC(TestHyundaiSafety):
  TX_MSGS = [[0x251, 2], [0x340, 0], [0x4F1, 2], [0x485, 0]]
  BUTTONS_TX_BUS = 2  # tx on 2, rx on 0
  SCC_BUS = 2  # rx on 2

  def setUp(self):
    self.packer = CANPackerPanda("hyundai_kia_generic")
    self.safety = libsafety_py.libsafety
    self.safety.set_safety_hooks(CarParams.SafetyModel.hyundai, HyundaiSafetyFlags.CAMERA_SCC)
    self.safety.init_tests()


class TestHyundaiSafetyFCEV(TestHyundaiSafety):
  def setUp(self):
    self.packer = CANPackerPanda("hyundai_kia_generic")
    self.safety = libsafety_py.libsafety
    self.safety.set_safety_hooks(CarParams.SafetyModel.hyundai, HyundaiSafetyFlags.FCEV_GAS)
    self.safety.init_tests()

  def _user_gas_msg(self, gas):
    values = {"ACCELERATOR_PEDAL": gas}
    return self.packer.make_can_msg_panda("FCEV_ACCELERATOR", 0, values)


class TestHyundaiLegacySafety(TestHyundaiSafety):
  def setUp(self):
    self.packer = CANPackerPanda("hyundai_kia_generic")
    self.safety = libsafety_py.libsafety
    self.safety.set_safety_hooks(CarParams.SafetyModel.hyundaiLegacy, 0)
    self.safety.init_tests()


class TestHyundaiLegacySafetyEV(TestHyundaiSafety):
  def setUp(self):
    self.packer = CANPackerPanda("hyundai_kia_generic")
    self.safety = libsafety_py.libsafety
    self.safety.set_safety_hooks(CarParams.SafetyModel.hyundaiLegacy, 1)
    self.safety.init_tests()

  def _user_gas_msg(self, gas):
    values = {"Accel_Pedal_Pos": gas}
    return self.packer.make_can_msg_panda("E_EMS11", 0, values, fix_checksum=checksum)


class TestHyundaiLegacySafetyHEV(TestHyundaiSafety):
  def setUp(self):
    self.packer = CANPackerPanda("hyundai_kia_generic")
    self.safety = libsafety_py.libsafety
    self.safety.set_safety_hooks(CarParams.SafetyModel.hyundaiLegacy, 2)
    self.safety.init_tests()

  def _user_gas_msg(self, gas):
    values = {"CR_Vcu_AccPedDep_Pos": gas}
    return self.packer.make_can_msg_panda("E_EMS11", 0, values, fix_checksum=checksum)

class ClassicSccChecks:
  SHARED_HUD_MSGS = frozenset({(0x485, 0), (0x38D, 0)})  # LFAHDA_MFC, non-actuating FCA11

  def _fca11_msg(self, idx=0, vsm_aeb_req=False, fca_aeb_req=False, aeb_decel=0):
    values = {
      "CR_FCA_Alive": idx % 0xF,
      "FCA_Status": 2,
      "CR_VSM_DecCmd": aeb_decel,
      "CF_VSM_DecCmdAct": int(vsm_aeb_req),
      "FCA_CmdAct": int(fca_aeb_req),
    }
    return self.packer.make_can_msg_panda("FCA11", 0, values)

  def test_no_aeb_fca11(self):
    self.assertTrue(self._tx(self._fca11_msg()))
    self.assertFalse(self._tx(self._fca11_msg(vsm_aeb_req=True)))
    self.assertFalse(self._tx(self._fca11_msg(fca_aeb_req=True)))
    self.assertFalse(self._tx(self._fca11_msg(aeb_decel=1.0)))
    self.assertFalse(self._tx(self.packer.make_can_msg_panda("FCA11", 0, {"FCA_StopReq": 1})))

  def test_stop_and_emergency_bits(self):
    for field in ("StopReq", "AEB_StopReq", "CF_VSM_DecCmdAct", "AEB_CmdAct"):
      for allowed in (False, True):
        self.safety.set_controls_allowed(allowed)
        values = {"aReqRaw": 0, "aReqValue": 0, field: 1}
        self.assertEqual(allowed and field == "StopReq", self._tx(self.packer.make_can_msg_panda("SCC12", 0, values)))
        self.assertEqual(allowed, self.safety.get_controls_allowed())

  def test_acc_mode_cannot_authorize_acceleration(self):
    for mode in range(4):
      for field in ("aReqRaw", "aReqValue"):
        for accel in (-3.51, -3.5, -0.01, 0, 0.01, 2, 2.01):
          values = {"ACCMode": mode, "aReqRaw": 0, "aReqValue": 0}
          values[field] = accel
          for allowed in (False, True):
            self.safety.set_controls_allowed(allowed)
            msg = self.packer.make_can_msg_panda("SCC12", 0, values)
            expected = (mode == 0 and accel == 0) or (allowed and -3.5 <= accel <= 2)
            self.assertEqual(expected, self._tx(msg), (values, allowed))
            self.assertEqual(allowed, self.safety.get_controls_allowed(), values)

  def test_scc12_gas_override_and_always_on_lateral(self):
    # Driver gas press while engaged (DisengageOnAccelerator=0): ACCMode=2 with zero demand and StopReq=0 is allowed.
    self.safety.set_controls_allowed(True)
    self.safety.set_gas_pressed_prev(True)
    self.assertFalse(self.safety.get_longitudinal_allowed())
    self.assertTrue(self._tx(self.packer.make_can_msg_panda("SCC12", 0, {"ACCMode": 2, "aReqRaw": 0, "aReqValue": 0, "StopReq": 0})))
    self.assertTrue(self._tx(self.packer.make_can_msg_panda("SCC12", 0, {"ACCMode": 0, "aReqRaw": 0, "aReqValue": 0, "StopReq": 0})))
    for bad in (
      {"ACCMode": 2, "aReqRaw": 0.01, "aReqValue": 0, "StopReq": 0},
      {"ACCMode": 2, "aReqRaw": 0, "aReqValue": -0.01, "StopReq": 0},
      {"ACCMode": 2, "aReqRaw": 0, "aReqValue": 0, "StopReq": 1},
      {"ACCMode": 1, "aReqRaw": 0, "aReqValue": 0, "StopReq": 0},
      {"ACCMode": 3, "aReqRaw": 0, "aReqValue": 0, "StopReq": 0},
    ):
      self.assertFalse(self._tx(self.packer.make_can_msg_panda("SCC12", 0, bad)), bad)

    # Disengaged + ALWAYS_ON_LATERAL: SCC12 acceleration, StopReq and ACCMode!=0 remain strictly blocked.
    self.safety.set_controls_allowed(False)
    self.safety.set_gas_pressed_prev(False)
    self.safety.set_alternative_experience(ALTERNATIVE_EXPERIENCE.ALWAYS_ON_LATERAL)
    for bad in (
      {"ACCMode": 2, "aReqRaw": 0, "aReqValue": 0, "StopReq": 0},
      {"ACCMode": 1, "aReqRaw": 0.5, "aReqValue": 0.5, "StopReq": 0},
      {"ACCMode": 0, "aReqRaw": 0, "aReqValue": 0, "StopReq": 1},
    ):
      self.assertFalse(self._tx(self.packer.make_can_msg_panda("SCC12", 0, bad)), bad)
    self.assertFalse(self.safety.get_controls_allowed())


class TestHyundaiLongitudinalSafety(ClassicSccChecks, HyundaiLongitudinalBase, TestHyundaiSafety):
  TX_MSGS = [[0x251, 2], [0x340, 0], [0x4F1, 0], [0x485, 0], [0x420, 0], [0x421, 0], [0x50A, 0], [0x389, 0], [0x4A2, 0], [0x38D, 0], [0x483, 0], [0x7D0, 0]]

  RELAY_MALFUNCTION_ADDRS = {0: (0x340, 0x421)}  # LKAS11, SCC12

  DISABLED_ECU_UDS_MSG = (0x7D0, 0)
  DISABLED_ECU_ACTUATION_MSG = (0x421, 0)

  def setUp(self):
    self.packer = CANPackerPanda("hyundai_kia_generic")
    self.safety = libsafety_py.libsafety
    self.safety.set_safety_hooks(CarParams.SafetyModel.hyundai, HyundaiSafetyFlags.LONG)
    self.safety.init_tests()

  def test_button_source_isolated_between_tests(self):
    # The relay address sweep includes the alternate button source (0x3EF).
    self.assertTrue(self._rx(common.make_msg(0, 0x3EF)))
    self._reset_safety_hooks()
    self.safety.init_tests()
    self.safety.set_controls_allowed(True)
    self.assertTrue(self._rx(self._button_msg(Buttons.CANCEL)))
    self.assertFalse(self.safety.get_controls_allowed())

  def _accel_msg(self, accel, aeb_req=False, aeb_decel=0):
    values = {
      "aReqRaw": accel,
      "aReqValue": accel,
      "AEB_CmdAct": int(aeb_req),
      "CR_VSM_DecCmd": aeb_decel,
    }
    return self.packer.make_can_msg_panda("SCC12", self.SCC_BUS, values)

  def test_no_aeb_scc12(self):
    self.assertTrue(self._tx(self._accel_msg(0)))
    self.assertFalse(self._tx(self._accel_msg(0, aeb_req=True)))
    self.assertFalse(self._tx(self._accel_msg(0, aeb_decel=1.0)))


class TestHyundaiLongitudinalSafetyCameraSCC(ClassicSccChecks, HyundaiLongitudinalBase, TestHyundaiSafety):
  TX_MSGS = [[0x251, 2], [0x340, 0], [0x4F1, 2], [0x485, 0], [0x420, 0], [0x421, 0], [0x50A, 0], [0x389, 0], [0x38D, 0]]

  FWD_BLACKLISTED_ADDRS = {2: [0x340, 0x485, 0x420, 0x421, 0x50A, 0x389]}
  # Camera SCC originates on bus 2. SCC12 on bus 0 is a relay fault in LONG mode.
  RELAY_MALFUNCTION_ADDRS = {0: (0x340, 0x421)}

  def _prime_forwarding(self):
    super()._prime_forwarding()
    self.assertTrue(self._tx(self._accel_msg(0)))
    self.assertTrue(self._tx(common.make_msg(0, 0x50A)))

  def setUp(self):
    self.packer = CANPackerPanda("hyundai_kia_generic")
    self.safety = libsafety_py.libsafety
    self.safety.set_safety_hooks(CarParams.SafetyModel.hyundai, HyundaiSafetyFlags.LONG | HyundaiSafetyFlags.CAMERA_SCC)
    self.safety.init_tests()

  def _accel_msg(self, accel, aeb_req=False, aeb_decel=0):
    values = {
      "aReqRaw": accel,
      "aReqValue": accel,
      "AEB_CmdAct": int(aeb_req),
      "CR_VSM_DecCmd": aeb_decel,
    }
    return self.packer.make_can_msg_panda("SCC12", self.SCC_BUS, values)

  def test_no_aeb_scc12(self):
    self.assertTrue(self._tx(self._accel_msg(0)))
    self.assertFalse(self._tx(self._accel_msg(0, aeb_req=True)))
    self.assertFalse(self._tx(self._accel_msg(0, aeb_decel=1.0)))

  def test_tester_present_allowed(self):
    pass

  def test_disabled_ecu_alive(self):
    pass


if __name__ == "__main__":
  unittest.main()
