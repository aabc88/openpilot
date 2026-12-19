import importlib.util
import os
from pathlib import Path
import shutil
import sys
import types


REPO = Path(__file__).resolve().parents[4]


def _load_helpers(monkeypatch):
  fake_params = types.ModuleType("openpilot.common.params")
  fake_params.Params = lambda: None
  monkeypatch.setitem(sys.modules, "openpilot.common.params", fake_params)
  spec = importlib.util.spec_from_file_location(
    "openpilot.system.manager.helpers_save_bootlog_test",
    REPO / "openpilot/system/manager/helpers.py",
  )
  module = importlib.util.module_from_spec(spec)
  spec.loader.exec_module(module)
  return module


def test_save_bootlog_skips_unreadable_params_and_preserves_readable_ones(monkeypatch, tmp_path, capsys):
  helpers = _load_helpers(monkeypatch)
  src = tmp_path / "params" / "d"
  src.mkdir(parents=True)
  (src / "GitBranch").write_text("main")
  (src / "UsbGpuStartupFailed").write_text("1")
  (src / "UsbGpuActive").write_text("0")

  bootlog_bin = tmp_path / "openpilot/system/loggerd/bootlog"
  bootlog_bin.parent.mkdir(parents=True)
  bootlog_bin.write_text("#!/bin/sh\n")

  orig_copy2 = shutil.copy2

  def flaky_copy2(src_file, dst_file, *args, **kwargs):
    if Path(src_file).name in ("UsbGpuStartupFailed", "UsbGpuActive"):
      raise PermissionError(13, "Permission denied", src_file)
    return orig_copy2(src_file, dst_file, *args, **kwargs)

  observed = {}

  def fake_call(cmd, cwd=None, env=None):
    copied = Path(env["PARAMS_COPY_PATH"]) / "d"
    observed["files"] = sorted(p.name for p in copied.iterdir())
    observed["branch"] = (copied / "GitBranch").read_text()
    observed["tmpdir"] = Path(env["PARAMS_COPY_PATH"])
    return 0

  threads = []
  orig_thread = helpers.threading.Thread

  def track_thread(*args, **kwargs):
    t = orig_thread(*args, **kwargs)
    threads.append(t)
    return t

  monkeypatch.setattr(helpers, "BASEDIR", str(tmp_path))
  monkeypatch.setattr(helpers, "Params", lambda: types.SimpleNamespace(get_param_path=lambda: str(src)))
  monkeypatch.setattr(helpers.shutil, "copy2", flaky_copy2)
  monkeypatch.setattr(helpers.subprocess, "call", fake_call)
  monkeypatch.setattr(helpers.threading, "Thread", track_thread)

  helpers.save_bootlog()
  assert len(threads) == 1
  threads[0].join(timeout=5)
  assert not threads[0].is_alive()

  assert observed["files"] == ["GitBranch"]
  assert observed["branch"] == "main"
  assert not observed["tmpdir"].exists()
  out = capsys.readouterr().out
  assert "UsbGpuStartupFailed" in out
  assert "UsbGpuActive" in out


def test_save_bootlog_skips_vanished_param_without_failing(monkeypatch, tmp_path):
  helpers = _load_helpers(monkeypatch)
  src = tmp_path / "params" / "d"
  src.mkdir(parents=True)
  (src / "GitBranch").write_text("main")
  (src / "EphemeralKey").write_text("1")

  orig_copy2 = shutil.copy2

  def vanishing_copy2(src_file, dst_file, *args, **kwargs):
    if Path(src_file).name == "EphemeralKey":
      raise FileNotFoundError(2, "No such file or directory", src_file)
    return orig_copy2(src_file, dst_file, *args, **kwargs)

  threads = []
  orig_thread = helpers.threading.Thread

  def track_thread(*args, **kwargs):
    t = orig_thread(*args, **kwargs)
    threads.append(t)
    return t

  monkeypatch.setattr(helpers, "BASEDIR", str(tmp_path))
  monkeypatch.setattr(helpers, "Params", lambda: types.SimpleNamespace(get_param_path=lambda: str(src)))
  monkeypatch.setattr(helpers.shutil, "copy2", vanishing_copy2)
  monkeypatch.setattr(helpers.threading, "Thread", track_thread)

  helpers.save_bootlog()
  assert len(threads) == 1
  threads[0].join(timeout=5)
  assert not threads[0].is_alive()


def test_save_bootlog_handles_unreadable_params_root_and_cleans_tmpdir(monkeypatch, tmp_path, capsys):
  helpers = _load_helpers(monkeypatch)
  missing = tmp_path / "missing" / "d"
  created_tmps = []
  orig_mkdtemp = helpers.tempfile.mkdtemp

  def track_mkdtemp(*args, **kwargs):
    d = orig_mkdtemp(dir=tmp_path)
    created_tmps.append(Path(d))
    return d

  monkeypatch.setattr(helpers, "Params", lambda: types.SimpleNamespace(get_param_path=lambda: str(missing)))
  monkeypatch.setattr(helpers.tempfile, "mkdtemp", track_mkdtemp)

  helpers.save_bootlog()
  assert len(created_tmps) == 1
  assert not created_tmps[0].exists()
  assert "failed to copy params" in capsys.readouterr().out


def test_save_bootlog_real_chmod_000_file_on_non_root_posix(monkeypatch, tmp_path):
  if os.name != "posix" or os.geteuid() == 0:
    return
  helpers = _load_helpers(monkeypatch)
  src = tmp_path / "params" / "d"
  src.mkdir(parents=True)
  (src / "GitBranch").write_text("main")
  blocked = src / "UsbGpuStartupFailed"
  blocked.write_text("1")
  blocked.chmod(0o000)

  bootlog_bin = tmp_path / "openpilot/system/loggerd/bootlog"
  bootlog_bin.parent.mkdir(parents=True)
  bootlog_bin.write_text("#!/bin/sh\n")

  observed = {}

  def fake_call(cmd, cwd=None, env=None):
    copied = Path(env["PARAMS_COPY_PATH"]) / "d"
    observed["files"] = sorted(p.name for p in copied.iterdir())
    return 0

  threads = []
  orig_thread = helpers.threading.Thread

  def track_thread(*args, **kwargs):
    t = orig_thread(*args, **kwargs)
    threads.append(t)
    return t

  monkeypatch.setattr(helpers, "BASEDIR", str(tmp_path))
  monkeypatch.setattr(helpers, "Params", lambda: types.SimpleNamespace(get_param_path=lambda: str(src)))
  monkeypatch.setattr(helpers.subprocess, "call", fake_call)
  monkeypatch.setattr(helpers.threading, "Thread", track_thread)

  try:
    helpers.save_bootlog()
    assert len(threads) == 1
    threads[0].join(timeout=5)
    assert observed["files"] == ["GitBranch"]
  finally:
    blocked.chmod(0o600)
