import json

import pytest

from rust.tools.ssikssik_radar_compare import LEADS, compare

TIMES = [100, 80, 90, 70, 85]
EMPTY = (False, False, -1, 0., 0.)
LEAD = (True, True, 37, 40., -1.)


def selection(first):
  return [first, *[EMPTY] * (len(LEADS) - 1)]


class TestRadarCompare:
  def test_recorded_differences_are_separate_from_same_input_differences(self):
    expected = selection(LEAD)
    rows = [(TIMES, True, expected, selection(EMPTY), True)]
    result = compare(rows, [json.dumps([TIMES, True, expected])])
    assert result["different"] == 0
    assert result["vs_recorded"] == {"leadOne.presence": 1}
    assert result["recorded_different_intervening"] == 1

  def test_identity_and_motion_differences_and_first_frame_are_reported(self):
    expected = selection(LEAD)
    rows = [(TIMES, True, expected, expected, False)] * 2
    a = [TIMES, True, selection((True, True, 37, 40.0001, -1.))]
    b = [TIMES, True, selection((True, True, 0, 40.01, -0.98))]
    result = compare(rows, map(json.dumps, [a, b]))
    assert result["different"] == 1
    assert result["first_different"] == 2
    assert result["same_input"] == {"leadOne.identity": 1, "leadOne.distance": 1, "leadOne.speed": 1}

  def test_even_invalid_frames_require_matching_anchors(self):
    expected = selection(LEAD)
    rows = [(TIMES, False, expected, expected, False), (TIMES, True, expected, expected, False)]
    valid = json.dumps([TIMES, True, expected])
    for index in range(5):
      shifted = TIMES.copy()
      shifted[index] += 1
      with pytest.raises(ValueError, match="input timestamps"):
        compare(rows, [json.dumps([shifted, False, expected]), valid])
    with pytest.raises(ValueError, match="validity"):
      compare(rows, [valid, valid])

  def test_missing_extra_and_invalid_only_traces_fail(self):
    expected = selection(LEAD)
    invalid = [(TIMES, False, expected, expected, False)]
    lines = [json.dumps([TIMES, False, expected])]
    for rows, trace in [([], []), (invalid, []), ([], lines), (invalid, lines)]:
      with pytest.raises(ValueError):
        compare(rows, trace)
