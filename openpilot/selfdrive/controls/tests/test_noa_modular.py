"""Comprehensive unit & integration tests for modular, vehicle-agnostic NOA/NOD."""
from __future__ import annotations

from dataclasses import replace
from pathlib import Path
from types import SimpleNamespace

from openpilot.common.noa_mutual_exclusion import (
    ActiveDriveOwner,
    CachedNoaStateReader,
    JetlinkStatus,
    KEY_ATC,
    KEY_NOA,
    KEY_NOD,
    compute_mutual_exclusion_updates,
    reconcile_backup_values,
    resolve_runtime_arbiter,
    write_noa_shared_state,
)
from openpilot.selfdrive.controls.lib.noa import (
    DEFAULT_NOA_CONFIG,
    DEFAULT_NOA_PROFILE,
    NoaConfig,
    NoaDriverGuidanceTracker,
    NoaInputs,
    NoaNodPlanner,
    NoaSensorFusion,
    NoaSensorSnapshot,
    NoaSideClearance,
    NoaState,
    NoaTrack,
    NoaVehicleProfile,
    build_noa_inputs,
    classify_road_category,
    decode_lane_line_restrictions,
    extract_navigation_turn,
    get_noa_vehicle_profile,
    register_noa_vehicle_profile,
    resolve_cruise_set_speed_ms,
)


def _clear_sensors(**kwargs) -> NoaSensorSnapshot:
  snap = NoaSensorSnapshot(
      left_clearance=NoaSideClearance(clearance_m=7.5, confirm_frames=5, blocked=False, is_stale=False, source="model_road_edge"),
      right_clearance=NoaSideClearance(clearance_m=7.5, confirm_frames=5, blocked=False, is_stale=False, source="model_road_edge"),
  )
  for k, v in kwargs.items():
    setattr(snap, k, v)
  return snap


def _base_inputs(**kwargs) -> NoaInputs:
  defaults = dict(
      now_s=10.0,
      v_ego_ms=27.8,           # 100 km/h
      v_cruise_set_ms=27.8,    # 100 km/h
      lat_active=True,
      steering_pressed=False,
      left_blinker=False,
      right_blinker=False,
      left_blindspot=False,
      right_blindspot=False,
      lane_change_state="off",
      manual_lane_change_active=False,
      road_cate=0,
      oem_highway=True,
      nav_active=False,
      dist_to_turn_m=0.0,
      turn_type="none",
      e2e_stop_active=False,
      lead_present=False,
      lead_dist_m=200.0,
      lead_v_ms=27.8,
      sensors=_clear_sensors(),
  )
  defaults.update(kwargs)
  return NoaInputs(**defaults)


def test_profile_registry_supports_k8_and_universal_default():
  p_k8_1st = get_noa_vehicle_profile("KIA_K8_HEV_1ST_GEN")
  p_k8_pe = get_noa_vehicle_profile("KIA_K8_HEV_PE")
  p_other = get_noa_vehicle_profile("TOYOTA_CAMRY_TSS2")
  assert p_k8_1st.name == "KIA_K8_HEV"
  assert p_k8_pe.name == "KIA_K8_HEV"
  assert p_k8_1st.live_tracks_allowed_sources == ("frontRadar", "corner235")
  assert p_other is DEFAULT_NOA_PROFILE
  assert p_other.use_live_tracks and p_other.use_model_road_edges

  # Dynamic registration works without hardcoding inside planner
  custom = NoaVehicleProfile(name="TEST_CAR", use_stock_display_icons=False)
  register_noa_vehicle_profile("TEST_FINGERPRINT", custom)
  assert get_noa_vehicle_profile("TEST_FINGERPRINT") is custom


def test_resolve_cruise_speed_handles_openpilot_long_vcruise_and_stock_scc():
  cs_k8 = SimpleNamespace(vCruise=105.0, cruiseState=SimpleNamespace(speedCluster=0.0, speed=0.0))
  spd, valid = resolve_cruise_set_speed_ms(cs_k8, v_ego_ms=22.0)
  assert valid and abs(spd * 3.6 - 105.0) < 0.01

  cs_unset = SimpleNamespace(vCruise=255.0, cruiseState=SimpleNamespace(speedCluster=25.0, speed=25.0))
  spd2, valid2 = resolve_cruise_set_speed_ms(cs_unset, v_ego_ms=20.0)
  assert valid2 and abs(spd2 - 25.0) < 0.01


