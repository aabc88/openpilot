"""Near-vehicle stock lane boundaries from a receive-only CAN parser."""

import math

from opendbc.can import CANParser
from opendbc.can.parser import get_raw_value
from opendbc.car.stock_can.profiles import LaneGeometryProfile


class StockLaneGeometry:
  def __init__(self, profile: LaneGeometryProfile, dbc_name: str, bus: int):
    self.profile = profile
    self.parser = CANParser(dbc_name, [], bus)
    # The DBC checks the checksum. Below, distinct counters allow missed
    # frames while preserving the original receipt time of a duplicate.
    self.parser._add_message(profile.message, math.nan, ignore_counter=True)
    self.message = self.parser.dbc.name_to_msg[profile.message]
    self.bus = bus
    self.address = self.message.address
    self.size = self.message.size
    self.counter_signal = self.message.sigs[profile.counter_signal]
    self.last_counter = None
    self.received_ns = 0
    self._cached_fields = None
    self._cached_reader = None

  def _decode_fields(self):
    profile = self.profile
    values = self.parser.vl[self.message.name]
    left_quality, right_quality = (int(values[name]) for name in profile.quality_signals)
    sign = 1 if profile.positive_right else -1
    left, right = (sign * values[name] for name in profile.position_signals)
    has_shape = profile.heading_signals is not None and profile.curvature_signals is not None
    if has_shape:
      left_heading, right_heading = (sign * values[name] for name in profile.heading_signals)
      left_curvature, right_curvature = (sign * values[name] for name in profile.curvature_signals)
    else:
      left_heading = right_heading = left_curvature = right_curvature = 0.0
    left_valid = left_quality in profile.valid_qualities and -profile.saturation_m < left < 0
    left_shape_valid = bool(
      left_valid and has_shape and math.isfinite(left_heading) and math.isfinite(left_curvature)
      and abs(left_heading) < profile.heading_saturation_rad
      and abs(left_curvature) < profile.curvature_saturation_inv_m
    )
    right_valid = right_quality in profile.valid_qualities and 0 < right < profile.saturation_m
    right_shape_valid = bool(
      right_valid and has_shape and math.isfinite(right_heading) and math.isfinite(right_curvature)
      and abs(right_heading) < profile.heading_saturation_rad
      and abs(right_curvature) < profile.curvature_saturation_inv_m
    )
    return (
      self.received_ns, left_quality, right_quality,
      left_valid, left, left_shape_valid, left_heading, left_curvature,
      right_valid, right, right_shape_valid, right_heading, right_curvature,
    )

  def ingest_packet(self, stamp: int, address: int, data: bytes, src: int, now_ns: int) -> None:
    if src != self.bus or address != self.address or len(data) != self.size:
      return
    if not 0 < stamp <= now_ns or stamp < self.received_ns:
      return
    counter = get_raw_value(data, self.counter_signal)
    if counter == self.last_counter:
      return
    if address in self.parser.update([(stamp, [(address, data, src)])]):
      self.last_counter = counter
      self.received_ns = stamp
      self._cached_fields = self._decode_fields()
      self._cached_reader = None

  def publish_state(self, state, now_ns: int) -> None:
    fields = self._cached_fields
    if fields is None or not 0 <= now_ns - self.received_ns <= self.profile.max_age_ns:
      return
    if self._cached_reader is not None:
      state.stockLaneGeometry = self._cached_reader
      return

    (
      received_ns, left_quality, right_quality,
      left_valid, left, left_shape_valid, left_heading, left_curvature,
      right_valid, right, right_shape_valid, right_heading, right_curvature,
    ) = fields
    geometry = state.init("stockLaneGeometry")
    geometry.receivedMonoTime = received_ns
    geometry.leftQuality, geometry.rightQuality = left_quality, right_quality
    if left_valid:
      geometry.leftValid = True
      geometry.leftPositionM = left
      if left_shape_valid:
        geometry.leftHeadingRad = left_heading
        geometry.leftCurvatureInvM = left_curvature
        geometry.leftShapeValid = True
    if right_valid:
      geometry.rightValid = True
      geometry.rightPositionM = right
      if right_shape_valid:
        geometry.rightHeadingRad = right_heading
        geometry.rightCurvatureInvM = right_curvature
        geometry.rightShapeValid = True
    if hasattr(state, "as_reader"):
      self._cached_reader = state.as_reader().stockLaneGeometry

  def publish(self, state, batches, now_ns: int) -> None:
    bus, addr, size = self.bus, self.address, self.size
    for stamp, frames in batches:
      if not 0 < stamp <= now_ns or stamp < self.received_ns:
        continue
      for address, data, src in frames:
        if src == bus and address == addr and len(data) == size:
          self.ingest_packet(stamp, address, data, src, now_ns)
    self.publish_state(state, now_ns)
