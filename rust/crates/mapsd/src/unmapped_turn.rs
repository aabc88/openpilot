//! Opt-in, short stock maneuver hints (`unmapped_turn.py`). Never turn a model
//! plan into a map.
use crate::vehicle_navi_route::Maneuver;
use std::collections::VecDeque;

/// One road-edge polyline from `modelV2.roadEdges`.
#[derive(Clone, Debug, Default)]
pub struct RoadEdge {
    pub x: Vec<f64>,
    pub y: Vec<f64>,
}

/// Camera-side inputs from `modelV2` fed to [`UnmappedTurn::observe`].
#[derive(Clone, Debug, Default)]
pub struct CameraObservation {
    pub valid: bool,
    pub timestamp_eof_ns: u64,
    pub lane_change_off: bool,
    pub road_edges: Vec<RoadEdge>,
    pub road_edge_stds: Vec<f64>,
}

fn interp_strictly_increasing(target: f64, xs: &[f64], ys: &[f64]) -> f64 {
    if target <= xs[0] {
        return ys[0];
    }
    let last = xs.len() - 1;
    if target >= xs[last] {
        return ys[last];
    }
    let idx = xs.partition_point(|&v| v <= target);
    let t = (target - xs[idx - 1]) / (xs[idx] - xs[idx - 1]);
    ys[idx - 1] + t * (ys[idx] - ys[idx - 1])
}

fn bounds(obs: &CameraObservation) -> Option<[[f64; 5]; 2]> {
    if obs.road_edges.len() != 2 || obs.road_edge_stds.len() != 2 {
        return None;
    }
    if !obs
        .road_edge_stds
        .iter()
        .all(|&sigma| sigma > 0.0 && sigma <= 1.0)
    {
        return None;
    }
    let sample_x = [1.0, 4.0, 8.0, 12.0, 15.0];
    let mut out = [[0.0; 5]; 2];
    for (edge_idx, edge) in obs.road_edges.iter().enumerate() {
        if edge.x.len() != 33
            || edge.y.len() != 33
            || !edge.x.iter().all(|v| v.is_finite())
            || !edge.y.iter().all(|v| v.is_finite())
            || edge.x[0] > 1.0
            || edge.x[32] < 12.0
            || edge.x.windows(2).any(|w| w[1] <= w[0])
        {
            return None;
        }
        out[edge_idx] = sample_x.map(|tx| interp_strictly_increasing(tx, &edge.x, &edge.y));
    }
    Some(out)
}

fn bend(b: Option<[[f64; 5]; 2]>) -> u8 {
    let Some(bounds) = b else {
        return 0;
    };
    let (left, right) = (&bounds[0][..4], &bounds[1][..4]);
    let width: [f64; 4] = std::array::from_fn(|i| right[i] - left[i]);
    let w_min = width.iter().copied().fold(f64::INFINITY, f64::min);
    let w_max = width.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    if !(left[0] < -1.0
        && right[0] > 1.0
        && width.iter().all(|&w| (3.0..=9.0).contains(&w))
        && (w_max - w_min) <= 2.0)
    {
        return 0;
    }
    // Subtract the near tangent to exclude a straight road seen at an angle.
    let shifts = [
        bounds[0][3] - bounds[0][1] - (bounds[0][1] - bounds[0][0]) * (8.0 / 3.0),
        bounds[1][3] - bounds[1][1] - (bounds[1][1] - bounds[1][0]) * (8.0 / 3.0),
    ];
    for (sign, side) in [(1.0, 2u8), (-1.0, 1u8)] {
        if shifts.iter().all(|&delta| sign * delta > 1.25)
            && bounds.iter().all(|y| sign * (y[3] - y[2]) > 0.75)
        {
            return side;
        }
    }
    0
}

/// `1` left bend, `2` right bend, `0` otherwise.
pub fn edge_bend(obs: &CameraObservation) -> u8 {
    bend(bounds(obs))
}

fn median_20(values: &mut [f64; 20]) -> f64 {
    values.sort_by(f64::total_cmp);
    (values[9] + values[10]) * 0.5
}

/// A local widening on the right while the original street continues ahead.
#[derive(Clone, Debug, Default)]
pub struct RightEntrance {
    samples: VecDeque<[f64; 2]>,
    reference: Option<[f64; 2]>,
    pub frames: usize,
}

impl RightEntrance {
    const MAXLEN: usize = 20;

