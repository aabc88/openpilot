"""Opt-in C4 diagnostics, pose, estimator, and bench bundles. No control or model processes."""
import hashlib
import os
import platform
from pathlib import Path

from openpilot.common.basedir import BASEDIR
from openpilot.selfdrive.ssikssik.bluetooth.support import c4_variant

SERVICES = {
  "logmessaged": "openpilot-logmessaged",
  "proclogd": "openpilot-proclogd-runtime",
  "statsd": "statsd-rs",
}
POSE = {
  "sensord": "openpilot-sensord",
  "locationd": "openpilot-locationd",
}
ESTIMATORS = {
  **POSE,
  "calibrationd": "openpilot-calibrationd",
  "paramsd": "openpilot-paramsd",
  "lagd": "openpilot-lagd",
}
SENSORS = {
  **ESTIMATORS,
  "qcomgpsd": "openpilot-qcomgpsd",
  "ubloxd": "openpilot-ubloxd",
  "pigeond": "openpilot-pigeond",
}
PROFILES = {"1": {}, "pose": POSE, "estimators": ESTIMATORS, "sensors": SENSORS}
# Optional decoder only. The existing receiver still owns the serial port and GPS power.
UBLOX_DECODER_SHA256 = "5a01f62607b3b86db1805045f9cfbbc82e0301ea3057c06bb77bf9091898f24c"
UBLOX_SCHEMA_HASHES = frozenset({
  "b2e4114dd81aeab76db5c136b0944730abca831b0cd2828498dac6a5874875f3",
  "f2233758a19f9da171a9a288d678a1c4fada113f66d23bdfb6d4c2b0ae94cf22",
})
CHILD = "openpilot-process-child"
SCHEMAS = ("openpilot/cereal/log.capnp", "openpilot/cereal/custom.capnp", "openpilot/cereal/deprecated.capnp",
           "opendbc_repo/opendbc/car/car.capnp", "openpilot/cereal/services.py")


def _verified_decoder(path: Path) -> bool:
  try:
    if path.is_symlink() or not path.is_file() or not os.access(path, os.X_OK):
      return False
    with path.open("rb") as stream:
      return hashlib.file_digest(stream, "sha256").hexdigest() == UBLOX_DECODER_SHA256
  except OSError:
    return False


def runtime_binaries(root: Path = Path(BASEDIR)) -> dict[str, str]:
  """Resolve the entire set once at manager startup. Never follow paths from the manifest."""
  mode = os.getenv("SSIKSSIK_RUST", "")
  if mode not in PROFILES or platform.system() != "Linux" or platform.machine() != "aarch64":
    return {}
  variant = c4_variant()
  if variant not in ("20.8", "20.8-ssikssik-bt1", "20.8-ssikssik-bt2"):
    return {}

  relative_dir = "rust/bin" if mode == "1" else f"rust/bin/{mode}"
  directory = root / relative_dir
  manifest = directory / "ssikssik-services.sha256"
  services = SERVICES | PROFILES[mode]
  commands = {name: f"{relative_dir}/{binary}" for name, binary in services.items()}
  executables = list(commands.values())
  if "sensord" in services:
    executables.append(f"{relative_dir}/{CHILD}")
  try:
    # statsd needs build metadata even if its socket is already bound.
    if not (root / "build.json").is_file() and not (root / ".git").exists():
      return {}
    if any(p.is_symlink() for p in (root / "rust", root / "rust/bin", directory, manifest)) or not manifest.is_file():
      return {}
    if manifest.stat().st_size > 2048:
      return {}
    expected = manifest.read_text(encoding="ascii").splitlines()
    actual = []
    for relative in (*executables, *SCHEMAS):
      path = root / relative
      if not path.is_file() or path.is_symlink():
        return {}
      with path.open("rb") as stream:
        if relative in executables:
          header = stream.read(20)
          if not os.access(path, os.X_OK) or header[:6] != b"\x7fELF\x02\x01" or header[18:20] != b"\xb7\x00":
            return {}
          stream.seek(0)
        digest = hashlib.file_digest(stream, "sha256").hexdigest()
      actual.append(f"{digest}  {relative}")
    if actual != expected:
      return {}
    if mode == "estimators" and variant == "20.8-ssikssik-bt2":
      decoder = f"{relative_dir}/openpilot-ubloxd"
      schema = "\n".join(actual[-len(SCHEMAS):]).encode()
      if hashlib.sha256(schema).hexdigest() in UBLOX_SCHEMA_HASHES and _verified_decoder(root / decoder):
        commands["ubloxd"] = decoder
    return commands
  except (OSError, UnicodeError):
    return {}


def runtime_command(name: str, binary: str) -> list[str]:
  if name in ("sensord", "pigeond"):
    return [binary, "--launcher", str(Path(binary).with_name(CHILD))]
  return [binary]
