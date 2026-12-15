"""Stage independent ARM64 bundles without starting the manager or changing any device."""
import hashlib
import os
import shutil
import sys
import tempfile
from pathlib import Path

from openpilot.system.manager.rust_offline import OFFLINE, Bundle
from openpilot.system.manager.rust_runtime import SCHEMAS

if __package__:
  from .ssikssik_runtime import package_x264
else:
  from ssikssik_runtime import package_x264


def write_bundle(release: Path, sdk: Path, dest: Path, work: Path, bundle: Bundle) -> str:
  def install(source: Path, relative: str, mode: int) -> None:
    output = work / relative
    output.parent.mkdir(parents=True, exist_ok=True)
    shutil.copyfile(source, output)
    output.chmod(mode)

  paths = list(bundle.services.values())
  for binary in paths:
    install(release / binary, binary, 0o755)
  for name in bundle.libraries:
    paths.append(f"lib/{name}")
    if name == "libx264.so.164":
      package_x264(work)
    else:
      source = sdk / ("opencv/install/lib" if name.startswith("libopencv") else "ffmpeg/lib")
      install(source / name, f"lib/{name}", 0o644)
  lines = []
  files = [(work / f, dest / f) for f in paths] + [(Path(f), Path(f)) for f in SCHEMAS]
  for source, target in files:
    with source.open("rb") as stream:
      lines.append(f"{hashlib.file_digest(stream, 'sha256').hexdigest()}  {target}\n")
  data = "".join(lines).encode("ascii")
  (work / "ssikssik-services.sha256").write_bytes(data)
  return hashlib.sha256(data).hexdigest()


def stage(release: Path, sdk: Path) -> None:
  parent = Path("rust/bin")
  if parent.parent.is_symlink() or parent.is_symlink():
    raise ValueError("unexpected symlink in rust/bin")
  parent.mkdir(exist_ok=True)
  for folder, bundle in OFFLINE.items():
    dest = parent / folder
    if dest.is_symlink() or (dest.exists() and not (dest / "ssikssik-services.sha256").is_file()):
      raise ValueError(f"refusing to replace unmanaged {dest}")
    with tempfile.TemporaryDirectory(dir=parent) as scratch:
      work = Path(scratch) / "bundle"
      pin = write_bundle(release, sdk, dest, work, bundle)
      previous = Path(scratch) / "previous"
      if dest.exists():
        # Never discard unknown files left in a build folder.
        for item in dest.rglob("*"):
          if item.is_symlink() or not (work / item.relative_to(dest)).exists():
            raise ValueError(f"unexpected entry in {dest}: {item.name}")
        dest.rename(previous)
      try:
        work.rename(dest)
      except OSError:
        if previous.exists():
          previous.rename(dest)
        raise
      print(folder, pin)


if __name__ == "__main__":
  os.chdir(Path(__file__).resolve().parents[2])
  stage(Path(sys.argv[1]), Path(os.environ["OPENPILOT_BUILD_STORE"]) / "sdk")
