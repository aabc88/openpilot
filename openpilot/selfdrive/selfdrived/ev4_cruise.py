"""EV4 ALT2 requires an independent Panda grant for automatic cruise requests."""

from opendbc.car.hyundai.values import HyundaiSafetyFlags
from opendbc.safety import ALTERNATIVE_EXPERIENCE
from openpilot.cereal import car, log

Button = car.CarState.ButtonEvent.Type
SafetyModel = car.CarParams.SafetyModel
ENABLE = log.OnroadEvent.EventName.buttonEnable
Fault = log.PandaState.FaultType
CAN_RATE_FLAGS = (Fault.interruptRateCan1, Fault.interruptRateCan2, Fault.interruptRateCan3)


class EV4CruiseGate:
  def __init__(self, cp):
    self.index = next((i for i, cfg in enumerate(cp.safetyConfigs)
                       if cfg.safetyModel == SafetyModel.hyundaiCanfd and cfg.safetyParam & HyundaiSafetyFlags.CANFD_EV4_ALT2), None)
    if self.index is not None:
      self.parameter = cp.safetyConfigs[self.index].safetyParam
      self.experience = cp.alternativeExperience
    self.last_inhibit = 0.
    self.pressed = None

  def invalidate(self, car_time):
    self.last_inhibit = car_time
    self.pressed = None

  def filter_events(self, events, cs, sm, car_time, now):
    if self.index is None:
      return events
    inhibit = (cs.gearShifter != car.CarState.GearShifter.drive or cs.brakePressed or cs.regenBraking or cs.activateCruise < 0 or
               len(cs.buttonEvents) > 1 or
               (cs.gasPressed and not (self.experience & ALTERNATIVE_EXPERIENCE.DISABLE_DISENGAGE_ON_GAS)) or
               len(cs.buttonEvents) > 1 or any(b.type in (Button.cancel, Button.mainCruise) for b in cs.buttonEvents))
    # A release+press in one sample is a switch without neutral. Neither
    # that release nor the next one is a complete physical button cycle.
    manual = False
    if inhibit:
      self.invalidate(car_time)
    elif cs.buttonEvents:
      b = cs.buttonEvents[0]
      manual = cs.buttonEnable and not b.pressed and self.pressed == b.type
      self.pressed = b.type if b.pressed and b.type in (Button.accelCruise, Button.decelCruise) else None
    if not any(event.name == ENABLE for event in events):
      return events
    if not inhibit and (manual or not cs.buttonEnable) and self._authorized(sm, now, manual):
      return events

    # Consume this edge without changing CS. A later status cannot replay it.
    return [event for event in events if event.name != ENABLE]

  def _authorized(self, sm, now, manual):
    stamp = sm.logMonoTime['pandaStates'] * 1e-9
    if not (stamp > 0 and 0. <= now - stamp <= .2 and sm.all_checks(['pandaStates'])):
      return False
    pandas = sm['pandaStates']
    if self.index >= len(pandas):
      return False
    panda = pandas[self.index]
    # CAN rate flags can stay latched across an entire drive. Reject live bus
    # faults here and keep VehicleFaultMonitor's sustained-fault check intact.
    if (panda.faultStatus == log.PandaState.FaultStatus.faultPerm or any(f not in CAN_RATE_FLAGS for f in panda.faults) or
        any(bus.busOff or bus.errorPassive for bus in (panda.canState0, panda.canState1, panda.canState2))):
      return False
    # A physical release can precede its 10 Hz grant. Still check identity and health.
    granted = manual or (stamp > self.last_inhibit and panda.controlsAllowed)
    return (granted and panda.safetyModel == SafetyModel.hyundaiCanfd and panda.safetyParam == self.parameter and
            panda.alternativeExperience == self.experience and
            not panda.safetyRxChecksInvalid and not panda.heartbeatLost)
