import time
import threading
from collections import namedtuple
from pathlib import Path
from collections.abc import Sequence

import openpilot.system.loggerd.deleter as deleter
from openpilot.common.timeout import Timeout, TimeoutException
from openpilot.system.loggerd.tests.loggerd_tests_common import UploaderTestCase
from openpilot.system.loggerd.xattr_cache import _setxattr

Stats = namedtuple("Stats", ['f_bavail', 'f_blocks', 'f_frsize'])


class TestDeleter(UploaderTestCase):
  def fake_statvfs(self, d):
    return self.fake_stats

  def setup_method(self):
    self.f_type = "fcamera.hevc"
    super().setup_method()
    self.fake_stats = Stats(f_bavail=0, f_blocks=10, f_frsize=4096)
    deleter.os.statvfs = self.fake_statvfs

  def start_thread(self):
    self.end_event = threading.Event()
    self.del_thread = threading.Thread(target=deleter.deleter_thread, args=[self.end_event])
    self.del_thread.daemon = True
    self.del_thread.start()

  def join_thread(self):
    self.end_event.set()
    self.del_thread.join()

  def run_cycle(self, available_bytes: int) -> float:
    class SingleCycle(threading.Event):
      def wait(self, timeout=None):
        self.timeout = timeout
        self.set()
        return True

    self.fake_stats = Stats(f_bavail=available_bytes, f_blocks=90 * 1024**3, f_frsize=1)
    event = SingleCycle()
    deleter.deleter_thread(event)
    return event.timeout

  def test_locked_history_does_not_displace_completed_segments(self):
    locked = [self.make_file_with_data(self.seg_format.format(i), "rlog.zst", 0, lock=True) for i in range(240)]
    recent = [self.make_file_with_data(self.seg_format2.format(i), "rlog.zst", 0) for i in range(7)]
    wait = self.run_cycle(22 * 1024**3)
    assert all(path.exists() for path in locked + recent)
    assert wait > .1

    self.run_cycle(deleter.MIN_BYTES - 1)
    assert not recent[0].exists()
    assert all(path.exists() for path in locked + recent[1:])

  def test_recent_window_skips_active_segments_and_respects_bookmarks(self):
    older = [self.make_file_with_data(self.seg_format.format(i), "rlog.zst", 0,
                                      preserve_xattr=deleter.PRESERVE_ATTR_VALUE if i == 2 else None) for i in range(4)]
    special = [self.make_file_with_data(name, "log", 0) for name in ("boot", "crash")]
    recent = [self.make_file_with_data(self.seg_format2.format(i), "rlog.zst", 0, lock=i == 60) for i in range(61)]
    assert self.run_cycle(10 * 1024**3) == .1
    assert not older[3].exists()
    wait = self.run_cycle(10 * 1024**3)
    assert all(path.exists() for path in older[:3] + special + recent)
    assert wait > .1

    Path(str(recent[-1]) + ".lock").unlink()
    self.run_cycle(10 * 1024**3)
    assert not recent[0].exists()
    assert all(path.exists() for path in older[:3] + special + recent[1:])

  def test_low_percent_overrides_recent_window_above_five_gib(self):
    path = self.make_file_with_data(self.seg_format.format(0), "rlog.zst", 0)
    self.run_cycle(8 * 1024**3)  # 8.9% free on the simulated 90 GiB device
    assert path.exists()
    self.run_cycle(7 * 1024**3)  # 7.8%, before the 7% no-entry threshold
    assert not path.exists()

  def test_bookmark_added_after_first_scan(self):
    active = self.make_file_with_data(self.seg_format.format(0), "rlog.zst", 0, lock=True)
    self.run_cycle(deleter.MIN_BYTES - 1)
    # loggerd writes the attribute in a different process, without updating our cache.
    _setxattr(str(active.parent), deleter.PRESERVE_ATTR_NAME, deleter.PRESERVE_ATTR_VALUE)
    Path(str(active) + ".lock").unlink()
    for i in range(60):
      self.make_file_with_data(self.seg_format2.format(i), "rlog.zst", 0)
    self.run_cycle(10 * 1024**3)
    assert active.exists()

  def test_delete(self):
    f_path = self.make_file_with_data(self.seg_dir, self.f_type, 1)

    self.start_thread()

    try:
      with Timeout(2, "Timeout waiting for file to be deleted"):
        while f_path.exists():
          time.sleep(0.01)
    finally:
      self.join_thread()

  def assertDeleteOrder(self, f_paths: Sequence[Path], timeout: int = 5) -> None:
    deleted_order = []

    self.start_thread()
    try:
      with Timeout(timeout, "Timeout waiting for files to be deleted"):
        while True:
          for f in f_paths:
            if not f.exists() and f not in deleted_order:
              deleted_order.append(f)
          if len(deleted_order) == len(f_paths):
            break
          time.sleep(0.01)
    except TimeoutException:
      print("Not deleted:", [f for f in f_paths if f not in deleted_order])
      raise
    finally:
      self.join_thread()

    assert deleted_order == f_paths, "Files not deleted in expected order"

  def test_delete_order(self):
    self.assertDeleteOrder([
      self.make_file_with_data(self.seg_format.format(0), self.f_type),
      self.make_file_with_data(self.seg_format.format(1), self.f_type),
      self.make_file_with_data(self.seg_format2.format(0), self.f_type),
    ])

  def test_delete_many_preserved(self):
    self.assertDeleteOrder([
      self.make_file_with_data(self.seg_format.format(0), self.f_type),
      self.make_file_with_data(self.seg_format.format(1), self.f_type, preserve_xattr=deleter.PRESERVE_ATTR_VALUE),
      self.make_file_with_data(self.seg_format.format(2), self.f_type),
    ] + [
      self.make_file_with_data(self.seg_format2.format(i), self.f_type, preserve_xattr=deleter.PRESERVE_ATTR_VALUE)
      for i in range(5)
    ])

  def test_delete_last(self):
    self.assertDeleteOrder([
      self.make_file_with_data(self.seg_format.format(1), self.f_type),
      self.make_file_with_data(self.seg_format2.format(0), self.f_type),
      self.make_file_with_data(self.seg_format.format(0), self.f_type, preserve_xattr=deleter.PRESERVE_ATTR_VALUE),
      self.make_file_with_data("boot", self.seg_format[:-4]),
      self.make_file_with_data("crash", self.seg_format2[:-4]),
    ])

  def test_no_delete_when_available_space(self):
    f_path = self.make_file_with_data(self.seg_dir, self.f_type)

    block_size = 4096
    available = (10 * 1024 * 1024 * 1024) / block_size  # 10GB free
    self.fake_stats = Stats(f_bavail=available, f_blocks=10, f_frsize=block_size)

    self.start_thread()
    start_time = time.monotonic()
    while f_path.exists() and time.monotonic() - start_time < 2:
      time.sleep(0.01)
    self.join_thread()

    assert f_path.exists(), "File deleted with available space"

  def test_no_delete_with_lock_file(self):
    f_path = self.make_file_with_data(self.seg_dir, self.f_type, lock=True)

    self.start_thread()
    start_time = time.monotonic()
    while f_path.exists() and time.monotonic() - start_time < 2:
      time.sleep(0.01)
    self.join_thread()

    assert f_path.exists(), "File deleted when locked"
