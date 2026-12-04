"""Stock camera lane styles for the K8 HEV's existing ccNC display message."""

from opendbc.car.hyundai.canfd_signals import fresh_values


# 0x362 arrives about every 50 ms in K8 recordings.
MAX_AGE_NS = 150_000_000
# White and green dashed styles used by ccNC. Windshield rendering is hardware dependent.
DASHED_STYLES = {2: 8, 6: 10}


def apply_k8_hud_lane_styles(values, state, camera_bus, now_nanos):
  if now_nanos is None or not state.out.canValid:
    return

  # K8 recordings carry the lane camera on physical channel 1 of the vehicle Panda.
  # The Hyundai harness configuration determines whether this is called ACAN or ECAN.
  for parser in (getattr(state, "cp_alt", None), getattr(state, "cp", None)):
    if parser is not None and parser.bus == camera_bus - 1:
      lanes = fresh_values(parser, "CAM_0x362", 0x362, 32, now_nanos, MAX_AGE_NS)
      if lanes is None:
        return
      for side in ("LEFT", "RIGHT"):
        field = "LANELINE_" + side
        if (values[field] in DASHED_STYLES and lanes[side + "_LANE_COLOR"] in (1, 2, 3)
            and lanes[side + "_LANE_LINE"] in (2, 3) and lanes[side + "_LANE_TYPE"] in (0, 5)):
          values[field] = DASHED_STYLES[values[field]]
      return
