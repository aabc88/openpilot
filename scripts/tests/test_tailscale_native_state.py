import os
import shutil
import subprocess
from pathlib import Path

import pytest


@pytest.fixture
def native(tmp_path):
  git_bash = Path(os.environ.get("ProgramFiles", "C:/Program Files")) / "Git/bin/bash.exe"
  bash = str(git_bash) if os.name == "nt" and git_bash.is_file() else shutil.which("bash")
  if not bash:
    pytest.skip("AGNOS scripts require Bash")
  source = Path(__file__).resolve().parents[1] / "tailscale_native_state.sh"
  script = source.read_text(encoding="utf-8").replace("live=/var/lib/tailscale", "live=live").replace("envfile=/etc/default/tailscaled", "envfile=defaults")
  (tmp_path / "subject.sh").write_text(script, encoding="utf-8", newline="\n")
  (tmp_path / "live").mkdir()
  (tmp_path / "defaults").write_text('PORT="41641"\nFLAGS=""\n', encoding="utf-8")
  wrapper = r"""
    . ./subject.sh
    managed_dir=managed
    systemctl() {
      if [[ "$1" != show ]]; then
        echo "$1" >> calls
        if [[ "$1" == stop && -f racing ]]; then cp racing live/tailscaled.state; fi
        return 0
      fi
      case "$3" in
        ExecStart) echo 'argv[]=/usr/sbin/tailscaled --state=/var/lib/tailscale/tailscaled.state --socket=/run/tailscale/tailscaled.sock --port=${PORT} $FLAGS ;' ;;
        ActiveState) echo "$ACTIVE" ;;
        MainPID) echo 55 ;;
        DropInPaths) echo "$DROP_IN" ;;
        *) return 1 ;;
      esac
    }
    stat() { case "$2" in %a) echo 755;; %u:%a) echo 0:700;; %u) echo 0;; *) return 1;; esac; }
    pgrep() { if [[ "$ACTIVE" == active ]]; then echo 55; else return 1; fi; }
    mount() { echo "mount $*" >> calls; }
    findmnt() { echo "$MOUNT_LAYOUT"; }
    flock() { :; }
    find_binary() { echo tailscale; }
    timeout() { printf '{"BackendState":"%s"}\n' "$BACKEND"; }
    python3() { if [[ "$BACKEND" == NeedsLogin ]]; then echo NeedsLogin; else echo Running; fi; }
    prepare_native_state tailscaled.service
  """

  def run(active="inactive", backend="NeedsLogin", layout="/var tmpfs", dropin=""):
    env = {**os.environ, "ACTIVE": active, "BACKEND": backend, "MOUNT_LAYOUT": layout, "DROP_IN": dropin}
    subprocess.run([bash, "-c", wrapper], cwd=tmp_path, env=env, check=True, capture_output=True)
    calls = tmp_path / "calls"
    return calls.read_text().splitlines() if calls.exists() else []

  return run


def test_native_adoption_quiesces_writer_and_copies_entire_state(native, tmp_path):
  (tmp_path / "live/tailscaled.state").write_bytes(b"stored preferences")
  (tmp_path / "live/certs").mkdir()
  (tmp_path / "live/certs/key").write_bytes(b"test fixture")
  assert native(active="active") == ["stop", "mount --bind managed/native-state live", "start"]
  assert (tmp_path / "managed/native-state/tailscaled.state").read_bytes() == b"stored preferences"
  assert (tmp_path / "managed/native-state/certs/key").read_bytes() == b"test fixture"


@pytest.mark.parametrize("contents,backend,expected", [
  (b"{}", "NeedsLogin", ["stop", "mount --bind managed/native-state live", "start"]),
  (b"{}", "Running", []),
  (b"other identity", "NeedsLogin", []),
])
def test_native_restore_requires_pristine_logged_out_boot(native, tmp_path, contents, backend, expected):
  (tmp_path / "managed/native-state").mkdir(parents=True)
  (tmp_path / "managed/native-state/tailscaled.state").write_bytes(b"saved identity")
  (tmp_path / "live/tailscaled.state").write_bytes(contents)
  assert native(active="active", backend=backend) == expected
  assert (tmp_path / "managed/native-state/tailscaled.state").read_bytes() == b"saved identity"


def test_change_during_stop_keeps_live_identity(native, tmp_path):
  (tmp_path / "managed/native-state").mkdir(parents=True)
  (tmp_path / "live/tailscaled.state").write_bytes(b"{}")
  (tmp_path / "racing").write_bytes(b"new credentials")
  assert native(active="active") == ["stop", "start"]
  assert (tmp_path / "live/tailscaled.state").read_bytes() == b"new credentials"


def test_native_leaves_other_storage_and_configuration_alone(native, tmp_path):
  assert native(layout="/data ext4") == []
  assert native(dropin="/etc/systemd/system/tailscaled.service.d/custom.conf") == []
  (tmp_path / "defaults").write_text('FLAGS="--config=/etc/my-config.json"\n', encoding="utf-8")
  assert native() == []
  assert not (tmp_path / "managed").exists()
