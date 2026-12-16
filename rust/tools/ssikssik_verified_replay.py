#!/usr/bin/env python3
"""Replay a trusted, ordered SHA-256 manifest on a host.

Each line is 'hex-digest  relative/path/to/rlog.zst' in acquisition order.
Keep the manifest from the original transfer separate from the working copy.
"""
import argparse
import hashlib
import re
import subprocess
import tempfile
from pathlib import Path


def verified_inputs(manifest: Path, staging: Path) -> list[Path]:
  root = manifest.resolve().parent
  inputs = []
  seen = set()
  for number, line in enumerate(manifest.read_text(encoding="utf-8").splitlines(), 1):
    match = re.fullmatch(r"([0-9a-fA-F]{64}) [ *](.+)", line)
    if not match:
      raise ValueError(f"invalid manifest line {number}")
    expected, name = match.groups()
    source = (root / name).resolve(strict=True)
    if (Path(name).is_absolute() or not source.is_relative_to(root) or not source.is_file()
        or source in seen or source.name != "rlog.zst"):
      raise ValueError(f"invalid or duplicate segment at line {number}")
    seen.add(source)
    # Replay the bytes actually checked, even if a sync replaces the source.
    copy = staging / f"{number:06d}.zst"
    digest = hashlib.sha256()
    with source.open("rb") as src, copy.open("xb") as dst:
      while chunk := src.read(1 << 20):
        digest.update(chunk)
        dst.write(chunk)
      if not dst.tell() or digest.hexdigest() != expected.lower():
        raise ValueError(f"empty or corrupt segment at line {number}")
    inputs.append(copy)
  if not inputs:
    raise ValueError("empty manifest")
  return inputs


def main():
  parser = argparse.ArgumentParser(description=__doc__)
  parser.add_argument("chain", type=Path)
  parser.add_argument("package", type=Path)
  parser.add_argument("manifest", type=Path)
  mode = parser.add_mutually_exclusive_group()
  mode.add_argument("--require-match", action="store_true")
  parser.add_argument("--require-direct", action="store_true", help="require sendcanApplyMonoTime on every apply with --require-match")
  mode.add_argument("--recorded-control", action="store_true")
  mode.add_argument("--model-delay-us", type=int)
  args = parser.parse_args()
  if Path("/TICI").exists():
    parser.error("offline host only")
  if args.require_direct and not args.require_match:
    parser.error("--require-direct requires --require-match")
  options = []
  if args.require_match:
    options.append("--require-match")
    if args.require_direct:
      options.append("--require-direct")
  elif args.recorded_control:
    options.append("--recorded-control")
  elif args.model_delay_us is not None:
    options.append(f"--model-delay-us={args.model_delay_us}")
  with tempfile.TemporaryDirectory(prefix="ev4-replay-") as directory:
    segments = verified_inputs(args.manifest, Path(directory))
    return subprocess.run([args.chain.resolve(), *options, args.package.resolve(), *segments], check=False).returncode


if __name__ == "__main__":
  raise SystemExit(main())
