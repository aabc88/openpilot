"""Diagnose a mid-recovery EV4 clip using only stamped, contiguous applications.

python -m rust.tools.ssikssik_ev4_recovery PATH_TO_ssikssik_ev4_recovery RLOG
One trusted segment, no runtime parameters, hardware, or live message bus.
"""
import argparse
import json
from pathlib import Path
import subprocess

from rust.tools.ssikssik_ev4_receipts import coverage, extract, read_segment


def samples(data):
  from openpilot.cereal import car, log

  events, tail = extract(data)
  pairs = []
  coverage(events, on_apply=lambda *pair: pairs.append(pair))
  if not pairs:
    raise ValueError("missing EV4 application receipts")

  values = {}
  settings = {}
  for event in log.Event.read_multiple_bytes(memoryview(data)[:len(data)-tail]):
    topic = event.which()
    if topic == "initData":
      for entry in event.initData.params.entries:
        if entry.key in ("CarParamsPersistent", "EV4ShudderDamping"):
          if entry.key in settings:
            raise ValueError("ambiguous startup parameters")
          settings[entry.key] = entry.value
    elif topic == "carOutput":
      a = event.carOutput.actuatorsOutput
      values[topic, event.logMonoTime] = (a.steeringAngleDeg, a.torqueOutputCan)
    elif topic == "carState":
      s = event.carState
      values[topic, event.logMonoTime] = {"speed": s.vEgoRaw, "measured": s.steeringAngleDeg, "pressed": s.steeringPressed,
                                           "driver": s.steeringTorque, "valid": s.canValid and not s.steerFaultTemporary and not s.steerFaultPermanent}
    elif topic == "modelV2":
      m = event.modelV2
      values[topic, event.logMonoTime] = (m.frameId, m.position.yStd[10] if len(m.position.yStd) > 10 else None)
    elif topic == "carControl":
      c = event.carControl
      values[topic, event.logMonoTime] = (c.actuators.steeringAngleDeg, c.latActive)
    elif topic == "sendcan":
      values[topic, event.logMonoTime] = [f.dat for f in event.sendcan if f.src == 0 and f.address == 0xcb]

  if settings.get("EV4ShudderDamping") != b"0" or not settings.get("CarParamsPersistent"):
    raise ValueError("expected EV4 clip with known geometry and damping disabled")
  with car.CarParams.from_bytes(settings["CarParamsPersistent"]) as cp:
    if cp.carFingerprint != "KIA_EV4" or not (cp.wheelbase > 0 and cp.steerRatio > 0):
      raise ValueError("invalid EV4 geometry")
    result = {"wheelbase": cp.wheelbase, "ratio": cp.steerRatio}
  rows = []
  end = None
  for stamp, after, now, cmd, model, state, send in pairs:
    if end is not None and end != stamp:
      raise ValueError("missing application inside recovery window")
    end = after
    frame, std = values["modelV2", model]
    if std is None:
      raise ValueError("missing model uncertainty")
    target, active = values["carControl", cmd]
    frames = values["sendcan", send]
    if len(frames) != 1 or len(frames[0]) != 24 or not active or ((frames[0][3] >> 4) & 3) != 2:
      raise ValueError("expected one active LFA_ALT per application")
    _, cap = values["carOutput", after]
    rows.append(dict(now=now, frame=frame, std=std, target=target, cap=cap, wire=frames[0][6], **values["carState", state]))
  angle, initial = values["carOutput", pairs[0][0]]
  return dict(result, angle=angle, initial=initial, rows=rows), tail


def main():
  parser = argparse.ArgumentParser(description=__doc__)
  parser.add_argument("example", type=Path)
  parser.add_argument("segment", type=Path)
  args = parser.parse_args()
  with args.segment.open("rb") as stream:
    data, complete = read_segment(stream)
  profile, trailing = samples(data)
  result = subprocess.run([args.example.resolve()], input=json.dumps(profile, allow_nan=False), text=True, stdout=subprocess.PIPE, check=False)
  if result.stdout:
    print(json.dumps(dict(json.loads(result.stdout), diagnostic_only=True, truncated_zstd=not complete, trailing_bytes=trailing)))
  raise SystemExit(result.returncode)


if __name__ == "__main__":
  main()
