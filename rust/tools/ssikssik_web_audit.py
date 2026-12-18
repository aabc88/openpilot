"""Static inventory only. Finding the path does not test methods, access checks or responses."""
import ast
import json
from pathlib import Path
import re

ROOT = Path(__file__).resolve().parents[2]
FORK = ROOT / "openpilot/selfdrive/ssikssik"
CRATES = ROOT / "rust/crates"
SERVER = CRATES / "ssikssik-server/src"


def endpoints(source):
  for node in ast.walk(ast.parse(source)):
    if not isinstance(node, ast.Call) or not isinstance(node.func, ast.Attribute):
      continue
    method = node.func.attr.removeprefix("add_")
    if not node.func.attr.startswith("add_") or method not in {"get", "post", "put", "delete", "patch"}:
      continue
    if not node.args or not isinstance(node.args[0], ast.Constant) or not isinstance(node.args[0].value, str):
      continue
    path = node.args[0].value
    if path.startswith("/"):
      yield method.upper(), path


def source_files(root, pattern):
  for file in root.rglob(pattern):
    if {"test", "tests"}.intersection(file.relative_to(root).parts):
      continue
    # Python uses test_*.py here. vision_test.py is a production feature.
    if file.stem in {"tests", "conftest"} or file.stem.startswith("test_") or file.stem.endswith("_tests"):
      continue
    # Rust also uses *_test.rs modules. bin/vision_test.rs is an executable.
    if file.name.endswith("_test.rs") and file.parent != root / "bin":
      continue
    yield file


def audit():
  routes = sorted({item for file in source_files(FORK / "server", "*.py") for item in endpoints(file.read_text(encoding="utf-8"))})
  literals = set()
  segments = {}
  for file in source_files(SERVER, "*.rs"):
    strings = set(re.findall(r'"([^"\\\n]*)"', file.read_text()))
    literals.update(strings)
    if "http" in file.stem and "api" in strings:
      segments[file.relative_to(SERVER).as_posix()] = strings
  result = {"literal": [], "segments_to_check": {}, "no_match": [], "dynamic": []}
  # Inventory non-API registrations separately. Rust literals are not evidence of route handling.
  non_api = {"non_api_static": [], "non_api_dynamic": []}
  for method, path in routes:
    key = f"{method} {path}"
    if not path.startswith("/api/"):
      non_api["non_api_dynamic" if "{" in path else "non_api_static"].append(key)
    elif "{" in path:
      result["dynamic"].append(key)
    elif path in literals:
      result["literal"].append(key)
    else:
      # Some handlers decode each component. Report candidates, never infer support.
      parts = set(path[1:].split("/"))
      candidates = sorted(name for name, words in segments.items() if parts <= words)
      if candidates:
        result["segments_to_check"][key] = candidates
      else:
        result["no_match"].append(key)
  scripts = (FORK / "web/src/features/tools").glob("*.js")
  fields = {field for script in scripts for field in re.findall(r"\.(orin_\w+)", script.read_text())}
  shared = (CRATES / "ssikssik/src/lib.rs").read_text().split("#[cfg(test)]", 1)[0]
  shared += (SERVER / "egpu_library.rs").read_text().split("#[cfg(test)]", 1)[0]
  supplied = set(re.findall(r'value\["(orin_\w+)"\]\s*=', shared))
  result["model_fields"] = sorted(fields & supplied)
  result["model_fields_to_check"] = sorted(fields - supplied)
  result.update(non_api)
  if not result["literal"] or not fields:
    raise ValueError("missing route or frontend inputs")
  return result


if __name__ == "__main__":
  report = audit()
  print(json.dumps({"counts": {key: len(values) for key, values in report.items()}, **report}, indent=2))
