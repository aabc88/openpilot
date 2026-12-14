"""Cross-check the native service catalog without importing hardware, Params or starting any process."""
import ast
import json
import os
import subprocess
import sys
from enum import IntFlag
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch  # noqa: TID251 - standalone ARM64 probe uses stdlib mocks without a test runner

ROOT = Path(__file__).resolve().parents[2]


def definitions(path, names, **bindings):
  """Extract only pure source definitions so hardware imports never run on the host."""
  tree = ast.parse((ROOT / path).read_text())
  tree.body = [node for node in tree.body if getattr(node, "name", None) in names or
               isinstance(node, ast.Assign) and any(getattr(t, "id", None) in names for t in node.targets)]
  exec(compile(tree, path, "exec"), bindings)
  return SimpleNamespace(**{name: bindings[name] for name in names})


HYUNDAI = definitions("opendbc_repo/opendbc/car/hyundai/values.py", {"HyundaiFlags", "is_hda1_ccnc"}, IntFlag=IntFlag)
LANE = definitions("openpilot/selfdrive/ssikssik/lane_type/marking.py", {"RATES"})
SIGNAL = definitions("openpilot/selfdrive/ssikssik/signal_mode.py", {"read_mode"}, PARAM="SignalAssistMode")


class Process:
  def __init__(self, name, module, predicate, enabled=True, sigkill=False, restart_if_crash=False, spawn=False):
    self.name, self.enabled, self.restart, self.predicate = name, enabled, restart_if_crash, predicate
    self.proc = None


class Native(Process):
  def __init__(self, name, cwd, argv, predicate, enabled=True, sigkill=False):
    super().__init__(name, cwd, predicate, enabled, sigkill)


def python_plan(case):
  # Load the actual list, classes and predicate functions, including the BT2
  # timer. Replace process constructors and external inputs, never the list.
  path = ROOT / "openpilot/system/manager/process_config.py"
  tree = ast.parse(path.read_text())
  tree.body = tree.body[next(i for i, node in enumerate(tree.body) if isinstance(node, ast.FunctionDef)):]
  device = case["device"]
  pc = device in ("linux", "darwin")
  frame = case["frames"][0]
  params = SimpleNamespace(get_bool=lambda k: values.get(k, 0) == 1, get_int=lambda k: values.get(k, 0),
                           put_bool=lambda k, v: values.update({k: int(v)}))
  api = SimpleNamespace(should_run=lambda *args: True)
  jet = definitions("openpilot/jetlink_adapter.py", {"OWNER", "USB_KEY", "should_run"},
                    hooks=lambda: api if frame["jetlink"] else None)
  config = {"PC": pc, "TICI": not pc, "WEBCAM": case["webcam"], "BODYTELEOP_AVAILABLE": case["bodyteleop"],
            "SSIKSSIK_WEB_EXTERNAL": case["external"], "HARDWARE": SimpleNamespace(get_device_type=lambda: device),
            "sys": sys, "platform": SimpleNamespace(system=lambda: "Darwin" if device == "darwin" else "Linux"),
            "time": SimpleNamespace(monotonic=lambda: frame["now"] / 1000),
            "os": SimpleNamespace(path=SimpleNamespace(exists=lambda path: {
              "/dev/ttyHS0": frame["tty"], "/persist/comma/use-quectel-gps": frame["quectel"]}[path])),
            "bt2_status": lambda: "waiting" if frame["waiting"] else None, "comma_connect_enabled": lambda: case["connect"],
            "car": SimpleNamespace(CarParams=object), "Params": object, "jetlink_adapter": jet, "runtime_binaries": dict,
            "PythonProcess": Process, "NativeProcess": Native,
            "DaemonProcess": lambda name, module, key, enabled: Process(name, module, lambda *_: True, enabled)}
  exec(compile(tree, str(path), "exec"), config)
  procs = config["procs"]
  entries = [[p.name, p.enabled, p.restart] for p in procs]
  decisions = []
  modules = {"opendbc.car.hyundai.values": HYUNDAI, "openpilot.selfdrive.ssikssik.lane_type.marking": LANE,
             "openpilot.selfdrive.modeld.signal_color_shadow": SimpleNamespace(requested=lambda: SIGNAL.read_mode(params) > 0)}
  with patch.dict(sys.modules, modules):
    for frame in case["frames"]:
      values = dict(frame["params"])
      cp = SimpleNamespace(notCar=frame["not_car"], brand=frame["brand"], flags=frame["flags"])
      config["managed_processes"]["ssikssik_bt2"].proc = object() if frame["running"] else None
      run = [p.name for p in procs if p.enabled and p.predicate(frame["started"], params, cp)]
      decisions.append([run, params.get_bool("UbloxAvailable")])
  return {"entries": entries, "decisions": decisions}


