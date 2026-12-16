"""Inventory recorded EV4 longitudinal coverage, never certify replay parity.

Run python -m rust.tools.ssikssik_ev4_receipts on individual trusted rlog.zst
segments. A partial segment is useful for diagnosis only. Never infer an apply
time from a publication or from the next available (non-adjacent) receipt.
"""
import argparse
import json
import math
import struct
from collections import Counter
from pathlib import Path

MAX_BYTES = 256 << 20
CONTROL_INPUTS = ("carState", "liveParameters", "carrotMan", "radarState", "lateralPlan", "selfdriveState", "onroadEvents")
PLAN_INPUTS = ("modelV2", "longitudinalPlan")
RECEIPT_TOPICS = frozenset((*CONTROL_INPUTS, *PLAN_INPUTS, "carControl", "controlsState", "carOutput", "sendcan"))


def read_segment(stream):
  import zstandard

  decoder = zstandard.ZstdDecompressor().decompressobj()
  data = bytearray()
  while chunk := stream.read(4096):
    while chunk:
      if decoder.eof:
        decoder = zstandard.ZstdDecompressor().decompressobj()
      data.extend(decoder.decompress(chunk))
      if len(data) > MAX_BYTES:
        raise ValueError("oversized segment")
      chunk = decoder.unused_data
  if not data:
    raise ValueError("empty segment")
  return data, decoder.eof


