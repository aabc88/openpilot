"""Read-only EV4/ccNC TBT layout from ssikssik/carrot-dev af8d7854."""

_DISPLAY_DIRECTIONS = {
  0x46: "left", 0x47: "left", 0x43: "right",
  **dict.fromkeys((0x42, 0x93, 0x95, 0xA1, 0xA4, 0x11), "right"),
  **dict.fromkeys((0x2C, 0x2E, 0x4C, 0x54, 0x58, 0x5B, 0x73, 0x77, 0xB7), "straight"),
  0xB2: "toll", 0x30: "toll", 0x48: "uturn", 0x70: "arrive", 0x72: "arrive",
}


def _distance(raw, scale, decimal):
  if raw == 0xFFFF or scale not in (0, 1) or (scale == 1 and decimal > 9):
    return None
  return raw * 1000 + decimal * 100 if scale == 1 else raw


def decode_ev4_tbt(payload: bytes) -> dict | None:
  # These reserved bytes distinguish the navigation layout from other uses of 0x2A3.
  if len(payload) != 24 or any(payload[3:8]) or any(payload[22:24]):
    return None

  mode = payload[8]
  carplay = payload[9:11] == b"\xff\xff"
  if mode == 0x41:
    direction = "straight" if carplay else "left"
  elif mode == 0x0D:
    turn, bar = payload[11], payload[15] & 0xF
    if turn == 0 and bar == 0:
      direction = "left"
    elif turn == 3 or bar in (1, 3):
      direction = "right"
    else:
      direction = "straight"
  else:
    direction = _DISPLAY_DIRECTIONS.get(mode)

  distance = _distance(int.from_bytes(payload[12:14], "little"), payload[14] & 0xF, payload[15] >> 4)
  if direction is None or distance is None:
    return None
  next_distance = _distance(int.from_bytes(payload[20:22], "little"), payload[17] >> 4, payload[17] & 0xF)
  return {"displayType": mode, "source": "carplay" if carplay else "stock", "direction": direction,
          "distanceM": distance, "nextDistanceM": next_distance, "nextDirection": None}
