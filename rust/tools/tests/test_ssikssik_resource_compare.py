import csv
from io import StringIO
import unittest  # noqa: TID251

from ssikssik_resource_compare import FIELDS, RUNS, compare


class ResourceCompareTest(unittest.TestCase):
  def setUp(self):
    self.rows = [dict(dict.fromkeys(FIELDS, 1), run=run, second=i, brightness=110, ticks=10)
                 for run in RUNS for i in (1, 2)]

  def report(self):
    stream = StringIO()
    writer = csv.DictWriter(stream, fieldnames=("run", *FIELDS))
    writer.writeheader()
    writer.writerows(self.rows)
    stream.seek(0)
    return compare(stream, samples=2)

  def test_weighted_cpu_and_counts(self):
    self.rows[-1].update(ticks=70, duration=1.01, modelV2=0, ui_max_gap_ms=101, fan_RPM=0)
    result = self.report()
    self.assertEqual(result["orig"]["cpu_pct"], 4)
    self.assertEqual(result["rust"]["cpu_pct"], 10)
    self.assertAlmostEqual(result["orig"]["messages_per_second"]["modelV2"], 3 / 4.01)
    self.assertEqual(result["orig"]["empty_windows"]["modelV2"], 1)
    self.assertEqual(result["orig"]["ui_windows_over_100ms"], 1)
    self.assertEqual(result["orig"]["min_fan_RPM"], 0)

  def test_incomplete_or_extra_run(self):
    self.rows.append(self.rows[-1])
    with self.assertRaises(ValueError):
      self.report()
    del self.rows[-2:]
    with self.assertRaises(ValueError):
      self.report()

  def test_invalid_sample(self):
    for field, value in (("run", "rust3"), ("second", 2), ("busy", 11), ("ticks", 0), ("brightness", 90),
                         ("duration", 0), ("modelV2", -1), ("carState", 1.5), ("gpu_C", "nan"), ("cpu_C", "inf")):
      with self.subTest(field=field), self.assertRaises(ValueError):
        self.setUp()
        self.rows[0][field] = value
        self.report()

  def test_missing_or_duplicate_fields(self):
    for header in ("run,second", "run," + ",".join(FIELDS) + ",ticks"):
      with self.assertRaisesRegex(ValueError, "CSV"):
        compare(StringIO(header))
