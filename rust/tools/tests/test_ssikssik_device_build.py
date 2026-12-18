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

  def test_device_build_boot_clocks_fifo_closes_on_exit(self) -> None:
    import re
    import tempfile

    text = DEVICE_BUILD.read_text(encoding="utf-8")
    m_start = re.search(r"(start_boot_clocks\(\) \{.*?\n\})", text, re.S)
    m_clean = re.search(r"(cleanup_all\(\) \{.*?\n\})", text, re.S)
    self.assertIsNotNone(m_start)
    self.assertIsNotNone(m_clean)
    # UI helpers must not inherit the boot-clocks FIFO (FD 7) or build.lock (FD 8).
    start_ui_block = text.split("start_ui() {", 1)[1].split("\n}", 1)[0]
    self.assertEqual(start_ui_block.count("7>&- 8>&-"), 3)

    with tempfile.TemporaryDirectory() as td:
      tmp = Path(td)
      store = tmp / "store"
      root = tmp / "repo"
      (root / "rust/bin/lib").mkdir(parents=True)
      store.mkdir()
      events = tmp / "events.log"
      fake_launch = root / "rust/bin/openpilot-launch"
      fake_launch.write_text(
        "#!/usr/bin/env bash\n"
        "if [[ ${1:-} == --help ]]; then echo 'usage: openpilot-launch [--boot-clocks]'; exit 0; fi\n"
        "fd8=closed; if { true >&8; } 2>/dev/null; then fd8=open; fi\n"
        f"echo START:fd8=$fd8:$* >> {shlex.quote(str(events))}\n"
        "cat >/dev/null\n"
        f"echo RESTORED >> {shlex.quote(str(events))}\n",
        encoding="utf-8",
      )
      fake_launch.chmod(stat.S_IRWXU)

      script = "\n".join([
        "set -euo pipefail",
        f"root={shlex.quote(str(root))}",
        f"store={shlex.quote(str(store))}",
        f"log={shlex.quote(str(tmp / 'build.log'))}",
        'exec 8>"$store/build.lock"',
        "ui= feeder= recovery= x264_stage= cpu_boosted=0 clocks_pid= clocks_fifo= clocks_fd_open=0",
        "helper_bin() { echo \"$root/rust/bin/$1\"; }",
        "set_cpu_limit() { :; }",
        m_start.group(1),
        m_clean.group(1),
        "trap cleanup_all EXIT",
        "SSIKSSIK_BOOT_CLOCKS_TEST=1 start_boot_clocks",
        "echo lock-held >&8",
        "sleep 0.15",
        f"echo WORK_DONE >> {shlex.quote(str(events))}",
      ])
      res = subprocess.run(["bash", "-c", script], capture_output=True, text=True, timeout=10)
      self.assertEqual(res.returncode, 0, res.stderr)
      lines = events.read_text(encoding="utf-8").splitlines()
      self.assertEqual(lines[0], f"START:fd8=closed:--boot-clocks --root {root}")
      self.assertEqual(lines[1], "WORK_DONE")
      self.assertEqual(lines[2], "RESTORED")
      self.assertEqual((store / "build.lock").read_text(encoding="utf-8").strip(), "lock-held")
      self.assertFalse((store / "boot-clocks.fifo").exists())

  def test_device_build_ignores_stale_is_onroad_only_during_pre_manager_boot(self) -> None:
    import re
    import tempfile

    text = DEVICE_BUILD.read_text(encoding="utf-8")
    m_mgr = re.search(r"(manager_running\(\) \{.*?\n\})", text, re.S)
    m_guard = re.search(r"(check_onroad_guard\(\) \{.*?\n\})", text, re.S)
    self.assertIsNotNone(m_mgr)
    self.assertIsNotNone(m_guard)
    # Never rely on `pgrep -x openpilot-manager` (Linux truncates /proc/<pid>/comm to 15 chars).
    self.assertNotIn("pgrep -x openpilot-manager", m_mgr.group(1))

    with tempfile.TemporaryDirectory() as td:
      onroad_file = Path(td) / "IsOnroad"

      def run_case(onroad_val: str, boot_mode: int, allow_onroad: int, manager_running: int):
        onroad_file.write_text(onroad_val, encoding="utf-8")
        script = "\n".join([
          "set -uo pipefail",
          f"boot_mode={boot_mode}",
          f"allow_onroad={allow_onroad}",
          f"SSIKSSIK_ONROAD_PARAM={shlex.quote(str(onroad_file))}",
          f"SSIKSSIK_MANAGER_RUNNING_OVERRIDE={manager_running}",
          "stale_onroad_ignored=0",
          m_mgr.group(1),
          m_guard.group(1),
          "check_onroad_guard",
          "rc=$?",
          'echo "STALE=$stale_onroad_ignored RC=$rc"',
          'exit "$rc"',
        ])
        return subprocess.run(["bash", "-c", script], capture_output=True, text=True, timeout=10)

      # Boot build before openpilot-manager starts: stale IsOnroad=1 from previous session must not block.
      res = run_case("1", boot_mode=1, allow_onroad=0, manager_running=0)
      self.assertEqual(res.returncode, 0, res.stderr)
      self.assertIn("STALE=1 RC=0", res.stdout)

      # Boot build invoked while openpilot-manager is live and IsOnroad=1: must still refuse.
      res = run_case("1", boot_mode=1, allow_onroad=0, manager_running=1)
      self.assertEqual(res.returncode, 1)
      self.assertIn("Refusing on-device build while IsOnroad=1", res.stderr)

      # Manual build (non-boot) with IsOnroad=1: still refuses unless --allow-onroad is set.
      res = run_case("1", boot_mode=0, allow_onroad=0, manager_running=0)
      self.assertEqual(res.returncode, 1)
      self.assertIn("Refusing on-device build while IsOnroad=1", res.stderr)

      # Manual build with explicit --allow-onroad: allowed.
      res = run_case("1", boot_mode=0, allow_onroad=1, manager_running=1)
      self.assertEqual(res.returncode, 0, res.stderr)
      self.assertIn("STALE=0 RC=0", res.stdout)

      # Offroad (IsOnroad=0): allowed without stale flag.
      res = run_case("0", boot_mode=1, allow_onroad=0, manager_running=1)
      self.assertEqual(res.returncode, 0, res.stderr)
      self.assertIn("STALE=0 RC=0", res.stdout)


if __name__ == "__main__":
  unittest.main()
