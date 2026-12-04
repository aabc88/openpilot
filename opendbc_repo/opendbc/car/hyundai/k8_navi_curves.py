"""Recently received K8 HEV stock-navigation map profiles, one per source."""

from opendbc.can.dbc import DBC as CanDatabase
from opendbc.can.parser import get_raw_value
from opendbc.car import Bus
from opendbc.car.can_definitions import CanData
from opendbc.car.hyundai.values import CAR, DBC


PROFILE_PATHS = {0x4BA: 8, 0x4DC: 9}
COPY_WINDOW_NS = 200_000_000
FRESHNESS_NS = 2_000_000_000


class K8StockNaviCurves:
  def __init__(self):
    # Both addresses use the existing PROSHORT layout in K8 recordings.
    self.profile = CanDatabase(DBC[CAR.KIA_K8_HEV_1ST_GEN][Bus.pt]).name_to_msg["NEW_MSG_4BA"]
    self.last_frame: dict[int, tuple[int, bytes]] = {}
    self.latest: dict[int, dict[str, float | int]] = {}

  def update(self, can_packets: list[tuple[int, list[CanData]]], bus: int) -> None:
    for timestamp, frames in can_packets:
      for address, data, src in frames:
        if src == bus and address in PROFILE_PATHS and len(data) == self.profile.size:
          self._read_profile(timestamp, address, data)

  def _read_profile(self, timestamp: int, address: int, data: bytes) -> None:
    sigs = self.profile.sigs
    path = PROFILE_PATHS[address]
    if get_raw_value(data, sigs["PROSHORT_PROFILE_TYPE"]) != 1 or get_raw_value(data, sigs["PROSHORT_PATH_INDEX"]) != path:
      return

    previous = self.last_frame.get(address)
    if timestamp <= 0 or (previous is not None and timestamp < previous[0]):
      return
    # Anchor the burst to its first copy. A later broadcast may report the same profile again.
    if previous is not None and data == previous[1] and timestamp - previous[0] <= COPY_WINDOW_NS:
      return
    self.last_frame[address] = (timestamp, data)

    offset = get_raw_value(data, sigs["PROSHORT_OFFSET"])
    span = 2 * get_raw_value(data, sigs["PROSHORT_DISTANCE"])  # K8 logs use 2 m per span unit.
    code = get_raw_value(data, sigs["PROSHORT_VALUE_0"])
    # Empirical K8 calibration, in metres. Higher codes indicate a left curve.
    signed_radius = 3.8 * (code - 511)
    # Publish estimates only in the range used for the K8 log comparison.
    if offset > 2500 or not 10 <= span <= 500 or not 0 < code < 1023 or abs(signed_radius) < 25:
      self.latest.pop(address, None)
      return

    self.latest[address] = {
      "sourceCanId": address, "pathIndex": path, "receivedMonoTime": timestamp,
      "offsetAtRxM": offset, "spanM": span, "radiusCode": code,
      "curvatureInvM": 1.0 / signed_radius, "radiusM": abs(signed_radius),
    }

  def samples(self, now_ns: int) -> list[dict[str, float | int]]:
    """Offset is the map offset at reception; neither profile identifies the driver's selected route."""
    return [self.latest[address] for address in PROFILE_PATHS if address in self.latest
            and 0 <= now_ns - self.latest[address]["receivedMonoTime"] <= FRESHNESS_NS]
