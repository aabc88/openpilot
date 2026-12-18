"""Compare the two web implementations on fresh, synthetic settings.

Run on a disposable Linux host with only loopback and a private tmpfs at
/data. Example: python3 rust/tools/ssikssik_settings_check.py /path/to/openpilot-ssikssik-server
Requires aiohttp, numpy and pycapnp. Build the original params_pyx module first. --extension-dir can point at
an out-of-tree build. Does not start the manager or device service registry.
"""
import argparse
import hashlib
import http.client
import json
import logging
import os
import sys
import tempfile
import time
import types
from contextlib import closing
from pathlib import Path

from ssikssik_web_offline import ROOT, check_host, copy_assets, require
from ssikssik_web_transition import HOST, environment, free_port, running, web_settings

BACKUP = Path("/data/media/params_backup.json")
CATALOG = Path("openpilot/selfdrive/ssikssik_settings.json")


def serve_python(port):
  import openpilot.common
  from aiohttp import web

  if directory := os.getenv("EXTENSION_DIR"):
    openpilot.common.__path__.insert(0, directory)

  # Only device/network adapters and logging are substituted. Require the
  # original compiled Params (the in-memory fallback cannot test a restart).
  logger = types.ModuleType("openpilot.common.swaglog")
  logger.cloudlog = logging.getLogger("offline")
  sys.modules[logger.__name__] = logger
  hardware = types.ModuleType("openpilot.system.hardware")
  hardware.HARDWARE = types.SimpleNamespace(get_device_type=lambda: "pc")
  sys.modules[hardware.__name__] = hardware
  package = types.ModuleType("openpilot.selfdrive.ssikssik.server.features")
  package.__path__ = [str(ROOT / "openpilot/selfdrive/ssikssik/server/features")]
  sys.modules[package.__name__] = package
  system = types.ModuleType(package.__name__ + ".system")
  system.is_drive_engaged = lambda request: False
  sys.modules[system.__name__] = system
  from openpilot.common.params import Params
  from openpilot.selfdrive.ssikssik.server.features import params, settings, web_settings

  require(params.HAS_PARAMS and Path(Params().get_param_path()).resolve().is_relative_to(Path.cwd()), "Params isolation")
  settings.get_device_network_snapshot = lambda: {}
  settings.schedule_popular_value_refresh = lambda app: None
  app = web.Application()
  for feature in (params, settings, web_settings):
    feature.register(app)
  web.run_app(app, host=HOST, port=port, print=None)


def call(port, path, body=None, *, success=True):
  with closing(http.client.HTTPConnection(HOST, port, timeout=10)) as conn:
    conn.request("GET" if body is None else "POST", path, None if body is None else json.dumps(body),
                 {"Content-Type": "application/json"})
    reply = conn.getresponse()
    data = json.loads(reply.read())
    if not success:
      return reply.status, data.get("ok")
    require(reply.status == 200 and data.get("ok", True), f"{path}: {reply.status}, {data.get('error')}")
    return data


def read(port, names):
  result = {}
  for offset in range(0, len(names), 40):
    result.update(call(port, "/api/params_bulk?names=" + ",".join(names[offset:offset+40]))["values"])
  require(set(result) == set(names), "missing bulk results")
  return result


