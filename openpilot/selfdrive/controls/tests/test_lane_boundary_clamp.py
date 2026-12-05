from types import SimpleNamespace

import numpy as np
import pytest

from openpilot.selfdrive.controls.lib.lane_boundary_clamp import LaneBoundaryClamp, clamp_maneuver_active
from openpilot.selfdrive.controls.lib.lane_boundary_profiles import ClampProfile, VEHICLE_PROFILES


K8 = "KIA_K8_HEV_PE"
START = 10_000_000_000
FRAME = 50_000_000  # 20 Hz model output


def trajectory(x, y):
  return SimpleNamespace(x=x.copy(), y=np.broadcast_to(y, x.shape).copy(), z=np.zeros_like(x), t=x / 10)


def scene(path_y=0., left=-1.8, right=1.8, *, probs=(.95, .95), edge_y=(-4., 4.), edge_std=(1., 1.)):
  x = np.linspace(0., 80., 33)
  model = SimpleNamespace(
    position=trajectory(x, path_y),
    laneLines=[trajectory(x, y) for y in (-5., left, right, 5.)],
    laneLineProbs=[0., *probs, 0.], laneLineStds=[1., .05, .05, 1.],
    roadEdges=[trajectory(x, y) for y in edge_y], roadEdgeStds=list(edge_std),
  )
  return model, np.column_stack((x, model.position.y, np.linspace(-1., 2., 33)))


def gate(now, *, age=0, active=True, changing=False):
  return {"active": active, "lane_changing": changing, "model_time_ns": now - age, "now_ns": now}


def offsets(clamp, model, speed=10., *, start=START, frames=21, **kwargs):
  return np.array([clamp.curvature_offset(model, speed, **gate(start + i * FRAME, **kwargs)) for i in range(frames)])


def y_at(path, x):
  return np.interp(x, path[:, 0], path[:, 1])


def test_vehicle_scope_and_missing_or_disabled_setting():
  assert LaneBoundaryClamp.for_vehicle("KIA_K8_HEV_1ST_GEN", {"ClampEnable": True}) is None
  assert LaneBoundaryClamp.for_vehicle("UNREGISTERED", {"ClampEnable": True}) is None
  assert LaneBoundaryClamp.for_vehicle("UNREGISTERED", {}) is None
  assert LaneBoundaryClamp.for_vehicle("", {}) is None
  model, path = scene(path_y=1.6)
  for params in ({}, {"ClampEnable": False}):
    clamp = LaneBoundaryClamp.for_vehicle(K8, params)
    assert clamp is not None
    np.testing.assert_array_equal(clamp.apply_path(model, path, 10., **gate(START)), path)
    assert not np.any(offsets(clamp, model))


def test_new_vehicle_profile_wins_over_prepopulated_global_defaults_until_manual_override(monkeypatch):
  fingerprint = "TEST_CAR"
  monkeypatch.setitem(VEHICLE_PROFILES, fingerprint, ClampProfile(lane_cm=115, edge_cm=90, steer_gain_tenths=5))
  # A running manager can already have installed all three defaults before this car is registered.
  params = {"ClampEnable": True, "ClampMinDistLane": 135, "ClampMinDistEdge": 115, "ClampSteerGain": 10}
  model, path = scene(path_y=.9)
  clamp = LaneBoundaryClamp.for_vehicle(fingerprint, params)
  assert clamp is not None
  assert y_at(clamp.apply_path(model, path, 10., **gate(START)), 10.) == pytest.approx(.65)
  profile_offset = offsets(clamp, model, frames=40)[-1]
  assert profile_offset == pytest.approx(2 * (.65 - .9) * .5 / 10.**2)
  edge_model, edge_path = scene(path_y=1.05, probs=(0., 0.), edge_y=(-4., 1.8), edge_std=(1., .1))
  tick = START + 2_000_000_000
  assert y_at(clamp.apply_path(edge_model, edge_path, 10., **gate(tick)), 10.) == pytest.approx(1.8 - .04 - .90)

  params["ClampCustomTuning"] = True
  custom = tick + 300_000_000
  assert y_at(clamp.apply_path(model, path, 10., **gate(custom)), 10.) == pytest.approx(.45)
  assert abs(offsets(clamp, model, start=custom, frames=40)[-1]) > abs(profile_offset)
  edge_tick = custom + 2_000_000_000
  assert y_at(clamp.apply_path(edge_model, edge_path, 10., **gate(edge_tick)), 10.) == pytest.approx(1.8 - .04 - 1.15)
  params["ClampCustomTuning"] = False
  assert y_at(clamp.apply_path(model, path, 10., **gate(edge_tick + 300_000_000)), 10.) == pytest.approx(.65)


