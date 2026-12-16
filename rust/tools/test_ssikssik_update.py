import hashlib
import os
from pathlib import Path
import signal
import subprocess
import sys
from types import SimpleNamespace
from unittest.mock import Mock, patch

import pytest

from openpilot.system.manager.rust_update import RustUpdate
from rust.tools import ssikssik_update as update


def test_dependencies(monkeypatch):
  monkeypatch.chdir(Path(__file__).resolve().parents[2])
  with patch.object(Path, "is_file", return_value=True):
    groups = update.installed("estimators")
  targets = update.binaries(groups)
  assert sum(map(len, groups.values())) == 29
  assert not update.affected(["rust/README.md", "rust/crates/ui-application/src/main.rs"], targets)
  assert update.affected(["rust/crates/soundd/src/policy.rs"], targets) == {Path("rust/bin/guidance/openpilot-soundd")}
  assert {p.name for p in update.affected(["rust/crates/ublox/src/lib.rs"], targets)} == {"openpilot-ubloxd", "openpilot-pigeond"}
  assert {p.name for p in update.affected(["rust/crates/ssikssik-services/src/obd/elm.rs"], targets)} == {"ssikssik-obdd"}
  old = '[[package]]\nname="dep"\nversion="1"\n[[package]]\nname="openpilot-navd"\nversion="1"\ndependencies=["dep"]'
  packages = update.changed_lock_packages(old, old.replace('version="1"', 'version="2"', 1))
  assert {p.name for p in update.affected([], targets, packages)} == {"openpilot-navd"}
  for name in ["rust/Cargo.lock", "opendbc_repo/opendbc/car/car.capnp", "rust/crates/cereal/build.rs"]:
    assert update.affected([name], targets) == set(targets)
  assert "openpilot-locationd" in {p.name for p in update.affected(["rednose_repo/rednose/helpers/ekf_sym.cc"], targets)}


def test_version_header_selects_only_installed_logger(monkeypatch):
  monkeypatch.chdir(Path(__file__).resolve().parents[2])
  with patch.object(Path, "is_file", return_value=True):
    targets = update.binaries(update.installed("estimators"))
  header = "openpilot/common/version.h"
  logger = Path("rust/bin/recording/openpilot-loggerd")
  assert update.affected([header], targets) == {logger}
  assert not update.affected([header + ".md"], targets)
  assert not update.affected([header], set(targets) - {logger})


@pytest.mark.parametrize(("source", "expected"), [
  ("openpilot/common/version.h", {"openpilot-camerad", "openpilot-encoderd", "openpilot-pandad", "openpilot-loggerd"}),
  ("openpilot/selfdrive/modeld/jetlink/cinque-v3.json", {"jetlinkd-rs", "openpilot-driving-modeld"}),
  ("openpilot/selfdrive/selfdrived/alerts_offroad.json", {"openpilot-selfdrived", "openpilot-updated", "openpilot-hardwared"}),
  ("openpilot/tools/replay/qcom_decoder.h", {"openpilot-encoderd"}),
  ("openpilot/system/loggerd/encoder/cluster_h264_encoder.cc", {"openpilot-encoderd"}),
  ("openpilot/system/hardware/tici/gsma_ci_bundle.pem", {"openpilot-lpa"}),
])
def test_compiled_inputs_select_owners_and_dependents(monkeypatch, source, expected):
  monkeypatch.chdir(Path(__file__).resolve().parents[2])
  targets = {Path("rust/bin") / name for name in expected | {"openpilot-logmessaged"}}
  assert {p.name for p in update.affected([source], targets)} == expected
  assert not update.affected([source + ".bak"], targets)


