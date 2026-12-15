"""Linux host fixtures. No real device paths, timer, sudo or reboot."""
import hashlib
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path


HELPER = Path(__file__).resolve().parents[1] / "ssikssik_trial_once.sh"


@unittest.skipUnless(sys.platform.startswith("linux"), "Linux boot script")
class TestTrial(unittest.TestCase):
  def exercise(self, failure):
    with tempfile.TemporaryDirectory() as tmp:
      root = Path(tmp)
      stage = root / "stage"
      stage.mkdir()
      original = '#!/bin/bash\necho default >> "$PWD/events"\n'
      for name in ("original", "previous"):
        (stage / name).write_text(original)
        (stage / name).chmod(0o700)
      (root / "continue.sh").write_text("one-shot")
      (stage / "armed-boot").write_text("old")
      (stage / "mount-app").touch()
      monitor = stage / "ssikssik_bench"
      monitor.write_text('#!/bin/bash\ntest "$NOBOARD" = 1 && test "$1" = --idle || exit 2\n'
                         'echo sample > "$2"\ntest "$failure" != observer\n')
      monitor.chmod(0o700)
      (stage / "launch-app").touch()
      (stage / "block").write_text("pandad,_pandad,card,obdd,controlsd,selfdrived,ssikssik_bt2,jetlinkd" if failure != "block" else "card")
      names = ["mount-app", "launch-app", "block", "ssikssik_bench"]
      (stage / "trial.sha256").write_text("".join(f"{hashlib.sha256((stage / name).read_bytes()).hexdigest()}  {name}\n" for name in names))
      if failure == "corrupt":
        (stage / "mount-app").write_text("corrupt")
      if failure == "backup":
        (stage / "previous").unlink()
      if failure == "original":
        (stage / "original").write_text("damaged")
      if failure == "same-boot":
        (stage / "armed-boot").write_text("new")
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
        ssikssik_trial_once "$2" "$2/stage" new "$4"
      """, "_", str(HELPER), tmp, failure, hashlib.sha256(original.encode()).hexdigest()], check=True, timeout=5)
      self.assertEqual((root / "continue.sh").read_text(), original)
      events = (stage / "events").read_text().splitlines()
      if failure in ("corrupt", "backup", "block", "original", "same-boot"):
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
    for failure in ("timer", "launcher", "observer", "none", "corrupt", "backup", "block", "original", "same-boot"):
      with self.subTest(failure=failure):
        self.exercise(failure)
