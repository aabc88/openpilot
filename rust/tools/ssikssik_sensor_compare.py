#!/usr/bin/env python3
"""Compare Python and Rust sensor computations on a Linux development host, without device access."""
import argparse
import json
import math
import os
import struct
import subprocess
import tempfile
import traceback
from pathlib import Path
from unittest.mock import DEFAULT, patch  # noqa: TID251  # stdlib mocks for a standalone script

import numpy as np


def check(expected, actual, path="result"):
  if type(expected) is type(actual):
    if isinstance(expected, dict) and expected.keys() == actual.keys():
      return max((check(value, actual[key], f"{path}.{key}") for key, value in expected.items()), default=0.)
    if isinstance(expected, list) and len(expected) == len(actual):
      return max((check(value, actual[i], f"{path}[{i}]") for i, value in enumerate(expected)), default=0.)
    if isinstance(expected, float):
      if math.isfinite(expected) and math.isfinite(actual) and math.isclose(expected, actual, rel_tol=1e-6, abs_tol=1e-6):
        return abs(expected - actual)
    elif expected == actual:
      return 0.
  raise AssertionError(f"{path}: Python {str(expected)[:140]} / Rust {str(actual)[:140]}")


def event_dict(msg):
  # The two processes publish at different times. Payload timestamps must match.
  result = msg.to_dict()
  del result["logMonoTime"]
  return result


def unpack(packet):
  from openpilot.cereal import log
  with log.Event.from_bytes(bytes(packet)) as msg:
    return event_dict(msg)


def sensord(run):
  from openpilot.cereal import log
  from openpilot.system.sensord.sensors.lsm6ds3_accel import LSM6DS3_Accel
  from openpilot.system.sensord.sensors.lsm6ds3_gyro import LSM6DS3_Gyro
  from openpilot.system.sensord.sensors.lsm6ds3_temp import LSM6DS3_Temp
  kinds = {"accelerometer": LSM6DS3_Accel, "gyroscope": LSM6DS3_Gyro, "temperatureSensor": LSM6DS3_Temp}
  samples = [(0, 0, 0), (-32768, 32767, -1), (32767, -32768, 1)]
  samples += np.random.default_rng(42).integers(-32768, 32768, size=(13, 3)).tolist()
  rows, expected = [], []
  with patch("openpilot.system.sensord.sensors.lsm6ds3_temp.time.monotonic", return_value=1.):
    for name, cls in kinds.items():
      for source in ("lsm6ds3", "lsm6ds3trc"):
        with patch("openpilot.system.sensord.sensors.i2c_sensor.SMBus"):
          sensor = cls(0)
        sensor.source = getattr(log.SensorEventData.SensorSource, source)
        for status in range(4):
          for xyz in samples:
            raw = struct.pack("<hhh", *xyz)
            sensor.read = lambda reg, n, s=status, b=raw: bytes([s]) if reg == 0x1e else b[:n]
            rows.append([name, source, status, list(raw)])
            try:
              expected.append({"valid": True, name: sensor.get_event(1_000_000_000).to_dict()})
            except sensor.DataNotReady:
              expected.append(None)
  return expected, [unpack(packet) if packet is not None else None for packet in run(rows)]


def payloads():
  rng = np.random.default_rng(17)
  return [b"", b"\x7d\x7e\x7d\x5e", bytes(range(256))] + [rng.bytes(size) for size in range(1, 65)]


