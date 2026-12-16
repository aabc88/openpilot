import hashlib
import os
import tempfile
import time
import unittest  # noqa: TID251 - the standalone tool also runs on hosts without pytest
from pathlib import Path
from types import SimpleNamespace
from unittest import mock  # noqa: TID251

if __package__:
  from .device import Device
else:
  from device import Device


ROUTE = "00000442--1234abcdef"
SEGMENT = ROUTE + "--2"
DENIED = (ValueError, OSError)


class Fixture:
  def setUp(self):
    tmp = tempfile.TemporaryDirectory()
    self.addCleanup(tmp.cleanup)
    self.base = Path(tmp.name).resolve()
    self.data, self.proc = self.base / "data", self.base / "proc"
    self.flags = self.data / "params/d"
    self.flags.mkdir(parents=True)
    self.flag("IsOnroad", "0")
    self.flag("IsOffroad", "1")
    self.boot = self.proc / "sys/kernel/random/boot_id"
    self.boot.parent.mkdir(parents=True)
    self.boot.write_text("test-boot")
    (self.proc / "cmdline").write_text("foo=1 androidboot.serialno=test-only debug")
    (self.proc / "uptime").write_text("180.5 50.0\n")
    self.fds = self.proc / "1234/fd"
    self.fds.mkdir(parents=True)
    self.device = Device(self.data, self.proc)
    self.owner = hashlib.sha256(b"test-only").hexdigest()
    self.session = self.device.session(self.owner)
    self.args = self.owner, self.session, SEGMENT
    self.root = self.data / "media/0/realdata"
    self.segment = self.make_segment(SEGMENT)
    self.snapshot = self.device.snapshot(*self.args)
    self.digests = {k: hashlib.sha256((self.segment / k).read_bytes()).hexdigest() for k in self.snapshot}

  def flag(self, name, value, age=120):
    flag = self.flags / name
    flag.write_text(value)
    self.age(flag, age)

  @staticmethod
  def age(path, age=120):
    timestamp = time.time_ns() - age * 1_000_000_000
    os.utime(path, ns=(timestamp, timestamp))

  def make_segment(self, name):
    path = self.root / name
    path.mkdir(parents=True)
    for filename, content in (("rlog.zst", b"r" * 300000), ("qlog.zst", b"quick"), ("qcamera.ts", b"cam")):
      (path / filename).write_bytes(content)
      self.age(path / filename)
    return path

  def remove(self):
    self.device.remove(*self.args, self.snapshot, self.digests)


