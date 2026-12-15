"""Replay one contiguous drive through Python radard and check the Rust trace.

ssikssik_leads --trace 3 2 RLOG... | python -m rust.tools.ssikssik_radar_compare 3 2 RLOG...

The recorded radarState only fixes the model and car timestamps. Both replays
independently choose the last liveTracks and livePose at the later anchor.
Use --publication on both sides to test the publication-time cutoff, or
--audit-window on Python alone to compare the two independent histories.
Recorded differences are counted separately and never tune the alignment.
"""
import argparse
import bisect
import json
import math
import os
import sys
from collections import Counter
from itertools import zip_longest
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch  # noqa: TID251 - standalone offline Params isolation, no test runner

INPUTS = ("modelV2", "carState", "liveTracks", "livePose")
LEADS = ("leadOne", "leadTwo", "leadLeft", "leadRight", "leadCutInRisk")
MAX_BYTES = 512 * 1024 * 1024


class Sample(dict):
  def all_checks(self):
    # No IPC frequency checks offline. Both replays use the original output
    # validity bit for scoring and still step through invalid frames.
    return True


def signatures(radar):
  return [(v.status, v.radar, v.radarTrackId, v.dRel, v.vRel) for v in (getattr(radar, key) for key in LEADS)]


def select_auxiliary(ordered, cutoff):
  times = {}
  for name in INPUTS[2:]:
    stamps = ordered[name]
    i = bisect.bisect_right(stamps, cutoff)
    times[name] = stamps[i - 1] if i else None
  return times


def step(detector, history, anchors):
  sample = Sample({k: getattr(history[k][t], k) for k, t in anchors.items()})
  sample.logMonoTime = anchors
  detector.update(sample, sample["liveTracks"])
  return signatures(detector.radar_state)


def record_window(counts, valid, changed_inputs, early, late, recorded):
  if not valid:
    counts["invalid"] += 1
    return
  counts["frames"] += 1
  before = any(differences(early, recorded))
  after = any(differences(late, recorded))
  counts["early_different"] += before
  counts["late_different"] += after
  counts["resolved"] += before and not after
  counts["introduced"] += after and not before
  counts["both_different"] += before and after
  if not changed_inputs:
    counts["history_only"] += any(differences(early, late))
    counts["early_different_without_intervening"] += before


def auxiliary_window(ordered, cutoff, stamp):
  if cutoff > stamp:
    raise ValueError("radarState input anchor is later than publication")
  return select_auxiliary(ordered, cutoff), select_auxiliary(ordered, stamp)


def reference(paths, mode, corner, window=None, publication=False):
  import zstandard
  from openpilot.cereal import log
  os.environ["CARROT_NATIVE_CPU"] = "0"
  from openpilot.selfdrive.ssikssik.radar import radard_dpath

  settings = {"EnableRadarTracks": mode, "EnableCornerRadar": corner, "RadarCutInLoadShed": 0}
  detector = None
  history = {name: {} for name in INPUTS}
  for path in paths:
    with path.open("rb") as compressed, zstandard.ZstdDecompressor().stream_reader(compressed) as stream:
      data = stream.read(MAX_BYTES + 1)
    if len(data) > MAX_BYTES:
      raise ValueError("oversize segment")
    recorded = {}
    for event in log.Event.read_multiple_bytes(data):
      service = event.which()
      if service == "carParams" and detector is None:
        with patch.object(radard_dpath, "Params", return_value=SimpleNamespace(get_int=settings.__getitem__)):
          detector = radard_dpath.DPathRadarD(event.carParams)
          if window is not None:
            late_detector = radard_dpath.DPathRadarD(event.carParams)
      if service in history:
        history[service][event.logMonoTime] = event
      elif service == "radarState":
        recorded[event.logMonoTime] = event
    if detector is None:
      raise ValueError("first segment needs carParams")
    ordered = {name: sorted(samples) for name, samples in history.items()}
    for stamp, event in sorted(recorded.items()):
      expected = event.radarState
      times = [expected.mdMonoTime, expected.carStateMonoTime]
      cutoff = max(times)
      early, late = auxiliary_window(ordered, cutoff, stamp)
      anchors = dict(zip(INPUTS[:2], times, strict=True)) | early
      if not all(t in history[k] for k, t in anchors.items()):
        if window is not None:
          window["missing"] += 1
        continue
      if publication:
        anchors.update(late)
      baseline = step(detector, history, anchors)
      original = signatures(expected)
      if window is not None:
        # Independent state, including invalid rows. Never select the best
        # answer per frame or feed the publication-time view into live code.
        alternate = step(late_detector, history, anchors | late)
        record_window(window, event.valid, early != late, baseline, alternate, original)
      yield [stamp, *anchors.values()], event.valid, baseline, original, early != late
    for name, samples in history.items():
      limit = max(samples, default=0) - 1_000_000_000
      history[name] = {t: e for t, e in samples.items() if t >= limit}