def position_reports(run):
  from openpilot.system.qcomgpsd import qcomgpsd as gps
  from openpilot.system.qcomgpsd.structs import parse_struct

  fmt, names = parse_struct(gps.position_report)
  rows, expected = [], []
  for source, week, vdop, unc in ((2, 2350, 1., .03), (2, 2350, 500., 0.), (1, 2350, 1., .01), (2, 65535, 1., .01)):
    values = {"u_PosSource": source, "w_GpsWeekNumber": week, "q_GpsFixTimeMs": 123456,
              "q_FltVdop": vdop, "q_FltHeadingUncRad": unc, "q_FltHeadingRad": .5,
              "q_FltVelEnuMps[0]": 3., "q_FltVelEnuMps[1]": -4., "q_FltVelEnuMps[2]": .25,
              "t_DblFinalPosLatLon[0]": .1, "t_DblFinalPosLatLon[1]": -.2, "q_FltVelSigmaMps[2]": .2}
    if not values.keys() <= set(names):
      raise AssertionError("position report layout changed")
    payload = struct.pack(fmt, *(values.get(k, 0) for k in names))
    size = len(payload) + 12
    rows.append(struct.pack("<BHHHQ", 0, size, size, gps.LOG_GNSS_POSITION_REPORT, 100) + payload)

  # Feed the production decoder one report per recv. Stub modem, downloader, GPIO, signals and IPC.
  def receive():
    for row in rows:
      expected.append(None)
      yield gps.DIAG_LOG_F, row

  def publish(topic, msg):
    if expected[-1] is not None:
      raise AssertionError("duplicate publication")
    expected[-1] = [topic, event_dict(msg)]

  with patch.multiple(gps, ModemDiag=DEFAULT, wait_for_modem=DEFAULT, Process=DEFAULT, Event=DEFAULT, signal=DEFAULT,
                      gpio_init=DEFAULT, gpio_set=DEFAULT, setup_quectel=DEFAULT, cloudlog=DEFAULT,
                      ASSIST_DATA_FILE="") as mocks, patch.object(gps.messaging, "PubMaster") as pm:
    mocks["ModemDiag"].return_value.recv.side_effect = receive()
    pm.return_value.send.side_effect = publish
    try:
      gps.main()
    except StopIteration:
      pass
  check([True, False, None, None], [None if p is None else p[1]["gpsLocation"]["hasFix"] for p in expected])
  result = run([list(row) for row in rows], "-position")
  return expected, [None if p is None else [p[0], unpack(p[1])] for p in result]


def qcomgpsd(run):
  from openpilot.system.qcomgpsd.modemdiag import ModemDiag
  diag = ModemDiag.__new__(ModemDiag)
  rows, expected = [], []
  for payload in payloads():
    raw = b"\x10" + payload
    frame = diag.hdlc_encapsulate(raw)
    try:
      diag.hdlc_decapsulate(b"\x11" + frame[1:])
    except AssertionError:
      pass
    else:
      raise AssertionError("Python accepted a corrupted HDLC frame")
    check(raw, diag.hdlc_decapsulate(frame))
    rows.append(list(raw))
    expected.append([list(frame), list(raw), True])
  positions, decoded = position_reports(run)
  return expected + positions, run(rows) + decoded


def ubx(msg_id, data):
  return b"\xb5\x62" + struct.pack("<BBH", 1, msg_id, len(data)) + data


def pigeond(run):
  from openpilot.system.ubloxd import pigeond as gps
  rows = [ubx(7, p) for p in payloads()]
  expected = [list(gps.add_ubx_checksum(row)) for row in rows]
  actual = run([list(row) for row in rows])
  replies = [[b"noise" + reply[:i], reply[i:]] for reply in (gps.UBLOX_ACK, gps.UBLOX_NACK) for i in range(len(reply) + 1)]
  replies += [[b""], [gps.UBLOX_ACK[:-1]]]
  receiver = gps.TTYPigeon.__new__(gps.TTYPigeon)
  with patch.object(gps, "time") as clock, patch.object(gps, "cloudlog"):
    for chunks in replies:
      data = iter(chunks)
      receiver.receive = lambda it=data: next(it, b"")
      clock.monotonic.side_effect = [0., .01, .02, .6]
      try:
        expected.append(receiver.wait_for_ack())
      except TimeoutError:
        expected.append(None)
  actual.extend(run([[list(c) for c in chunks] for chunks in replies], "-ack"))
  return expected, actual


