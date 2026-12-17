"""Focused tests for GuiApplication._monitor_fps warning thresholds."""
import ast
from pathlib import Path
from types import SimpleNamespace

UI_LIB_DIR = Path(__file__).resolve().parents[1]


def _load_monitor_fps(*, is_mici: bool, fps_value: int, now: list[float], warnings: list[str], strict_mode: bool = False):
  path = UI_LIB_DIR / "application.py"
  tree = ast.parse(path.read_text(encoding="utf-8"))
  app_cls = next(n for n in tree.body if isinstance(n, ast.ClassDef) and n.name == "GuiApplication")
  method = next(n for n in app_cls.body if isinstance(n, ast.FunctionDef) and n.name == "_monitor_fps")
  consts = {}
  for node in tree.body:
    if isinstance(node, ast.Assign) and len(node.targets) == 1 and isinstance(node.targets[0], ast.Name):
      name = node.targets[0].id
      if name in {"FPS_LOG_INTERVAL", "FPS_DROP_THRESHOLD", "FPS_CRITICAL_THRESHOLD", "_MICI_DISPLAY_PACED_FPS_WARN"}:
        consts[name] = ast.literal_eval(node.value)

  scope = {
    **consts,
    "_IS_MICI": is_mici,
    "STRICT_MODE": strict_mode,
    "rl": SimpleNamespace(get_fps=lambda: fps_value),
    "time": SimpleNamespace(monotonic=lambda: now[0]),
    "cloudlog": SimpleNamespace(warning=warnings.append, error=lambda msg: None),
  }
  exec(compile(ast.Module(body=[method], type_ignores=[]), str(path), "exec"), scope)
  return scope["_monitor_fps"]


def test_mici_display_paced_uses_25_fps_threshold():
  warnings = []
  now = [100.0]
  app = SimpleNamespace(_target_fps=60, _display_paced=True, _last_fps_log_time=0.0)

  # Healthy C4 driving FPS (35) and boundary (25) must not spam warnings.
  for fps in (35, 25):
    monitor = _load_monitor_fps(is_mici=True, fps_value=fps, now=now, warnings=warnings)
    monitor(app)
  assert warnings == []

  # Genuine drop below 25 FPS still logs and throttles to FPS_LOG_INTERVAL.
  monitor_24 = _load_monitor_fps(is_mici=True, fps_value=24, now=now, warnings=warnings)
  monitor_24(app)
  assert warnings == ["FPS dropped below 25: 24"]
  assert app._last_fps_log_time == 100.0

  now[0] = 104.9
  monitor_24(app)
  assert len(warnings) == 1

  now[0] = 105.0
  monitor_24(app)
  assert warnings == ["FPS dropped below 25: 24", "FPS dropped below 25: 24"]


def test_non_mici_and_non_display_paced_preserve_target_fps_threshold():
  for is_mici, display_paced, target_fps, low_fps, ok_fps in [
    (False, False, 20, 17, 18),
    (False, False, 60, 53, 54),
    (False, True, 60, 53, 54),
    (True, False, 20, 17, 18),
  ]:
    warnings = []
    now = [100.0]
    app = SimpleNamespace(_target_fps=target_fps, _display_paced=display_paced, _last_fps_log_time=0.0)
    _load_monitor_fps(is_mici=is_mici, fps_value=ok_fps, now=now, warnings=warnings)(app)
    assert warnings == []
    _load_monitor_fps(is_mici=is_mici, fps_value=low_fps, now=now, warnings=warnings)(app)
    assert warnings == [f"FPS dropped below {target_fps}: {low_fps}"]


def test_init_window_tracks_display_paced_and_keeps_target_fps():
  source = (UI_LIB_DIR / "application.py").read_text(encoding="utf-8")
  assert "self._display_paced: bool = False" in source
  assert "self._display_paced = _IS_MICI and fps == 60" in source
  assert "_DEFAULT_FPS = 60 if _IS_MICI else 20" in source
