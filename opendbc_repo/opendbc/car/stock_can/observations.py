"""Wire a vehicle's optional stock CAN sources into its existing receive path."""

import math

from opendbc.can import CANDefine, CANParser
from opendbc.car import Bus
from opendbc.car.stock_can.display_icons import StockDisplayIcons
from opendbc.car.stock_can.lane_geometry import StockLaneGeometry
from opendbc.car.stock_can.navi_curves import StockNaviCurves, StockNaviCurveTracker
from opendbc.car.stock_can.profiles import StockCanProfile


class StockCanObservations:
  def __init__(self, profile: StockCanProfile, parsers, panda_offset: int, car_state=None):
    self.car_state = car_state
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

  def publish(self, state, can_packets):
    # panda_runner supplies one unwrapped batch; card supplies a list of batches.
    batches = can_packets if isinstance(can_packets[0], (tuple, list)) else [can_packets]
    now = batches[-1][0]
    for parser in self.passive_parsers.values():
      parser.update(batches)
    if self.lane_geometry is not None:
      self.lane_geometry.publish(state, batches, now)
    if self.icons is not None:
      self.icons.publish(state, self.icon_parser, now)
    if self.curves is not None:
      self.curves.update(batches, self.navi_bus)
      samples = self.curves.samples(now)
      if samples:
        state.stockNaviCurves = samples
      if self.curve_tracker is not None:
        cs = self.car_state
        self.curve_tracker.update(
          state, self.curves, batches, self.navi_bus, now,
          ramp_control_enabled=bool(getattr(cs, "vehicleNaviRampCurveControl", True)),
          speed_factor=float(getattr(cs, "vehicleNaviCurveSpeedFactor", 1.0)),
          lower_limit=float(getattr(cs, "vehicleNaviCurveLowerLimit", 30.0)),
          decel_rate=float(getattr(cs, "vehicleNaviCurveDecelRate", 1.2)),
          ctrl_end=float(getattr(cs, "vehicleNaviCurveControlEnd", 3.0)),
        )
