"""콤마 4 팬 시험의 1초 단위 ABBA CSV를 오프라인에서 재집계한다."""
import argparse
import csv
import json
import math
import statistics
from pathlib import Path

RUNS = ("orig1", "rust2", "rust3", "orig4")
TOPICS = ("carControl", "controlsState", "carState", "modelV2", "uiDebug", "driverStateV2", "selfdriveState",
          "roadCameraState", "wideRoadCameraState", "driverCameraState")
FIELDS = ("second", "duration", "busy", "ticks", "used_MiB", "cpu_C", "gpu_C", "fan_request", "fan_RPM",
          "brightness", "panel_FPS", "ui_max_gap_ms", *TOPICS)


def summarize(rows):
  seconds = sum(r["duration"] for r in rows)
  return {
    "seconds": seconds,
    "cpu_pct": 100 * sum(r["busy"] for r in rows) / sum(r["ticks"] for r in rows),
    **{f"mean_{k}": statistics.mean(r[k] for r in rows) for k in ("used_MiB", "fan_RPM", "panel_FPS", "fan_request")},
    "min_fan_RPM": min(r["fan_RPM"] for r in rows),
    **{f"peak_{k}": max(r[k] for r in rows) for k in ("cpu_C", "gpu_C", "ui_max_gap_ms")},
    "ui_windows_over_100ms": sum(r["ui_max_gap_ms"] > 100 for r in rows),
    "messages_per_second": {k: sum(r[k] for r in rows) / seconds for k in TOPICS},
    "empty_windows": {k: sum(r[k] == 0 for r in rows) for k in TOPICS},
  }


def compare(stream, samples=120):
  reader = csv.DictReader(stream)
  names = reader.fieldnames or []
  if samples < 1 or len(set(names)) != len(names) or not {"run", *FIELDS}.issubset(names):
    raise ValueError("표본 수 또는 CSV 열 오류")
  runs = {k: [] for k in RUNS}
  brightness = None
  for i, record in enumerate(reader):
    if i >= samples * len(RUNS) or record["run"] != RUNS[i // samples] or None in record or None in record.values():
      raise ValueError(f"{reader.line_num}행 시험 순서 또는 열 개수 오류")
    row = {k: float(record[k]) for k in FIELDS}
    if brightness is None:
      brightness = row["brightness"]
    if (not all(math.isfinite(v) for v in row.values()) or row["second"] != i % samples + 1
        or row["duration"] <= 0 or row["ticks"] <= 0 or row["busy"] > row["ticks"]
        or row["brightness"] != brightness or not 0 < brightness <= 255 or row["fan_request"] > 100
        or any(row[k] < 0 for k in FIELDS if k not in ("cpu_C", "gpu_C"))
        or any(not row[k].is_integer() for k in ("busy", "ticks", *TOPICS))):
      raise ValueError(f"{reader.line_num}행 측정값 또는 밝기 오류")
    runs[record["run"]].append(row)
  if len(runs["orig4"]) != samples:
    raise ValueError("시험 구간 누락")
  return {"brightness": brightness, **{k: summarize(v) for k, v in runs.items()},
          "orig": summarize(runs["orig1"] + runs["orig4"]), "rust": summarize(runs["rust2"] + runs["rust3"])}


if __name__ == "__main__":
  parser = argparse.ArgumentParser(description=__doc__)
  parser.add_argument("csv", type=Path)
  args = parser.parse_args()
  try:
    with args.csv.open(encoding="utf-8-sig", newline="") as stream:
      print(json.dumps(compare(stream), indent=2, allow_nan=False))
  except (OSError, csv.Error, ValueError) as exc:
    parser.error(str(exc))