def cases():
  keys = ("DisableLogging", "JoystickDebugMode", "LongitudinalManeuverMode", "LateralManeuverMode", "IsDriverViewEnabled",
          "DriverMonitoringEnabled", "DriverMonitoringSessionDisabled", "ShareData", "CarrotVisionEnabled", "HardwareC3xLite",
          "SoftwareMenu", "ObdBleDongle", "SsikssikJetlinkUSB", "UbloxAvailable")
  for device in ("mici", "tici", "tizi", "linux", "darwin"):
    for variant in range(4):
      frames = []
      for i in range(96):
        # Pairwise variation plus explicit parked/update transitions.
        params = {k: ((i * 37 + j * 13 + variant * 7) >> (j % 6)) & 1 for j, k in enumerate(keys)}
        params.update(SignalAssistMode=i % 5-1, ClusterHud=i % 3, CcncLaneTypeDetection=i % 5)
        frames.append({"now": i * 5000, "started": 8 <= i < 55, "not_car": i % 7 == 0,
                       "brand": "hyundai" if i % 6 else "other", "flags": (0, 8200, 8201, 8192)[i % 4],
                       "tty": bool(i & 1), "quectel": bool(i & 2), "jetlink": i % 3 != 0,
                       "waiting": device == "mici" and variant == 0 and i < 69, "running": i in (4, 5, 8), "params": params})
      yield {"device": device, "webcam": variant == 1, "external": variant == 2, "connect": variant == 3,
             "bodyteleop": variant % 2 == 0, "frames": frames}


def binary_names():
  build = json.loads((ROOT / "rust/ci/runtime/build-args.json").read_text())
  binaries = {build[i+1] for i, arg in enumerate(build) if arg == "--bin"}
  if not binaries or any(Path(name).name != name or name in ("", "..") for name in binaries):
    raise ValueError("invalid native build list")
  return binaries


def check(release, *, package=None):
  binaries = binary_names()
  directory = release if package is None else package / "rust/bin"
  for name in sorted(binaries):
    path = directory / name
    with path.open("rb") as stream:
      header = stream.read(20)
    if not os.access(path, os.X_OK) or header[:6] != b"\x7fELF\x02\x01" or header[18:20] != b"\xb7\x00":
      raise ValueError(f"not an executable ARM64 target: {name}")
  print(f"{len(binaries)} ARM64 executables verified")
  scenarios = list(cases())
  run = subprocess.run([release / "examples/ssikssik_plan"], input="".join(json.dumps(c) + "\n" for c in scenarios),
                       capture_output=True, text=True, check=True)
  comparisons = 0
  for i, (case, data) in enumerate(zip(scenarios, run.stdout.splitlines(), strict=True)):
    rust, python = json.loads(data), python_plan(case)
    for key in python:
      for j, (want, got) in enumerate(zip(python[key], rust[key], strict=True)):
        if want != got:
          raise ValueError(f"{case['device']} {i}/{key}/{j}: Python={want}, Rust={got}")
    comparisons += len(python["entries"]) * len(python["decisions"])
  names = [name for name, _, _ in python["entries"]]
  env = None if package is None else dict(os.environ, LD_LIBRARY_PATH=str(directory / "lib"))
  inspection = json.loads(subprocess.check_output([directory / "openpilot-manager", "--inspect",
                                                  "--root", package or ROOT, "--bin-dir", directory], env=env))
  if [e["name"] for e in inspection] != names or len(set(names)) != len(names):
    raise ValueError("native manager registration differs from Python")
  missing = [e["name"] for e in inspection if "argv" not in e]
  if missing:
    raise ValueError(f"check native coverage {missing}")
  launcher = ["--launcher", str(directory / "openpilot-process-child")]
  peripherals = {"ssikssik_bt2": "ssikssik-bt2", "ccnc_lane_type": "ssikssik-ccnc-lane-type", "obdd": "ssikssik-obdd"}
  extra = {"ssikssik_bt2": ["--auto"], "obdd": [], "ccnc_lane_type": [],
           "ssikssik_vision_encoderd": ["--carrot-vision-road"], "stream_encoderd": ["--stream"], "jetlinkd": ["--run"],
           "sensord": launcher, "pigeond": launcher}
  for entry in inspection:
    # Rust serializes OsString losslessly as Unix bytes on this platform.
    argv = [os.fsdecode(bytes(arg["Unix"])) for arg in entry["argv"]]
    binary = Path(argv[0])
    if binary.parent != directory or binary.name not in binaries:
      raise ValueError(f"missing binary for {entry['name']}")
    if entry["name"] in peripherals and (binary.name != peripherals[entry["name"]] or not entry["ready"]):
      raise ValueError(f"check executable and required files for {entry['name']}")
    if entry["name"] in extra and argv[1:] != extra[entry["name"]]:
      raise ValueError(f"incorrect arguments for {entry['name']}")
  print(f"{comparisons} service decisions match, {len(names)-len(missing)}/{len(names)} native bindings")
  unavailable = [e for e in inspection if not e["ready"]]
  print(f"{len(names) - len(unavailable)}/{len(names)} services ready for startup checks")
  if unavailable:
    if package is not None:
      raise ValueError("\n".join(f"{e['name']}: {e['error']}" for e in unavailable))
    print("Missing companion files:", ", ".join(e["name"] for e in unavailable))


if __name__ == "__main__":
  check(Path(sys.argv[1]).resolve())
