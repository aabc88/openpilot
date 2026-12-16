import io
import math
import struct

import pytest

from rust.tools.ssikssik_ev4_receipts import audit, coverage, frame_end, read_segment


def batch(accel=0.2, active=True, apply=70):
  return [
    (1, "carParams", True, None),
    (10, "modelV2", True, None),
    (20, "radarState", True, None),
    (30, "carControl", True, (active, accel, False)),
    (40, "carOutput", True, (30, 10, 20, 5)),
    (50, "carState", True, None),
    (80, "sendcan", True, (0, 0)),
    (90, "carOutput", True, (30, 10, 20, apply)),
  ]


@pytest.mark.parametrize("accel,active,positive,negative", [(0.2, True, 1, 0), (-0.1, True, 0, 1), (0., False, 0, 0)])
def test_only_the_next_output_dates_the_current_apply(accel, active, positive, negative):
  result = coverage(batch(accel, active))
  assert result["outputs"] == 2 and result["matched"] == result["no_next_receipt"] == 1
  assert result["positive"] == positive and result["negative"] == negative
  assert result["active_scc"] == result["active"] == int(active)
  assert result["nonzero_scc"] == 0


@pytest.mark.parametrize("stamp", [0, 49, 81, 100])
def test_bad_apply_cannot_use_publication_time(stamp):
  result = coverage(batch(apply=stamp))
  assert result["invalid_clock"] == 1 and result["matched"] == 0


def test_no_fallback_or_skipping_intervening_receipt():
  events = batch()
  events[1] = (11, "modelV2", True, None)
  assert coverage(events)["missing_input"] == 1
  assert coverage([*batch(), (72, "sendcan", True, (1, 0))])["ambiguous_batch"] == 1
  assert coverage([*batch(), (85, "carOutput", True, (30, 10, 20, 0))])["matched"] == 0
  assert coverage(batch(math.nan))["valid"] == 0
  assert coverage(batch()[:-1])["matched"] == 0


def test_frame_padding_and_incomplete_message():
  data = struct.pack("<4I", 1, 1, 1, 0) + bytes(16)
  assert frame_end(data, 0) == len(data)
  for end in range(len(data)):
    assert frame_end(data[:end], 0) is None
  with pytest.raises(ValueError):
    frame_end(struct.pack("<I", 256), 0)
  with pytest.raises(ValueError):
    frame_end(bytes(8), 0)


def test_compressed_stream_boundaries():
  zstd = pytest.importorskip("zstandard")
  compress = zstd.ZstdCompressor().compress
  assert read_segment(io.BytesIO(compress(b"first") + compress(b"second"))) == (b"firstsecond", True)
  assert not read_segment(io.BytesIO(compress(b"first") + compress(b"second")[:-1]))[1]
  with pytest.raises(ValueError):
    read_segment(io.BytesIO(b""))


def test_real_event_boundaries_and_clock_order(tmp_path):
  zstd = pytest.importorskip("zstandard")
  pytest.importorskip("capnp")
  from openpilot.cereal import log
  from rust.tools.ssikssik_reference import segment_events

  def event(ts):
    msg = log.Event.new_message(logMonoTime=ts, valid=True)
    msg.init("carControl")
    return msg.to_bytes()

  compress = zstd.ZstdCompressor().compress
  result = audit(io.BytesIO(compress(event(10) + event(20)[:-1])))
  assert result["trailing_bytes"] == len(event(20)) - 1
  assert result["active_commands"] == 0
  with pytest.raises(ValueError, match="non-increasing"):
    audit(io.BytesIO(compress(event(20) + event(10))))
  path = tmp_path / "rlog.zst"
  path.write_bytes(compress(event(10)) + compress(event(20))[:-1])
  with pytest.raises(ValueError, match="truncated"):
    list(segment_events(path))


