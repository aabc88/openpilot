from dataclasses import replace
from pathlib import Path
from types import SimpleNamespace as NS
import sys

import pytest

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "cluster"))

from cluster_models import DetectedVehicle, RadarPoint
from cluster_object_types import DisplayIcon, classify_targets
from cluster_route_replay import RouteLogParser, raw_display_icons


def track(track_id=2415, distance=10.9, lateral=3.4, stamp=2.03):
    return RadarPoint(str(track_id), distance, lateral, "cornerRadar", valid=1, measured_at=stamp, identity_since=1.8)


def classify(points, icons, now=2.05, detections=(), since=None):
    return classify_targets(detections, points, icons, 2.04, now, 2.03, since or {})


def test_side_truck_tolerance_requires_lateral_agreement_and_mutual_uniqueness():
    icon = DisplayIcon(3, "truck", 13.2, 2.9)
    point = track()
    assert classify((point,), (icon,))[1][0].object_kind == "truck"
    for other in (replace(icon, kind="car"), replace(icon, lateral=2.2), replace(icon, zone=2)):
        assert not classify((point,), (other,))[1][0].object_kind
    assert all(not p.object_kind for p in classify((point, track(2500, 12.)), (icon,))[1])
    # The stock generic box competes only if its own position fits the point.
    overlap = replace(icon, kind="", distance=11.5)
    separated = replace(icon, kind="")
    assert not classify((point,), (icon, overlap))[1][0].object_kind
    assert classify((point,), (icon, separated))[1][0].object_kind == "truck"


def test_no_class_on_old_or_future_packet_predicted_point_or_replaced_track():
    icon = DisplayIcon(3, "truck", 11., 3.)
    point = track()
    for now in (2.02, 2.141):
        assert not classify((point,), (icon,), now)[1][0].object_kind
    for bad in (replace(point, valid=0), replace(point, measured_at=1.5), replace(point, identity_since=2.05)):
        assert not classify((bad,), (icon,))[1][0].object_kind
    lead = DetectedVehicle("L1", 11., 3., source="radarState", radar_track_id=3)
    assert not classify((), (icon,), detections=(lead,), since={3: 2.05})[0][0].object_kind
    assert not classify((), (icon,), detections=(replace(lead, radar_track_id=-1),))[0][0].object_kind


def test_received_dbc_front_alt_and_rear_class_codes_and_wrong_side():
    icons = raw_display_icons({"FF_DETECT_ALT": 3, "FF_DISTANCE_ALT": 12., "FF_LATERAL_ALT": .1,
                               "LF_DETECT": 3, "LF_DETECT_DISTANCE": 8.5, "LF_DETECT_LATERAL": 2.8,
                               "RR_DETECT": 12, "RR_DETECT_DISTANCE": 4.2, "RR_DETECT_LATERAL": 2.1})
    assert [(i.zone, i.kind) for i in icons] == [(1, "cone"), (2, "car"), (5, "motorcycle")]
    rear = DetectedVehicle("RR", -4.2, 2.1, source="carState")
    assert classify((), icons, detections=(rear,))[0][0].object_kind == "motorcycle"
    assert not classify((), icons, detections=(replace(rear, label="LR", lateral_m=-2.1),))[0][0].object_kind
    assert not classify((track(distance=.1),), (DisplayIcon(3, "truck", 0., 3.),))[1][0].object_kind


def test_live_typed_carstate_without_raw_can_expires_across_suspend_and_missing_packets():
    parser = RouteLogParser()
    parser.car_fingerprint = "KIA_K8_HEV_PE"
    packet = NS(stockDisplayIconMonoTime=122_040_000_000, stockDisplayIconAgeMs=5,
                stockDisplayIcons=[NS(zone=3, kind="truck", forwardDm=132, lateralDm=29)], canValid=True)
    parser.live_track_radar_points = {"test": track()}
    parser.live_track_radar_t = 2.03

    def frame(now):
        return parser._frame_from_car_state(packet, 2.045, display_time=now, can_clock_offset=120.)

    assert frame(2.06).radar_points[0].object_kind == "truck"
    assert not frame(2.15).radar_points[0].object_kind
    packet.stockDisplayIconAgeMs = 101
    assert not frame(2.06).radar_points[0].object_kind
    packet.stockDisplayIconAgeMs = 5
    packet.stockDisplayIconMonoTime = 0
    assert not frame(2.06).radar_points[0].object_kind
    packet.stockDisplayIconMonoTime = 122_040_000_000
    parser.car_fingerprint = "KIA_EV9"
    assert not frame(2.06).radar_points[0].object_kind


def test_replay_uses_only_full_received_camera_frames_and_clears_empty_packet():
    # DBC little-endian RF icon 5 (truck), 13.2 m forward and 2.9 m right.
    data = ((5 << 136) | (132 << 141) | (29 << 152)).to_bytes(32, "little")
    for front_only in (False, True):
        parser = RouteLogParser()
        parser.front_radar_only = front_only
        parser.car_fingerprint = "KIA_K8_HEV_PE"

        def update(stamp, bus=2, payload=data, service="can"):
            parser._update_can_detections((NS(address=0x162, src=bus, dat=payload),), stamp, service)

        update(2.02, bus=0)
        update(2.025, service="sendcan")
        update(2.03, bus=130)
        update(2.035, payload=data[:-1])
        assert parser.ccnc_display_icons == ()
        update(2.04)
        (icon,) = parser.ccnc_display_icons
        assert (icon.zone, icon.kind) == (3, "truck")
        assert (icon.distance, icon.lateral) == pytest.approx((13.2, 2.9))
        update(2.08, payload=bytes(32))
        assert parser.ccnc_display_icon_t == 2.08
        assert parser.ccnc_display_icons == ()
