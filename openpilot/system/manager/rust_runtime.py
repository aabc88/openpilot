"""Opt-in C4 diagnostics. Never select a car, model or control process here."""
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
SCHEMAS = ("openpilot/cereal/log.capnp", "openpilot/cereal/custom.capnp", "openpilot/cereal/deprecated.capnp",
           "opendbc_repo/opendbc/car/car.capnp", "openpilot/cereal/services.py")


def diagnostic_binaries(root: Path = Path(BASEDIR)) -> dict[str, str]:
  """Resolve the entire set once at manager startup. Never follow paths from the manifest."""
  if os.getenv("SSIKSSIK_RUST") != "1" or platform.system() != "Linux" or platform.machine() != "aarch64":
    return {}
  if c4_variant() not in ("20.8", "20.8-ssikssik-bt1", "20.8-ssikssik-bt2"):
    return {}

  directory = root / "rust/bin"
  manifest = directory / "ssikssik-services.sha256"
  commands = {name: f"rust/bin/{binary}" for name, binary in SERVICES.items()}
  try:
    # statsd needs build metadata even if its socket is already bound.
    if not (root / "build.json").is_file() and not (root / ".git").exists():
      return {}
    if (root / "rust").is_symlink() or directory.is_symlink() or manifest.is_symlink() or not manifest.is_file():
      return {}
    if manifest.stat().st_size > 2048:
      return {}
    expected = manifest.read_text(encoding="ascii").splitlines()
    actual = []
    for relative in (*commands.values(), *SCHEMAS):
      path = root / relative
      if not path.is_file() or path.is_symlink():
        return {}
      with path.open("rb") as stream:
        if relative in commands.values():
          header = stream.read(20)
          if not os.access(path, os.X_OK) or header[:6] != b"\x7fELF\x02\x01" or header[18:20] != b"\xb7\x00":
            return {}
          stream.seek(0)
        digest = hashlib.file_digest(stream, "sha256").hexdigest()
      actual.append(f"{digest}  {relative}")
    return commands if actual == expected else {}
  except (OSError, UnicodeError):
    return {}
