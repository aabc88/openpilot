from types import SimpleNamespace

import pytest

from opendbc.car import gen_empty_fingerprint, interfaces
from opendbc.car.hyundai import carstate, hyundaicanfd, interface
from opendbc.car.hyundai.values import CAR, HyundaiSafetyFlags


@pytest.fixture
def ev4(monkeypatch):
  fp = gen_empty_fingerprint()
  fp[0] = {0x35: 32, 0x10B: 16, 0x1AA: 16}
  fp[1] = {0x110: 32}
  fp[2] = {0xCB: 24}
  values = {"CanfdHDA2": 1, "HyundaiCameraSCC": 1, "AlwaysLateral": True}
  settings = SimpleNamespace(get_int=lambda key: int(values.get(key, 0)), get_bool=lambda key: bool(values.get(key, False)),
                             get=lambda key: repr(fp), put_bool=values.__setitem__)
  for module in (interface, interfaces, carstate, hyundaicanfd):
    monkeypatch.setattr(module, "Params", lambda: settings)

  def safety(candidate=CAR.KIA_EV4):
    cp = interface.CarInterface.get_params(candidate, fp, [], False, False, False)
    return cp.safetyConfigs[-1].safetyParam

  return fp, values, safety


def test_ev4_startup_permission_is_independent_of_physical_buttons(ev4):
  fp, values, safety = ev4
  assert HyundaiSafetyFlags.CANFD_EV4_ALT2 == 8192
  assert HyundaiSafetyFlags.CANFD_EV4_ALWAYS_LATERAL == 16384
  assert safety() == 189 | 8192 | 16384
  values["AlwaysLateral"] = False
  assert safety() == 189 | 8192
  values["HyundaiCanfdClusterDirectTx"] = True
  fp[1].clear()
  assert safety() == 61 | 2048 | 8192


@pytest.mark.parametrize("bus,addr", [(0, 0x35), (0, 0x10B), (0, 0x1AA), (2, 0xCB)])
@pytest.mark.parametrize("fault", ["missing", "wrong_bus", "wrong_length"])
def test_ev4_requires_complete_fingerprint(ev4, bus, addr, fault):
  fp, _, safety = ev4
  length = fp[bus].pop(addr)
  if fault == "wrong_bus":
    fp[1][addr] = length
  elif fault == "wrong_length":
    fp[bus][addr] = 8
  assert not safety() & (8192 | 16384)


@pytest.mark.parametrize("extra", [{0x1CF: 8}, {0x1CF: 16}, {0x105: 32}])
def test_ev4_rejects_conflicting_fingerprints(ev4, extra):
  fp, _, safety = ev4
  fp[0].update(extra)
  assert not safety() & (8192 | 16384)


@pytest.mark.parametrize("key,value", [("CanfdHDA2", 0), ("HyundaiCameraSCC", 0), ("HyundaiCameraSCC", 3)])
def test_ev4_requires_camera_scc_hda2_and_longitudinal(ev4, key, value):
  _, values, safety = ev4
  values[key] = value
  assert not safety() & (8192 | 16384)


def test_same_frames_do_not_change_ev6(ev4):
  _, _, safety = ev4
  assert not safety(CAR.KIA_EV6) & (8192 | 16384)
