"""Apply a vehicle's camera lane markings to its existing ccNC display message."""

from opendbc.car.common.can_freshness import fresh_values
from opendbc.car.stock_can.profiles import HudLaneProfile


def apply_stock_hud_lane_styles(values, state, camera_bus, now_nanos, profile: HudLaneProfile):
  if now_nanos is None or not state.out.canValid:
    return

  # CAM is physical channel 2 on the vehicle Panda. ECAN and ACAN can swap roles.
  stock_can = getattr(state, "stock_can", None)
  parser = stock_can.hud_lane_parser if stock_can is not None else None
  if parser is None or parser.bus != camera_bus - 2 + profile.bus:
    return
  message = parser.dbc.name_to_msg.get(profile.message_name)
  if message is None:
    return
  lanes = fresh_values(parser, message.name, message.address, message.size, now_nanos, profile.max_age_ns)
  if lanes is None:
    return
  styles = dict(profile.dashed_styles)
  for side in ("LEFT", "RIGHT"):
    field = "LANELINE_" + side
    color = values[field]
    # The existing ccNC formatter reserves all but white (2) and green (6) for other states.
    if (color in (2, 6) and lanes.get(side + "_LANE_COLOR") in profile.paint_colors
        and lanes.get(side + "_LANE_LINE") in profile.confidence_levels and lanes.get(side + "_LANE_TYPE") in profile.dashed_types):
      values[field] = styles.get(color, color)
