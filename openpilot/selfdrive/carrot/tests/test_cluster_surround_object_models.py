from dataclasses import replace
from pathlib import Path
import sys

import pytest

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "cluster"))

from cluster_live import standby_state
from cluster_renderer import ClusterUiRenderer, SURROUND_OBJECT_MODELS_DIR
from cluster_scene import build_cluster_scene
from cluster_vehicle_models import SURROUND_OBJECT_SIZES


@pytest.mark.parametrize(("kind", "surround", "source", "expected"), [
  ("truck", True, "cornerRadar", "typed"), ("person", True, "carState", "typed"),
  ("truck", False, "cornerRadar", "marker"), ("car", True, "cornerRadar", "marker"),
  ("", True, "cornerRadar", "marker"), ("cone", True, "", "sedan"),
])
def test_surround_models_only_replace_classified_neighbours(monkeypatch, kind, surround, source, expected):
  ego = build_cluster_scene(replace(standby_state(), onroad=True, gear_text="D")).vehicles[0]
  vehicle = replace(ego, source=source, object_kind=kind)
  renderer = ClusterUiRenderer()
  drawn = []
  monkeypatch.setattr(renderer, "_draw_surround_object", lambda _: drawn.append("typed") or True)
  monkeypatch.setattr(renderer, "_draw_vehicle_marker", lambda *_a, **_k: drawn.append("marker"))
  monkeypatch.setattr(renderer, "_draw_vehicle_sedan", lambda *_a, **_k: drawn.append("sedan"))
  renderer._draw_vehicle(vehicle, surround=surround)
  assert drawn == [expected]


def test_failed_mesh_load_uses_existing_display_without_repeated_disk_access(monkeypatch):
  renderer = ClusterUiRenderer()
  ego = build_cluster_scene(replace(standby_state(), onroad=True, gear_text="D")).vehicles[0]
  truck = replace(ego, source="cornerRadar", object_kind="truck")
  attempts, fallback = [], []

  def missing(path):
    attempts.append(path.name)
    raise FileNotFoundError(path)

  monkeypatch.setattr(renderer, "_load_shaded_vehicle_model", missing)
  monkeypatch.setattr(renderer, "_draw_vehicle_marker", lambda *_a, **_k: fallback.append(True))
  for _ in range(2):
    renderer._draw_vehicle(truck, surround=True)
  assert attempts == ["truck.obj"]
  assert fallback == [True, True]


def test_class_model_assets_fit_nominal_metric_footprints():
  for kind, dimensions in SURROUND_OBJECT_SIZES.items():
    path = SURROUND_OBJECT_MODELS_DIR / f"{kind}.obj"
    positions = [tuple(map(float, line.split()[1:])) for line in path.read_text().splitlines() if line.startswith("v ")]
    assert min(p[2] for p in positions) >= -0.001
    for i, size in enumerate(dimensions):
      extent = max(p[i] for p in positions) - min(p[i] for p in positions)
      assert .78 * size <= extent <= 1.15 * size, (kind, i, extent)