def ubloxd(run):
  from openpilot.system.ubloxd.pigeond import add_ubx_checksum
  from openpilot.system.ubloxd.ubloxd import UbloxMsgParser

  def reference(chunks):
    parser = UbloxMsgParser()
    result = []
    for t, chunk in chunks:
      packets = []
      for frame in parser.framer.add_data(t, bytes(chunk)):
        msg = parser.parse_frame(frame)
        packets.append([list(frame), None if msg is None else [msg[0], event_dict(msg[1])]])
      result.append(packets)
    return result

  def decode(stream):
    return [[[frame, None if msg is None else [msg[0], unpack(msg[1])]] for frame, msg in chunk] for chunk in stream]

  def stream(*chunks):
    return [[1. + i * .05, list(chunk)] for i, chunk in enumerate(chunks)]

  sat = add_ubx_checksum(ubx(0x35, struct.pack("<IBBH", 1000, 1, 0, 0)))
  data = bytearray(92)
  struct.pack_into("<IH6B", data, 0, 1000, 2026, 12, 15, 0, 0, 1, 7)
  struct.pack_into("<4B", data, 20, 3, 1, 0, 12)
  struct.pack_into("<5i", data, 48, 1234, -1000, 2, 1600, 217000)
  nav = add_ubx_checksum(ubx(7, data))
  bad = nav[:-1] + bytes([nav[-1] ^ 1])
  rows = [stream(f[:i], f[i:]) for f in (sat, nav) for i in range(len(f) + 1)]
  rows += [stream(bad), stream(b"noise" + bad + sat), stream(nav + sat), stream(b"", nav, b"", sat)]
  expected = [reference(row) for row in rows]
  actual = [decode(row) for row in run(rows)]
  # Python drops the final sync byte after noise. Validate recovery against an intact frame.
  split = stream(b"x\xb5", sat[1:])
  baseline = reference(stream(b"", sat))
  if not baseline[1]:
    raise AssertionError("missing reference packet")
  check([baseline], [decode(row) for row in run([split])], "ubloxd.splitSync")
  recovered = reference(split)
  if recovered != baseline:
    check([[], []], recovered, "ubloxd.pythonSplitSync")
    print("ubloxd split sync after noise: Python 0, Rust 1 (verified against complete NAV-SAT)")
  return expected, actual


def pose_inputs():
  from openpilot.cereal import messaging
  for i in range(160):
    ns = 10_000_000_000 + i * 10_000_000
    for service, field, vector in (("accelerometer", "acceleration", [-9.81, .01 * math.sin(i * .1), .04]),
                                   ("gyroscope", "gyroUncalibrated", [.005, 0., -.002])):
      msg = messaging.new_message(service, logMonoTime=ns, valid=True)
      sensor = getattr(msg, service)
      sensor.source = "bmx055" if i == 15 else "lsm6ds3"
      sensor.timestamp = ns - 500_000_000 if i == 35 else ns
      sensor.init(field).v = [1000., 0., 0.] if i == 55 else vector
      yield msg
    if i % 10 == 0:
      msg = messaging.new_message("carState", logMonoTime=ns, valid=True)
      msg.carState.vEgo = 0. if i < 20 else 12.
      yield msg
      msg = messaging.new_message("liveCalibration", logMonoTime=ns, valid=True)
      msg.liveCalibration.rpyCalib = [0., .01, -.02] if i != 70 else [5., 0., 0.]
      yield msg
      if i == 0:  # Do not request a rewind before the first IMU sample.
        continue
      msg = messaging.new_message("cameraOdometry", logMonoTime=ns, valid=True)
      cam = msg.cameraOdometry
      cam.timestampEof = ns
      cam.trans, cam.rot = [12., .1, .0], [.0, .0, .003]
      cam.rotStd, cam.transStd = [.01] * 3, [.2] * 3
      yield msg


def locationd(run):
  from openpilot.selfdrive.locationd.locationd import LocationEstimator, HandleLogResult
  est = LocationEstimator(debug=True)
  rows, expected = [], []
  for msg in pose_inputs():
    rows.append(list(msg.to_bytes()))
    status = est.handle_log(msg.logMonoTime * 1e-9, msg.which(), getattr(msg, msg.which()))
    expected.append([status.value, event_dict(est.get_msg(True, True, True))])
  check(sorted(s.value for s in HandleLogResult), sorted({s for s, _ in expected}), "locationd.statuses")
  return expected, [[status, unpack(packet)] for status, packet in run(rows)]