def test_parked_window_and_cancellation(monkeypatch, tmp_path):
  monkeypatch.setenv("SSIKSSIK_RUST", "estimators")
  state = SimpleNamespace(started=False, thermalStatus="green")
  panda = SimpleNamespace(ignitionLine=False, ignitionCan=False, controlsAllowed=False, pandaType="tres")
  class Messages(dict):
    valid = {"deviceState": True, "pandaStates": True}
    logMonoTime = {}

  sm = Messages(deviceState=state, pandaStates=[panda])
  scheduler = RustUpdate(tmp_path)

  def tick(t, head="a"):
    sm.logMonoTime = dict.fromkeys(sm.valid, t * 10**9)
    scheduler.update(sm, head, t)

  with patch("subprocess.Popen") as spawn, patch("os.killpg") as kill:
    spawn.return_value.poll.return_value = None
    tick(0)
    tick(9)
    panda.controlsAllowed = True
    tick(10)
    panda.controlsAllowed = False
    tick(12)
    tick(21)
    spawn.assert_not_called()
    tick(22)
    assert spawn.call_count == 1
    assert spawn.call_args.args[0][-2:] == ["prepare", "a"]
    panda.ignitionCan = True
    tick(23)
    kill.assert_called_once()
    panda.ignitionCan = False
    tick(30)
    tick(40)
    scheduler.update(sm, "a", 45)
    assert kill.call_count == 2
    tick(50)
    tick(60)
    tick(61, "b")
    assert kill.call_count == 3
    tick(71, "b")
    spawn.return_value.poll.return_value = 0
    tick(72, "b")
    tick(200, "b")
    assert spawn.call_count == 4


@pytest.mark.parametrize("interrupted", [False, True])
def test_return_to_prepared_checkout(monkeypatch, tmp_path, interrupted):
  monkeypatch.setenv("SSIKSSIK_RUST", "1")
  state = SimpleNamespace(started=False, thermalStatus="green")
  panda = SimpleNamespace(ignitionLine=False, ignitionCan=False, controlsAllowed=False, pandaType="tres")

  class Messages(dict):
    valid = {"deviceState": True, "pandaStates": True}

  sm = Messages(deviceState=state, pandaStates=[panda])
  scheduler = RustUpdate(tmp_path)

  def tick(t, head):
    sm.logMonoTime = dict.fromkeys(sm.valid, t * 10**9)
    scheduler.update(sm, head, t)

  with patch("subprocess.Popen") as spawn, patch("os.killpg") as kill:
    tick(0, "a")
    tick(10, "a")
    spawn.return_value.poll.return_value = 0
    tick(11, "a")
    assert scheduler.done == "a"
    spawn.return_value.poll.return_value = None
    tick(12, "b")
    if interrupted:
      tick(22, "b")  # prepare(b) may already have discarded pending(a)
      tick(23, "a")
      kill.assert_called_once()
      tick(32, "a")
      assert spawn.call_count == 2
      tick(33, "a")
      assert spawn.call_count == 3
      assert spawn.call_args.args[0][-2:] == ["prepare", "a"]
    else:
      tick(21, "a")
      tick(22, "b")
      assert spawn.call_count == 1  # a different checkout broke the parked window
      tick(32, "b")
      assert spawn.call_count == 2
      assert spawn.call_args.args[0][-2:] == ["prepare", "b"]


def git(*args):
  return subprocess.check_output(["git", "-c", "user.name=Test", "-c", "user.email=test@example.invalid", *args],
                                 text=True).strip()


def commit():
  git("commit", "-qm", "fixture")
  return git("rev-parse", "HEAD")


