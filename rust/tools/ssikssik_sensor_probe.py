"""ARM64 Linux host test of the isolated sensor bundle. No device nodes or real vehicle input."""
import os
import platform
import runpy
import shutil
import signal
import subprocess
import sys
import tempfile
import time
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[2]
TOPICS = {"locationd": "livePose", "lagd": "liveDelay", "calibrationd": "liveCalibration",
          "paramsd": "liveParameters", "ubloxd": "ubloxGnss"}


def check_shutdown(commands, env, temp, sig):
  queue = Path("/dev/shm") / ("msgq_" + env["OPENPILOT_PREFIX"])
  queue.mkdir(mode=0o700)
  children = {}
  try:
    for name in TOPICS:
      children[name] = subprocess.Popen([ROOT / commands[name]], cwd=temp, env=env, stdin=subprocess.DEVNULL)
    deadline = time.monotonic() + 10
    while True:
      missing = [name for name, topic in TOPICS.items() if not (queue / f"{topic}.rust-publisher-lock").exists()]
      if any(child.poll() is not None for child in children.values()):
        raise RuntimeError("sensor exited before shutdown request")
      if not missing:
        break
      if time.monotonic() > deadline:
        raise TimeoutError(f"publisher registration failed for {missing}")
      time.sleep(0.05)
    for child in children.values():
      child.send_signal(sig)
    for name, child in children.items():
      if child.wait(timeout=5) != 0:
        raise RuntimeError(f"{name} failed {sig.name} shutdown with {child.returncode}")
  finally:
    for child in children.values():
      if child.poll() is None:
        child.kill()
        child.wait()
    shutil.rmtree(queue)
  print(f"{len(children)} publishers registered and stopped normally on {sig.name}")


def main():
  if (platform.system(), platform.machine()) != ("Linux", "aarch64") or any(Path(p).exists() for p in ("/TICI", "/AGNOS", "/data/openpilot")):
    raise SystemExit("Use a separate ARM64 Linux host")
  mocks = {"openpilot.common.basedir": SimpleNamespace(BASEDIR=str(ROOT)),
           "openpilot.selfdrive.ssikssik.bluetooth.support": SimpleNamespace(c4_variant=lambda: "20.8-ssikssik-bt2")}
  with patch.dict(sys.modules, mocks), patch.dict(os.environ, SSIKSSIK_RUST="sensors"):
    runtime = runpy.run_path(str(ROOT / "openpilot/system/manager/rust_runtime.py"))
    commands = runtime["runtime_binaries"]()
  if set(commands) != set(runtime["SERVICES"]) | set(runtime["SENSORS"]):
    raise RuntimeError("missing or inconsistent sensors bundle or build metadata")
  with tempfile.TemporaryDirectory() as temp:
    env = dict(HOME=temp, PATH=os.defpath, OPENPILOT_PREFIX="rust-probe-" + Path(temp).name,
               PARAMS_ROOT=f"{temp}/params", LOG_ROOT=f"{temp}/log")
    for name in runtime["SENSORS"]:
      command = runtime["runtime_command"](name, commands[name])
      subprocess.run([*command, "--help"], cwd=ROOT, env=env, stdout=subprocess.DEVNULL, check=True, timeout=5)
    for sig in (signal.SIGINT, signal.SIGTERM):
      check_shutdown(commands, env, temp, sig)


if __name__ == "__main__":
  main()
