import time
import threading
import hashlib
import errno
from collections import namedtuple
from pathlib import Path
from collections.abc import Sequence
from tempfile import TemporaryDirectory

import openpilot.system.loggerd.deleter as deleter
from openpilot.common.timeout import Timeout, TimeoutException
from openpilot.system.loggerd.tests.loggerd_tests_common import UploaderTestCase
from openpilot.system.loggerd.xattr_cache import _setxattr

Stats = namedtuple("Stats", ['f_bavail', 'f_blocks', 'f_frsize'])


def test_private_archive_marker_requires_unique_boot_serial_and_regular_files(tmp_path, monkeypatch):
  owner_dir = tmp_path / "archive"
  owner_dir.mkdir()
  owner, cmdline = owner_dir / "owner.sha256", tmp_path / "cmdline"
  monkeypatch.setattr(deleter, "ARCHIVE_OWNER", owner)
  monkeypatch.setattr(deleter, "BOOT_CMDLINE", cmdline)
  line = b"foo=1 androidboot.serialno=test-only debug\n"
  digest = hashlib.sha256(b"test-only").hexdigest().encode()
  cmdline.write_bytes(line)
  assert deleter.private_archive_owner() is False
  owner.mkdir()
  assert not deleter.private_archive_owner()
  owner.rmdir()
  for malformed in (b"", digest.upper(), digest + b"\n\n", digest + b" ", b"0" * 64):
    owner.write_bytes(malformed)
    assert deleter.private_archive_owner() is False
  for suffix in (b"", b"\n"):
    owner.write_bytes(digest + suffix)
    assert deleter.private_archive_owner()
  cmdline.write_bytes(b"androidboot.serialno=other")
  assert deleter.private_archive_owner() is False
  for invalid in (b"foo=1", line + line, line + b"androidboot.serialno=other"):
    cmdline.write_bytes(invalid)
    assert deleter.private_archive_owner() is None
  for serial in (b"", b"unknown", b"NONE", b"ambiguous=value"):
    cmdline.write_bytes(b"androidboot.serialno=" + serial)
    owner.write_bytes(hashlib.sha256(serial).hexdigest().encode())
    assert deleter.private_archive_owner() is None
  cmdline.write_bytes(line)
  owner.write_bytes(digest)
  other = tmp_path / "alias"
  other.hardlink_to(owner)
  assert not deleter.private_archive_owner()
  other.unlink()
  for path in (owner, cmdline, owner_dir):
    target = path.rename(path.with_suffix(".backup"))
    path.symlink_to(target)
    assert deleter.private_archive_owner() is (None if path == cmdline else False)
    path.unlink()
    target.rename(path)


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

  def test_uncertain_archive_identity_defers_the_entire_cycle(self, monkeypatch):
    drive = self.make_file_with_data(self.seg_format.format(0), self.f_type, 0)
    boot = self.make_file_with_data("boot", "log", 0)
    with TemporaryDirectory() as directory:
      owner, cmdline = Path(directory) / "owner.sha256", Path(directory) / "cmdline"
      monkeypatch.setattr(deleter, "ARCHIVE_OWNER", owner)
      monkeypatch.setattr(deleter, "BOOT_CMDLINE", cmdline)
      owner.write_text(hashlib.sha256(b"test-only").hexdigest())
      # A missing or unreadable boot command line is not proof of a different device.
      assert self.run_cycle(0) == deleter.RETRY_PROTECTED
      for line in (b"", b"foo=1", b"androidboot.serialno=", b"androidboot.serialno=NoNe", b"androidboot.serialno=unknown",
                   b"androidboot.serialno=x=y", b"androidboot.serialno=test-only androidboot.serialno=other"):
        cmdline.write_bytes(line)
        assert self.run_cycle(0) == deleter.RETRY_PROTECTED
        assert drive.exists() and boot.exists()
      cmdline.write_text("androidboot.serialno=test-only")
      read = deleter._identity_bytes
      for path in (owner, cmdline):
        for error in (errno.EIO, errno.EACCES, errno.EMFILE):
          def unreadable(name, limit, bad=path, code=error):
            if name == bad:
              raise OSError(code, "simulated identity read failure")
            return read(name, limit)

          monkeypatch.setattr(deleter, "_identity_bytes", unreadable)
          assert self.run_cycle(0) == deleter.RETRY_PROTECTED
          assert drive.exists() and boot.exists()
      monkeypatch.setattr(deleter, "_identity_bytes", read)
      self.run_cycle(0)
      assert drive.exists() and not boot.exists()
      owner.unlink()
      self.run_cycle(0)
      assert not drive.exists()

  def test_only_private_owner_retains_drives_even_in_emergency(self, monkeypatch):
    drives = [self.make_file_with_data(self.seg_format.format(i), self.f_type, 0) for i in range(61)]
    special = [self.make_file_with_data(name, "log", 0) for name in ("boot", "crash")]
    with TemporaryDirectory() as directory:
      owner, cmdline = Path(directory) / "owner.sha256", Path(directory) / "cmdline"
      owner.write_text(hashlib.sha256(b"test-only").hexdigest() + "\n")
      cmdline.write_text("androidboot.serialno=test-only")
      monkeypatch.setattr(deleter, "ARCHIVE_OWNER", owner)
      monkeypatch.setattr(deleter, "BOOT_CMDLINE", cmdline)
      assert self.run_cycle(10 * 1024**3) == deleter.RETRY_PROTECTED
      assert all(path.exists() for path in special)
      self.run_cycle(7 * 1024**3)
      self.run_cycle(deleter.MIN_BYTES - 1)
      assert not any(path.exists() for path in special)
      assert self.run_cycle(0) == deleter.RETRY_PROTECTED
      assert all(path.exists() for path in drives)

      cmdline.write_text("androidboot.serialno=other")
      self.run_cycle(10 * 1024**3)
      assert not drives[0].exists()
      self.run_cycle(0)
      assert not drives[1].exists()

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