def test_reference_overrides_are_scoped():
  pytest.importorskip("capnp")
  from rust.tools.ssikssik_reference import comparison_policy

  class Traffic:
    def changed_since_cancel(self, cs):
      return True

    def left_opening_margin(self, obj):
      return 1.

  class Helper:
    def _ev4_return_would_catch_up(self, distance, relative, v_ego, obj=None):
      return bool(obj)

  t, h = Traffic(), Helper()
  with comparison_policy(Helper, Traffic, "full-hold"):
    assert not t.changed_since_cancel(None)
    assert t.left_opening_margin(None) == 1.
  with comparison_policy(Helper, Traffic, "guarded"):
    assert not t.changed_since_cancel(None)
    assert t.left_opening_margin(None) == 0.
    assert h._ev4_return_would_catch_up(54., 0., 20.)
    assert not h._ev4_return_would_catch_up(55., 0., 20.)
    assert h._ev4_return_would_catch_up(100., 0., 20., True)
  assert t.changed_since_cancel(None)
  assert t.left_opening_margin(None) == 1.
  assert not h._ev4_return_would_catch_up(54., 0., 20.)


def test_serialized_active_command_and_scc():
  zstd = pytest.importorskip("zstandard")
  pytest.importorskip("capnp")
  from openpilot.cereal import log

  def message(row, length=32):
    ts, kind, valid, value = row
    event = log.Event.new_message(logMonoTime=ts, valid=valid)
    if kind == "sendcan":
      event.sendcanApplyMonoTime = value[1]
      frame = event.init(kind, 1)[0]
      frame.src, frame.address = 0, 0x1a0
      data = bytearray(32)
      data[16:18] = (1023 - 25).to_bytes(2, "little")
      frame.dat = bytes(data[:length])
    else:
      item = event.init(kind)
      if kind == "carParams":
        item.carFingerprint = "KIA_EV4"
      elif kind == "carControl":
        item.longActive, item.actuators.accel, item.latActive = value
      elif kind == "carOutput":
        item.carControlMonoTime, item.modelMonoTime, item.radarStateMonoTime, item.previousApplyMonoTime = value
    return event.to_bytes()

  compress = zstd.ZstdCompressor().compress
  events = batch(-0.25)
  result = audit(io.BytesIO(compress(b"".join(map(message, events)))))
  assert result["active"] == result["negative"] == result["active_scc"] == result["nonzero_scc"] == 1
  assert not result["positive"] and not result["truncated_zstd"]
  # A log ending on the send itself still contains the true apply clock.
  events[-2] = (80, "sendcan", True, (0, 70))
  terminal = audit(io.BytesIO(compress(b"".join(map(message, events[:-1])))))
  assert terminal["terminal_apply_receipts"] == terminal["valid"] == 1
  assert terminal["terminal_sends_without_receipt"] == 0
  full = audit(io.BytesIO(compress(b"".join(map(message, events)))))
  assert full["matched"] == full["valid"] == 1
  with pytest.raises(ValueError, match="SCC_CONTROL"):
    audit(io.BytesIO(compress(message(events[-2], 24))))


def stamped_batch(accel=0.2):
  rows = batch(accel)
  sources = [(2, "carState"), (3, "liveParameters"), (4, "carrotMan"), (5, "lateralPlan"),
             (6, "selfdriveState"), (7, "onroadEvents"), (8, "longitudinalPlan")]
  rows.extend((ns, kind, True, None) for ns, kind in sources)
  rows.append((29, "controlsState", True, (25, 0, (2, 3, 4, 20, 5, 6, 7, 10, 8))))
  return rows


@pytest.mark.parametrize("accel", [0.2, -0.1, 0.])
def test_stamped_commands_require_a_matching_apply(accel):
  rows = stamped_batch(accel)
  stats = coverage(rows)
  assert stats["paired_commands"] == stats["paired_applies"] == stats["paired_active"] == stats["paired_active_scc"] == 1
  assert stats["paired_positive"] == int(accel > 0)
  assert stats["paired_negative"] == int(accel < 0)
  assert coverage([r for r in rows if r[0] != 90])["paired_applies"] == 0
  assert coverage(batch(accel))["paired_applies"] == 0


