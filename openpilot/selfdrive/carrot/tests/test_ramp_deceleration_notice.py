from types import SimpleNamespace

import pytest

from openpilot.selfdrive.carrot import ramp_deceleration_notice
from openpilot.selfdrive.carrot.ramp_deceleration_notice import RampDecelerationNotice


class SubMaster(dict):
  def __init__(self):
    super().__init__(
      carrotMan=SimpleNamespace(desiredSource='hda_ramp', desiredSpeed=55),
      carControl=SimpleNamespace(longActive=True),
      deviceState=SimpleNamespace(started=True),
    )
    self.seen = {'carrotMan': True}
    self.valid = {'carrotMan': True, 'carControl': True, 'deviceState': True}
    self.alive = self.valid.copy()
    self.recv_time = {'carrotMan': 100.}


@pytest.fixture
def notice(monkeypatch):
  now = 100.
  monkeypatch.setattr(ramp_deceleration_notice.time, 'monotonic', lambda: now)
  observer = RampDecelerationNotice()
  sm = SubMaster()
  cs = SimpleNamespace(vCruiseCluster=80., canValid=True, gearShifter='drive', gasPressed=False, brakePressed=False)

  def sample(t=100., *, received=True, engaged=True, panel_available=True):
    nonlocal now
    now = t
    if received:
      sm.recv_time['carrotMan'] = t
    return observer.update(sm, cs, engaged=engaged, panel_available=panel_available)

  return sample, sm, cs


def test_steady_selection_shows_once_and_rearms_after_a_gap(notice):
  sample, sm, _ = notice
  assert sample()
  assert sample(102.49)
  assert not sample(102.5)
  assert not sample(103.)
  sm['carrotMan'].desiredSource = 'vturn'
  assert not sample(103.02)
  sm['carrotMan'].desiredSource = 'hda_ramp'
  assert not sample(103.8)
  sm['carrotMan'].desiredSource = 'vturn'
  assert not sample(104.)
  assert not sample(108.8)
  sm['carrotMan'].desiredSource = 'hda_ramp'
  assert sample(108.9)


def test_brief_source_change_keeps_notice_readable_without_repeating_it(notice):
  sample, sm, _ = notice
  assert sample()
  sm['carrotMan'].desiredSource = 'vturn'
  assert sample(100.5)
  sm['carrotMan'].desiredSource = 'hda_ramp'
  assert sample(101.)
  assert not sample(102.5)


def test_real_alert_delays_pending_notice_and_can_interrupt_it(notice):
  sample, _, _ = notice
  assert not sample(panel_available=False)
  assert not sample(101.5, panel_available=False)
  assert not sample(103., panel_available=False)
  assert sample(103.5)
  assert not sample(104., panel_available=False)
  assert not sample(104.2)


def test_stale_or_unseen_navigation_cannot_show_a_notice(notice):
  sample, sm, _ = notice
  assert not sample(101.1, received=False)
  sm.seen['carrotMan'] = False
  assert not sample(102.)
  sm.seen['carrotMan'] = True
  assert sample(102.1)


@pytest.mark.parametrize('key,value', [
  ('vCruiseCluster', 55.), ('vCruiseCluster', 50.), ('vCruiseCluster', 255.),
  ('canValid', False), ('gearShifter', 'park'), ('gasPressed', True), ('brakePressed', True),
])
def test_does_not_show_if_ramp_cannot_lower_active_cruise(notice, key, value):
  sample, _, cs = notice
  setattr(cs, key, value)
  assert not sample()


def test_inactive_longitudinal_suppresses_notice(notice):
  sample, sm, _ = notice
  sm['carControl'].longActive = False
  assert not sample()
  sm['carControl'].longActive = True
  sm.valid['carControl'] = False
  assert not sample(100.1)
  sm.valid['carControl'] = True
  assert sample(100.2)


def test_disengagement_or_offroad_resets_notice(notice):
  sample, sm, _ = notice
  assert sample()
  assert not sample(100.1, engaged=False)
  assert sample(100.2)
  sm['deviceState'].started = False
  assert not sample(100.3)
  sm['deviceState'].started = True
  assert sample(100.4)


def test_brake_interrupts_notice_without_repeating_it(notice):
  sample, _, cs = notice
  assert sample()
  cs.brakePressed = True
  assert not sample(100.2)
  cs.brakePressed = False
  assert not sample(100.4)