@pytest.mark.parametrize(("side", "correction_sign"), [(-1, 1), (1, -1)])
def test_boundary_pushes_only_violating_points_toward_lane_interior(side, correction_sign):
  # Model y is positive to the right. Left intrusion needs a positive (right) curvature correction.
  model, path = scene(path_y=side * np.minimum(np.linspace(0., 8., 33), 1.6))
  original = path.copy()
  clamp = LaneBoundaryClamp(K8, {"ClampEnable": True})
  corrected = clamp.apply_path(model, path, 10., **gate(START))
  np.testing.assert_array_equal(path, original)
  np.testing.assert_array_equal(corrected[:, (0, 2)], original[:, (0, 2)])
  delta = corrected[:, 1] - original[:, 1]
  assert np.all(delta * correction_sign >= 0.)
  assert np.any(delta * correction_sign > 0.)
  np.testing.assert_array_equal(delta[np.abs(original[:, 1]) <= .45], 0.)
  np.testing.assert_array_equal(delta[original[:, 0] >= 30.], 0.)
  values = offsets(clamp, model)
  assert values[0] == 0.
  assert values[-1] * correction_sign > 0.
  assert np.all(values * correction_sign >= 0.)
  assert np.max(np.abs(np.diff(values))) <= .01 * FRAME / 1e9 + 1e-12


def test_no_violation_never_recenters_the_path():
  model, path = scene(path_y=.30)
  clamp = LaneBoundaryClamp(K8, {"ClampEnable": True})
  np.testing.assert_array_equal(clamp.apply_path(model, path, 10., **gate(START)), path)
  assert not np.any(offsets(clamp, model))


def test_edge_fallback_requires_confidence_and_prefers_a_visible_lane_on_the_same_side():
  clamp = LaneBoundaryClamp(K8, {"ClampEnable": True})
  model, path = scene(path_y=.9, probs=(0., 0.), edge_y=(-4., 2.), edge_std=(1., .1))
  assert y_at(clamp.apply_path(model, path, 10., **gate(START)), 10.) == pytest.approx(2. - .4 * .1 - 1.15)
  model.roadEdgeStds[1] = .75
  np.testing.assert_array_equal(clamp.apply_path(model, path, 10., **gate(START + FRAME)), path)
  model.laneLineProbs[2] = .95
  model.roadEdgeStds[1] = .10
  assert y_at(clamp.apply_path(model, path, 10., **gate(START + 2 * FRAME)), 10.) == pytest.approx(1.8 - 1.35)


def test_lane_probability_hysteresis_both_entry_and_exit():
  model, path = scene(path_y=-.9, probs=(0., 0.))
  clamp = LaneBoundaryClamp(K8, {"ClampEnable": True})
  for i, (prob, expected_y) in enumerate(((.45, -.9), (.51, -.45), (.40, -.45), (.29, -.9), (.40, -.9))):
    model.laneLineProbs[1] = prob
    corrected = clamp.apply_path(model, path, 10., **gate(START + i * FRAME))
    assert y_at(corrected, 10.) == pytest.approx(expected_y)


