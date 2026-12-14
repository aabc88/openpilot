//! Stock EV4 highway lane preparation and lead-based passing requests.
//! Drivingd submits these through the ordinary lane-change state machine.
use crate::{
    lever::LaneCrossing,
    side::SideState,
    types::{Config, Input, State, DT, MIN_SPEED},
};
use serde::{Deserialize, Serialize};
mod bus_lane;
mod keep_right;
mod lane;
mod merge;
pub(crate) mod rear;
pub mod route;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub keep_right_time: i32,
    pub pre_lane: bool,
    pub separate: bool,
    pub stock_pre_lane: bool,
    pub kick_model: bool,
    pub pass: bool,
    pub return_after_pass: bool,
    pub min_speed: i32,
    pub drop: i32,
    pub max_drop: i32,
    pub fast_diff: i32,
    pub slow_time: i32,
    pub cooldown: i32,
    pub junction_assist: bool,
}
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize)]
pub struct Track {
    pub distance: f64,
    pub relative: f64,
    pub path: f64,
    pub y: f64,
}
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Exit {
    pub source: u8,
    pub side: u8,
    pub distance: f64,
    pub length: f64,
}
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Road {
    #[serde(default)]
    pub guidance: route::Guidance,
    pub controlled: bool,
    pub prohibited: bool,
    pub junction: bool,
    pub merge_from_left: bool,
    pub is_exit: bool,
    pub junction_side: u8,
    pub junction_distance: f64,
    pub exits: Vec<Exit>,
    pub gps: Option<[f64; 2]>,
    pub heading: Option<f64>,
    pub bus_zone: bool,
    pub stock: bool,
    pub lane: u8,
    pub count: u8,
    pub radar_lane_extent: [f64; 2],
    pub rear_lateral: [f64; 2],
    #[serde(rename = "blind", skip_serializing_if = "no_blind_warning")]
    pub legacy_blind: [bool; 2],
    pub vision_blind: [bool; 2],
    pub oem_blind: [bool; 2],
    pub rear_available: bool,
    pub rear_block: [bool; 2],
    pub rear: [f64; 2],
    pub front: [f64; 2],
    pub cruise: bool,
    pub set_speed: f64,
    pub lead: bool,
    pub radar: bool,
    pub id: i64,
    pub distance: f64,
    pub speed: f64,
    pub accel: f64,
    pub radar_valid: bool,
    pub tracks: [Vec<Track>; 2],
    pub vision: Vec<[f64; 3]>,
}

fn fresh_line(i: &Input) -> bool {
    i.car.lane_line_info_mono_time > 0
        && (0.0..0.35).contains(&(i.indicator.now - i.car.lane_line_info_mono_time as f64 * 1e-9))
}
fn no_blind_warning(flags: &[bool; 2]) -> bool {
    *flags == [false; 2]
}

fn pulse_duration(config: &Config) -> f64 {
    ((config.delay_tenths * 0.1 + 0.5) / DT).floor().max(10.) * DT
}

