from opendbc.car.hyundai.atc_shadow import AtcShadowTracker, classify_atc_shadow_stub


def stub(offset=300, spf=0, btype=169, rattr=0x08, angle=-90.0, path=8, lane=0x21):
  return {
    "STUB_OFFSET": offset,
    "STUB_PATH_INDEX": path,
    "STUB_SUB_PATH_FLAGS": spf,
    "STUB_BRANCH_TYPE": btype,
    "STUB_ROAD_ATTR": rattr,
    "STUB_TURN_ANGLE": angle,
    "STUB_LANE_FOW": lane,
  }


def test_guidance_left_turn_is_ready():
  classified = classify_atc_shadow_stub(stub())
  assert classified["kind"] == "turn"
  assert classified["x_turn_info"] == 1
  assert classified["ready"] is True
  assert classified["confidence"] == "high"


def test_mpp_turn_is_record_only():
  classified = classify_atc_shadow_stub(stub(rattr=0, angle=90.0))
  assert classified["x_turn_info"] == 2
  assert classified["ready"] is False


def test_fork_and_junction_classification():
  fork = classify_atc_shadow_stub(stub(spf=1, btype=73, angle=30.0))
  assert fork["kind"] == "fork"
  assert fork["x_turn_info"] == 4
  junction = classify_atc_shadow_stub(stub(spf=1, btype=1, angle=-90.0))
  assert junction["kind"] == "junction"
  assert junction["x_turn_info"] == -1
  assert junction["ready"] is False


def test_non_candidate_stubs_are_ignored():
  assert classify_atc_shadow_stub(stub(angle=10.0)) is None
  assert classify_atc_shadow_stub(stub(path=9)) is None
  assert classify_atc_shadow_stub(stub(offset=8191)) is None


def test_tracker_latches_refreshes_and_expires():
  tracker = AtcShadowTracker()
  assert "latched" in tracker.observe(stub(offset=300), 1000.0)
  assert tracker.observe(stub(offset=250), 1050.0) is None
  assert tracker.candidate.remaining(1050.0) == 250.0
  assert "phase=turn-left" in tracker.advance(1260.0)
  assert "expired" in tracker.advance(1331.0)
  assert tracker.candidate is None


def test_farther_candidate_does_not_replace_near_latch():
  tracker = AtcShadowTracker()
  tracker.observe(stub(offset=200, angle=-90.0), 0.0)
  assert tracker.observe(stub(offset=900, angle=90.0), 0.0) is None
  assert tracker.candidate.direction == "left"
