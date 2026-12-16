//! Preserve an existing in-lane model path past a corroborated roadside track.

use crate::{
    car_state::CarState,
    model::{Model, Trajectory},
    radar::{RadarPoint, RadarSource},
};
use openpilot_cereal::log_capnp::{Desire, LaneChangeState};
use openpilot_control_policy::math::interp;

pub const MAX_SENSOR_AGE: f64 = 0.20;
pub const CONFIRM_TIME: f64 = 0.30;
pub const MAX_SAMPLE_GAP: f64 = 0.16;
// Retain the existing conservative clearance envelope for both supported cars.
// EV4 admission does not reduce margins or shorten the swept-path check.
pub const LANE_MARGIN: f64 = 1.20;
pub const EGO_LENGTH: f64 = 5.1;
// Radar returns a point, not a measured outline. Use an inflated vehicle envelope.
pub const OBJECT_LENGTH: f64 = 7.0;
pub const OBJECT_CLEARANCE: f64 = 2.5;
pub const MIN_CLEARANCE_GAIN: f64 = 0.25;
pub const CORNER_RADAR_MEASUREMENT_DELAY_S: f64 = 0.05;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LaneAvoidance {
    pub status: &'static str,
    pub side: i8, // obstacle side in model coordinates (right is positive)
    pub strength: f64,
    pub start: f64,
}

impl Default for LaneAvoidance {
    fn default() -> Self {
        Self {
            status: "inactive",
            side: 0,
            strength: 0.0,
            start: 0.0,
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct Obstacle {
    ids: (u64, u64),
    distance: f64,
    y: f64,
    speed: f64,
}

#[derive(Clone, Copy, Debug)]
pub struct ProjectedPoint {
    pub track_id: u64,
    pub source: RadarSource,
    pub d_rel: f64,
    pub y_rel: f64,
    pub v_rel: f64,
    pub yv_rel: f64,
    pub v_lead: f64,
    pub measured: bool,
    pub radar_track_state: u8,
}

pub struct LiveInput<'a> {
    pub now: f64,
    /// `(valid, log_mono_time_ns)` for `modelV2`, `liveTracks`, `carState`, `carControl`, `controlsState`.
    pub services: [(bool, u64); 5],
    pub lat_active: bool,
    pub car: &'a CarState,
    pub can_valid: bool,
    pub atc_active: bool,
    pub model: &'a Model,
    pub tracks_healthy: bool,
    pub tracks_mono_ns: u64,
    pub points: &'a [RadarPoint],
    pub curvature: f64,
    pub front_delay: f64,
}

fn xy(line: &Trajectory) -> Option<(&[f64], &[f64])> {
    let x = line.x.as_slice();
    let y = line.y.as_slice();
    if x.len() < 3
        || y.len() != x.len()
        || !x.iter().all(|v| v.is_finite())
        || !y.iter().all(|v| v.is_finite())
        || x.windows(2).any(|w| w[1] - w[0] <= 0.0)
    {
        return None;
    }
    Some((x, y))
}

struct Geometry<'a> {
    lines: [(&'a [f64], &'a [f64]); 5],
    speeds: &'a [f64],
    edge_padding: [f64; 2],
    first: f64,
    last: f64,
}

impl<'a> Geometry<'a> {
    fn new(model: &'a Model) -> Option<Self> {
        if model.lane_lines.len() < 4
            || model.road_edges.len() < 2
            || model.lane_line_probs.len() < 3
            || model.lane_line_stds.len() < 3
            || model.road_edge_stds.len() < 2
        {
            return None;
        }
        for i in [1, 2] {
            if !((0.85..=1.0).contains(&model.lane_line_probs[i])
                && (0.0..=0.22).contains(&model.lane_line_stds[i]))
            {
                return None;
            }
        }
        for i in [0, 1] {
            if !(0.0..=1.5).contains(&model.road_edge_stds[i]) {
                return None;
            }
        }
        let model_path = xy(&model.position)?;
        let left = xy(&model.lane_lines[1])?;
        let right = xy(&model.lane_lines[2])?;
        let edge_left = xy(&model.road_edges[0])?;
        let edge_right = xy(&model.road_edges[1])?;
        let lines = [model_path, left, right, edge_left, edge_right];
        let speeds = model.velocity.x.as_slice();
        if speeds.len() != model_path.0.len() || !speeds.iter().all(|v| v.is_finite()) {
            return None;
        }
        // A distant, less certain edge is only usable if its inward margin still
        // leaves room for the model path. A noisy edge close to the path vetoes it.
        let edge_padding = [
            1.5 * model.road_edge_stds[0],
            1.5 * model.road_edge_stds[1],
        ];
        let first = lines
            .iter()
            .map(|line| line.0[0])
            .fold(f64::NEG_INFINITY, f64::max);
        let last = lines
            .iter()
            .map(|line| line.0[line.0.len() - 1])
            .fold(f64::INFINITY, f64::min);
        if first > 0.5 {
            return None;
        }
        Some(Self {
            lines,
            speeds,
            edge_padding,
            first,
            last,
        })
    }