def vehicle_catalogs(root, port):
  """Install only synthetic serialized menu contexts in the test namespace."""
  sys.path[:0] = [str(ROOT), str(ROOT / "opendbc_repo")]
  from openpilot.cereal import car
  from opendbc.car.hyundai.values import CAR, HyundaiFlags, is_hda1_ccnc

  camera = int(HyundaiFlags.CANFD | HyundaiFlags.CAMERA_SCC)

  def scenarios():
    for model in CAR:
      yield model.name, car.CarParams.new_message(brand="hyundai", carFingerprint=model.name,
                                                flags=int(model.config.flags) & 0xffffffff)
    for label, flags in (("hda1", camera), ("hda2", camera | int(HyundaiFlags.CANFD_HDA2))):
      yield label, car.CarParams.new_message(brand="hyundai", carFingerprint="KIA_EV4", flags=flags,
                                             openpilotLongitudinalControl=True, steerControlType="angle")
    yield "ray", car.CarParams.new_message(brand="hyundai", carFingerprint="KIA_RAY_EV",
                                           flags=int(HyundaiFlags.CC_ONLY_CAR | HyundaiFlags.PEDAL_INTERCEPTOR),
                                           openpilotLongitudinalControl=True)
    yield "gm", car.CarParams.new_message(brand="gm", carFingerprint="CHEVROLET_VOLT")
    yield "tesla", car.CarParams.new_message(brand="tesla", carFingerprint="TESLA_MODEL_3", steerControlType="angle")
    yield "mock", car.CarParams.new_message(brand="mock", carFingerprint="ignored")
    yield "notCar", car.CarParams.new_message(brand="gm", carFingerprint="ignored", notCar=True)
    torque = car.CarParams.new_message(brand="toyota", carFingerprint="TOYOTA_PRIUS")
    torque.lateralTuning.init("torque")
    yield "torque", torque

  path = root / "params" / root.name / "CarParamsPersistent"
  require(path.resolve().is_relative_to(root), "invalid namespace")
  digests = {}
  for label, cp in scenarios():
    pending = path.with_suffix(".tmp")
    pending.write_bytes(cp.to_bytes())
    pending.replace(path)
    time.sleep(.02)  # Rust directory refresh interval is 10 ms.
    data = call(port, "/api/settings")
    menu = {k: data[k] for k in ("groups", "categories", "items_by_group", "unit_cycle")}
    names = {i["name"] for group in menu["items_by_group"].values() for i in group}
    require(("CcncLaneTypeDetection" in names) == is_hda1_ccnc(cp), f"HDA1 filter: {label}")
    digests[label] = hashlib.sha256(json.dumps(menu, sort_keys=True).encode()).hexdigest()
  path.unlink()
  return digests


