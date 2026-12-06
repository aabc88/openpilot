"""Universal NOA/NOD <-> ATC / external-NOO mutual exclusion and rate-limited IPC."""
from __future__ import annotations

import json
import math
import os
import time
from dataclasses import dataclass
from enum import Enum
from pathlib import Path
from typing import Any, Dict, Optional

JETLINK_STATUS_PATH = Path("/dev/shm/carrot-jetlink-model.json")
JETLINK_STALE_SEC = 2.5

NOA_SHARED_STATE_PATH = Path("/dev/shm/carrot-noa-state.json")
NOA_SHARED_STALE_SEC = 1.0

ROAD_CONTEXT_PATH = Path("/dev/shm/carrot-road-context.json")
ROAD_CONTEXT_STALE_SEC = 3.0

KEY_ATC = "AutoTurnControl"
KEY_NOA = "NoaHighwayEnabled"
KEY_OVERTAKE_RETURN = "NoaOvertakeReturn"
KEY_NOD = "NoaCityExperimental"
KEY_NAV_MAP_MODE = "NoaNavMapMode"
KEY_DRY_RUN = "NoaDryRun"
KEY_USB_GPU = "UsbGpuActive"

NOA_KEYS = (KEY_NOA, KEY_NOD)


class ActiveDriveOwner(Enum):
  NONE = "NONE"
  NOA_NOD = "NOA_NOD"
  ATC = "ATC"
  NAV_MODEL_NOO = "NAV_MODEL_NOO"


@dataclass(frozen=True)
class JetlinkStatus:
  active: bool = False
  nav_model: bool = False
  is_fresh: bool = False


@dataclass(frozen=True)
class ArbiterDecision:
  owner: ActiveDriveOwner
  allow_noa: bool
  allow_nod: bool
  allow_atc: bool
  allow_mapsd_noo_demand: bool
  mask_nav_model_inputs: bool
  reason: str


def _as_int(val: Any, default: int = 0) -> int:
  if isinstance(val, bool):
    return 1 if val else 0
  try:
    return int(float(str(val).strip()))
  except (ValueError, TypeError):
    return default


def _as_bool(val: Any) -> bool:
  if isinstance(val, bool):
    return val
  if isinstance(val, (int, float)):
    return val != 0
  return str(val).strip().lower() in ("1", "true", "yes", "on")


def safe_get_bool(params: Any, key: str, default: bool = False) -> bool:
  if params is None:
    return default
  try:
    return bool(params.get_bool(key))
  except Exception:
    try:
      raw = params.get(key)
      if raw is None:
        return default
      if isinstance(raw, (bytes, bytearray)):
        raw = raw.decode("utf-8", errors="ignore")
      return _as_bool(raw)
    except Exception:
      return default


def is_noa_or_nod_enabled(params: Any) -> bool:
  return safe_get_bool(params, KEY_NOA, False) or safe_get_bool(params, KEY_NOD, False)


def is_noa_hybrid_nav_map_enabled(params: Any) -> bool:
  return is_noa_or_nod_enabled(params) and safe_get_bool(params, KEY_NAV_MAP_MODE, False)


def should_mask_nav_map_for_noa(params: Any) -> bool:
  return is_noa_or_nod_enabled(params) and not safe_get_bool(params, KEY_NAV_MAP_MODE, False)


def read_jetlink_status(
    status_path: Path = JETLINK_STATUS_PATH,
    now_monotonic: Optional[float] = None,
    stale_sec: float = JETLINK_STALE_SEC,
) -> JetlinkStatus:
  try:
    raw = json.loads(status_path.read_text(encoding="utf-8"))
    if not isinstance(raw, dict):
      return JetlinkStatus()
    updated = raw.get("updated")
    if type(updated) not in (int, float) or not math.isfinite(updated):
      return JetlinkStatus()
    now = time.monotonic() if now_monotonic is None else now_monotonic
    age = now - float(updated)
    if age < 0.0 or age >= stale_sec:
      return JetlinkStatus(active=False, nav_model=False, is_fresh=False)
    return JetlinkStatus(
        active=raw.get("active") is True,
        nav_model=raw.get("nav_model") is True,
        is_fresh=True,
    )
  except (OSError, ValueError, TypeError, AttributeError):
    return JetlinkStatus()