    fn clearance(&self, object_x: f64, object_y: f64, object_speed: f64, mut side: i8) -> i8 {
        let near = self.first.max(0.0);
        let far = object_x + OBJECT_LENGTH + EGO_LENGTH;
        if !(far > near && far <= self.last) {
            return 0;
        }
        let steps = ((far - near) * 2.0).ceil() as usize;
        let n = steps + 1;
        let x: Vec<f64> = (0..n)
            .map(|i| {
                if i == steps {
                    far
                } else {
                    near + (far - near) * (i as f64) / (steps as f64)
                }
            })
            .collect();

        let mut path = Vec::with_capacity(n);
        let mut center = Vec::with_capacity(n);
        let mut width_min = f64::INFINITY;
        let mut width_max = f64::NEG_INFINITY;
        for &xi in &x {
            let p = interp(xi, self.lines[0].0, self.lines[0].1).unwrap_or(f64::NAN);
            let l = interp(xi, self.lines[1].0, self.lines[1].1).unwrap_or(f64::NAN);
            let r = interp(xi, self.lines[2].0, self.lines[2].1).unwrap_or(f64::NAN);
            let el = interp(xi, self.lines[3].0, self.lines[3].1).unwrap_or(f64::NAN);
            let er = interp(xi, self.lines[4].0, self.lines[4].1).unwrap_or(f64::NAN);
            let w = r - l;
            if w < width_min {
                width_min = w;
            }
            if w > width_max {
                width_max = w;
            }
            if p < l.max(el + self.edge_padding[0]) + LANE_MARGIN
                || p > r.min(er - self.edge_padding[1]) - LANE_MARGIN
            {
                return 0;
            }
            path.push(p);
            center.push((l + r) / 2.0);
        }

        if width_min < 2.9 || width_max > 4.35 || (width_max - width_min) > 0.45 {
            return 0;
        }
        for i in 0..steps {
            let slope = (center[i + 1] - center[i]) / (x[i + 1] - x[i]);
            if !slope.is_finite() || slope.abs() > 0.25 {
                return 0;
            }
        }

        let overlap_start = near.max(object_x - 2.0);
        let mut min_speed = f64::INFINITY;
        let mut has_overlap = false;
        for &xi in &x {
            if xi >= overlap_start {
                has_overlap = true;
                let spd = interp(xi, self.lines[0].0, self.speeds).unwrap_or(f64::NAN);
                if !spd.is_finite() {
                    return 0;
                }
                if spd < min_speed {
                    min_speed = spd;
                }
            }
        }
        if !has_overlap || min_speed < (2.5_f64).max(object_speed + 1.5) {
            return 0;
        }

        if side == 0 {
            let center_at_object = interp(near.max(object_x), &x, &center).unwrap_or(f64::NAN);
            if !center_at_object.is_finite() || (object_y - center_at_object).abs() < 0.70 {
                return 0;
            }
            side = if object_y > center_at_object { 1 } else { -1 };
        }

        let side_f = f64::from(side);
        let mut old_clearance = f64::INFINITY;
        let mut model_clearance = f64::INFINITY;
        for i in 0..n {
            if x[i] >= overlap_start {
                let oc = side_f * (object_y - center[i]);
                let mc = side_f * (object_y - path[i]);
                if oc < old_clearance {
                    old_clearance = oc;
                }
                if mc < model_clearance {
                    model_clearance = mc;
                }
            }
        }
        if old_clearance < OBJECT_CLEARANCE
            && model_clearance >= OBJECT_CLEARANCE
            && model_clearance - old_clearance >= MIN_CLEARANCE_GAIN
        {
            side
        } else {
            0
        }
    }

