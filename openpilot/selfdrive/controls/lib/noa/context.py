"""Vehicle-agnostic context extraction for modular NOA/NOD inputs."""
from __future__ import annotations

import math
from typing import Any, Optional, Tuple

from openpilot.selfdrive.controls.lib.noa.config import NoaConfig
from openpilot.selfdrive.controls.lib.noa.profiles import DEFAULT_NOA_PROFILE, NoaVehicleProfile
from openpilot.selfdrive.controls.lib.noa.types import NoaInputs, NoaSensorSnapshot

try:
  from capnp.lib.capnp import _DynamicStructBuilder, _DynamicStructReader
  _CAPNP_STRUCT_TYPES: Tuple[type, ...] = (_DynamicStructReader, _DynamicStructBuilder)
except Exception:
  _CAPNP_STRUCT_TYPES = ()


def _safe_get(obj: Any, field: str, default: Any = None) -> Any:
  """Read an optional field without triggering pycapnp's ~730 us C++ KjException."""
  if obj is None:
    return default
  if _CAPNP_STRUCT_TYPES and isinstance(obj, _CAPNP_STRUCT_TYPES):
    if field not in obj.schema.fieldnames:
      return default
    return getattr(obj, field)
  return getattr(obj, field, default)


def _finite(val: Any, default: float = 0.0) -> float:
  if type(val) in (float, int):
    f = float(val)
    return f if math.isfinite(f) else default
  try:
    f = float(val)
    return f if math.isfinite(f) else default
  except (TypeError, ValueError):
    return default


def resolve_cruise_set_speed_ms(
    carstate: Any,
    v_ego_ms: float,
    profile: NoaVehicleProfile = DEFAULT_NOA_PROFILE,
) -> Tuple[float, bool]:
  """Return (v_cruise_set_ms, is_valid_set_speed) across openpilot & stock-SCC cars.

  On openpilot-longitudinal Hyundai/Kia CAN-FD (such as K8 PE),
  carState.cruiseState.speedCluster is 0.0 while carState.vCruise holds the
  driver's set speed in km/h (with >= 250 representing unset).
  """
  cfg = profile.config
  if carstate is None:
    return max(v_ego_ms, 0.0), False

  if profile.prefer_carstate_vcruise_kph:
    v_cruise_kph = _finite(getattr(carstate, "vCruise", 0.0), 0.0)
    if 1.0 < v_cruise_kph < cfg.cruise_unset_kph:
      return v_cruise_kph / 3.6, True

  cruise_st = getattr(carstate, "cruiseState", None)
  if cruise_st is not None:
    for field_name in ("speedCluster", "speed"):
      spd_ms = _finite(getattr(cruise_st, field_name, 0.0), 0.0)
      if 1.0 < spd_ms < (cfg.cruise_unset_kph / 3.6):
        return spd_ms, True

  v_cruise_kph = _finite(getattr(carstate, "vCruise", 0.0), 0.0)
  if 1.0 < v_cruise_kph < cfg.cruise_unset_kph:
    return v_cruise_kph / 3.6, True

  return max(v_ego_ms, 0.0), False


def decode_lane_line_restrictions(
    carstate: Any,
    cfg: NoaConfig,
) -> Tuple[bool, bool, bool, bool]:
  """Decode (left_solid, right_solid, left_yellow, right_yellow) from carState lane codes.

  openpilot Hyundai/Kia convention: code = 10 * color + type, where type in
  dashed_lane_type_codes (default 0, 5) is dashed and color == yellow_lane_color_code
  (default 2) is yellow. Raw code == 0 means unseen/unknown (never blocks).
  """
  if carstate is None:
    return False, False, False, False

  def _side(raw_val: int) -> Tuple[bool, bool]:
    if raw_val <= 0:
      return False, False
    color = raw_val // 10
    ltype = raw_val % 10
    is_yellow = (color == cfg.yellow_lane_color_code)
    is_solid = (ltype not in cfg.dashed_lane_type_codes)
    return is_solid, is_yellow

  l_solid, l_yellow = _side(int(getattr(carstate, "leftLaneLine", 0)))
  r_solid, r_yellow = _side(int(getattr(carstate, "rightLaneLine", 0)))
  return l_solid, r_solid, l_yellow, r_yellow


def extract_navigation_turn(
    carrot_man: Any,
    profile: NoaVehicleProfile = DEFAULT_NOA_PROFILE,
) -> Tuple[str, float, bool]:
  """Return (turn_type, dist_to_turn_m, nav_active) from CarrotMan + stock junction."""
  if carrot_man is None:
    return "none", 0.0, False

  x_turn_info = int(getattr(carrot_man, "xTurnInfo", -1))
  dist_to_turn = _finite(getattr(carrot_man, "xDistToTurn", 0.0), 0.0)
  turn_type = {
      1: "left",
      2: "right",
      3: "exit_left",
      4: "exit_right",
  }.get(x_turn_info, "none")

  if turn_type == "none" and profile.use_stock_navi_junction:
    j_type = int(getattr(carrot_man, "vehicleNaviJunctionType", 0))
    j_side = int(getattr(carrot_man, "vehicleNaviJunctionSide", 0))
    j_dist = _finite(getattr(carrot_man, "vehicleNaviJunctionDistance", 0.0), 0.0)
    if j_type == 1 and j_dist > 0.0 and j_side in (1, 2):
      turn_type = "exit_left" if j_side == 1 else "exit_right"
      dist_to_turn = j_dist

  nav_active = bool(
      getattr(carrot_man, "externalRouteActive", False)
      or int(getattr(carrot_man, "activeCarrot", 0)) > 1
      or (turn_type != "none" and dist_to_turn > 0.0)
  )
  return turn_type, dist_to_turn, nav_active