def test_universal_default_car_works_with_radar_state_only():
  fusion = NoaSensorFusion(DEFAULT_NOA_PROFILE)
  planner = NoaNodPlanner(DEFAULT_NOA_CONFIG)
  model_msg = SimpleNamespace(
      position=SimpleNamespace(x=[0.0, 20.0, 40.0], y=[0.0, 0.0, 0.0]),
      roadEdges=[SimpleNamespace(y=[-5.5, -5.5, -5.5, -5.5]), SimpleNamespace(y=[5.5, 5.5, 5.5, 5.5])],
      orientationRate=SimpleNamespace(z=[0.0, 0.0, 0.0, 0.0, 0.0]),
  )
  cs = SimpleNamespace(
      vEgo=27.8, vCruise=100.0, cruiseState=SimpleNamespace(speedCluster=0.0, speed=0.0),
      steeringPressed=False, leftBlinker=False, rightBlinker=False,
      leftBlindspot=False, rightBlindspot=False, leftLaneLine=10, rightLaneLine=10,
      stockDisplayIconMonoTime=0, stockLaneGeometry=SimpleNamespace(receivedMonoTime=0),
  )
  cm = SimpleNamespace(
      xTurnInfo=-1, xDistToTurn=0.0, vehicleNaviJunctionType=0, vehicleNaviJunctionSide=0,
      vehicleNaviJunctionDistance=0.0, externalRouteActive=False, activeCarrot=0,
      nRoadLimitSpeed=100, szPosRoadName="경부고속도로", trafficState=0,
  )
  rs_blocked = SimpleNamespace(
      leadOne=SimpleNamespace(status=True, dRel=35.0, vLeadK=22.0),
      leadLeft=SimpleNamespace(status=True, dRel=10.0, yRel=3.2, vRel=5.0, vLat=0.0),
      leadRight=None, leadCutInRisk=None, leadsLeft=[], leadsRight=[],
  )
  # Warm up roadEdges confirmation (3 frames) with adjacent car blocking left overtake
  for i in range(4):
    t = 1.0 + i * 0.05
    snap = fusion.update(now_s=t, v_ego_ms=27.8, carstate=cs, radar_state=rs_blocked, live_tracks=None, model_msg=model_msg)
    inp = build_noa_inputs(now_s=t, carstate=cs, lateral_active=True, lane_change_state_str="off",
                           manual_lane_change_active=False, carrot_man=cm, radar_state=rs_blocked,
                           sensors=snap, profile=DEFAULT_NOA_PROFILE)
    out = planner.update(inp, noa_enabled=True, nod_experimental_enabled=False)
  # Optional overtake blocked before pre-blink stays calmly in CRUISE_KEEP (no bsdWarning spam!)
  assert out.state == NoaState.CRUISE_KEEP
  assert "fwd_adj_near" in out.reason
  assert out.desire == "none"

  # Clear left lane -> pre-blink -> execute laneChangeLeft
  rs_clear = SimpleNamespace(
      leadOne=SimpleNamespace(status=True, dRel=35.0, vLeadK=22.0),
      leadLeft=None, leadRight=None, leadCutInRisk=None, leadsLeft=[], leadsRight=[],
  )
  desires = []
  for i in range(40):
    t = 2.0 + i * 0.05
    snap = fusion.update(now_s=t, v_ego_ms=27.8, carstate=cs, radar_state=rs_clear, live_tracks=None, model_msg=model_msg)
    inp = build_noa_inputs(now_s=t, carstate=cs, lateral_active=True, lane_change_state_str="off",
                           manual_lane_change_active=False, carrot_man=cm, radar_state=rs_clear,
                           sensors=snap, profile=DEFAULT_NOA_PROFILE)
    out = planner.update(inp, noa_enabled=True, nod_experimental_enabled=False)
    desires.append(out.desire)
  assert "laneChangeLeft" in desires