def paramsd(run):
  from openpilot.cereal import car, messaging
  from openpilot.selfdrive.locationd.paramsd import VehicleParamsLearner
  # Synthetic geometry. No vehicle data or saved learner state.
  cp = car.CarParams.new_message(carFingerprint="KIA_EV4", steerRatio=14., mass=1800., rotationalInertia=3000.,
                                 wheelbase=2.8, centerToFront=1.2, tireStiffnessFront=85000., tireStiffnessRear=90000.)
  learner = VehicleParamsLearner(cp, cp.steerRatio, 1., 0.)
  rows, expected = [], []
  for i in range(240):
    ns = 10_000_000_000 + i * 50_000_000
    state = messaging.new_message("carState", logMonoTime=ns, valid=True)
    state.carState.vEgo = (0., 1., 10., 20., 12., 0.)[i // 40]
    state.carState.steeringAngleDeg = (45., -45., 46., -46.)[i % 4] if i % 20 < 4 else 5. * math.sin(.05 * i)
    msg = messaging.new_message("livePose", logMonoTime=ns, valid=True)
    pose = msg.livePose
    pose.timestamp, pose.sensorsOK, pose.posenetOK = ns, i % 21 != 0, i % 17 != 0
    omega = pose.angularVelocityDevice
    omega.z, omega.zStd, omega.valid = -.01 * math.sin(.05 * i), .01, i % 23 != 0
    pose.orientationNED.x, pose.orientationNED.xStd = .004, .01
    for m in (state, msg):
      rows.append(list(m.to_bytes()))
      learner.handle_log(ns * 1e-9, m.which(), getattr(m, m.which()))
      expected.append(event_dict(learner.get_msg(True, True)))
  return expected, [unpack(packet) for packet in run([list(cp.to_bytes()), rows])]


def calibrationd(run):
  from openpilot.system.hardware import HARDWARE
  with patch.object(HARDWARE, "get_device_type", return_value="mici"):
    from openpilot.selfdrive.locationd import calibrationd as cal
  with patch.object(cal, "Params") as params:
    params.return_value.get.return_value = None
    estimator = cal.Calibrator(param_put=False)
  rows, expected = [], []
  for i in range(750):
    speed = 0. if i % 20 == 0 else 15.
    trans = [15., .1 + math.sin(.05 * i) * .05, -.25]
    rot = [0., 0., .2 if i % 23 == 0 else .003]
    std = [.01, .01, .9 if i % 17 == 0 else .01]
    fields = [trans, rot, [0., .001, .002], std, [0., 0., 1.22], [.01] * 3]
    rows.append([speed, fields])
    estimator.handle_v_ego(speed)
    accepted = estimator.handle_cam_odom(*fields) is not None
    expected.append([accepted, event_dict(estimator.get_msg(True))])
  check("calibrated", expected[-1][1]["liveCalibration"]["calStatus"], "calibrationd.end")
  return expected, [[used, unpack(packet)] for used, packet in run(rows)]


def lagd(run):
  from openpilot.selfdrive.locationd.lagd import LateralLagEstimator, masked_symmetric_moving_average
  rng = np.random.default_rng(813)
  rows, expected = [], []
  for size in (256, 500, 1024):
    for offset in (3, 5, 9, 15, 19):
      for dropout in (0., .15):
        x = rng.normal(size=size)
        y = np.roll(x, offset) + rng.normal(scale=.03, size=size)
        mask = rng.random(size=size) >= dropout
        rows.append([x.tolist(), y.tolist(), mask.tolist()])
        a, b = (masked_symmetric_moving_average(v, mask, 5, 1.) for v in (x, y))
        expected.append([float(v) for v in LateralLagEstimator.actuator_delay(a, b, mask, .05, .15, 1.)])
  return expected, run(rows)


def invoke(binary, service, data):
  result = subprocess.run([binary, service], input=json.dumps(data, allow_nan=False), text=True,
                          stdout=subprocess.PIPE, check=True, timeout=60)
  return json.loads(result.stdout)


def main():
  if any(Path(p).exists() for p in ("/TICI", "/AGNOS", "/data/openpilot")):
    raise SystemExit("Development host only")
  if not __debug__:
    raise SystemExit("Python assertions are required for modem CRC checks")
  parser = argparse.ArgumentParser(description=__doc__)
  parser.add_argument("binary", type=Path)
  binary = parser.parse_args().binary.resolve(strict=True)
  failures = 0
  with tempfile.TemporaryDirectory(prefix="ssikssik-sensors-") as root:
    os.environ.update(HOME=root, PARAMS_ROOT=root, LOG_ROOT=root, OPENPILOT_PREFIX=Path(root).name)
    for test in (sensord, qcomgpsd, pigeond, ubloxd, locationd, paramsd, calibrationd, lagd):
      name = test.__name__
      try:
        expected, actual = test(lambda rows, suffix="", service=name: invoke(binary, service + suffix, rows))
        if not expected:
          raise AssertionError("empty test set")
        delta = check(expected, actual, name)
        print(f"{name}: {len(expected)} cases, max abs error {delta:.6g}")
      except Exception:
        print(f"{name}: failed")
        traceback.print_exc()
        failures += 1
  if failures:
    raise SystemExit(f"{failures} failed")


if __name__ == "__main__":
  main()
