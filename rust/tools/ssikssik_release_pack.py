"""Pack verified schema-2 incremental ARM64 runtime releases for openpilot-runtime-install."""
import argparse
import gzip
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import tarfile
import tempfile

if __package__:
  from . import ssikssik_manager as manager, ssikssik_runtime as runtime
else:
  import ssikssik_manager as manager
  import ssikssik_runtime as runtime

ROOT = manager.ROOT
PINS = ROOT / "rust/ci/runtime"
LOCAL_MODELS_RELEASE_BASE = (
  "https://github.com/ssikssik/ssikssik-pilot/releases/download/runtime-local-models-v1"
)
# Must stay aligned with rust/crates/runtime-installer/src/identity.rs:SOURCE_ASSETS.
SOURCE_ASSETS = (
  "openpilot/selfdrive/assets/fonts/KaiGenGothicKR-Bold.ttf",
  "openpilot/selfdrive/assets/fonts/Pretendard-SemiBold.ttf",
  "openpilot/selfdrive/assets/fonts/wanted/WantedSans-SemiBold.ttf",
  "openpilot/selfdrive/assets/icons_mici/ssikssik_cruse_gap_trimmed.png",
  "openpilot/selfdrive/assets/icons_mici/ssikssik_wheel_lane.png",
  "openpilot/selfdrive/assets/icons_mici/ssikssik_wheel_org.png",
  "openpilot/selfdrive/assets/icons_mici/settings/network/wifi_strength_full.png",
  "openpilot/selfdrive/assets/images/speed_bg.png",
  "openpilot/selfdrive/assets/images/traffic_green.png",
  "openpilot/selfdrive/assets/images/traffic_red.png",
  "openpilot/selfdrive/ssikssik/cluster/assets/images/tpms_toy_car.png",
  "openpilot/selfdrive/ssikssik/web/assets/alert_camera.svg",
  "openpilot/selfdrive/ssikssik/web/assets/alert_police.svg",
  "openpilot/selfdrive/ssikssik/xiaoge/assets/lane.onnx",
  "openpilot/selfdrive/ssikssik/xiaoge/assets/v_asm_model.onnx",
  "panda/board/obj/bootstub.panda.bin",
  "panda/board/obj/bootstub.panda_h7.bin",
  "panda/board/obj/panda.bin.signed",
  "panda/board/obj/panda_h7.bin.signed",
  "panda/board/obj/panda_tesla_wake.bin.signed",
  "panda/board/obj/panda_h7_tesla_wake.bin.signed",
)
TRACKED_SOURCE_ASSETS = tuple(p for p in SOURCE_ASSETS if not p.startswith("panda/board/obj/"))
SOURCE_ASSET_SET = frozenset(SOURCE_ASSETS)


def sha256_file(path: Path) -> str:
  with path.open("rb") as f:
    return hashlib.file_digest(f, "sha256").hexdigest()


def ensure_local_models(cache_dir: Path, base_url: str = LOCAL_MODELS_RELEASE_BASE) -> Path:
  """Fetch and SHA-256 verify immutable Adreno local model catalogs if not already unpacked."""
  ready = all((cache_dir / name / gen / "index.json").is_file()
              for name, (_, _, gen) in runtime.LOCAL_CATALOGS.items())
  if ready:
    return cache_dir

  pin_line = (PINS / "ssikssik-local-models.sha256").read_text(encoding="ascii").strip()
  expected_sha, archive_name = pin_line.split()
  archive_path = cache_dir / archive_name
  cache_dir.mkdir(parents=True, exist_ok=True)
  if not archive_path.is_file() or sha256_file(archive_path) != expected_sha:
    with tempfile.NamedTemporaryFile(dir=cache_dir, delete=False) as tmp:
      tmp_path = Path(tmp.name)
    try:
      subprocess.run(
        ["curl", "--proto", "=https", "--proto-redir", "=https", "-fLsS", "--retry", "3",
         f"{base_url}/{archive_name}", "-o", str(tmp_path)],
        check=True,
      )
      runtime.checked(tmp_path, expected_sha)
      tmp_path.replace(archive_path)
    finally:
      tmp_path.unlink(missing_ok=True)
  else:
    runtime.checked(archive_path, expected_sha)

  with tempfile.TemporaryDirectory(dir=cache_dir, prefix=".unpack-models-") as tmp_dir:
    tmp_root = Path(tmp_dir)
    with subprocess.Popen(["zstd", "-dc", str(archive_path)], stdout=subprocess.PIPE) as zstd:
      assert zstd.stdout is not None
      with tarfile.open(fileobj=zstd.stdout, mode="r|", bufsize=1024 * 1024) as tf:
        for member in tf:
          rel = Path(member.name)
          if rel.is_absolute() or ".." in rel.parts or member.issym() or member.islnk():
            raise ValueError(f"unsafe local-model archive member: {member.name}")
          tf.extract(member, path=tmp_root, filter="data")
      if zstd.wait() != 0:
        raise ValueError("failed to decompress local model catalogs")
    for name, (_, _, gen) in runtime.LOCAL_CATALOGS.items():
      src = tmp_root / name / gen
      runtime.checked(src / "index.json", gen)
      dst = cache_dir / name / gen
      dst.parent.mkdir(parents=True, exist_ok=True)
      if not dst.exists():
        shutil.move(str(src), str(dst))
  return cache_dir