@pytest.fixture
def checkout(tmp_path, monkeypatch):
  monkeypatch.chdir(tmp_path)
  monkeypatch.setenv("SSIKSSIK_RUST", "1")
  monkeypatch.setattr(update.rt, "c4_variant", lambda: "20.8-ssikssik-bt2")
  monkeypatch.setattr(update.rt.platform, "system", lambda: "Linux")
  monkeypatch.setattr(update.rt.platform, "machine", lambda: "aarch64")
  original = update.rt.runtime_binaries
  monkeypatch.setattr(update.rt, "runtime_binaries", lambda root=tmp_path: original(root))
  monkeypatch.setattr(update.shutil, "disk_usage", lambda _: SimpleNamespace(free=20 * 1024**3))
  git("init", "-q", "-b", "local")
  update.BIN.mkdir(parents=True)
  update.CACHE.mkdir()
  Path("rust/.gitignore").write_text("/bin/\n/.pull/\n")
  sources = []
  outputs = []
  elf = b"\x7fELF\x02\x01" + bytes(12) + b"\xb7\x00"
  for binary in update.rt.SERVICES.values():
    path = update.BIN / binary
    path.write_bytes(elf + b"old")
    path.chmod(0o755)
    outputs.append(path)
    folder = Path("rust/crates") / binary
    folder.mkdir(parents=True)
    (folder / "Cargo.toml").write_text(f'[package]\nname="{binary}"\n[dependencies]\ncereal={{path="../cereal"}}\n')
    sources.append(folder / "main.rs")
    sources[-1].write_text("first")
  for name in update.rt.SCHEMAS:
    path = Path(name)
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text("schema")
  git("add", "--", "rust/.gitignore", "rust/crates", *update.rt.SCHEMAS)
  manifest = update.BIN / update.MANIFEST
  manifest.write_text("".join(f"{update.digest(p)}  {p}\n" for p in [*outputs, *map(Path, update.rt.SCHEMAS)]))
  update.write(update.CACHE / "last.json", {"head": commit(), "receipts": update.receipts(update.installed("1"))})
  git("switch", "-qc", "incoming")
  sources[0].write_text("second")
  git("add", "--", str(sources[0]))
  head = commit()
  git("switch", "-q", "local")
  git("pull", "--ff-only", "-q", ".", "incoming")
  assert git("rev-parse", "HEAD") == head

  def build(targets, stage):
    assert targets == {outputs[0]: "services"}
    new = stage / outputs[0]
    new.unlink()
    new.write_bytes(elf + b"new")
    new.chmod(0o755)

  monkeypatch.setattr(update, "build", build)
  run = subprocess.run
  monkeypatch.setattr(subprocess, "run", lambda args, **kw: SimpleNamespace(returncode=0, stdout="", stderr="")
                      if args[0] == "ldd" else run(args, **kw))

  def swap(a, b):
    tmp = tmp_path / "exchange"
    a.rename(tmp)
    b.rename(a)
    tmp.rename(b)
  if update.sys.platform != "linux":
    monkeypatch.setattr(update, "exchange", swap)
  return head, sources, outputs


def test_prepare_then_activate(checkout):
  head, _, outputs = checkout
  inode = outputs[1].stat().st_ino
  update.prepare(head, "1")
  assert outputs[0].read_bytes().endswith(b"old")
  update.activate("1")
  assert outputs[0].read_bytes().endswith(b"new")
  assert outputs[1].stat().st_ino == inode
  assert (update.CACHE / "previous" / outputs[0]).read_bytes().endswith(b"old")
  update.prepare(head, "1")
  assert not (update.CACHE / "pending").exists()


@pytest.mark.parametrize("source", ["openpilot/common/version.h", "openpilot/selfdrive/modeld/jetlink/cinque-v3.json",
                                    "openpilot/selfdrive/selfdrived/alerts_offroad.json"])
def test_uncommitted_build_input_blocks_update(checkout, source):
  _, _, outputs = checkout
  source = Path(source)
  source.parent.mkdir(parents=True, exist_ok=True)
  source.write_text("committed\n")
  git("add", "--", str(source))
  head = commit()
  update.prepare(head, "1")
  source.write_text("uncommitted\n")
  with pytest.raises(ValueError, match="dirty build inputs"):
    update.activate("1")
  assert all(p.read_bytes().endswith(b"old") for p in outputs)
  with pytest.raises(ValueError, match="dirty build inputs"):
    update.prepare(head, "1")


@pytest.mark.parametrize("fault", ["compile", "hash", "ldd", "dirty", "moved", "refresh", "rollback"])
def test_failures_leave_live_files(checkout, monkeypatch, fault):
  head, sources, outputs = checkout
  before = {p: update.digest(p) for p in update.BIN.iterdir()}
  if fault == "compile":
    monkeypatch.setattr(update, "build", Mock(side_effect=ValueError("build")))
  if fault == "dirty":
    sources[0].write_text("uncommitted")
  if fault == "ldd":
    run = subprocess.run
    monkeypatch.setattr(subprocess, "run", lambda args, **kw: SimpleNamespace(returncode=0, stdout="undefined symbol", stderr="")
                        if args[0] == "ldd" else run(args, **kw))
  if fault == "refresh":
    monkeypatch.setattr(update, "refresh", lambda *a: None)
  with pytest.raises(ValueError):
    update.prepare(head, "1")
    if fault == "hash":
      (update.CACHE / "pending" / outputs[0]).write_bytes(b"bad")
    if fault == "moved":
      git("commit", "--allow-empty", "-qm", "new target")
    if fault == "rollback":
      monkeypatch.setattr(update, "write", Mock(side_effect=ValueError("full")))
    update.activate("1")
  assert before == {p: update.digest(p) for p in update.BIN.iterdir()}


