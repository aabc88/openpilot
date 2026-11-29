"""Read-only K8 rear lamp observations for the external cluster."""

from opendbc.can import CANParser


K8_STOP_LAMP_MSG = "K8_STOP_LAMP_412"
K8_LAMP_MAX_AGE_NS = 500_000_000  # two cycles of the observed ~5 Hz messages, with arrival margin


def _fresh_values(parser: CANParser, name: str, field: str):
  stamp = parser.ts_nanos.get(name, {}).get(field, 0)
  if stamp <= 0 or not 0 <= parser._last_update_nanos - stamp <= K8_LAMP_MAX_AGE_NS:
    return None
  message = parser.dbc.name_to_msg[name]
  if len(parser.dat.get(message.address, b"")) != message.size:
    return None
  return parser.vl[name]


def read_k8_rear_lamps(parser: CANParser) -> tuple[bool, bool, bool] | None:
  if parser.bus_timeout:
    return None

  turn = _fresh_values(parser, "BLINKERS", "LEFT_LAMP")
  stop = _fresh_values(parser, K8_STOP_LAMP_MSG, "STOP_LAMP")
  # Both 0x412 bits tracked the stop lamp together in this K8's raw logs.
  if stop is not None and stop["STOP_LAMP"] != stop["STOP_LAMP_CONFIRM"]:
    stop = None
  if turn is None and stop is None:
    return None

  left = turn is not None and bool(turn["LEFT_LAMP"] or turn["LEFT_LAMP_ALT"])
  right = turn is not None and bool(turn["RIGHT_LAMP"] or turn["RIGHT_LAMP_ALT"])
  braking = stop is not None and stop["STOP_LAMP"] == 1
  return left, right, braking
