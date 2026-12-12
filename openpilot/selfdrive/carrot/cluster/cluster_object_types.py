"""Match one current K8 stock icon to one current display target, in metres."""
from dataclasses import dataclass, replace
import math

ZONE_LABELS = ("FF", "FF_ALT", "LF", "RF", "LR", "RR")
KINDS = frozenset(("car", "truck", "person", "bicycle", "motorcycle", "cone"))
ICON_MAX_AGE_S = .1
# Platforms with verified CCNC zone positions, class codes and camera-bus mapping.
CCNC_ICON_PLATFORMS = frozenset({"KIA_K8_HEV_PE"})


@dataclass(frozen=True, slots=True)
class DisplayIcon:
    zone: int
    kind: str
    distance: float
    lateral: float

    def matches(self, target) -> bool:
        x, y = target.longitudinal_m, target.lateral_m
        if self.distance <= .2 or abs(x) <= .2 or not (math.isfinite(x) and math.isfinite(y)):
            return False
        if (x < 0) != (self.zone >= 4):
            return False
        if self.zone >= 2:
            if self.lateral < .4 or (y < 0) != (self.zone in (2, 4)):
                return False
        elif abs(y) > 1.9:
            return False
        # In 50e/012 the truck's corner reflection is about 2 m behind the
        # right-front display anchor. Allow that only for an adjacent truck,
        # while requiring agreement laterally and a unique track as before.
        side_truck = self.kind == "truck" and self.zone in (2, 3)
        return (abs(abs(x) - self.distance) <= (2.65 if side_truck else 1.5) and
                abs(abs(y) - self.lateral) <= (.85 if side_truck else 1.))


def classify_targets(detections, points, icons, icon_t, now, radar_t, radar_id_since):
    if not icons or not 0 <= now - icon_t <= ICON_MAX_AGE_S + 1e-6:
        return detections, points

    point_hits = [[] for _ in icons]
    detection_hits = [[] for _ in icons]
    for i, icon in enumerate(icons):
        for j, point in enumerate(points):
            if (point.valid == 1 and point.measured_at is not None and
                0 <= now - point.measured_at <= .15 and icon.matches(point)):
                point_hits[i].append(j)
        for j, vehicle in enumerate(detections):
            if not icon.matches(vehicle):
                continue
            if vehicle.source in ("carState", "CAN 0x162", "CAN 0x1ea"):
                if vehicle.label != ZONE_LABELS[icon.zone]:
                    continue
            elif vehicle.source == "radarState" and vehicle.radar_track_id in radar_id_since:
                if not 0 <= now - radar_t <= .15:
                    continue
            else:
                continue
            detection_hits[i].append(j)

    def unique_hits(matches):
        occurrences = {}
        for row in matches:
            for j in row:
                occurrences[j] = occurrences.get(j, 0) + 1
        return occurrences

    point_counts = unique_hits(point_hits)
    detection_counts = unique_hits(detection_hits)
    updated_points, updated_detections = list(points), list(detections)
    for i, icon in enumerate(icons):
        # The same physical return may already appear once in each channel
        # (corner point, fused radar lead, stock summary). Multiple different
        # tracks in either channel make the association ambiguous.
        ps, ds = point_hits[i], detection_hits[i]
        fused = {detections[j].radar_track_id for j in ds if detections[j].source == "radarState"}
        if (icon.kind not in KINDS or len(ps) > 1 or len(fused) > 1 or
            any(point_counts[j] != 1 for j in ps) or any(detection_counts[j] != 1 for j in ds)):
            continue
        if ps:
            point = points[ps[0]]
            if point.identity_since is not None and icon_t < point.identity_since:
                continue
            updated_points[ps[0]] = replace(point, object_kind=icon.kind)
        for j in ds:
            if detections[j].source == "radarState" and radar_id_since[detections[j].radar_track_id] > icon_t:
                continue
            updated_detections[j] = replace(detections[j], object_kind=icon.kind)
    return tuple(updated_detections), tuple(updated_points)
