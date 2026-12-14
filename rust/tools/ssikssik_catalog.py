"""Generate the Rust built-in Orin identities from local Python constants. No imports, URLs or weights."""
import argparse
import ast
import json
import re
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
TARGET = ROOT / "rust/crates/ssikssik/src/models.json"


def models():
  constants = {}
  for path in ("jetlink_repo/jetlink/spec.py", "openpilot/jetlink_models.py"):
    for node in ast.parse((ROOT / path).read_text()).body:
      if isinstance(node, ast.Assign) and isinstance(node.value, ast.Constant) and isinstance(node.targets[0], ast.Name):
        constants[node.targets[0].id] = node.value.value
      if isinstance(node, ast.AnnAssign) and getattr(node.target, "id", "") == "MODEL_GROUPS":
        groups = node.value
  def read(expr):
    return constants[expr.id] if isinstance(expr, ast.Name) else ast.literal_eval(expr)
  rows = []
  for group in groups.values:
    for key, val in zip(group.keys, group.values, strict=True):
      sha, name, size = read(key), read(val.elts[0]), read(val.elts[1])
      if not re.fullmatch("[0-9a-f]{64}", sha) or type(size) is not int or not 0 < size <= 4 << 30 or not name:
        raise ValueError("invalid model identity")
      rows.append([sha, name, size])
  if len({r[0] for r in rows}) != len(rows) or rows[0][0] != constants["FAIRY"]:
    raise ValueError("duplicate model or changed default")
  return rows


if __name__ == "__main__":
  parser = argparse.ArgumentParser(description=__doc__)
  parser.add_argument("--check", action="store_true")
  args = parser.parse_args()
  data = "[\n  " + ",\n  ".join(map(json.dumps, models())) + "\n]\n"
  if args.check:
    if not TARGET.is_file() or TARGET.read_text() != data:
      raise SystemExit("regenerate Rust Jetlink identities with python3 rust/tools/ssikssik_catalog.py")
  else:
    TARGET.write_text(data)
  print(f"{len(models())} built-in Orin identities")
