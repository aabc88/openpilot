"""Near-vehicle stock lane boundaries from a receive-only CAN parser."""

import math

from opendbc.can import CANParser
from opendbc.can.parser import get_raw_value
from opendbc.car.common.can_freshness import fresh_values
from opendbc.car.stock_can.profiles import LaneGeometryProfile


class StockLaneGeometry:
  def __init__(self, profile: LaneGeometryProfile, dbc_name: str, bus: int):
    self.profile = profile
    self.parser = CANParser(dbc_name, [], bus)
    # The DBC checks the checksum. Below, distinct counters allow missed
    # frames while preserving the original receipt time of a duplicate.
    self.parser._add_message(profile.message, math.nan, ignore_counter=True)
    self.message = self.parser.dbc.name_to_msg[profile.message]
    self.counter_signal = self.message.sigs[profile.counter_signal]
    self.last_counter = None
    self.received_ns = 0

  def publish(self, state, batches, now_ns: int) -> None:
    profile, msg = self.profile, self.message
    for stamp, frames in batches:
      if not 0 < stamp <= now_ns or stamp < self.received_ns:
        continue
      for address, data, src in frames:
        if src != self.parser.bus or address != msg.address or len(data) != msg.size:
          continue
        counter = get_raw_value(data, self.counter_signal)
        if counter == self.last_counter:
          continue
        if address in self.parser.update([(stamp, [(address, data, src)])]):
          self.last_counter = counter
          self.received_ns = stamp
    values = fresh_values(self.parser, msg.name, msg.address, msg.size, now_ns, profile.max_age_ns)
    if values is None:
      return

    left_quality, right_quality = (int(values[name]) for name in profile.quality_signals)
    sign = 1 if profile.positive_right else -1
    left, right = (sign * values[name] for name in profile.position_signals)
    geometry = state.init("stockLaneGeometry")
    geometry.receivedMonoTime = self.received_ns
    geometry.leftQuality, geometry.rightQuality = left_quality, right_quality
    if left_quality in profile.valid_qualities and -profile.saturation_m < left < 0:
      geometry.leftValid = True
      geometry.leftPositionM = left
    if right_quality in profile.valid_qualities and 0 < right < profile.saturation_m:
      geometry.rightValid = True
      geometry.rightPositionM = right
