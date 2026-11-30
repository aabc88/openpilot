from types import SimpleNamespace

from openpilot.selfdrive.carrot.server.services.stock_navi_probe import K8_FINGERPRINT, probe_stock_navi


NS = 1_000_000_000
WALL = 1_796_000_000 * NS


class Event(SimpleNamespace):
  def which(self):
    return self.service


def event(seconds, service, valid=True, **content):
  data = content if service == "can" else SimpleNamespace(**content)
  if service == "can":
    data = data["frames"]
  return Event(logMonoTime=round(seconds * NS), service=service, valid=valid, **{service: data})


def car_params(fingerprint=K8_FINGERPRINT):
  return event(0, "carParams", carFingerprint=fingerprint)


def speed(seconds, mps=10.0, gear="drive", valid=True):
  return event(seconds, "carState", vEgo=mps, gearShifter=gear, canValid=valid)


def drive(count=51):
  return [speed(i / 10) for i in range(count)]


def can(seconds, address, bits, source=0):
  raw = bits.to_bytes(8, "little") if isinstance(bits, int) else bits
  return event(seconds, "can", frames=[SimpleNamespace(src=source, address=address, dat=raw)])


def segment(offset, path, state, attributes=0):
  return offset | (path << 13) | (state << 22) | (attributes << 32)


def stub(offset, marker=169, angle=-7, attributes=0x15, route_bit=1):
  return offset | (8 << 13) | (marker << 24) | (route_bit << 35) | ((angle & 255) << 40) | (attributes << 48)


def probe(events, **kwargs):
  return probe_stock_navi(sorted(events, key=lambda row: row.logMonoTime), **kwargs)


def test_pairs_moving_offsets_and_exposes_branch_context_without_claiming_guidance():
  events = [car_params(), *drive()]
  for t in (0, 4):
    events.append(event(t, "clocks", wallTimeNanos=WALL + t * NS))
  events += [
    can(.2, 0x4B9, segment(10, 8, 1)),
    can(.4, 0x4B4, (8 << 13) | (4 << 59)),
    can(.6, 0x4B4, (40 << 13) | (4 << 59)),
    can(.9, 0x4B4, (8 << 13) | (6 << 59)),
    can(.5, 0x4C1, segment(25, 9, 0, 0x25)),
    can(1, 0x4BF, stub(20)),
    can(1.04, 0x4BF, stub(20)),
    can(1.5, 0x4BF, stub(15, 73, 2, 0x25)),
    can(2, 0x4BF, stub(10, 1, -100)),
    can(4, 0x4BF, stub(20, angle=1)),
  ]
  result = probe(events)
  assert result["supported"] and not result["truncated"]
  assert [r["code"] for r in result["laneChanges"]] == [4, 6]
  assert result["routeStates"][0]["state"] == 1
  assert result["contexts"][0]["path"] == 9
  matched, unpaired = result["candidates"]
  assert matched["angleDeg"] == -9.84375 and matched["direction"] == "left"
  assert matched["quality"] == "paired" and matched["uncertainty"] == "road_geometry_only"
  assert matched["seconds"] == 1 and matched["kst"].endswith("+09:00")
  assert matched["estimatedSeconds"] == 3 and matched["anchorM"] == 30
  assert matched["estimatedRemainingM"] == 0 and matched["routeState"] == 1
  branch, side = matched["alternatives"]
  assert branch["marker"] == 73 and branch["direction"] == "right"
  assert matched["laneFowRaw"] == 0x15 and branch["laneFowRaw"] == 0x25
  assert branch["path9Match"] is True and branch["residualM"] == 0
  assert side["marker"] == 1 and side["path9Match"] is None
  assert unpaired["quality"] == "unpaired" and unpaired["routeState"] is None
  assert unpaired["estimatedSeconds"] is None and unpaired["estimatedRemainingM"] == 10


def test_does_not_cross_a_route_reset_for_pairing_or_distance_estimation():
  events = [car_params(), *drive(),
            can(.2, 0x4B9, segment(0, 8, 1)),
            can(.5, 0x4BF, stub(20)),
            can(.7, 0x4B9, segment(0, 0, 2)),
            can(.9, 0x4B9, segment(0, 8, 1)),
            can(1, 0x4BF, stub(15, 73, 2)),
            can(1.2, 0x4BF, stub(17))]
  result = probe(events)
  prior, after = result["candidates"]
  assert [row["state"] for row in result["routeStates"]] == [1, 2, 1]
  assert prior["estimatedSeconds"] is None and prior["estimatedRemainingM"] is None
  assert prior["quality"] == "unpaired"
  assert result["unpairedAlternatives"][0]["marker"] == 73
  assert after["estimatedSeconds"] == 2.9


