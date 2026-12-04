import os
import shutil
import subprocess
import sys
from pathlib import Path

import pytest


ROOT = Path(__file__).resolve().parents[2]


@pytest.fixture
def boot(tmp_path):
  git_bash = Path(os.environ.get("ProgramFiles", "C:/Program Files")) / "Git/bin/bash.exe"
  bash = str(git_bash) if os.name == "nt" and git_bash.is_file() else shutil.which("bash")
  if not bash:
    pytest.skip("Bash is required for the AGNOS boot script")

  def script(path, body):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(body, encoding="utf-8", newline="\n")
    path.chmod(0o755)

  # Isolate AGNOS's absolute state locations from the host while testing the actual selection logic.
  source = (ROOT / "scripts/start_tailscale.sh").read_text(encoding="utf-8")
  script(tmp_path / "start.sh", source.replace("/data", "./data").replace(" /var/lib/tailscale", " ./var/lib/tailscale"))
  # State migration is tested separately; it must never mount anything on the test host.
  helper = (ROOT / "scripts/tailscale_native_state.sh").read_text(encoding="utf-8")
  script(tmp_path / "tailscale_native_state.sh", helper + '\nprepare_native_state() { echo "$*" >> native-state-calls; }\n')
  cli = tmp_path / "data/tailscale/tailscale"
  script(cli, '''#!/bin/bash
echo "cli $*" >> calls
if [[ "$1" == status ]]; then
  state=$BACKEND_STATE
  if [[ "$state" == StartingThenStopped ]]; then
    if [[ -f .polled ]]; then state=Stopped; else state=Starting; touch .polled; fi
  fi
  printf '{"BackendState":"%s"}\\n' "$state"
elif [[ "$1" == up ]]; then
  exit "$UP_RESULT"
fi
''')
  daemon = tmp_path / "fake-daemon"
  script(daemon, '#!/bin/bash\necho "daemon $*" >> calls\n')
  script(tmp_path / "install_tailscale.sh", '''#!/bin/bash
echo install >> calls
mkdir -p ./data/carrot-tailscale/bin
cp fake-daemon ./data/carrot-tailscale/bin/tailscaled
''')
  probe = '''source ./start.sh
command() {
  # Never discover a Tailscale binary from the developer machine.
  if [[ "$1" == -v && ( "$2" == tailscale || "$2" == tailscaled ) ]]; then return 1; fi
  builtin command "$@"
}
pgrep() {
  [[ "$LIVE" == 1 ]] || return 1
  echo 1234
}
readlink() {
  if [[ "$1 $2" == "-e /proc/1234/exe" ]]; then realpath -e "$DAEMON_EXE"; else builtin command readlink "$@"; fi
}
# The fixture files represent AGNOS-owned binaries on a developer filesystem.
stat() {
  if [[ -n "$UNTRUSTED" && "${!#}" == */"$UNTRUSTED" ]]; then echo 'comma 777'; else echo 'root 755'; fi
}
install() { [[ "$1 $2 $3" == "-d -m 0700" ]] && mkdir -p -- "$4"; }
systemctl() {
  case "$1" in
    show) if [[ "${!#}" == tailscaled.service ]]; then echo "$UNIT"; else echo not-found; fi ;;
    is-active) [[ "$UNIT_ACTIVE" == 1 ]] ;;
    start) echo "service $2" >> calls ;;
    *) return 90 ;;
  esac
}
python3() { "$TEST_PYTHON" "$@"; }
sleep() { :; }
if [[ -n "$ACTION" ]]; then
  export -f command stat pgrep readlink
  bash ./start.sh "$ACTION"
else
  start_tailscale
fi
'''

  def run(*, unit="not-found", live=False, unit_active=False, backend="Running", has_daemon=False, up_result=0, action="",
          daemon_exe="", untrusted="", check=True):
    if has_daemon:
      shutil.copy2(daemon, cli.with_name("tailscaled"))
    result = subprocess.run([bash, "-c", probe], cwd=tmp_path, capture_output=True, encoding="utf-8", timeout=12,
                            env={**os.environ, "LIVE": str(int(live)), "UNIT": unit, "BACKEND_STATE": backend,
                                 "UNIT_ACTIVE": str(int(unit_active)), "ACTION": action, "UP_RESULT": str(up_result),
                                 "DAEMON_EXE": daemon_exe, "UNTRUSTED": untrusted,
                                 "TEST_PYTHON": Path(sys.executable).as_posix()})
    if check:
      assert result.returncode == 0, result.stdout + result.stderr
    calls = tmp_path / "calls"
    return result, calls.read_text(encoding="utf-8").splitlines() if calls.exists() else []

  return run


@pytest.mark.parametrize("backend,up", [("Running", False), ("NeedsLogin", False), ("NeedsMachineAuth", False), ("Stopped", True)])
def test_existing_daemon_keeps_identity_and_preferences(boot, backend, up):
  result, calls = boot(live=True, backend=backend)
  assert calls == ["cli status --json --peers=false"] + (["cli up"] if up else [])
  if backend == "NeedsLogin":
    assert "sudo " in result.stdout and "tailscale up" in result.stdout