fn window(lanes: u8) -> f64 {
    (2000. + 500. * f64::from(lanes.saturating_sub(1))).min(3500.)
}
impl Road {
    pub(crate) fn known(&self) -> bool {
        self.lane > 0 && self.lane <= self.count && self.count < 15
    }
    fn earlier_exit(&self, d: f64, side: u8) -> bool {
        let tapers: Vec<_> = self
            .exits
            .iter()
            .filter(|p| p.source == 2 && p.distance + p.length > -60.)
            .collect();
        let stubs: Vec<_> = self
            .exits
            .iter()
            .filter(|p| {
                p.source == 1
                    && (p.side == 0 || p.side == side)
                    && p.distance > -60.
                    && p.distance <= d + 250.
            })
            .collect();
        if let Some(route) = stubs.iter().min_by_key(|p| ordered((p.distance - d).abs())) {
            return stubs.iter().any(|s| {
                let earlier = s.distance < route.distance - 100.
                    || (s.distance == route.distance
                        && route.distance < d - 250.
                        && tapers.iter().any(|t| {
                            t.distance > route.distance + 30.
                                && (t.distance + t.length - d).abs() < 300.
                        }));
                let start = tapers
                    .iter()
                    .filter(|t| (s.distance - 450.0..=s.distance + 20.).contains(&t.distance))
                    .map(|p| p.distance)
                    .max_by(f64::total_cmp)
                    .unwrap_or(s.distance - 450.);
                earlier && start <= 30. && s.distance >= -30.
            });
        }
        if let Some(route) = tapers
            .iter()
            .min_by_key(|t| ordered((t.distance + t.length - d).abs()))
            .filter(|t| (t.distance + t.length - d).abs() <= 400.)
        {
            return tapers.iter().any(|t| {
                t.distance + t.length < route.distance + route.length - 100.
                    && t.distance <= 30.
                    && (t.distance + t.length + 150.).min(route.distance - 10.) >= 0.
            });
        }
        self.is_exit
            && (self.junction_side == 0 || self.junction_side == side)
            && (0. ..=250.).contains(&self.junction_distance)
            && d - self.junction_distance > 100.
    }
}
// Distances used as keys here are absolute and therefore nonnegative.
fn ordered(value: f64) -> u64 {
    value.to_bits()
}
#[derive(Default)]
pub struct Policy {
    pass: u8,
    return_pending: bool,
    wait: f64,
    clear: f64,
    slow: f64,
    fast: f64,
    track: i64,
    cooldown: f64,
    solid_until: [f64; 2],
    oem_until: [f64; 2],
    approach: [rear::Approach; 2],
    position: lane::Position,
    keep_right: keep_right::KeepRight,
    merge: merge::Merge,
    pub prepare_direction: u8,
    blue_until: f64,
    last_now: Option<f64>,
    started_lane: Option<(u8, u8)>,
    crossing: LaneCrossing,
    remaining: f64,
    closest: f64,
    retry_after: f64,
    prepare_side: u8,
    last_busy: f64,
    dashed_frames: [u8; 2],
    city_dashed_since: [Option<f64>; 2],
}
#[derive(PartialEq, Eq)]
enum Move {
    Navigation,
    Opening,
    Dashed,
    Overtake,
    KeepRight,
}

