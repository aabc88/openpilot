"""K8 순정 내비 ADASIS ATC 그림자 모드.

0x4BF 스텁으로 교차로 회전·분기 예고를 재구성해 판단만 기록한다.
실제 조향·속도 제어에는 연결하지 않으며, 기존 xTurnInfo/xDistToTurn도
덮어쓰지 않는다. 목적지 길안내 중인 calc_bit=1 후보만 ready로 본다.
MPP(calc_bit=0) 후보는 기록만 하고 ATC 후보로 승격하지 않는다.
"""
from dataclasses import dataclass


@dataclass
class AtcShadowCandidate:
  kind: str
  x_turn_info: int
  direction: str
  confidence: str
  calc_bit: bool
  ready: bool
  angle: float
  lane: int
  target_distance: float
  updates: int = 1
  last_phase: str = ""

  def remaining(self, total_distance):
    return self.target_distance - total_distance

  def phase(self, total_distance):
    remaining = self.remaining(total_distance)
    if not self.ready:
      return "mpp-record-only"
    if remaining > 350.0:
      return "prepare"
    if remaining > 60.0:
      return f"atc-{self.direction}"
    if remaining >= -30.0:
      return f"turn-{self.direction}"
    return "expired"

  def describe(self, total_distance, event):
    return (f"K8AtcShadow {event}: kind={self.kind} xTurnInfo={self.x_turn_info} "
            f"dir={self.direction} remaining={self.remaining(total_distance):.1f}m "
            f"angle={self.angle:.1f} calc_bit={int(self.calc_bit)} ready={int(self.ready)} "
            f"confidence={self.confidence} lane=0x{self.lane:02x} phase={self.phase(total_distance)}")


def classify_atc_shadow_stub(values):
  """DBC로 풀린 0x4BF 값을 그림자 후보로 분류한다. 후보가 아니면 None."""
  offset = int(values.get("STUB_OFFSET", 8191))
  path_index = int(values.get("STUB_PATH_INDEX", 63))
  if path_index != 8 or not 0 <= offset <= 2500:
    return None

  spf = int(values.get("STUB_SUB_PATH_FLAGS", 0))
  btype = int(values.get("STUB_BRANCH_TYPE", 0xff))
  rattr = int(values.get("STUB_ROAD_ATTR", 0))
  angle = float(values.get("STUB_TURN_ANGLE", 0.0))
  calc_bit = bool(rattr & 0x08)
  common = {
    "direction": "left" if angle < 0 else "right",
    "calc_bit": calc_bit,
    "angle": angle,
    "lane": int(values.get("STUB_LANE_FOW", 0)),
    "offset": offset,
  }

  if spf == 0 and btype == 169 and abs(angle) >= 45.0:
    return {**common, "kind": "turn", "x_turn_info": 1 if angle < 0 else 2,
            "confidence": "high" if abs(angle) >= 70.0 else "medium", "ready": calc_bit}
  if spf == 1 and btype == 73 and 0.0 < abs(angle) <= 60.0:
    return {**common, "kind": "fork", "x_turn_info": 3 if angle < 0 else 4,
            "confidence": "medium", "ready": calc_bit}
  if spf == 1 and btype in (1, 25):
    # 합류·기타 분기는 각도 부호만으로 ATC 방향을 확정하지 않는다.
    return {**common, "kind": "junction", "x_turn_info": -1,
            "confidence": "low", "ready": False}
  return None


class AtcShadowTracker:
  """가장 가까운 후보 하나를 래치하고 로그로 남길 이벤트만 반환한다."""

  def __init__(self, refresh_tolerance_m=40.0, expire_after_m=-30.0):
    self.candidate = None
    self.refresh_tolerance_m = refresh_tolerance_m
    self.expire_after_m = expire_after_m

  def clear(self):
    self.candidate = None

  def observe(self, values, total_distance):
    """새 스텁을 반영하고, 래치·교체 때만 로그 문자열을 반환한다."""
    classified = classify_atc_shadow_stub(values)
    if classified is None:
      return None

    candidate = self.candidate
    if candidate is not None:
      remaining = candidate.remaining(total_distance)
      same = (candidate.kind == classified["kind"] and
              candidate.direction == classified["direction"] and
              candidate.calc_bit == classified["calc_bit"] and
              abs(classified["offset"] - remaining) <= max(self.refresh_tolerance_m, abs(remaining) * 0.15))
      if same:
        candidate.target_distance = total_distance + classified["offset"]
        candidate.angle = classified["angle"]
        candidate.lane = classified["lane"]
        candidate.updates += 1
        return None
      # 더 먼 후보는 가까운 래치를 밀어내지 않는다.
      if classified["offset"] > remaining + self.refresh_tolerance_m:
        return None

    self.candidate = AtcShadowCandidate(
      kind=classified["kind"], x_turn_info=classified["x_turn_info"],
      direction=classified["direction"], confidence=classified["confidence"],
      calc_bit=classified["calc_bit"], ready=classified["ready"],
      angle=classified["angle"], lane=classified["lane"],
      target_distance=total_distance + classified["offset"],
    )
    self.candidate.last_phase = self.candidate.phase(total_distance)
    return self.candidate.describe(total_distance, "latched")

  def advance(self, total_distance):
    """주행거리 기준으로 단계 전이와 만료를 확인한다."""
    candidate = self.candidate
    if candidate is None:
      return None
    if candidate.remaining(total_distance) < self.expire_after_m:
      message = candidate.describe(total_distance, "expired")
      self.candidate = None
      return message
    phase = candidate.phase(total_distance)
    if phase != candidate.last_phase:
      candidate.last_phase = phase
      return candidate.describe(total_distance, "phase")
    return None
