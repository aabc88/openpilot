"""Read the C4 panel counters without changing display power or brightness."""
import argparse
import json
from pathlib import Path
import re
import time


def sample(sysfs=Path("/sys")):
  backlight = sysfs / "class/backlight/panel0-backlight"
  row = {"uptime_s": time.monotonic()}
  for key in ("bl_power", "brightness", "actual_brightness", "max_brightness"):
    try:
      row[key] = int((backlight / key).read_text())
    except (OSError, ValueError):
      row[key] = None
  # Debugfs may need elevated permissions. Keep reporting the backlight even
  # when the frame counter is unavailable or the controller number changed.
  row["frames"] = {}
  try:
    for path in (sysfs / "kernel/debug/dri/0").glob("crtc*/status"):
      text = path.read_text()
      match = re.search(r"\btotal_framecount:\s*(\d+)", text)
      if match:
        row["frames"][path.parent.name] = int(match[1])
  except OSError:
    pass
  return row


def describe(row, previous=None):
  rates = {}
  if previous and (dt := row["uptime_s"] - previous["uptime_s"]) > 0:
    for key, count in row["frames"].items():
      before = previous["frames"].get(key)
      if before is not None and count >= before:
        rates[key] = round((count - before) / dt, 2)
  power = row["bl_power"]
  state = {0: "unblank", 4: "powerdown"}.get(power, "unknown")
  # On AGNOS 20.8 actual_brightness may remain zero while the panel updates.
  # A request is not a physical luminance measurement.
  inconsistent = power == 0 and (row["brightness"] or 0) > 0 and row["actual_brightness"] == 0
  return dict(row, power_state=state, frames_per_second=rates, zero_readback_with_request=inconsistent)


if __name__ == "__main__":
  parser = argparse.ArgumentParser(description=__doc__)
  parser.add_argument("--samples", type=int, default=2)
  args = parser.parse_args()
  if args.samples < 1:
    parser.error("--samples must be positive")
  last = None
  for index in range(args.samples):
    if index:
      time.sleep(1)
    current = sample()
    print(json.dumps(describe(current, last)), flush=True)
    last = current
