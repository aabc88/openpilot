"""Compare EV4 display lead calculations and inventory historical CAN omissions.

python -m rust.tools.ssikssik_ev4_inputs PATH_TO_ssikssik_ev4_inputs RLOG...
Pass one contiguous drive in order. The executable is the openpilot-card
example built with --features native. Only trusted local inputs are supported.
A shared publication clock tests the two calculations independently of card's
unrecorded receive times. A match is not evidence of CAN or hardware parity.
"""
import argparse
import json
import math
import subprocess
import sys
from collections import Counter
from pathlib import Path
from types import SimpleNamespace

MAX_BYTES = 256 << 20
SETTINGS = {"CanfdBlinkerKick", "CanfdBlinkerKickMode", "CanfdBlinkerKickModelMode", "IsOnroad", "CanfdBlinkerControl"}
LEAD = ("ACC_ObjDist", "ACC_ObjLatPos", "ACC_ObjRelSpd", "HUD_LEAD_INFO")
FRONT = ("FF_DETECT", "FF_DISTANCE", "FF_LATERAL")
INDICATOR = {(0, 0x165), (0, 0x16A), (0, 0x7B1), (1, 0x7B1)}
DIAGNOSTIC = {(0, 0x7C4), (2, 0x730)}


def decompress(path):
  try:
    import zstandard
  except ImportError:
    with subprocess.Popen(["zstd", "-dc", "--", str(path)], stdout=subprocess.PIPE) as decoder:
      data = decoder.stdout.read(MAX_BYTES + 1)
      if len(data) > MAX_BYTES:
        decoder.kill()
      elif decoder.wait():
        raise ValueError("invalid compressed segment") from None
  else:
    with path.open("rb") as source, zstandard.ZstdDecompressor().stream_reader(source) as stream:
      data = stream.read(MAX_BYTES + 1)
  if len(data) > MAX_BYTES:
    raise ValueError("oversize segment")
  return data


def camera_front(payload):
  # CCNC_0x162 in hyundai_canfd.dbc, little-endian bits 64:5, 69:11, 80:7.
  if len(payload) != 32:
    raise ValueError("unexpected CCNC payload length")
  word = int.from_bytes(payload[8:11], "little")
  return {"FF_DETECT": word & 31, "FF_DISTANCE": ((word >> 5) & 2047) * .1, "FF_LATERAL": ((word >> 16) & 127) * .1}


def compare_tick(reply, stamp, expected, peaks):
  actual_stamp, lateral, fields = json.loads(reply)
  if actual_stamp != stamp:
    raise ValueError("unmatched carOutput")
  names = ("filtered_lateral", *LEAD, *FRONT) if len(expected) == 8 else ("filtered_lateral", *LEAD)
  if len(expected) != len(names) or len(fields) + 1 != len(names):
    raise ValueError("unexpected lead field count")
  for i, name in enumerate(names):
    a, b = lateral if i == 0 else fields[i-1], expected[i]
    if not math.isclose(a, b, rel_tol=1e-13, abs_tol=1e-12) or not math.isfinite(a):
      raise ValueError(f"{name} mismatch at {stamp}: Rust {a}, Python {b}")
    peaks[name] = max(peaks.get(name, 0.), abs(a - b))


def service(data):
  # Classify only complete, recorded services. Never construct or replay a request.
  if len(data) == 8 and not any(data[5:]):
    if data[0] == 4 and data[1] == 0x14 and all(value == 255 for value in data[2:5]):
      return "clear"
    if data[0] == 2 and data[1] == 0x10 and not any(data[3:5]):
      return {3: "extended", 1: "default"}.get(data[2], "other")
  return "other"