@pytest.mark.parametrize("unit,expected", [("masked", []), ("loaded", ["service tailscaled.service", "cli status --json --peers=false"])])
def test_use_installed_unit_or_honor_mask(boot, unit, expected):
  _, calls = boot(unit=unit)
  assert calls == expected


@pytest.mark.parametrize("active", [False, True])
def test_live_daemon_keeps_its_own_service(boot, tmp_path, active):
  _, calls = boot(live=True, unit="loaded", unit_active=active)
  prep = tmp_path / "native-state-calls"
  assert prep.exists() == active
  assert calls == (["service tailscaled.service"] if active else []) + ["cli status --json --peers=false"]


@pytest.mark.parametrize("action,expected", [("login", "cli up"), ("status", "cli status")])
def test_device_terminal_commands(boot, action, expected):
  _, calls = boot(action=action)
  assert calls == [expected]


@pytest.mark.parametrize("action", ["status", "login", ""])
def test_versioned_native_daemon_uses_its_sibling_cli(boot, tmp_path, action):
  version = tmp_path / "data/tailscale_1.80.0_arm64"
  (tmp_path / "data/tailscale").rename(version)
  shutil.copy2(tmp_path / "fake-daemon", version / "tailscaled")
  _, calls = boot(live=True, unit="loaded", unit_active=True, action=action, daemon_exe="./data/tailscale_1.80.0_arm64/tailscaled")
  assert calls == {"status": ["cli status"], "login": ["cli up"],
                   "": ["service tailscaled.service", "cli status --json --peers=false"]}[action]


@pytest.mark.parametrize("untrusted", ["tailscale", "tailscaled", "tailscale_1.80.0_arm64"])
def test_versioned_native_daemon_rejects_writable_files_and_directory(boot, tmp_path, untrusted):
  version = tmp_path / "data/tailscale_1.80.0_arm64"
  (tmp_path / "data/tailscale").rename(version)
  shutil.copy2(tmp_path / "fake-daemon", version / "tailscaled")
  result, calls = boot(live=True, action="status", daemon_exe="./data/tailscale_1.80.0_arm64/tailscaled", untrusted=untrusted, check=False)
  assert result.returncode != 0
  assert calls == []


def test_starting_daemon_is_rechecked_before_resuming(boot):
  _, calls = boot(live=True, backend="StartingThenStopped")
  assert calls == ["cli status --json --peers=false"] * 2 + ["cli up"]


def test_transient_resume_failure_allows_systemd_retry(boot):
  result, calls = boot(unit="loaded", backend="Stopped", up_result=1, check=False)
  assert result.returncode != 0 and calls[-1] == "cli up"
  assert "install" not in calls


def test_keep_existing_standalone_state(boot, tmp_path):
  state = tmp_path / "data/tailscale/tailscaled.state"
  state.write_bytes(b"test node state")
  _, calls = boot(has_daemon=True)
  assert "daemon --statedir=./data/tailscale --state=./data/tailscale/tailscaled.state" in calls
  assert "install" not in calls
  assert state.read_bytes() == b"test node state"


def test_ambiguous_identities_are_never_overwritten(boot, tmp_path):
  for name in ("tailscale", "tailscale-state"):
    folder = tmp_path / "data" / name
    folder.mkdir(exist_ok=True)
    (folder / "tailscaled.state").write_bytes(name.encode())
  result, calls = boot(check=False)
  assert result.returncode != 0
  assert calls == []


def test_first_install_reuses_managed_directory_on_second_boot(boot, tmp_path):
  _, first = boot()
  state = tmp_path / "data/carrot-tailscale/state/tailscaled.state"
  assert state.parent.is_dir()
  state.write_bytes(b"enrolled after first boot")
  (tmp_path / "calls").unlink()
  _, second = boot()
  daemon = "daemon --statedir=./data/carrot-tailscale/state --state=./data/carrot-tailscale/state/tailscaled.state"
  assert "install" in first and "install" not in second
  assert first.count(daemon) == second.count(daemon) == 1
  assert state.read_bytes() == b"enrolled after first boot"


def test_vpn_runs_outside_the_build_lock_and_only_on_agnos():
  launcher = (ROOT / "launch_chffrplus.sh").read_text(encoding="utf-8")
  launch = launcher[launcher.index("function launch {"):]
  block = launch.split("# hardware specific init", 1)[0].rsplit("if [ -f /AGNOS ]; then", 1)[1].split("  fi", 1)[0]
  assert "--unit=carrot-tailscale" in block
  assert "systemd-run --no-block" in block and "--property=Restart=on-failure" in block
  assert '"$DIR/scripts/start_tailscale.sh" 9>&- </dev/null &' in block
