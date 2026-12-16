import sys
from types import ModuleType, SimpleNamespace

from jetlink.comma.lending import Lender
from jetlink.openpilot import testing, warp


def test_init_device_skips_missing_parallel_without_error(monkeypatch):
  errors = []
  log = SimpleNamespace(exception=lambda msg, *a: errors.append(msg))
  modules = testing.fake_tinygrad()
  modules['tinygrad.helpers'] = ModuleType('tinygrad.helpers')
  for name, mod in modules.items():
    monkeypatch.setitem(sys.modules, name, mod)
  warp.init_device(log)
  assert errors == []


def test_init_device_disables_parallel_when_present(monkeypatch):
  errors = []
  log = SimpleNamespace(exception=lambda msg, *a: errors.append(msg))
  modules = testing.fake_tinygrad()
  for name, mod in modules.items():
    monkeypatch.setitem(sys.modules, name, mod)
  warp.init_device(log)
  assert errors == []
  assert modules['tinygrad.helpers'].PARALLEL.value == 0


def test_lender_handle_ignores_borrower_broken_pipe_on_reply():
  calls = []
  lender = Lender.__new__(Lender)
  lender._stop = SimpleNamespace(is_set=lambda: False)

  def answer(conn, msg):
    calls.append(msg)
    raise BrokenPipeError(32, 'Broken pipe')

  lender._answer = answer

  class FakeConn:
    def __init__(self):
      self.sent = False

    def settimeout(self, _):
      pass

    def recv(self, _):
      if not self.sent:
        self.sent = True
        return b'{"op":"borrow","name":"modeld"}\n'
      return b''

  lender._handle(FakeConn())
  assert calls == [{'op': 'borrow', 'name': 'modeld'}]
