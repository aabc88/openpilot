import json
import unittest

from rust.tools.ssikssik_compare import compare


class TestReplayComparison(unittest.TestCase):
  stationary = "90 0 0 0 0 0 0"
  active = "100 1 2 3 4 5 1"

  @staticmethod
  def record(t=100, state=1, direction=2, desire=3, lamp=4, hold=5):
    return json.dumps(dict(t=t, lcs=state, dir=direction, desire=desire, signal=lamp, hold=hold))

  def test_count_changed_frame_once(self):
    rows = [self.record(90, 0, 0, 0, 0, 0), self.record(direction=0, lamp=1)]
    counts = compare([self.stationary, self.active], rows)
    self.assertEqual((counts["total"], counts["active"], counts["different"], counts["different_active"]), (2, 1, 1, 1))
    self.assertEqual((counts["dir"], counts["signal"], counts["lcs"]), (1, 1, 0))

  def test_identical(self):
    self.assertEqual(compare([self.active], [self.record()])["different"], 0)

  def test_missing_or_unaligned_data(self):
    for baseline, candidate in (([], []), ([self.active], []), ([], [self.record()]), ([self.active], [self.record(t=99)])):
      with self.assertRaises(ValueError):
        compare(baseline, candidate)