def test_direct_yvrel_fusion_straight_vs_curve():
  fusion = NoaSensorFusion(get_noa_vehicle_profile("KIA_K8_HEV_1ST_GEN"))
  # Straight road (yaw_rate ~ 0): direct yvRel is used immediately without quantization lag
  straight_model = SimpleNamespace(
      position=SimpleNamespace(x=[0.0, 25.0, 50.0], y=[0.0, 0.0, 0.0]),
      orientationRate=SimpleNamespace(z=[0.002, 0.002, 0.002]),
  )
  lt_cutin = SimpleNamespace(points=[
      SimpleNamespace(radarSource="frontRadar", trackId=7, dRel=25.0, yRel=2.4, vRel=-3.0, yvRel=-1.2),
  ])
  snap_s = fusion.update(now_s=1.0, v_ego_ms=25.0, live_tracks=lt_cutin, model_msg=straight_model)
  assert len(snap_s.fwd_tracks) == 1
  assert snap_s.fwd_tracks[0].lat_speed_ms < -1.0  # immediate smooth direct yvRel

  # Tight highway curve (yaw_rate * dRel = 0.03 * 40 = 1.2 > 0.35): falls back to curve-compensated d_path deriv
  # Adjacent car staying in its own lane on curve has model_y=-2.0 and yRel=+2.0 -> d_path=0 constant -> lat_speed=0
  curve_model = SimpleNamespace(
      position=SimpleNamespace(x=[0.0, 20.0, 40.0], y=[0.0, -0.5, -2.0]),
      orientationRate=SimpleNamespace(z=[0.03, 0.03, 0.03]),
  )
  lt_curve = SimpleNamespace(points=[
      SimpleNamespace(radarSource="corner235", trackId=9, dRel=40.0, yRel=5.2, vRel=-2.0, yvRel=-1.2),
  ])
  fusion.update(now_s=2.0, v_ego_ms=25.0, live_tracks=lt_curve, model_msg=curve_model)
  snap_c = fusion.update(now_s=2.05, v_ego_ms=25.0, live_tracks=lt_curve, model_msg=curve_model)
  assert abs(snap_c.fwd_tracks[0].lat_speed_ms) < 0.05  # zero false cut-in on curve!


def test_single_lane_change_finishes_on_lane_crossing_without_double_lc():
  planner = NoaNodPlanner(DEFAULT_NOA_CONFIG)
  t = 10.0
  # Drive through pre-blink (1.3 s) into EXECUTE_LANE_CHANGE
  for _ in range(30):
    out = planner.update(
        _base_inputs(now_s=t, lead_present=True, lead_dist_m=30.0, lead_v_ms=22.0),
        noa_enabled=True, nod_experimental_enabled=False,
    )
    t += 0.05
  assert out.state == NoaState.EXECUTE_LANE_CHANGE
  assert out.desire == "laneChangeLeft"

  # After 1.6 s in EXECUTE_LANE_CHANGE, car center crossed 0.9 s ago -> must complete immediately!
  for i in range(35):
    crossed = (i - 16) * 0.05 if i >= 16 else -1.0
    out = planner.update(
        _base_inputs(now_s=t, lead_present=True, lead_dist_m=30.0, lead_v_ms=22.0, lane_crossed_since_s=crossed),
        noa_enabled=True, nod_experimental_enabled=False,
    )
    t += 0.05
    if "completed_crossed" in out.reason:
      break
  assert "completed_crossed" in out.reason
  assert out.desire == "none"
  assert out.state == NoaState.CRUISE_KEEP
  assert planner._pending_overtake_return is True