#[derive(Default, Clone, Copy)]
pub struct Request {
    pub side: u8,
    pub passing: bool,
}
impl Policy {
    fn reset_candidate(&mut self) {
        self.slow = 0.;
        self.fast = 0.;
        self.clear = 0.;
        self.track = -1;
    }
    pub fn cancel(&mut self) {
        self.keep_right.reset();
        self.pass = 0;
        self.return_pending = false;
        self.wait = 0.;
        self.reset_candidate();
    }
    pub fn lane_position(&self) -> (u8, u8, u8) {
        (
            self.position.lane,
            self.position.count,
            self.position.confidence,
        )
    }
    pub fn crossed_lane(&mut self, direction: u8) {
        self.position.completed(direction);
    }
    fn previous_crossed(&self, r: &Road, direction: u8) -> bool {
        self.started_lane.is_none_or(|(previous, start)| {
            previous != direction
                || start > 0
                    && r.known()
                    && self.crossing.since >= 0.
                    && if direction == 1 {
                        r.lane < start
                    } else {
                        r.lane > start
                    }
        })
    }
    pub fn prepare_requested(
        &self,
        i: &Input,
        side: &SideState,
        direction: u8,
        fresh_request: bool,
    ) -> bool {
        let Some(r) = &i.ev4 else { return false };
        let retry = r.known()
            && r.lane != if direction == 1 { 1 } else { r.count }
            && self.previous_crossed(r, direction)
            && i.indicator.now - self.last_busy >= 3.0
            && i.indicator.now >= self.retry_after
            && i.indicator.now >= self.oem_until[usize::from(direction - 1)]
            && fresh_line(i)
            && side.lane_change_available
            && (matches!(side.lane_line_info_raw, 10 | 15 | 20 | 25)
                || direction == 2 && side.lane_line_info_raw == 35);
        fresh_request && self.prepare_side != direction || retry
    }
    pub fn preparing(&mut self, i: &Input, direction: u8) {
        if self.prepare_side != direction {
            self.started_lane = None;
        }
        self.prepare_side = direction;
        self.remaining = i.navigation.x_dist_to_turn;
        self.closest = self.remaining;
    }
    pub fn note_busy(&mut self, now: f64) {
        self.last_busy = now;
    }
    pub fn dashed_ready(&self, direction: u8) -> bool {
        matches!(direction, 1 | 2) && self.dashed_frames[usize::from(direction - 1)] > 4
    }
    pub fn admitted(&mut self, request: Request, i: &Input) {
        if !request.passing {
            self.preparing(i, request.side);
            if let Some(r) = &i.ev4 {
                self.started_lane = Some((request.side, if r.known() { r.lane } else { 0 }));
            }
            self.crossing = LaneCrossing::default();
        }
    }
    pub fn finished(&mut self, completed: bool, cfg: &Settings) {
        self.merge.finish();
        if self.keep_right.active {
            self.keep_right.finish(cfg.keep_right_time, false);
        }
        if self.pass != 0 {
            self.return_pending = completed && self.pass == 1 && cfg.return_after_pass;
            self.pass = 0;
            self.wait = 0.;
            self.reset_candidate();
            self.cooldown = f64::from(cfg.cooldown);
        }
    }
    pub fn driver_cancel(&mut self, now: f64, preparing: bool) {
        self.cancel();
        if preparing {
            self.retry_after = now + 10.;
        }
    }
    pub fn update(
        &mut self,
        i: &Input,
        config: &Config,
        sides: [&SideState; 2],
        state: State,
        busy: bool,
        turning: bool,
    ) -> Request {
        let cfg = &config.ev4;
        let Some(r) = &i.ev4 else {
            return Request::default();
        };
        let now = i.indicator.now;
        let d = i.navigation.x_dist_to_turn;
        self.cooldown = (self.cooldown - DT).max(0.);
        self.keep_right.tick();
        let continuous = self
            .last_now
            .is_some_and(|t| (0.0..=0.15).contains(&(now - t)));
        if self.last_now.is_some() && !continuous {
            self.cancel();
        }
        self.last_now = Some(now);
        let lines = [i.car.left_lane_line, i.car.right_lane_line];
        for s in 0..2 {
            if lines[s] % 10 == 1 {
                self.solid_until[s] = now + 1.;
            }
            if cfg.pass {
                self.approach[s].update(now, r.rear[s]);
            } else {
                self.approach[s] = rear::Approach::default();
            }
        }
        self.position.update(i, r, sides);
        let restricted = bus_lane::status(r);
        if lines[0] / 10 == 3 && restricted != Some(false) {
            self.blue_until = now + 10.;
        }
        let kind = i.navigation.atc_type.as_str();
        let fork = match kind.trim_end_matches(" prepare") {
            "fork left" | "atc left" => 1,
            "fork right" | "atc right" => 2,
            _ => 0,
        };
        for s in 0..2 {
            if r.oem_blind[s] && (fork == s as u8 + 1 || now < self.oem_until[s]) {
                self.oem_until[s] = now + 0.3;
            }
        }
        let pre = if cfg.separate && r.stock {
            cfg.stock_pre_lane
        } else {
            cfg.pre_lane
        };
        for s in 0..2 {
            self.city_dashed_since[s] = if fresh_line(i) && matches!(lines[s], 10 | 15) {
                Some(
                    self.city_dashed_since[s]
                        .filter(|_| continuous)
                        .unwrap_or(now),
                )
            } else {
                None
            };
            let active = if s == 0 {
                pre && r.controlled && matches!(kind, "atc left" | "fork left")
            } else {
                matches!(kind, "atc right" | "fork right")
            };
            let line_ok = matches!(lines[s], 10 | 15)
                || r.controlled && matches!(lines[s], 20 | 25)
                || s == 1 && matches!(lines[s], 30 | 35);
            self.dashed_frames[s] = if active
                && state == State::PreLaneChange
                && !busy
                && config.need_torque == 0
                && i.lateral_active
                && i.car.can_valid
                && i.indicator.assistant_valid
                && i.indicator.navigation_valid
                && !r.prohibited
                && i.car.drive
                && !i.car.vehicle_sensors_invalid
                && !i.car.trailer_connected
                && !i.car.cruise_cancel_state
                && !i.car.steer_fault_temporary
                && !i.car.steer_fault_permanent
                && i.car.v_ego >= MIN_SPEED
                && fresh_line(i)
                && line_ok
                && ![i.car.left_blindspot, i.car.right_blindspot][s]
                && self.clear_side(i, r, sides[s], s, Move::Dashed)
            {
                if continuous {
                    self.dashed_frames[s].saturating_add(1)
                } else {
                    1
                }
            } else {
                0
            };
        }
        let known = i.car.can_valid && r.known();
        let (lane, count) = if known {
            (r.lane, r.count)
        } else if self.position.confidence >= 65 && self.position.count >= 2 {
            (self.position.lane, self.position.count)
        } else {
            (0, 0)
        };
        let remaining = if fork == 1 {
            lane.saturating_sub(1)
        } else {
            count.saturating_sub(lane)
        };
        let lanes_needed = if known { remaining } else { remaining.max(1) };
        let preparing = i.lateral_active
            && i.indicator.navigation_valid
            && !self.hold_route_lane(i, state)
            && r.controlled
            && pre
            && fork != 0
            && lanes_needed > 0
            && d > 0.
            && d <= window(lanes_needed)
            && (known || {
                let side = sides[usize::from(fork - 1)];
                side.lane_exist_count.counter > 0 || side.lane_change_available_geom
            });
        self.prepare_direction = if preparing { fork } else { 0 };
        if self.prepare_side != 0 {
            if self.started_lane.is_some() {
                self.crossing
                    .update(&i.model.lane_lines, self.prepare_side == 1);
            }
            self.remaining -= i.car.v_ego.max(0.) * DT;
            if fork != 0 {
                self.closest = self.closest.min(d);
            }
            if self.remaining < -100. && (fork == 0 || d > self.closest + 100.) {
                self.started_lane = None;
                self.prepare_side = 0;
            }
        }
        let route_blocks = !(matches!(
            kind,
            "" | "none" | "straight" | "none prepare" | "straight prepare"
        ) || kind.ends_with(" prepare") && d > 2000.);
        let merge = self
            .merge
            .update(i, r, sides, config, busy, turning, state, route_blocks);
        if busy && self.keep_right.active {
            self.keep_right.finish(cfg.keep_right_time, true);
        }
        if busy
            || !i.lateral_active
            || !i.car.can_valid
            || i.car.trailer_connected
            || !i.car.drive
            || !i.car.v_ego.is_finite()
            || i.car.v_ego < MIN_SPEED
            || i.car.steer_fault_temporary
            || i.car.steer_fault_permanent
            || i.car.cruise_cancel_state
            || i.car.vehicle_sensors_invalid
            || !i.indicator.assistant_valid
            || !i.indicator.navigation_valid
        {
            self.cancel();
            return Request::default();
        }
        let executing = matches!(state, State::Starting | State::Finishing);
        if executing {
            return Request::default();
        }
        if merge {
            self.keep_right.reset();
            return Request {
                side: 1,
                passing: true,
            };
        }
        if self.prepare_direction != 0 {
            self.cancel();
            // Publish navigation intent while the adjacent lane is occupied. The
            // FSM checks the live gap again before entering Starting.
            return Request {
                side: fork,
                passing: false,
            };
        }
        if !r.cruise
            || turning
            || r.prohibited
            || !r.controlled
            || (cfg.junction_assist && r.junction)
            || route_blocks
        {
            self.keep_right.reset();
            self.pass = 0;
            self.reset_candidate();
            return Request::default();
        }
        if self.return_pending || self.pass == 2 {
            if !cfg.return_after_pass {
                self.cancel();
                return Request::default();
            }
            self.wait += DT;
            let clear = self.clear_side(i, r, sides[1], 1, Move::Overtake);
            self.clear = if clear { self.clear + DT } else { 0. };
            if !clear && self.pass == 2 {
                self.pass = 0;
                self.return_pending = true;
            }
            if self.wait >= 5. && self.clear >= 3. {
                self.pass = 2;
                self.return_pending = false;
            }
            return Request {
                side: if clear { self.pass } else { 0 },
                passing: clear && self.pass != 0,
            };
        }
        if self.pass == 0 && !self.return_pending && config.need_torque == 0 {
            let gap =
                cfg.keep_right_time > 0 && self.clear_side(i, r, sides[1], 1, Move::KeepRight);
            if self.keep_right.update(i, r, config, sides, state, gap) {
                return Request {
                    side: 2,
                    passing: true,
                };
            }
        } else {
            self.keep_right.reset();
        }
        if !cfg.pass {
            self.reset_candidate();
            return Request::default();
        }
        let entering = !r.known() || r.lane <= 2;
        let bus = (entering && restricted == Some(true))
            || (restricted != Some(false) && (now < self.blue_until || (entering && r.bus_zone)));
        let exit_reserved =
            fork == 2 && d > 0. && d <= window(remaining.saturating_add(1)) + i.car.v_ego * 10.;
        let allowed = !exit_reserved
            && !bus
            && (!r.known() || r.lane > 1)
            && self.clear_side(i, r, sides[0], 0, Move::Overtake);
        if self.pass == 1 {
            if !allowed {
                self.pass = 0;
                self.reset_candidate();
            }
            return Request {
                side: self.pass,
                passing: self.pass != 0,
            };
        }
        // A solid divider invalidates the candidate itself, including time spent following the lead.
        if self.cooldown > 0.
            || state != State::Off
            || exit_reserved
            || !matches!(lines[0] % 10, 0 | 5)
            || lines[0] / 10 == 3 && restricted != Some(false)
            || bus
            || (r.known() && r.lane == 1)
        {
            self.reset_candidate();
            return Request::default();
        }
        let candidate = r.lead
            && r.set_speed >= f64::from(cfg.min_speed) / 3.6
            && (cfg.max_drop == 0
                || i.car.v_ego > r.set_speed * (1. - f64::from(cfg.max_drop) / 100.) + 1e-6);
        let slow =
            candidate && i.car.v_ego <= r.set_speed * (1. - f64::from(cfg.drop) / 100.) + 1e-6;
        let fast = candidate
            && cfg.fast_diff > 0
            && r.radar
            && r.id >= 0
            && (25. ..=100.).contains(&r.distance)
            && r.speed >= 30. / 3.6
            && r.accel >= -1.5
            && r.set_speed - r.speed >= f64::from(cfg.fast_diff) / 3.6 - 1e-6
            && i.car.v_ego >= r.speed - 5. / 3.6;
        self.slow = if slow { self.slow + DT } else { 0. };
        self.fast = if fast {
            if r.id == self.track {
                self.fast + DT
            } else {
                DT
            }
        } else {
            0.
        };
        self.track = if fast { r.id } else { -1 };
        self.clear = if allowed && (slow || fast) {
            self.clear + DT
        } else {
            0.
        };
        if self.clear + 1e-6 >= 0.3
            && (self.fast + 1e-6 >= 1.5 || self.slow + 1e-6 >= f64::from(cfg.slow_time))
        {
            self.pass = 1;
            self.reset_candidate();
        }
        Request {
            side: self.pass,
            passing: self.pass != 0,
        }
    }
    pub fn city_line_ready(&self, now: f64, direction: u8) -> bool {
        self.city_dashed_since[usize::from(direction - 1)].is_some_and(|t| now - t >= 0.3)
    }
    /// Recheck active fork requests as well as the advance preparation phase.
    pub fn atc_clear(&self, i: &Input, side: &SideState, direction: u8, opening: bool) -> bool {
        let Some(r) = &i.ev4 else { return false };
        let s = usize::from(direction - 1);
        let outer = !r.known()
            || matches!(side.lane_line_info_raw, 15 | 25)
            || if s == 0 {
                r.lane <= 2
            } else {
                r.lane.saturating_add(1) >= r.count
            };
        i.car.can_valid
            && i.indicator.now >= self.retry_after
            && self.previous_crossed(r, direction)
            && i.indicator.navigation_valid
            && i.indicator.assistant_valid
            && !r.prohibited
            && !(outer
                && i.navigation.atc_type.starts_with("fork")
                && r.earlier_exit(i.navigation.x_dist_to_turn, direction))
            && self.clear_side(
                i,
                r,
                side,
                s,
                if opening && r.controlled && !r.known() && fresh_line(i) {
                    Move::Opening
                } else {
                    Move::Navigation
                },
            )
    }
    fn clear_side(&self, i: &Input, r: &Road, side: &SideState, s: usize, purpose: Move) -> bool {
        let passing = matches!(purpose, Move::Overtake | Move::KeepRight);
        let now = i.indicator.now;
        if (!side.lane_change_available && purpose != Move::Opening)
            || passing && !side.lane_available
            || side.side_object_detected
            || side.bsd_hold_counter > 0
            || i.car.steering_pressed
            || !r.rear_available
            || r.rear_block[s]
            || r.legacy_blind[s]
            || r.vision_blind[s]
            || (passing || !side.rear.receding) && [i.car.left_blindspot, i.car.right_blindspot][s]
            || r.oem_blind[s]
            || !r.radar_valid
            || !passing && now < self.oem_until[s]
            || side.rear.far_blocked()
            || side.rear.ttc_blocked()
            || passing
                && ((r.rear[s] > 0. && r.rear[s] < 20.)
                    || purpose == Move::Overtake && now < self.approach[s].until
                    || (r.rear[s] >= 24.85 && !side.rear.receded_out))
            || r.front[s] > 0. && r.front[s] < if passing { 15. } else { 7. }
        {
            return false;
        }
        let line = side.lane_line_info_raw;
        if (!matches!(line, 10 | 15 | 20 | 25 | 30 | 35) && purpose != Move::Opening)
            || (!passing
                && ((purpose != Move::Dashed && now < self.solid_until[s])
                    || s == 0 && line / 10 == 3))
        {
            return false;
        }
        let min_gap = 25_f64.max(i.car.v_ego * 1.2);
        let front = |d: f64, v: f64| {
            d >= min_gap && d + 3. * v >= min_gap && !(v < -0.5 && d < 65. && d / (-v) < 5.)
        };
        if r.tracks[s].iter().any(|t| {
            !t.distance.is_finite()
                || !t.relative.is_finite()
                || !t.path.is_finite()
                || (t.path.abs() <= 5.2
                    && ((-15. ..=5.).contains(&t.distance)
                        || (-25. ..-15.).contains(&t.distance) && t.relative > -1.
                        || t.distance > 5. && !front(t.distance, t.relative)))
        }) {
            return false;
        }
        if !passing {
            return true;
        }
        let (a, b) = if s == 0 { (0, 1) } else { (2, 3) };
        if !(i.model.lane_line_probs[a] >= 0.5 && i.model.lane_line_probs[b] >= 0.5) {
            return false;
        }
        let (a, b) = (i.model.lane_lines[a][0], i.model.lane_lines[b][0]);
        if !(a.is_finite() && b.is_finite() && a < b) {
            return false;
        }
        let (lo, hi) = if s == 0 {
            let hi = (b + 0.5).min(-1.);
            ((a - 0.8).min(hi - 2.5), hi)
        } else {
            let lo = (a - 0.5).max(1.);
            (lo, (b + 0.8).max(lo + 2.5))
        };
        r.vision.iter().all(|&[d, y, v]| {
            d.is_finite()
                && y.is_finite()
                && v.is_finite()
                && (!(lo..=hi).contains(&y) || front(d, v - i.car.v_ego))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scene() -> (Input, Config, [SideState; 2]) {
        let mut input = Input::default();
        input.indicator.assistant_valid = true;
        input.indicator.navigation_valid = true;
        input.car.left_lane_line = 10;
        input.car.right_lane_line = 10;
        input.car.v_ego = 29.;
        input.ev4 = Some(Road {
            controlled: true,
            lane: 2,
            count: 4,
            cruise: true,
            set_speed: 31.,
            lead: true,
            radar: true,
            id: 33,
            distance: 40.,
            speed: 27.,
            rear_available: true,
            radar_valid: true,
            ..Default::default()
        });
        let sides = ["left", "right"].map(|name| {
            let mut side = SideState::new(name);
            side.lane_available = true;
            side.lane_change_available = true;
            side.update_line(10);
            side
        });
        let settings = Settings {
            pre_lane: true,
            pass: true,
            min_speed: 50,
            drop: 10,
            max_drop: 40,
            slow_time: 5,
            fast_diff: 7,
            cooldown: 10,
            ..Default::default()
        };
        (
            input,
            Config {
                ev4: settings,
                ..Default::default()
            },
            sides,
        )
    }

    #[test]
    fn a_queued_pass_rechecks_the_side_and_sensor_freshness() {
        let (mut input, cfg, sides) = scene();
        let mut policy = Policy::default();
        let advance = |policy: &mut Policy, input: &mut Input, state| {
            input.indicator.now += DT;
            policy
                .update(input, &cfg, [&sides[0], &sides[1]], state, false, false)
                .side
        };
        input.car.left_lane_line = 21;
        for _ in 0..30 {
            assert_eq!(advance(&mut policy, &mut input, State::Off), 0);
        }
        input.car.left_lane_line = 10;
        for _ in 0..29 {
            assert_eq!(advance(&mut policy, &mut input, State::Off), 0);
        }
        assert_eq!(advance(&mut policy, &mut input, State::Off), 1);
        input.ev4.as_mut().unwrap().rear_block[0] = true;
        assert_eq!(advance(&mut policy, &mut input, State::PreLaneChange), 0);
        input.ev4.as_mut().unwrap().rear_block[0] = false;
        input.indicator.assistant_valid = false;
        for _ in 0..40 {
            assert_eq!(advance(&mut policy, &mut input, State::Off), 0);
        }
    }

    #[test]
    fn missing_lane_uses_geometry_and_never_confirms_a_second_move() {
        let (mut i, cfg, mut sides) = scene();
        i.navigation.atc_type = "fork right prepare".into();
        i.navigation.x_dist_to_turn = 800.;
        i.ev4.as_mut().unwrap().count = 0;
        sides[1].lane_change_available_geom = true;
        let mut policy = Policy::default();
        let request = policy.update(&i, &cfg, [&sides[0], &sides[1]], State::Off, false, false);
        assert_eq!(request.side, 2);
        assert!(policy.atc_clear(&i, &sides[1], 2, false));
        policy.admitted(request, &i);
        policy.crossing.since = 1.;
        assert!(!policy.prepare_requested(&i, &sides[1], 2, true));
        assert!(!policy.atc_clear(&i, &sides[1], 2, false));
        sides[1].lane_change_available_geom = false;
        assert_eq!(
            policy
                .update(&i, &cfg, [&sides[0], &sides[1]], State::Off, false, false)
                .side,
            0
        );
    }

    #[test]
    fn a_merge_needs_clearance_and_never_arms_with_torque_required() {
        let (mut i, mut cfg, mut sides) = scene();
        let mut policy = Policy::default();
        cfg.ev4.junction_assist = true;
        cfg.ev4.pass = false;
        i.ev4.as_mut().unwrap().merge_from_left = true;
        i.ev4.as_mut().unwrap().junction_distance = 40.;
        sides[1].lane_change_available_geom = false;
        let step = |policy: &mut Policy, i: &mut Input, cfg: &Config| {
            i.indicator.now += DT;
            policy
                .update(i, cfg, [&sides[0], &sides[1]], State::Off, false, false)
                .side
        };
        cfg.need_torque = 1;
        for _ in 0..30 {
            assert_eq!(step(&mut policy, &mut i, &cfg), 0);
        }
        cfg.need_torque = 0;
        i.car.left_blindspot = true;
        for _ in 0..30 {
            assert_eq!(step(&mut policy, &mut i, &cfg), 0);
        }
        i.car.left_blindspot = false;
        for _ in 0..15 {
            assert_eq!(step(&mut policy, &mut i, &cfg), 0);
        }
        assert_eq!(step(&mut policy, &mut i, &cfg), 1);
    }

    #[test]
    fn keep_right_requires_dwell_and_continuous_clearance() {
        let (mut i, mut cfg, sides) = scene();
        cfg.ev4.pass = false;
        cfg.ev4.keep_right_time = 1;
        i.ev4.as_mut().unwrap().lane = 1;
        let mut policy = Policy::default();
        let step = |policy: &mut Policy, i: &mut Input| {
            i.indicator.now += DT;
            policy
                .update(i, &cfg, [&sides[0], &sides[1]], State::Off, false, false)
                .side
        };
        for _ in 0..60 {
            assert_eq!(step(&mut policy, &mut i), 0);
        }
        i.ev4.as_mut().unwrap().rear[1] = 12.;
        assert_eq!(step(&mut policy, &mut i), 0);
        i.ev4.as_mut().unwrap().rear[1] = 0.;
        for _ in 0..59 {
            assert_eq!(step(&mut policy, &mut i), 0);
        }
        assert!((0..3).any(|_| step(&mut policy, &mut i) == 2));
        i.ev4.as_mut().unwrap().rear_block[1] = true;
        assert_eq!(step(&mut policy, &mut i), 0);
    }

    #[test]
    fn an_earlier_same_side_fork_blocks_only_the_outer_lane_move() {
        let (mut input, cfg, sides) = scene();
        input.navigation.atc_type = "fork right prepare".into();
        input.navigation.x_dist_to_turn = 528.;
        let r = input.ev4.as_mut().unwrap();
        r.lane = 3;
        r.exits = [129., 520.]
            .map(|distance| Exit {
                source: 1,
                side: 2,
                distance,
                length: 0.,
            })
            .to_vec();
        let mut policy = Policy::default();
        let request = |p: &mut Policy, i: &Input| {
            let dir = p
                .update(i, &cfg, [&sides[0], &sides[1]], State::Off, false, false)
                .side;
            if dir != 0 && p.atc_clear(i, &sides[(dir - 1) as usize], dir, false) {
                dir
            } else {
                0
            }
        };
        assert_eq!(request(&mut policy, &input), 0);
        input.ev4.as_mut().unwrap().lane = 2;
        assert_eq!(request(&mut policy, &input), 2);
        input.ev4.as_mut().unwrap().rear_available = false;
        assert_eq!(request(&mut policy, &input), 0);
    }
}