def exercise(root, command, port, extension_dir):
  copy_assets(root)
  import capnp
  env = environment(root)
  env["PYTHONPATH"] = os.pathsep.join((str(ROOT), str(ROOT / "opendbc_repo"), str(Path(capnp.__file__).resolve().parents[1])))
  if extension_dir:
    env["EXTENSION_DIR"] = str(extension_dir.resolve(strict=True))
  env["CARROT_SETTINGS_PATH"] = str(root / CATALOG)
  definitions = json.loads((root / CATALOG).read_text())["params"]
  names = [item["name"] for item in definitions]
  results = {}
  with running(command, env, port):
    results["web_defaults"] = web_settings(port)
    results["web_update"] = web_settings(port, {"web_upload_url": "https://example.invalid", "web_language": "ko"})
    require(results["web_update"]["web_upload_url"] == results["web_defaults"]["web_upload_url"], "editable upload URL")
    catalog = call(port, "/api/settings")
    snapshot = call(port, "/api/settings/snapshot")
    for field in ("categories", "items_by_group", "groups"):
      require(catalog[field] == snapshot["settings"][field], f"snapshot differs from {field}")
    results["catalog"] = {item["name"]: item for items in catalog["items_by_group"].values() for item in items}
    for field in ("values", "device_groups", "device_values"):
      results[field] = snapshot[field]
    toggles = snapshot["device_groups"]["Toggles"] + snapshot["device_groups"]["Developer"]
    controls = [k for k in toggles if k not in {"ExperimentalModeConfirmed", "GithubUsername", "GithubSshKeys"}]
    names += controls + ["LanguageSetting"]
    results["defaults"] = read(port, names)
    changed = {d["name"]: (d["max"] if d["max"] != d["default"] else d["min"])
               for d in definitions if "min" in d}
    changed.update({key: 1 for key in controls})
    changed.update(LanguageSetting="ko", LongitudinalPersonality=2, SoundLanguageSetting="ko")

    def write(values):
      return {k: call(port, "/api/param_set", {"name": k, "value": v}, success=False)
              for k, v in values.items()}

    results["write"] = write(changed)
    results["saved"] = read(port, names)
  with running(command, env, port):
    require(results["web_update"] == web_settings(port), "web preferences lost on restart")
    saved = results["saved"]
    results["restart"] = read(port, names)
    require(saved == results["restart"], "restart lost values")
    internal = ["SsikssikJetlinkWifi", "SsikssikJetlinkWifiStatus"]
    results["internal"] = write({k: {} for k in internal})
    require(all(v == (403, False) for v in results["internal"].values()), "internal setting accepted")
    for bad in (-1.5, 1.0, 99, True, "01", None):
      require(write({"TFollowPreset": bad})["TFollowPreset"] == (400, False), "bad preset accepted")
      require(read(port, ["TFollowPreset"])["TFollowPreset"] == saved["TFollowPreset"], "bad preset modified state")
    # The backup writer belongs to the manager. Supply its input file on
    # private tmpfs, then test the actual download and restore handlers.
    with BACKUP.open("x") as f:
      json.dump({**saved, **dict.fromkeys(internal, {}), "SsikJetlinkUSB": True}, f)
    try:
      backup = call(port, "/download/params_backup.json")
    finally:
      BACKUP.unlink()
    require(set(backup) == (set(names) - {"DriverMonitoringEnabled"}) | {"SsikssikJetlinkUSB"}, "backup keys")
    results["download"] = backup
    results["invalid"] = write(dict.fromkeys(names, "not-an-integer"))
    results["after_invalid"] = read(port, names)
    results["reset"] = write({d["name"]: d["min"] if changed[d["name"]] == d["max"] else d["max"]
                              for d in definitions if "min" in d} |
                             dict.fromkeys(controls, 0) | {"LanguageSetting": "en", "SoundLanguageSetting": "en"})
    results["reset_values"] = read(port, names)
    usb = "SsikssikJetlinkUSB"
    require(not read(port, [usb])[usb], "test namespace already has USB enabled")
    body = {"values": backup}
    preview = call(port, "/api/params_restore_preview", body)["preview"]
    results["preview"] = {entry["key"]: entry for entry in preview["entries"]}
    require(read(port, names) == results["reset_values"], "preview wrote settings")
    outcome = call(port, "/api/params_restore_json", body)
    results["restored"] = read(port, names)
    require(read(port, [usb])[usb] is True, "legacy USB key was not applied")
    for phase in ("write", "reset"):
      require(all(status == (200, True) for status in results[phase].values()), f"failed {phase}")
    for name in names:
      require(results["reset_values"][name] != saved[name], f"unchanged test values: {name}")
      if results["invalid"][name][0] != 200:
        require(results["after_invalid"][name] == saved[name], f"rejected input changed {name}")
      expected = saved[name] if name in backup else results["reset_values"][name]
      require(results["restored"][name] == expected, f"wrong restore result: {name}")
    require(outcome["result"]["ok_cnt"] == len(backup) and outcome["result"]["fail_cnt"] == 0, "restore failed")
    require(outcome["preview"] == preview, "preview changed during restore")
    invalid = {"values": {"TFollowPreset": "bad"}}
    result = call(port, "/api/params_restore_json", invalid)
    require(result["preview"]["summary"]["invalid"] == 1 and result["result"]["ok_cnt"] == 0, "bad backup applied")
    require(read(port, names) == results["restored"], "bad backup modified existing values")
    results["vehicles"] = vehicle_catalogs(root, port)
  return results


def main():
  parser = argparse.ArgumentParser(description=__doc__)
  parser.add_argument("binary", type=Path, nargs="?")
  parser.add_argument("--extension-dir", type=Path)
  parser.add_argument("--python-server", type=int, help=argparse.SUPPRESS)
  args = parser.parse_args()
  check_host()
  require(any(line.split()[1:3] == ["/data", "tmpfs"] for line in Path("/proc/mounts").read_text().splitlines()),
          "private /data tmpfs required")
  if args.python_server:
    serve_python(args.python_server)
    return
  if not args.binary:
    parser.error("binary is required")
  port = free_port()
  results = []
  for command in ([sys.executable, Path(__file__).resolve(), "--python-server", str(port)],
                  [args.binary.resolve(strict=True), "--host", HOST, "--port", str(port)]):
    with tempfile.TemporaryDirectory(prefix="settings-") as directory:
      results.append(exercise(Path(directory), command, port, args.extension_dir))
  first, second = results
  for phase, before in first.items():
    after = second[phase]
    diff = [key for key in before.keys() | after.keys() if key not in before or key not in after
            or json.dumps(before[key], sort_keys=True) != json.dumps(after[key], sort_keys=True)]
    require(not diff, f"{phase}: {len(diff)} differences, keys {sorted(diff)[:12]}")
    print(f"PASS {phase}: {len(before)}")
  print("Rejected with original value retained:", sum(v[0] != 200 for v in first["invalid"].values()))


if __name__ == "__main__":
  main()
