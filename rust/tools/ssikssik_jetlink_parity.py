"""Differential replay against the Python owner and model. No hardware or credentials."""
import json
import subprocess
from pathlib import Path
import sys
from contextlib import ExitStack
from threading import Event, Lock
from types import SimpleNamespace
from unittest.mock import Mock, patch

import numpy as np

from jetlink import protocol
from jetlink.client import JetlinkClient
from jetlink.comma import gadget, port
from jetlink.openpilot.joining import JoiningModelState, DROP_LIMIT
from jetlink.openpilot.model_state import JetlinkModelState
from jetlink.spec import ModelSpec, N16_SHAS
from jetlink.transport.base import LinkTimeout
from openpilot.selfdrive.modeld.parse_model_outputs import Parser
from openpilot.jetlink_models import MODELS, BEHAVIOR, ETCW, N16_T6W5_SHA


def camera():
  state = JoiningModelState.__new__(JoiningModelState)
  state._small = state._active = Mock()
  state._lock, state._paused = Lock(), Event()
  state._handovers, state._small_frames, state._join_wait = 0, 20, 0
  state._log, state._build = Mock(), Mock()
  pattern = [0., .0025, .00250001, None, -.01] + [0.] * 9 + [.004] + [.0025] * 12
  for i, value in enumerate(pattern * 20):
    state._active = state._small
    state._joined = (Mock(), Mock())
    state.in_control = i % 4 == 3
    state.frame_drop_ratio = float('nan') if value is None else value
    state._maybe_swap()
    yield ['gate', value, state.in_control, False], [state._active is not state._small, False]
  for value in [.0075, .00750001, .03]:
    yield ['gate', value, True, True], [False, value > DROP_LIMIT]


def cables():
  # Python clears stale holds on owner startup. Compare only changes during the plug.
  for scenario in ['late', 'egpu', 'stalled', 'configured', 'suspended', 'default', 'addressed', 'unbound']:
    yield ['new'], None
    with ExitStack() as stack:
      actions = []
      def root(cmd):
        actions.append(cmd)
        return True
      def replace(obj, name, value):
        return stack.enter_context(patch.object(obj, name, value))
      replace(port, 'run_script', root)
      replace(port, 'run_udc', root)
      replace(port, 'chestnut_attached', lambda ids: scenario == 'egpu')
      replace(port, '_usb_present', lambda ids: now >= 40)
      replace(gadget, 'cc_orientation', lambda: 1)
      replace(gadget, 'read', lambda path: 'peripheral' if path == port.UDC_MODE and role == 'sink' else '')
      replace(gadget, 'udc_state', lambda: state)
      replace(port, 'power_role', lambda: role)
      replace(port, 'data_role', lambda: 'ufp' if role == 'sink' else 'dfp')
      replace(port, 'time', SimpleNamespace(monotonic=lambda: now))
      replace(gadget, 'log', Mock())
      owner = port.Port(set())
      timeline = [(0, 'source'), (3, 'source')]
      if scenario == 'late':
        timeline += [(4, 'none'), (9, 'none')] + [(t, 'source') for t in (10, 39, 40, 42, 46, 48)]
        timeline += [(49, 'none'), (54, 'none'), (55, 'source'), (90, 'source')]
      else:
        timeline += [(t, 'sink') for t in (5, 15, 20, 25, 30, 40, 42, 55)]
      for now, role in timeline:
        actions.clear()
        parked = now != 20 and not (scenario == 'late' and now in (40, 42, 46))
        state = 'not attached'
        if now >= 15 and scenario in ('suspended', 'default', 'addressed', 'unbound'):
          state = None if scenario == 'unbound' else scenario
        configured = now == 15 and scenario == 'configured'
        if configured:
          state = 'configured'
        owner.update(configured=configured)
        if not configured:
          owner.recover_jetson(lambda: parked)
        if now == 0 and actions == ['off']:
          actions.clear()
        names = {'off': 'release', 'stop': 'restart', 'hold': 'retry' if now >= 40 else 'hold'}
        expected = [names[cmd] for cmd in actions if cmd != 'start']
        if 'stop' in actions:
          assert actions[-2:] == ['stop', 'start']
        yield ['port', now, role, parked, configured, scenario == 'egpu', now >= 40, state == 'not attached'], expected


def directions():
  from openpilot.selfdrive.navigation.helpers import NavigationInputTracker
  tracker = NavigationInputTracker()
  route = 0
  last = None
  now = 1.
  def step(primary, distance, speed, mapped, extra=(), age=0., dt=.125):
    nonlocal now, last
    now += dt
    if last != route:
      tracker.reset()
      last = route
    entries = [[*primary, distance], *extra] if primary else []
    steps = [SimpleNamespace(type=t, modifier=m, distance=d) for t, m, d in entries]
    expected = tracker.update(steps, max(0., speed) * age, now, speed, nav_map_valid=mapped)
    return ['nav', route, now, speed, age, mapped, entries], expected

  for primary in [('turn', 'right'), ('turn', 'sharp right'), ('turn', 'left'), ('turn', 'sharp left'), ('fork', 'left')]:
    for mapped in (False, True):
      for speed in [0., .49, .5, 5., 60 / 3.6, 17.]:
        route += 1
        for distance in [0., 62., 60., 2., 1.] + [0.] * 53:
          yield step(primary, distance, speed, mapped)
        route += 1
        yield step(primary, 0., speed, mapped)
        yield step(primary, 1., speed, mapped, age=.5)
        yield step(primary, 0., speed, mapped, [('turn', 'right', 0.), ('fork', 'left', 47.)])
        yield step(primary, 0., speed, mapped, dt=2.)
  for distance in [0., .01, 1., 2., 60., 61., 3000., 3000.125, 3001., -1.]:
    for primary in [None, ('depart', ''), ('turn', 'left'), ('merge', ''), ('off ramp', 'right')]:
      yield step(primary, distance, 1., True, [('turn', 'right', 0.), ('fork', 'left', 38.25)], age=.125)
  for i in range(65):
    yield step(('turn', 'right'), 1. if i == 0 else 0., 0., False, dt=1.)