def test_motion_gap_or_reversing_prevents_a_continuous_projection():
  events = [car_params(), *drive(10), speed(1, gear="reverse"), speed(2), speed(2.4),
            can(.5, 0x4BF, stub(11)), can(1.05, 0x4BF, stub(5, 73, 1))]
  result = probe(events)
  assert result["candidates"][0]["estimatedSeconds"] is None
  assert result["candidates"][0]["estimatedRemainingM"] is None
  assert result["candidates"][0]["quality"] == "unpaired"


def test_vehicle_and_can_origin_checks_reject_unsupported_or_untrusted_frames():
  events = [can(1, 0x4BF, stub(12)),
            can(1.1, 0x4BF, stub(12), source=130),
            can(1.2, 0x4BF, stub(12), source=1),
            can(1.3, 0x4BF, b"\xff" * 8),
            can(1.4, 0x4BF, stub(12).to_bytes(8, "little") + b"\x00"),
            can(1.5, 0x4BF, stub(8191)),
            can(1.6, 0x4BF, stub(12, marker=4))]
  assert probe(events)["candidates"] == []
  assert not probe([car_params("OTHER"), *events])["supported"]
  assert not probe([car_params(), car_params("OTHER"), *events])["supported"]
  accepted = probe([car_params(), *events])
  assert len(accepted["candidates"]) == 1
  assert "raw" not in accepted["candidates"][0]


def test_limits_rows_and_omits_wall_clock_when_logged_offsets_disagree():
  events = [car_params(), *drive(),
            event(0, "clocks", wallTimeNanos=WALL),
            event(2, "clocks", wallTimeNanos=WALL + 4 * NS)]
  events += [can(i, 0x4BF, stub(i * 10)) for i in range(1, 4)]
  result = probe(events, max_items=2)
  assert len(result["candidates"]) == 2
  assert result["counts"]["candidates"] == 3 and result["truncated"]
  assert all(row["kst"] is None for row in result["candidates"])


def test_playback_time_skips_cached_metadata_and_stops_on_invalid_final_motion():
  events = [car_params(), event(0, "initData"), speed(10), speed(10.1),
            can(10.05, 0x4BF, stub(0)), can(10.06, 0x4BF, stub(25)), speed(10.2, valid=False)]
  result = probe(events)
  assert result["durationSeconds"] == .2
  at_reception, unreached = result["candidates"]
  assert at_reception["seconds"] == .05 and at_reception["estimatedSeconds"] == .05
  assert unreached["estimatedSeconds"] is None and unreached["estimatedRemainingM"] is None


def test_observes_physical_transport_and_decodes_ev4_tbt_without_guessing_unknown_payloads():
  wrapped = b"\0" * 8 + stub(12, 73, 2, 0x25).to_bytes(8, "little") + b"\0" * 8
  tbt = bytearray(24)
  tbt[8] = 0x46
  tbt[12] = 125
  tbt[20] = 70
  changed = bytearray(tbt)
  changed[8] = 0x43
  invalid = bytearray(tbt)
  invalid[3] = 1
  echoed = event(2, "sendcan", frames=[SimpleNamespace(src=0, address=0x2A3, dat=tbt)])
  events = [car_params("KIA_EV4"), can(1, 0x09A, wrapped), can(1.02, 0x09A, wrapped),
            can(1.1, 0x363, b"\0" * 16), can(1.2, 0x380, b"\0" * 16),
            can(2, 0x2A3, tbt), can(2.1, 0x2A3, tbt), can(2.2, 0x2A3, invalid),
            can(2.3, 0x2A3, changed), can(2.4, 0x2A3, tbt, source=2),
            can(2.5, 0x2A3, tbt, source=130), can(2.6, 0x2A3, b"\0" * 32, source=1), echoed]
  result = probe(events)
  assert result["supported"] and result["candidates"] == []
  assert result["transport"] == [
    {"address": "0x09A", "bus": 0, "dlc": 24, "role": "stub", "count": 2},
    {"address": "0x2A3", "bus": 0, "dlc": 24, "role": "tbt", "count": 4},
    {"address": "0x2A3", "bus": 1, "dlc": 32, "role": "camera", "count": 1},
    {"address": "0x2A3", "bus": 2, "dlc": 24, "role": "tbt", "count": 1},
    {"address": "0x363", "bus": 0, "dlc": 16, "role": "position", "count": 1},
    {"address": "0x380", "bus": 0, "dlc": 16, "role": "observed", "count": 1},
  ]
  assert len(result["wrappedStubs"]) == 1 and result["wrappedStubs"][0]["laneFowRaw"] == 0x25
  assert [(row["direction"], row["distanceM"]) for row in result["ev4Tbt"]] == [("left", 125), ("right", 125)]
  assert result["ev4Tbt"][0]["seconds"] == 1 and result["ev4Tbt"][0]["nextDistanceM"] == 70
  assert probe(events, include_2a3=False)["ev4Tbt"] == []
  assert probe([car_params(), *events[1:]])["ev4Tbt"] == result["ev4Tbt"]