def test_post_overtake_automatic_return_to_lane2_and_guards():
  planner = NoaNodPlanner(DEFAULT_NOA_CONFIG)
  guidance = NoaDriverGuidanceTracker()
  t = 10.0

  # 1. Execute left overtake and complete via lane crossing
  for _ in range(30):
    planner.update(_base_inputs(now_s=t, lead_present=True, lead_dist_m=30.0, lead_v_ms=22.0),
                   noa_enabled=True, nod_experimental_enabled=False, overtake_return_enabled=True)
    t += 0.05
  for i in range(35):
    out = planner.update(
        _base_inputs(now_s=t, lead_present=True, lead_dist_m=30.0, lead_v_ms=22.0,
                     lane_crossed_since_s=(i - 15) * 0.05 if i >= 15 else -1.0),
        noa_enabled=True, nod_experimental_enabled=False, overtake_return_enabled=True,
    )
    t += 0.05
    if "completed_crossed" in out.reason:
      break
  assert planner._pending_overtake_return is True

  # 2. Passing the overtaken vehicle on our right (rear-right at -12 m) -> must NOT return yet & no bsdWarning!
  for _ in range(120):  # 6 seconds passing
    snap = _clear_sensors(rear_right_tracks=[
        NoaTrack(track_id=505, source="stock_icon_z5", long_dist_m=-12.0, lat_dist_m=-3.2, rel_speed_ms=-3.0, updated_s=t),
    ])
    out = planner.update(_base_inputs(now_s=t, sensors=snap),
                         noa_enabled=True, nod_experimental_enabled=False, overtake_return_enabled=True)
    assert out.state == NoaState.CRUISE_KEEP
    assert out.desire == "none"
    t += 0.05
  assert planner._overtake_passed_seen is True

  # 3. Passed vehicle is now far behind, BUT another slow truck is 55 m ahead in right lane -> must NOT ping-pong!
  for _ in range(40):
    snap = _clear_sensors(fwd_tracks=[
        NoaTrack(track_id=21, source="live:frontRadar", long_dist_m=55.0, lat_dist_m=-3.3, rel_speed_ms=-6.0, updated_s=t),
    ])
    out = planner.update(_base_inputs(now_s=t, sensors=snap),
                         noa_enabled=True, nod_experimental_enabled=False, overtake_return_enabled=True)
    assert out.desire == "none"
    t += 0.05

  # 4. Right lane completely clear for >1.25 s -> PRE_BLINK_CHECK (right) -> EXECUTE_LANE_CHANGE (laneChangeRight) -> done!
  saw_pre_return = False
  saw_exec_return = False
  saw_guidance_return = False
  for i in range(120):
    inp = _base_inputs(now_s=t, lane_crossed_since_s=(1.0 if saw_exec_return and i > 90 else -1.0))
    out = planner.update(inp, noa_enabled=True, nod_experimental_enabled=False, overtake_return_enabled=True)
    g = guidance.update(inp, out, noa_on=True, nod_on=False, hybrid_nav_map=False)
    if out.state == NoaState.PRE_BLINK_CHECK and out.intent == "overtake_return":
      saw_pre_return = True
      assert out.blinker_req == "right"
      if "복귀" in g.alert_text1:
        saw_guidance_return = True
    if out.state == NoaState.EXECUTE_LANE_CHANGE and out.intent == "overtake_return":
      saw_exec_return = True
      assert out.desire == "laneChangeRight"
    t += 0.05
    if "overtake_return_completed" in out.reason:
      break
  assert saw_pre_return and saw_exec_return and saw_guidance_return
  assert planner._pending_overtake_return is False


def test_overtake_return_can_be_disabled_via_toggle():
  planner = NoaNodPlanner(DEFAULT_NOA_CONFIG)
  planner._pending_overtake_return = True
  planner._overtake_return_armed_s = 1.0
  out = planner.update(_base_inputs(now_s=20.0), noa_enabled=True, nod_experimental_enabled=False,
                       overtake_return_enabled=False)
  assert out.desire == "none"
  assert planner._pending_overtake_return is False


def test_ramp_exit_beside_solid_shoulder_waits_calmly_without_false_warning():
  planner = NoaNodPlanner(DEFAULT_NOA_CONFIG)
  guidance = NoaDriverGuidanceTracker()
  snap = _clear_sensors(
      right_clearance=NoaSideClearance(clearance_m=1.9, confirm_frames=0, blocked=True, is_stale=False, source="model_road_edge"),
  )
  inp = _base_inputs(now_s=10.0, nav_active=True, turn_type="exit_right", dist_to_turn_m=900.0,
                     right_line_solid=True, sensors=snap)
  out = planner.update(inp, noa_enabled=True, nod_experimental_enabled=False)
  g = guidance.update(inp, out, noa_on=True, nod_on=False, hybrid_nav_map=False)
  assert out.state == NoaState.RAMP_DECEL_EXIT
  assert "ramp_exit_wait" in out.reason
  assert not out.speed_limit_active  # 900 m > 600 m decel start -> zero premature braking!
  assert g.alert_sound != "bsdWarning"


