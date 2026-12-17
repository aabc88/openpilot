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
    self.assertEqual(runtime.runtime_binaries(self.root), self.paths)
    os.environ.pop("SSIKSSIK_RUST")
    self.assertEqual(runtime.runtime_binaries(self.root), {})

  def test_source_metadata(self):
    (self.root / ".git").rmdir()
    self.assertEqual(runtime.runtime_binaries(self.root), {})
    (self.root / "build.json").write_text('{"openpilot": {}}')
    self.assertEqual(runtime.runtime_binaries(self.root), self.paths)

  def test_wrong_device(self):
    with patch.object(runtime, "c4_variant", return_value=None):
      self.assertEqual(runtime.runtime_binaries(self.root), {})
    with patch.object(runtime.platform, "machine", return_value="x86_64"):
      self.assertEqual(runtime.runtime_binaries(self.root), {})

  def test_missing_or_corrupt_binary(self):
    self.exe.write_bytes(self.exe.read_bytes() + b"x")
    self.assertEqual(runtime.runtime_binaries(self.root), {})
    self.exe.unlink()
    self.assertEqual(runtime.runtime_binaries(self.root), {})

  def test_wrong_elf_and_permissions(self):
    self.exe.chmod(0o644)
    self.assertEqual(runtime.runtime_binaries(self.root), {})
    self.exe.chmod(0o755)
    self.exe.write_bytes(b"\x7fELF\x02\x01" + bytes(12) + b"\x3e\x00")
    self.sign()
    self.assertEqual(runtime.runtime_binaries(self.root), {})

  def test_symlink(self):
    moved = self.exe.rename(self.root / "other")
    self.exe.symlink_to(moved)
    self.assertEqual(runtime.runtime_binaries(self.root), {})

  def test_missing_or_extra_records(self):
    self.manifest.write_text(self.manifest.read_text() + "0" * 64 + "  rust/bin/controlsd\n")
    self.assertEqual(runtime.runtime_binaries(self.root), {})
    self.manifest.unlink()
    self.assertEqual(runtime.runtime_binaries(self.root), {})

  def test_proto_changed_after_build(self):
    (self.root / "openpilot/cereal/log.capnp").write_text("changed")
    self.assertEqual(runtime.runtime_binaries(self.root), {})

  def build_profile(self, mode, services):
    os.environ["SSIKSSIK_RUST"] = mode
    self.assertEqual(runtime.runtime_binaries(self.root), {})
    extended = self.root / "rust/bin" / mode
    extended.mkdir()
    paths = {key: f"rust/bin/{mode}/{binary}" for key, binary in (runtime.SERVICES | services).items()}
    child = f"rust/bin/{mode}/openpilot-process-child"
    for path in (*paths.values(), child):
      (self.root / path).write_bytes(self.exe.read_bytes())
      (self.root / path).chmod(0o755)
    names = (*paths.values(), child, *runtime.SCHEMAS)
    (extended / "ssikssik-services.sha256").write_text("".join(
      f"{hashlib.sha256((self.root / name).read_bytes()).hexdigest()}  {name}\n" for name in names))
    self.assertEqual(runtime.runtime_binaries(self.root), paths)
    return paths, child

  def test_pose_only_adds_sensord_and_locationd(self):
    paths, child = self.build_profile("pose", runtime.POSE)
    self.assertEqual(set(paths) - set(self.paths), {"sensord", "locationd"})
    self.assertEqual(runtime.runtime_command("sensord", paths["sensord"]), [paths["sensord"], "--launcher", child])
    self.assertEqual(runtime.runtime_command("locationd", paths["locationd"]), [paths["locationd"]])
    for file in (paths["sensord"], paths["locationd"], child):
      original = (self.root / file).read_bytes()
      (self.root / file).write_bytes(original + b"x")
      self.assertEqual(runtime.runtime_binaries(self.root), {})
      (self.root / file).write_bytes(original)
    os.environ["SSIKSSIK_RUST"] = "sensors"
    self.assertEqual(runtime.runtime_binaries(self.root), {})
    os.environ["SSIKSSIK_RUST"] = "1"
    self.assertEqual(runtime.runtime_binaries(self.root), self.paths)

  def test_estimators_keep_gps_model_and_controls_out(self):
    paths, child = self.build_profile("estimators", runtime.ESTIMATORS)
    self.assertEqual(set(paths), {"logmessaged", "statsd", "proclogd", "sensord", "locationd", "calibrationd", "paramsd", "lagd"})
    for name in ("calibrationd", "paramsd", "lagd"):
      self.assertEqual(runtime.runtime_command(name, paths[name]), [paths[name]])
      binary = self.root / paths[name]
      binary.chmod(0o644)
      self.assertEqual(runtime.runtime_binaries(self.root), {})
      binary.chmod(0o755)
    (self.root / child).unlink()
    self.assertEqual(runtime.runtime_binaries(self.root), {})
    os.environ["SSIKSSIK_RUST"] = "sensors"
    self.assertEqual(runtime.runtime_binaries(self.root), {})

  def test_ublox_verified_release_schemas(self):
    key = "82edae91d916e780c8521719fd6216a1e7a7a5f10cc8dc672d05270fdeeb7c92"  # 6e278fea1d
    self.assertIn(key, runtime.PULL_RELEASES)
    self.assertIn(key, runtime.UBLOX_SCHEMA_HASHES)
    self.assertEqual(set(runtime.PULL_ADDONS[key]), runtime.PERIPHERALS.keys() | runtime.OFFLINE.keys())
    for digest in (*runtime.PULL_RELEASES[key], *runtime.PULL_ADDONS[key].values()):
      self.assertRegex(digest, r"^[0-9a-f]{64}$")
    self.assertIn("b2e4114dd81aeab76db5c136b0944730abca831b0cd2828498dac6a5874875f3", runtime.UBLOX_SCHEMA_HASHES)

  def test_current_schema_requires_current_release(self):
    for path in runtime.SCHEMAS:
      (self.root / path).write_bytes((Path(runtime.BASEDIR) / path).read_bytes())
    schema = "\n".join(f"{hashlib.sha256((self.root / path).read_bytes()).hexdigest()}  {path}" for path in runtime.SCHEMAS)
    key = hashlib.sha256(schema.encode()).hexdigest()
    self.assertEqual(key, runtime.C4_APPLY_SCHEMA)
    self.assertIn(key, runtime.UBLOX_SCHEMA_HASHES)
    self.assertEqual(set(runtime.PULL_ADDONS[key]), runtime.PERIPHERALS.keys() | runtime.OFFLINE.keys())
    for digest in (*runtime.PULL_RELEASES[key], *runtime.PULL_ADDONS[key].values()):
      self.assertRegex(digest, r"^[0-9a-f]{64}$")
    paths, _ = self.build_profile("estimators", runtime.ESTIMATORS)
    decoder = self.root / "rust/bin/estimators/openpilot-ubloxd"
    decoder.write_bytes(self.exe.read_bytes())
    decoder.chmod(0o755)
    with patch.object(runtime, "_verified_decoder", return_value=False) as verify:
      self.assertEqual(runtime.runtime_binaries(self.root), paths)
      verify.assert_called_once_with(decoder, runtime.PULL_RELEASES[key][0])

  def test_unverified_schema_stops_at_estimators(self):
    schema = "\n".join(f"{hashlib.sha256((self.root / path).read_bytes()).hexdigest()}  {path}" for path in runtime.SCHEMAS)
    key = hashlib.sha256(schema.encode()).hexdigest()
    self.assertNotIn(key, runtime.UBLOX_SCHEMA_HASHES)
    self.assertNotIn(key, runtime.PULL_RELEASES)
    self.assertNotIn(key, runtime.PULL_ADDONS)
    paths, _ = self.build_profile("estimators", runtime.ESTIMATORS)
    decoder = self.root / "rust/bin/estimators/openpilot-ubloxd"
    decoder.write_bytes(self.exe.read_bytes())
    decoder.chmod(0o755)
    with patch.object(runtime, "_verified_decoder", return_value=True) as verify:
      self.assertEqual(runtime.runtime_binaries(self.root), paths)
      verify.assert_not_called()

  def test_optional_ublox_decoder_is_pinned_and_preserves_legacy_profile(self):
    paths, child = self.build_profile("estimators", runtime.ESTIMATORS)
    name = "rust/bin/estimators/openpilot-ubloxd"
    decoder = self.root / name
    decoder.write_bytes(self.exe.read_bytes())
    decoder.chmod(0o755)
    self.assertEqual(runtime.runtime_binaries(self.root), paths)
    schema = "\n".join(f"{hashlib.sha256((self.root / name).read_bytes()).hexdigest()}  {name}" for name in runtime.SCHEMAS)
    with patch.object(runtime, "UBLOX_DECODER_SHA256", hashlib.sha256(decoder.read_bytes()).hexdigest()), \
         patch.object(runtime, "UBLOX_SCHEMA_HASHES", {hashlib.sha256(schema.encode()).hexdigest()}):
      with patch.object(runtime, "UBLOX_SCHEMA_HASHES", {"0" * 64}):
        self.assertEqual(runtime.runtime_binaries(self.root), paths)
      # A legacy decoder must not pass for a schema with its own release pin.
      key = hashlib.sha256(schema.encode()).hexdigest()
      with patch.object(runtime, "PULL_RELEASES", {key: ("0" * 64,) * 3}):
        self.assertEqual(runtime.runtime_binaries(self.root), paths)
      self.assertEqual(runtime.runtime_binaries(self.root), paths | {"ubloxd": name})
      self.assertEqual(runtime.runtime_command("ubloxd", name), [name])
      for variant in ("20.8", "20.8-ssikssik-bt1"):
        with patch.object(runtime, "c4_variant", return_value=variant):
          self.assertEqual(runtime.runtime_binaries(self.root), paths)
      decoder.chmod(0o644)
      self.assertEqual(runtime.runtime_binaries(self.root), paths)
      decoder.chmod(0o755)
      target = decoder.rename(self.root / "original")
      decoder.symlink_to(target)
      self.assertEqual(runtime.runtime_binaries(self.root), paths)
      decoder.unlink()
      target.rename(decoder)
      (self.root / child).unlink()
      self.assertEqual(runtime.runtime_binaries(self.root), {})

  def test_support_requires_verified_base_decoder_and_exact_bundle(self):
    paths, child = self.build_profile("estimators", runtime.ESTIMATORS)
    decoder = "rust/bin/estimators/openpilot-ubloxd"
    extra, support_pin = self.make_bundle("support", runtime.SUPPORT)
    self.assertEqual(set(extra), {"journald", "feedbackd", "micd", "timed", "deleter", "cweb_push", "tombstoned", "pigeond"})
    support_child = f"rust/bin/support/{runtime.CHILD}"
    (self.root / decoder).write_bytes(self.exe.read_bytes())
    (self.root / decoder).chmod(0o755)
    manifest = self.root / "rust/bin/support/ssikssik-services.sha256"
    record = manifest.read_text()
    schema = "\n".join(f"{hashlib.sha256((self.root / name).read_bytes()).hexdigest()}  {name}" for name in runtime.SCHEMAS)
    digest = hashlib.sha256(self.exe.read_bytes()).hexdigest()
    base = paths | {"ubloxd": decoder}
    with (patch.object(runtime, "UBLOX_DECODER_SHA256", digest),
          patch.object(runtime, "UBLOX_SCHEMA_HASHES", {hashlib.sha256(schema.encode()).hexdigest()})):
      self.assertEqual(runtime.runtime_binaries(self.root), base)
      with patch.object(runtime, "SUPPORT_MANIFEST_SHA256", support_pin):
        self.assertEqual(runtime.runtime_binaries(self.root), base | extra)
        self.check_guidance(base | extra)
        self.assertEqual(runtime.runtime_command("pigeond", extra["pigeond"]), [extra["pigeond"], "--launcher", support_child])
        self.assertEqual(runtime.runtime_command("deleter", extra["deleter"]), [extra["deleter"], "--whole-segments"])
        with patch.object(runtime, "c4_variant", return_value="20.8"):
          self.assertEqual(runtime.runtime_binaries(self.root), paths)
        (self.root / decoder).chmod(0o644)
        self.assertEqual(runtime.runtime_binaries(self.root), paths)
        (self.root / decoder).chmod(0o755)
        manifest.write_text(record + "extra\n")
        self.assertEqual(runtime.runtime_binaries(self.root), base)
        manifest.write_text(record)
        binary = self.root / extra["timed"]
        binary.write_bytes(b"changed")
        self.assertEqual(runtime.runtime_binaries(self.root), base)
        binary.unlink()
        self.assertEqual(runtime.runtime_binaries(self.root), base)
        binary.symlink_to(self.exe)
        self.assertEqual(runtime.runtime_binaries(self.root), base)
        (self.root / child).unlink()
        self.assertEqual(runtime.runtime_binaries(self.root), {})

  def check_guidance(self, previous):
    paths, pin = self.make_bundle("guidance", runtime.GUIDANCE)
    self.assertEqual(set(paths), {"navd", "soundd"})
    manifest = self.root / "rust/bin/guidance/ssikssik-services.sha256"
    data = manifest.read_bytes()
    self.assertEqual(runtime.runtime_binaries(self.root), previous)
    with patch.object(runtime, "GUIDANCE_MANIFEST_SHA256", pin):
      self.assertEqual(runtime.runtime_binaries(self.root), previous | paths)
      with patch.object(runtime, "SUPPORT_MANIFEST_SHA256", "0" * 64):
        self.assertEqual(runtime.runtime_binaries(self.root), {k: v for k, v in previous.items() if k not in runtime.SUPPORT})
      manifest.write_bytes(data + b"extra")
      self.assertEqual(runtime.runtime_binaries(self.root), previous)
      manifest.write_bytes(data)
      (self.root / paths["navd"]).chmod(0o644)
      self.assertEqual(runtime.runtime_binaries(self.root), previous)
      (self.root / paths["navd"]).chmod(0o755)
      (self.root / paths["soundd"]).unlink()
      (self.root / paths["soundd"]).symlink_to(self.exe)
      self.assertEqual(runtime.runtime_binaries(self.root), previous)

  def make_bundle(self, folder, services, assets=(), libraries=()):
    directory = f"rust/bin/{folder}"
    commands = {name: f"{directory}/{exe}" for name, exe in services.items()}
    files = list(commands.values())
    if "pigeond" in services:
      files.append(f"{directory}/{runtime.CHILD}")
    for name in files:
      path = self.root / name
      path.parent.mkdir(parents=True, exist_ok=True)
      path.write_bytes(self.exe.read_bytes())
      path.chmod(0o755)
    if assets or libraries:
      for name in (*assets, *(f"{directory}/lib/{lib}" for lib in (libraries or runtime.OPENCV))):
        path = self.root / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(name)
        files.append(name)
    data = "".join(f"{hashlib.sha256((self.root / name).read_bytes()).hexdigest()}  {name}\n"
                   for name in (*files, *runtime.SCHEMAS)).encode()
    (self.root / directory / "ssikssik-services.sha256").write_bytes(data)
    return commands, hashlib.sha256(data).hexdigest()

  def test_peripherals_require_guidance_and_fail_independently(self):
    base, _ = self.build_profile("estimators", runtime.ESTIMATORS)
    base["ubloxd"] = "rust/bin/estimators/openpilot-ubloxd"
    decoder = self.root / base["ubloxd"]
    decoder.write_bytes(self.exe.read_bytes())
    decoder.chmod(0o755)
    schema = "\n".join(f"{hashlib.sha256((self.root / name).read_bytes()).hexdigest()}  {name}" for name in runtime.SCHEMAS)
    support, support_pin = self.make_bundle("support", runtime.SUPPORT)
    guidance, guidance_pin = self.make_bundle("guidance", runtime.GUIDANCE)
    previous = base | support | guidance
    added, candidates = {}, {}
    for folder, (services, _, assets) in runtime.PERIPHERALS.items():
      paths, pin = self.make_bundle(folder, services, assets)
      added.update(paths)
      candidates[folder] = (services, pin, assets)
    self.assertEqual(set(added), {"obdd", "ccnc_lane_type", "xiaoge_data"})
    for name, binary in added.items():
      args = ["--root", "."] if name == "xiaoge_data" else []
      self.assertEqual(runtime.runtime_command(name, binary), [binary, *args])
    offline, extra = {}, {}
    for folder, bundle in runtime.OFFLINE.items():
      paths, pin = self.make_bundle(folder, bundle.services, libraries=bundle.libraries)
      extra.update(paths)
      offline[folder] = bundle._replace(pin=pin)
    with patch.multiple(runtime, UBLOX_DECODER_SHA256=hashlib.sha256(decoder.read_bytes()).hexdigest(),
                        UBLOX_SCHEMA_HASHES={hashlib.sha256(schema.encode()).hexdigest()},
                        SUPPORT_MANIFEST_SHA256=support_pin, GUIDANCE_MANIFEST_SHA256=guidance_pin):
      self.assertEqual(runtime.runtime_binaries(self.root), previous)
      key = hashlib.sha256(schema.encode()).hexdigest()
      pins = {folder: group[1] for folder, group in candidates.items()} | {folder: addon.pin for folder, addon in offline.items()}
      with patch.object(runtime, "PULL_ADDONS", {key: pins}):
        self.assertEqual(runtime.runtime_binaries(self.root), previous | added | extra)
        self.check_startup_recovery(base, support, guidance, added | extra)
        for folder, name in (("obd", "obdd"), ("receiver", "ssikssik_navi")):
          with patch.dict(pins, {folder: "0" * 64}):
            self.assertEqual(runtime.runtime_binaries(self.root), {k: v for k, v in (previous | added | extra).items() if k != name})
      with patch.object(runtime, "PULL_ADDONS", {"0" * 64: pins}):
        self.assertEqual(runtime.runtime_binaries(self.root), previous)
      with patch.object(runtime, "PERIPHERALS", candidates):
        all_paths = previous | added
        self.assertEqual(len(all_paths), 22)
        with patch.object(runtime, "OFFLINE", offline):
          self.assertEqual(len(all_paths | extra), 29)
          self.assertEqual(runtime.runtime_binaries(self.root), all_paths | extra)
          with patch.object(runtime, "PERIPHERALS", {}):
            self.assertEqual(runtime.runtime_binaries(self.root), previous | extra)
          with patch.object(runtime, "GUIDANCE_MANIFEST_SHA256", "0" * 64):
            self.assertEqual(runtime.runtime_binaries(self.root), base | support)
          (self.root / extra["loggerd"]).chmod(0o644)
          self.assertEqual(runtime.runtime_binaries(self.root), {k: v for k, v in (all_paths | extra).items() if k != "loggerd"})
        self.assertEqual(runtime.runtime_binaries(self.root), all_paths)
        with patch.object(runtime, "GUIDANCE_MANIFEST_SHA256", "0" * 64):
          self.assertEqual(runtime.runtime_binaries(self.root), base | support)
        with patch.object(runtime, "c4_variant", return_value="20.8-ssikssik-bt1"):
          self.assertEqual(runtime.runtime_binaries(self.root), {k: v for k, v in base.items() if k != "ubloxd"})
        for folder, (services, _, assets) in candidates.items():
          expected = {k: v for k, v in all_paths.items() if k not in services}
          directory = self.root / "rust/bin" / folder
          for target in (directory / "ssikssik-services.sha256", *(directory / f for f in services.values()),
                         *(self.root / asset for asset in assets), *(directory / "lib").glob("*")):
            with self.subTest(file=target):
              data = target.read_bytes()
              target.write_bytes(data + b"x")
              self.assertEqual(runtime.runtime_binaries(self.root), expected)
              target.write_bytes(data)
          if assets:
            unexpected = directory / "lib/libc.so.6"
            unexpected.touch()
            self.assertEqual(runtime.runtime_binaries(self.root), expected)
            unexpected.unlink()
            for path in (directory / "lib", (self.root / assets[0]).parent):
              saved = path.rename(path.with_suffix(".saved"))
              path.symlink_to(saved, target_is_directory=True)
              self.assertEqual(runtime.runtime_binaries(self.root), expected)
              path.unlink()
              saved.rename(path)
          (directory / "ssikssik-services.sha256").unlink()
          self.assertEqual(runtime.runtime_binaries(self.root), expected)
          self.make_bundle(folder, services, assets)
        self.assertEqual(runtime.runtime_binaries(self.root), all_paths)

  def check_startup_recovery(self, base, support, guidance, optional):
    from rust.tools import ssikssik_manager as manager

    complete = base | support | guidance | optional
    self.assertEqual(len(complete), 29)
    standalone = manager.full_commands(self.root, self.root / "bin")
    entries = manager.python_plan(next(manager.cases()))["entries"]
    self.assertFalse(complete.keys() & standalone.keys())
    self.assertCountEqual((name for name, _, _ in entries), [*complete, *standalone])
    # Re-resolve on each simulated manager start, including after repair.
    estimators = {name: path for name, path in base.items() if name != "ubloxd"}
    webrtc = {"webrtcd", "ssikssik_webrtcd"}
    for name, binary in complete.items():
      if name in estimators:
        expected = {}
      elif name == "ubloxd":
        expected = estimators
      elif name in support:
        expected = base
      elif name in guidance:
        expected = base | support
      else:
        excluded = webrtc if name in webrtc else {name}
        expected = {key: path for key, path in complete.items() if key not in excluded}
      with self.subTest(unavailable=name):
        target = self.root / binary
        target.chmod(0o644)
        try:
          self.assertEqual(runtime.runtime_binaries(self.root), expected)
        finally:
          target.chmod(0o755)
        self.assertEqual(runtime.runtime_binaries(self.root), complete)

  def test_offline_receipts_and_loader_paths(self):
    names = set()
    for folder, bundle in runtime.OFFLINE.items():
      names.update(bundle.services)
      paths, pin = self.make_bundle(folder, bundle.services, libraries=bundle.libraries)
      directory = f"rust/bin/{folder}"
      with self.subTest(folder=folder):
        self.assertIsNone(runtime._verified_bundle(self.root, directory, bundle.services, bundle.pin, libraries=bundle.libraries))
        valid = runtime._verified_bundle(self.root, directory, bundle.services, pin, libraries=bundle.libraries)
        self.assertIsNotNone(valid)
        self.assertEqual(valid[0], paths)
        for name, binary in paths.items():
          path = Path(runtime.BASEDIR) / binary
          loader = ["/usr/bin/env", f"LD_LIBRARY_PATH={path.parent / 'lib'}"] if bundle.libraries else []
          self.assertEqual(runtime.runtime_command(name, binary), [*loader, str(path)])
        if bundle.libraries:
          (self.root / directory / "lib" / bundle.libraries[0]).unlink()
          self.assertIsNone(runtime._verified_bundle(self.root, directory, bundle.services, pin, libraries=bundle.libraries))
    self.assertEqual(names, {"loggerd", "bridge", "ssikssik_navi", "ssikssik_bluetooth", "webcamerad", "ssikssik_webrtcd", "webrtcd"})

  def test_extended_profile_is_separate_and_atomic(self):
    paths, child = self.build_profile("sensors", runtime.SENSORS)
    self.assertEqual(set(paths) - set(self.paths), {"sensord", "locationd", "calibrationd", "paramsd", "lagd",
                                                 "qcomgpsd", "ubloxd", "pigeond"})
    for name, path in paths.items():
      extra = ["--launcher", child] if name in ("sensord", "pigeond") else []
      self.assertEqual(runtime.runtime_command(name, path), [path, *extra])
    (self.root / child).unlink()
    self.assertEqual(runtime.runtime_binaries(self.root), {})
    os.environ["SSIKSSIK_RUST"] = "1"
    self.assertEqual(runtime.runtime_binaries(self.root), self.paths)

  def test_unsupported_modes_never_select_anything(self):
    for mode in ("all", "control", "true", "0"):
      os.environ["SSIKSSIK_RUST"] = mode
      self.assertEqual(runtime.runtime_binaries(self.root), {})

  def test_pull_prebuilt_entries_are_pinned_and_safe(self):
    self.assertTrue(runtime.PULL_PREBUILT_BASE_URL.startswith("https://"))
    self.assertIn(runtime.C4_APPLY_SCHEMA, runtime.PULL_PREBUILT)
    for schema, entry in runtime.PULL_PREBUILT.items():
      self.assertRegex(schema, r"^[0-9a-f]{64}$")
      self.assertIn(schema, runtime.PULL_RELEASES)
      self.assertIsInstance(entry, tuple)
      self.assertEqual(len(entry), 4)
      source_head, release_tag, asset_name, archive_sha256 = entry
      self.assertRegex(source_head, r"^[0-9a-f]{40}$")
      self.assertRegex(release_tag, r"^[A-Za-z0-9._-]+$")
      self.assertNotIn("..", release_tag)
      self.assertRegex(asset_name, r"^[A-Za-z0-9._-]+\.tar\.zst$")
      self.assertNotIn("..", asset_name)
      self.assertRegex(archive_sha256, r"^[0-9a-f]{64}$")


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
