import hashlib
import io
import struct
import subprocess
import sys

import pytest

from rust.tools.ssikssik_proclog_latency import read_event
from rust.tools.ssikssik_verified_replay import main, verified_inputs


@pytest.fixture
def manifest(tmp_path):
  lines = []
  for name in ("2", "10"):
    path = tmp_path / name / "rlog.zst"
    path.parent.mkdir()
    path.write_bytes(name.encode())
    lines.append(f"{hashlib.sha256(path.read_bytes()).hexdigest()}  {name}/rlog.zst")
  result = tmp_path / "logs.sha256"
  result.write_text("\n".join(lines))
  return result


def test_order_and_snapshot(tmp_path, manifest):
  copies = verified_inputs(manifest, tmp_path)
  (tmp_path / "2/rlog.zst").write_bytes(b"changed")
  assert [copy.read_bytes() for copy in copies] == [b"2", b"10"]


def test_one_bit_does_not_launch_chain(tmp_path, manifest, monkeypatch):
  (tmp_path / "10/rlog.zst").write_bytes(b"11")
  monkeypatch.setattr(sys, "argv", ["replay", "chain", "package", str(manifest)])
  monkeypatch.setattr(subprocess, "run", lambda *a, **kw: pytest.fail("unexpected launch"))
  with pytest.raises(ValueError, match="line 2"):
    main()


def test_direct_clock_check_requires_strict_replay(manifest, monkeypatch):
  args = ["replay", "chain", "package", str(manifest), "--require-direct"]
  monkeypatch.setattr(sys, "argv", args)
  calls = []

  def run(argv, check):
    calls.append(argv)
    return subprocess.CompletedProcess(argv, 1)

  monkeypatch.setattr(subprocess, "run", run)
  with pytest.raises(SystemExit) as exc:
    main()
  assert exc.value.code == 2 and not calls
  args.append("--require-match")
  assert main() == 1
  assert calls[0][1:3] == ["--require-match", "--require-direct"]


def test_manifest_validation(tmp_path, manifest):
  line = manifest.read_text().splitlines()[0]
  for i, invalid in enumerate(("", "broken", line + "\n" + line, line.replace("2/rlog", str(tmp_path / "2/rlog")))):
    stage = tmp_path / f"stage{i}"
    stage.mkdir()
    manifest.write_text(invalid)
    with pytest.raises(ValueError):
      verified_inputs(manifest, stage)


def test_reject_outside_symlink(tmp_path, manifest):
  inside = tmp_path / "subdir"
  inside.mkdir()
  (inside / "2").symlink_to(tmp_path / "2")
  nested = inside / "logs.sha256"
  nested.write_text(manifest.read_text().splitlines()[0])
  with pytest.raises(ValueError):
    verified_inputs(nested, tmp_path)


def test_read_exactly_one_event():
  first = struct.pack("<IIQ", 0, 1, 0)
  second = struct.pack("<IIIIQQ", 1, 1, 1, 0, 0, 0)
  stream = io.BytesIO(first + second)
  read_event(stream)
  assert stream.tell() == len(first)
  read_event(stream)
  assert stream.tell() == len(first + second)
  with pytest.raises(EOFError):
    read_event(io.BytesIO(second[:-1]))
  with pytest.raises(ValueError):
    read_event(io.BytesIO(struct.pack("<I", 256)))