    fn path_at(&self, x: f64) -> f64 {
        interp(x, self.lines[0].0, self.lines[0].1).unwrap_or(f64::NAN)
    }
}

fn obstacles(points: &[ProjectedPoint], v_ego: f64) -> Vec<Obstacle> {
    let is_stationary = |p: &&ProjectedPoint| {
        p.measured
            && p.yv_rel.abs() <= 0.45
            && (-0.8..=2.0).contains(&p.v_lead)
            && p.v_rel <= -2.0
            && (0.5..=v_ego * 4.0).contains(&p.d_rel)
    };
    let fronts: Vec<&ProjectedPoint> = points
        .iter()
        .filter(|p| is_stationary(p) && p.source.is_front_radar() && p.radar_track_state >= 2)
        .collect();
    let corners: Vec<&ProjectedPoint> = points
        .iter()
        .filter(|p| is_stationary(p) && p.source.corner())
        .collect();
    let mut out = Vec::new();
    for f in &fronts {
        for c in &corners {
            if (f.d_rel - c.d_rel).abs() <= 2.0
                && (f.y_rel - c.y_rel).abs() <= 0.40
                && (f.v_lead - c.v_lead).abs() <= 1.0
            {
                out.push(Obstacle {
                    ids: (f.track_id, c.track_id),
                    distance: f.d_rel.min(c.d_rel),
                    y: (-f.y_rel - c.y_rel) / 2.0,
                    speed: (f.v_lead + c.v_lead) / 2.0,
                });
            }
        }
    }
    out
}

fn blocked(geometry: &Geometry<'_>, obstacle: &Obstacle, points: &[ProjectedPoint]) -> bool {
    let max_d = geometry
        .last
        .min(obstacle.distance.max(0.0) + OBJECT_LENGTH + EGO_LENGTH + 5.0);
    // Check other measured tracks against the proposed path, including converging traffic.
    for point in points {
        if point.track_id == obstacle.ids.0
            || point.track_id == obstacle.ids.1
            || point.source.is_scc()
            || !point.measured
        {
            continue;
        }
        if !(0.0 <= point.d_rel && point.d_rel <= max_d) {
            continue;
        }
        let t = (point.d_rel / (-point.v_rel).max(2.0)).min(2.0);
        let y_now = -point.y_rel;
        let y_future = -point.y_rel - point.yv_rel * t;
        let path_y = geometry.path_at(point.d_rel);
        if y_now.min(y_future) - OBJECT_CLEARANCE < path_y
            && path_y < y_now.max(y_future) + OBJECT_CLEARANCE
        {
            return true;
        }
    }
    false
}

#[derive(Debug)]
pub struct LaneAvoidanceGuard {
    obstacle: Option<Obstacle>,
    radar_time: f64,
    since: f64,
    last_seen: f64,
    previous_time: f64,
    pub result: LaneAvoidance,
}

impl Default for LaneAvoidanceGuard {
    fn default() -> Self {
        Self::new()
    }
}

impl LaneAvoidanceGuard {
    pub fn for_vehicle(fingerprint: &str) -> Option<Self> {
        matches!(fingerprint, "KIA_K8_HEV_1ST_GEN" | "KIA_EV4").then(Self::new)
    }

    pub fn new() -> Self {
        Self {
            obstacle: None,
            radar_time: 0.0,
            since: 0.0,
            last_seen: 0.0,
            previous_time: 0.0,
            result: LaneAvoidance::default(),
        }
    }

    pub fn reset(&mut self, status: &'static str) -> LaneAvoidance {
        self.obstacle = None;
        self.radar_time = 0.0;
        self.since = 0.0;
        self.last_seen = 0.0;
        self.previous_time = 0.0;
        self.result = LaneAvoidance {
            status,
            ..LaneAvoidance::default()
        };
        self.result
    }

