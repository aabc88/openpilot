"""Map rendering demand from a fresh, actively running Jetlink nav model."""
import json
import math
from pathlib import Path
import time

STATUS = Path('/dev/shm/carrot-jetlink-model.json')
_NOA_PARAMS = None
_NOA_MASK_CACHE = False
_NOA_MASK_TS = 0.0


def _noa_masks_nav_map(now=None):
  global _NOA_PARAMS, _NOA_MASK_CACHE, _NOA_MASK_TS
  ts = time.monotonic() if now is None else float(now)
  if (ts - _NOA_MASK_TS) < 1.0:
    return _NOA_MASK_CACHE
  _NOA_MASK_TS = ts
  try:
    if _NOA_PARAMS is None:
      from openpilot.common.params import Params
      _NOA_PARAMS = Params()
    from openpilot.common.noa_mutual_exclusion import should_mask_nav_map_for_noa
    _NOA_MASK_CACHE = should_mask_nav_map_for_noa(_NOA_PARAMS)
  except Exception:
    _NOA_MASK_CACHE = False
  return _NOA_MASK_CACHE


def jetlink_map_demand(path=STATUS, now=None):
  if _noa_masks_nav_map(now=now):
    return False
  try:
    value = json.loads(path.read_text())
    updated = value.get('updated')
    now = time.monotonic() if now is None else now
    return (value.get('active') is True and value.get('nav_model') is True and
            type(updated) in (int, float) and math.isfinite(updated) and 0 <= now - updated < 2.5)
  except (OSError, ValueError, TypeError, AttributeError):
    return False
