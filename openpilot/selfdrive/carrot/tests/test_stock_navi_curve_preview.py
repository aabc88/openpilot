from math import nan

import pytest

from openpilot.selfdrive.carrot.stock_navi_ramp import PROFILE, ROAD, SEGMENT, StockNaviRamp
from openpilot.selfdrive.carrot.tests.test_stock_navi_ramp import SECOND, road, snapshot, wire


def new_preview(*, state=1, link=1):
  preview = StockNaviRamp()
  preview.update_motion(0, 24., True)
  preview.update_frame(0, SEGMENT, 0, wire(0, state=state))
  preview.update_frame(0, ROAD, 0, road(link))
  return preview


def curve(preview, offset, *, code=470, span=22, path=8, now=0, bus=0):
  preview.update_frame(now, PROFILE, bus, wire(offset, kind=1, code=code, span=span, path=path))


def cap(preview, *, now=0, shadow=None, enabled=True, ramp_enabled=False, decel=1.7, floor=30.):
  return preview.preview_speed_cap(now, shadow or {}, enabled=enabled, ramp_enabled=ramp_enabled, decel_rate=decel, minimum_kph=floor)


@pytest.mark.parametrize('link', [1, 2, 3])
@pytest.mark.parametrize('code', [470, 552])
def test_same_path_left_and_right_on_unbranched_roads_without_turn_evidence(link, code):
  preview = new_preview(link=link)
  curve(preview, 150, code=code)
  far = cap(preview)
  assert far == pytest.approx(cap(preview, decel=.8))
  for step in range(1, 48):
    now = step * SECOND // 10
    preview.update_motion(now, 24., True)
    preview.update_frame(now, ROAD, 0, road(link))
  near = cap(preview, now=now)
  assert 60 < near < far < 100
  assert cap(preview, now=now, enabled=False) is None


@pytest.mark.parametrize('state,link,offset,code,span,path,bus', [
  (0, 1, 140, 470, 22, 8, 0), (1, 5, 140, 470, 22, 8, 0),
  (1, 1, 550, 470, 22, 8, 0), (1, 1, 140, 511, 22, 8, 0),
  (1, 1, 140, 1023, 22, 8, 0), (1, 1, 140, 470, 4, 8, 0),
  (1, 1, 140, 470, 22, 9, 0), (1, 1, 140, 470, 22, 8, 2),
])
def test_bad_state_or_irrelevant_profile_cannot_set_a_cap(state, link, offset, code, span, path, bus):
  preview = new_preview(state=state, link=link)
  curve(preview, offset, code=code, span=span, path=path, bus=bus)
  assert cap(preview) is None


@pytest.mark.parametrize('start_code', [485, 537])
def test_tight_curves_need_a_distinct_consistent_point(start_code):
  preview = new_preview()
  curve(preview, 100, code=start_code)
  curve(preview, 101, code=start_code)
  curve(preview, 130, code=2*511 - start_code)
  assert cap(preview) is None
  curve(preview, 145, code=start_code)
  assert cap(preview) is not None


def test_respects_speed_floor_before_calculating_the_approach_envelope():
  preview = new_preview()
  curve(preview, 0)
  assert cap(preview, floor=75.) == 75.
  assert cap(preview, floor=nan) is None
  assert cap(preview, decel=nan) is None


def test_fork_fence_and_link_transition_prevent_mixing_old_geometry_with_new_path():
  preview = new_preview()
  curve(preview, 0)
  curve(preview, 150)
  before_fork = cap(preview, shadow=snapshot(175))
  assert before_fork == pytest.approx(cap(preview))
  assert before_fork is not None
  preview = new_preview()
  curve(preview, 150)
  assert cap(preview, shadow=snapshot(175)) is None  # spans beyond the fork
  assert cap(preview, shadow=snapshot(225)) is None  # farther candidates do not lift the fence
  assert cap(preview) is None  # the fork remains after stubs expire
  preview.update_frame(0, ROAD, 0, road(1, 2))
  curve(preview, 180)
  assert cap(preview) is None


def advance(preview, steps, link=1, fork=0):
  start = preview._motion[-1].ns
  for step in range(1, steps + 1):
    now = start + step * SECOND // 10
    preview.update_motion(now, 24., True)
    preview.update_frame(now, ROAD, 0, road(link, fork))
  return now


def test_passed_fork_blocks_late_curves_and_active_heartbeats_until_new_route():
  preview = new_preview()
  assert cap(preview, shadow=snapshot(30), enabled=False) is None
  now = advance(preview, 14)
  assert cap(preview, now=now, shadow=snapshot(0), enabled=False) is None
  assert not preview.preview_missed_fork
  now = advance(preview, 1)
  assert cap(preview, now=now, enabled=False) is None
  assert preview.preview_missed_fork
  preview.update_frame(now, SEGMENT, 0, wire(2000, state=1))
  curve(preview, 150, now=now)
  assert cap(preview, now=now) is None

  preview.update_motion(now, 24., False)
  now += SECOND
  preview.update_motion(now, 24., True)
  preview.update_frame(now, ROAD, 0, road(1))
  preview.update_frame(now, SEGMENT, 0, wire(0, state=1))
  curve(preview, 150, now=now)
  assert cap(preview, now=now) is None
  assert preview.preview_missed_fork

  preview.update_frame(now, SEGMENT, 0, wire(0, state=2, path=0))
  preview.update_frame(now, SEGMENT, 0, wire(0, state=1))
  assert not preview.preview_missed_fork
  assert cap(preview, now=now) is None
  curve(preview, 150, now=now)
  assert cap(preview, now=now) is not None


@pytest.mark.parametrize('approach,fork', [(0, 1), (1, 2)])
def test_confirmed_ramp_entry_releases_fence_without_rearming_from_same_stub(approach, fork):
  preview = new_preview()
  curve(preview, 15)
  assert cap(preview, shadow=snapshot(30)) is None
  advance(preview, 10, approach, fork)
  now = advance(preview, 1, 2, 2)
  now = advance(preview, 1, 2)
  assert cap(preview, now=now, shadow=snapshot(1.2)) is None
  curve(preview, 150, now=now)
  assert cap(preview, now=now, shadow=snapshot(1.2)) is not None
  now = advance(preview, 4, 2)
  assert cap(preview, now=now) is not None
  assert not preview.preview_missed_fork


@pytest.mark.parametrize('state,path', [(0,8), (2,0), (3,8)])
def test_route_reset_and_invalid_status_clear_even_if_active_state_returns(state, path):
  preview = new_preview()
  curve(preview, 150)
  assert cap(preview) is not None
  preview.update_frame(0, SEGMENT, 0, wire(0, state=state, path=path))
  preview.update_frame(0, SEGMENT, 0, wire(0, state=1))
  assert cap(preview) is None


def test_stale_motion_and_road_release_without_a_cached_cap():
  preview = new_preview()
  curve(preview, 150)
  assert cap(preview, now=SECOND//3) is None
  for step in range(1, 24):
    now = step * SECOND // 10
    preview.update_motion(now, 24., True)
  assert cap(preview, now=now) is None
  preview.update_frame(now, ROAD, 0, road(1))
  assert cap(preview, now=now) is None