@pytest.mark.parametrize("stds", [[1., .05], [1., .05, np.nan, 1.], [1., .05, -.1, 1.], [1., .05, .26, 1.]])
def test_uncertain_lane_falls_back_to_its_edge_even_with_high_model_probability(stds):
  model, path = scene(path_y=1.35, edge_y=(-4., 2.2), edge_std=(1., .1))
  model.laneLineStds = stds
  clamp = LaneBoundaryClamp(K8, {"ClampEnable": True})
  assert y_at(clamp.apply_path(model, path, 10., **gate(START)), 10.) == pytest.approx(2.2 - 1.15 - .04)
  model.roadEdgeStds[1] = .80
  assert not np.any(offsets(clamp, model, start=START + FRAME))


def test_widening_pair_of_lines_is_suppressed_but_a_single_observed_line_can_still_help():
  model, path = scene(path_y=.85)
  # Near the car the pair looks like a normal lane. Further ahead they diverge beyond six metres.
  model.laneLines[1].y[model.position.x >= 25.] = -4.5
  clamp = LaneBoundaryClamp(K8, {"ClampEnable": True})
  np.testing.assert_array_equal(clamp.apply_path(model, path, 10., **gate(START)), path)
  assert not np.any(offsets(clamp, model))
  model.laneLineProbs[1] = 0.
  single = START + 21 * FRAME
  assert y_at(clamp.apply_path(model, path, 10., **gate(single)), 10.) == pytest.approx(.45)
  assert offsets(clamp, model, start=single)[-1] < 0.


def test_one_sided_short_boundary_only_affects_supported_distances():
  model, path = scene(path_y=.85, probs=(0., .95))
  model.laneLines[2] = trajectory(np.array([15., 35.]), 1.8)
  clamp = LaneBoundaryClamp(K8, {"ClampEnable": True})
  corrected = clamp.apply_path(model, path, 10., **gate(START))
  inside = (path[:, 0] >= 15.) & (path[:, 0] < 30.)
  np.testing.assert_allclose(corrected[(path[:, 0] >= 15.) & (path[:, 0] <= 20.), 1], .45)
  assert np.all(corrected[inside, 1] < path[inside, 1])
  np.testing.assert_array_equal(corrected[~inside], path[~inside])
  # At 10 m/s the steering sample at 10 m is outside the measured boundary.
  assert not np.any(offsets(clamp, model))


def test_only_change_the_reachable_near_field_and_keep_the_full_path_shape():
  model, _ = scene(path_y=1.5)
  x = np.array([-5., -1., 0., .5, 2., 5., 10., 20., 25., 30., 35., 72.89])
  for lane in model.laneLines:
    lane.x = np.linspace(-10., 80., len(lane.x))
  path = np.column_stack((x, np.full_like(x, 1.5), x / 80.))
  clamp = LaneBoundaryClamp(K8, {"ClampEnable": True})
  corrected = clamp.apply_path(model, path, 10., **gate(START))
  np.testing.assert_array_equal(corrected[:, (0, 2)], path[:, (0, 2)])
  np.testing.assert_array_equal(corrected[(x <= 0) | (x >= 30)], path[(x <= 0) | (x >= 30)])
  shift = path[:, 1] - corrected[:, 1]
  # At 10 m/s the added curvature is capped at .015/m. The origin cannot jump.
  np.testing.assert_allclose(shift[(x > 0) & (x <= 5.)], .5 * .015 * x[(x > 0) & (x <= 5.)]**2)
  np.testing.assert_allclose(shift[(x == 10.) | (x == 20.)], .5)
  assert shift[x == 25.].item() == pytest.approx(.25)


@pytest.mark.parametrize("side", [-1, 1])
def test_outside_boundary_at_a_split_does_not_pull_car_back_across_marking(side):
  clamp = LaneBoundaryClamp(K8, {"ClampEnable": True, "ClampCustomTuning": True, "ClampSteerGain": 1})
  magnitudes = []
  path_shifts = []
  for i, distance_past_line in enumerate((0., .15, .31, 3.0)):
    model, path = scene(path_y=side * (1.8 + distance_past_line))
    start = START + i * 3_000_000_000
    corrected = clamp.apply_path(model, path, 10., **gate(start))
    values = offsets(clamp, model, start=start)
    if distance_past_line > .3:
      np.testing.assert_array_equal(corrected, path)
      assert not np.any(values)
    magnitudes.append(abs(values[-1]))
    path_shifts.append(abs(y_at(corrected, 10.) - y_at(path, 10.)))
  assert magnitudes[0] > magnitudes[1] > 0.
  np.testing.assert_allclose(path_shifts, [.50, .25, 0., 0.])


