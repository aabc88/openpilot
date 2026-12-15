import json

import pytest

from rust.tools.ssikssik_ev4_inputs import DIAGNOSTIC, FRONT, LEAD, Parked, camera_front, compare_report, compare_tick, service


class TestEv4Inputs:
  def test_decode_stock_camera(self):
    data = bytearray(32)
    data[8:11] = (4 | (1245 << 5) | (116 << 16)).to_bytes(3, "little")
    result = camera_front(data)
    assert list(result) == list(FRONT)
    assert result["FF_DETECT"] == 4
    assert result["FF_DISTANCE"] == 124.5
    assert result["FF_LATERAL"] == pytest.approx(11.6)
    with pytest.raises(ValueError):
      camera_front(data[:-1])

  def test_fields_and_anchors(self):
    values = [1., 12., 1., 3., 2., 4., 12., 1.]
    peaks = {}
    compare_tick(json.dumps([88, values[0], values[1:]]), 88, values, peaks)
    assert peaks == dict.fromkeys(("filtered_lateral", *LEAD, *FRONT), 0.)
    for reply in ([87, 1., values[1:]], [88, 1., values[1:-1]], [88, 1., values[1:] + [0.]], [88, float("nan"), values[1:]]):
      with pytest.raises(ValueError):
        compare_tick(json.dumps(reply), 88, values, {})
    for i in range(len(values)):
      other = values.copy()
      other[i] += .01
      with pytest.raises(ValueError):
        compare_tick(json.dumps([88, other[0], other[1:]]), 88, values, {})

  def test_park_sequence(self):
    for bad in ("time", "address", "state", "service", "missing", None):
      sequence = Parked()
      for tick in range(22):
        kind = {5: "clear", 11: "extended", 16: "clear", 21: "default"}.get(tick)
        pair = [(key, kind) for key in DIAGNOSTIC] if kind else []
        if tick == 11:
          if bad == "address":
            pair[0] = pair[1]
          elif bad == "missing":
            pair.pop()
          elif bad == "service":
            pair[0] = (pair[0][0], "other")
        sequence.observe(tick + int(bad == "time" and tick >= 11), pair, bad != "state" or tick != 8)
      assert sequence.complete == int(bad is None), bad

  def test_unknown_diagnostic_not_a_match(self):
    for data in (b"", bytes(8), bytes([4, 20]) + bytes(6), bytes([2, 16, 1]) + bytes(4) + bytes([1])):
      assert service(data) == "other"

  def test_missing_preserved_and_mismatched_reports_rejected(self):
    recorded = {"counts": {"sendcan": 4}, "recorded_frames": {"0:0x165": 2}}
    row = {"paired": 0, "missing": 2, "extra": 0, "length_diff": 0, "data_diff": 0, "signals": {}}
    chain = {"applied": 4, "can_audit": {"ticks": 4, "different_ticks": 2, "reordered_ticks": 0, "by_bus_address": {"0:0x165": row}}}
    result = compare_report(recorded, chain)
    assert result["totals"]["missing"] == 2
    assert "0:0x165" in result["differences"]
    with pytest.raises(ValueError):
      compare_report(recorded, dict(chain, applied=3))
    row["missing"] = 1
    with pytest.raises(ValueError):
      compare_report(recorded, chain)