def compute_mutual_exclusion_updates(name: str, value: Any) -> Dict[str, int]:
  updates: Dict[str, int] = {}
  if name == KEY_ATC and _as_int(value) > 0:
    updates[KEY_NOA] = 0
    updates[KEY_NOD] = 0
  elif name in NOA_KEYS and _as_bool(value):
    updates[KEY_ATC] = 0
  return updates


def reconcile_backup_values(values: Dict[str, Any]) -> Dict[str, Any]:
  out = dict(values)
  atc_on = _as_int(out.get(KEY_ATC, 0)) > 0
  noa_on = _as_bool(out.get(KEY_NOA, 0)) or _as_bool(out.get(KEY_NOD, 0))
  if noa_on and atc_on:
    out[KEY_ATC] = 0
  return out


def resolve_runtime_arbiter(
    atc_level: int,
    noa_enabled: bool,
    nod_enabled: bool,
    usb_gpu_active: bool,
    jetlink_status: Optional[JetlinkStatus] = None,
    hybrid_nav_map: bool = False,
) -> ArbiterDecision:
  jl = jetlink_status or JetlinkStatus()
  noa_any = bool(noa_enabled or nod_enabled)
  jetson_noo_capable = jl.is_fresh and jl.active and jl.nav_model

  if noa_any:
    if hybrid_nav_map:
      return ArbiterDecision(
          owner=ActiveDriveOwner.NOA_NOD,
          allow_noa=bool(noa_enabled),
          allow_nod=bool(nod_enabled),
          allow_atc=False,
          allow_mapsd_noo_demand=bool(usb_gpu_active or jetson_noo_capable),
          mask_nav_model_inputs=False,
          reason="noa_hybrid_e2e_with_nav_map_mutes_atc",
      )
    return ArbiterDecision(
        owner=ActiveDriveOwner.NOA_NOD,
        allow_noa=bool(noa_enabled),
        allow_nod=bool(nod_enabled),
        allow_atc=False,
        allow_mapsd_noo_demand=False,
        mask_nav_model_inputs=True,
        reason="noa_nod_active_masks_nav_inputs_keeps_gpu_accel",
    )

  if atc_level > 0:
    return ArbiterDecision(
        owner=ActiveDriveOwner.ATC,
        allow_noa=False,
        allow_nod=False,
        allow_atc=True,
        allow_mapsd_noo_demand=bool(usb_gpu_active or jetson_noo_capable),
        mask_nav_model_inputs=False,
        reason="atc_active",
    )

  if usb_gpu_active or jetson_noo_capable:
    return ArbiterDecision(
        owner=ActiveDriveOwner.NAV_MODEL_NOO,
        allow_noa=False,
        allow_nod=False,
        allow_atc=False,
        allow_mapsd_noo_demand=True,
        mask_nav_model_inputs=False,
        reason="external_gpu_noo_active",
    )

  return ArbiterDecision(
      owner=ActiveDriveOwner.NONE,
      allow_noa=False,
      allow_nod=False,
      allow_atc=False,
      allow_mapsd_noo_demand=False,
      mask_nav_model_inputs=False,
      reason="all_inactive",
  )