def test_tracked_branch_is_dropped_on_first_frame_outside_corridor():
  clamp = LaneBoundaryClamp(K8, {"ClampEnable": True})
  model, _ = scene(path_y=1.7)
  assert offsets(clamp, model)[-1] < 0.
  diverging, path = scene(path_y=2.4)
  now = gate(START + 21 * FRAME)
  assert clamp.curvature_offset(diverging, 10., **now) == 0.
  np.testing.assert_array_equal(clamp.apply_path(diverging, path, 10., **now), path)


@pytest.mark.parametrize("damage", ["no_lines", "nan_boundary", "nonmonotonic_x", "mismatched_sizes", "nan_position"])
def test_bad_geometry_never_carries_last_valid_geometry_forward(damage):
  model, path = scene(path_y=1.5, probs=(0., .95))
  clamp = LaneBoundaryClamp(K8, {"ClampEnable": True})
  assert offsets(clamp, model)[-1] < 0.
  if damage == "no_lines":
    model.laneLines = []
  elif damage == "nan_boundary":
    model.laneLines[2].y[3] = np.nan
  elif damage == "nonmonotonic_x":
    model.laneLines[2].x[5] = model.laneLines[2].x[4]
  elif damage == "mismatched_sizes":
    model.laneLines[2].y = model.laneLines[2].y[:-1]
  else:
    model.position.y[3] = np.nan
  invalid = gate(START + 21 * FRAME)
  np.testing.assert_array_equal(clamp.apply_path(model, path, 10., **invalid), path)
  assert clamp.curvature_offset(model, 10., **invalid) == 0.


def test_narrow_lane_with_overlapping_clearance_uses_midpoint_without_changing_other_axes():
  model, path = scene(path_y=.45, left=-1., right=1.2)
  clamp = LaneBoundaryClamp(K8, {"ClampEnable": True})
  result = clamp.apply_path(model, path, 10., **gate(START))
  assert y_at(result, 10.) == pytest.approx(.1)
  np.testing.assert_array_equal(result[:, (0, 2)], path[:, (0, 2)])


@pytest.mark.parametrize(("speed", "expected_limit"), [(5., .02), (20., 1.5 / 20.**2)])
def test_large_intrusion_does_not_exceed_curvature_or_extra_acceleration_limits(speed, expected_limit):
  model, _ = scene(path_y=1.75)
  clamp = LaneBoundaryClamp(K8, {"ClampEnable": True, "ClampCustomTuning": True, "ClampSteerGain": 20})
  values = offsets(clamp, model, speed=speed, frames=100)
  assert np.max(np.abs(values)) == pytest.approx(expected_limit)
  assert np.max(np.abs(np.diff(values))) <= .01 * FRAME / 1e9 + 1e-12


def test_speed_fade_preserves_parking_and_scales_the_path_correction():
  model, path = scene(path_y=.85)
  clamp = LaneBoundaryClamp(K8, {"ClampEnable": True})
  for i, (speed_kph, strength) in enumerate(((0., 0.), (5., 0.), (7.5, .5), (10., 1.))):
    corrected = clamp.apply_path(model, path, speed_kph / 3.6, **gate(START + i * FRAME))
    assert y_at(corrected, 10.) == pytest.approx(.85 + strength * (.45 - .85))
  assert not np.any(offsets(clamp, model, speed=4.9 / 3.6, start=START + 4 * FRAME))


