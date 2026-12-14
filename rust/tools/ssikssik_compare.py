"""Compare a contiguous Python DesireHelper trace with Rust desire_replay JSONL."""
import argparse
import json
import sys
from collections import Counter
from itertools import zip_longest
from pathlib import Path

FIELDS = ("lcs", "dir", "desire", "signal", "hold")


def compare(reference, replay):
  totals = Counter(total=0, active=0, different=0, different_active=0, **dict.fromkeys(FIELDS, 0))
  for i, (baseline, candidate) in enumerate(zip_longest(reference, replay), 1):
    if baseline is None or candidate is None:
      raise ValueError(f"frame {i}: trace lengths differ")
    timestamp, state, direction, desire, signal, hold, active = map(int, baseline.split())
    row = json.loads(candidate)
    if row["t"] != timestamp or active not in (0, 1):
      raise ValueError(f"frame {i}: unaligned time or invalid latActive")
    totals["total"] += 1
    totals["active"] += active
    mismatch = False
    for key, expected in zip(FIELDS, (state, direction, desire, signal, hold), strict=True):
      if row[key] != expected:
        totals[key] += 1
        mismatch = True
    if mismatch:
      totals["different"] += 1
      totals["different_active"] += active
  if not totals["total"]:
    raise ValueError("empty trace")
  return totals


def main():
  parser = argparse.ArgumentParser(description=__doc__)
  parser.add_argument("python_trace", type=Path, help="t_ns lcs dir desire signal hold latActive, one row per model frame")
  args = parser.parse_args()
  with args.python_trace.open() as reference:
    totals = compare(reference, sys.stdin)
  print(json.dumps(totals, sort_keys=True))
  return int(totals["different"] > 0)


if __name__ == "__main__":
  sys.exit(main())