@pytest.mark.parametrize("reason", ["missing", "duplicate", "invalid", "future", "clamp", "stale", "zero", "before_command"])
def test_control_coverage_does_not_repair_bad_clocks(reason):
  rows = stamped_batch()
  stamp, kind, _, (evaluation, clamp, refs) = rows.pop()
  if reason == "missing":
    rows = [r for r in rows if r[1] != "liveParameters"]
  if reason == "duplicate":
    rows.append((28, kind, True, (25, 0, refs)))
  if reason == "invalid":
    rows = [(t, k, k != "carrotMan", v) for t, k, _, v in rows]
  if reason == "future":
    evaluation = 19
  if reason == "clamp":
    clamp = 30
  if reason == "stale":
    refs = (*refs[:-1], 9)
  if reason == "zero":
    refs = (0, *refs[1:])
  if reason == "before_command":
    stamp = 31
  rows.append((stamp, kind, True, (evaluation, clamp, refs)))
  result = coverage(rows)
  assert result["active"] == 1 and result["paired_active"] == 0


def test_repeated_inputs_are_allowed_but_evaluation_must_advance():
  rows = stamped_batch()
  _, kind, _, (evaluation, clamp, refs) = rows[-1]
  for time, count in [(evaluation - 1, 1), (evaluation, 1), (evaluation + 1, 2)]:
    result = coverage([*rows, (91, kind, True, (time, clamp, refs)), (92, "carControl", True, (True, 0.2, False))])
    assert result["paired_commands"] == count


@pytest.mark.parametrize("lateral,clamp,paired,uncertain,invalid", [
  (True, 0, 0, 1, 0), (False, 0, 1, 0, 0), (True, 25, 1, 0, 0), (True, 29, 1, 0, 0),
  (True, 24, 0, 0, 1), (True, 30, 0, 0, 1), (False, 25, 0, 0, 1),
])
def test_slew_timing_must_belong_to_the_current_evaluation(lateral, clamp, paired, uncertain, invalid):
  rows = stamped_batch()
  rows[3] = (30, "carControl", True, (True, 0.2, lateral))
  _, _, _, (evaluation, _, refs) = rows[-1]
  rows[-1] = (29, "controlsState", True, (evaluation, clamp, refs))
  stats = coverage(rows)
  assert stats["paired_applies"] == paired
  assert stats.get("unconfirmed_clamp", 0) == uncertain
  assert stats.get("invalid_control_clock", 0) == invalid


def test_terminal_send_and_missing_adjacent_apply_are_distinct():
  assert coverage(batch())["terminal_sends_without_receipt"] == 0
  assert coverage(batch()[:-1])["terminal_sends_without_receipt"] == 1
  assert coverage(batch(apply=0))["missing_apply_receipts"] == 1
  rows = batch()
  rows[-1] = (100_000_041, *rows[-1][1:])
  assert coverage(rows)["matched"] == 0


def test_card_may_reuse_but_not_rewind_a_selected_input():
  rows = [*batch(), (100, "carState", True, None), (120, "sendcan", True, (None, 0)),
          (130, "carOutput", True, (30, 10, 20, 110))]
  assert coverage(rows)["matched"] == 2
  rows[7] = (90, "carOutput", True, (30, 9, 20, 70))
  stats = coverage([*rows, (9, "modelV2", True, None)])
  assert stats["reversed_card_inputs"] == 1
  assert stats["matched"] == 1


def test_duplicate_slew_time_cannot_certify_two_active_commands():
  rows = stamped_batch()
  rows[3] = (30, "carControl", True, (True, 0.2, True))
  _, _, _, (_, _, refs) = rows.pop()
  rows.extend([(29, "controlsState", True, (25, 29, refs)),
               (35, "controlsState", True, (28, 29, refs)), (36, "carControl", True, (True, 0.1, True))])
  result = coverage(rows)
  assert result["paired_commands"] == result["invalid_control_clock"] == 1


@pytest.mark.parametrize("stamp", [49, 81, 100])
def test_terminal_stamp_outside_apply_window_is_not_accepted(stamp):
  rows = batch()[:-1]
  rows[-1] = (80, "sendcan", True, (0, stamp))
  result = coverage(rows)
  assert result["invalid_clock"] == 1 and result["valid"] == 0


