#!/usr/bin/env python3
"""Deterministically pack verified mixed-31 ARM64 executables for C4 prebuilt pull updates.

Input may be either a staged directory containing ``rust/bin/`` or a staged ``.tar.zst``
archive (such as the CI mixed-31 stage tarball). The output ``.tar.zst`` contains ONLY the
31 regular ELF64 AArch64 executables under ``rust/bin/<bundle>/<binary>`` with normalized
metadata (uid/gid=0, mtime=0, mode=0o755, sorted order), plus a ``.sha256`` sidecar.
"""
from __future__ import annotations

import argparse
import hashlib
import io
from pathlib import Path, PurePosixPath
import shutil
import subprocess
import sys
import tarfile
import tempfile

from openpilot.system.manager import rust_runtime as rt

ELF_AARCH64_MAGIC = b"\x7fELF\x02\x01"
ELF_AARCH64_MACHINE = b"\xb7\x00"


def expected_mixed31_executables() -> tuple[str, ...]:
  """Return the sorted relative paths of all 31 mixed-mode C4 executables."""
  paths: set[str] = set()
  est_services = rt.SERVICES | rt.ESTIMATORS
  for binary in est_services.values():
    paths.add(f"rust/bin/estimators/{binary}")
  paths.add(f"rust/bin/estimators/{rt.CHILD}")
  paths.add("rust/bin/estimators/openpilot-ubloxd")

  for folder, services in (("support", rt.SUPPORT), ("guidance", rt.GUIDANCE)):
    for binary in services.values():
      paths.add(f"rust/bin/{folder}/{binary}")
    if "pigeond" in services or "sensord" in services:
      paths.add(f"rust/bin/{folder}/{rt.CHILD}")

  for folder, (services, _, _) in rt.PERIPHERALS.items():
    for binary in services.values():
      paths.add(f"rust/bin/{folder}/{binary}")

  for folder, addon in rt.OFFLINE.items():
    for binary in addon.services.values():
      paths.add(f"rust/bin/{folder}/{binary}")

  result = tuple(sorted(paths))
  assert len(result) == 31, f"expected 31 mixed executables, got {len(result)}"
  return result


def _validate_elf_aarch64(path: Path) -> bytes:
  if path.is_symlink() or not path.is_file():
    raise ValueError(f"missing or unsafe executable: {path}")
  data = path.read_bytes()
  if len(data) < 20 or data[:6] != ELF_AARCH64_MAGIC or data[18:20] != ELF_AARCH64_MACHINE:
    raise ValueError(f"not an ELF64 AArch64 executable: {path}")
  return data


def _verify_stage_pins(stage_root: Path, schema: str) -> None:
  """Verify all 12 pinned manifests/decoder in stage_root match rust_runtime pins."""
  if schema not in rt.PULL_RELEASES or schema not in rt.PULL_ADDONS:
    raise ValueError(f"schema {schema} has no pins in rust_runtime")
  decoder_pin, support_pin, guidance_pin = rt.PULL_RELEASES[schema]
  addon_pins = rt.PULL_ADDONS[schema]

  def sha256_file(p: Path) -> str:
    if p.is_symlink() or not p.is_file():
      raise ValueError(f"missing staged file: {p}")
    return hashlib.sha256(p.read_bytes()).hexdigest()

  checks: list[tuple[str, Path, str]] = [
    ("decoder", stage_root / "rust/bin/estimators/openpilot-ubloxd", decoder_pin),
    ("support", stage_root / "rust/bin/support/ssikssik-services.sha256", support_pin),
    ("guidance", stage_root / "rust/bin/guidance/ssikssik-services.sha256", guidance_pin),
  ]
  for folder in (*rt.PERIPHERALS, *rt.OFFLINE):
    checks.append((folder, stage_root / f"rust/bin/{folder}/ssikssik-services.sha256", addon_pins[folder]))

  mismatches = []
  for label, path, expected in checks:
    actual = sha256_file(path)
    if actual != expected:
      mismatches.append(f"{label} (got {actual[:12]}, expected {expected[:12]})")
  if mismatches:
    raise ValueError("staged pins do not match rust_runtime: " + ", ".join(mismatches))

  # Also cross-check every executable listed in each bundle's manifest matches the staged binary.
  for manifest_path in sorted((stage_root / "rust/bin").glob("*/ssikssik-services.sha256")):
    for line in manifest_path.read_text("ascii").splitlines():
      expected_hex, rel = line.split("  ", 1)
      if rel.startswith("rust/bin/"):
        target = stage_root / rel
        actual_hex = sha256_file(target)
        if actual_hex != expected_hex:
          raise ValueError(f"manifest entry mismatch for {rel}: {actual_hex[:12]} != {expected_hex[:12]}")