@pytest.mark.parametrize("bad_gate", [{"age": 151_000_000}, {"age": -FRAME}, {"active": False}])
def test_bad_frame_or_inactive_control_drops_existing_correction(bad_gate):
  model, path = scene(path_y=-1.6)
  clamp = LaneBoundaryClamp(K8, {"ClampEnable": True})
  assert offsets(clamp, model)[-1] > 0
  now = START + 21 * FRAME
  np.testing.assert_array_equal(clamp.apply_path(model, path, 10., **gate(now, **bad_gate)), path)
  assert clamp.curvature_offset(model, 10., **gate(now, **bad_gate)) == 0.


@pytest.mark.parametrize(("desire", "lane_state", "left", "right", "atc", "expected"), [
  (0, 0, False, False, False, False),
  (1, 0, False, False, False, True),
  (0, 1, False, False, False, True),
  (0, 0, True, False, False, True),
  (0, 0, False, True, False, True),
  (0, 0, False, False, True, True),
])
def test_active_maneuver_inputs(desire, lane_state, left, right, atc, expected):
  meta = SimpleNamespace(desire=desire, laneChangeState=lane_state)
  cs = SimpleNamespace(leftBlinker=left, rightBlinker=right)
  assert clamp_maneuver_active(meta, cs, atc) == expected


def test_maneuver_suppresses_both_outputs_and_extends_hold_until_last_active_frame():
  model, path = scene(path_y=1.6)
  clamp = LaneBoundaryClamp(K8, {"ClampEnable": True})
  assert offsets(clamp, model)[-1] < 0.
  now = START + 21 * FRAME
  for t in (now, now + 900_000_000):
    np.testing.assert_array_equal(clamp.apply_path(model, path, 10., **gate(t, changing=True)), path)
    assert clamp.curvature_offset(model, 10., **gate(t, changing=True)) == 0.
  last = now + 900_000_000
  for t in (last + FRAME, last + 1_950_000_000):
    np.testing.assert_array_equal(clamp.apply_path(model, path, 10., **gate(t)), path)
    assert clamp.curvature_offset(model, 10., **gate(t)) == 0.
  resumed = last + 2_100_000_000
  assert np.any(clamp.apply_path(model, path, 10., **gate(resumed))[:, 1] < path[:, 1])
  assert offsets(clamp, model, start=resumed)[-1] < 0.


def test_live_settings_disable_reenable_and_separate_path_clearance_from_curvature_gain():
  model, path = scene(path_y=1.2)
  params = {"ClampEnable": True, "ClampCustomTuning": True, "ClampMinDistLane": 135, "ClampSteerGain": 10}
  clamp = LaneBoundaryClamp(K8, params)
  assert offsets(clamp, model)[-1] < 0.
  params["ClampEnable"] = False
  off = START + 1_500_000_000
  assert not np.any(offsets(clamp, model, start=off))
  np.testing.assert_array_equal(clamp.apply_path(model, path, 10., **gate(off + 21 * FRAME)), path)

  params.update(ClampEnable=True, ClampMinDistLane=100, ClampSteerGain=0)
  on = off + 2_000_000_000
  assert y_at(clamp.apply_path(model, path, 10., **gate(on)), 10.) == pytest.approx(.8)
  assert not np.any(offsets(clamp, model, start=on))
  params["ClampSteerGain"] = 10
  assert offsets(clamp, model, start=on + 2_000_000_000)[-1] < 0.


def test_invalid_parameter_drops_engaged_clamp_and_recovers_after_repair():
  model, path = scene(path_y=1.5)
  params = {"ClampEnable": b"1", "ClampCustomTuning": True, "ClampMinDistEdge": 115}
  clamp = LaneBoundaryClamp(K8, params)
  assert offsets(clamp, model)[-1] < 0.
  params["ClampMinDistEdge"] = "NaN"
  bad = START + 1_500_000_000
  assert clamp.curvature_offset(model, 10., **gate(bad)) == 0.
  np.testing.assert_array_equal(clamp.apply_path(model, path, 10., **gate(bad)), path)
  params["ClampMinDistEdge"] = 115
  assert offsets(clamp, model, start=bad + 300_000_000)[-1] < 0.


