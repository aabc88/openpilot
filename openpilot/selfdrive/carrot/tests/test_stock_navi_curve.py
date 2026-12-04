"""K8 stock navigation curvature constraints replayed using their wire formats."""

from math import sqrt

import pytest

from openpilot.selfdrive.carrot.stock_navi_curve import PROFILE, ROAD, SEGMENT, STUB, StockNaviCurve
from openpilot.selfdrive.carrot.tests.test_stock_curve_forks import stub


SECOND = 1_000_000_000
STEP = SECOND // 10


def wire(offset, *, path=8, kind=0, span=0, code=0, state=0):
  bits = offset | (path << 13) | (state << 22) | (span << 23) | (code << 33) | (kind << 53)
  return bits.to_bytes(8, 'little')


def road(link, fork=0):
  return bytes([link | (fork << 3)]) + bytes(7)


def cap(curves, now=0, **options):
  defaults = dict(enabled=True, sensitivity=1., decel_rate=1.7, minimum_kph=30., speed_ratio=1.)
  return curves.speed_cap(now, **(defaults | options))


def begin(link=1, fork=0, state=None, speed=20):
  curves = StockNaviCurve()
  curves.update_motion(0, speed, True)
  if state is not None:
    curves.update_frame(0, SEGMENT, 0, wire(0, state=state))
  curves.update_frame(0, ROAD, 0, road(link, fork))
  return curves