class Parked:
  """Recognize only the two-ECU schedule in CarController._ev4_park_dtc_clear_msgs."""
  def __init__(self):
    self.pending = []
    self.batches = 0
    self.complete = 0

  def observe(self, tick, requests, parked):
    if not parked or (self.pending and tick - self.pending[0][0] > 16):
      self.pending.clear()
    if not requests:
      return
    self.batches += 1
    if not parked or len(requests) != 2 or {key for key, _ in requests} != DIAGNOSTIC or requests[0][1] != requests[1][1]:
      self.pending.clear()
      return
    self.pending.append((tick, requests[0][1]))
    self.pending = self.pending[-4:]
    # Python steps 5, 11, 16 and 21 relative to the start of parking.
    if [(t - self.pending[0][0], kind) for t, kind in self.pending] == [(0, "clear"), (6, "extended"), (11, "clear"), (16, "default")]:
      self.complete += 1
      self.pending.clear()


def scan(paths, proc):
  from openpilot.cereal import log
  # No Params reads. The original pure algorithm only needs this module at import.
  stub = SimpleNamespace(Params=None)
  sys.modules.setdefault("openpilot.common.params", stub)
  try:
    from opendbc.car.hyundai.hyundaicanfd import DisplayLeadLateralFilter, _apply_ccnc_lead, _apply_scc_lead, _convert_ccnc_front_box_to_car
  finally:
    if sys.modules.get("openpilot.common.params") is stub:
      del sys.modules["openpilot.common.params"]

  def send(key, value):
    proc.stdin.write(json.dumps({key: value}, allow_nan=False, separators=(",", ":")) + "\n")

  def receive():
    proc.stdin.flush()
    line = proc.stdout.readline()
    if not line:
      raise ValueError("Rust input comparator stopped early")
    return line

  flt = DisplayLeadLateralFilter()
  radar = model = stock = enabled = None
  parked_since = inactive_since = None
  counts, frames, profiles, settings = Counter(), Counter(), Counter(), Counter()
  peaks = {}
  apply_stamps = set()
  dtc = Parked()
  for path in paths:
    data = decompress(path)
    events = []
    for e in log.Event.read_multiple_bytes(data):
      name = e.which()
      if name == "initData":
        params = {v.key: v.value.decode("ascii") for v in e.initData.params.entries if v.key in SETTINGS}
        settings[tuple(sorted(params.items()))] += 1
      elif name == "carParams":
        cp = e.carParams
        send("car_params", list(cp.as_builder().to_bytes()))
        configured = json.loads(receive())
        if type(configured) is not bool:
          raise ValueError("bad profile response")
        profiles[str([(str(c.safetyModel), c.safetyParam) for c in cp.safetyConfigs])] += 1
        counts["profiles"] += 1
        counts["kick_configured"] += configured
      elif name == "can":
        for frame in e.can:
          if frame.src == 2 and frame.address == 0x162:
            events.append((e.logMonoTime, "front", camera_front(frame.dat)))
      elif name in ("carOutput", "modelV2", "radarState", "sendcan", "carState", "carControl"):
        events.append((e.logMonoTime, name, e))
    if not events:
      raise ValueError("empty segment")
    for stamp, name, e in sorted(events, key=lambda row: row[0]):
      if name == "front":
        stock = e
        _convert_ccnc_front_box_to_car(stock)
      elif name == "modelV2":
        model = e.modelV2
        send("path", [list(model.position.x), list(model.position.y)])
      elif name == "radarState":
        radar = e.radarState
        send("radar", [{"status": l.status, "radar": l.radar, "radar_track_id": l.radarTrackId,
                        "d_rel": l.dRel, "y_rel": l.yRel, "v_rel": l.vRel} for l in (radar.leadOne, radar.leadTwo)])
      elif name == "carState":
        parked_since = stamp if e.valid and e.carState.standstill and str(e.carState.gearShifter) == "park" else None
      elif name == "carControl":
        enabled = e.carControl.enabled
        inactive_since = stamp if e.valid and not enabled and not e.carControl.latActive else None
      elif name == "sendcan":
        counts["sendcan"] += 1
        if e.sendcanApplyMonoTime:
          apply_stamps.add(e.sendcanApplyMonoTime)
        requests = []
        for f in e.sendcan:
          key = (f.src, f.address)
          if key in INDICATOR or key in DIAGNOSTIC:
            frames[f"{key[0]}:0x{key[1]:X}"] += 1
            if key in DIAGNOSTIC:
              requests.append((key, service(f.dat)))
        # A lost input must not leave an old parked snapshot latched across a gap.
        dtc.observe(counts["sendcan"], requests, all(t is not None and 0 <= stamp - t < 200_000_000 for t in (parked_since, inactive_since)))
      elif name == "carOutput":
        counts["outputs"] += 1
        if e.carOutput.previousApplyMonoTime:
          apply_stamps.add(e.carOutput.previousApplyMonoTime)
        if radar is None or model is None:
          counts["waiting_inputs"] += 1
          continue
        front = [[stock[k] for k in FRONT], enabled] if stock is not None and enabled is not None else None
        send("tick", [stamp, front])
        lateral = flt.update(radar, model)
        values = {}
        _apply_scc_lead(values, radar, model, lateral)
        counts["with_lead"] += bool(values["HUD_LEAD_INFO"])
        expected = [lateral, *(values[k] for k in LEAD)]
        if front is not None:
          values = stock.copy()
          _apply_ccnc_lead(values, radar, enabled, model, lateral)
          expected.extend(values[k] for k in FRONT)
          counts["front_paired"] += 1
        compare_tick(receive(), stamp, expected, peaks)
        counts["paired"] += 1
    counts["segments"] += 1
  # Count a clock only once even when both the send and the next poll carry it.
  counts["apply_stamps"] = len(apply_stamps)
  if not counts["paired"] or not counts["front_paired"]:
    raise ValueError("missing lead or camera comparison samples")
  return {"counts": counts, "lead_max_abs_error": peaks, "recorded_frames": frames, "profiles": profiles,
          "settings": [{"values": dict(k), "snapshots": v} for k, v in settings.items()],
          "parked_sequences": dtc.complete, "unclassified_diagnostic_batches": dtc.batches - 4 * dtc.complete}


