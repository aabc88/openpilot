from openpilot.selfdrive.carrot.stock_navi_shadow import StockNaviShadow


NS = 1_000_000_000


def send(shadow, seconds, address, payload, bus=0):
  if isinstance(payload, int):
    payload = payload.to_bytes(8, "little")
  shadow.update_frame(round(seconds * NS), address, bus, payload)


def motion(shadow, seconds, speed=10.0, valid=True):
  shadow.update_motion(round(seconds * NS), speed, valid)


def segment(offset, path, state, attributes=0):
  return offset | (path << 13) | (state << 22) | (attributes << 32)


def stub(offset, marker=169, angle=-7, attributes=0x15, route_bit=1):
  return offset | (8 << 13) | (marker << 24) | (route_bit << 35) | ((angle & 255) << 40) | (attributes << 48)


def test_shadow_aligns_pending_can_with_motion_and_pairs_verified_wire_shapes():
  shadow = StockNaviShadow()
  motion(shadow, 0)
  send(shadow, .1, 0x4B9, segment(120, 8, 1))
  send(shadow, .2, 0x4BF, stub(120))
  send(shadow, .24, 0x4BF, stub(120))
  send(shadow, .25, 0x4C1, segment(121, 9, 0, 0x25))
  motion(shadow, .3)
  assert shadow.snapshot(300_000_000)["status"] == "unpaired"

  motion(shadow, .7)
  send(shadow, .72, 0x4BF, stub(115, 73, 2, 0x25))
  send(shadow, .78, 0x4B4, (8 << 13) | (5 << 59))
  motion(shadow, .8)
  result = shadow.snapshot(900_000_000)
  row = result["candidate"]
  assert result["candidateCount"] == 1
  assert result["positionLaneCode"] == 5
  assert result["status"] == "ready"
  assert result["routeState"] == 1 and result["routeAgeS"] == .8
  assert row["direction"] == "left" and row["angleDeg"] == -9.84375
  assert row["ageS"] == .7 and row["remainingM"] == 113.0
  assert row["routeBit"] == 1 and row["routeStateAtReception"] == 1
  assert row["uncertainty"] == "road_geometry_only"
  alternate, = row["alternatives"]
  assert alternate["direction"] == "right" and alternate["residualM"] == .2
  assert alternate["child"]["attributes"] == 0x25 and alternate["child"]["residualM"] == 1.3


def test_pending_can_does_not_use_future_receipts_and_leaves_stale_geometry_for_logs():
  shadow = StockNaviShadow()
  motion(shadow, 0)
  send(shadow, .1, 0x4B9, segment(0, 8, 1))
  send(shadow, .2, 0x4BF, stub(1300, angle=-57))
  assert shadow.snapshot(0)["status"] == "route_unknown"
  assert shadow.snapshot(0)["candidate"] is None
  for i in range(1, 24):
    motion(shadow, i / 10)
  result = shadow.snapshot(2_300_000_000)
  assert result["status"] == "route_stale"
  assert result["candidate"]["remainingM"] == 1279
  assert result["candidate"]["angleDeg"] == -80.15625
  assert shadow.snapshot(2_600_000_000)["status"] == "no_motion"


def test_standstill_noise_preserves_route_history():
  shadow = StockNaviShadow()
  motion(shadow, 0, speed=0)
  send(shadow, .1, 0x4B9, segment(0, 8, 1))
  send(shadow, .2, 0x4BF, stub(120))
  motion(shadow, .3, speed=-.0007)
  assert shadow.snapshot(300_000_000)["candidate"]["remainingM"] == 120
  motion(shadow, .4, speed=-.1)
  assert shadow.snapshot(400_000_000)["candidate"] is None


def test_route_reset_route_change_and_invalid_motion_clear_old_candidate():
  shadow = StockNaviShadow()
  motion(shadow, 0)
  send(shadow, .1, 0x4B9, segment(0, 8, 1))
  send(shadow, .2, 0x4BF, stub(25))
  send(shadow, .3, 0x4B9, segment(0, 8, 0))
  motion(shadow, .3)
  assert shadow.snapshot(300_000_000)["candidate"] is None
  assert shadow.snapshot(300_000_000)["status"] == "route_inactive"

  send(shadow, .4, 0x4BF, stub(30, route_bit=0))
  send(shadow, .5, 0x4B9, segment(0, 0, 2))
  motion(shadow, .5)
  assert shadow.snapshot(500_000_000)["candidate"] is None
  assert shadow.snapshot(500_000_000)["status"] == "route_reset"

  send(shadow, .55, 0x4B9, segment(0, 8, 1))
  send(shadow, .6, 0x4BF, stub(15))
  motion(shadow, .6)
  assert shadow.snapshot(600_000_000)["status"] == "unpaired"
  motion(shadow, .55, valid=False)
  assert shadow.snapshot(600_000_000)["status"] == "unpaired"
  motion(shadow, .6, valid=False)
  assert shadow.snapshot(600_000_000)["status"] == "no_motion"
  motion(shadow, .8)
  assert shadow.snapshot(800_000_000)["candidate"] is None


def test_filters_bad_frames_and_retains_straight_and_farther_evidence():
  shadow = StockNaviShadow()
  motion(shadow, 0)
  send(shadow, .1, 0x4B9, segment(0, 8, 1))
  send(shadow, .12, 0x4BF, stub(1), bus=130)
  send(shadow, .13, 0x4BF, stub(1), bus=1)
  send(shadow, .14, 0x4BF, b"\xff" * 8)
  send(shadow, .15, 0x4BF, b"\x00" * 7)
  send(shadow, .16, 0x4BF, stub(8191))
  send(shadow, .17, 0x4BF, stub(1, marker=4))
  send(shadow, .2, 0x4BF, stub(30, angle=0))
  send(shadow, .3, 0x4BF, stub(60, angle=2))
  send(shadow, .4, 0x4BF, stub(150, angle=-57))
  send(shadow, .3, 0x4BF, stub(2))
  motion(shadow, .5)
  result = shadow.snapshot(500_000_000)
  assert result["candidateCount"] == 3
  assert result["candidate"]["direction"] == "right"
  assert result["nearestStub"]["direction"] == "straight"
  assert result["otherTurns"][0]["angleDeg"] == -80.15625

  motion(shadow, 1.2)
  assert shadow.snapshot(1_200_000_000)["candidate"] is None


def test_does_not_label_an_unconfirmed_alternate_ready():
  shadow = StockNaviShadow()
  motion(shadow, 0)
  send(shadow, .1, 0x4B9, segment(0, 8, 1))
  send(shadow, .2, 0x4BF, stub(120))
  send(shadow, .25, 0x4C1, segment(120, 9, 0, 0x15))
  motion(shadow, .3)
  send(shadow, .65, 0x4BF, stub(116, 73, 2, 0x25))
  motion(shadow, .7)
  result = shadow.snapshot(700_000_000)
  assert result["status"] == "unpaired"
  assert result["candidate"]["alternatives"][0]["child"] is None