def test_interrupted_replacement_requires_repreparing_old_target(checkout, monkeypatch):
  head, _, outputs = checkout
  update.prepare(head, "1")
  git("switch", "-qc", "other")
  git("commit", "--allow-empty", "-qm", "other target")
  with monkeypatch.context() as m:
    m.setattr(update, "build", Mock(side_effect=InterruptedError))
    with pytest.raises(InterruptedError):
      update.prepare(git("rev-parse", "HEAD"), "1")
  git("switch", "-q", "local")
  assert not (update.CACHE / "pending").exists()
  assert all(p.read_bytes().endswith(b"old") for p in outputs)
  update.prepare(head, "1")
  update.activate("1")
  assert outputs[0].read_bytes().endswith(b"new")
  assert set(update.rt.runtime_binaries()) == set(update.rt.SERVICES)


def test_documentation_pull_skips_compile(checkout, monkeypatch):
  head, _, _ = checkout
  update.prepare(head, "1")
  update.activate("1")
  Path("README.md").write_text("doc only")
  git("add", "--", "README.md")
  build = Mock()
  monkeypatch.setattr(update, "build", build)
  update.prepare(commit(), "1")
  build.assert_not_called()
  assert not (update.CACHE / "pending").exists()


def test_modified_candidate_is_rebuilt(checkout):
  head, _, outputs = checkout
  update.prepare(head, "1")
  (update.CACHE / "pending" / outputs[0]).write_bytes(b"bad")
  update.prepare(head, "1")
  update.activate("1")
  assert outputs[0].read_bytes().endswith(b"new")


def test_disallowed_or_missing_rust_profile(tmp_path):
  with patch.dict("os.environ", SSIKSSIK_RUST=""):
    RustUpdate(tmp_path).update(None, "a", 1)


def test_activation_is_under_boot_lock_before_manager():
  root = Path(__file__).resolve().parents[2]
  script = (root / "launch_chffrplus.sh").read_text()
  launch = script[script.index("function launch {"):]
  activate = launch.index("-m rust.tools.ssikssik_update activate")
  assert launch.index("export CARROT_BOOT_LOCK_FD=9") < launch.index('run_startup_command ./build.py') < activate
  assert activate < launch.index("run_startup_command start_manager")


def test_activation_rejects_wrong_lock(checkout, monkeypatch, tmp_path):
  monkeypatch.setattr(update.sys, "argv", ["test", "activate"])
  lock = tmp_path / "real_lock"
  lock.touch()
  monkeypatch.setattr(update, "LOCK_PATH", str(lock))
  with (tmp_path / "other_lock").open("wb") as wrong:
    monkeypatch.setenv("CARROT_BOOT_LOCK_FD", str(wrong.fileno()))
    with pytest.raises(ValueError, match="wrong boot lock"):
      update.main()


@pytest.mark.parametrize("damage", ["truncated", "missing", "empty", "wrong type", "partial"])
def test_broken_ready_cannot_skip_checks_and_is_rebuilt(checkout, monkeypatch, damage):
  import json
  head, _, outputs = checkout
  update.prepare(head, "1")
  ready = update.CACHE / "pending/ready.json"
  data = json.loads(ready.read_text())
  if damage == "truncated":
    ready.write_text("{")
  elif damage == "missing":
    ready.unlink()
  else:
    if damage == "empty":
      data["files"] = {}
    elif damage == "wrong type":
      data["files"] = []
    else:
      del data["before"]
    update.write(ready, data)
  with pytest.raises((ValueError, FileNotFoundError)):
    update.activate("1")
  assert outputs[0].read_bytes().endswith(b"old")
  build = Mock(wraps=update.build)
  monkeypatch.setattr(update, "build", build)
  update.prepare(head, "1")
  build.assert_called_once()
  update.activate("1")
  assert outputs[0].read_bytes().endswith(b"new")


