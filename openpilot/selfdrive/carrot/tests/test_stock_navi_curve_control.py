from types import SimpleNamespace

import pytest

from openpilot.selfdrive.carrot import carrot_man
from openpilot.selfdrive.carrot.stock_navi_curve import PROFILE, ROAD
from openpilot.selfdrive.carrot.tests.test_stock_navi_curve import road, wire


def test_live_curve_releases_when_longitudinal_control_stops_or_expires(monkeypatch):
  # Run two adjacent map sections through the actual CAN subscriber / cap producer.
  now = 10_000_000_000
  monkeypatch.setattr(carrot_man.time, 'monotonic_ns', lambda: now)
  state = SimpleNamespace(vEgo=20., vCluRatio=1., gearShifter='drive', canValid=True, gasPressed=False, brakePressed=False)
  control = SimpleNamespace(longActive=True)

  class SubMaster(dict):
    pass

  sm = SubMaster(carState=state, carControl=control, deviceState=SimpleNamespace(started=True),
                 carParams=SimpleNamespace(carFingerprint=carrot_man.K8_FINGERPRINT))
  sm.valid = sm.updated = dict.fromkeys(sm, True)
  sm.logMonoTime = dict.fromkeys(sm, now)
  frames = [(ROAD, road(1)), (PROFILE, wire(100, kind=1, code=494, span=30)), (PROFILE, wire(160, kind=1, code=494, span=30))]
  packet = SimpleNamespace(valid=True, logMonoTime=now, can=[SimpleNamespace(src=0, address=a, dat=d) for a, d in frames])
  incoming = iter([packet])
  monkeypatch.setattr(carrot_man.messaging, 'sub_sock', lambda _: incoming)
  monkeypatch.setattr(carrot_man.messaging, 'recv_one_or_none', lambda sock: next(sock, None))
  monkeypatch.setattr(carrot_man.cloudlog, 'event', lambda *args, **kwargs: None)
  man = carrot_man.CarrotMan.__new__(carrot_man.CarrotMan)
  man.sm = sm
  man._stock_navi_shadow = None
  man._stock_navi_log_failed = False
  man.autoCurveSpeedFactor = 1.
  man.carrot_serv = SimpleNamespace(k8StockNaviCurveControl=True, vehicleNaviCanControl=1, autoNaviSpeedDecelRate=1.,
                                    autoCurveSpeedLowerLimit=30., autoTurnControl=0, nRoadLimitSpeed=90,
                                    _external_navigation_connected=lambda: False)
  assert man._update_stock_navi() == pytest.approx(54.6, abs=.2)
  control.longActive = False
  assert man._update_stock_navi() is None
  control.longActive = True
  sm.logMonoTime['carControl'] -= 201_000_000
  assert man._update_stock_navi() is None
  assert not man._stock_navi_log_failed