def write_noa_shared_state(
    *,
    active: bool,
    mode: str,
    state: str,
    v_target_kph: float,
    speed_limit_active: bool,
    dry_run: bool,
    reason: str = "",
    badge_text: str = "",
    status_text: str = "",
    alert_text1: str = "",
    alert_text2: str = "",
    alert_sound: str = "none",
    alert_id: int = 0,
    severity: str = "normal",
    path: Path = NOA_SHARED_STATE_PATH,
    now_monotonic: Optional[float] = None,
) -> None:
  try:
    payload = {
        "active": bool(active),
        "mode": str(mode),
        "state": str(state),
        "v_target_kph": float(v_target_kph),
        "speed_limit_active": bool(speed_limit_active),
        "dry_run": bool(dry_run),
        "reason": str(reason),
        "badge_text": str(badge_text),
        "status_text": str(status_text),
        "alert_text1": str(alert_text1),
        "alert_text2": str(alert_text2),
        "alert_sound": str(alert_sound),
        "alert_id": int(alert_id),
        "severity": str(severity),
        "updated": time.monotonic() if now_monotonic is None else float(now_monotonic),
    }
    tmp = path.with_suffix(".tmp")
    tmp.write_text(json.dumps(payload, ensure_ascii=False), encoding="utf-8")
    os.replace(tmp, path)
  except OSError:
    pass


def read_noa_shared_state(
    path: Path = NOA_SHARED_STATE_PATH,
    now_monotonic: Optional[float] = None,
    stale_sec: float = NOA_SHARED_STALE_SEC,
) -> Optional[Dict[str, Any]]:
  try:
    raw = json.loads(path.read_text(encoding="utf-8"))
    if not isinstance(raw, dict):
      return None
    updated = raw.get("updated")
    if type(updated) not in (int, float) or not math.isfinite(updated):
      return None
    now = time.monotonic() if now_monotonic is None else float(now_monotonic)
    age = now - float(updated)
    if age < 0.0 or age > stale_sec:
      return None
    return raw
  except (OSError, ValueError, TypeError, AttributeError):
    return None


class CachedNoaStateReader:
  """Rate-limited reader so 100 Hz selfdrived/plannerd avoid redundant /dev/shm opens."""

  def __init__(self, path: Path = NOA_SHARED_STATE_PATH, min_interval_s: float = 0.10) -> None:
    self._path = path
    self._min_interval_s = max(0.0, float(min_interval_s))
    self._last_read_ts: float = -1e9
    self._cached: Optional[Dict[str, Any]] = None

  def read(self, now_monotonic: Optional[float] = None, stale_sec: float = NOA_SHARED_STALE_SEC) -> Optional[Dict[str, Any]]:
    now = time.monotonic() if now_monotonic is None else float(now_monotonic)
    if (now - self._last_read_ts) >= self._min_interval_s:
      self._last_read_ts = now
      self._cached = read_noa_shared_state(self._path, now_monotonic=now, stale_sec=stale_sec)
    elif self._cached is not None:
      age = now - float(self._cached.get("updated", -1e9))
      if age < 0.0 or age > stale_sec:
        self._cached = None
    return self._cached


def write_road_context(
    road_cate: int,
    *,
    path: Path = ROAD_CONTEXT_PATH,
    now_monotonic: Optional[float] = None,
) -> None:
  try:
    payload = {
        "road_cate": int(road_cate),
        "updated": time.monotonic() if now_monotonic is None else float(now_monotonic),
    }
    tmp = path.with_suffix(".tmp")
    tmp.write_text(json.dumps(payload), encoding="utf-8")
    os.replace(tmp, path)
  except OSError:
    pass


def read_road_context(
    path: Path = ROAD_CONTEXT_PATH,
    now_monotonic: Optional[float] = None,
    stale_sec: float = ROAD_CONTEXT_STALE_SEC,
) -> Optional[int]:
  try:
    raw = json.loads(path.read_text(encoding="utf-8"))
    if not isinstance(raw, dict):
      return None
    updated = raw.get("updated")
    if type(updated) not in (int, float) or not math.isfinite(updated):
      return None
    now = time.monotonic() if now_monotonic is None else float(now_monotonic)
    age = now - float(updated)
    if age < 0.0 or age > stale_sec:
      return None
    return int(raw.get("road_cate", 8))
  except (OSError, ValueError, TypeError, AttributeError):
    return None
