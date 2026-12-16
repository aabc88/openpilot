from types import SimpleNamespace

import numpy as np
import pytest

from openpilot.selfdrive.ui.mici.tests.model_fixture import mici_model as mici_model
from openpilot.selfdrive.ui.tests.test_ssikssik_model_renderer_lane_visibility import model_renderer_module as model_renderer_module


@pytest.fixture
def lane_renderer(mici_model, monkeypatch):
  module = mici_model
  renderer = object.__new__(module.ModelRenderer)
  renderer._rect = module.rl.Rectangle(0, 0, 536, 240)
  renderer._lane_lines = [module.ModelPoints(projected_points=np.full((4, 2), i, dtype=np.float32)) for i in range(4)]
  renderer._road_edges = [module.ModelPoints(projected_points=np.full((4, 2), i + 4, dtype=np.float32)) for i in range(2)]
  renderer._lane_line_probs = np.array([0.8, 0.3, 0.6, 0.1], dtype=np.float32)
  renderer._road_edge_stds = np.array([0.2, 0.8], dtype=np.float32)
  state = SimpleNamespace(status=module.UIStatus.ENGAGED, lat_active=True)
  monkeypatch.setattr(module, 'ui_state', state)
  calls = []
  monkeypatch.setattr(module, 'draw_polygon_solid', lambda points, color: calls.append((points, (color.r, color.g, color.b, color.a))))
  return module, renderer, state, calls


@pytest.mark.parametrize('status', ['DISENGAGED', 'ENGAGED', 'OVERRIDE'])
@pytest.mark.parametrize('prob', [0.0, 0.249, 0.299, 0.3, 0.301, 0.7, 1.0])
def test_new_ui_is_white_and_continuous_across_confidence_and_status(lane_renderer, status, prob):
  module, renderer, state, calls = lane_renderer
  state.status = getattr(module.UIStatus, status)
  state.lat_active = status != 'DISENGAGED'
  renderer._lane_line_probs[:] = prob
  renderer._draw_lane_lines()
  assert len(calls) == 6
  expected_alpha = int(np.clip(renderer._lane_line_probs[0], 0.0, 0.7) * 255)
  for i, (points, color) in enumerate(calls):
    assert points is (renderer._lane_lines[i] if i < 4 else renderer._road_edges[i - 4]).projected_points
    assert color[:3] == (255, 255, 255)
    if i < 4:
      assert color[3] == expected_alpha
  assert calls[4][1][3] == 178
  assert calls[5][1][3] == 50


def test_confidence_changes_only_opacity_and_does_not_modify_input(lane_renderer):
  _, renderer, _, calls = lane_renderer
  alpha = []
  for prob in (0, 0.1, 0.299, 0.301, 0.5, 0.7, 0.9):
    renderer._lane_line_probs[:] = prob
    before = renderer._lane_line_probs.copy()
    renderer._draw_lane_lines()
    alpha.append(calls[-6][1][3])
    np.testing.assert_array_equal(before, renderer._lane_line_probs)
  assert alpha == sorted(alpha)
  assert alpha[0] == 0 and alpha[-1] == 178
  assert abs(alpha[2] - alpha[3]) <= 1


def test_empty_geometry_stays_absent(lane_renderer):
  _, renderer, _, calls = lane_renderer
  for line in renderer._lane_lines + renderer._road_edges:
    line.projected_points = np.empty((0, 2), dtype=np.float32)
  renderer._draw_lane_lines()
  assert not calls