def _extract_input_tar_zst(archive: Path, dst: Path) -> None:
  try:
    import zstandard
  except ImportError:
    zstandard = None

  def extract_stream(stream) -> None:
    with tarfile.open(fileobj=stream, mode="r|") as tf:
      for member in tf:
        if member.name.startswith("/") or "\\" in member.name:
          raise ValueError(f"unsafe archive path: {member.name}")
        parts = PurePosixPath(member.name).parts
        if not parts:
          continue
        if ".." in parts:
          raise ValueError(f"unsafe archive path: {member.name}")
        norm = "/".join(parts)
        if not member.isreg():
          continue
        if not norm.startswith("rust/bin/"):
          continue
        out = dst / norm
        out.parent.mkdir(parents=True, exist_ok=True)
        src = tf.extractfile(member)
        assert src is not None
        with out.open("wb") as f:
          shutil.copyfileobj(src, f, 1024 * 1024)
        out.chmod(0o755 if member.mode & 0o111 else 0o644)

  if zstandard is not None:
    dctx = zstandard.ZstdDecompressor()
    with archive.open("rb") as f, dctx.stream_reader(f) as reader:
      extract_stream(reader)
  else:
    proc = subprocess.Popen(["zstd", "-dc", str(archive)], stdout=subprocess.PIPE)
    assert proc.stdout is not None
    try:
      extract_stream(proc.stdout)
    finally:
      proc.stdout.close()
      if proc.wait() != 0:
        raise RuntimeError(f"zstd decompression failed for {archive}")


def pack_mixed31(source: Path, output: Path, *, schema: str = rt.C4_APPLY_SCHEMA, verify_pins: bool = True,
                 zstd_level: int = 19) -> tuple[str, int, dict[str, str]]:
  """Build a deterministic .tar.zst containing ONLY the 31 verified ARM64 executables."""
  try:
    import zstandard
  except ImportError as exc:
    raise RuntimeError("zstandard Python package is required to pack deterministic .tar.zst archives") from exc

  with tempfile.TemporaryDirectory(prefix="ssikssik-pack-") as tmp_str:
    if source.is_dir():
      stage_root = source
    elif source.is_file():
      stage_root = Path(tmp_str)
      _extract_input_tar_zst(source, stage_root)
    else:
      raise FileNotFoundError(f"source not found: {source}")

    if verify_pins:
      _verify_stage_pins(stage_root, schema)

    executables = expected_mixed31_executables()
    file_digests: dict[str, str] = {}

    output.parent.mkdir(parents=True, exist_ok=True)
    tmp_out = output.with_name(f".{output.name}.tmp")
    tmp_out.unlink(missing_ok=True)

    cctx = zstandard.ZstdCompressor(level=zstd_level, threads=1)
    try:
      with tmp_out.open("wb") as raw_out, cctx.stream_writer(raw_out, closefd=False) as zout:
        with tarfile.open(fileobj=zout, mode="w|", format=tarfile.USTAR_FORMAT) as tf:
          for rel in executables:
            data = _validate_elf_aarch64(stage_root / rel)
            file_digests[rel] = hashlib.sha256(data).hexdigest()
            info = tarfile.TarInfo(name=rel)
            info.size = len(data)
            info.mode = 0o755
            info.uid = 0
            info.gid = 0
            info.uname = ""
            info.gname = ""
            info.mtime = 0
            tf.addfile(info, io.BytesIO(data))
      tmp_out.replace(output)
    except Exception:
      tmp_out.unlink(missing_ok=True)
      raise

  archive_sha = hashlib.sha256(output.read_bytes()).hexdigest()
  size = output.stat().st_size
  sidecar = output.with_name(output.name + ".sha256")
  sidecar.write_text(f"{archive_sha}  {output.name}\n", encoding="ascii")
  return archive_sha, size, file_digests


def main(argv: list[str] | None = None) -> int:
  parser = argparse.ArgumentParser(description=__doc__)
  parser.add_argument("source", type=Path, help="Staged directory or mixed31-stage.tar.zst")
  parser.add_argument("output", type=Path, help="Output .tar.zst path")
  parser.add_argument("--schema", default=rt.C4_APPLY_SCHEMA, help="Expected C4 schema hash (default: C4_APPLY_SCHEMA)")
  parser.add_argument("--no-verify-pins", action="store_true", help="Skip rust_runtime pin cross-check (for testing)")
  parser.add_argument("--level", type=int, default=19, help="zstd compression level (default: 19)")
  args = parser.parse_args(argv)

  sha, size, digests = pack_mixed31(
    args.source, args.output, schema=args.schema, verify_pins=not args.no_verify_pins, zstd_level=args.level)
  print(f"Packed {len(digests)} executables -> {args.output} ({size:,} bytes)")
  print(f"SHA256={sha}")
  return 0


if __name__ == "__main__":
  sys.exit(main())