def test_kick_blinker_pre_blink_and_driver_stalk_override():
  """Verify DesireHelper + CanfdBlinkerKick pre-blink isolation and instant driver-stalk override."""
  import sys
  from openpilot.cereal import log
  from openpilot.selfdrive.controls.lib.desire_helper import DesireHelper
  from openpilot.selfdrive.controls.lib.desire_lib.constants import LaneChangeDirection

  # Import blink_policy directly to verify end-to-end autoTurnSignalLaneChange consumption
  jetlink_dir = Path(__file__).resolve().parents[4] / "tools" / "jetlink"
  if str(jetlink_dir) not in sys.path:
    sys.path.insert(0, str(jetlink_dir))
  from blink_policy import AutomaticSignals, Policy

  dh = DesireHelper(fingerprint="KIA_K8_HEV_1ST_GEN", kick_supported=True, boundary_indicator_supported=True)
  dh._noa_cfg_ts = 1e12  # freeze params refresh for unit test
  dh._noa_enabled = True
  dh._noa_overtake_return = True
  dh._noa_nod_enabled = False
  dh._noa_nav_map = False
  dh._noa_dry_run = False

  model_msg = log.ModelDataV2.new_message()
  model_msg.position.x = [0.0, 20.0, 40.0]
  model_msg.position.y = [0.0, 0.0, 0.0]
  model_msg.orientationRate.z = [0.0] * 33
  model_msg.laneLines = [log.XYZTData.new_message(y=[v] * 33) for v in (-5.0, -1.8, 1.8, 5.0)]
  model_msg.laneLineProbs = [0.5, 0.9, 0.9, 0.5]
  model_msg.roadEdges = [log.XYZTData.new_message(y=[-6.0] * 33), log.XYZTData.new_message(y=[6.0] * 33)]
  model_msg.meta.desireState = [0.0] * 8

  cm = SimpleNamespace(
      atcType="none", carrotCmd="", carrotCmdIndex=0, xTurnInfo=-1, xDistToTurn=0.0,
      vehicleNaviJunctionType=0, vehicleNaviJunctionSide=0, vehicleNaviJunctionDistance=0.0,
      externalRouteActive=False, activeCarrot=0, nRoadLimitSpeed=100, szPosRoadName="고속도로", trafficState=0,
  )
  rs = SimpleNamespace(
      leadOne=SimpleNamespace(status=True, dRel=32.0, vLeadK=21.0, vLead=21.0),
      leadLeft=SimpleNamespace(status=False), leadRight=SimpleNamespace(status=False),
      leadCutInRisk=SimpleNamespace(status=False), leadsLeft=[], leadsRight=[],
  )

  def _make_cs(*, left_lamp=False, right_lamp=False, driver_dir=0, r_count=0):
    return SimpleNamespace(
        vEgo=27.8, aEgo=0.0, vCruise=100.0, cruiseState=SimpleNamespace(speedCluster=0.0, speed=0.0),
        canValid=True, trailerConnected=False, steeringPressed=False, steeringTorque=0.0,
        steeringAngleDeg=0.0, leftBlinker=left_lamp, rightBlinker=right_lamp,
        leftBlindspot=False, rightBlindspot=False, leftLaneLine=10, rightLaneLine=10,
        gearShifter="drive", turnSignalDriverValid=True, turnSignalDriverDirection=driver_dir,
        leftBlinkerStalkCount=0, rightBlinkerStalkCount=r_count, blinkerLever=0, blinkerLamp=0,
        stockDisplayIconMonoTime=0, stockLaneGeometry=SimpleNamespace(receivedMonoTime=0),
        stockNaviCurves=[],
    )

  auto_sig = AutomaticSignals()
  policy = Policy()
  # Prime policy armed state (valid, no automatic signal yet)
  policy.update(100.0, 2, True, [], 27.8, 0.0, "drive", False, None, True)

  # 1. Warm up road edges (3 frames) -> enters PRE_BLINK_CHECK (left)
  for _ in range(4):
    dh.update(_make_cs(), model_msg, True, 0.0, cm, rs, indicator_valid=True)

  assert dh.auto_turn_signal == LaneChangeDirection.left
  assert dh.auto_turn_signal_lane_change is True  # CRITICAL FIX: True already during 1.3s PRE_BLINK_CHECK!
  assert dh.boundary_indicator.blocked & 1  # lamp ownership reserved before echo!

  # Verify modeld -> blink_source -> blink_policy roundtrip immediately activates PRE_BLINK_CHECK!
  model_msg.meta.autoTurnSignal = dh.auto_turn_signal
  model_msg.meta.autoTurnSignalLaneChange = dh.auto_turn_signal_lane_change
  lane_str = str(model_msg.meta.autoTurnSignal) if model_msg.meta.autoTurnSignalLaneChange else None
  auto = auto_sig.update(100.1, 2, True, 0.0, "none", "none", "none", lane_str, use_travel=True)
  assert auto == ("lane", "left")
  _, hold = policy.update(100.1, 2, True, [], 27.8, 0.0, "drive", False, auto, True)
  assert hold is not None and hold["direction"] == "left" and hold["source"] == "lane"

  # 2. Next frame: physical K8 PE left lamp echoes back (leftBlinker=True, turnSignalDriverDirection=0)
  # Must NOT trigger driver_blinker_override or openpilot manual lane change!
  dh.update(_make_cs(left_lamp=True, driver_dir=0), model_msg, True, 0.0, cm, rs, indicator_valid=True)
  assert dh._noa_planner.state == NoaState.PRE_BLINK_CHECK
  assert dh.auto_turn_signal == LaneChangeDirection.left
  assert dh.auto_turn_signal_lane_change is True

  # 3. Real driver presses RIGHT stalk (driver_dir=2, r_count=1) -> NOA must yield IMMEDIATELY!
  dh.update(_make_cs(right_lamp=True, driver_dir=2, r_count=1), model_msg, True, 0.0, cm, rs, indicator_valid=True)
  assert dh._noa_planner.state == NoaState.CRUISE_KEEP
  assert dh.driver_blinker_state == 2


