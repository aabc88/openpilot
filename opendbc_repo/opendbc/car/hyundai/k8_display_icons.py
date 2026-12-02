"""Read stock CCNC display icons from frames already accepted on the camera bus."""

MESSAGE = "CCNC_0x162"
MAX_AGE_NS = 100_000_000
FIELDS = (
  ("FF_DETECT", "FF_DISTANCE", "FF_LATERAL"),
  ("FF_DETECT_ALT", "FF_DISTANCE_ALT", "FF_LATERAL_ALT"),
  ("LF_DETECT", "LF_DETECT_DISTANCE", "LF_DETECT_LATERAL"),
  ("RF_DETECT", "RF_DETECT_DISTANCE", "RF_DETECT_LATERAL"),
  ("LR_DETECT", "LR_DETECT_DISTANCE", "LR_DETECT_LATERAL"),
  ("RR_DETECT", "RR_DETECT_DISTANCE", "RR_DETECT_LATERAL"),
)
KINDS = ("unknown", "car", "truck", "person", "bicycle", "motorcycle", "cone")


def k8_display_icon_kind(zone: int, code: int) -> str | None:
  # Each colour pair is one shape. Unlike the other zones, FF_ALT only
  # defines a box (1/2) and cone (3/4).
  if not 0 <= zone < len(FIELDS) or not 1 <= code <= (4 if zone == 1 else 14):
    return None
  if zone == 1 and code >= 3:
    return "cone"
  return KINDS[(code - 1) // 2]


class K8DisplayIcons:
  def __init__(self):
    self.stamp = 0
    self.icons = None

  def publish(self, state, camera, now_ns: int) -> None:
    stamp = camera.ts_nanos.get(MESSAGE, {}).get("FF_DETECT", 0)
    age = now_ns - stamp
    if stamp <= 0 or not 0 <= age <= MAX_AGE_NS or len(camera.dat.get(0x162, b"")) != 32:
      return

    state.k8DisplayIconMonoTime = stamp
    state.k8DisplayIconAgeMs = age // 1_000_000
    if stamp == self.stamp:
      if self.icons is not None:
        state.k8DisplayIcons = self.icons
      return

    values = camera.vl[MESSAGE]
    icons = []
    for zone, (tag, dist, offset) in enumerate(FIELDS):
      code = int(values[tag])
      kind = k8_display_icon_kind(zone, code)
      if kind is not None:
        icons.append({"zone": zone, "code": code, "kind": kind,
                      "forwardDm": round(values[dist] * 10), "lateralDm": round(values[offset] * 10)})
    self.stamp = stamp
    self.icons = None
    if icons:
      state.k8DisplayIcons = icons
      # card emits faster than this stock message. Keep an immutable list
      # reader so subsequent control ticks only need a native list copy.
      self.icons = state.as_reader().k8DisplayIcons
