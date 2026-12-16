import os

from openpilot.system.statsd import _prune_stats_dir


def test_prune_stats_dir_removes_oldest_when_full_and_skips_tmp(tmp_path):
  oldest = tmp_path / "boot_0"
  middle = tmp_path / "boot_1"
  newest = tmp_path / "boot_2"
  tmp_file = tmp_path / "tmp_pending"
  for idx, path in enumerate((oldest, middle, newest, tmp_file)):
    path.write_text(f"v{idx}")
    os.utime(path, (1000 + idx * 10, 1000 + idx * 10))

  remaining = _prune_stats_dir(str(tmp_path), limit=3)
  assert remaining == 2
  assert not oldest.exists()
  assert not middle.exists()
  assert newest.exists()
  assert tmp_file.exists()


def test_prune_stats_dir_noop_below_limit(tmp_path):
  f = tmp_path / "boot_0"
  f.write_text("v0")
  assert _prune_stats_dir(str(tmp_path), limit=3) == 1
  assert f.exists()


def test_prune_stats_dir_reports_full_when_only_tmp_files_present(tmp_path):
  (tmp_path / "tmp_0").write_text("a")
  (tmp_path / "tmp_1").write_text("b")
  assert _prune_stats_dir(str(tmp_path), limit=2) == 2
