"""Lane-boundary clamp profiles, keyed by CarParams.carFingerprint.

차종을 추가할 때는 등록된 fingerprint와 해당 차량의 거리·강도만 표에 넣는다.
거리는 주행 경로 중심에서 경계까지의 cm이며, 조향 강도 10은 1배다.
"""

from dataclasses import dataclass


@dataclass(frozen=True)
class ClampProfile:
  lane_cm: int
  edge_cm: int
  steer_gain_tenths: int
  # Compare the model line with the stock camera before applying its clearance margin.
  check_boundary_context: bool = False


VEHICLE_PROFILES: dict[str, ClampProfile] = {
  "KIA_K8_HEV_PE": ClampProfile(lane_cm=135, edge_cm=115, steer_gain_tenths=10, check_boundary_context=True),
}