def test_older_model_within_freshness_window_cannot_replace_current_geometry():
  model, path = scene(path_y=1.6)
  clamp = LaneBoundaryClamp(K8, {"ClampEnable": True})
  assert offsets(clamp, model)[-1] < 0.
  now = START + 21 * FRAME
  older = gate(now, age=2 * FRAME)
  assert clamp.curvature_offset(model, 10., **older) == 0.
  np.testing.assert_array_equal(clamp.apply_path(model, path, 10., **older), path)


def stock_state(now, left=-1.8, right=1.8):
  geometry = SimpleNamespace(receivedMonoTime=now, leftValid=True, rightValid=True, leftPositionM=left, rightPositionM=right)
  return SimpleNamespace(stockLaneGeometry=geometry, leftBlindspot=False, rightBlindspot=False)


def both_outputs(clamp, model, path, now, cs, age=0):
  args = {**gate(now, age=age), "car_state": cs}
  output = clamp.apply_path(model, path, 10., **args)
  return y_at(output, 10.), clamp.curvature_offset(model, 10., **args)


@pytest.mark.parametrize("side", [-1, 1])
def test_model_switching_to_an_inner_marking_releases_only_that_line_and_rearms(side):
  model, path = scene(path_y=1.5 * side)
  other_model, other_path = scene(path_y=-1.5 * side)
  clamp = LaneBoundaryClamp(K8, {"ClampEnable": True})
  lane = model.laneLines[1 if side < 0 else 2]
  lane.y[:] = 2.65 * side
  stock = {"left": -2.65} if side < 0 else {"right": 2.65}
  for i in range(10):
    t = START + i * FRAME
    y, curvature = both_outputs(clamp, model, path, t, stock_state(t, **stock))
  assert y * side < 1.5 and curvature * side < 0.
  lane.y[:] = 1.8 * side
  for i in range(10, 14):
    t = START + i * FRAME
    cs = stock_state(t, **stock)
    y, curvature = both_outputs(clamp, model, path, t, cs)
    if i < 12:
      assert y * side < 1.5 and curvature * side < 0.
    else:
      assert y == pytest.approx(1.5 * side) and curvature == 0.
  t += FRAME
  cs.stockLaneGeometry.receivedMonoTime = t
  y, curvature = both_outputs(clamp, other_model, other_path, t, cs)
  assert abs(y) < 1.5 and curvature * side > 0.
  lane.y[:] = 2.65 * side
  for i in range(15, 21):
    t = START + i * FRAME
    y, curvature = both_outputs(clamp, model, path, t, stock_state(t, **stock))
  assert y * side < 1.5 and curvature * side < 0.


@pytest.mark.parametrize("bad", ["no_history", "duplicate", "stale", "invalid", "nan", "missing_position", "bad_time"])
def test_new_context_cannot_drop_an_ordinary_clamp_on_unverified_evidence(bad):
  clamp = LaneBoundaryClamp(K8, {"ClampEnable": True})
  model, path = scene(path_y=1.5)
  for i in range(15):
    t = START + i * FRAME
    cs = stock_state(t, right=2.65)
    model.laneLines[2].y[:] = 2.65
    if i >= 7 or bad == "no_history":
      g = cs.stockLaneGeometry
      model.laneLines[2].y[:] = 1.8
      if bad == "duplicate":
        g.receivedMonoTime = START + 7 * FRAME
      elif bad == "stale":
        g.receivedMonoTime = t - 200_000_000
      elif bad == "invalid":
        g.rightValid = False
      elif bad == "nan":
        g.rightPositionM = np.nan
      elif bad == "missing_position":
        del g.rightPositionM
      elif bad == "bad_time":
        g.receivedMonoTime = None
    y, curvature = both_outputs(clamp, model, path, t, cs)
    assert y < 1.5
    if i:
      assert curvature < 0.


