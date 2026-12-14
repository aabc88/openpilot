"""Generate float64 reference rows for ssikssik_limits from EV4 technical fields only."""
import math
import struct
from types import SimpleNamespace

from opendbc.car.hyundai.carcontroller import apply_steer_angle_limits_physics, calculate_canfd_jerk_limits
from opendbc.car.hyundai.values import CarControllerParams
from opendbc.car.hyundai.shudder_damping import AngleStepSmoother, ShudderDamper


class Reference:
  def __init__(self):
    self.smoother = AngleStepSmoother()
    self.damper = ShudderDamper(250)
    self.angle = 0.
    self.count = 0

  def row(self, target, speed, measured, active, pressed, torque, wheelbase, ratio, std, accel, jerk, tracking_error):
    if not all(map(math.isfinite, (target, speed, measured, torque, wheelbase, ratio, accel, jerk, tracking_error))):
      raise ValueError("non-finite vehicle input")
    if not math.isfinite(std) or std < 0:
      std = 0.1
    model = SimpleNamespace(position=SimpleNamespace(yStd=[0.] * 10 + [std]))
    filtered = self.smoother.update(target, speed, active)
    self.angle = apply_steer_angle_limits_physics(filtered, self.angle, speed, measured, active, wheelbase,
                                                 ratio, 175., model, ev4=True)
    cap = self.damper.update(torque, speed, active and not pressed)
    upper, lower = calculate_canfd_jerk_limits(accel, jerk, tracking_error)
    self.count += 1
    # CarOutput narrows the command fields to Float32 when building the message.
    clipped = min(max(accel, CarControllerParams.ACCEL_MIN), CarControllerParams.ACCEL_MAX)
    outputs = struct.unpack("<ff", struct.pack("<ff", self.angle, clipped))
    return struct.pack("<20d", self.count == 1, target, speed, measured, active, pressed, torque, wheelbase,
                       ratio, std, accel, jerk, tracking_error, filtered, self.angle, cap, upper, lower, *outputs)


def write_segment(events, output):
  """Use the last complete vehicle state at carControl time. Reset all filters at segment boundaries."""
  state, geometry, std = None, None, 0.1
  ref = Reference()
  active = 0
  for event in events:
    kind = event.which()
    if kind == "carParams":
      cp = event.carParams
      if cp.carFingerprint not in ("", "KIA_EV4"):
        raise ValueError("expected EV4")
      if cp.carFingerprint == "KIA_EV4" and cp.wheelbase > 0 and cp.steerRatio > 0:
        geometry = cp.wheelbase, cp.steerRatio
    elif kind == "modelV2":
      values = event.modelV2.position.yStd
      std = values[10] if len(values) > 10 else 0.1
    elif kind == "carState":
      cs = event.carState
      state = cs.vEgoRaw, cs.steeringAngleDeg, cs.steeringPressed, cs.steeringTorque
    elif kind == "carControl" and state is not None and geometry is not None:
      cc = event.carControl
      act = cc.actuators
      speed, measured, pressed, torque = state
      output.write(ref.row(act.steeringAngleDeg, speed, measured, cc.latActive, pressed, torque,
                           *geometry, std, act.accel, act.jerk, 0.))
      active += int(cc.latActive)
  return ref.count, active
