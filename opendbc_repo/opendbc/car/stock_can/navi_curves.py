"""Recently received stock-navigation PROSHORT curvature profiles, one per source."""

from opendbc.can.dbc import DBC
from opendbc.can.parser import get_raw_value
from opendbc.car.can_definitions import CanData
from opendbc.car.stock_can.profiles import NaviCurveProfile


class StockNaviCurves:
  def __init__(self, profile: NaviCurveProfile, dbc: DBC):
    self.profile = profile
    self.message = dbc.name_to_msg[profile.message]
    self.addresses = {address for address, _ in profile.sources}
    self.last_frame: dict[tuple[int, int], tuple[int, bytes]] = {}
    self.latest: dict[tuple[int, int], dict[str, float | int]] = {}

  def update(self, can_packets: list[tuple[int, list[CanData]]], bus: int) -> None:
    for timestamp, frames in can_packets:
      for address, data, src in frames:
        if src == bus and address in self.addresses and len(data) == self.message.size:
          self._read_profile(timestamp, address, data)

  def _read_profile(self, timestamp: int, address: int, data: bytes) -> None:
    sigs = self.message.sigs
    path = get_raw_value(data, sigs["PROSHORT_PATH_INDEX"])
    source = (address, path)
    if get_raw_value(data, sigs["PROSHORT_PROFILE_TYPE"]) != 1 or source not in self.profile.sources:
      return

    previous = self.last_frame.get(source)
    if timestamp <= 0 or (previous is not None and timestamp < previous[0]):
      return
    # Anchor the burst to its first copy. A later broadcast may report the same profile again.
    if previous is not None and data == previous[1] and timestamp - previous[0] <= self.profile.copy_window_ns:
      return
    self.last_frame[source] = (timestamp, data)

    offset = get_raw_value(data, sigs["PROSHORT_OFFSET"])
    span = self.profile.span_scale_m * get_raw_value(data, sigs["PROSHORT_DISTANCE"])
    code = get_raw_value(data, sigs["PROSHORT_VALUE_0"])
    signed_radius = self.profile.radius_scale_m * (code - self.profile.radius_center)
    if (offset > self.profile.max_offset_m or not self.profile.min_span_m <= span <= self.profile.max_span_m
        or not 0 < code < 1023 or signed_radius == 0 or abs(signed_radius) < self.profile.min_radius_m):
      self.latest.pop(source, None)
      return

    self.latest[source] = {
      "sourceCanId": address, "pathIndex": path, "receivedMonoTime": timestamp,
      "offsetAtRxM": offset, "spanM": span, "radiusCode": code,
      "curvatureInvM": 1.0 / signed_radius, "radiusM": abs(signed_radius),
    }

  def samples(self, now_ns: int) -> list[dict[str, float | int]]:
    """Offset is the map offset at reception; neither profile identifies the driver's selected route."""
    return [self.latest[source] for source in self.profile.sources if source in self.latest
            and 0 <= now_ns - self.latest[source]["receivedMonoTime"] <= self.profile.max_age_ns]