def test_disputed_lane_still_clamps_to_observed_road_edge():
  clamp = LaneBoundaryClamp(K8, {"ClampEnable": True})
  model, path = scene(path_y=1.5, edge_y=(-4., 2.45), edge_std=(1., .1))
  for i in range(12):
    t = START + i * FRAME
    model.laneLines[2].y[:] = 2.65 if i < 7 else 1.8
    y, curvature = both_outputs(clamp, model, path, t, stock_state(t, right=2.65))
  assert y == pytest.approx(2.45 - 1.15 - .04)
  assert curvature < 0.


@pytest.mark.parametrize("reason", ["expired", "blindspot", "confirmed_model_line", "stock_switched"])
def test_current_control_frame_rechecks_whether_to_keep_yielding(reason):
  model, path = scene(path_y=1.5)
  clamp = LaneBoundaryClamp(K8, {"ClampEnable": True})
  for i in range(13):
    t = START + i * FRAME
    model.laneLines[2].y[:] = 2.65 if i < 7 else 1.8
    cs = stock_state(t - 145_000_000, right=2.65)
    y, curvature = both_outputs(clamp, model, path, t, cs)
  assert y == pytest.approx(1.5) and curvature == 0.
  if reason == "blindspot":
    cs.stockLaneGeometry.receivedMonoTime = t
    cs.rightBlindspot = True
  elif reason in ("confirmed_model_line", "stock_switched"):
    cs.stockLaneGeometry.receivedMonoTime = t
    cs.stockLaneGeometry.rightPositionM = 1.8 if reason == "confirmed_model_line" else 3.05
  y, curvature = both_outputs(clamp, model, path, t + 10_000_000, cs, age=10_000_000)
  assert y < 1.5 and curvature < 0.


@pytest.mark.parametrize("delayed_switch", [False, True])
def test_recent_reference_required_to_start_but_fresh_evidence_can_sustain_a_marking_switch(delayed_switch):
  model, path = scene(path_y=1.5)
  clamp = LaneBoundaryClamp(K8, {"ClampEnable": True})
  for i in range(48):
    t = START + i * FRAME
    # An intermediate shift breaks agreement without establishing a false inner line.
    inner = i >= (28 if delayed_switch else 8)
    model.laneLines[2].y[:] = 1.8 if inner else (2.25 if i >= 8 else 2.65)
    y, curvature = both_outputs(clamp, model, path, t, stock_state(t, right=2.65))
    if i >= 30:
      if delayed_switch:
        assert y < 1.5 and curvature < 0.
      else:
        assert y == 1.5 and curvature == 0.


@pytest.mark.parametrize("side", [-1, 1])
@pytest.mark.parametrize("stock_jump", [-.73, .73])
def test_stock_camera_switching_markings_cannot_drop_a_stable_model_boundary(side, stock_jump):
  # 528/027: the stock left boundary moved from ~1.63 to 0.92 m and back while the
  # model stayed near 1.63 m. Place the path near that line to exercise both outputs.
  model, path = scene(path_y=side * 1.2, left=-1.63, right=1.63)
  clamp = LaneBoundaryClamp(K8, {"ClampEnable": True})
  reference = LaneBoundaryClamp(K8, {"ClampEnable": True})
  for i in range(24):
    t = START + i * FRAME
    stable = stock_state(t, left=-1.63, right=1.63)
    cs = stock_state(t, left=-1.63, right=1.63)
    if 8 <= i < 18:
      setattr(cs.stockLaneGeometry, "leftPositionM" if side < 0 else "rightPositionM", side * (1.63 + stock_jump))
    observed = both_outputs(clamp, model, path, t, cs)
    expected = both_outputs(reference, model, path, t, stable)
    assert observed == expected
    if i:
      assert observed[0] * side < 1.2 and observed[1] * side < 0.


def stock_shape_state(now, *, left=-1.8, right=1.8, lh=0., rh=0., lc=0., rc=0., shape_valid=True):
  geometry = SimpleNamespace(
    receivedMonoTime=now, leftValid=True, rightValid=True, leftPositionM=left, rightPositionM=right,
    leftHeadingRad=lh, rightHeadingRad=rh, leftCurvatureInvM=lc, rightCurvatureInvM=rc,
    leftShapeValid=shape_valid, rightShapeValid=shape_valid,
  )
  return SimpleNamespace(stockLaneGeometry=geometry, leftBlindspot=False, rightBlindspot=False)