@pytest.mark.parametrize("following", [0, 71])
def test_direct_apply_must_agree_with_next_output(following):
  rows = batch(apply=following)
  rows[-2] = (80, "sendcan", True, (0, 70))
  result = coverage(rows)
  assert result["conflicting_apply_receipts"] == result["invalid_clock"] == 1
  assert result["matched"] == 0


def test_direct_terminal_receipt_does_not_invent_an_actuator_snapshot():
  rows = [row for row in stamped_batch() if row[0] != 90]
  rows[6] = (80, "sendcan", True, (0, 70))
  pairs = []
  result = coverage(rows, on_apply=lambda *pair: pairs.append(pair))
  assert result["paired_applies"] == result["terminal_apply_receipts"] == 1
  assert not pairs
  assert coverage([*rows, rows[6]])["ambiguous_batch"] == 1


@pytest.mark.parametrize("missing", [0, 1, None])
def test_following_output_cannot_hide_a_missing_direct_stamp(missing):
  rows = stamped_batch()
  rows[6] = (80, "sendcan", True, (0, 0 if missing == 0 else 70))
  rows.extend([(100, "carState", True, None), (120, "sendcan", True, (None, 0 if missing == 1 else 110)),
               (130, "carOutput", True, (30, 10, 20, 110)), (140, "carState", True, None),
               (160, "sendcan", True, (None, 150))])
  stats = coverage(rows)
  assert stats["paired_applies"] == stats["valid"] == 3
  assert stats["paired_direct_applies"] == 3 - int(missing is not None)
  assert stats["following_only_applies"] == int(missing is not None)
  assert stats["cross_checked_applies"] == 2 - int(missing is not None)
  assert stats["terminal_apply_receipts"] == 1


@pytest.mark.parametrize("delay", [100_000_000, 100_000_001, 500_000_001])
def test_late_output_is_not_eof(delay):
  rows = batch()
  rows[6] = (80, "sendcan", True, (0, 70))
  rows[7] = (40 + delay, *rows[7][1:])
  stats = coverage(rows)
  assert stats["terminal_apply_receipts"] == 0
  assert stats["late_apply_receipts"] == stats["invalid_clock"] == int(delay > 100_000_000)
  assert stats["cross_checked_applies"] == stats["valid"] == int(delay <= 100_000_000)


@pytest.mark.parametrize("gap", ["none", "invalid", "unstamped", "late"])
def test_command_edges_require_consecutive_selected_states(gap):
  rows = stamped_batch()
  rows[8] = (2, "carState", True, (True,) * 4)
  # A newer publication before the first evaluation was not selected.
  rows.append((22, "carState", True, (False,) * 4))
  if gap == "unstamped":
    rows.append((31, "carControl", True, (True, 0.1, False)))
  if gap == "invalid":
    rows.extend([(31, "carState", True, None), (33, "controlsState", True, (32, 0, (31, 3, 4, 20, 5, 6, 7, 10, 8))),
                 (34, "carControl", True, (True, 0.1, False))])
  end = 100_000_031 if gap == "late" else 38
  rows.extend([(35, "carState", True, (False,) * 4),
               (end - 1, "controlsState", True, (end - 2, 0, (35, 3, 4, 20, 5, 6, 7, 10, 8))),
               (end, "carControl", True, (True, 0.1, False))])
  stats = coverage(rows)
  assert stats["context_commands"] == 2
  assert stats["standstill"] == stats["paddle_held"] == stats["steering_pressed"] == 1
  for key in ("restart", "acc_release", "paddle_release", "steering_release"):
    assert stats[key] == int(gap == "none")


def test_context_ignores_invalid_can_state():
  pytest.importorskip("capnp")
  from openpilot.cereal import log
  from rust.tools.ssikssik_ev4_receipts import extract

  def state(ns, valid):
    event = log.Event.new_message(logMonoTime=ns, valid=True)
    cs = event.init("carState")
    cs.canValid = valid
    cs.paddlePause = cs.cruiseState.enabled = True
    return event.to_bytes()

  rows, _ = extract(state(1, True) + state(2, False))
  assert rows[0][3] == (False, True, True, False)
  assert rows[1][3] is None