def copy_overlay_sources(stage: Path) -> None:
  """Copy the tracked SOURCE_ASSETS and DBC files required in the overlay."""
  for rel in TRACKED_SOURCE_ASSETS:
    src = ROOT / rel
    dst = stage / rel
    dst.parent.mkdir(parents=True, exist_ok=True)
    shutil.copyfile(src, dst)
    dst.chmod(0o644)

  dbc_dir = stage / "rust/bin/radarcan-dbc"
  dbc_dir.mkdir(parents=True, exist_ok=True)
  for entry in runtime.git("ls-files", "-z", "--", "opendbc_repo/opendbc/dbc/*.dbc").split("\0"):
    if not entry:
      continue
    path = Path(entry)
    if path.parent != Path("opendbc_repo/opendbc/dbc"):
      continue
    dst = dbc_dir / path.name
    shutil.copyfile(ROOT / path, dst)
    dst.chmod(0o644)


def is_metadata_path(rel: str) -> bool:
  return rel.startswith("rust/bin/radarcan-dbc/") or rel in SOURCE_ASSET_SET


def write_deterministic_tar_gz(stage: Path, rel_paths: list[str], out_path: Path) -> tuple[str, int, int]:
  """Pack exact relative paths (regular files and symlinks) into deterministic tar.gz.

  Returns (tar_gz_sha256, tar_gz_bytes, unpacked_regular_bytes).
  """
  unpacked_bytes = 0
  with out_path.open("wb") as raw:
    with gzip.GzipFile(filename="", mode="wb", fileobj=raw, compresslevel=6, mtime=0) as gz:
      with tarfile.open(fileobj=gz, mode="w", format=tarfile.GNU_FORMAT) as tf:
        for rel in sorted(rel_paths):
          src = stage / rel
          info = tarfile.TarInfo(name=rel)
          info.uid = 0
          info.gid = 0
          info.uname = ""
          info.gname = ""
          info.mtime = 0
          if src.is_symlink():
            info.type = tarfile.SYMTYPE
            info.mode = 0o777
            info.size = 0
            info.linkname = os.readlink(src)
            tf.addfile(info)
          elif src.is_file():
            st = src.stat()
            info.type = tarfile.REGTYPE
            info.mode = 0o755 if (st.st_mode & 0o111) else 0o644
            info.size = st.st_size
            unpacked_bytes += st.st_size
            with src.open("rb") as f:
              tf.addfile(info, f)
          else:
            raise ValueError(f"unsupported overlay entry: {src}")
  return sha256_file(out_path), out_path.stat().st_size, unpacked_bytes


def write_deterministic_gz(src: Path, out_path: Path) -> tuple[str, int]:
  with src.open("rb") as f_in, out_path.open("wb") as raw:
    with gzip.GzipFile(filename="", mode="wb", fileobj=raw, compresslevel=6, mtime=0) as gz:
      shutil.copyfileobj(f_in, gz, length=1024 * 1024)
  return sha256_file(out_path), out_path.stat().st_size


def build_manifest_entries(stage: Path) -> list[dict]:
  stage = stage.resolve()
  entries = []
  for path in sorted(stage.rglob("*")):
    if path.is_symlink():
      resolved = path.resolve()
      if not resolved.is_relative_to(stage) or not resolved.is_file():
        raise ValueError(f"invalid overlay symlink: {path}")
      rel = path.relative_to(stage).as_posix()
      entries.append({
        "path": rel,
        "sha256": runtime.digest(resolved),
        "executable": bool(resolved.stat().st_mode & 0o111),
      })
    elif path.is_file():
      rel = path.relative_to(stage).as_posix()
      if rel == "rust/runtime-manifest.json":
        continue
      exe = False if rel in SOURCE_ASSET_SET else bool(path.stat().st_mode & 0o111)
      entries.append({
        "path": rel,
        "sha256": runtime.digest(path),
        "executable": exe,
      })
  return entries


