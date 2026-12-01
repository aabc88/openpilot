import time

from openpilot.selfdrive.carrot.carrot_man_input import get_carrot_man


NOTICE_TIME_S = 2.5
REARM_TIME_S = 5.0


class RampDecelerationNotice:
  def __init__(self):
    self._last_selected_s = None
    self._visible_until_s = None

  def update(self, sm, car_state, *, engaged, panel_available):
    onroad = sm.alive['deviceState'] and sm.valid['deviceState'] and sm['deviceState'].started
    if not engaged or not onroad:
      self._last_selected_s = None
      self._visible_until_s = None
      return False

    carrot_man = get_carrot_man(sm)
    now = time.monotonic()
    driving = (car_state.canValid and car_state.gearShifter == 'drive'
               and not (car_state.gasPressed or car_state.brakePressed)
               and sm.valid['carControl'] and sm.alive['carControl'] and sm['carControl'].longActive)
    selected = (driving and carrot_man is not None and carrot_man.desiredSource == 'hda_ramp'
                and carrot_man.desiredSpeed < car_state.vCruiseCluster < 255)
    if selected:
      if self._last_selected_s is None or now - self._last_selected_s >= REARM_TIME_S:
        self._visible_until_s = None
      self._last_selected_s = now
    if not driving or carrot_man is None or not panel_available:
      # Keep an unseen notice pending, but don't bring back one that was interrupted.
      if self._visible_until_s is not None:
        self._visible_until_s = 0.0
      return False
    if selected and self._visible_until_s is None:
      self._visible_until_s = now + NOTICE_TIME_S
    return self._visible_until_s is not None and now < self._visible_until_s