    pub fn new() -> Self {
        Self::default()
    }

    pub fn observe(&mut self, b: Option<[[f64; 5]; 2]>, distance: f64, continuous: bool) {
        if !continuous || b.is_none() {
            self.frames = 0;
            self.reference = None;
            self.samples.clear();
        }
        let Some([left, right]) = b else {
            return;
        };
        let widths: [f64; 5] = std::array::from_fn(|i| right[i] - left[i]);
        let near = (widths[0] + widths[1]) * 0.5;
        let curb = (right[0] + right[1]) * 0.5;
        if !(left[0] < -1.0
            && right[0] > 1.0
            && widths.iter().all(|&w| (3.0..=8.0).contains(&w)))
        {
            self.frames = 0;
            self.reference = None;
            self.samples.clear();
            return;
        }
        if distance > 25.0 {
            self.reference = None;
            self.frames = 0;
            if self.samples.len() == Self::MAXLEN {
                self.samples.pop_front();
            }
            self.samples.push_back([near, curb]);
            return;
        }
        if self.reference.is_none() && self.samples.len() == Self::MAXLEN {
            let mut nears = [0.0; Self::MAXLEN];
            let mut curbs = [0.0; Self::MAXLEN];
            let (mut n_min, mut n_max) = (f64::INFINITY, f64::NEG_INFINITY);
            let (mut c_min, mut c_max) = (f64::INFINITY, f64::NEG_INFINITY);
            for (i, &[n, c]) in self.samples.iter().enumerate() {
                nears[i] = n;
                curbs[i] = c;
                n_min = n_min.min(n);
                n_max = n_max.max(n);
                c_min = c_min.min(c);
                c_max = c_max.max(c);
            }
            if (n_max - n_min) <= 0.8 && (c_max - c_min) <= 0.8 {
                self.reference = Some([median_20(&mut nears), median_20(&mut curbs)]);
            }
            self.samples.clear();
        }
        let Some([width, edge]) = self.reference else {
            return;
        };
        // Reject lateral translation, a left-side opening and a lasting width change.
        let (growth, shift) = (near - width, curb - edge);
        if distance <= 12.0
            && growth >= 1.0
            && shift >= 0.65
            && shift > growth * 0.5
            && growth >= shift
            && near > widths[2]
            && widths[2] > widths[4]
            && near - widths[4] >= 0.6
            && (widths[4] - width).abs() <= 1.0
            && curb - right[4] >= 0.1
        {
            self.frames += 1;
        } else {
            self.frames = 0;
        }
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct TopicTiming {
    pub valid: bool,
    pub log_mono_time_ns: u64,
    pub recv_time: f64,
}

impl TopicTiming {
    fn fresh(self, now: f64, max_age: f64) -> bool {
        self.valid
            && (0.0..max_age).contains(&(now - self.log_mono_time_ns as f64 * 1e-9))
            && (0.0..max_age).contains(&(now - self.recv_time))
    }
}

#[derive(Clone, Debug, Default)]
pub struct CarStateSnapshot {
    pub can_valid: bool,
    pub gear_drive: bool,
    pub v_ego: f64,
    pub yaw_rate: f64,
    pub steering_pressed: bool,
    pub left_blinker: bool,
    pub right_blinker: bool,
    pub left_blindspot: bool,
    pub right_blindspot: bool,
    pub vehicle_navi_turn_source: u8,
    pub vehicle_navi_turn_display_type: u8,
    pub vehicle_navi_turn_info: i8,
    pub vehicle_navi_turn_distance: f64,
    pub vehicle_navi_turn_distance_unconfirmed: bool,
    pub vehicle_navi_curve_route_state: u8,
    pub vehicle_navi_controlled_access_road: bool,
    pub vehicle_navi_right_branch_confirmed: bool,
    pub vehicle_navi_stock_tbt_mono_time_ns: u64,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct MissingBranchSnapshot {
    pub valid: bool,
    pub route_id: u64,
    pub map_mono_time_ns: u64,
    pub turn_info: u8,
}

pub struct UnmappedTurnInput<'a> {
    pub nav_instruction_timing: TopicTiming,
    pub car_state_timing: TopicTiming,
    pub carrot_man_timing: TopicTiming,
    pub nav_route_timing: TopicTiming,
    pub nav_route_coordinates_len: usize,
    pub vehicle_navi_available: bool,
    pub external_route_active: bool,
    pub car_state: &'a CarStateSnapshot,
    pub first_maneuver: Option<&'a Maneuver>,
    pub missing_branch: &'a MissingBranchSnapshot,
}

/// A single bounded hint per approach, only on a matching blank mapsd frame.
#[derive(Clone, Debug, Default)]
pub struct UnmappedTurn {
    key: Option<(u64, u8)>,
    last_distance: Option<f64>,
    approach: Option<f64>,
    used: bool,
    last_time: f64,
    until: f64,
    frames: usize,
    capture: f64,
    side: u8,
    entrance: RightEntrance,
    confirmed: bool,
}

pub type UnmappedTurnDetector = UnmappedTurn;

impl UnmappedTurn {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn reset(&mut self) {
        self.key = None;
        self.last_distance = None;
        self.approach = None;
        self.used = false;
        self.last_time = 0.0;
        self.until = 0.0;
        self.frames = 0;
        self.capture = 0.0;
        self.side = 0;
        self.entrance = RightEntrance::new();
        self.confirmed = false;
    }

    pub fn observe(&mut self, obs: &CameraObservation) {
        if self.key.is_none() || self.approach.is_none() {
            return;
        }
        let Some(last_distance) = self.last_distance else {
            return;
        };
        let capture = obs.timestamp_eof_ns as f64 * 1e-9;
        let b = if obs.valid && obs.lane_change_off {
            bounds(obs)
        } else {
            None
        };
        let continuous = (0.02..=0.12).contains(&(capture - self.capture));
        if self.confirmed {
            let complete = b.is_some()
                && obs
                    .road_edges
                    .iter()
                    .all(|e| e.x.last().is_some_and(|&x| x >= 15.0));
            self.entrance
                .observe(if complete { b } else { None }, last_distance, continuous);
        }
        let side = if last_distance <= 20.0 { bend(b) } else { 0 };
        if side == 0 || side != self.side || !continuous {
            self.frames = 0;
        }
        if side != 0 {
            self.frames += 1;
        }
        self.side = side;
        self.capture = capture;
    }

    pub fn update(
        &mut self,
        input: &UnmappedTurnInput<'_>,
        now: f64,
        route: u64,
        map_ns: u64,
        blank: bool,
    ) -> bool {
        // Validate both receipt and publisher time. In particular, don't reuse a
        // held ssikssik turn after the raw stock message advances to arrival.
        if !input.nav_instruction_timing.fresh(now, 0.5)
            || !input.car_state_timing.fresh(now, 0.2)
            || !input.carrot_man_timing.fresh(now, 0.5)
            || !input.nav_route_timing.fresh(now, 3.0)
        {
            self.reset();
            return false;
        }
        let cs = input.car_state;
        let side = cs.vehicle_navi_turn_info;
        let distance = cs.vehicle_navi_turn_distance;
        let expected_mod = if side == 2 { "right" } else { "left" };
        let valid_step = input.first_maneuver.is_some_and(|step| {
            step.maneuver_type == "turn"
                && step.modifier == expected_mod
                && step.distance > 0.0
                && step.distance <= 60.0
                && (step.distance - distance).abs() <= 4.0
        });
        let stock_tbt_fresh = cs.vehicle_navi_stock_tbt_mono_time_ns != 0
            && (0.0..0.5).contains(&(now - cs.vehicle_navi_stock_tbt_mono_time_ns as f64 * 1e-9));
        if route == 0
            || input.nav_route_coordinates_len != 0
            || !input.vehicle_navi_available
            || input.external_route_active
            || !stock_tbt_fresh
            || cs.vehicle_navi_controlled_access_road
            || !cs.can_valid
            || !cs.gear_drive
            || cs.vehicle_navi_turn_source != 1
            || cs.vehicle_navi_curve_route_state != 1
            || cs.vehicle_navi_turn_distance_unconfirmed
            || !matches!(
                (side, cs.vehicle_navi_turn_display_type),
                (1, 0x46) | (2, 0x43)
            )
            || !valid_step
            || !(distance > 0.0 && distance <= 60.0)
        {
            self.reset();
            return false;
        }

        let side_u8 = side as u8;
        // A 10 m stock display step can re-anchor the countdown by half a step.
        if self.key != Some((route, side_u8))
            || !(0.0..0.2).contains(&(now - self.last_time))
            || self.last_distance.is_some_and(|prev| distance > prev + 5.0)
        {
            self.reset();
            self.key = Some((route, side_u8));
        }
        if self.last_distance.is_some_and(|prev| distance > prev + 1.0) {
            self.frames = 0;
            self.entrance.frames = 0;
            self.until = 0.0;
        }
        let confirmed = side_u8 == 2 && cs.vehicle_navi_right_branch_confirmed;
        if self.confirmed && !confirmed {
            self.entrance = RightEntrance::new();
        }
        self.confirmed = confirmed;
        self.last_time = now;
        self.last_distance = Some(distance);
        if distance > 25.0 {
            self.used = false;
            self.approach = Some(distance);
        }
        if self.approach.is_none_or(|a| a - distance < 3.0) {
            return false;
        }

        let branch = input.missing_branch;
        let yaw_ok = cs.yaw_rate.is_finite()
            && (if side_u8 == 1 {
                cs.yaw_rate
            } else {
                -cs.yaw_rate
            }) >= -0.03;
        let camera_ok = ((self.frames >= 3 && self.side == side_u8) || self.entrance.frames >= 5)
            && (0.0..0.15).contains(&(now - self.capture));
        if !(blank
            && branch.valid
            && branch.route_id == route
            && branch.turn_info == side_u8
            && branch.map_mono_time_ns == map_ns
            && (0.0..0.5).contains(&(now - map_ns as f64 * 1e-9))
            && (2.0..=12.0).contains(&distance)
            && (1.0..=6.0).contains(&cs.v_ego)
            && !cs.steering_pressed
            && !cs.left_blindspot
            && !cs.right_blindspot
            && cs.left_blinker == (side_u8 == 1)
            && cs.right_blinker == (side_u8 == 2)
            && yaw_ok
            && camera_ok)
        {
            self.until = 0.0;
            return false;
        }
        // Output influenced by a hint cannot extend it or qualify for another.
        if !self.used {
            self.used = true;
            self.until = now + 0.4;
        }
        now < self.until
    }
}

/// Convert an active unmapped-turn hint into `(valhalla_command_index, distance_ratio)`
/// matching `map_client.py` lines 110-115.
pub fn navigation_hint_command(
    modifier: &str,
    step_distance: f64,
    speed: f64,
    inst_age: f64,
) -> Option<(usize, f32)> {
    let command = match modifier {
        "right" => 10,
        "left" => 15,
        _ => return None,
    };
    let remaining = step_distance - speed * inst_age;
    if remaining > 0.0 && remaining <= 12.0 {
        Some((command, (remaining / 100.0) as f32))
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        renderer::MapRenderer,
        vehicle_navi_route::{
            next_render_interval,
            test_support::{gps_origin, inst, FakeMapboxSource},
            VehicleNaviRouteSynthesizer,
        },
    };

    struct Harness {
        detector: UnmappedTurn,
        car_state: CarStateSnapshot,
        step: Maneuver,
        missing_branch: MissingBranchSnapshot,
        route_id: u64,
        nav_route_coords_len: usize,
        vehicle_navi_available: bool,
        external_route_active: bool,
        map_mono_time_ns: u64,
        map_route_id: u64,
        map_blank: bool,
    }

    impl Harness {
        fn new(side: i8) -> Self {
            Self {
                detector: UnmappedTurn::new(),
                car_state: CarStateSnapshot {
                    can_valid: true,
                    gear_drive: true,
                    v_ego: 4.0,
                    yaw_rate: 0.0,
                    steering_pressed: false,
                    left_blinker: side == 1,
                    right_blinker: side == 2,
                    left_blindspot: false,
                    right_blindspot: false,
                    vehicle_navi_turn_source: 1,
                    vehicle_navi_turn_display_type: if side == 2 { 0x43 } else { 0x46 },
                    vehicle_navi_turn_info: side,
                    vehicle_navi_turn_distance: 30.0,
                    vehicle_navi_turn_distance_unconfirmed: false,
                    vehicle_navi_curve_route_state: 1,
                    vehicle_navi_controlled_access_road: false,
                    vehicle_navi_right_branch_confirmed: false,
                    vehicle_navi_stock_tbt_mono_time_ns: 0,
                },
                step: Maneuver {
                    maneuver_type: "turn".into(),
                    modifier: if side == 2 { "right" } else { "left" }.into(),
                    distance: 30.0,
                },
                missing_branch: MissingBranchSnapshot {
                    valid: true,
                    route_id: 123,
                    map_mono_time_ns: 10_000_000_000,
                    turn_info: side as u8,
                },
                route_id: 123,
                nav_route_coords_len: 0,
                vehicle_navi_available: true,
                external_route_active: false,
                map_mono_time_ns: 10_000_000_000,
                map_route_id: 123,
                map_blank: true,
            }
        }

        fn tick(&mut self, t: f64, d: f64, stale: Option<&str>) -> Option<(usize, f32)> {
            let timing = |name: &str| TopicTiming {
                valid: true,
                log_mono_time_ns: ((t - if stale == Some(name) { 0.9 } else { 0.01 }) * 1e9) as u64,
                recv_time: t - 0.01,
            };
            self.car_state.vehicle_navi_stock_tbt_mono_time_ns =
                ((t - if stale == Some("tbt") { 0.6 } else { 0.1 }) * 1e9) as u64;
            self.car_state.vehicle_navi_turn_distance = d;
            self.step.distance = d;
            let nav_map_valid = (0.0..0.5).contains(&(t - self.map_mono_time_ns as f64 * 1e-9))
                && self.map_route_id != 0
                && self.map_route_id == self.route_id;
            let input = UnmappedTurnInput {
                nav_instruction_timing: timing("navInstructionCarrot"),
                car_state_timing: timing("carState"),
                carrot_man_timing: timing("carrotMan"),
                nav_route_timing: timing("navRoute"),
                nav_route_coordinates_len: self.nav_route_coords_len,
                vehicle_navi_available: self.vehicle_navi_available,
                external_route_active: self.external_route_active,
                car_state: &self.car_state,
                first_maneuver: Some(&self.step),
                missing_branch: &self.missing_branch,
            };
            let active = self.detector.update(
                &input,
                t,
                self.route_id,
                self.map_mono_time_ns,
                nav_map_valid && self.map_blank,
            );
            if active {
                navigation_hint_command(&self.step.modifier, self.step.distance, self.car_state.v_ego, 0.01)
            } else {
                None
            }
        }
    }

    fn camera(t: f64, sign: f64, sigma: f64) -> CameraObservation {
        let xs: Vec<f64> = (0..33i32).map(f64::from).collect();
        let make_edge = |offset: f64| RoadEdge {
            x: xs.clone(),
            y: xs.iter().map(|&x| offset + sign * 0.025 * x * x).collect(),
        };
        CameraObservation {
            valid: true,
            timestamp_eof_ns: ((t - 0.04) * 1e9) as u64,
            lane_change_off: true,
            road_edges: vec![make_edge(-3.0), make_edge(3.0)],
            road_edge_stds: vec![sigma, sigma],
        }
    }

    fn approach(h: &mut Harness, sign: f64, sigma: f64) {
        for i in 0..101i32 {
            let now = 4.99 + f64::from(i) * 0.05;
            assert!(h.tick(now, 30.0 - f64::from(i) * 0.2, None).is_none());
            h.detector.observe(&camera(now, sign, sigma));
        }
    }

    #[test]
    fn command_only_on_matching_blank_frame_and_no_rearm() {
        for (side, expected_cmd) in [(1i8, 15usize), (2i8, 10usize)] {
            let mut h = Harness::new(side);
            let sign = if side == 2 { 1.0 } else { -1.0 };
            approach(&mut h, sign, 0.4);
            let (cmd, ratio) = h.tick(10.05, 9.8, None).expect("hint active");
            assert_eq!(cmd, expected_cmd);
            assert!((f64::from(ratio) - 0.0976).abs() < 1e-4, "ratio={ratio}");
            for i in 1..30i32 {
                let now = 10.05 + 0.05 * f64::from(i);
                h.detector.observe(&camera(now, sign, 0.4));
                let ns = (now * 1e9) as u64;
                h.map_mono_time_ns = ns;
                h.missing_branch.map_mono_time_ns = ns;
                let out = h.tick(now, 9.8 - 0.2 * f64::from(i), None);
                if i >= 9 {
                    assert!(out.is_none(), "must not rearm at i={i}");
                }
            }
        }
    }

    #[test]
    fn fail_closed_on_every_rejection_case() {
        let cases = [
            "direction",
            "straight",
            "uncertain",
            "stale_camera",
            "wrong_map",
            "valid_map",
            "old_map",
            "external",
            "stale_stock",
            "stale_tbt",
            "unknown",
            "reroute",
            "override",
            "blindspot",
            "opposite",
            "route",
            "missing_event",
            "zero",
            "speed",
            "invalid_source",
            "reverse",
            "restart",
        ];
        for case in cases {
            let mut h = Harness::new(2);
            let sign = match case {
                "direction" => -1.0,
                "straight" => 0.0,
                _ => 1.0,
            };
            let sigma = if case == "uncertain" { 2.0 } else { 0.5 };
            approach(&mut h, sign, sigma);
            match case {
                "wrong_map" => h.missing_branch.map_mono_time_ns += 1,
                "valid_map" => h.map_blank = false,
                "old_map" => {
                    h.map_mono_time_ns = 9_000_000_000;
                    h.missing_branch.map_mono_time_ns = 9_000_000_000;
                }
                "external" => h.external_route_active = true,
                "unknown" => h.car_state.vehicle_navi_turn_distance_unconfirmed = true,
                "reroute" => h.car_state.vehicle_navi_curve_route_state = 2,
                "override" => h.car_state.steering_pressed = true,
                "blindspot" => h.car_state.right_blindspot = true,
                "opposite" => h.car_state.left_blinker = true,
                "route" => h.route_id = 456,
                "missing_event" => h.missing_branch.valid = false,
                "speed" => h.car_state.v_ego = 12.0,
                "invalid_source" => h.car_state.vehicle_navi_turn_source = 2,
                "reverse" => h.car_state.gear_drive = false,
                "restart" => h.detector.reset(),
                _ => {}
            }
            let t = if case == "stale_camera" { 10.15 } else { 10.05 };
            let d = if case == "zero" { 0.0 } else { 9.8 };
            let stale = match case {
                "stale_stock" => Some("carState"),
                "stale_tbt" => Some("tbt"),
                _ => None,
            };
            assert!(h.tick(t, d, stale).is_none(), "case={case} must fail closed");
        }
    }

    #[test]
    fn only_isolated_street_is_eligible() {
        let road = (vec![[0.0, -150.0], [0.0, 150.0]], "street", "none", 0i8);
        let mut synth = VehicleNaviRouteSynthesizer::new();
        let scenarios: Vec<(Vec<_>, u8)> = vec![
            (vec![], 2),
            (
                vec![(vec![[100.0, 10.0], [0.0, 10.0]], "street", "none", 1)],
                0,
            ),
            (
                vec![(vec![[-100.0, 10.0], [100.0, 10.0]], "street", "bridge", 0)],
                0,
            ),
        ];
        for (extra, expected) in scenarios {
            let mut roads = vec![road.clone()];
            roads.extend(extra);
            let mut renderer = MapRenderer::default();
            let mut source = FakeMapboxSource::new(roads);
            assert!(synth
                .synthesize_with_renderer(
                    Some(&gps_origin()),
                    Some(&inst("turn", "right", 10.0)),
                    &mut renderer,
                    &mut source,
                    10.0,
                )
                .unwrap()
                .is_none());
            assert_eq!(synth.missing_branch(), expected);
        }
        synth.reset();
        assert_eq!(synth.missing_branch(), 0);
    }

    #[test]
    fn small_stock_rounding_correction_requires_new_camera_frames() {
        let mut h = Harness::new(2);
        approach(&mut h, 1.0, 0.4);
        assert!(h.tick(10.04, 12.3, None).is_none());
        for i in 0..3i32 {
            let now = 10.09 + 0.05 * f64::from(i);
            assert!(h.tick(now, 11.9 - f64::from(i) * 0.2, None).is_none());
            h.detector.observe(&camera(now, 1.0, 0.4));
        }
        assert_eq!(h.tick(10.24, 11.3, None).unwrap().0, 10);
        h.car_state.steering_pressed = true;
        h.detector.observe(&camera(10.24, 1.0, 0.4));
        assert!(h.tick(10.29, 11.1, None).is_none());
        h.car_state.steering_pressed = false;
        h.detector.observe(&camera(10.29, 1.0, 0.4));
        assert!(h.tick(10.34, 10.9, None).is_none());
    }

    #[test]
    fn existing_curve_is_not_an_unmapped_branch() {
        let road = (
            vec![[0.0, -100.0], [0.0, 8.0], [40.0, 85.0]],
            "street",
            "none",
            0i8,
        );
        let mut renderer = MapRenderer::default();
        let mut source = FakeMapboxSource::new(vec![road]);
        let mut synth = VehicleNaviRouteSynthesizer::new();
        assert!(synth
            .synthesize_with_renderer(
                Some(&gps_origin()),
                Some(&inst("turn", "right", 10.0)),
                &mut renderer,
                &mut source,
                10.0,
            )
            .unwrap()
            .is_none());
        assert_eq!(synth.missing_branch(), 0);
    }

    #[test]
    fn right_entrance_on_continuing_street() {
        let cases = [
            "entrance",
            "no_branch",
            "lost_branch",
            "translation",
            "left",
            "shoulder",
            "brief",
            "flat_right",
            "stale",
            "unstable",
            "override",
            "blindspot",
            "lost_camera",
            "short",
        ];
        for case in cases {
            let mut h = Harness::new(2);
            h.car_state.vehicle_navi_right_branch_confirmed = case != "no_branch";
            for i in 0..101usize {
                let now = 4.99 + (i as f64) * 0.05;
                assert!(h.tick(now, 30.0 - (i as f64) * 0.2, None).is_none());
                let max_x = if case == "short" { 14.0 } else { 32.0 };
                let x: Vec<f64> = (0..33).map(|k| max_x * (k as f64) / 32.0).collect();
                let flare: Vec<f64> = x.iter().map(|&xv| ((15.0 - xv) / 11.0).clamp(0.0, 1.0)).collect();
                let mut left = vec![-2.7; 33];
                let mut right = vec![1.8; 33];
                if case == "unstable" && i % 2 == 1 {
                    for r in &mut right {
                        *r += 1.0;
                    }
                }
                let onset = if case == "brief" { 97 } else { 94 };
                if i >= onset {
                    match case {
                        "translation" => {
                            for l in &mut left {
                                *l += 1.0;
                            }
                            for r in &mut right {
                                *r += 1.0;
                            }
                        }
                        "left" => {
                            for (l, &f) in left.iter_mut().zip(&flare) {
                                *l -= 1.4 * f;
                            }
                        }
                        "flat_right" => {
                            for r in &mut right {
                                *r += 0.9;
                            }
                            for (l, &f) in left.iter_mut().zip(&flare) {
                                *l += 0.4 - 0.8 * f;
                            }
                        }
                        "shoulder" => {
                            for r in &mut right {
                                *r += 1.4;
                            }
                        }
                        _ => {
                            for (l, &f) in left.iter_mut().zip(&flare) {
                                *l -= 0.4 * f;
                            }
                            for (r, &f) in right.iter_mut().zip(&flare) {
                                *r += 0.9 * f;
                            }
                        }
                    }
                }
                let obs = CameraObservation {
                    valid: !(case == "lost_camera" && i == 99),
                    timestamp_eof_ns: ((now - 0.04) * 1e9) as u64,
                    lane_change_off: true,
                    road_edges: vec![
                        RoadEdge {
                            x: x.clone(),
                            y: left,
                        },
                        RoadEdge { x, y: right },
                    ],
                    road_edge_stds: vec![0.4, 0.4],
                };
                h.detector.observe(&obs);
            }
            h.car_state.steering_pressed = case == "override";
            h.car_state.right_blindspot = case == "blindspot";
            if case == "lost_branch" {
                h.car_state.vehicle_navi_right_branch_confirmed = false;
            }
            let t = if case == "stale" { 10.2 } else { 10.05 };
            let out = h.tick(t, 9.8, None);
            assert_eq!(
                out.is_some_and(|(cmd, _)| cmd == 10),
                case == "entrance",
                "case={case}"
            );
        }
    }

    #[test]
    fn only_opted_in_missing_branch_gets_faster_refresh() {
        assert_eq!(next_render_interval(0.01, false, true, true), 0.2);
        assert!((next_render_interval(0.06, false, true, true) - 0.6).abs() < 1e-12);
        assert_eq!(next_render_interval(0.01, false, false, true), 1.0);
        assert_eq!(next_render_interval(0.01, false, true, false), 1.0);
        assert_eq!(next_render_interval(0.01, true, false, false), 0.1);
    }

    #[test]
    fn edge_bend_helper_detects_left_right_and_straight() {
        assert_eq!(edge_bend(&camera(10.0, 1.0, 0.4)), 2);
        assert_eq!(edge_bend(&camera(10.0, -1.0, 0.4)), 1);
        assert_eq!(edge_bend(&camera(10.0, 0.0, 0.4)), 0);
        assert_eq!(edge_bend(&camera(10.0, 1.0, 1.5)), 0);
    }
}
