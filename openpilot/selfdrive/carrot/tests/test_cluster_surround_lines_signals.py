"""Screen 8 only. Drive all display timers with elapsed time rather than frame counts."""
from dataclasses import replace
from pathlib import Path
import sys
from types import SimpleNamespace
from unittest.mock import MagicMock

import pytest

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "cluster"))

from cluster_config import YELLOW
from cluster_live import standby_state
from cluster_models import LaneMarking
from cluster_stock_guidance import StockLanes
from cluster_surround_lines import LaneHint, StoppedRoadLines
import cluster_surround_signals as signals


@pytest.mark.parametrize("fps", [5, 15, 30, 60])
def test_signal_edges_restart_together_and_release(fps):
  pulse = signals.SurroundSignals()
  off, left, both, right = (False, False), (True, False), (True, True), (False, True)
  assert pulse.update(0., off) == (0., 0.)
  for i in range(fps):
    age, level = pulse.update((i + 1) / fps, left)
  assert age == .46 and level > .99
  assert pulse.update(1.1, both)[0] == 0 and pulse.sides == both
  assert pulse.update(1.3, both)[1] > .99
  pulse.update(1.4, off)
  assert 0 < pulse.update(1.55, off)[1] < 1
  assert pulse.update(1.6, right)[0] == 0 and pulse.sides == right
  pulse.update(1.7, off)
  assert pulse.update(2.05, off) == (0., 0.) and pulse.sides == off
  pulse.update(2.1, both)
  assert pulse.update(3., off) == (0., 0.)
  pulse.update(3.1, left)
  assert pulse.update(1., off) == (0., 0.)


def test_lighting_shares_one_program_and_only_draws_active_sides(monkeypatch):
  gl = MagicMock()
  gl.ffi.new.side_effect = lambda name: [0.] * (4 if name == "float[4]" else 2)
  gl.rl_get_version.return_value = 5
  gl.get_shader_location.side_effect = [0, 1]
  monkeypatch.setattr(signals, "rl", gl)
  pulse = signals.SurroundSignals()
  assert pulse.draw(1920, 480, True, 0., 0.)
  gl.load_shader_from_memory.assert_not_called()
  for t, sides, rects in [(0., (True, False), 1), (.2, (False, True), 1), (.3, (True, True), 3)]:
    gl.draw_rectangle.reset_mock()
    assert pulse.draw(1920, 462, False, *pulse.update(t, sides))
    assert pulse._mode == [float(all(sides)), 1.]
    assert pulse._frame[1] == pytest.approx(480 / 462)
    assert gl.draw_rectangle.call_count == rects
  gl.load_shader_from_memory.assert_called_once()
  assert gl.end_shader_mode.call_count == 3
  pulse.close()
  pulse.close()
  gl.unload_shader.assert_called_once()


def test_signal_shader_failure_keeps_fallback_and_does_not_unload_default(monkeypatch):
  gl = MagicMock()
  gl.load_shader_from_memory.return_value.id = gl.rl_get_shader_id_default.return_value = 1
  monkeypatch.setattr(signals, "rl", gl)
  pulse = signals.SurroundSignals()
  for _ in range(3):
    assert not pulse.draw(1920, 480, True, .1, .8)
  pulse.close()
  gl.load_shader_from_memory.assert_called_once()
  gl.unload_shader.assert_not_called()


def _scene(offset, markings=(1,)):
  return SimpleNamespace(scene_shift_x_m=offset, road_edges=(offset,), lane_markings=markings)


@pytest.mark.parametrize("fps", [5, 15, 30, 60])
def test_stopped_lines_hold_origin_and_release_on_first_moving_frame(fps):
  h = StoppedRoadLines()
  state = replace(standby_state(), speed_kph=.06)
  first = None
  for i in range(fps * 2):
    now = i / fps
    result = h.update(state, _scene(i, (i,)), now, True)
    if now < .35:
      assert result is None
    elif first is None:
      first = result
      assert first.scene_shift_x_m == i and first.road_edges == first.lane_markings == (i,)
    else:
      assert first is result
  assert not hasattr(first, "vehicles") and not hasattr(first, "planned_path")
  assert h.update(replace(state, speed_kph=.19), _scene(7), 2., True) is None
  assert h.update(state, _scene(8), 2.1, True) is None


def test_stopped_lines_accept_sustained_loss_and_reset_on_context_change():
  h = StoppedRoadLines()
  state = replace(standby_state(), speed_kph=0.)
  def step(t, marks=(1,), dark=True):
    return h.update(state, _scene(t, marks), t, dark)
  step(0.)
  step(.2)
  lines = step(.4)
  assert step(.6, ()) is lines and step(.8) is lines
  for t in (1., 1.3, 1.55):
    assert step(t, ()) is lines
  assert not step(1.65, ()).lane_markings
  assert step(1.7, dark=False) is None
  step(1.9, dark=False)
  assert step(2.1, dark=False) is not None
  assert step(3., dark=False) is None
  assert step(1., dark=False) is None


def _state(left=3., right=3.):
  return replace(standby_state(), left_road_edge_distance_m=left, right_road_edge_distance_m=right,
                 speed_kph=20., lane_width_m=3., extra_left_lane_visible=False, extra_right_lane_visible=False)


def test_hint_filters_flips_but_never_overrides_a_valid_lane():
  h = LaneHint()
  lanes = StockLanes(3)
  assert h.update(_state(), lanes, 0.) == 2
  assert h.update(_state(0., 6.), lanes, .1) == 2
  assert h.update(_state(), lanes, .2) == 2
  for t in (.3, .55, .85):
    assert h.update(_state(0., 6.), lanes, t) == 2
  assert h.update(_state(0., 6.), lanes, 1.) == 1
  assert h.update(_state(), StockLanes(3, 3), 1.1) == 0
  assert h.update(_state(), lanes, 1.2) == 3
  assert lanes.current == 0
  assert h.update(_state(), StockLanes(1), 1.3) == 1
  assert h.update(_state(), StockLanes(15), 1.4) == 0


def test_hint_hides_on_loss_and_does_not_drift_at_rest():
  h = LaneHint()
  lanes = StockLanes(4)
  stopped = replace(_state(0., 7.), speed_kph=.01)
  assert h.update(_state(9., 0.), lanes, 0.) == 4
  assert h.update(stopped, None, .1) == 0
  for i in range(2, 33):
    assert h.update(stopped, lanes, i / 10) == 4
  assert h.update(stopped, lanes, 4.) == 1
  assert h.update(stopped, lanes, None) == 0
  missing = _state(None, float("nan"))
  assert h.update(missing, lanes, 5.) == 0
  assert h.update(_state(None, 3.), lanes, 5.1) == 3
  for i in range(52, 71):
    assert h.update(missing, lanes, i / 10) == 3
  assert h.update(missing, lanes, 7.2) == 0
  assert h.update(replace(_state(None, None), extra_left_lane_visible=True), StockLanes(2), 7.3) == 2


def test_near_yellow_centerline_precedes_opposing_pavement_at_low_speed():
  center = LaneMarking(-.5, YELLOW, "solid")
  state = replace(_state(), lanes=(center,), speed_kph=3.)
  assert LaneHint().update(state, StockLanes(3), 1.) == 1
  for line in (replace(center, visible=False), replace(center, offset=-1.5), replace(center, style="dashed")):
    assert LaneHint().update(replace(state, lanes=(line,)), StockLanes(3), 1.) == 2