@pytest.mark.parametrize("damage", ["{", "[]", '{}', '{"head": [], "receipts": null}'])
def test_invalid_last_requires_full_rebuild(checkout, damage):
  head, _, outputs = checkout
  (update.CACHE / "last.json").write_text(damage)
  groups = update.installed("1")
  assert update.changes(head, groups, update.receipts(groups)) == set(outputs)


def test_interrupted_build_then_low_space(checkout, monkeypatch):
  head, _, outputs = checkout
  stage = update.CACHE / "building"
  stage.mkdir()
  (stage / "partial").write_bytes(b"partial")
  with monkeypatch.context() as m:
    m.setattr(update.shutil, "disk_usage", lambda _: SimpleNamespace(free=6 * 1024**3 - 1))
    with pytest.raises(ValueError, match="6 GiB"):
      update.prepare(head, "1")
  assert not stage.exists() and not (update.CACHE / "pending").exists()
  assert all(p.read_bytes().endswith(b"old") for p in outputs)
  update.prepare(head, "1")
  update.activate("1")
  assert set(update.rt.runtime_binaries()) == set(update.rt.SERVICES)


def test_schema_change_rebuilds_installed_group(checkout, monkeypatch):
  _, _, outputs = checkout
  schema = Path(update.rt.SCHEMAS[0])
  schema.write_text("new schema")
  git("add", "--", str(schema))
  def build(targets, stage):
    assert set(targets) == set(outputs)
    for path in targets:
      new = stage / path
      data = new.read_bytes()
      new.unlink()
      new.write_bytes(data + b"schema2")
      new.chmod(0o755)
  monkeypatch.setattr(update, "build", build)
  update.prepare(commit(), "1")
  assert all(p.read_bytes().endswith(b"old") for p in outputs)
  update.activate("1")
  assert set(update.rt.runtime_binaries()) == set(update.rt.SERVICES)
  assert all(p.read_bytes().endswith(b"schema2") for p in outputs)


@pytest.mark.parametrize("fault", ["before_receipt", "after_receipt", "prepare_again", "corrupt", "backup_changed"])
def test_interrupted_activation(checkout, fault):
  head, _, outputs = checkout
  update.prepare(head, "1")
  pending = update.CACHE / "pending"
  update.exchange(update.BIN, pending / update.BIN)
  live = outputs[0].stat().st_ino
  if fault == "after_receipt":
    update.write(update.CACHE / "last.json", {"head": head, "receipts": update.receipts(update.installed("1"))})
  if fault == "prepare_again":
    update.prepare(head, "1")
  if fault in ("corrupt", "backup_changed"):
    if fault == "corrupt":
      outputs[0].write_bytes(b"bad")
    else:
      (pending / update.BIN / update.MANIFEST).write_bytes(b"bad")
    with pytest.raises(ValueError):
      update.activate("1")
    assert (pending / outputs[0]).read_bytes().endswith(b"old")
    return
  update.activate("1")
  assert outputs[0].stat().st_ino == live
  assert (update.CACHE / "previous" / outputs[0]).read_bytes().endswith(b"old")
  assert not pending.exists()
  assert not update.changes(head, update.installed("1"), update.receipts(update.installed("1")))