def differences(a, b):
  if len(a) != len(LEADS) or len(b) != len(LEADS):
    raise ValueError("incomplete lead selection")
  for key, left, right in zip(LEADS, a, b, strict=True):
    if len(left) != 5 or len(right) != 5:
      raise ValueError("incomplete lead")
    if left[0] != right[0]:
      yield key + ".presence"
    elif left[0]:
      if tuple(left[1:3]) != tuple(right[1:3]):
        yield key + ".identity"
      for i, field in [(3, ".distance"), (4, ".speed")]:
        if not math.isclose(left[i], right[i], rel_tol=0., abs_tol=0.001):
          yield key + field


def compare(rows, lines):
  counts = Counter(frames=0, invalid=0, different=0, recorded_different=0, intervening=0)
  direct, historical = Counter(), Counter()
  for index, (reference_row, line) in enumerate(zip_longest(rows, lines), 1):
    if reference_row is None or line is None:
      raise ValueError(f"frame {index}: trace lengths differ")
    times, valid, python, recorded, intervening = reference_row
    stamps, flag, rust = json.loads(line)
    if times != stamps or flag is not valid:
      raise ValueError(f"frame {index}: input timestamps or validity differ")
    if not valid:
      counts["invalid"] += 1
      continue
    counts["frames"] += 1
    counts["intervening"] += intervening
    for target, baseline, label in [(direct, python, "different"), (historical, recorded, "recorded_different")]:
      changes = list(differences(baseline, rust))
      if changes:
        counts[label] += 1
        counts[label + "_intervening"] += intervening
        counts.setdefault("first_" + label, counts["frames"])
        target.update(changes)
  if not counts["frames"]:
    raise ValueError("empty or invalid trace")
  return dict(counts, same_input=direct, vs_recorded=historical)


def main():
  parser = argparse.ArgumentParser(description=__doc__)
  parser.add_argument("mode", type=int)
  parser.add_argument("corner", type=int)
  parser.add_argument("segments", nargs="+", type=Path)
  options = parser.add_mutually_exclusive_group()
  options.add_argument("--publication", action="store_true", help="match a Rust --trace --publication replay")
  options.add_argument("--audit-window", action="store_true",
                       help="compare two fixed Python input cutoffs without a Rust trace, for timing sensitivity only")
  args = parser.parse_args()
  if args.audit_window:
    window = Counter()
    for _ in reference(args.segments, args.mode, args.corner, window):
      pass
    if not window["frames"]:
      raise ValueError("empty or invalid replay")
    print(json.dumps(window, sort_keys=True))
    return 0
  result = compare(reference(args.segments, args.mode, args.corner, publication=args.publication), sys.stdin)
  print(json.dumps(result, sort_keys=True))
  return int(result["different"] != 0)


if __name__ == "__main__":
  sys.exit(main())
