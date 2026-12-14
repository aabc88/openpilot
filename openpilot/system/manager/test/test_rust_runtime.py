import hashlib
import os
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

from openpilot.system.manager import rust_runtime as runtime


class TestRustDiagnostics(unittest.TestCase):
  def setUp(self):
    tmp = tempfile.TemporaryDirectory()
    self.addCleanup(tmp.cleanup)
    self.root = Path(tmp.name)
    (self.root / ".git").mkdir()
    self.paths = {key: f"rust/bin/{binary}" for key, binary in runtime.SERVICES.items()}
    self.manifest = self.root / "rust/bin/ssikssik-services.sha256"
    self.exe = self.root / self.paths["proclogd"]
    for name in (*self.paths.values(), *runtime.SCHEMAS):
      path = self.root / name
      path.parent.mkdir(parents=True, exist_ok=True)
      if name in self.paths.values():
        path.write_bytes(b"\x7fELF\x02\x01" + bytes(12) + b"\xb7\x00" + name.encode())
        path.chmod(0o755)
      else:
        path.write_text(name)
    self.sign()
    for context in (patch.dict(os.environ, SSIKSSIK_RUST="1"), patch.object(runtime.platform, "machine", return_value="aarch64"),
                    patch.object(runtime.platform, "system", return_value="Linux"),
                    patch.object(runtime, "c4_variant", return_value="20.8-ssikssik-bt2")):
      context.start()
      self.addCleanup(context.stop)

  def sign(self):
    self.manifest.write_text("".join(f"{hashlib.sha256((self.root / name).read_bytes()).hexdigest()}  {name}\n"
                                     for name in (*self.paths.values(), *runtime.SCHEMAS)))

  def test_explicit_opt_in_only(self):
    self.assertEqual(set(self.paths), {"logmessaged", "proclogd", "statsd"})
    self.assertEqual(runtime.diagnostic_binaries(self.root), self.paths)
    os.environ.pop("SSIKSSIK_RUST")
    self.assertEqual(runtime.diagnostic_binaries(self.root), {})

  def test_source_metadata(self):
    (self.root / ".git").rmdir()
    self.assertEqual(runtime.diagnostic_binaries(self.root), {})
    (self.root / "build.json").write_text('{"openpilot": {}}')
    self.assertEqual(runtime.diagnostic_binaries(self.root), self.paths)

  def test_wrong_device(self):
    with patch.object(runtime, "c4_variant", return_value=None):
      self.assertEqual(runtime.diagnostic_binaries(self.root), {})
    with patch.object(runtime.platform, "machine", return_value="x86_64"):
      self.assertEqual(runtime.diagnostic_binaries(self.root), {})

  def test_missing_or_corrupt_binary(self):
    self.exe.write_bytes(self.exe.read_bytes() + b"x")
    self.assertEqual(runtime.diagnostic_binaries(self.root), {})
    self.exe.unlink()
    self.assertEqual(runtime.diagnostic_binaries(self.root), {})

  def test_wrong_elf_and_permissions(self):
    self.exe.chmod(0o644)
    self.assertEqual(runtime.diagnostic_binaries(self.root), {})
    self.exe.chmod(0o755)
    self.exe.write_bytes(b"\x7fELF\x02\x01" + bytes(12) + b"\x3e\x00")
    self.sign()
    self.assertEqual(runtime.diagnostic_binaries(self.root), {})

  def test_symlink(self):
    moved = self.exe.rename(self.root / "other")
    self.exe.symlink_to(moved)
    self.assertEqual(runtime.diagnostic_binaries(self.root), {})

  def test_missing_or_extra_records(self):
    self.manifest.write_text(self.manifest.read_text() + "0" * 64 + "  rust/bin/controlsd\n")
    self.assertEqual(runtime.diagnostic_binaries(self.root), {})
    self.manifest.unlink()
    self.assertEqual(runtime.diagnostic_binaries(self.root), {})

  def test_proto_changed_after_build(self):
    (self.root / "openpilot/cereal/log.capnp").write_text("changed")
    self.assertEqual(runtime.diagnostic_binaries(self.root), {})


class TestRustAlerts(unittest.TestCase):
  def test_alert_ids_match_cereal_and_python(self):
    import json

    from openpilot.cereal import log
    from openpilot.selfdrive.selfdrived.tests.alert_presentation_cases import load_events

    catalog = json.loads((Path(runtime.BASEDIR) / "rust/crates/selfdrived/data/alerts.json").read_text())
    names = log.OnroadEvent.EventName.schema.enumerants
    for device in ("mici", "tici"):
      events = load_events(device)
      for row in catalog[device]:
        self.assertEqual(names[row["name"]], row["event"])
      self.assertEqual(set(events.EVENTS[names["jetlinkLost"]]), {events.ET.NO_ENTRY, events.ET.SOFT_DISABLE})
      self.assertEqual(set(events.EVENTS[names["jetlinkFallback"]]), {events.ET.WARNING})
