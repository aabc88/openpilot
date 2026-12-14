"""Offline EV4 replay of stock curve eligibility and 0x235 scan timing, without raw CAN or position."""
from math import isfinite
import struct
from types import SimpleNamespace

from openpilot.selfdrive.ssikssik.ssikssik_serv import SsikssikServ
from openpilot.selfdrive.ssikssik.radar_motion.trajectory_cutin import MAX_OBSERVATION_GAP_S


def write_segment(events, nav, radar):
  # The same setting is held across a frame. Cover all switches in synthetic tests.
  policy = SimpleNamespace(external_navigation_active=False, vehicleNaviCurveControl=True,
                           vehicleNaviRampCurveControl=True, vehicleNaviCurveMppControl=True,
                           _vehicle_navi_curve_available=SsikssikServ._vehicle_navi_curve_available)
  latest = None
  last = count = corner = emitted = 0
  for event in events:
    kind = event.which()
    if kind == "carParams" and event.carParams.carFingerprint not in ("", "KIA_EV4"):
      raise ValueError("expected EV4 segment")
    if kind == "carState":
      c = event.carState
      if not all(map(isfinite, [c.vehicleNaviCurveSpeed, c.vehicleNaviCurveCurvature])):
        raise ValueError("invalid curve data")
      nav.write(struct.pack("<dd6B", c.vehicleNaviCurveSpeed, c.vehicleNaviCurveCurvature,
                            c.vehicleNaviCurveRoadAllowed, c.vehicleNaviCurveRouteActive,
                            c.vehicleNaviCurveRouteState, c.vehicleNaviCurveIsRamp,
                            policy._vehicle_navi_curve_available(c), SsikssikServ._vehicle_navi_curve_enabled(policy, c)))
      count += 1
    elif kind == "liveTracks":
      latest = event.logMonoTime, any(p.radarSource == 'corner235' for p in event.liveTracks.points)
    elif kind == "modelV2" and latest is not None:
      scan, has_corner = latest
      stamp = event.modelV2.timestampEof or event.logMonoTime
      fresh = scan > 0 and abs(stamp * 1e-9 - scan * 1e-9) <= MAX_OBSERVATION_GAP_S
      continuous = not last or 0 <= scan - last <= MAX_OBSERVATION_GAP_S * 1e9
      advanced = fresh and (not continuous or scan > last)
      radar.write(struct.pack("<QQ5B", stamp, scan, emitted == 0, has_corner, fresh, continuous, advanced))
      if advanced:
        last = scan
      emitted += 1
      corner += int(has_corner)
  return count, emitted, corner
