import ast
from pathlib import Path
from types import SimpleNamespace


REPO_ROOT = Path(__file__).resolve().parents[4]
EXPECTED_RESET_KEYS = [
  "CalibrationParams",
  "LiveTorqueParameters",
  "LiveParameters",
  "LiveParametersV2",
  "LiveDelay",
  "LiveDelayRust",
]


class FakeUnknownKeyName(Exception):
  pass


class RecordingParams:
  def __init__(self, *, unknown_keys: set[str] | None = None):
    self.unknown_keys = unknown_keys or set()
    self.writes: list[tuple[str, object]] = []

  def remove(self, key: str) -> None:
    if key in self.unknown_keys:
      raise FakeUnknownKeyName(key)
    self.writes.append(("remove", key))

  def put_bool(self, key: str, value: bool) -> None:
    self.writes.append(("put_bool", (key, value)))


def _extract_nested_function(path: Path, class_name: str, method_name: str, nested_name: str, namespace: dict):
  tree = ast.parse(path.read_text(encoding="utf-8"), filename=str(path))
  cls = next(node for node in tree.body if isinstance(node, ast.ClassDef) and node.name == class_name)
  method = next(node for node in cls.body if isinstance(node, ast.FunctionDef) and node.name == method_name)
  nested = next(node for node in ast.walk(method) if isinstance(node, ast.FunctionDef) and node.name == nested_name)
  module = ast.Module(body=[nested], type_ignores=[])
  ast.fix_missing_locations(module)
  exec(compile(module, str(path), "exec"), namespace)
  return namespace[nested_name]


def _params_import_names(path: Path) -> set[str]:
  tree = ast.parse(path.read_text(encoding="utf-8"), filename=str(path))
  for node in ast.walk(tree):
    if isinstance(node, ast.ImportFrom) and node.module == "openpilot.common.params":
      return {alias.name for alias in node.names}
  return set()


def test_tici_device_reset_calibration_clears_live_delay_rust_and_tolerates_unknown_key() -> None:
  path = REPO_ROOT / "openpilot/selfdrive/ui/layouts/settings/device.py"
  assert {"Params", "UnknownKeyName"} <= _params_import_names(path)

  dialog_result = SimpleNamespace(CONFIRM=1, CANCEL=0)
  for unknown_keys in (set(), {"LiveDelayRust"}):
    params = RecordingParams(unknown_keys=unknown_keys)
    updated = []
    layout = SimpleNamespace(_params=params, _update_calib_description=lambda u=updated: u.append(True))
    ui_state = SimpleNamespace(engaged=False)
    ns = {
      "self": layout,
      "ui_state": ui_state,
      "DialogResult": dialog_result,
      "UnknownKeyName": FakeUnknownKeyName,
    }
    reset_fn = _extract_nested_function(path, "DeviceLayout", "_reset_calibration_prompt", "reset_calibration", ns)

    reset_fn(dialog_result.CANCEL)
    assert params.writes == []
    assert updated == []

    reset_fn(dialog_result.CONFIRM)
    expected_keys = [key for key in EXPECTED_RESET_KEYS if key not in unknown_keys]
    assert params.writes == [("remove", key) for key in expected_keys] + [("put_bool", ("OnroadCycleRequested", True))]
    assert updated == [True]


def test_mici_device_reset_calibration_clears_live_delay_rust_and_tolerates_unknown_key() -> None:
  path = REPO_ROOT / "openpilot/selfdrive/ui/mici/layouts/settings/device.py"
  assert {"Params", "UnknownKeyName"} <= _params_import_names(path)

  for unknown_keys in (set(), {"LiveDelayRust"}):
    params = RecordingParams(unknown_keys=unknown_keys)
    ns = {
      "ui_state": SimpleNamespace(params=params),
      "UnknownKeyName": FakeUnknownKeyName,
    }
    reset_fn = _extract_nested_function(path, "DeviceLayoutMici", "__init__", "reset_calibration_callback", ns)
    reset_fn()
    expected_keys = [key for key in EXPECTED_RESET_KEYS if key not in unknown_keys]
    assert params.writes == [("remove", key) for key in expected_keys] + [("put_bool", ("OnroadCycleRequested", True))]


def test_python_cache_displays_keep_reading_live_delay_only() -> None:
  tici_path = REPO_ROOT / "openpilot/selfdrive/ui/layouts/settings/device.py"
  tici_tree = ast.parse(tici_path.read_text(encoding="utf-8"), filename=str(tici_path))
  cls = next(node for node in tici_tree.body if isinstance(node, ast.ClassDef) and node.name == "DeviceLayout")
  update_desc = next(node for node in cls.body if isinstance(node, ast.FunctionDef) and node.name == "_update_calib_description")
  desc_strings = {node.value for node in ast.walk(update_desc) if isinstance(node, ast.Constant) and isinstance(node.value, str)}
  assert "LiveDelay" in desc_strings
  assert "LiveDelayRust" not in desc_strings

  cluster_path = REPO_ROOT / "openpilot/selfdrive/ssikssik/cluster/cluster_live.py"
  cluster_tree = ast.parse(cluster_path.read_text(encoding="utf-8"), filename=str(cluster_path))
  cluster_cls = next(node for node in cluster_tree.body if isinstance(node, ast.ClassDef) and node.name == "OpenpilotLiveSource")
  read_cached = next(node for node in cluster_cls.body if isinstance(node, ast.FunctionDef) and node.name == "_read_cached_live_debug")
  cached_strings = {node.value for node in ast.walk(read_cached) if isinstance(node, ast.Constant) and isinstance(node.value, str)}
  assert "LiveDelay" in cached_strings
  assert "LiveDelayRust" not in cached_strings
