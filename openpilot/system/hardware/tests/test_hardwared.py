import gc
from types import SimpleNamespace

from openpilot.system.hardware import hardwared


def test_freeze_once_before_trace_and_workers(monkeypatch):
  # Never freeze the test runner's heap.
  events = []
  callbacks = gc.callbacks.copy()

  def freeze():
    assert gc.callbacks == callbacks
    events.append("freeze")

  def run(trace):
    assert trace._observe in gc.callbacks
    events.append("run")

  monkeypatch.setattr(hardwared, "gc", SimpleNamespace(freeze=freeze))
  monkeypatch.setattr(hardwared, "run_hardware", run)
  hardwared.main()
  assert events == ["freeze", "run"]
  assert gc.callbacks == callbacks
