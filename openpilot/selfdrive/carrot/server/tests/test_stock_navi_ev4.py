import pytest

from openpilot.selfdrive.carrot.server.services.stock_navi_ev4 import decode_ev4_tbt


def frame(mode=0x43, meters=120):
  data = bytearray(24)
  data[8] = mode
  data[12:14] = meters.to_bytes(2, "little")
  data[17] = 0xF0
  data[20:22] = b"\xff\xff"
  return data


def test_ev4_meters_and_reported_next_distance():
  data = frame()
  data[17] = 0x17
  data[20:22] = b"\x01\x00"
  assert decode_ev4_tbt(bytes(data)) == {
    "displayType": 0x43, "source": "stock", "direction": "right", "distanceM": 120,
    "nextDistanceM": 1700, "nextDirection": None,
  }


def test_ev4_distinguishes_carplay_and_stock_fork_and_reads_km():
  data = frame(0x41, 1)
  data[14] = 1
  data[15] = 0x20
  assert decode_ev4_tbt(bytes(data))["distanceM"] == 1200
  assert decode_ev4_tbt(bytes(data))["direction"] == "left"
  data[9:11] = b"\xff\xff"
  assert decode_ev4_tbt(bytes(data))["direction"] == "straight"
  assert decode_ev4_tbt(bytes(data))["source"] == "carplay"


@pytest.mark.parametrize("invalid_mode", (0x00, 0x03, 0x08, 0x09, 0xFF))
def test_ev4_ignores_inactive_and_unknown_modes(invalid_mode):
  assert decode_ev4_tbt(bytes(frame(invalid_mode))) is None


def test_ev4_rejects_camera_length_padding_and_bad_scaling():
  valid = frame()
  assert decode_ev4_tbt(bytes(valid) + bytes(8)) is None
  data = valid.copy()
  data[23] = 1
  assert decode_ev4_tbt(bytes(data)) is None
  data = valid.copy()
  data[14] = 3
  assert decode_ev4_tbt(bytes(data)) is None
  data = valid.copy()
  data[14] = 1
  data[15] = 0xF0
  assert decode_ev4_tbt(bytes(data)) is None