def classify_road_category(
    carrot_man: Any,
    carstate: Any,
    road_ctx: Optional[int],
    cfg: NoaConfig,
) -> Tuple[int, bool]:
  """Return (road_cate, oem_highway).

  road_cate: 0=highway, 1=expressway, >=2=arterial/city.
  Uses carrot_serv shared road_cate first, then stock-navi highway/junction/speed-limit cues.
  """
  if road_ctx is not None and 0 <= int(road_ctx) < 8:
    rc = int(road_ctx)
    return rc, (rc <= 1)

  road_limit_kph = int(getattr(carrot_man, "nRoadLimitSpeed", 0)) if carrot_man is not None else 0
  road_name = str(getattr(carrot_man, "szPosRoadName", "") or "") if carrot_man is not None else ""
  stock_junc = int(getattr(carrot_man, "vehicleNaviJunctionType", 0)) == 1 if carrot_man is not None else False
  # Stock navi highway cue (uses _safe_get to avoid pycapnp KjException on optional fields)
  stock_hwy_curve = False
  if carstate is not None:
    if bool(_safe_get(carstate, "highway", False)):
      stock_hwy_curve = True
    else:
      curves = _safe_get(carstate, "stockNaviCurves", None)
      if curves:
        for curve in curves:
          if int(_safe_get(curve, "linkClass", 0)) in (1, 2):
            stock_hwy_curve = True
            break
          # Stop after first item if schema has no linkClass field
          if _CAPNP_STRUCT_TYPES and isinstance(curve, _CAPNP_STRUCT_TYPES) and "linkClass" not in curve.schema.fieldnames:
            break

  name_upper = road_name.upper()
  name_is_hwy = any(tok.upper() in name_upper for tok in cfg.highway_road_name_tokens)
  if stock_hwy_curve or stock_junc or road_limit_kph >= cfg.highway_speed_limit_kph or name_is_hwy:
    return 0, True

  return 2, False


def build_noa_inputs(
    *,
    now_s: float,
    carstate: Any,
    lateral_active: bool,
    lane_change_state_str: str,
    manual_lane_change_active: bool,
    carrot_man: Any,
    radar_state: Any,
    sensors: NoaSensorSnapshot,
    road_ctx: Optional[int] = None,
    profile: NoaVehicleProfile = DEFAULT_NOA_PROFILE,
    left_blinker_override: Optional[bool] = None,
    right_blinker_override: Optional[bool] = None,
    driver_blinker_override: bool = False,
    lane_change_prob: float = 0.0,
    lane_crossed_since_s: float = -1.0,
) -> NoaInputs:
  cfg = profile.config
  v_ego_ms = _finite(getattr(carstate, "vEgo", 0.0), 0.0)
  v_cruise_ms, _ = resolve_cruise_set_speed_ms(carstate, v_ego_ms, profile)
  turn_type, dist_to_turn_m, nav_active = extract_navigation_turn(carrot_man, profile)
  road_cate, oem_highway = classify_road_category(carrot_man, carstate, road_ctx, cfg)
  l_solid, r_solid, l_yellow, r_yellow = decode_lane_line_restrictions(carstate, cfg)

  lead_one = getattr(radar_state, "leadOne", None) if radar_state is not None else None
  lead_present = bool(getattr(lead_one, "status", False))
  lead_dist = _finite(getattr(lead_one, "dRel", 200.0), 200.0) if lead_present else 200.0
  lead_v = _finite(getattr(lead_one, "vLeadK", getattr(lead_one, "vLead", v_ego_ms)), v_ego_ms) if lead_present else v_ego_ms

  e2e_stop_active = int(getattr(carrot_man, "trafficState", 0)) == 1 if carrot_man is not None else False
  left_blk = bool(getattr(carstate, "leftBlinker", False)) if left_blinker_override is None else bool(left_blinker_override)
  right_blk = bool(getattr(carstate, "rightBlinker", False)) if right_blinker_override is None else bool(right_blinker_override)

  return NoaInputs(
      now_s=now_s,
      v_ego_ms=v_ego_ms,
      v_cruise_set_ms=v_cruise_ms,
      lat_active=bool(lateral_active),
      steering_pressed=bool(getattr(carstate, "steeringPressed", False)),
      left_blinker=left_blk,
      right_blinker=right_blk,
      left_blindspot=bool(getattr(carstate, "leftBlindspot", False)),
      right_blindspot=bool(getattr(carstate, "rightBlindspot", False)),
      lane_change_state=lane_change_state_str,
      manual_lane_change_active=bool(manual_lane_change_active),
      road_cate=road_cate,
      oem_highway=oem_highway,
      nav_active=nav_active,
      dist_to_turn_m=dist_to_turn_m,
      turn_type=turn_type,
      e2e_stop_active=e2e_stop_active,
      lead_present=lead_present,
      lead_dist_m=lead_dist,
      lead_v_ms=lead_v,
      left_line_solid=l_solid,
      right_line_solid=r_solid,
      left_line_yellow=l_yellow,
      right_line_yellow=r_yellow,
      driver_blinker_override=bool(driver_blinker_override),
      lane_change_prob=_finite(lane_change_prob, 0.0),
      lane_crossed_since_s=_finite(lane_crossed_since_s, -1.0),
      sensors=sensors,
  )
