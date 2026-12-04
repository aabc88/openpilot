"""K8 stock display objects, as observed on the camera bus."""

from opendbc.car.hyundai.canfd_signals import fresh_values


MESSAGE = "CCNC_0x162"
MAX_AGE_NS = 100_000_000
# Order is the zone index stored in CarState.K8DisplayIcon.
FIELDS = (
  ("FF_DETECT", "FF_DISTANCE", "FF_LATERAL"),
  ("FF_DETECT_ALT", "FF_DISTANCE_ALT", "FF_LATERAL_ALT"),
  ("LF_DETECT", "LF_DETECT_DISTANCE", "LF_DETECT_LATERAL"),
  ("RF_DETECT", "RF_DETECT_DISTANCE", "RF_DETECT_LATERAL"),
  ("LR_DETECT", "LR_DETECT_DISTANCE", "LR_DETECT_LATERAL"),
  ("RR_DETECT", "RR_DETECT_DISTANCE", "RR_DETECT_LATERAL"),
)
SHAPES = {"BOX": "unknown", "CAR": "car", "TRUCK": "truck", "PERSON": "person",
          "BICYCLE": "bicycle", "MOTORCYCLE": "motorcycle", "CONE": "cone"}


class K8DisplayIcons:
  def __init__(self, definitions: dict[str, dict[int, str]]):
    # DBC enum labels include the colour, e.g. WHITE_CAR. HIDDEN has no shape.
    self.kinds = [{code: SHAPES.get(label.rsplit("_", 1)[-1]) for code, label in definitions[tag].items()}
                  for tag, _, _ in FIELDS]
    self.last_payload = None
    self.icons = None

  def publish(self, state, camera, now_ns: int) -> None:
    values = fresh_values(camera, MESSAGE, 0x162, 32, now_ns, MAX_AGE_NS)
    if values is None:
      return

    stamp = camera.ts_nanos[MESSAGE]["FF_DETECT"]
    state.k8DisplayIconMonoTime = stamp
    state.k8DisplayIconAgeMs = (now_ns - stamp) // 1_000_000
    payload = camera.dat[0x162]
    if payload != self.last_payload:
      rows = []
      for zone, (tag, distance, lateral) in enumerate(FIELDS):
        code = int(values[tag])
        kind = self.kinds[zone].get(code)
        if kind is not None:
          rows.append({"zone": zone, "code": code, "kind": kind,
                       "forwardDm": round(values[distance] * 10), "lateralDm": round(values[lateral] * 10)})
      self.last_payload = payload
      self.icons = None
      if rows:
        state.k8DisplayIcons = rows
        # CarState is rebuilt every tick, including between stock frames.
        self.icons = state.as_reader().k8DisplayIcons
    elif self.icons is not None:
      state.k8DisplayIcons = self.icons