def test_mutual_exclusion_and_cached_reader(tmp_path: Path):
  assert compute_mutual_exclusion_updates(KEY_NOA, 1) == {KEY_ATC: 0}
  assert compute_mutual_exclusion_updates(KEY_ATC, 2) == {KEY_NOA: 0, KEY_NOD: 0}
  assert reconcile_backup_values({KEY_ATC: 2, KEY_NOA: 1})[KEY_ATC] == 0

  dec_pure = resolve_runtime_arbiter(0, True, False, True, JetlinkStatus(True, True, True), hybrid_nav_map=False)
  assert dec_pure.owner == ActiveDriveOwner.NOA_NOD and dec_pure.mask_nav_model_inputs and not dec_pure.allow_atc
  dec_hyb = resolve_runtime_arbiter(0, True, False, True, JetlinkStatus(True, True, True), hybrid_nav_map=True)
  assert dec_hyb.owner == ActiveDriveOwner.NOA_NOD and not dec_hyb.mask_nav_model_inputs and dec_hyb.allow_mapsd_noo_demand

  p = tmp_path / "noa_state.json"
  write_noa_shared_state(active=True, mode="HIGHWAY_NOA", state="CRUISE_KEEP", v_target_kph=95.0,
                         speed_limit_active=False, dry_run=False, path=p, now_monotonic=100.0)
  reader = CachedNoaStateReader(path=p, min_interval_s=0.10)
  s1 = reader.read(now_monotonic=100.01)
  assert s1 is not None and s1["speed_limit_active"] is False
  p.unlink()
  # Still cached within 0.10 s interval
  assert reader.read(now_monotonic=100.05) is not None
  # Refreshed after 0.10 s -> None
  assert reader.read(now_monotonic=100.15) is None


def test_capnp_context_avoids_missing_field_exception_overhead():
  """Guard against pycapnp's ~730 us C++ KjException on missing fields (highway/linkClass)."""
  import time
  from openpilot.cereal import car

  cs_msg = car.CarState.new_message()
  cs_msg.vEgo = 25.0
  cs_msg.vCruise = 90.0
  cs_msg.init("stockNaviCurves", 2)
  cs_reader = cs_msg.as_reader()
  cm = SimpleNamespace(
      xTurnInfo=-1, xDistToTurn=0.0, vehicleNaviJunctionType=0, vehicleNaviJunctionSide=0,
      vehicleNaviJunctionDistance=0.0, externalRouteActive=False, activeCarrot=0,
      nRoadLimitSpeed=100, szPosRoadName="고속도로", trafficState=0,
  )
  # Warmup + measure 100 calls: missing-field KjException would take > 70 ms (700 us/call)
  classify_road_category(cm, cs_reader, None, DEFAULT_NOA_CONFIG)
  t0 = time.perf_counter()
  for _ in range(100):
    rc, is_hwy = classify_road_category(cm, cs_reader, None, DEFAULT_NOA_CONFIG)
  per_call_us = (time.perf_counter() - t0) / 100.0 * 1e6
  assert rc == 0 and is_hwy is True
  assert per_call_us < 150.0, f"pycapnp missing-field overhead regression: {per_call_us:.1f} us/call"


