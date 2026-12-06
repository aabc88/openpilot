"""Wire a vehicle's optional stock CAN sources into its existing receive path."""

import math

from opendbc.can import CANDefine, CANParser
from opendbc.car import Bus
from opendbc.car.stock_can.display_icons import StockDisplayIcons
from opendbc.car.stock_can.lane_geometry import StockLaneGeometry
from opendbc.car.stock_can.navi_curves import StockNaviCurves, StockNaviCurveTracker
from opendbc.car.stock_can.profiles import StockCanProfile

CURVE_PARAMS_REFRESH_NS = 1_000_000_000


def _read_raw_bool(params, key: str, fallback: bool) -> bool:
  raw = params.get(key)
  if raw in (True, "1", b"1"):
    return True
  if raw in (False, "0", b"0"):
    return False
  return fallback


def _read_raw_int(params, key: str, fallback: int) -> int:
  raw = params.get(key)
  if raw is None or raw == "" or raw == b"":
    return fallback
  try:
    return int(raw.decode("utf-8") if isinstance(raw, bytes) else raw)
  except (AttributeError, TypeError, ValueError):
    return fallback


class StockCanObservations:
  def __init__(self, profile: StockCanProfile, parsers, panda_offset: int, car_state=None):
    self.car_state = car_state
    self._params_checked = False
    self._curve_params = None
    self._curve_params_ns = 0
    self._cached_curve_cfg = (True, 1.0, 30.0, 1.2, 3.0, 0.0, False)
    self.passive_parsers: dict[tuple[int, str], CANParser] = {}

    def shared_input(physical_bus, message):
      # A platform can use more than one DBC on the same physical bus.
      candidates = [p for p in parsers.values() if p is not None and p.bus == physical_bus and message in p.dbc.name_to_msg]
      return next((p for p in candidates if message in p.vl), candidates[0] if candidates else None)

    def input_parser(bus, message, dedicated):
      physical_bus = panda_offset + bus
      source = shared_input(physical_bus, message)
      if not dedicated:
        if source is None:
          raise ValueError(f"No vehicle parser for {message} on bus {physical_bus}")
        return source
      # A new display-only input must not participate in vehicle CAN health or TX discovery.
      dbc_name = (source or parsers[Bus.pt]).dbc_name
      key = (physical_bus, dbc_name)
      if key not in self.passive_parsers:
        self.passive_parsers[key] = CANParser(dbc_name, [], physical_bus)
      parser = self.passive_parsers[key]
      if message not in parser.vl:
        parser._add_message(message, math.nan)
      return parser

    self.icons = None
    if profile.display_icons is not None:
      icons = profile.display_icons
      self.icon_parser = input_parser(icons.bus, icons.message, icons.dedicated_rx)
      self.icons = StockDisplayIcons(icons, self.icon_parser.dbc, CANDefine(self.icon_parser.dbc_name).dv[icons.message])

    self.curves = None
    self.curve_tracker = None
    if profile.navi_curves is not None:
      self.navi_bus = panda_offset + profile.navi_curves.bus
      source = shared_input(self.navi_bus, profile.navi_curves.message) or parsers[Bus.pt]
      self.curves = StockNaviCurves(profile.navi_curves, source.dbc)
      if profile.navi_curves.apply_to_curve_control:
        self.curve_tracker = StockNaviCurveTracker(profile.navi_curves)

    self.hud_lane_parser = None
    if profile.hud_lanes is not None:
      hud = profile.hud_lanes
      self.hud_lane_parser = input_parser(hud.bus, hud.message_name, hud.dedicated_rx)

    self.lane_geometry = None
    if profile.lane_geometry is not None:
      geometry = profile.lane_geometry
      bus = panda_offset + geometry.bus
      source = shared_input(bus, geometry.message) or parsers[Bus.pt]
      self.lane_geometry = StockLaneGeometry(geometry, source.dbc_name, bus)

    # Precompute a single address filter so publish() scans each 100 Hz CAN batch once instead of 3 times.
    self._lane_addr = self.lane_geometry.address if self.lane_geometry is not None else -1
    self._curve_addrs = self.curves.addresses if self.curves is not None else frozenset()
    self._tracker_addrs = self.curve_tracker.context_addresses if self.curve_tracker is not None else frozenset()
    self._navi_bus = self.navi_bus if self.curves is not None else -1
    watch = set(self._curve_addrs) | set(self._tracker_addrs)
    if self._lane_addr >= 0:
      watch.add(self._lane_addr)
    self._watch_addrs = frozenset(watch)
    self._curves_cache_ver = -1
    self._curves_cache_min_ns = 0
    self._curves_cache_max_ns = -1
    self._curves_cache_reader = None

  def _resolve_curve_params(self):
    op_params = getattr(self.car_state, "op_params", None)
    if op_params is not None:
      return op_params
    if not self._params_checked:
      self._params_checked = True
      try:
        from openpilot.common.params import Params
        self._curve_params = Params()
      except Exception:
        self._curve_params = None
    return self._curve_params

  def _curve_control_cfg(self, now_ns: int) -> tuple[bool, float, float, float, float, float, bool]:
    if self._curve_params_ns > 0 and 0 <= now_ns - self._curve_params_ns < CURVE_PARAMS_REFRESH_NS:
      return self._cached_curve_cfg

    cs = self.car_state
    ramp = bool(getattr(cs, "vehicleNaviRampCurveControl", True))
    factor = float(getattr(cs, "vehicleNaviCurveSpeedFactor", 1.0))
    lower = float(getattr(cs, "vehicleNaviCurveLowerLimit", 30.0))
    decel = float(getattr(cs, "vehicleNaviCurveDecelRate", 1.2))
    ctrl_end = float(getattr(cs, "vehicleNaviCurveControlEnd", 3.0))
    start_dist = 0.0
    all_roads = False

    params = self._resolve_curve_params()
    if params is None:
      return ramp, factor, lower, decel, ctrl_end, start_dist, all_roads
    self._curve_params_ns = now_ns
    try:
      enabled = _read_raw_bool(params, "StockNaviCurveEnable", False)
      all_roads = enabled and _read_raw_bool(params, "StockNaviCurveAllRoads", True)
      ramp = _read_raw_bool(params, "StockNaviCurveRampEnable", ramp)
      raw_factor = _read_raw_int(params, "StockNaviCurveSpeedFactor", 0)
      if raw_factor > 0:
        factor = min(1.5, max(0.7, raw_factor * 0.01))
      raw_lower = _read_raw_int(params, "AutoCurveSpeedLowerLimit", 0)
      if raw_lower > 0:
        lower = float(max(10, min(200, raw_lower)))
      raw_decel = _read_raw_int(params, "StockNaviCurveDecelRate", 0)
      if raw_decel > 0:
        decel = min(2.0, max(0.6, raw_decel * 0.01))
      raw_end = _read_raw_int(params, "StockNaviCurveCtrlEnd", -1)
      if raw_end >= 0:
        ctrl_end = float(min(6, max(0, raw_end)))
      raw_start = _read_raw_int(params, "StockNaviCurveStartDist", 0)
      start_dist = 0.0 if raw_start <= 0 else float(min(500, max(50, raw_start)))
    except Exception:
      pass
    self._cached_curve_cfg = (ramp, factor, lower, decel, ctrl_end, start_dist, all_roads)
    return self._cached_curve_cfg

  def publish(self, state, can_packets):
    # panda_runner supplies one unwrapped batch; card supplies a list of batches.
    batches = can_packets if isinstance(can_packets[0], (tuple, list)) else [can_packets]
    now = batches[-1][0]
    if self.passive_parsers:
      for parser in self.passive_parsers.values():
        parser.update(batches)

    tracker = self.curve_tracker
    motion_ok = tracker.prepare_motion(now, state) if tracker is not None else False

    watch = self._watch_addrs
    if watch:
      lane = self.lane_geometry
      lane_addr = self._lane_addr
      curves = self.curves
      curve_addrs = self._curve_addrs
      tracker_addrs = self._tracker_addrs
      navi_bus = self._navi_bus
      for stamp, frames in batches:
        for addr, data, src in frames:
          if addr not in watch:
            continue
          if lane is not None and addr == lane_addr:
            lane.ingest_packet(stamp, addr, data, src, now)
          if curves is not None and addr in curve_addrs:
            curves.ingest_packet(stamp, addr, data, src, navi_bus)
          if tracker is not None and addr in tracker_addrs:
            tracker.ingest_context_packet(stamp, addr, data, src, navi_bus, now)

    if self.lane_geometry is not None:
      self.lane_geometry.publish_state(state, now)
    if self.icons is not None:
      self.icons.publish(state, self.icon_parser, now)
    if self.curves is not None:
      curves = self.curves
      if (curves._version == self._curves_cache_ver and
          self._curves_cache_min_ns <= now <= self._curves_cache_max_ns):
        if self._curves_cache_reader is not None:
          state.stockNaviCurves = self._curves_cache_reader
      else:
        samples = curves.samples(now)
        self._curves_cache_ver = curves._version
        if samples:
          state.stockNaviCurves = samples
          self._curves_cache_reader = state.as_reader().stockNaviCurves if hasattr(state, "as_reader") else None
          # Valid until either time goes before the newest sample or the oldest sample expires.
          self._curves_cache_min_ns = max(s["receivedMonoTime"] for s in samples)
          self._curves_cache_max_ns = min(s["receivedMonoTime"] for s in samples) + curves.profile.max_age_ns
        else:
          self._curves_cache_reader = None
          if not curves.latest:
            self._curves_cache_min_ns = 0
            self._curves_cache_max_ns = 1 << 62
          else:
            self._curves_cache_min_ns = 0
            self._curves_cache_max_ns = -1
      if tracker is not None:
        ramp, factor, lower, decel, ctrl_end, start_dist, all_roads = self._curve_control_cfg(now)
        tracker.finish_update(
          state, curves, now, motion_ok,
          ramp_control_enabled=ramp,
          speed_factor=factor,
          lower_limit=lower,
          decel_rate=decel,
          ctrl_end=ctrl_end,
          start_dist=start_dist,
          all_roads=all_roads,
        )