def fetch_remote_companions_meta(url_base: str, companions_tag: str) -> dict | None:
  url = f"{url_base.rstrip('/')}/{companions_tag}/companions-meta.json"
  result = subprocess.run(
    ["curl", "--proto", "=https", "--proto-redir", "=https", "-fLsS", "--connect-timeout", "15", "--max-time", "30", url],
    stdout=subprocess.PIPE,
    stderr=subprocess.DEVNULL,
  )
  if result.returncode != 0 or not result.stdout:
    return None
  try:
    data = json.loads(result.stdout.decode("utf-8"))
  except (UnicodeDecodeError, json.JSONDecodeError):
    return None
  return data if isinstance(data, dict) else None


def pack_release_from_stage(
  stage: Path,
  commit: str,
  delta_binary_names: set[str],
  output_dir: Path,
  reuse_companions_meta: Path | None = None,
  reuse_companions_url_base: str | None = None,
) -> dict:
  """Pack an already-staged overlay tree into schema-2 incremental release artifacts."""
  output_dir.mkdir(parents=True, exist_ok=True)
  entries = build_manifest_entries(stage)
  manifest_obj = {
    "schema": 1,
    "source_commit": commit,
    "agnos_version": "20.8",
    "files": entries,
  }
  manifest_bytes = (json.dumps(manifest_obj, separators=(",", ":")) + "\n").encode("utf-8")
  manifest_path = output_dir / "runtime-manifest.json"
  manifest_path.write_bytes(manifest_bytes)
  manifest_sha256 = hashlib.sha256(manifest_bytes).hexdigest()

  delta_paths = {f"rust/bin/{name}" for name in delta_binary_names}
  companions_paths: list[str] = []
  binaries_paths: list[str] = []
  metadata_paths: list[str] = []
  delta_files: dict[str, dict] = {}
  companions_fingerprint_rows = []
  total_unpacked_bytes = 0

  for entry in entries:
    rel = entry["path"]
    full = stage / rel
    is_sym = full.is_symlink()
    if not is_sym:
      total_unpacked_bytes += full.stat().st_size
    if rel in delta_paths:
      if is_sym or not entry["executable"]:
        raise ValueError(f"delta binary must be a regular executable: {rel}")
      name = Path(rel).name
      asset_name = f"bin-{name}.gz"
      gz_sha256, gz_bytes = write_deterministic_gz(full, output_dir / asset_name)
      delta_files[rel] = {
        "asset": asset_name,
        "sha256": entry["sha256"],
        "gz_sha256": gz_sha256,
        "gz_bytes": gz_bytes,
        "bytes": full.stat().st_size,
        "executable": True,
      }
      binaries_paths.append(rel)
    elif is_metadata_path(rel):
      metadata_paths.append(rel)
      binaries_paths.append(rel)
    else:
      companions_paths.append(rel)
      companions_fingerprint_rows.append({
        "path": rel,
        "sha256": entry["sha256"],
        "executable": entry["executable"],
        "symlink": os.readlink(full) if is_sym else None,
      })

  missing_delta = sorted(delta_paths - set(delta_files.keys()))
  if missing_delta:
    raise ValueError(f"missing compiled Rust binaries in stage: {missing_delta}")

  companions_fp = hashlib.sha256(
    json.dumps(companions_fingerprint_rows, separators=(",", ":"), sort_keys=True).encode("utf-8")
  ).hexdigest()
  companions_tag = f"runtime-companions-{companions_fp[:16]}"
  companions_name = f"openpilot-companions-{companions_fp[:16]}-aarch64.tar.gz"

  reused_companions = None
  candidate_meta = None
  if reuse_companions_meta is not None and reuse_companions_meta.is_file():
    candidate_meta = json.loads(reuse_companions_meta.read_text(encoding="utf-8"))
  elif reuse_companions_url_base:
    candidate_meta = fetch_remote_companions_meta(reuse_companions_url_base, companions_tag)

  if isinstance(candidate_meta, dict):
    if (
      candidate_meta.get("companions_manifest_sha256") == companions_fp
      and candidate_meta.get("release_tag") == companions_tag
      and candidate_meta.get("name") == companions_name
      and isinstance(candidate_meta.get("sha256"), str)
      and isinstance(candidate_meta.get("bytes"), int)
      and isinstance(candidate_meta.get("unpacked_bytes"), int)
    ):
      reused_companions = {
        "release_tag": companions_tag,
        "name": companions_name,
        "sha256": candidate_meta["sha256"],
        "bytes": candidate_meta["bytes"],
        "unpacked_bytes": candidate_meta["unpacked_bytes"],
      }

  if reused_companions is not None:
    companions_bundle = reused_companions
  else:
    comp_sha, comp_bytes, comp_unpacked = write_deterministic_tar_gz(
      stage, companions_paths, output_dir / companions_name
    )
    companions_bundle = {
      "release_tag": companions_tag,
      "name": companions_name,
      "sha256": comp_sha,
      "bytes": comp_bytes,
      "unpacked_bytes": comp_unpacked,
    }
    (output_dir / "companions-meta.json").write_text(
      json.dumps({
        "companions_manifest_sha256": companions_fp,
        **companions_bundle,
      }, indent=2, sort_keys=True) + "\n",
      encoding="utf-8",
    )

  binaries_name = f"openpilot-binaries-{commit}-aarch64.tar.gz"
  bins_sha, bins_bytes, bins_unpacked = write_deterministic_tar_gz(
    stage, binaries_paths, output_dir / binaries_name
  )
  binaries_bundle = {
    "release_tag": f"runtime-{commit}",
    "name": binaries_name,
    "sha256": bins_sha,
    "bytes": bins_bytes,
    "unpacked_bytes": bins_unpacked,
  }

  metadata_bundle = None
  if metadata_paths:
    metadata_name = f"openpilot-metadata-{commit}-aarch64.tar.gz"
    meta_sha, meta_bytes, meta_unpacked = write_deterministic_tar_gz(
      stage, metadata_paths, output_dir / metadata_name
    )
    metadata_bundle = {
      "release_tag": f"runtime-{commit}",
      "name": metadata_name,
      "sha256": meta_sha,
      "bytes": meta_bytes,
      "unpacked_bytes": meta_unpacked,
    }

  descriptor = {
    "schema": 2,
    "source_commit": commit,
    "architecture": "aarch64",
    "agnos_version": "20.8",
    "manifest_sha256": manifest_sha256,
    "manifest_bytes": len(manifest_bytes),
    "unpacked_bytes": total_unpacked_bytes,
    "bundles": {
      "companions": companions_bundle,
      "binaries": binaries_bundle,
      **({"metadata": metadata_bundle} if metadata_bundle is not None else {}),
    },
    "delta_files": dict(sorted(delta_files.items())),
  }
  (output_dir / "runtime-release.json").write_text(
    json.dumps(descriptor, indent=2, sort_keys=True) + "\n",
    encoding="utf-8",
  )
  (output_dir / "companions-tag.txt").write_text(companions_tag + "\n", encoding="utf-8")
  return descriptor