    pub fn update_live(&mut self, input: &LiveInput<'_>) -> LaneAvoidance {
        if !input.now.is_finite()
            || !input.services.iter().all(|&(valid, ns)| {
                let age = input.now - (ns as f64) * 1e-9;
                valid && (0.0..=MAX_SENSOR_AGE).contains(&age)
            })
        {
            return self.reset("stale");
        }
        let state = input.car;
        let md = input.model;
        if !input.lat_active
            || state.steering_pressed
            || state.brake_pressed
            || state.gas_pressed
            || state.left_blinker
            || state.right_blinker
            || !input.can_valid
            || input.atc_active
            || md.meta.hard_brake_predicted
            || md.meta.desire != Desire::None
            || md.meta.lane_change_state != LaneChangeState::Off
            || !input.tracks_healthy
        {
            return self.reset("inhibited");
        }
        let model_time = (md.timestamp_eof as f64) * 1e-9;
        let radar_time = (input.tracks_mono_ns as f64) * 1e-9;
        if !((0.0..=0.25).contains(&(input.now - model_time))
            && (model_time - radar_time).abs() <= 0.15)
        {
            return self.reset("stale");
        }
        let mut points = Vec::new();
        for point in input.points {
            if point.measured
                && (point.radar_source.is_front_radar() || point.radar_source.corner())
                && [point.d_rel, point.y_rel, point.v_rel, point.yv_rel]
                    .iter()
                    .all(|v| v.is_finite())
            {
                let delay = if point.radar_source.is_front_radar() {
                    input.front_delay
                } else {
                    CORNER_RADAR_MEASUREMENT_DELAY_S
                };
                let time_delta = model_time - radar_time + delay;
                points.push(ProjectedPoint {
                    track_id: point.track_id,
                    source: point.radar_source,
                    d_rel: point.d_rel + point.v_rel * time_delta,
                    y_rel: point.y_rel + point.yv_rel * time_delta,
                    v_rel: point.v_rel,
                    yv_rel: point.yv_rel,
                    v_lead: state.v_ego + point.v_rel,
                    measured: true,
                    radar_track_state: point.track_state,
                });
            }
        }
        self.update(
            model_time,
            md,
            &points,
            radar_time,
            state.v_ego,
            input.curvature,
            true,
            state.left_blindspot,
            state.right_blindspot,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn update(
        &mut self,
        now: f64,
        model: &Model,
        points: &[ProjectedPoint],
        radar_time: f64,
        v_ego: f64,
        curvature: f64,
        allowed: bool,
        left_occupied: bool,
        right_occupied: bool,
    ) -> LaneAvoidance {
        if !allowed {
            return self.reset("inhibited");
        }
        if !(radar_time > 0.0
            && (now - radar_time).abs() <= MAX_SENSOR_AGE
            && now > self.previous_time)
        {
            return self.reset("stale");
        }
        if !((5.0..=18.0).contains(&v_ego) && curvature.abs() <= 0.012) {
            return self.reset("speedOrCurve");
        }
        let Some(geometry) = Geometry::new(model) else {
            return self.reset("geometry");
        };
        let candidates: Vec<(Obstacle, i8)> = obstacles(points, v_ego)
            .into_iter()
            .filter_map(|obj| {
                let side = geometry.clearance(obj.distance, obj.y, obj.speed, 0);
                (side != 0).then_some((obj, side))
            })
            .collect();
        if candidates.len() > 1 {
            return self.reset("ambiguous");
        }

        let elapsed = now - self.previous_time;
        let (obstacle, side, status) = if let Some(&(obstacle, side)) = candidates.first() {
            let continuous = self.obstacle.is_some_and(|previous| {
                previous.ids == obstacle.ids
                    && self.result.side == side
                    && elapsed > 0.0
                    && elapsed <= MAX_SAMPLE_GAP
                    && radar_time >= self.radar_time
                    && (obstacle.distance - previous.distance - (previous.speed - v_ego) * elapsed)
                        .abs()
                        <= 1.2
                    && (obstacle.y - previous.y).abs() <= 0.35
            });
            if !continuous || radar_time - self.radar_time > MAX_SAMPLE_GAP {
                self.since = radar_time;
                self.result = LaneAvoidance {
                    side,
                    ..LaneAvoidance::default()
                };
            }
            self.last_seen = now;
            let status = if radar_time - self.since >= CONFIRM_TIME {
                "tracked"
            } else {
                "confirming"
            };
            (obstacle, side, status)
        } else if let Some(prev_obs) = self.obstacle.filter(|obs| {
            self.result.strength > 0.0
                && elapsed > 0.0
                && elapsed <= MAX_SAMPLE_GAP
                && obs.distance <= 8.0
                && points
                    .iter()
                    .all(|p| p.track_id != obs.ids.0 && p.track_id != obs.ids.1)
        }) {
            if now - self.last_seen > 2.5 && self.result.status != "releasing" {
                return self.reset("trackTimeout");
            }
            let side = self.result.side;
            let obstacle = Obstacle {
                ids: prev_obs.ids,
                distance: prev_obs.distance + (prev_obs.speed - v_ego) * elapsed,
                y: prev_obs.y,
                speed: prev_obs.speed,
            };
            let status = if obstacle.distance + OBJECT_LENGTH + EGO_LENGTH > 0.0 {
                if geometry.clearance(obstacle.distance, obstacle.y, obstacle.speed, side) != side {
                    return self.reset("geometry");
                }
                "passing"
            } else {
                "releasing"
            };
            (obstacle, side, status)
        } else {
            return self.reset("inactive");
        };

        if (side < 0 && right_occupied)
            || (side > 0 && left_occupied)
            || blocked(&geometry, &obstacle, points)
        {
            return self.reset("traffic");
        }
        self.obstacle = Some(obstacle);
        self.previous_time = now;
        self.radar_time = radar_time;
        let mut strength = self.result.strength;
        if status == "tracked" {
            strength = (strength + elapsed / 0.35).min(1.0);
        } else if status == "releasing" {
            strength = (strength - elapsed / 0.75).max(0.0);
        }
        self.result = LaneAvoidance {
            status,
            side,
            strength,
            start: obstacle.distance - 12.0,
        };
        self.result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const EGO_SPEED: f64 = 12.0;
    const STEP: f64 = 0.05;
    const START_TIME: f64 = 100.0;

    fn x_grid() -> Vec<f64> {
        (0..33).map(|i| 80.0 * f64::from(i) / 32.0).collect()
    }

    fn line(y: f64) -> Trajectory {
        let x = x_grid();
        let n = x.len();
        Trajectory {
            t: vec![0.0; n],
            x,
            y: vec![y; n],
            z: vec![0.0; n],
        }
    }

    fn model(side: i8) -> Model {
        let x = x_grid();
        let n = x.len();
        Model {
            position: line(-0.5 * f64::from(side)),
            lane_lines: vec![line(-5.0), line(-1.9), line(1.9), line(5.0)],
            lane_line_probs: vec![0.0, 0.99, 0.99, 0.0],
            lane_line_stds: vec![1.0, 0.10, 0.10, 1.0],
            road_edges: vec![line(-3.0), line(3.0)],
            road_edge_stds: vec![0.10, 0.10],
            velocity: Trajectory {
                t: vec![0.0; n],
                x: vec![EGO_SPEED; n],
                y: vec![0.0; n],
                z: vec![0.0; n],
            },
            ..Model::default()
        }
    }

    fn point(
        track_id: u64,
        source: RadarSource,
        distance: f64,
        model_y: f64,
        speed: f64,
        measured: bool,
        track_state: u8,
    ) -> ProjectedPoint {
        ProjectedPoint {
            track_id,
            source,
            d_rel: distance,
            y_rel: -model_y,
            v_rel: speed - EGO_SPEED,
            yv_rel: 0.0,
            v_lead: speed,
            measured,
            radar_track_state: track_state,
        }
    }

    fn pair(distance: f64, side: i8, speed: f64) -> [ProjectedPoint; 2] {
        let s = f64::from(side);
        [
            point(1, RadarSource::FRONT_RADAR, distance, s * 2.15, speed, true, 2),
            point(
                2,
                RadarSource::CORNER235,
                distance + 0.25,
                s * 2.20,
                speed,
                true,
                2,
            ),
        ]
    }

    fn step(
        guard: &mut LaneAvoidanceGuard,
        md: &Model,
        points: &[ProjectedPoint],
        frame: usize,
        radar_time: Option<f64>,
        curvature: f64,
        allowed: bool,
        left_occupied: bool,
    ) -> LaneAvoidance {
        let now = START_TIME + (frame as f64) * STEP;
        guard.update(
            now,
            md,
            points,
            radar_time.unwrap_or(now),
            EGO_SPEED,
            curvature,
            allowed,
            left_occupied,
            false,
        )
    }

    fn drive(
        guard: &mut LaneAvoidanceGuard,
        md: &Model,
        side: i8,
        start_distance: f64,
        frames: usize,
        object_speed: f64,
    ) -> Vec<LaneAvoidance> {
        (0..frames)
            .map(|n| {
                let d = start_distance - (EGO_SPEED - object_speed) * STEP * (n as f64);
                let pts = pair(d, side, object_speed);
                step(guard, md, &pts, n, None, 0.0, true, false)
            })
            .collect()
    }

    #[test]
    fn vehicle_allowlist_constructs_only_supported_fingerprints() {
        assert!(LaneAvoidanceGuard::for_vehicle("KIA_EV4").is_some());
        assert!(LaneAvoidanceGuard::for_vehicle("KIA_K8_HEV_1ST_GEN").is_some());
        for fp in ["", "KIA_EV9", "HYUNDAI_IONIQ_5_PE"] {
            assert!(LaneAvoidanceGuard::for_vehicle(fp).is_none());
        }
    }

    #[test]
    fn stationary_and_creeping_roadside_vehicles_are_mirrored() {
        for fp in ["KIA_EV4", "KIA_K8_HEV_1ST_GEN"] {
            for side in [-1_i8, 1_i8] {
                for object_speed in [0.0, 1.5] {
                    let mut guard = LaneAvoidanceGuard::for_vehicle(fp).unwrap();
                    let md = model(side);
                    let results = drive(&mut guard, &md, side, 18.0, 16, object_speed);
                    assert!(results[..6]
                        .iter()
                        .all(|r| r.status == "confirming" && r.strength == 0.0));
                    let last = results.last().unwrap();
                    assert_eq!(last.status, "tracked");
                    assert_eq!(last.side, side);
                    assert_eq!(last.strength, 1.0);
                    assert!(results.windows(2).all(|w| w[0].strength <= w[1].strength));
                }
            }
        }
    }

    #[test]
    fn rejects_unsupported_or_non_avoiding_paths() {
        for scenario in [
            "stopped_queue",
            "front_only",
            "corner_only",
            "scc_only",
            "unmeasured",
            "centered",
            "low_track_state",
        ] {
            let mut guard = LaneAvoidanceGuard::for_vehicle("KIA_EV4").unwrap();
            let mut md = model(1);
            if scenario == "stopped_queue" {
                for v in &mut md.velocity.x[4..] {
                    *v = 0.0;
                }
            }
            if scenario == "centered" {
                md.position = line(0.0);
            }
            for n in 0..16 {
                let d = 18.0 - EGO_SPEED * (n as f64) * STEP;
                let mut pts = pair(d, 1, 0.0).to_vec();
                match scenario {
                    "front_only" => pts.truncate(1),
                    "corner_only" => {
                        pts.remove(0);
                    }
                    "scc_only" => {
                        pts[0] = point(1, RadarSource::SCC, pts[0].d_rel, 2.15, 0.0, true, 2);
                    }
                    "unmeasured" => pts[0].measured = false,
                    "low_track_state" => pts[0].radar_track_state = 1,
                    _ => {}
                }
                assert_eq!(
                    step(&mut guard, &md, &pts, n, None, 0.0, true, false).strength,
                    0.0,
                    "scenario {scenario} frame {n}"
                );
            }
        }
    }

    #[test]
    fn repeated_radar_sample_cannot_build_confirmation() {
        let mut guard = LaneAvoidanceGuard::new();
        let md = model(1);
        for n in 0..8 {
            let sample_at = if n < 4 {
                START_TIME
            } else {
                START_TIME + 4.0 * STEP
            };
            let pts = pair(18.0 - EGO_SPEED * STEP * (n as f64), 1, 0.0);
            assert_eq!(
                step(&mut guard, &md, &pts, n, Some(sample_at), 0.0, true, false).strength,
                0.0
            );
        }
        assert_eq!(guard.result.status, "confirming");
    }

    #[test]
    fn near_track_loss_holds_then_returns_smoothly_after_passing() {
        let mut guard = LaneAvoidanceGuard::new();
        let md = model(1);
        assert_eq!(drive(&mut guard, &md, 1, 14.0, 16, 0.0).last().unwrap().strength, 1.0);
        let results: Vec<_> = (16..62)
            .map(|n| step(&mut guard, &md, &[], n, None, 0.0, true, false))
            .collect();
        assert_eq!(results[0].status, "passing");
        assert_eq!(results[0].strength, 1.0);
        let release: Vec<f64> = results
            .iter()
            .filter(|r| r.status == "releasing")
            .map(|r| r.strength)
            .collect();
        assert!(release.len() >= 10 && release[0] < 1.0);
        assert!(release
            .windows(2)
            .all(|w| w[0] - w[1] > 0.0 && w[0] - w[1] <= 0.08));
        assert_eq!(results.last().unwrap().strength, 0.0);
    }

    #[test]
    fn far_or_stale_track_loss_does_not_hold() {
        for (stale, expected) in [(false, "inactive"), (true, "stale")] {
            let mut guard = LaneAvoidanceGuard::new();
            let md = model(1);
            assert_eq!(drive(&mut guard, &md, 1, 18.0, 16, 0.0).last().unwrap().strength, 1.0);
            let result = step(
                &mut guard,
                &md,
                &[],
                16,
                if stale { Some(START_TIME) } else { None },
                0.0,
                true,
                false,
            );
            assert_eq!(result.status, expected);
            assert_eq!(result.strength, 0.0);
        }
    }

    #[test]
    fn driver_sharp_curve_and_traffic_cancel_existing_exception() {
        for (scenario, expected) in [
            ("driver", "inhibited"),
            ("curve", "speedOrCurve"),
            ("blindspot", "traffic"),
            ("oncoming", "traffic"),
        ] {
            let mut guard = LaneAvoidanceGuard::new();
            let md = model(1);
            assert_eq!(drive(&mut guard, &md, 1, 18.0, 16, 0.0).last().unwrap().strength, 1.0);
            let mut pts = pair(18.0 - EGO_SPEED * 16.0 * STEP, 1, 0.0).to_vec();
            if scenario == "oncoming" {
                pts.push(point(
                    3,
                    RadarSource::FRONT_RADAR,
                    16.0,
                    -1.75,
                    -EGO_SPEED,
                    true,
                    2,
                ));
            }
            let result = step(
                &mut guard,
                &md,
                &pts,
                16,
                None,
                if scenario == "curve" { 0.02 } else { 0.0 },
                scenario != "driver",
                scenario == "blindspot",
            );
            assert_eq!(result.status, expected);
            assert_eq!(result.strength, 0.0);
        }
    }

    #[test]
    fn rejects_unreliable_geometry_or_paths_outside_vehicle_envelope() {
        for scenario in [
            "narrow",
            "split",
            "edge",
            "weak_line",
            "crossed",
            "nonmonotonic",
            "short",
        ] {
            let mut guard = LaneAvoidanceGuard::new();
            let mut md = model(1);
            match scenario {
                "narrow" => md.lane_lines[2] = line(1.05),
                "split" => {
                    let x = x_grid();
                    let y = x
                        .iter()
                        .map(|&xi| interp(xi, &[0.0, 35.0, 80.0], &[1.8, 2.6, 2.6]).unwrap())
                        .collect();
                    md.lane_lines[2].y = y;
                }
                "edge" => md.road_edges[0] = line(-1.45),
                "weak_line" => md.lane_line_probs[1] = 0.65,
                "crossed" => md.lane_lines[1] = line(2.0),
                "nonmonotonic" => md.position.x[7] = md.position.x[6],
                "short" => {
                    for xi in &mut md.position.x {
                        *xi *= 0.15;
                    }
                }
                _ => {}
            }
            assert!(
                drive(&mut guard, &md, 1, 18.0, 16, 0.0)
                    .iter()
                    .all(|r| r.strength == 0.0),
                "scenario {scenario}"
            );
        }
    }

    #[test]
    fn uncertain_edge_requires_room_for_its_inward_uncertainty_margin() {
        let mut md = model(1);
        md.road_edge_stds = vec![1.0, 0.1];
        let mut guard1 = LaneAvoidanceGuard::new();
        assert_eq!(drive(&mut guard1, &md, 1, 18.0, 16, 0.0).last().unwrap().strength, 0.0);
        md.road_edges[0] = line(-4.0);
        let mut guard2 = LaneAvoidanceGuard::new();
        assert_eq!(drive(&mut guard2, &md, 1, 18.0, 16, 0.0).last().unwrap().strength, 1.0);
    }

    #[test]
    fn update_live_checks_alignment_inhibition_and_delay_projection() {
        let mut guard = LaneAvoidanceGuard::new();
        let mut md = model(1);
        let car = CarState {
            v_ego: EGO_SPEED,
            ..CarState::default()
        };

        // Run 16 live frames with front_delay = 0.10 s and corner delay = 0.05 s.
        // Compensate raw d_rel so projected d_rel aligns cleanly between front and corner.
        let front_delay = 0.10;
        let mut last = LaneAvoidance::default();
        for n in 0..16 {
            let now_ns = 10_000_000_000_u64 + (n as u64) * 50_000_000;
            let t_s = (now_ns as f64) * 1e-9;
            let model_eof_ns = now_ns - 20_000_000; // 20 ms behind now
            let tracks_ns = now_ns - 30_000_000; // 10 ms behind model_eof
            let dt_front = 0.01 + front_delay;
            let dt_corner = 0.01 + CORNER_RADAR_MEASUREMENT_DELAY_S;
            let d = 18.0 - EGO_SPEED * STEP * (n as f64);
            let pts = [
                RadarPoint {
                    track_id: 1,
                    measured: true,
                    d_rel: d - (-EGO_SPEED) * dt_front,
                    y_rel: -2.15,
                    v_rel: -EGO_SPEED,
                    yv_rel: 0.0,
                    radar_source: RadarSource::FRONT_RADAR,
                    track_state: 2,
                    ..RadarPoint::default()
                },
                RadarPoint {
                    track_id: 2,
                    measured: true,
                    d_rel: (d + 0.25) - (-EGO_SPEED) * dt_corner,
                    y_rel: -2.20,
                    v_rel: -EGO_SPEED,
                    yv_rel: 0.0,
                    radar_source: RadarSource::CORNER235,
                    track_state: 2,
                    ..RadarPoint::default()
                },
            ];
            md.timestamp_eof = model_eof_ns;
            let services = [
                (true, now_ns),
                (true, tracks_ns),
                (true, now_ns),
                (true, now_ns),
                (true, now_ns),
            ];
            last = guard.update_live(&LiveInput {
                now: t_s,
                services,
                lat_active: true,
                car: &car,
                can_valid: true,
                atc_active: false,
                model: &md,
                tracks_healthy: true,
                tracks_mono_ns: tracks_ns,
                points: &pts,
                curvature: 0.0,
                front_delay,
            });
        }
        assert_eq!(last.status, "tracked");
        assert_eq!(last.strength, 1.0);
        // start = obstacle.distance - 12.0 (at frame 15, d = 18.0 - 12.0*0.75 = 9.0 -> start = -3.0)
        assert!((last.start - (-3.0)).abs() < 1e-6);

        // Stale service (> 0.20 s) resets to stale
        let now_ns = 10_000_000_000_u64 + 16 * 50_000_000;
        let t_next = (now_ns as f64) * 1e-9;
        md.timestamp_eof = now_ns - 20_000_000;
        let res = guard.update_live(&LiveInput {
            now: t_next,
            services: [
                (true, now_ns - 250_000_000),
                (true, now_ns),
                (true, now_ns),
                (true, now_ns),
                (true, now_ns),
            ],
            lat_active: true,
            car: &car,
            can_valid: true,
            atc_active: false,
            model: &md,
            tracks_healthy: true,
            tracks_mono_ns: now_ns,
            points: &[],
            curvature: 0.0,
            front_delay,
        });
        assert_eq!(res.status, "stale");

        // Model-radar misalignment (> 0.15 s) resets to stale
        md.timestamp_eof = now_ns - 200_000_000;
        let res = guard.update_live(&LiveInput {
            now: t_next,
            services: [(true, now_ns); 5],
            lat_active: true,
            car: &car,
            can_valid: true,
            atc_active: false,
            model: &md,
            tracks_healthy: true,
            tracks_mono_ns: now_ns,
            points: &[],
            curvature: 0.0,
            front_delay,
        });
        assert_eq!(res.status, "stale");

        // hard_brake_predicted inhibits
        md.timestamp_eof = now_ns;
        md.meta.hard_brake_predicted = true;
        let res = guard.update_live(&LiveInput {
            now: t_next,
            services: [(true, now_ns); 5],
            lat_active: true,
            car: &car,
            can_valid: true,
            atc_active: false,
            model: &md,
            tracks_healthy: true,
            tracks_mono_ns: now_ns,
            points: &[],
            curvature: 0.0,
            front_delay,
        });
        assert_eq!(res.status, "inhibited");
    }
}