def test_peripheral_asset_change_refreshes_manifest_and_preserves_lib_guard(tmp_path, monkeypatch):
  monkeypatch.chdir(tmp_path)
  monkeypatch.setenv("SSIKSSIK_RUST", "estimators")
  monkeypatch.setattr(update.rt, "c4_variant", lambda: "20.8-ssikssik-bt2")
  monkeypatch.setattr(update.rt.platform, "system", lambda: "Linux")
  monkeypatch.setattr(update.rt.platform, "machine", lambda: "aarch64")
  original = update.rt.runtime_binaries
  monkeypatch.setattr(update.rt, "runtime_binaries", lambda root=tmp_path: original(root))
  monkeypatch.setattr(update.shutil, "disk_usage", lambda _: SimpleNamespace(free=20 * 1024**3))
  run = subprocess.run
  monkeypatch.setattr(subprocess, "run", lambda args, **kw: SimpleNamespace(returncode=0, stdout="", stderr="")
                      if args[0] == "ldd" else run(args, **kw))
  if update.sys.platform != "linux":
    def swap(a, b):
      tmp = tmp_path / "exchange"
      a.rename(tmp)
      b.rename(a)
      tmp.rename(b)
    monkeypatch.setattr(update, "exchange", swap)

  git("init", "-q", "-b", "local")
  Path("rust/.gitignore").parent.mkdir(parents=True, exist_ok=True)
  Path("rust/.gitignore").write_text("/bin/\n/.pull/\n")
  for name in update.rt.SCHEMAS:
    p = Path(name)
    p.parent.mkdir(parents=True, exist_ok=True)
    p.write_text(f"schema {name}")
  ccnc_services, _, ccnc_assets = update.rt.PERIPHERALS["ccnc"]
  for asset in ccnc_assets:
    p = Path(asset)
    p.parent.mkdir(parents=True, exist_ok=True)
    p.write_text(f"v1 {asset}")
  Path("rust/Cargo.lock").write_text("")
  git("add", "--", "rust/.gitignore", "rust/Cargo.lock", *update.rt.SCHEMAS, *ccnc_assets)

  elf = b"\x7fELF\x02\x01" + bytes(12) + b"\xb7\x00"

  def write_bundle(folder, bins, extra_files=()):
    folder.mkdir(parents=True, exist_ok=True)
    lines = []
    for name in bins:
      crate = Path("rust/crates") / name
      if not crate.exists():
        crate.mkdir(parents=True)
        (crate / "Cargo.toml").write_text(f'[package]\nname="{name}"\n')
      target = folder / name
      target.write_bytes(elf + name.encode() + b"v1")
      target.chmod(0o755)
      lines.append(f"{update.digest(target)}  {target}\n")
    for rel in extra_files:
      lines.append(f"{update.digest(Path(rel))}  {rel}\n")
    manifest = folder / update.MANIFEST
    manifest.write_text("".join(lines), encoding="ascii")
    return update.digest(manifest)

  base = update.BIN / "estimators"
  base_bins = [*(update.rt.SERVICES | update.rt.PROFILES["estimators"]).values(), update.rt.CHILD]
  write_bundle(base, base_bins, update.rt.SCHEMAS)
  ublox = base / "openpilot-ubloxd"
  Path("rust/crates/openpilot-ubloxd").mkdir(parents=True, exist_ok=True)
  Path("rust/crates/openpilot-ubloxd/Cargo.toml").write_text('[package]\nname="openpilot-ubloxd"\n')
  ublox.write_bytes(elf + b"ubloxv1")
  ublox.chmod(0o755)
  support_pin = write_bundle(update.BIN / "support", [*update.rt.SUPPORT.values(), update.rt.CHILD], update.rt.SCHEMAS)
  guidance_pin = write_bundle(update.BIN / "guidance", list(update.rt.GUIDANCE.values()), update.rt.SCHEMAS)
  ccnc_libs = []
  for lib_name in update.rt.OPENCV:
    lib = update.BIN / "ccnc" / "lib" / lib_name
    lib.parent.mkdir(parents=True, exist_ok=True)
    lib.write_bytes(elf + lib_name.encode() + b"v1")
    ccnc_libs.append(str(lib))
  ccnc_bin_name = next(iter(ccnc_services.values()))
  ccnc_pin = write_bundle(update.BIN / "ccnc", list(ccnc_services.values()), (*ccnc_assets, *ccnc_libs, *update.rt.SCHEMAS))
  git("add", "--", "rust/crates")

  schema_key = hashlib.sha256(
    "\n".join(f"{update.digest(Path(name))}  {name}" for name in update.rt.SCHEMAS).encode("ascii")
  ).hexdigest()
  ublox_pin = update.digest(ublox)
  addons = {schema_key: {"ccnc": ccnc_pin}}
  monkeypatch.setattr(update.rt, "UBLOX_DECODER_SHA256", ublox_pin)
  monkeypatch.setattr(update.rt, "UBLOX_SCHEMA_HASHES", {schema_key})
  monkeypatch.setattr(update.rt, "SUPPORT_MANIFEST_SHA256", support_pin)
  monkeypatch.setattr(update.rt, "GUIDANCE_MANIFEST_SHA256", guidance_pin)
  monkeypatch.setattr(update.rt, "PULL_ADDONS", addons)

  base_head = commit()
  groups = update.installed("estimators")
  update.CACHE.mkdir(parents=True, exist_ok=True)
  update.write(update.CACHE / "last.json", {"head": base_head, "receipts": update.receipts(groups)})

  changed_asset = Path(ccnc_assets[0])
  changed_asset.write_text("v2 asset")
  git("add", "--", str(changed_asset))
  new_head = commit()

  def build(targets, stage):
    assert targets == {update.BIN / "ccnc" / ccnc_bin_name: "ccnc"}
    for path in targets:
      out = stage / path
      out.unlink()
      out.write_bytes(elf + b"ccncv2")
      out.chmod(0o755)
  monkeypatch.setattr(update, "build", build)

  expected_lines = []
  for line in (update.BIN / "ccnc" / update.MANIFEST).read_text("ascii").splitlines():
    old, name = line.split("  ", 1)
    if name == str(update.BIN / "ccnc" / ccnc_bin_name):
      old = hashlib.sha256(elf + b"ccncv2").hexdigest()
    elif name == str(changed_asset):
      old = update.digest(changed_asset)
    expected_lines.append(f"{old}  {name}\n")
  addons[schema_key]["ccnc"] = hashlib.sha256("".join(expected_lines).encode("ascii")).hexdigest()

  update.prepare(new_head, "estimators")
  update.activate("estimators")
  assert (update.BIN / "ccnc" / ccnc_bin_name).read_bytes() == elf + b"ccncv2"

  # Native library tampering must never be blessed by refresh().
  Path(ccnc_libs[0]).write_bytes(elf + b"tampered")
  changed_asset.write_text("v3 asset")
  git("add", "--", str(changed_asset))
  tampered_head = commit()
  with pytest.raises(ValueError, match="ccnc_lane_type"):
    update.prepare(tampered_head, "estimators")