def stage_overlay(
  release: Path,
  model: str,
  base: str,
  local_models_base: str,
  scratch: Path,
) -> Path:
  store = Path(os.environ["OPENPILOT_BUILD_STORE"])
  local = Path(os.environ.get("SSIKSSIK_RUNTIME_INPUTS", ROOT / "device-inputs"))
  parts = runtime.inputs(base, local, store / "runtime-inputs", PINS / "ssikssik-assets.sha256")
  models_cache = ensure_local_models(store / "ssikssik-models", local_models_base)

  stage = scratch / "overlay"
  stage.mkdir()
  runtime.firmware(stage, scratch)
  for fw in runtime.FIRMWARE:
    (stage / "panda/board/obj" / fw).chmod(0o644)
  for group in parts.values():
    runtime.unpack(group, stage)
  copy_overlay_sources(stage)
  bin_dir = stage / "rust/bin"
  runtime.package_x264(bin_dir)
  runtime.local_models(bin_dir, release, local, models_cache)
  for line in (PINS / "egpu-test.sha256").read_text(encoding="ascii").splitlines():
    expected, name = line.split()
    dest = bin_dir / "usbgpu-assets/models" / name
    dest.parent.mkdir(parents=True, exist_ok=True)
    shutil.copyfile(runtime.checked(Path(os.environ["SSIKSSIK_EGPU_FIXTURES"]) / name, expected), dest)
    dest.chmod(0o644)
  for name in sorted(manager.binary_names()):
    dst = bin_dir / name
    shutil.copyfile(release / name, dst)
    dst.chmod(0o755)
  model_cfg = bin_dir / "ssikssik-internal-model.json"
  model_cfg.write_text(json.dumps({"selected": model}) + "\n", encoding="utf-8")
  model_cfg.chmod(0o644)
  return stage


