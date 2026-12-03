import pytest

from openpilot.selfdrive.carrot.stock_navi_ramp import BRANCH_PROFILE, PROFILE, ROAD, SEGMENT, STUB, StockNaviRamp
from openpilot.selfdrive.carrot.tests.test_stock_curve_forks import stub
from openpilot.selfdrive.carrot.tests.test_stock_navi_curve_preview import cap as curve_cap
from openpilot.selfdrive.carrot.tests.test_stock_navi_ramp import SECOND, road, wire


STEP = SECOND // 10


def cap(preview, *, now=0, enabled=True, floor=30.):
  return curve_cap(preview, now=now, enabled=False, ramp_enabled=enabled, floor=floor)


def on_road(state=0, link=2, fork=0, speed=20.):
  preview = StockNaviRamp()
  preview.update_motion(0, speed, True)
  preview.update_frame(0, ROAD, 0, road(link, fork))
  preview.update_frame(0, SEGMENT, 0, wire(0, state=state))
  return preview


def profile(offset, *, path, code=494, span_m=250):
  return wire(offset, kind=1, code=code, span=span_m // 2, path=path)


def publish(preview, now, address, data, *, speed=20., bus=0):
  preview.update_motion(now, speed, True)
  preview.update_frame(now, address, bus, data)


def test_live_toggle_changes_select_only_enabled_curves_and_take_the_lower_speed():
  preview = on_road(state=1)
  # Gentle current-path bend 150 m away and a tighter re-confirmed bend just ahead.
  preview.update_frame(0, PROFILE, 0, profile(150, path=8, code=470, span_m=50))
  preview.update_frame(0, BRANCH_PROFILE, 0, profile(50, path=9))
  publish(preview, STEP, PROFILE, profile(48, path=8))
  general = curve_cap(preview, now=STEP)
  ramp = cap(preview, now=STEP)
  assert 0 < ramp < general
  assert curve_cap(preview, now=STEP, enabled=True, ramp_enabled=True) == ramp
  assert curve_cap(preview, now=STEP, enabled=True, ramp_enabled=False) == general
  assert curve_cap(preview, now=STEP, enabled=False, ramp_enabled=True) == ramp
  assert curve_cap(preview, now=STEP, enabled=False, ramp_enabled=False) is None


@pytest.mark.parametrize('state', [0, 1])
@pytest.mark.parametrize('code', [494, 528])
def test_preview_reconfirms_both_signed_bends_on_the_current_ramp(state, code):
  preview = on_road(state)
  preview.update_frame(0, BRANCH_PROFILE, 0, profile(200, path=9, code=code))
  assert cap(preview) is None
  publish(preview, STEP, PROFILE, profile(198, path=8, code=code))
  first = cap(preview, now=STEP)
  assert first is not None
  assert curve_cap(preview, now=STEP) is None
  assert cap(preview, now=STEP, enabled=False) is None
  assert cap(preview, now=STEP, floor=100.) >= 100.
  for i in range(2, 21):
    preview.update_motion(i * STEP, 20., True)
    preview.update_frame(i * STEP, ROAD, 0, road(2))
  assert 0 < cap(preview, now=20 * STEP) < first


def test_parent_must_follow_the_child_on_the_correct_paths():
  preview = on_road()
  preview.update_frame(0, PROFILE, 0, profile(200, path=8))
  publish(preview, STEP, BRANCH_PROFILE, profile(198, path=9))
  publish(preview, 2 * STEP, BRANCH_PROFILE, profile(196, path=9))
  assert cap(preview, now=2 * STEP) is None


@pytest.mark.parametrize('replacement', [
  profile(196, path=8, code=528),
  profile(196, path=8, span_m=180),
])
def test_fresh_conflicting_current_path_profile_withdraws_the_previous_cap(replacement):
  preview = on_road()
  preview.update_frame(0, BRANCH_PROFILE, 0, profile(200, path=9))
  publish(preview, STEP, PROFILE, profile(198, path=8))
  assert cap(preview, now=STEP) is not None
  publish(preview, 2 * STEP, PROFILE, replacement)
  assert cap(preview, now=2 * STEP) is None


@pytest.mark.parametrize('replacement', [
  profile(198, path=9, code=511),
  profile(198, path=9, code=528),
  profile(198, path=9, span_m=180),
])
def test_replaced_child_cannot_confirm_a_later_parent(replacement):
  preview = on_road()
  preview.update_frame(0, BRANCH_PROFILE, 0, profile(200, path=9))
  publish(preview, STEP, BRANCH_PROFILE, replacement)
  publish(preview, 2 * STEP, PROFILE, profile(196, path=8))
  assert cap(preview, now=2 * STEP) is None


@pytest.mark.parametrize('address,child,bus', [
  (BRANCH_PROFILE, profile(200, path=9), 1),
  (BRANCH_PROFILE, profile(200, path=9)[:-1], 0),
  (BRANCH_PROFILE, bytes([255]) * 8, 0),
  (BRANCH_PROFILE, profile(200, path=8), 0),
  (PROFILE, profile(200, path=9), 0),
  (BRANCH_PROFILE, profile(200, path=9, code=528), 0),
  (BRANCH_PROFILE, profile(200, path=9, span_m=248), 0),
  (BRANCH_PROFILE, profile(236, path=9), 0),
])
def test_invalid_or_mismatched_child_evidence_does_not_confirm(address, child, bus):
  preview = on_road()
  preview.update_frame(0, address, bus, child)
  publish(preview, STEP, PROFILE, profile(198, path=8))
  assert cap(preview, now=STEP) is None


@pytest.mark.parametrize('link,fork', [(1, 0), (1, 2), (2, 2), (3, 0)])
def test_matching_pair_on_the_mainline_or_at_an_open_fork_cannot_confirm(link, fork):
  preview = on_road(link=link, fork=fork)
  preview.update_frame(0, BRANCH_PROFILE, 0, profile(200, path=9))
  publish(preview, STEP, PROFILE, profile(198, path=8))
  assert cap(preview, now=STEP) is None
  publish(preview, 2 * STEP, ROAD, road(2))
  assert cap(preview, now=2 * STEP) is None


@pytest.mark.parametrize('offset,code,span', [(510, 494, 250), (200, 470, 250), (200, 494, 60), (200, 494, 510)])
def test_only_nearby_sustained_sharp_curves_qualify(offset, code, span):
  preview = on_road()
  preview.update_frame(0, BRANCH_PROFILE, 0, profile(offset, path=9, code=code, span_m=span))
  publish(preview, STEP, PROFILE, profile(offset - 2, path=8, code=code, span_m=span))
  assert cap(preview, now=STEP) is None


@pytest.mark.parametrize('late', [False, True])
def test_unresolved_fork_before_the_curve_blocks_even_if_reported_after_the_parent(late):
  preview = on_road()
  preview.update_frame(0, BRANCH_PROFILE, 0, profile(200, path=9))
  if late:
    publish(preview, STEP, PROFILE, profile(198, path=8))
    assert cap(preview, now=STEP) is not None
  publish(preview, 2 * STEP, STUB, stub(76, 169))
  publish(preview, 6 * STEP, STUB, stub(68, 73))
  publish(preview, 7 * STEP, PROFILE, profile(186, path=8))
  assert cap(preview, now=7 * STEP) is None
  for i in range(8, 51):
    publish(preview, i * STEP, ROAD, road(2))
  assert cap(preview, now=50 * STEP) is None


def test_inside_fork_clips_the_usable_part_of_the_curve():
  preview = on_road()
  preview.update_frame(0, BRANCH_PROFILE, 0, profile(50, path=9))
  publish(preview, STEP, PROFILE, profile(48, path=8))
  publish(preview, 2 * STEP, STUB, stub(96, 169))
  publish(preview, 6 * STEP, STUB, stub(88, 73))
  assert cap(preview, now=6 * STEP) is not None
  for i in range(7, 51):
    publish(preview, i * STEP, ROAD, road(2))
  assert cap(preview, now=50 * STEP) is None


def test_gap_in_odometry_discards_prior_geometry():
  preview = on_road()
  preview.update_frame(0, BRANCH_PROFILE, 0, profile(200, path=9))
  t = 3 * SECOND
  preview.update_motion(t, 20., True)
  preview.update_frame(t, ROAD, 0, road(2))
  preview.update_frame(t, SEGMENT, 0, wire(0, state=0))
  publish(preview, t + STEP, PROFILE, profile(198, path=8))
  assert cap(preview, now=t + STEP) is None


def test_brief_horizon_refresh_requires_another_parent_even_if_the_curve_was_confirmed():
  preview = on_road()
  preview.update_frame(0, BRANCH_PROFILE, 0, profile(200, path=9))
  publish(preview, STEP, PROFILE, profile(198, path=8))
  assert cap(preview, now=STEP) is not None
  publish(preview, 2 * STEP, SEGMENT, wire(0, state=2, path=0))
  publish(preview, 3 * STEP, SEGMENT, wire(0, state=0))
  assert cap(preview, now=3 * STEP) is None
  publish(preview, 4 * STEP, PROFILE, profile(192, path=8))
  assert cap(preview, now=4 * STEP) is not None


def test_changing_route_state_discards_evidence_from_the_previous_route():
  preview = on_road()
  preview.update_frame(0, BRANCH_PROFILE, 0, profile(200, path=9))
  publish(preview, STEP, SEGMENT, wire(0, state=1))
  publish(preview, 2 * STEP, PROFILE, profile(196, path=8))
  assert cap(preview, now=2 * STEP) is None


def test_stale_road_at_parent_reception_needs_another_parent():
  preview = on_road()
  preview.update_frame(0, BRANCH_PROFILE, 0, profile(200, path=9))
  for i in range(1, 23):
    preview.update_motion(i * STEP, 20., True)
  preview.update_frame(22 * STEP, PROFILE, 0, profile(156, path=8))
  publish(preview, 23 * STEP, ROAD, road(2))
  assert cap(preview, now=23 * STEP) is None


@pytest.mark.parametrize('via_refresh', [False, True])
def test_fresh_status_after_route_timeout_does_not_revive_old_geometry(via_refresh):
  preview = on_road(speed=5.)
  preview.update_frame(0, BRANCH_PROFILE, 0, profile(705, path=9))
  for i in range(1, 911):
    publish(preview, i * STEP, ROAD, road(2), speed=5.)
  now = 910 * STEP
  preview.update_frame(now, PROFILE, 0, profile(250, path=8))
  assert cap(preview, now=now) is None
  if via_refresh:
    preview.update_frame(now, SEGMENT, 0, wire(0, state=2, path=0))
    now += STEP
    preview.update_motion(now, 5., True)
  preview.update_frame(now, SEGMENT, 0, wire(0, state=0))
  publish(preview, now + STEP, PROFILE, profile(249, path=8), speed=5.)
  assert cap(preview, now=now + STEP) is None


def test_expired_child_evidence_cannot_be_reused_after_a_fresh_route_report():
  preview = on_road(speed=5.)
  preview.update_frame(0, BRANCH_PROFILE, 0, profile(1450, path=9))
  for i in range(1, 2411):
    now = i * STEP
    preview.update_motion(now, 5., True)
    if i % 10 == 0:
      preview.update_frame(now, ROAD, 0, road(2))
  preview.update_frame(now, SEGMENT, 0, wire(0, state=0))
  preview.update_frame(now, PROFILE, 0, profile(245, path=8))
  assert cap(preview, now=now) is None
