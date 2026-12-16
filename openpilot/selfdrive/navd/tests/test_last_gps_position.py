import json
from types import SimpleNamespace

from openpilot.selfdrive.navd import helpers, navd


def test_coordinate_from_param_ignores_corrupt_binary_file_without_calling_get(tmp_path):
  corrupt = tmp_path / "LastGPSPosition"
  corrupt.write_bytes(b"\x00\x00\x00\x00\x0f\x00\x00\x00\xff\xfe\x80")
  called = []

  class FakeParams:
    def get_param_path(self, key=""):
      return str(tmp_path / key)

    def get(self, key):
      called.append(key)
      return None

  coord, place = helpers.coordinate_from_param("LastGPSPosition", FakeParams())
  assert (coord, place) == (None, None)
  assert called == []


def test_coordinate_from_param_reads_valid_json(tmp_path):
  valid = tmp_path / "LastGPSPosition"
  payload = json.dumps({"latitude": 37.5, "longitude": 127.1, "place_name": "Seoul"})
  valid.write_text(payload)

  class FakeParams:
    def get_param_path(self, key=""):
      return str(tmp_path / key)

    def get(self, key):
      return (tmp_path / key).read_text()

  coord, place = helpers.coordinate_from_param("LastGPSPosition", FakeParams())
  assert coord is not None
  assert (coord.latitude, coord.longitude, place) == (37.5, 127.1, "Seoul")


def test_route_engine_prefers_memory_last_gps_position(monkeypatch):
  mem_payload = json.dumps({"latitude": 37.55, "longitude": 127.05})
  disk_payload = json.dumps({"latitude": 35.10, "longitude": 129.04})

  class FakeParams:
    def __init__(self, path=None):
      self.data = {"LastGPSPosition": mem_payload if path else disk_payload}

    def get(self, key):
      return self.data.get(key)

  monkeypatch.setattr(navd, "Params", FakeParams)
  engine = navd.RouteEngine(sm=SimpleNamespace(), pm=SimpleNamespace())
  try:
    assert engine.last_position is not None
    assert (engine.last_position.latitude, engine.last_position.longitude) == (37.55, 127.05)
  finally:
    engine.executor.shutdown(wait=False)
