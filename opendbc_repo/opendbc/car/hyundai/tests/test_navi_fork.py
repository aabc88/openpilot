from types import SimpleNamespace

import pytest

from opendbc.car import Bus, structs
from opendbc.car.hyundai.interface import CarInterface
from opendbc.car.hyundai.navi_fork import ForkObserver, SEC
from opendbc.car.hyundai.navi_profiles import LEGACY_FORK, profile_for
from opendbc.car.hyundai.tests.test_speed_camera import _make_real_canfd_navi
from opendbc.car.hyundai.values import CAR
from opendbc.car.interfaces import CarInterfaceBase, get_torque_params
from opendbc.car.selected_car import get_selected_car_platform


P = LEGACY_FORK


def frame(addr, value, bus=0):
  return addr, value.to_bytes(8, "little"), bus


def live():
  return [frame(P.hda, 2), frame(P.position, 12)]


def fork(offset=500, reverse=False):
  # Two branches of the same junction. SEGMENT carries road attributes in B4, STUB in B6.
  angles, roads = ((-7, 2), (0x15, 0x25)) if reverse else ((2, -7), (0x25, 0x15))
  path = offset | (P.path << 13)
  return [
    frame(P.segment, path | (1 << 22) | (roads[0] << 32)),
    frame(P.alt_segment, offset | (P.alt_path << 13) | (roads[1] << 32)),
    frame(P.stub, path | (169 << 24) | (1 << 35) | ((angles[0] & 255) << 40) | (roads[0] << 48)),
    frame(P.stub, path | (1 << 21) | (73 << 24) | (1 << 35) | ((angles[1] & 255) << 40) | (roads[1] << 48)),
  ]


def step(observer, frames, now=SEC, **overrides):
  opts = dict(bus=0, speed=20, distance=0, driving=True, valid=True, explicit_tbt=False)
  opts.update(overrides)
  return observer.update([(now, live() + frames)], **opts)


def test_profile_manual_and_isolated(monkeypatch):
  pe, original = CAR.KIA_K8_HEV_PE, CAR.KIA_K8_HEV_1ST_GEN
  assert get_selected_car_platform(pe.config.car_docs[0].name) == pe
  assert get_selected_car_platform(original.config.car_docs[0].name) == original
  assert get_torque_params()[pe] == get_torque_params()[original]
  assert profile_for(pe).fork == P
  assert all(profile_for(car).fork is None for car in CAR if car != pe)
  for car in (original, pe):
    state, _ = _make_real_canfd_navi(monkeypatch, car)
    assert state.navi_fork is None
    state.op_params.get_bool.side_effect = lambda key: key == "VehicleNaviForkShadow"
    state._read_vehicle_navi_curve_params()
    assert (state.navi_fork is not None) == (car == pe)
    state.op_params.get_bool.side_effect = lambda key: False
    state._read_vehicle_navi_curve_params()
    assert state.navi_fork is None


@pytest.mark.parametrize("reverse", [False, True])
@pytest.mark.parametrize("order", [(0, 1, 2, 3), (3, 2, 1, 0), (1, 0, 3, 2)])
def test_fork_burst(reverse, order):
  obs = ForkObserver(P)
  parts = fork(reverse=reverse)
  got = step(obs, [parts[i] for i in order])
  assert got.side == ("left" if reverse else "right")
  assert got.distance == 500 and abs(got.delta) == 12.65625
  assert obs.transition(got)
  assert obs.transition(step(obs, [], 2 * SEC, distance=15)) is None


@pytest.mark.parametrize("missing", range(4))
def test_partial_never_fires(missing):
  parts = fork()
  parts.pop(missing)
  assert step(ForkObserver(P), parts) is None


@pytest.mark.parametrize("opts", [dict(valid=False), dict(driving=False), dict(explicit_tbt=True), dict(distance=float("nan"))])
def test_invalid_state_clears(opts):
  obs = ForkObserver(P)
  assert step(obs, fork())
  assert step(obs, [], 2 * SEC, **opts) is None
  assert step(obs, [], 3 * SEC) is None


@pytest.mark.parametrize("invalid", [
  frame(P.segment, 8 << 13), frame(P.segment, 2 << 22), frame(P.segment, (1 << 22) | (9 << 13)),
  frame(P.segment, 8191 | (1 << 22) | (8 << 13)), frame(P.position, 511 << 21),
  frame(P.hda, 7), (P.stub, bytes(7), 0), frame(P.stub, (8 << 13) | (169 << 24)),
])
def test_reset_inside_burst_never_restores_previous_route(invalid):
  obs = ForkObserver(P)
  assert step(obs, fork())
  assert step(obs, [invalid, fork()[0]], 2 * SEC) is None
  assert step(obs, [], 3 * SEC) is None


def test_distance_order_timeouts_and_parking():
  obs = ForkObserver(P)
  assert step(obs, fork(1800) + fork(150, True), speed=0) is None
  assert step(obs, [], 2 * SEC, speed=3.9) is None
  assert step(obs, [], 3 * SEC, distance=15).side == "left"
  assert step(obs, [], 4 * SEC, distance=181).side == "right"
  assert step(obs, [], 5 * SEC, distance=0) is None
  assert step(obs, fork(), 6 * SEC)
  assert step(obs, [], 8 * SEC) is None


def test_wrong_bus_padding_conflict_and_mismatched_metadata():
  obs = ForkObserver(P)
  assert step(obs, [(a, b, 1) for a, b, _ in fork()]) is None
  invalid = fork()
  invalid[1] = frame(P.alt_segment, 500 | (9 << 13) | (0x25 << 32))
  assert step(obs, invalid, 2 * SEC) is None
  assert step(obs, fork(), 3 * SEC)
  stamp = obs.route
  assert step(obs, [(P.segment, bytes([255]) * 8, 0)], 4 * SEC)
  assert stamp == obs.route
  assert step(obs, fork(reverse=True), 5 * SEC) is None


def test_profile_radii_are_not_swapped():
  obs = ForkObserver(P)
  def curve(addr, path, code):
    return frame(addr, 560 | path << 13 | 20 << 23 | code << 33 | 1 << 53)
  got = step(obs, fork() + [curve(P.alt_curve, 9, 454), curve(P.curve, 8, 471), curve(P.curve, 9, 500)])
  assert (got.selected_radius, got.other_radius) == (-152.0, -216.6)


def test_interface_logs_without_modifying_car_state(monkeypatch):
  state = structs.CarState(canValid=True, vEgo=18, gearShifter="drive", vehicleNaviTurnSource=2, vehicleNaviTurnDistance=94)
  def snapshot():
    result = state.to_bytes()
    state.clear_write_flag()
    return result
  before = snapshot()
  monkeypatch.setattr(CarInterfaceBase, "update", lambda self, packets: state)
  ci = CarInterface.__new__(CarInterface)
  ci.CS = SimpleNamespace(navi_fork=None, totalDistance=0)
  ci.can_parsers = {Bus.pt: SimpleNamespace(bus=0)}
  packets = [(SEC, live() + fork())]
  assert ci.update(packets) is state
  assert snapshot() == before
  ci.CS.navi_fork = ForkObserver(P)
  assert ci.update(packets) is state
  assert snapshot() == before
  assert ci.CS.navi_fork.reported[1] == "right"
