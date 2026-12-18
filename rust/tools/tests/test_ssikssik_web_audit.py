import json
import subprocess
import sys

import pytest

from rust.tools import ssikssik_web_audit as web


def test_cli_reports_non_api_registrations_separately():
  output = subprocess.check_output([sys.executable, web.__file__], text=True)
  report = json.loads(output)
  counts = report.pop("counts")
  assert counts == {key: len(values) for key, values in report.items()}
  assert {"GET /phone/media", "POST /phone/media", "GET /phone/media/diagnostics", "GET /health",
          "GET /ws/viz", "GET /ws/viz_can", "GET /xiaoge", "GET /xiaoge/"} <= set(report["non_api_static"])
  assert "GET /ws/raw/{service}" in report["non_api_dynamic"]
  for key in ("non_api_static", "non_api_dynamic"):
    assert report[key] == sorted(set(report[key]))
    for route in report[key]:
      assert not route.split(" ", 1)[1].startswith("/api/")
      assert ("{" in route) == (key == "non_api_dynamic")
  for key in ("literal", "segments_to_check", "no_match", "dynamic"):
    assert all(route.split(" ", 1)[1].startswith("/api/") for route in report[key])


@pytest.fixture
def sources(tmp_path, monkeypatch):
  fork = tmp_path / "fork"
  server = fork / "server"
  tools = fork / "web/src/features/tools"
  crates = tmp_path / "crates"
  rust = crates / "ssikssik-server/src"
  for directory in (server / "tests", tools, rust, crates / "ssikssik/src"):
    directory.mkdir(parents=True)
  monkeypatch.setattr(web, "FORK", fork)
  monkeypatch.setattr(web, "CRATES", crates)
  monkeypatch.setattr(web, "SERVER", rust)
  (tools / "model.js").write_text("model.orin_available; model.orin_unknown;")
  (crates / "ssikssik/src/lib.rs").write_text('value["orin_available"] = true;')
  (rust / "egpu_library.rs").write_text("")
  (rust / "http.rs").write_text('let paths = ["/api/status", "api", "tools", "log", "/outside"];')
  (rust / "http_tests.rs").write_text('let path = "/api/missing";')
  (server / "vision_test.py").write_text("""
app.router.add_get("/api/status", handler)
app.router.add_post("/api/tools/log", handler)
app.router.add_delete("/api/missing", handler)
app.router.add_patch("/api/item/{id}", handler)
""")
  return server


def test_non_api_addition_and_removal_leave_api_and_model_fields_intact(sources):
  original = web.audit()
  assert original == {
    "literal": ["GET /api/status"],
    "segments_to_check": {"POST /api/tools/log": ["http.rs"]},
    "no_match": ["DELETE /api/missing"],
    "dynamic": ["PATCH /api/item/{id}"],
    "model_fields": ["orin_available"],
    "model_fields_to_check": ["orin_unknown"],
    "non_api_static": [],
    "non_api_dynamic": [],
  }
  extra = sources / "extra.py"
  extra.write_text('r.add_get("/outside", f)\nr.add_put("/outside/{name}", f)\n')
  assert web.audit() == {**original, "non_api_static": ["GET /outside"], "non_api_dynamic": ["PUT /outside/{name}"]}
  extra.write_text('r.add_put("/outside/{name}", f)\n')
  assert web.audit() == {**original, "non_api_dynamic": ["PUT /outside/{name}"]}
  extra.unlink()
  assert web.audit() == original


def test_literal_paths_preserve_methods_and_slashes_but_skip_tests_and_non_literals(sources):
  for path in ("tests/routes.py", "test_extra.py", "conftest.py"):
    (sources / path).write_text('r.add_get("/fixture", f)\n')
  (sources / "a.py").write_text('r.add_get("/same", f)\n')
  (sources / "b.py").write_text("""
r.add_get("/same", f)
r.add_get("/same/", f)
r.add_post("/same", f)
r.add_get("/", f)
r.add_get("/apiary", f)
r.add_delete("/items/{id}/", f)
r.add_patch("/items/{id}", f)
r.add_get("relative", f)
r.add_get(f"/computed/{name}", f)
r.add_get(variable, f)
r.add_get()
r.get("/client", f)
""")
  report = web.audit()
  assert report["non_api_static"] == ["GET /", "GET /apiary", "GET /same", "GET /same/", "POST /same"]
  assert report["non_api_dynamic"] == ["DELETE /items/{id}/", "PATCH /items/{id}"]


def test_rust_test_modules_do_not_supply_route_literals(sources):
  (web.SERVER / "transport_test.rs").write_text('let fixture = "/api/missing";')
  (web.SERVER / "bin").mkdir()
  (web.SERVER / "bin/vision_test.rs").write_text('let endpoint = "/api/vision_test/status";')
  (sources / "routes.py").write_text('r.add_get("/api/vision_test/status", handler)')
  report = web.audit()
  assert report["no_match"] == ["DELETE /api/missing"]
  assert "GET /api/vision_test/status" in report["literal"]
