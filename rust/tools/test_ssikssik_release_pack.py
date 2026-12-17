import gzip
import hashlib
import json
import os
from pathlib import Path
import shutil
import tarfile
import tempfile
import unittest

from rust.tools import ssikssik_release_pack as pack


class ReleasePackTests(unittest.TestCase):
  def _build_stage(self, root: Path, binary_payload: bytes = b"\x7fELF\x02\x01\x01" + b"\x00" * 64):
    stage = root / "stage"
    (stage / "rust/bin/lib").mkdir(parents=True)
    (stage / "rust/bin/usbgpu-assets").mkdir(parents=True)
    (stage / "rust/bin/radarcan-dbc").mkdir(parents=True)
    (stage / "panda/board/obj").mkdir(parents=True)

    # Companion regular file + symlink
    lib_real = stage / "rust/bin/lib/libfoo.so.1.0"
    lib_real.write_bytes(binary_payload + b"lib")
    lib_real.chmod(0o644)
    os.symlink("libfoo.so.1.0", stage / "rust/bin/lib/libfoo.so.1")
    gpu = stage / "rust/bin/usbgpu-assets/model.bin"
    gpu.write_bytes(b"gpu-data")
    gpu.chmod(0o644)

    # Rust delta binaries
    for name in ("openpilot-launch", "jetlinkd-rs"):
      p = stage / "rust/bin" / name
      p.write_bytes(binary_payload + name.encode())
      p.chmod(0o755)

    # Metadata files: DBC + Panda firmware source asset
    dbc = stage / "rust/bin/radarcan-dbc/hyundai.dbc"
    dbc.write_bytes(b"BO_ 100 MSG: 8 XXX\n")
    dbc.chmod(0o644)
    fw = stage / "panda/board/obj/panda.bin.signed"
    fw.write_bytes(b"signed-fw")
    fw.chmod(0o644)
    return stage

  def test_pack_is_deterministic_and_supports_companions_reuse(self):
    commit = "a" * 40
    with tempfile.TemporaryDirectory() as tmp:
      root = Path(tmp)
      stage = self._build_stage(root)
      out1 = root / "out1"
      out2 = root / "out2"
      d1 = pack.pack_release_from_stage(stage, commit, {"openpilot-launch", "jetlinkd-rs"}, out1)
      d2 = pack.pack_release_from_stage(stage, commit, {"openpilot-launch", "jetlinkd-rs"}, out2)
      self.assertEqual(d1, d2)
      self.assertEqual(d1["schema"], 2)
      self.assertEqual(set(d1["delta_files"].keys()), {"rust/bin/openpilot-launch", "rust/bin/jetlinkd-rs"})
      self.assertIn("metadata", d1["bundles"])

      # Verify delta gz matches exact bytes & SHA-256
      for rel, info in d1["delta_files"].items():
        gz_path = out1 / info["asset"]
        self.assertEqual(gz_path.stat().st_size, info["gz_bytes"])
        self.assertEqual(pack.sha256_file(gz_path), info["gz_sha256"])
        raw = gzip.decompress(gz_path.read_bytes())
        self.assertEqual(len(raw), info["bytes"])
        self.assertEqual(hashlib.sha256(raw).hexdigest(), info["sha256"])

      # Verify companions tarball preserves symlink & exact unpacked bytes
      comp = d1["bundles"]["companions"]
      with tarfile.open(out1 / comp["name"], "r:gz") as tf:
        names = {m.name: m for m in tf.getmembers()}
        self.assertIn("rust/bin/lib/libfoo.so.1", names)
        self.assertTrue(names["rust/bin/lib/libfoo.so.1"].issym())
        self.assertEqual(names["rust/bin/lib/libfoo.so.1"].linkname, "libfoo.so.1.0")
        self.assertNotIn("rust/bin/jetlinkd-rs", names)
        self.assertNotIn("rust/bin/radarcan-dbc/hyundai.dbc", names)

      # Reuse companions-meta.json when companions unchanged -> skips rebuilding companions tar.gz
      out3 = root / "out3"
      d3 = pack.pack_release_from_stage(
        stage,
        commit,
        {"openpilot-launch", "jetlinkd-rs"},
        out3,
        reuse_companions_meta=out1 / "companions-meta.json",
      )
      self.assertEqual(d3["bundles"]["companions"], d1["bundles"]["companions"])
      self.assertFalse((out3 / comp["name"]).exists())

      # Verify runtime-manifest.json matches descriptor manifest_sha256
      manifest_bytes = (out1 / "runtime-manifest.json").read_bytes()
      self.assertEqual(len(manifest_bytes), d1["manifest_bytes"])
      self.assertEqual(hashlib.sha256(manifest_bytes).hexdigest(), d1["manifest_sha256"])
      manifest = json.loads(manifest_bytes)
      self.assertEqual(manifest["schema"], 1)
      self.assertEqual(manifest["source_commit"], commit)

  def test_source_assets_match_rust_identity_and_local_models_pin(self):
    import re
    identity_rs = (pack.ROOT / "rust/crates/runtime-installer/src/identity.rs").read_text(encoding="utf-8")
    m = re.search(r"SOURCE_ASSETS:\s*\[&str;\s*\d+\]\s*=\s*\[(.*?)\];", identity_rs, re.S)
    self.assertIsNotNone(m)
    rust_assets = tuple(re.findall(r'"([^"]+)"', m.group(1)))
    self.assertEqual(pack.SOURCE_ASSETS, rust_assets)
    for rel in pack.TRACKED_SOURCE_ASSETS:
      self.assertTrue((pack.ROOT / rel).is_file(), f"missing tracked source asset: {rel}")

    pin = (pack.PINS / "ssikssik-local-models.sha256").read_text(encoding="ascii").strip()
    sha, name = pin.split()
    self.assertRegex(sha, r"^[0-9a-f]{64}$")
    self.assertTrue(name.endswith(".tar.zst"))

  def test_launch_openpilot_prefers_native_rust_runtime(self):
    import subprocess
    launcher = pack.ROOT / "launch_openpilot.sh"
    self.assertTrue(os.access(launcher, os.X_OK))
    with tempfile.TemporaryDirectory() as tmp:
      root = Path(tmp)
      (root / "rust/bin").mkdir(parents=True)
      (root / "rust/runtime-manifest.json").write_text("{}\n", encoding="utf-8")
      stub = root / "rust/bin/openpilot-launch"
      stub.write_text("#!/usr/bin/env bash\nprintf 'NATIVE:%s:%s\\n' \"$USBGPU_NATIVE_WORKER\" \"$*\"\n", encoding="utf-8")
      stub.chmod(0o755)
      shutil.copyfile(launcher, root / "launch_openpilot.sh")
      (root / "launch_openpilot.sh").chmod(0o755)
      # Ensure launch_chffrplus.sh is NOT executed.
      py_stub = root / "launch_chffrplus.sh"
      py_stub.write_text("#!/usr/bin/env bash\necho PYTHON_FALLBACK >&2\nexit 99\n", encoding="utf-8")
      py_stub.chmod(0o755)

      out = subprocess.check_output(
        ["bash", str(root / "launch_openpilot.sh")],
        cwd=root,
        env={"PATH": os.environ["PATH"]},
        text=True,
      ).strip()
      self.assertEqual(out, f"NATIVE:1:--root {root.resolve()}")


if __name__ == "__main__":
  unittest.main()