def profile(curves, offset, *, now=0, code=494, span=60, path=8, bus=0):
  curves.update_frame(now, PROFILE, bus, wire(offset, kind=1, code=code, span=span // 2, path=path))


def chain(curves, start=100, *, now=0, **kwargs):
  profile(curves, start, now=now, **kwargs)
  profile(curves, start + 60, now=now, **kwargs)


@pytest.mark.parametrize('link', [1, 2, 3, 5])
@pytest.mark.parametrize('code', [494, 528])
@pytest.mark.parametrize('state', [None, 0, 1])
def test_current_path_contiguous_sections_on_unambiguous_road(link, code, state):
  curves = begin(link=link, state=state)
  chain(curves, code=code)
  target = sqrt(1.9 * 64.6)
  assert cap(curves) == pytest.approx(3.6 * sqrt(target**2 + 1.6 * (100 - 3 * target)))
  assert cap(curves, decel_rate=.8) == cap(curves)
  assert cap(curves, decel_rate=.6) < cap(curves)
  assert cap(curves, enabled=False) is None


@pytest.mark.parametrize('link,fork', [(5, 1), (1, 2), (2, 1), (0, 0), (6, 0)])
def test_ambiguous_road_discards_sections_at_reception(link, fork):
  curves = begin(link, fork)
  chain(curves)
  assert cap(curves) is None
  curves.update_frame(0, ROAD, 0, road(5))
  assert cap(curves) is None


@pytest.mark.parametrize('offset,code,path,bus,span', [
  (100, 494, 8, 0, 60), (103, 494, 8, 0, 60), (120, 494, 8, 0, 60),
  (175, 494, 8, 0, 60), (160, 528, 8, 0, 60), (160, 430, 8, 0, 60),
  (160, 511, 8, 0, 60), (160, 0, 8, 0, 60), (160, 1023, 8, 0, 60),
  (160, 494, 9, 0, 60), (160, 494, 8, 2, 60), (160, 494, 8, 0, 8),
])
def test_single_stations_copies_and_incompatible_neighbours_are_inert(offset, code, path, bus, span):
  curves = begin()
  profile(curves, 100)
  profile(curves, offset, code=code, path=path, bus=bus, span=span)
  assert cap(curves) is None


def test_three_repeated_wire_copies_cannot_correlate_as_a_second_station():
  curves = begin(speed=50)
  for t in (0, STEP, STEP * 2):
    curves.update_motion(t, 50, True)
    profile(curves, 100, now=t, span=10)
  assert cap(curves, STEP * 2) is None


def test_distant_confirmed_sections_stay_pending_until_we_approach_then_expire_at_curve_end():
  curves = begin()
  chain(curves, 900)
  assert cap(curves) > 100
  for i in range(1, 511):
    curves.update_motion(i * STEP, 20, True)
    curves.update_frame(i * STEP, ROAD, 0, road(1))
    if i == 400:
      assert 50 < cap(curves, i * STEP) < 60
    if i == 487:
      assert cap(curves, i * STEP) == pytest.approx(3.6 * sqrt(64.6 * 1.9))
  assert cap(curves, 510 * STEP) is None


def test_sensitivity_cluster_ratio_and_floor_share_vturn_speed_convention():
  curves = begin()
  chain(curves, 0)
  assert cap(curves, sensitivity=2) == pytest.approx(30.)
  assert cap(curves, speed_ratio=.9) == pytest.approx(3.6 * sqrt(1.9 * 64.6) / .9)
  assert cap(curves, speed_ratio=.9, minimum_kph=55) == pytest.approx(55.)
  assert cap(curves, speed_ratio=0.) == cap(curves)
  assert cap(curves, sensitivity=.1) == cap(curves, sensitivity=.5)
  for k in ('sensitivity', 'speed_ratio', 'minimum_kph', 'decel_rate'):
    assert cap(curves, **{k: float('nan')}) is None


def test_route_reset_invalid_replacement_and_motion_gap_require_fresh_sections():
  curves = begin(state=1)
  chain(curves)
  assert cap(curves) is not None
  curves.update_frame(0, SEGMENT, 0, wire(0, path=0, state=2))
  chain(curves, 110)
  assert cap(curves) is None
  curves.update_frame(0, SEGMENT, 0, wire(0, state=1))
  assert cap(curves) is None
  chain(curves, 120)
  assert cap(curves) is not None
  profile(curves, 120, code=511)
  assert cap(curves) is None
  chain(curves, 250)
  assert cap(curves) is not None
  curves.update_motion(2 * SECOND, 20., True)
  curves.update_frame(2 * SECOND, ROAD, 0, road(1))
  assert cap(curves, 2 * SECOND) is None


def test_fork_withdraws_downstream_geometry_and_no_rearm_on_unchanged_mainline():
  curves = begin(state=1)
  chain(curves)
  assert cap(curves) is not None
  curves.update_frame(0, STUB, 0, stub(40, 169))
  for i in range(1, 31):
    now = i * STEP
    curves.update_motion(now, 20., True)
    curves.update_frame(now, ROAD, 0, road(1))
    if i == 5:
      curves.update_frame(now, STUB, 0, stub(30, 73))
      assert cap(curves, now) is None
  chain(curves, 100, now=now)
  curves.update_frame(now, SEGMENT, 0, wire(0, state=1))
  assert cap(curves, now) is None
  curves.update_frame(now, SEGMENT, 0, wire(0, state=2, path=0))
  curves.update_frame(now, SEGMENT, 0, wire(0, state=1))
  chain(curves, 120, now=now)
  assert cap(curves, now) is not None


def test_unresolved_fork_expires_only_after_original_horizon_and_needs_new_rows():
  curves = begin(state=1)
  curves.update_frame(0, STUB, 0, stub(15, 169))
  for i in range(1, 16):
    now = i * STEP
    curves.update_motion(now, 20., True)
    if i == 5:
      curves.update_frame(now, STUB, 0, stub(5, 73))
  chain(curves, now=now)
  assert cap(curves, now) is None
  curves.update_motion(now, 20., False)
  now += SECOND
  curves.update_motion(now, 20., True)
  curves.update_frame(now, ROAD, 0, road(1))
  curves.update_frame(now, SEGMENT, 0, wire(0, state=1))
  chain(curves, 120, now=now)
  assert cap(curves, now) is None
  now += 241 * SECOND
  curves.update_motion(now, 20., True)
  curves.update_frame(now, ROAD, 0, road(1))
  assert cap(curves, now) is None
  chain(curves, 140, now=now)
  assert cap(curves, now) is not None


@pytest.mark.parametrize('bad_code,bad_span', [(511, 40), (0, 40), (494, 24)])
def test_contradictory_geometry_inside_a_section_breaks_adjacent_evidence(bad_code, bad_span):
  curves = begin()
  chain(curves)
  assert cap(curves) is not None
  profile(curves, 125, code=bad_code, span=bad_span)
  assert cap(curves) is None



def test_long_conflicting_interval_covers_every_overlapping_pair():
  curves = begin()
  chain(curves, 160)
  assert cap(curves) is not None
  profile(curves, 100, span=190, code=480)
  assert cap(curves) is None