def frame_end(data, start):
  """Return None only for an incomplete final segment table or message."""
  if start + 4 > len(data):
    return None
  count = struct.unpack_from("<I", data, start)[0] + 1
  if count > 256:
    raise ValueError("invalid segment count")
  header = ((count + 2) // 2) * 8
  if start + header > len(data):
    return None
  words = sum(struct.unpack_from(f"<{count}I", data, start + 4))
  if not 0 < words <= 2 ** 21:
    raise ValueError("invalid message size")
  end = start + header + 8 * words
  return end if end <= len(data) else None


def extract(data):
  from openpilot.cereal import log

  start = 0
  rows = []
  last = {}
  while start < len(data):
    end = frame_end(data, start)
    if end is None:
      break
    with log.Event.from_bytes(memoryview(data)[start:end]) as event:
      kind, ns = event.which(), event.logMonoTime
      start = end
      if kind == "carParams":
        if event.carParams.carFingerprint != "KIA_EV4":
          raise ValueError("expected EV4")
      elif kind not in RECEIPT_TOPICS:
        continue
      elif ns <= last.get(kind, 0):
        raise ValueError(f"non-increasing {kind} clock")
      last[kind] = ns
      value = None
      if kind == "controlsState":
        cs = event.controlsState
        if cs._has("ev4Inputs"):
          t = cs.ev4Inputs
          stamps = tuple(getattr(t, name) for name in CONTROL_INPUTS) + (cs.lateralPlanMonoTime, cs.longitudinalPlanMonoTime)
          value = (t.evaluation, t.clamp, stamps)
      elif kind == "carState":
        state = event.carState
        if state.canValid:
          value = (state.standstill, state.cruiseState.enabled, state.paddlePause, state.steeringPressed)
      elif kind == "carControl":
        cmd = event.carControl
        value = (cmd.longActive, cmd.actuators.accel, cmd.latActive)
      elif kind == "carOutput":
        output = event.carOutput
        value = (output.carControlMonoTime, output.modelMonoTime, output.radarStateMonoTime, output.previousApplyMonoTime)
      elif kind == "sendcan":
        frames = [frame.dat for frame in event.sendcan if frame.src == 0 and frame.address == 0x1a0]
        if len(frames) > 1 or (frames and len(frames[0]) != 32):
          raise ValueError("ambiguous or malformed SCC_CONTROL")
        scc = (int.from_bytes(frames[0][16:18], "little") & 0x7ff) - 1023 if frames else None
        value = (scc, event.sendcanApplyMonoTime)
      rows.append((ns, kind, event.valid, value))
  return rows, len(data) - start


def control_receipts(rows, counts):
  """Index unambiguous controlsd publications by the exact following carControl timestamp.

  References can repeat across commands. Publication and evaluation clocks must advance.
  An absent reference at a segment boundary is never replaced by the newest input.
  """
  topics = CONTROL_INPUTS + PLAN_INPUTS
  seen = set()
  previous = {}
  last_clamp = 0
  pending = []
  paired = {}
  states = {}
  for ns, kind, valid, value in rows:
    if kind in topics:
      if valid:
        seen.add((kind, ns))
        if kind == "carState":
          states[ns] = value
    elif kind == "controlsState":
      pending.append((ns, valid, value))
      counts["control_states"] += 1
      if value is not None:
        counts["ev4_inputs"] += 1
    elif kind == "carControl":
      if len(pending) != 1:
        counts["ambiguous_controls"] += 1
        pending.clear()
        continue
      stamp, ok, timing = pending.pop()
      if timing is None:
        counts["missing_ev4_inputs"] += 1
        continue
      evaluation, clamp, refs = timing
      clocks = dict(zip(topics, refs, strict=True))
      lateral = value[2]
      if clamp:
        counts["clamp_stamps"] += 1
      elif lateral:
        # Only a controller replay can distinguish a skipped EV4 path from
        # missing slew timing. Do not certify either as a fully timed pair.
        counts["unconfirmed_clamp"] += 1
      if not (ok and valid and 0 < evaluation <= stamp <= ns and ns - stamp <= 100_000_000 and
              (clamp == 0 or (lateral and evaluation <= clamp <= stamp and clamp > last_clamp)) and
              evaluation > previous.get("evaluation", 0) and
              all(0 < t <= evaluation and t >= previous.get(name, 0) for name, t in clocks.items())):
        counts["invalid_control_clock"] += 1
        continue
      previous = dict(clocks, evaluation=evaluation)
      if clamp:
        last_clamp = clamp
      if not seen.issuperset(clocks.items()):
        counts["missing_control_input"] += 1
        continue
      if not lateral or clamp:
        paired[ns] = states[clocks["carState"]]
  counts["unpaired_controls_tail"] = len(pending)
  counts["paired_commands"] = len(paired)
  return paired


def command_contexts(rows, paired, counts):
  """Count selected inputs per timed command, not per (possibly reused) application."""
  counts.update(context_commands=0, standstill=0, restart=0, acc_release=0, paddle_held=0, paddle_release=0,
                steering_pressed=0, steering_release=0)
  prior = None
  for ns, kind, _, _ in rows:
    if kind != "carControl":
      continue
    selected = paired.get(ns)
    if selected is None:
      prior = None
      continue
    stopped, _, paddle, pressed = selected
    counts["context_commands"] += 1
    counts["standstill"] += int(stopped)
    counts["paddle_held"] += int(paddle)
    counts["steering_pressed"] += int(pressed)
    if prior is not None and ns - prior[0] <= 100_000_000:
      # Only consecutive observed commands with usable selected states can show an edge.
      for name, before, after in zip(("restart", "acc_release", "paddle_release", "steering_release"),
                                     prior[1], selected, strict=True):
        counts[name] += int(before and not after)
    prior = ns, selected


def coverage(rows, *, on_apply=None):
  counts = Counter(control_states=0, ev4_inputs=0, outputs=0, matched=0, valid=0, active=0, positive=0, negative=0, active_scc=0,
                   scc=0, nonzero_scc=0, car_params=0, active_commands=0, stamped=0)
  rows = sorted(rows, key=lambda row: row[0])
  paired = control_receipts(rows, counts)
  command_contexts(rows, paired, counts)
  counts.update(clamp_stamps=0, unconfirmed_clamp=0, missing_apply_receipts=0, invalid_control_clock=0, invalid_clock=0)
  counts.update(paired_applies=0, paired_active=0, paired_positive=0, paired_negative=0, paired_active_scc=0)
  counts.update(cross_checked_applies=0, following_only_applies=0, terminal_apply_receipts=0, paired_direct_applies=0,
                late_apply_receipts=0)
  inputs = {}
  prior = None
  last_inputs = (0, 0, 0)
  states, sends = [], []

  def finish(after, following, output_valid):
    # Only EOF may omit the following carOutput. Its actuator snapshot is
    # still required by numerical recovery, even with a direct send clock.
    stamp, ok, (cmd, model, radar, _), reversed_prior = prior
    if len(states) != 1 or len(sends) != 1:
      counts["ambiguous_batch"] += 1
      return
    send, send_valid, scc, direct = sends[0]
    if direct and after is not None and after - stamp > 100_000_000:
      counts["late_apply_receipts"] += 1
    if after is not None and direct and following != direct:
      counts["conflicting_apply_receipts"] += 1
      counts["invalid_clock"] += 1
      return
    apply = direct or following
    if after is not None and not apply:
      counts["missing_apply_receipts"] += 1
    if (reversed_prior or not (0 < cmd <= stamp <= states[0][0] <= apply <= send and send - cmd <= 100_000_000 and
                               0 < model <= stamp and 0 < radar <= stamp) or
        (after is not None and not (send < after <= stamp + 100_000_000))):
      counts["invalid_clock"] += 1
      return
    keys = (("carControl", cmd), ("modelV2", model), ("radarState", radar))
    if not all(key in inputs for key in keys):
      counts["missing_input"] += 1
      return
    counts["matched"] += 1
    active, accel, _ = inputs["carControl", cmd][1]
    if not (ok and output_valid and states[0][1] and send_valid and all(inputs[key][0] for key in keys) and math.isfinite(accel)):
      return
    counts["valid"] += 1
    if after is None:
      counts["terminal_apply_receipts"] += 1
    else:
      counts["cross_checked_applies" if direct else "following_only_applies"] += 1
      if on_apply is not None:
        on_apply(stamp, after, apply, cmd, model, states[0][0], send)
    if cmd in paired:
      counts["paired_applies"] += 1
      counts["paired_direct_applies"] += int(bool(direct))
      if active:
        counts["paired_active"] += 1
        counts["paired_positive"] += int(accel > 0)
        counts["paired_negative"] += int(accel < 0)
        counts["paired_active_scc"] += int(scc is not None)
    if active:
      counts["active"] += 1
      counts["active_scc"] += int(scc is not None)
      counts["positive"] += int(accel > 0)
      counts["negative"] += int(accel < 0)

  for ns, kind, valid, value in rows:
    if kind in ("modelV2", "radarState", "carControl"):
      inputs[kind, ns] = (valid, value)
      if kind == "carControl":
        counts["active_commands"] += int(value[0])
    elif kind == "carParams":
      counts["car_params"] += 1
    elif kind == "carState":
      states.append((ns, valid))
    elif kind == "sendcan":
      scc, direct = value
      sends.append((ns, valid, scc, direct))
      counts["scc"] += int(scc is not None)
      counts["nonzero_scc"] += int(scc not in (0, None))
      if direct:
        counts["sendcan_apply_stamps"] += 1
    elif kind == "carOutput":
      counts["outputs"] += 1
      counts["stamped"] += int(all(value[:3]))
      reversed_inputs = any(t < last for t, last in zip(value[:3], last_inputs, strict=True))
      if reversed_inputs:
        counts["reversed_card_inputs"] += 1
      last_inputs = tuple(max(t, last) for t, last in zip(value[:3], last_inputs, strict=True))
      if prior is not None:
        finish(ns, value[3], valid)
      prior = (ns, valid, value, reversed_inputs)
      states.clear()
      sends.clear()
  counts["no_next_receipt"] = int(prior is not None)
  # A final poll without a send is not evidence of a lost apply.
  counts["terminal_sends_without_receipt"] = sum(not send[3] for send in sends) if prior is not None else 0
  if prior is not None and any(send[3] for send in sends):
    finish(None, 0, True)
  return dict(counts)


def audit(stream):
  data, complete = read_segment(stream)
  rows, trailing = extract(data)
  return dict(coverage(rows), truncated_zstd=not complete, trailing_bytes=trailing)


def main():
  parser = argparse.ArgumentParser(description=__doc__)
  parser.add_argument("logs", type=Path, nargs="+")
  args = parser.parse_args()
  if Path("/TICI").exists():
    parser.error("offline host only")
  for index, path in enumerate(args.logs):
    with path.open("rb") as stream:
      print(json.dumps(dict(segment=index, **audit(stream)), sort_keys=True))


if __name__ == "__main__":
  main()
