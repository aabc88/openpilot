"""Offline regression tests for ssikssik_device_build.sh, ssikssik_toolchain.sh, and launch_openpilot.sh."""
from __future__ import annotations

import hashlib
import json
import os
import shlex
import stat
import subprocess
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
DEVICE_BUILD = ROOT / "rust/tools/ssikssik_device_build.sh"
TOOLCHAIN = ROOT / "rust/tools/ssikssik_toolchain.sh"
LAUNCH = ROOT / "launch_openpilot.sh"
BUILD_ARGS = ROOT / "rust/ci/runtime/build-args.json"


class TestOnDeviceBuildScripts(unittest.TestCase):
  def test_shell_scripts_syntax_and_executable(self) -> None:
    for script in (DEVICE_BUILD, TOOLCHAIN, LAUNCH):
      res = subprocess.run(["bash", "-n", str(script)], capture_output=True, text=True)
      self.assertEqual(res.returncode, 0, f"bash -n failed for {script}: {res.stderr}")
    self.assertTrue(os.access(DEVICE_BUILD, os.X_OK), "ssikssik_device_build.sh must be executable")
    self.assertTrue(os.access(LAUNCH, os.X_OK), "launch_openpilot.sh must be executable")

  def test_device_build_rejects_unknown_options_and_bad_bin_names(self) -> None:
    res = subprocess.run(["bash", str(DEVICE_BUILD), "--unknown-flag"], capture_output=True, text=True)
    self.assertEqual(res.returncode, 2)
    self.assertIn("usage: ssikssik_device_build.sh", res.stderr)

    res_bad_bin = subprocess.run(["bash", str(DEVICE_BUILD), "--bin", "../evil"], capture_output=True, text=True)
    self.assertEqual(res_bad_bin.returncode, 2)

    res_bad_jobs = subprocess.run(["bash", str(DEVICE_BUILD), "--jobs", "0"], capture_output=True, text=True)
    self.assertEqual(res_bad_jobs.returncode, 2)

  def test_build_args_json_selection_preserves_feature_unification(self) -> None:
    args = json.loads(BUILD_ARGS.read_text(encoding="utf-8"))
    self.assertIn("-p", args)
    self.assertIn("--features", args)
    bins = [args[i + 1] for i in range(len(args) - 1) if args[i] == "--bin"]
    self.assertIn("openpilot-runtime-install", bins)
    self.assertIn("openpilot-launch", bins)
    self.assertIn("openpilot-ui", bins)
    self.assertIn("jetlinkd-rs", bins)
    self.assertGreaterEqual(len(bins), 90)

  def test_toolchain_stage_x264_prefers_verified_copy_and_rejects_symlink_or_tamper(self) -> None:
    import tempfile

    with tempfile.TemporaryDirectory() as td:
      tmp = Path(td)
      sdk = tmp / "sdk"
      root = tmp / "repo"
      store = tmp / "store"
      (sdk / "ffmpeg/lib").mkdir(parents=True)
      (root / "rust/bin/lib").mkdir(parents=True)
      store.mkdir(parents=True)

      # Tampered x264 in rust/bin/lib must be rejected when required=1.
      bad_x264 = root / "rust/bin/lib/libx264.so.164"
      bad_x264.write_bytes(b"not-a-valid-x264-library")
      q_toolchain = shlex.quote(str(TOOLCHAIN))
      cmd = (
        f"set -euo pipefail; source {q_toolchain}; "
        f"SSIKSSIK_SYSTEM_X264={shlex.quote(str(tmp / 'nonexistent'))} "
        f"ssikssik_stage_x264 {shlex.quote(str(sdk))} {shlex.quote(str(root))} {shlex.quote(str(store))} 1"
      )
      res = subprocess.run(["bash", "-c", cmd], capture_output=True, text=True)
      self.assertNotEqual(res.returncode, 0)
      self.assertIn("Ignoring unverified libx264.so.164", res.stderr)

      # Verified x264 matching SSIKSSIK_X264_SHA256 succeeds even with overridden digest.
      payload = b"verified-x264-fixture-bytes"
      digest = hashlib.sha256(payload).hexdigest()
      bad_x264.write_bytes(payload)
      cmd_ok = (
        f"set -euo pipefail; source {q_toolchain}; "
        f"SSIKSSIK_X264_SHA256={digest}; "
        f"SSIKSSIK_SYSTEM_X264={shlex.quote(str(tmp / 'nonexistent'))} "
        f"ssikssik_stage_x264 {shlex.quote(str(sdk))} {shlex.quote(str(root))} {shlex.quote(str(store))} 1; "
        f"echo STAGE=$SSIKSSIK_X264_STAGE_DIR; "
        f"rm -rf -- \"$SSIKSSIK_X264_STAGE_DIR\""
      )
      res_ok = subprocess.run(["bash", "-c", cmd_ok], capture_output=True, text=True)
      self.assertEqual(res_ok.returncode, 0, res_ok.stderr)
      self.assertIn("STAGE=", res_ok.stdout)

      # Symlinked x264 at rust/bin/lib/libx264.so.164 must be ignored.
      real_file = tmp / "real_x264"
      real_file.write_bytes(payload)
      bad_x264.unlink()
      bad_x264.symlink_to(real_file)
      res_sym = subprocess.run(["bash", "-c", cmd_ok], capture_output=True, text=True)
      self.assertNotEqual(res_sym.returncode, 0)
      self.assertIn("Ignoring symlinked libx264.so.164", res_sym.stderr)

  def test_launch_openpilot_check_services_fails_closed_without_launcher(self) -> None:
    import tempfile

    with tempfile.TemporaryDirectory() as td:
      tmp = Path(td)
      copy_launch = tmp / "launch_openpilot.sh"
      copy_launch.write_text(LAUNCH.read_text(encoding="utf-8"), encoding="utf-8")
      copy_launch.chmod(stat.S_IRWXU)
      res = subprocess.run([str(copy_launch), "--check-services"], capture_output=True, text=True)
      self.assertNotEqual(res.returncode, 0)
      self.assertIn("100% Rust runtime is not installed", res.stderr)

  def test_device_build_guards_panda_firmware_and_checks_services_before_commit(self) -> None:
    text = DEVICE_BUILD.read_text(encoding="utf-8")
    for fw in (
      "bootstub.panda.bin",
      "bootstub.panda_h7.bin",
      "panda.bin.signed",
      "panda_h7.bin.signed",
      "panda_tesla_wake.bin.signed",
      "panda_h7_tesla_wake.bin.signed",
    ):
      self.assertIn(fw, text)
    # Service verification and Panda firmware check must happen before writing .device-built
    # or removing .runtime-packages.
    check_pos = text.index("--check-services")
    commit_pos = text.index('echo "$head" > "$stamp"')
    cleanup_pos = text.index('rm -rf "$root/rust/.runtime-packages"')
    self.assertLess(check_pos, commit_pos)
    self.assertLess(check_pos, cleanup_pos)


if __name__ == "__main__":
  unittest.main()
