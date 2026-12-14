"""Run on the C4 for native parity. Desktop tests also cover the disabled path."""
import itertools
import unittest
from unittest.mock import patch

import numpy as np

from openpilot.common import big_model_catalog, model_policy as policy
from openpilot.selfdrive.modeld.native_outputs import _WIDTHS
from openpilot.selfdrive.modeld.parse_model_outputs import DTR6Parser, Parser


class TestPolicy(unittest.TestCase):
  def test_freeze_and_dynamic_catalog(self):
    choices = {'springbock': 1, 'dtr6': 2}
    for key in (*choices, '', 'dtr6\x00', 'dtr6\nspringbock', None, [], 'DTR6'):
      for boot in ('current', 'old', None):
        entry = {'selected': key, 'boot': boot}
        expected = key if boot == 'current' and isinstance(key, str) and key in choices else 'fallback'
        self.assertEqual(policy.pick(entry, choices, 'fallback', 'current'), expected)
    slot = {'sha256': 'new'}
    extra = {}
    self.assertIsNone(policy.jetlink_sha(slot, {}, lambda: extra))
    extra['new'] = ('test', 42, None)
    self.assertEqual(policy.jetlink_sha(slot, {}, lambda: extra), 'new')
    extra.clear()
    self.assertIsNone(policy.jetlink_sha(slot, {}, lambda: extra))

  def test_invalid_boot_skips_catalog(self):
    with patch.object(big_model_catalog, 'boot_id', return_value='current'), patch.object(big_model_catalog, 'catalog') as catalog:
      for value in ({}, {'selected': [], 'boot': 'current'}, {'selected': 'n16', 'boot': 'old'}):
        self.assertIsNone(big_model_catalog._frozen(value))
      catalog.assert_not_called()

  def test_drive_transitions(self):
    for previous, started, parked in itertools.product((None, False, True), (False, True), (False, True)):
      expected = 1
      if started and not parked:
        expected = 2 if previous is None else int(not previous)
      self.assertEqual(policy.drive_step(previous, started, parked), expected)
    for origin, boot in itertools.product(('', None, 'now', 'old', 'desktop'), ('now', 'desktop')):
      self.assertEqual(policy.new_boot(origin, boot), origin == 'old' and boot == 'now')

  def test_disabled_or_incomplete(self):
    with patch.object(policy, 'library', return_value=None):
      self.assertFalse(Parser().parse_native({}))
    self.assertFalse(Parser(ignore_missing=True).parse_native({}))
    self.assertFalse(Parser().parse_native({'lead': np.zeros((1, 103), 'f')}))

  def test_compare_frames(self):
    if policy.library() is None:
      self.skipTest('requires the checksum-verified C4 package')
    rng = np.random.default_rng(354)
    for cls, width in itertools.product((Parser, DTR6Parser), (102, 144)):
      parser = cls()
      with patch.object(policy, 'library', return_value=None):
        reference = cls()
      sizes = dict(_WIDTHS, lead=width, plan=990)
      if cls is DTR6Parser:
        sizes.update(plan=4955, desired_curvature=2)
      for i in range(12):
        data = {k: rng.normal(0, i, (1, v)).astype('f') for k, v in sizes.items()}
        if i == 1 and cls is DTR6Parser:
          data['plan'].reshape(5, -1)[:, -1] = [1, 0, 1, 1, -1]
        if i == 1 and width == 102:
          data['lead'].reshape(2, -1)[:, -3:] = 0
        copy = {k: x.copy() for k, x in data.items()}
        expected = reference.parse_outputs(dict(copy))
        got = parser.parse_outputs(dict(data))
        self.assertEqual(parser.native_frames, i + 1)
        for left, right in ((expected, got), (copy, data)):
          self.assertEqual(left.keys(), right.keys())
          for key, x in left.items():
            self.assertEqual(x.shape, right[key].shape, key)
            self.assertEqual(x.dtype, right[key].dtype, key)
            self.assertEqual(x.tobytes(), right[key].tobytes(), key)
        if not i:
          first = got['plan']
      self.assertFalse(first.any())
      for bad in (np.full((1, 55), np.nan, 'f'), np.ones((1, 55), 'd'), np.ones((1, 54), 'f')):
        data['meta'] = bad
        before = {k: x.tobytes() for k, x in data.items()}
        self.assertFalse(parser.parse_native(data))
        self.assertEqual(before, {k: x.tobytes() for k, x in data.items()})
