"""Universal multi-sensor fusion for modular NOA/NOD (zero hardcoded CAN IDs).

Combines universal openpilot streams (liveTracks with direct yvRel + curve-compensated
path coordinates, radarState, modelV2 roadEdges) with optional, profile-gated OEM
signals (stockDisplayIcons 6-zone, stockLaneGeometry curvature, or an optional
vehicle-specific raw-CAN plugin).
"""
from __future__ import annotations

import math
from dataclasses import dataclass
from typing import Any, Dict, Iterable, List, Optional, Tuple

from openpilot.selfdrive.controls.lib.noa.config import NoaConfig
from openpilot.selfdrive.controls.lib.noa.profiles import DEFAULT_NOA_PROFILE, NoaVehicleProfile
from openpilot.selfdrive.controls.lib.noa.types import (
    NoaSensorSnapshot,
    NoaSideClearance,
    NoaTrack,
)

try:
  from capnp.lib.capnp import _DynamicStructBuilder, _DynamicStructReader
  _CAPNP_STRUCT_TYPES: Tuple[type, ...] = (_DynamicStructReader, _DynamicStructBuilder)
except Exception:
  _CAPNP_STRUCT_TYPES = ()


def _safe_get(obj: Any, field: str, default: Any = None) -> Any:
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


def _source_name(point: Any) -> str:
  s = str(getattr(point, "radarSource", ""))
  return s.rsplit(".", 1)[-1] if "." in s else s


def _extract_model_xy(model_msg: Any) -> Tuple[List[float], List[float]]:
  if model_msg is None:
    return [], []
  pos = getattr(model_msg, "position", None)
  if pos is None:
    return [], []
  xs = getattr(pos, "x", None)
  ys = getattr(pos, "y", None)
  if xs is None or ys is None:
    return [], []
  isfinite = math.isfinite
  ox: List[float] = []
  oy: List[float] = []
  for x, y in zip(xs, ys):
    if isfinite(x) and isfinite(y):
      ox.append(x)
      oy.append(y)
  return ox, oy


def _extract_model_yaw_rate(model_msg: Any) -> float:
  if model_msg is None:
    return 0.0
  ori = getattr(model_msg, "orientationRate", None)
  zs = getattr(ori, "z", None) if ori is not None else None
  if zs and len(zs) > 0:
    return _finite(zs[0], 0.0)
  return 0.0


def _interp_1d(x: float, xs: List[float], ys: List[float]) -> float:
  if not xs:
    return 0.0
  if x <= xs[0]:
    return ys[0]
  if x >= xs[-1]:
    return ys[-1]
  lo, hi = 0, len(xs) - 1
  while hi - lo > 1:
    mid = (lo + hi) // 2
    if xs[mid] <= x:
      lo = mid
    else:
      hi = mid
  dx = xs[hi] - xs[lo]
  if dx <= 1e-6:
    return ys[lo]
  return ys[lo] + (ys[hi] - ys[lo]) * ((x - xs[lo]) / dx)


@dataclass
class _TrackDerivState:
  last_t: float
  last_long: float
  last_lat: float
  lat_speed_ms: float = 0.0
  rel_speed_ms: float = 0.0


class _SideClearanceFilter:
  """Asymmetric EMA + N-frame confirmation for lateral edge/wall clearance."""

  def __init__(self, cfg: NoaConfig) -> None:
    self._cfg = cfg
    self._ema_m: Optional[float] = None
    self._confirm_cnt: int = 0
    self._last_ts: float = -1.0
    self._source: str = "none"

  def update(self, raw_clearance_m: Optional[float], now_s: float, source: str) -> NoaSideClearance:
    if raw_clearance_m is not None and math.isfinite(raw_clearance_m):
      raw = max(0.0, min(80.0, float(raw_clearance_m)))
      if self._ema_m is None or (self._last_ts >= 0.0 and (now_s - self._last_ts) > self._cfg.side_edge_stale_s):
        self._ema_m = raw
      else:
        alpha = self._cfg.side_edge_ema_approach if raw < self._ema_m else self._cfg.side_edge_ema_recede
        self._ema_m = alpha * raw + (1.0 - alpha) * self._ema_m
      self._last_ts = now_s
      self._source = source
      if self._ema_m >= self._cfg.side_edge_min_clearance_m:
        self._confirm_cnt = min(10, self._confirm_cnt + 1)
      else:
        self._confirm_cnt = 0
      return NoaSideClearance(
          clearance_m=self._ema_m,
          confirm_frames=self._confirm_cnt,
          blocked=(self._confirm_cnt < self._cfg.side_edge_confirm_frames),
          is_stale=False,
          source=source,
      )

    # No sample this tick: only mark stale/blocked if this sensor was previously active and timed out
    if self._last_ts < 0.0:
      return NoaSideClearance(source="none", is_stale=True, blocked=False)
    if (now_s - self._last_ts) > self._cfg.side_edge_stale_s:
      self._confirm_cnt = 0
      return NoaSideClearance(
          clearance_m=0.0,
          confirm_frames=0,
          blocked=True,
          is_stale=True,
          source=self._source,
      )
    return NoaSideClearance(
        clearance_m=self._ema_m if self._ema_m is not None else 0.0,
        confirm_frames=self._confirm_cnt,
        blocked=(self._confirm_cnt < self._cfg.side_edge_confirm_frames),
        is_stale=False,
        source=self._source,
    )