class DeviceTest(Fixture, unittest.TestCase):
  def test_session_requires_timestamp_and_device(self):
    self.assertEqual(self.device.identity(), self.owner)
    with self.assertRaises(ValueError):
      self.device.session("a" * 64)
    (self.proc / "uptime").write_text("89 0")
    with self.assertRaises(ValueError):
      self.device.session(self.owner)
    (self.proc / "uptime").write_text("100 0")
    with self.assertRaises(ValueError):
      self.device.session(self.owner)
    (self.proc / "uptime").write_text("180 0")
    for name, wanted in (("IsOnroad", "0"), ("IsOffroad", "1")):
      for value, age in ((wanted, 59), (wanted, 200), ("", 125), ("1" if wanted == "0" else "0", 125), (wanted + "\n", 125)):
        self.flag(name, value, age)
        with self.assertRaises(ValueError):
          self.device.session(self.owner)
      self.flag(name, wanted)
    for line in ("foo=1", "androidboot.serialno=", "androidboot.serialno=unknown", "androidboot.serialno=x androidboot.serialno=y"):
      (self.proc / "cmdline").write_text(line)
      with self.assertRaises(ValueError):
        self.device.identity()

  def test_reboot_invalidates_old_verification(self):
    self.boot.write_text("another-boot")
    with self.assertRaises(ValueError):
      self.remove()
    self.assertEqual(set(self.snapshot), set(os.listdir(self.segment)))

  def test_new_offroad_session_invalidates_old_verification(self):
    self.flag("IsOnroad", "1")
    self.flag("IsOnroad", "0")
    self.assertNotEqual(self.device.session(self.owner), self.session)
    with self.assertRaises(ValueError):
      self.remove()
    self.assertEqual(set(self.snapshot), set(os.listdir(self.segment)))

  def test_listing_orders_numerically_and_ignores_incomplete_or_unrelated_paths(self):
    older = "0000003a--01234abcde--99"
    self.make_segment(older)
    self.make_segment(ROUTE + "--10")
    for name in ("boot", "crash", "other", SEGMENT + "--0", ROUTE + "--01"):
      self.make_segment(name)
    self.make_segment(ROUTE + "--1").joinpath("rlog.lock").touch()
    self.make_segment(ROUTE + "--3").joinpath("qlog.zst").unlink()
    self.make_segment(ROUTE + "--4").joinpath("fcamera.hevc").touch()
    self.make_segment(ROUTE + "--5").joinpath("unexpected").touch()
    self.make_segment(ROUTE + "--6").joinpath("qcamera.ts").write_bytes(b"recent")
    (self.root / (ROUTE + "--8")).symlink_to(self.segment)
    self.assertEqual(self.device.listing(self.owner, self.session), [older, SEGMENT, ROUTE + "--10"])
    for path in ("../" + SEGMENT, str(self.segment), ROUTE + "--8", "boot", "unknown"):
      with self.assertRaises(DENIED):
        self.device.snapshot(self.owner, self.session, path)

  def test_locked_and_new_files_never_removed(self):
    for name in ("rlog.lock", "qcamera.ts.lock", "fcamera.hevc", "unrelated"):
      target = self.segment / name
      target.write_bytes(b"new")
      self.age(target)
      with self.assertRaises(ValueError):
        self.remove()
      self.assertEqual(set(self.snapshot) | {name}, set(os.listdir(self.segment)))
      target.unlink()

  def test_directory_and_file_links_are_not_followed(self):
    outside = self.base / "other"
    self.segment.rename(outside)
    self.segment.symlink_to(outside)
    with self.assertRaises(DENIED):
      self.remove()
    self.segment.unlink()
    outside.rename(self.segment)
    item = self.segment / "rlog.zst"
    item.rename(outside)
    item.symlink_to(outside)
    with self.assertRaises(DENIED):
      self.device.snapshot(*self.args)
    item.unlink()
    os.link(outside, item)
    with self.assertRaises(DENIED):
      self.device.snapshot(*self.args)
    self.assertTrue(outside.exists())

  def test_open_file_is_busy_but_open_directory_is_not(self):
    (self.fds / "3").symlink_to(self.segment)
    self.assertEqual(self.device.snapshot(*self.args), self.snapshot)
    (self.fds / "4").symlink_to(self.segment / "rlog.zst")
    self.assertEqual(self.device.listing(self.owner, self.session), [])
    with self.assertRaises(ValueError):
      self.remove()
    self.assertEqual(set(self.snapshot), set(os.listdir(self.segment)))

  def test_hashes_and_successful_verified_removal(self):
    untouched = self.make_segment(ROUTE + "--99")
    self.assertEqual(self.device.hashes(*self.args, self.snapshot), self.digests)
    self.remove()
    self.assertFalse(self.segment.exists())
    self.assertTrue(untouched.exists())

  def test_guarded_stream(self):
    self.assertEqual(b"".join(self.device.chunks(*self.args, self.snapshot, "rlog.zst")), b"r" * 300000)
    with self.assertRaises(ValueError):
      next(self.device.chunks(*self.args, self.snapshot, "../rlog.zst"))

  def test_restart_or_edit_during_stream_rejects_result(self):
    for mode in ("restart", "open", "lock"):
      blocks = self.device.chunks(*self.args, self.snapshot, "rlog.zst")
      next(blocks)
      if mode == "restart":
        self.flag("IsOnroad", "1")
      elif mode == "open":
        (self.fds / "5").symlink_to(self.segment / "rlog.zst")
      else:
        (self.segment / "rlog.lock").touch()
      with self.assertRaises(ValueError):
        list(blocks)
        self.device.hashes(*self.args, self.snapshot)
      self.assertEqual(self.segment.joinpath("qlog.zst").read_bytes(), b"quick")
      (self.fds / "5").unlink(missing_ok=True)
      (self.segment / "rlog.lock").unlink(missing_ok=True)
      self.flag("IsOnroad", "0")
      self.args = self.owner, self.device.session(self.owner), SEGMENT

  def test_missing_or_incomplete_verification_never_deletes(self):
    for bad in ({}, {"qlog.zst": self.digests["qlog.zst"]}, {**self.digests, "rlog.zst": "0" * 64}, {**self.digests, "extra": "bad"}):
      with self.assertRaises(ValueError):
        self.device.remove(*self.args, self.snapshot, bad)
      self.assertEqual(set(self.snapshot), set(os.listdir(self.segment)))

  def test_same_size_and_mtime_do_not_replace_a_digest_check(self):
    path = self.segment / "qlog.zst"
    original = path.stat()
    path.write_bytes(b"wrong")
    os.utime(path, ns=(original.st_atime_ns, original.st_mtime_ns))
    self.assertEqual(self.device.snapshot(*self.args), self.snapshot)
    with self.assertRaisesRegex(ValueError, "digest mismatch"):
      self.remove()
    self.assertEqual(set(self.snapshot), set(os.listdir(self.segment)))

  def test_busy_skips_restricted_helpers_but_fails_closed_on_normal_process(self):
    (self.proc / "self").mkdir(exist_ok=True)
    (self.proc / "self/status").write_text("CapPrm:\t0000000000000000\n")
    helper = self.proc / "2222"
    (helper / "fd").mkdir(parents=True)
    (helper / "fd/0").symlink_to(self.base / "helper-fd")
    (helper / "status").write_text("CapPrm:\t0000000800000000\n")

    real_readlink = os.readlink

    def guarded_readlink(path):
      if Path(path) == helper / "fd/0":
        raise PermissionError(13, "Permission denied", str(path))
      return real_readlink(path)

    with mock.patch("os.readlink", side_effect=guarded_readlink):
      self.assertEqual(self.device.listing(self.owner, self.session), [SEGMENT])
      # Readable openpilot processes are still inspected even when a helper is skipped.
      (self.fds / "4").symlink_to(self.segment / "rlog.zst")
      self.assertEqual(self.device.listing(self.owner, self.session), [])
      (self.fds / "4").unlink()
      # Ordinary same-UID processes without extra capabilities still fail closed.
      (helper / "status").write_text("CapPrm:\t0000000000000000\n")
      with self.assertRaises(PermissionError):
        self.device.listing(self.owner, self.session)
      (helper / "status").unlink()
      with self.assertRaises(PermissionError):
        self.device.listing(self.owner, self.session)

    # Non-dumpable same-UID helpers (e.g. sshd, sd-pam, sftp-server) expose /proc/<pid>/fd owned by root.
    real_iterdir = Path.iterdir
    real_lstat = Path.lstat

    def guarded_iterdir(path):
      if path == helper / "fd":
        raise PermissionError(13, "Permission denied", str(path))
      return real_iterdir(path)

    def non_dumpable_lstat(path):
      if path == helper / "fd":
        return SimpleNamespace(st_uid=os.geteuid() + 1)
      return real_lstat(path)

    with mock.patch.object(Path, "iterdir", autospec=True, side_effect=guarded_iterdir):
      with mock.patch.object(Path, "lstat", autospec=True, side_effect=non_dumpable_lstat):
        self.assertEqual(self.device.listing(self.owner, self.session), [SEGMENT])
      with self.assertRaises(PermissionError):
        self.device.listing(self.owner, self.session)


if __name__ == "__main__":
  unittest.main()