def frames():
  rng = np.random.default_rng(386)
  spec = json.loads((Path(__file__).resolve().parents[1] / "crates/jetlink/data/n16.json").read_text())
  parser = Parser()
  parser._native = None  # Always use the independent Python reference.
  for sha in sorted(N16_SHAS):
    yield ['model', sha], sha
    tx = Mock(datagrams=False)
    tx.recv.side_effect = LinkTimeout('no pending replies')
    client = JetlinkClient(tx, want_hidden=False)
    client.n16 = True
    client.spec = ModelSpec(sha, MODELS[sha][1], 4, {'new_img': (2, 6, 2, 2), 'desire': (8,), 'traffic_convention': (1, 2),
                            'action_t': (1, 2), 'navigation': (1, 47), 'nav_map': (1, 1, 256, 256)}, {'outputs': (1, 18580)}, {}, None)
    image = bytes(48)
    model = JetlinkModelState(client, client.spec, Mock(output=image), face=Mock(desire_len=8), log=Mock(), event=Mock())
    bufs = dict.fromkeys(('img', 'big_img'), SimpleNamespace(data=image))
    for i in range(120):
      value = [9, 9, None, None, 9, 0, 0, 7, 7, None][i % 10]
      inputs = dict(desire_pulse=np.eye(8, dtype=np.float32)[(i // 3) % 8], traffic_convention=[i % 2, 1 - i % 2],
                    action_t=[.25, .5], navigation=rng.normal(size=47).astype(np.float32))
      if value is not None:
        inputs['nav_map'] = bytes([value]) * 65536
      reset = i % 17 == 0
      model._need_reset = reset
      model.prepare(bufs, dict.fromkeys(bufs), inputs)
      model.send()
      parts = tx.send.call_args.args[2]
      flags = protocol.unpack_infer_req(parts[0])[1]
      packed = np.frombuffer(parts[2], dtype=np.float32)
      yield ['frame', np.eye(8)[(i // 3) % 8].tolist(), inputs['traffic_convention'], inputs['action_t'],
             inputs['navigation'].tolist(), value, reset], [flags & 48, packed.tolist()]
      client._in_flight.clear()
    for seed in range(32):
      size = 18597 if sha == N16_T6W5_SHA else 18580
      raw = (((np.arange(size) * 37 + seed * 101) % 509).astype(np.float32) - 254) / 128
      fields = {key: raw[None, slice(*span)].copy() for key, span in spec['output_slices'].items()}
      out = parser.parse_outputs(fields)
      heads = [out[key + suffix].ravel() for key in ('plan', 'pose', 'wide_from_device_euler', 'road_transform',
               'lane_lines', 'road_edges', 'lead') for suffix in ('', '_stds')]
      heads += [out[key].ravel() for key in ('lane_lines_prob', 'lead_prob', 'meta', 'desire_state', 'desire_pred')]
      yield ['output', seed], np.concatenate([*heads, out['action'][0, :2]])


def compare(command):
  catalog = [[sha, name, size, sha not in (BEHAVIOR, ETCW, N16_T6W5_SHA)] for sha, (name, size, *_) in MODELS.items()]
  cases = [(['catalog'], catalog), *camera(), *cables(), *directions(), *frames()]
  payload = ''.join(json.dumps(data, allow_nan=False) + '\n' for data, _ in cases)
  result = subprocess.run(command, input=payload, stdout=subprocess.PIPE, text=True, timeout=60, check=True)
  counts = {}
  max_error = 0.
  for (data, expected), line in zip(cases, result.stdout.splitlines(), strict=True):
    got = json.loads(line)
    if data[0] == 'frame':
      np.testing.assert_array_equal(np.float32(got[1]), np.float32(expected[1]))
      got, expected = got[0], expected[0]
    if data[0] == 'nav':
      np.testing.assert_array_equal(np.float32(got), expected, err_msg=repr(data))
    elif data[0] == 'output':
      np.testing.assert_allclose(got, expected, atol=1e-6, rtol=2e-6, equal_nan=False)
      max_error = max(max_error, float(np.max(np.abs(np.subtract(got, expected)))))
    elif got != expected:
      raise AssertionError((data, got, expected))
    counts[data[0]] = counts.get(data[0], 0) + 1
  print(len(MODELS), counts, max_error)


if __name__ == '__main__':
  compare(sys.argv[1:])