def test_stop_reaps_killed_child_process_group(tmp_path):
  scheduler = RustUpdate(tmp_path)
  proc = subprocess.Popen([sys.executable, "-c", "import time; time.sleep(60)"], start_new_session=True)
  scheduler.job = proc
  scheduler.stop()
  assert scheduler.job is None
  assert proc.returncode == -signal.SIGKILL
  with pytest.raises(ChildProcessError):
    os.waitpid(proc.pid, os.WNOHANG)


def test_repo_lock_contention_schedules_30s_retry(monkeypatch, tmp_path):
  monkeypatch.setenv("SSIKSSIK_RUST", "1")
  state = SimpleNamespace(started=False, thermalStatus="green")
  panda = SimpleNamespace(ignitionLine=False, ignitionCan=False, controlsAllowed=False, pandaType="tres")
  class Messages(dict):
    valid = {"deviceState": True, "pandaStates": True}
    logMonoTime = {}
  sm = Messages(deviceState=state, pandaStates=[panda])
  scheduler = RustUpdate(tmp_path)

  def tick(t, head="a"):
    sm.logMonoTime = dict.fromkeys(sm.valid, t * 10**9)
    scheduler.update(sm, head, t)

  with patch("subprocess.Popen") as spawn:
    spawn.return_value.poll.return_value = None
    tick(0)
    tick(10)
    assert spawn.call_count == 1
    spawn.return_value.poll.return_value = 75
    tick(11)
    assert scheduler.retry == 41
    tick(40.9)
    assert spawn.call_count == 1
    spawn.return_value.poll.return_value = None
    tick(41)
    assert spawn.call_count == 2
