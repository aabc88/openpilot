"""Linux host fixtures. No real device paths, timer, sudo or reboot."""
import hashlib
import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path


HELPER = Path(__file__).resolve().parents[1] / "ssikssik_trial_once.sh"


@unittest.skipUnless(sys.platform.startswith("linux"), "Linux boot script")
class TestTrial(unittest.TestCase):
  rejected = ("move-error", "copy-corrupt", "both-moves-fail", "corrupt", "backup", "previous-link",
              "original", "system-reset", "system-reset-link", "safe-staging", "safe-staging-link",
              "block", "same-boot", "bad-boot", "extra-line",
              "marker-link", "manifest-link", "missing-entry", "duplicate-entry", "empty-launch",
              "samples-link", "log-link", "old-log", "old-samples", "lock-error", "worker-link", "worker-fifo")

  def seed_params(self, root: Path) -> dict[str, bytes]:
    params_d = root / "params" / "d"
    params_d.mkdir(parents=True)
    expected = {
      "DongleId": b"0123456789abcdef",
      "LanguageSetting": b"main_ko",
      "CarParamsPersistent": b"\x00\x01\x7f\x80\xffpersisted",
    }
    for name, payload in expected.items():
      (params_d / name).write_bytes(payload)
    return expected

  def assert_params_preserved(self, root: Path, expected: dict[str, bytes]) -> None:
    params_d = root / "params" / "d"
    actual = {p.name: p.read_bytes() for p in params_d.iterdir()}
    self.assertEqual(actual, expected)

  def exercise(self, failure):
    with tempfile.TemporaryDirectory() as tmp:
      root = Path(tmp)
      params_snapshot = self.seed_params(root)
      stage = root / "stage"
      stage.mkdir()
      original = '#!/bin/bash\nflock -n "$PWD" true || exit 93\necho default >> "$PWD/events"\n'
      for name in ("original", "previous"):
        (stage / name).write_text(original)
        (stage / name).chmod(0o700)
      (root / "continue.sh").write_text("one-shot")
      marker = stage / "armed-boot"
      marker.write_text("a" * 64 + "\n")
      (stage / "mount-app").write_text("#!/bin/bash\n")
      monitor = stage / "ssikssik_bench"
      monitor.write_text('#!/bin/bash\ntest "$NOBOARD" = 1 && test "$1" = --idle || exit 2\n'
                         'echo sample > "$2"\ntest "$failure" != observer\n')
      monitor.chmod(0o700)
      (stage / "launch-app").write_text("" if failure == "empty-launch" else "#!/bin/bash\n")
      (stage / "block").write_text("pandad,_pandad,card,obdd,controlsd,selfdrived,ssikssik_bt2,jetlinkd" if failure != "block" else "card")
      names = ["mount-app", "launch-app", "block", "ssikssik_bench"]
      if failure == "missing-entry":
        names.remove("block")
      if failure == "duplicate-entry":
        names.append("launch-app")
      if failure == "panel":
        (stage / "collect-panel").write_text("#!/bin/bash\n")
        names.append("collect-panel")
      manifest = stage / "trial.sha256"
      manifest.write_text("".join(f"{hashlib.sha256((stage / name).read_bytes()).hexdigest()}  {name}\n" for name in names))
      if failure == "corrupt":
        (stage / "mount-app").write_text("corrupt")
      if failure in ("worker-link", "worker-fifo"):
        worker = stage / "launch-app"
        target = worker.rename(stage / "other")
        if failure == "worker-link":
          worker.symlink_to(target)
        else:
          os.mkfifo(worker)
      if failure == "backup":
        (stage / "previous").unlink()
      if failure == "previous-link":
        (stage / "previous").unlink()
        (stage / "previous").symlink_to(stage / "original")
      if failure == "original":
        (stage / "original").write_text("damaged")
      if failure == "system-reset":
        (root / "__system_reset__").touch()
      if failure == "system-reset-link":
        (root / "__system_reset__").symlink_to(root / "nonexistent-reset")
      if failure == "safe-staging":
        (root / "safe_staging").mkdir()
      if failure == "safe-staging-link":
        (root / "safe_staging").symlink_to(root / "nonexistent-staging")
      if failure == "same-boot":
        marker.write_text("b" * 64 + "\n")
      if failure == "bad-boot":
        marker.write_text("truncated\n")
      if failure == "extra-line":
        marker.write_text("b" * 64 + "\nextra\n")
      if failure in ("marker-link", "manifest-link"):
        f = marker if failure == "marker-link" else manifest
        f.symlink_to(f.rename(stage / "copy"))
      if failure in ("samples-link", "log-link"):
        (stage / ("trial.log" if failure == "log-link" else "samples.jsonl")).symlink_to(root / "outside")
      if failure in ("old-log", "old-samples"):
        (stage / ("trial.log" if failure == "old-log" else "samples.jsonl")).touch()
      subprocess.run(["bash", "-c", """
        source "$1"
        export failure=$3
        sudo() {
          cmp -s original ../continue.sh || exit 91
          case "$2" in
            systemd-run) echo timer >> events; [[ $failure != timer ]] ;;
            -E) echo launch >> events; [[ $failure != launcher ]] ;;
            *) exit 92 ;;
          esac
        }
        sleep() { echo waiting >> events; }
        if [[ $failure == move-error || $failure == copy-corrupt || $failure == both-moves-fail ]]; then
          cp() {
            command cp "$@" || return 1
            if [[ $failure == copy-corrupt ]]; then echo damaged >> "$4"; fi
          }
          mv() {
            if [[ $3 == previous || $failure == both-moves-fail ]]; then return 1; fi
            command mv "$@"
          }
        elif [[ $failure == lock-error ]]; then
          flock() { return 1; }
        elif [[ $failure == concurrent ]]; then
          exec 8<"$2/stage"
          flock -n 8
          (ssikssik_trial_once "$2" "$2/stage" "$5" "$4")
          [[ $(cat "$2/continue.sh") == one-shot && ! -e "$2/stage/events" ]]
          flock -u 8
        fi
        (ssikssik_trial_once "$2" "$2/stage" "$5" "$4")
        if [[ $failure == repeat ]]; then
          ssikssik_trial_once "$2" "$2/stage" "$5" "$4"
          flock -n "$2/stage" true
        fi
      """, "_", str(HELPER), tmp, failure, hashlib.sha256(original.encode()).hexdigest(), "b" * 64], check=True, timeout=5)
      persistent_failure = failure in ("copy-corrupt", "both-moves-fail")
      self.assertEqual((root / "continue.sh").read_text(), "one-shot" if persistent_failure else original)
      self.assertFalse((root / "continue.sh").is_symlink())
      self.assertFalse(list(root.glob(".ssikssik-restore.*")))
      events = (stage / "events").read_text().splitlines()
      self.assertFalse((root / "outside").exists())
      self.assert_params_preserved(root, params_snapshot)
      if failure in self.rejected:
        self.assertEqual(events, ["default"])
      elif failure == "timer":
        self.assertEqual(events, ["timer", "default"])
      else:
        self.assertEqual(events, ["timer", "launch", "waiting"])
        self.assertTrue((stage / "samples.jsonl").exists())
        record = (stage / "trial.log").read_text()
        self.assertIn("launcher-failed" if failure == "launcher" else "launcher-exited", record)
        self.assertIn("observation-failed" if failure == "observer" else "observation-complete", record)

  def test_return_timer_is_independent_of_both_children(self):
    for failure in ("timer", "launcher", "observer", "none", "panel", "repeat", "concurrent", *self.rejected):
      with self.subTest(failure=failure):
        self.exercise(failure)

  def test_both_backups_missing_or_corrupt_fail_closed_and_preserve_params(self):
    original = '#!/bin/bash\necho default >> "$PWD/events"\n'
    expected_sha = hashlib.sha256(original.encode()).hexdigest()
    for mode in ("missing", "corrupt"):
      with self.subTest(mode=mode), tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        params_snapshot = self.seed_params(root)
        stage = root / "stage"
        stage.mkdir()
        (root / "continue.sh").write_text("one-shot")
        if mode == "corrupt":
          for name in ("previous", "original"):
            (stage / name).write_text("damaged")
            (stage / name).chmod(0o700)
        result = subprocess.run(["bash", "-c", """
          source "$1"
          sudo() { exit 99; }
          status=0
          ssikssik_trial_once "$2" "$2/stage" "$4" "$3" || status=$?
          flock -n "$2/stage" true || exit 94
          exit "$status"
        """, "_", str(HELPER), tmp, expected_sha, "b" * 64], timeout=5)
        self.assertEqual(result.returncode, 1)
        self.assertEqual((root / "continue.sh").read_text(), "one-shot")
        self.assertFalse((stage / "events").exists())
        self.assertFalse((stage / "samples.jsonl").exists())
        self.assertFalse((stage / "trial.log").exists())
        self.assertFalse(list(root.glob(".ssikssik-restore.*")))
        self.assert_params_preserved(root, params_snapshot)