def test_desire_helper_noa_ipc_throttling(monkeypatch):
  """Verify steady cruise throttles /dev/shm IPC to ~4 Hz while state transitions write immediately."""
  import openpilot.common.noa_mutual_exclusion as nme
  from openpilot.cereal import log
  from openpilot.selfdrive.controls.lib.desire_helper import DesireHelper

  writes = []
  monkeypatch.setattr(nme, "write_noa_shared_state", lambda **kw: writes.append(kw))

  dh = DesireHelper(fingerprint="KIA_K8_HEV_1ST_GEN", kick_supported=True, boundary_indicator_supported=True)
  dh._noa_cfg_ts = 1e12
  dh._noa_enabled = True

  model_msg = log.ModelDataV2.new_message()
  model_msg.position.x = [0.0, 20.0, 40.0]
  model_msg.position.y = [0.0, 0.0, 0.0]
  model_msg.orientationRate.z = [0.0] * 33
  model_msg.laneLines = [log.XYZTData.new_message(y=[v] * 33) for v in (-5.0, -1.8, 1.8, 5.0)]
  model_msg.laneLineProbs = [0.5, 0.9, 0.9, 0.5]
  model_msg.roadEdges = [log.XYZTData.new_message(y=[-6.0] * 33), log.XYZTData.new_message(y=[6.0] * 33)]
  model_msg.meta.desireState = [0.0] * 8

  cs = SimpleNamespace(
      vEgo=27.8, aEgo=0.0, vCruise=100.0, cruiseState=SimpleNamespace(speedCluster=0.0, speed=0.0),
      canValid=True, trailerConnected=False, steeringPressed=False, steeringTorque=0.0,
      steeringAngleDeg=0.0, leftBlinker=False, rightBlinker=False,
      leftBlindspot=False, rightBlindspot=False, leftLaneLine=10, rightLaneLine=10,
      gearShifter="drive", turnSignalDriverValid=True, turnSignalDriverDirection=0,
      leftBlinkerStalkCount=0, rightBlinkerStalkCount=0, blinkerLever=0, blinkerLamp=0,
      stockDisplayIconMonoTime=0, stockLaneGeometry=SimpleNamespace(receivedMonoTime=0),
      stockNaviCurves=[],
  )
  cm = SimpleNamespace(
      atcType="none", carrotCmd="", carrotCmdIndex=0, xTurnInfo=-1, xDistToTurn=0.0,
      vehicleNaviJunctionType=0, vehicleNaviJunctionSide=0, vehicleNaviJunctionDistance=0.0,
      externalRouteActive=False, activeCarrot=0, nRoadLimitSpeed=100, szPosRoadName="고속도로", trafficState=0,
  )
  rs = SimpleNamespace(
      leadOne=SimpleNamespace(status=False, dRel=200.0, vLeadK=27.8, vLead=27.8),
      leadLeft=SimpleNamespace(status=False), leadRight=SimpleNamespace(status=False),
      leadCutInRisk=SimpleNamespace(status=False), leadsLeft=[], leadsRight=[],
  )

  # 10 consecutive ticks within 0.05 s total (identical steady CRUISE_KEEP) -> should write only ONCE!
  t_fake = [1000.0]
  import openpilot.selfdrive.controls.lib.desire_helper as dh_mod
  monkeypatch.setattr(dh_mod.time, "monotonic", lambda: t_fake[0])
  for _ in range(10):
    dh.update(cs, model_msg, True, 0.0, cm, rs, indicator_valid=True)
    t_fake[0] += 0.005
  assert len(writes) == 1

  # Advance 0.30 s (>= 0.25 s heartbeat) -> writes heartbeat
  t_fake[0] += 0.30
  dh.update(cs, model_msg, True, 0.0, cm, rs, indicator_valid=True)
  assert len(writes) == 2

  # Immediate state change (lat_active=False -> OFF) -> writes IMMEDIATELY even 0.01 s later!
  t_fake[0] += 0.01
  dh.update(cs, model_msg, False, 0.0, cm, rs, indicator_valid=True)
  assert len(writes) == 3 and writes[-1]["active"] is False
