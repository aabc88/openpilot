import math

from opendbc.can import CANPacker, CANParser
from opendbc.can.tests import TEST_DBC

STEP_NS = 10_000_000


def reference_bus_timeout(parser: CANParser) -> bool:
  # The formula bus_timeout used before its limits were cached
  ignore_alive = all(s.ignore_alive for s in parser.message_states.values())
  threshold = 500 * 1_000_000
  for st in parser.message_states.values():
    if st.timeout_threshold > 0:
      threshold = min(threshold, st.timeout_threshold)
  return ((parser._last_update_nanos - parser.last_nonempty_nanos) > threshold) and not ignore_alive


def test_matches_reference_through_learning_registration_and_gaps():
  packer = CANPacker(TEST_DBC)
  parser = CANParser(TEST_DBC, [("CAN_FD_MESSAGE", 0)], 0)  # frequency learned from traffic
  t = 0
  for step in range(600):
    t += STEP_NS
    sending = not (150 <= step < 190 or 400 <= step < 460)  # 400 ms and 600 ms bus gaps
    frames = [packer.make_can_msg("CAN_FD_MESSAGE", 0, {})] if sending else []
    parser.update([t, frames])
    if step == 300:
      parser.vl["Brake_Status"]  # late registration through VLDict
    assert parser.bus_timeout == reference_bus_timeout(parser), step
    assert parser.bus_timeout == reference_bus_timeout(parser), step  # cached second read


def test_learned_frequency_lowers_threshold_after_update():
  packer = CANPacker(TEST_DBC)
  parser = CANParser(TEST_DBC, [("CAN_FD_MESSAGE", 0)], 0)
  t = 0
  parser.update([t, []])
  assert not parser.bus_timeout  # caches the default 500 ms limit
  for _ in range(150):
    t += STEP_NS
    parser.update([t, [packer.make_can_msg("CAN_FD_MESSAGE", 0, {})]])
  assert parser.message_states[245].frequency > 50  # learned ~100 Hz -> 100 ms timeout
  for _ in range(20):  # 200 ms silent: past the learned limit, inside the old 500 ms one
    t += STEP_NS
    parser.update([t, []])
  assert parser.bus_timeout
  assert reference_bus_timeout(parser)


def test_direct_timestamp_changes_are_seen_without_update():
  parser = CANParser(TEST_DBC, [("CAN_FD_MESSAGE", 100)], 0)
  parser.update([STEP_NS, []])
  parser.last_nonempty_nanos = STEP_NS
  assert not parser.bus_timeout
  parser._last_update_nanos = STEP_NS + 200_000_000
  assert parser.bus_timeout


def test_all_ignore_alive_never_times_out():
  parser = CANParser(TEST_DBC, [("CAN_FD_MESSAGE", math.nan)], 0)
  parser.update([STEP_NS, []])
  parser._last_update_nanos = 10_000_000_000
  assert not parser.bus_timeout
  parser.vl["Brake_Status"]  # a registered message without NaN brings timeouts back
  assert parser.bus_timeout == reference_bus_timeout(parser) is True


def test_update_that_raises_does_not_leave_stale_limits():
  packer = CANPacker(TEST_DBC)
  parser = CANParser(TEST_DBC, [("CAN_FD_MESSAGE", 0)], 0)
  t = 0
  for _ in range(101):  # learning needs more than 1 s of samples: frame 102 completes it
    t += STEP_NS
    parser.update([t, [packer.make_can_msg("CAN_FD_MESSAGE", 0, {})]])
  assert parser.message_states[245].frequency == 0  # the next frame completes learning
  assert not parser.bus_timeout  # caches the 500 ms limit again
  t += STEP_NS
  learning_frame = packer.make_can_msg("CAN_FD_MESSAGE", 0, {})
  try:
    parser.update([t, [learning_frame, None]])  # learns ~100 Hz, then fails on the broken entry
  except TypeError:
    pass
  assert parser.message_states[245].frequency > 50
  parser._last_update_nanos = t
  parser.last_nonempty_nanos = t - 200_000_000
  assert parser.bus_timeout == reference_bus_timeout(parser) is True