def verify_staged_release(stage: Path, output_dir: Path, release: Path, commit: str) -> None:
  """Verify ARM64 dependencies, zero Python leakage, and installer+launcher checks on a fresh checkout."""
  bin_dir = stage / "rust/bin"
  manifest_data = json.loads((output_dir / "runtime-manifest.json").read_text(encoding="utf-8"))
  runtime.check_native_files(stage, manifest_data["files"])
  libraries = runtime._optional_libraries(bin_dir)

  env = dict(os.environ, LD_LIBRARY_PATH=str(bin_dir / "lib"))
  loader = "/lib/ld-linux-aarch64.so.1"
  for name in sorted(manager.binary_names() | {"ffmpeg", "ffprobe", "openssl"}):
    deps = subprocess.check_output([loader, "--list", bin_dir / name], env=env, text=True)
    runtime._check_dependencies(bin_dir, name, deps)
  for path in libraries:
    deps = subprocess.check_output([loader, "--library-path", path.parent, "--list", path], env=env, text=True)
    runtime._check_dependencies(bin_dir, path.name, deps)

  # Verify packed release against a fresh clone of HEAD using openpilot-runtime-install --check
  # and openpilot-launch --verify-package / --check-services.
  with tempfile.TemporaryDirectory(prefix="verify-release-") as tmp:
    checkout = Path(tmp) / "openpilot"
    subprocess.run(
      ["git", "clone", "--no-hardlinks", "--dissociate", "--", str(ROOT), str(checkout)],
      check=True,
      stdout=subprocess.DEVNULL,
      stderr=subprocess.DEVNULL,
    )
    subprocess.run(["git", "checkout", "--detach", commit], cwd=checkout, check=True, stdout=subprocess.DEVNULL)
    shutil.copytree(stage / "rust/bin", checkout / "rust/bin", symlinks=True)
    shutil.copyfile(output_dir / "runtime-manifest.json", checkout / "rust/runtime-manifest.json")
    for rel in SOURCE_ASSETS:
      dst = checkout / rel
      dst.parent.mkdir(parents=True, exist_ok=True)
      shutil.copyfile(stage / rel, dst)
      dst.chmod(0o644)
    clean_env = dict(os.environ, LD_LIBRARY_PATH="")
    subprocess.run([release / "openpilot-runtime-install", "--root", checkout, "--check"], env=clean_env, check=True)
    subprocess.run([release / "openpilot-launch", "--verify-package", "--root", checkout], env=clean_env, check=True)
    subprocess.run([release / "openpilot-launch", "--check-services", "--root", checkout], env=clean_env, check=True)
    print(f"Verified packed schema-2 release for {commit}: {len(manifest_data['files'])} files, 64 services OK")


def main() -> None:
  parser = argparse.ArgumentParser(description=__doc__)
  parser.add_argument("release", type=Path, help="Cargo target release directory containing ARM64 binaries")
  parser.add_argument("--output", type=Path, required=True, help="Directory to write release assets")
  parser.add_argument("--model", choices=("cd210", "cheddar", "dtr6"), default="cd210")
  parser.add_argument("--base", required=True, help="Base URL for pinned upstream assets/cheddar")
  parser.add_argument("--local-models-base", default=LOCAL_MODELS_RELEASE_BASE)
  parser.add_argument("--reuse-companions-meta", type=Path, default=None)
  parser.add_argument("--reuse-companions-url-base", default=None,
                      help="Release download base URL to check for existing companions-meta.json")
  parser.add_argument("--verify", action="store_true", help="Run ARM64 ldd, installer, and launcher verification")
  args = parser.parse_args()

  commit = runtime.git("rev-parse", "--verify", "HEAD")
  release = args.release.resolve()
  output_dir = args.output.resolve()
  with tempfile.TemporaryDirectory(prefix="ssikssik-release-pack-") as tmp:
    scratch = Path(tmp)
    stage = stage_overlay(release, args.model, args.base, args.local_models_base, scratch)
    descriptor = pack_release_from_stage(
      stage,
      commit,
      manager.binary_names(),
      output_dir,
      reuse_companions_meta=args.reuse_companions_meta,
      reuse_companions_url_base=args.reuse_companions_url_base,
    )
    if args.verify:
      verify_staged_release(stage, output_dir, release, commit)
  print(json.dumps({
    "commit": commit,
    "companions_tag": descriptor["bundles"]["companions"]["release_tag"],
    "companions_bytes": descriptor["bundles"]["companions"]["bytes"],
    "binaries_bytes": descriptor["bundles"]["binaries"]["bytes"],
    "metadata_bytes": descriptor["bundles"].get("metadata", {}).get("bytes", 0),
    "delta_count": len(descriptor["delta_files"]),
  }, sort_keys=True))


if __name__ == "__main__":
  main()