@pytest.mark.parametrize("side", [-1, 1])
def test_ahead_of_bumper_fork_divergence_releases_only_diverging_side_and_keeps_bsd_guard(side):
  # At a fork tip, x=0 still matches while x=10m diverges >=0.55m inward against a stable stock line.
  model, path = scene(path_y=1.35 * side, left=-2.4, right=2.4)
  clamp = LaneBoundaryClamp(K8, {"ClampEnable": True})
  lane_idx = 1 if side < 0 else 2
  x = model.laneLines[lane_idx].x
  # Establish 0.45 s of clean agreement on both x=0 and x=10m.
  for i in range(10):
    t = START + i * FRAME
    cs = stock_shape_state(t, left=-2.4, right=2.4)
    y, curv = both_outputs(clamp, model, path, t, cs)
  assert y * side < 1.35 and curv * side < 0.

  # Model line bends inward ahead of bumper: at x=0 still 2.4m (0m diff), at x=10m -> 1.6m (0.8m inward jump!).
  model.laneLines[lane_idx].y = side * np.maximum(1.6, 2.4 - 0.08 * x)
  for i in range(10, 14):
    t = START + i * FRAME
    cs = stock_shape_state(t, left=-2.4, right=2.4)
    y, curv = both_outputs(clamp, model, path, t, cs)
    if i < 12:
      assert y * side < 1.35 and curv * side < 0.
    else:
      assert y == pytest.approx(1.35 * side) and curv == 0.

  # Blindspot on that side immediately restores lane protection.
  t += 10_000_000
  cs = stock_shape_state(t, left=-2.4, right=2.4)
  setattr(cs, "leftBlindspot" if side < 0 else "rightBlindspot", True)
  y, curv = both_outputs(clamp, model, path, t, cs, age=10_000_000)
  assert y * side < 1.35 and curv * side < 0.


def test_near_bumper_jitter_does_not_drop_lane_when_10m_lookahead_still_agrees():
  model, path = scene(path_y=1.35, left=-2.4, right=2.4)
  clamp = LaneBoundaryClamp(K8, {"ClampEnable": True})
  x = model.laneLines[2].x
  for i in range(10):
    t = START + i * FRAME
    both_outputs(clamp, model, path, t, stock_shape_state(t, left=-2.4, right=2.4))
  # Model dips by 0.65m ONLY right at x=0 while converging back to 2.4m by x=10m (both sensors agree at 10m).
  model.laneLines[2].y = np.interp(x, [0., 10., 80.], [1.75, 2.35, 2.4])
  for i in range(10, 16):
    t = START + i * FRAME
    y, curv = both_outputs(clamp, model, path, t, stock_shape_state(t, left=-2.4, right=2.4))
    assert y < 1.35 and curv < 0.


def test_tight_curved_lane_tracked_by_both_sensors_keeps_full_clamp_protection():
  # R=70m right curve (curvature = +1/70 ~ +0.0143 1/m, heading = +0.02 rad).
  x = np.linspace(0., 80., 33)
  c = 1.0 / 70.0
  h = 0.02
  left_y = -1.8 + h * x + 0.5 * c * x**2
  right_y = 1.6 + h * x + 0.5 * c * x**2
  path_y = 0.55 + h * x + 0.5 * c * x**2  # close to right boundary (1.05m < 1.35m clearance)
  model, path = scene(path_y=path_y)
  model.laneLines[1].y = left_y
  model.laneLines[2].y = right_y
  clamp = LaneBoundaryClamp(K8, {"ClampEnable": True})
  for i in range(16):
    t = START + i * FRAME
    cs = stock_shape_state(t, left=-1.8, right=1.6, lh=h, rh=h, lc=c, rc=c)
    y, curv = both_outputs(clamp, model, path, t, cs)
  assert y < y_at(path, 10.) and curv < 0.