class NoaSensorFusion:
  """Builds a normalized NoaSensorSnapshot for any vehicle profile."""

  DEFAULT_ICON_LANE_LAT_M = 3.2
  ROAD_EDGE_NEAR_POINTS = 4

  def __init__(self, profile: NoaVehicleProfile = DEFAULT_NOA_PROFILE) -> None:
    self.profile = profile
    self.cfg = profile.config
    self._live_hist: Dict[Tuple[str, int], _TrackDerivState] = {}
    self._icon_hist: Dict[int, _TrackDerivState] = {}
    self._left_edge = _SideClearanceFilter(self.cfg)
    self._right_edge = _SideClearanceFilter(self.cfg)
    self._raw_can_adapter = (
        profile.raw_can_adapter_factory() if profile.raw_can_adapter_factory is not None else None
    )

  def _prune_hist(self, store: Dict[Any, _TrackDerivState], now_s: float) -> None:
    stale = [k for k, v in store.items() if (now_s - v.last_t) > self.cfg.track_stale_s or now_s < v.last_t]
    for k in stale:
      del store[k]

  def _extract_live_tracks(
      self,
      live_tracks: Any,
      model_msg: Any,
      now_s: float,
      fwd_out: List[NoaTrack],
      rear_l_out: List[NoaTrack],
      rear_r_out: List[NoaTrack],
  ) -> bool:
    if not self.profile.use_live_tracks or live_tracks is None:
      return False
    pts = getattr(live_tracks, "points", None)
    if not pts:
      return False
    model_x, model_y = _extract_model_xy(model_msg)
    has_path = len(model_x) >= 2
    yaw_rate = _extract_model_yaw_rate(model_msg)
    allowed = set(self.profile.live_tracks_allowed_sources)
    isfinite = math.isfinite
    max_yaw_off = self.cfg.direct_yvrel_max_yaw_offset_ms
    yv_weight = self.cfg.direct_yvrel_blend_weight
    track_stale_s = self.cfg.track_stale_s
    has_yv_checked = False
    has_yv_field = True
    added = False
    for p in pts:
      src = _source_name(p)
      if allowed and src not in allowed:
        continue
      d_rel = float(p.dRel)
      y_rel = float(p.yRel)
      v_rel = float(p.vRel)
      if not (isfinite(d_rel) and isfinite(y_rel) and isfinite(v_rel)):
        continue
      # Curve-compensated lateral offset relative to predicted path (+left):
      # modelV2.position.y is +right while radar yRel is +left -> d_path = yRel + model_y
      d_path = (y_rel + _interp_1d(d_rel, model_x, model_y)) if (has_path and d_rel >= 0.0) else y_rel
      tid = int(p.trackId)
      key = (src, tid)
      prev = self._live_hist.get(key)
      lat_spd_fd = 0.0
      has_fd = False
      if prev is not None and 1e-3 < (now_s - prev.last_t) <= track_stale_s:
        dt = now_s - prev.last_t
        inst_lat = max(-6.0, min(6.0, (d_path - prev.last_lat) / dt))
        alpha = min(1.0, dt / 0.25)
        lat_spd_fd = prev.lat_speed_ms + alpha * (inst_lat - prev.lat_speed_ms)
        has_fd = True

      if not has_yv_checked:
        has_yv_checked = True
        if _CAPNP_STRUCT_TYPES and isinstance(p, _CAPNP_STRUCT_TYPES):
          has_yv_field = "yvRel" in p.schema.fieldnames
        else:
          has_yv_field = hasattr(p, "yvRel")

      # Fuse direct radar yvRel when finite & low-curvature (avoids ego-yaw bias on tight curves
      # while removing yRel quantization noise on straight/gentle highway segments).
      if has_yv_field:
        yv_raw = _finite(p.yvRel, math.nan)
      else:
        yv_raw = math.nan
      yaw_lat_bias = abs(yaw_rate * max(0.0, d_rel))
      if isfinite(yv_raw) and abs(yv_raw) > 1e-4 and yaw_lat_bias <= max_yaw_off:
        yv_clamped = max(-6.0, min(6.0, yv_raw))
        if has_fd:
          lat_spd = yv_weight * yv_clamped + (1.0 - yv_weight) * lat_spd_fd
        else:
          lat_spd = yv_clamped
      else:
        lat_spd = lat_spd_fd

      self._live_hist[key] = _TrackDerivState(
          last_t=now_s, last_long=d_rel, last_lat=d_path, lat_speed_ms=lat_spd_fd, rel_speed_ms=v_rel,
      )
      trk = NoaTrack(
          track_id=tid,
          source=f"live:{src}",
          long_dist_m=d_rel,
          lat_dist_m=d_path,
          rel_speed_ms=v_rel,
          lat_speed_ms=lat_spd,
          updated_s=now_s,
      )
      if d_rel >= 0.0:
        fwd_out.append(trk)
      elif y_rel >= 0.0:
        rear_l_out.append(trk)
      else:
        rear_r_out.append(trk)
      added = True
    self._prune_hist(self._live_hist, now_s)
    return added

  def _extract_radar_state_fallback(
      self,
      radar_state: Any,
      now_s: float,
      fwd_out: List[NoaTrack],
      rear_l_out: List[NoaTrack],
      rear_r_out: List[NoaTrack],
  ) -> bool:
    if not self.profile.use_radar_state_fallback or radar_state is None:
      return False
    added = False

    def _add_lead(lead: Any, tag: str, tid: int) -> None:
      nonlocal added
      if lead is None or not bool(getattr(lead, "status", False)):
        return
      d_rel = _finite(getattr(lead, "dRel", math.nan), math.nan)
      y_rel = _finite(getattr(lead, "yRel", math.nan), math.nan)
      v_rel = _finite(getattr(lead, "vRel", math.nan), math.nan)
      v_lat = _finite(getattr(lead, "vLat", 0.0), 0.0)
      if not (math.isfinite(d_rel) and math.isfinite(y_rel) and math.isfinite(v_rel)):
        return
      trk = NoaTrack(
          track_id=tid,
          source=f"radar_state:{tag}",
          long_dist_m=d_rel,
          lat_dist_m=y_rel,
          rel_speed_ms=v_rel,
          lat_speed_ms=v_lat,
          updated_s=now_s,
      )
      if d_rel >= 0.0:
        fwd_out.append(trk)
      elif y_rel >= 0.0:
        rear_l_out.append(trk)
      else:
        rear_r_out.append(trk)
      added = True

    for idx, attr in enumerate(("leadLeft", "leadRight", "leadCutInRisk")):
      _add_lead(getattr(radar_state, attr, None), attr, 1000 + idx)
    for base, attr in ((2000, "leadsLeft"), (2100, "leadsRight")):
      seq = getattr(radar_state, attr, None) or ()
      for i, item in enumerate(seq):
        _add_lead(item, attr, base + i)
    return added

  def _extract_stock_display_icons(
      self,
      carstate: Any,
      now_s: float,
      fwd_out: List[NoaTrack],
      rear_l_out: List[NoaTrack],
      rear_r_out: List[NoaTrack],
  ) -> bool:
    """Parse validated OEM 6-zone display objects (e.g. K8 PE CCNC_0x162) from carState."""
    if not self.profile.use_stock_display_icons or carstate is None:
      return False
    age_ms = int(getattr(carstate, "stockDisplayIconAgeMs", 65535))
    mono = int(getattr(carstate, "stockDisplayIconMonoTime", 0))
    if mono <= 0 or age_ms > self.profile.stock_display_icon_max_age_ms:
      self._prune_hist(self._icon_hist, now_s)
      return False

    icons = getattr(carstate, "stockDisplayIcons", None) or ()
    added = False
    for ic in icons:
      zone = int(getattr(ic, "zone", -1))
      if zone not in (2, 3, 4, 5):
        continue
      fwd_m = _finite(getattr(ic, "forwardDm", 0), 0.0) * 0.1
      lat_mag_m = _finite(getattr(ic, "lateralDm", 0), 0.0) * 0.1
      if fwd_m <= 0.1:
        continue
      if lat_mag_m < 0.5:
        lat_mag_m = self.DEFAULT_ICON_LANE_LAT_M

      is_left = zone in (2, 4)
      is_rear = zone in (4, 5)
      long_dist = -fwd_m if is_rear else fwd_m
      lat_dist = lat_mag_m if is_left else -lat_mag_m

      # Estimate relative closing speed from consecutive distance readings
      prev = self._icon_hist.get(zone)
      rel_spd = 0.0
      if prev is not None and 1e-3 < (now_s - prev.last_t) <= self.cfg.track_stale_s:
        dt = now_s - prev.last_t
        inst_rel = max(-25.0, min(25.0, (long_dist - prev.last_long) / dt))
        alpha = min(1.0, dt / 0.25)
        rel_spd = prev.rel_speed_ms + alpha * (inst_rel - prev.rel_speed_ms)
      self._icon_hist[zone] = _TrackDerivState(
          last_t=now_s, last_long=long_dist, last_lat=lat_dist, rel_speed_ms=rel_spd,
      )

      trk = NoaTrack(
          track_id=500 + zone,
          source=f"stock_icon_z{zone}",
          long_dist_m=long_dist,
          lat_dist_m=lat_dist,
          rel_speed_ms=rel_spd,
          lat_speed_ms=0.0,
          updated_s=now_s,
      )
      if is_rear:
        (rear_l_out if is_left else rear_r_out).append(trk)
      else:
        fwd_out.append(trk)
      added = True
    self._prune_hist(self._icon_hist, now_s)
    return added

  def _extract_model_road_edges(self, model_msg: Any, now_s: float) -> Tuple[NoaSideClearance, NoaSideClearance]:
    if not self.profile.use_model_road_edges or model_msg is None:
      return self._left_edge.update(None, now_s, "none"), self._right_edge.update(None, now_s, "none")

    edges = getattr(model_msg, "roadEdges", None)
    if edges is None or len(edges) < 2:
      return self._left_edge.update(None, now_s, "none"), self._right_edge.update(None, now_s, "none")

    left_raw: Optional[float] = None
    right_raw: Optional[float] = None
    left_ys = getattr(edges[0], "y", None) or ()
    right_ys = getattr(edges[1], "y", None) or ()

    # modelV2 roadEdges.y is +right: left edge is negative (-y = clearance left), right edge is positive (+y = clearance right)
    isfinite = math.isfinite
    n_pts = self.ROAD_EDGE_NEAR_POINTS
    l_len = min(len(left_ys), n_pts)
    r_len = min(len(right_ys), n_pts)
    l_near = [max(0.0, -float(left_ys[i])) for i in range(l_len) if isfinite(left_ys[i])]
    r_near = [max(0.0, float(right_ys[i])) for i in range(r_len) if isfinite(right_ys[i])]
    if l_near:
      left_raw = min(l_near)
    if r_near:
      right_raw = min(r_near)

    return (
        self._left_edge.update(left_raw, now_s, "model_road_edge"),
        self._right_edge.update(right_raw, now_s, "model_road_edge"),
    )

  def _extract_lane_curvature(self, carstate: Any, model_msg: Any, v_ego_ms: float) -> Tuple[float, bool]:
    # 1) Profile-gated OEM lane geometry already parsed in carState (e.g. K8 PE 0x1B5)
    if self.profile.use_stock_lane_geometry and carstate is not None:
      geom = getattr(carstate, "stockLaneGeometry", None)
      if geom is not None and int(getattr(geom, "receivedMonoTime", 0)) > 0:
        curvs = []
        if bool(getattr(geom, "leftShapeValid", False)):
          c = _finite(getattr(geom, "leftCurvatureInvM", math.nan), math.nan)
          if math.isfinite(c):
            curvs.append(c)
        if bool(getattr(geom, "rightShapeValid", False)):
          c = _finite(getattr(geom, "rightCurvatureInvM", math.nan), math.nan)
          if math.isfinite(c):
            curvs.append(c)
        if curvs:
          return sum(curvs) / len(curvs), True

    # 2) Universal fallback: modelV2 predicted path curvature (orientationRate.z / v)
    if model_msg is not None and v_ego_ms >= 5.0:
      ori = getattr(model_msg, "orientationRate", None)
      zs = getattr(ori, "z", None) if ori is not None else None
      if zs and len(zs) >= 3:
        vals = [_finite(z, math.nan) for z in list(zs)[:5]]
        vals = [v for v in vals if math.isfinite(v)]
        if vals:
          yaw_rate = sum(vals) / len(vals)
          return yaw_rate / max(v_ego_ms, 5.0), True

    return 0.0, False

  def update(
      self,
      *,
      now_s: float,
      v_ego_ms: float,
      carstate: Any = None,
      radar_state: Any = None,
      live_tracks: Any = None,
      model_msg: Any = None,
      can_msgs: Optional[Iterable] = None,
  ) -> NoaSensorSnapshot:
    fwd_tracks: List[NoaTrack] = []
    rear_left: List[NoaTrack] = []
    rear_right: List[NoaTrack] = []
    sources: List[str] = []

    has_live = self._extract_live_tracks(live_tracks, model_msg, now_s, fwd_tracks, rear_left, rear_right)
    if has_live:
      sources.append("liveTracks")

    # Always pull radarState side/cut-in fallback when liveTracks is absent, or supplement cut-in/side leads
    if (not has_live) or self.profile.use_radar_state_fallback:
      if self._extract_radar_state_fallback(radar_state, now_s, fwd_tracks, rear_left, rear_right):
        sources.append("radarState")

    if self._extract_stock_display_icons(carstate, now_s, fwd_tracks, rear_left, rear_right):
      sources.append("stockDisplayIcons")

    left_clr, right_clr = self._extract_model_road_edges(model_msg, now_s)
    if left_clr.source != "none" or right_clr.source != "none":
      sources.append("modelRoadEdges")

    curv, curv_valid = self._extract_lane_curvature(carstate, model_msg, v_ego_ms)
    if curv_valid:
      sources.append("laneCurvature")

    oem_ramp_active = False
    oem_ramp_dist_m = 0.0
    oem_school = False
    oem_bump = False

    # Optional fingerprint-gated raw CAN plugin (never active unless explicitly registered)
    if self._raw_can_adapter is not None:
      if can_msgs:
        self._raw_can_adapter.feed_can_messages(can_msgs, now_s)
      raw_snap = self._raw_can_adapter.snapshot(now_s)
      fwd_tracks.extend(getattr(raw_snap, "fwd_tracks", ()))
      rear_left.extend(getattr(raw_snap, "rear_left_tracks", ()))
      rear_right.extend(getattr(raw_snap, "rear_right_tracks", ()))
      if getattr(raw_snap, "left_clearance", None) is not None and not raw_snap.left_clearance.is_stale:
        left_clr = raw_snap.left_clearance
      if getattr(raw_snap, "right_clearance", None) is not None and not raw_snap.right_clearance.is_stale:
        right_clr = raw_snap.right_clearance
      oem_ramp_active = bool(getattr(raw_snap, "oem_ramp_active", False))
      oem_ramp_dist_m = float(getattr(raw_snap, "oem_ramp_dist_m", 0.0))
      oem_school = bool(getattr(raw_snap, "oem_school_zone_active", False))
      oem_bump = bool(getattr(raw_snap, "oem_speed_bump_active", False))
      sources.append("rawCanPlugin")

    return NoaSensorSnapshot(
        left_clearance=left_clr,
        right_clearance=right_clr,
        fwd_tracks=fwd_tracks,
        rear_left_tracks=rear_left,
        rear_right_tracks=rear_right,
        lane_curvature_inv_m=curv,
        lane_curvature_valid=curv_valid,
        oem_ramp_active=oem_ramp_active,
        oem_ramp_dist_m=oem_ramp_dist_m,
        oem_school_zone_active=oem_school,
        oem_speed_bump_active=oem_bump,
        active_sources=tuple(sources),
    )
