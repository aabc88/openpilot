"""Read the last accepted DBC values when their payload and timestamp are usable."""


def fresh_values(parser, name, address, size, now, max_age_ns=150_000_000):
  if parser is None or parser.bus_timeout or len(parser.dat.get(address, b"")) != size:
    return None
  stamp = max(parser.ts_nanos.get(name, {}).values(), default=0)
  if stamp <= 0 or not 0 <= now - stamp <= max_age_ns:
    return None
  return parser.vl.get(name)