def compare_report(recorded, chain):
  """Cross-check counters only. Never turn a missing frame into a match."""
  audit = chain["can_audit"]
  counts = recorded["counts"]
  if audit["ticks"] != counts["sendcan"] or chain["applied"] != audit["ticks"]:
    raise ValueError("chain report has different sendcan coverage")
  rows = audit["by_bus_address"]
  for bus, address in INDICATOR | DIAGNOSTIC:
    name = f"{bus}:0x{address:X}"
    row = rows.get(name, {})
    if row.get("missing", 0) + row.get("paired", 0) != recorded["recorded_frames"].get(name, 0):
      raise ValueError(f"chain report has different coverage for {name}")
  fields = ("paired", "missing", "extra", "length_diff", "data_diff")
  totals = {field: sum(row[field] for row in rows.values()) for field in fields}
  differences = {name: {key: value for key, value in row.items() if key in (*fields, "signals")}
                 for name, row in rows.items() if any(row[key] for key in fields[1:])}
  return {"totals": totals, "different_ticks": audit["different_ticks"], "reordered_ticks": audit["reordered_ticks"],
          "differences": differences}


def main():
  parser = argparse.ArgumentParser(description=__doc__)
  parser.add_argument("--chain-report", type=Path, help="single JSON object from ssikssik_ev4_chain for this drive")
  parser.add_argument("binary", type=Path)
  parser.add_argument("segments", type=Path, nargs="+")
  args = parser.parse_args()
  with subprocess.Popen([args.binary.resolve()], stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True) as proc:
    result = scan(args.segments, proc)
    proc.stdin.close()
    if proc.stdout.read(1) or proc.wait():
      raise ValueError("unexpected comparator output or failure")
  if args.chain_report:
    result["chain"] = compare_report(result, json.loads(args.chain_report.read_text()))
  print(json.dumps(result, sort_keys=True, allow_nan=False))


if __name__ == "__main__":
  main()
