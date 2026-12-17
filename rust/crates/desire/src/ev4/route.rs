//! Mirror the EV4 lane veto in desire_lib/lane_estimator.py. Guidance can
//! suppress an unnecessary automatic move but cannot request a new one.
use super::{Input, Policy, Road, State};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct Guidance {
    pub external: bool,
    pub suggested: u16,
    pub lanes: u8,
    pub mapped: u8,
    pub hold: bool,
    pub fork_lane: u8,
    pub turn: i8,
    pub distance: f32,
    pub stamp: u64,
    pub confirmed: bool,
    pub opening_mono_time: u64,
}

impl Policy {
    pub(crate) fn hold_route_lane(
        &self,
        i: &Input,
        state: State,
        ev4_enabled: bool,
        sensor: (u8, u8, u8),
    ) -> bool {
        let Some(r) = &i.ev4 else { return false };
        if !(i.indicator.valid
            && i.indicator.navigation_valid
            && i.indicator.assistant_valid
            && i.car.can_valid
            && matches!(state, State::Off | State::PreLaneChange))
        {
            return false;
        }
        if r.stock && !ev4_enabled {
            return false;
        }
        r.guidance.satisfied(r, i, sensor)
    }
}

pub(crate) fn ev4_late_atc_move(r: &Road, i: &Input, repeat: bool) -> bool {
    let n = &i.navigation;
    let turn = n.x_turn_info;
    let d = n.x_dist_to_turn;
    if !r.stock
        || r.guidance.external
        || r.turn_source != 1
        || !i.car.can_valid
        || turn != i32::from(r.guidance.turn)
        || !d.is_finite()
        || d <= 0.0
        || !r.guidance.distance.is_finite()
        || r.guidance.distance <= 0.0
        || (f64::from(r.guidance.distance) - d).abs() > 30.0
        || r.known()
    {
        return false;
    }
    let kind = n.atc_type.as_str();
    let dist = f64::from(r.guidance.distance);
    if repeat && matches!((turn, kind), (1, "atc left") | (2, "atc right")) {
        return !r.mainline && dist <= 5.0 * i.car.v_ego;
    }
    if !(turn == 4
        && kind == "fork right"
        && r.turn_display_type == 0x93
        && r.mainline
        && r.curve_route_state != 1
        && dist <= 4.0 * i.car.v_ego)
    {
        return false;
    }
    let matched = r.is_exit
        && r.junction_side == 2
        && r.junction_distance > 0.0
        && (r.junction_distance - dist).abs() <= 15.0;
    !matched
}

impl Guidance {
    pub(crate) fn stock_fork_matches(&self, r: &Road, i: &Input) -> bool {
        let n = &i.navigation;
        let turn = n.x_turn_info;
        let d = n.x_dist_to_turn;
        let kind = n.atc_type.as_str();
        if !r.stock
            || self.external
            || !i.car.can_valid
            || !self.confirmed
            || self.stamp == 0
            || !(0.0..=0.55).contains(&(super::can_now(i) - self.stamp as f64 * 1e-9))
            || turn != i32::from(self.turn)
            || !(30.0..=700.0).contains(&self.distance)
            || !d.is_finite()
            || d <= 0.0
            || (d - f64::from(self.distance)).abs() > 30.0
            || !(2..=5).contains(&self.mapped)
            || !(self.mapped..=self.mapped + 1).contains(&r.count)
            || !r.known()
        {
            return false;
        }
        match (turn, kind) {
            (3, "fork left" | "fork left prepare" | "atc left") => {
                r.lane == self.fork_lane && r.lane < self.mapped
            }
            (4, "fork right" | "fork right prepare" | "atc right") => {
                self.fork_lane == self.mapped + 1 && r.lane >= self.mapped
            }
            _ => false,
        }
    }

    fn satisfied(&self, r: &Road, i: &Input, sensor: (u8, u8, u8)) -> bool {
        let n = &i.navigation;
        let turn = n.x_turn_info;
        let d = n.x_dist_to_turn;
        let kind = n.atc_type.as_str();
        if !d.is_finite() || d <= 0.0 {
            return false;
        }
        if r.stock {
            return self.hold && self.stock_fork_matches(r, i);
        }
        let count = self.lanes;
        let mask = self.suggested;
        if !self.external
            || !(2..15).contains(&count)
            || mask == 0
            || mask >= (1u16 << count)
            || !(self.mapped == 0 || self.mapped == count)
            || !(1..=4).contains(&turn)
        {
            return false;
        }
        let exit = matches!((turn, kind), (3, "fork left") | (4, "fork right"));
        if exit
            && r.count == count
            && r.lane == if turn == 3 { 1 } else { count }
            && r.is_exit
            && i32::from(r.junction_side) == turn - 2
            && r.junction_distance > 0.0
            && (r.junction_distance - d).abs() <= 15.0
        {
            return false;
        }
        let (lane, total) = if r.lane == 0 && r.count == 0 && (65..=100).contains(&sensor.2) {
            (sensor.0, sensor.1)
        } else {
            (r.lane, r.count)
        };
        if total != count || !(1..=count).contains(&lane) {
            return false;
        }
        let here = 1u16 << (lane - 1);
        let toward = if matches!(turn, 1 | 3) {
            here - 1
        } else {
            (1u16 << count) - 2 * here
        };
        mask & here != 0 || mask & toward == 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ssikssik_lane_veto_requires_a_matching_fresh_fork() {
        let mut input = Input::default();
        input.navigation.atc_type = "fork right prepare".into();
        input.navigation.x_turn_info = 4;
        input.navigation.x_dist_to_turn = 220.0;
        input.indicator.now = 4.0;
        let r = Road {
            stock: true,
            lane: 3,
            count: 3,
            ..Default::default()
        };
        let g = Guidance {
            hold: true,
            confirmed: true,
            mapped: 3,
            fork_lane: 4,
            turn: 4,
            stamp: 3_800_000_000,
            distance: 225.0,
            ..Default::default()
        };
        assert!(g.satisfied(&r, &input, (0, 0, 0)));
        input.indicator.now = 4.36;
        assert!(!g.satisfied(&r, &input, (0, 0, 0)));
        input.indicator.now = 4.0;
        input.navigation.x_turn_info = 3;
        assert!(!g.satisfied(&r, &input, (0, 0, 0)));
    }

    #[test]
    fn ssikssik_recommendation_never_requests_a_reversal_or_blocks_a_matched_exit() {
        let mut input = Input::default();
        input.navigation.atc_type = "fork right".into();
        input.navigation.x_turn_info = 4;
        input.navigation.x_dist_to_turn = 120.0;
        let mut g = Guidance {
            external: true,
            suggested: 2,
            lanes: 3,
            ..Default::default()
        };
        let mut r = Road::default();
        assert!(!g.satisfied(&r, &input, (2, 3, 64)));
        assert!(g.satisfied(&r, &input, (2, 3, 65)));
        assert!(!g.satisfied(&r, &input, (1, 3, 90)));
        r.lane = 3;
        r.count = 3;
        assert!(g.satisfied(&r, &input, (0, 0, 0)));
        r.is_exit = true;
        r.junction_side = 2;
        r.junction_distance = 110.0;
        assert!(!g.satisfied(&r, &input, (0, 0, 0)));
        g.lanes = 255;
        assert!(!g.satisfied(&r, &input, (0, 0, 0)));
    }

    #[test]
    fn stock_fork_stamp_uses_boottime_under_suspend_offset() {
        let mut input = Input::default();
        input.navigation.atc_type = "fork right prepare".into();
        input.navigation.x_turn_info = 4;
        input.navigation.x_dist_to_turn = 220.0;
        // Simulate 500 s suspend skew: monotonic = 50 s, boottime = 550 s.
        input.indicator.now = 50.0;
        input.indicator.boot = 550.0;
        let r = Road {
            stock: true,
            lane: 3,
            count: 3,
            ..Default::default()
        };
        let g = Guidance {
            hold: true,
            confirmed: true,
            mapped: 3,
            fork_lane: 4,
            turn: 4,
            stamp: 549_800_000_000,
            distance: 225.0,
            ..Default::default()
        };
        assert!(g.satisfied(&r, &input, (0, 0, 0)));
        input.indicator.boot = 550.36;
        assert!(!g.satisfied(&r, &input, (0, 0, 0)));
    }

    #[test]
    fn non_ev4_hold_route_lane_respects_external_recommendation_but_not_stock() {
        let mut input = Input::default();
        input.indicator.valid = true;
        input.indicator.navigation_valid = true;
        input.indicator.assistant_valid = true;
        input.navigation.atc_type = "fork right".into();
        input.navigation.x_turn_info = 4;
        input.navigation.x_dist_to_turn = 120.0;
        input.ev4 = Some(Road {
            stock: false,
            lane: 2,
            count: 3,
            guidance: Guidance {
                external: true,
                suggested: 2, // lane 2 recommended
                lanes: 3,
                ..Default::default()
            },
            ..Default::default()
        });
        let p = Policy::default();
        assert!(p.hold_route_lane(&input, State::PreLaneChange, false, (0, 0, 0)));

        // Stock fork hold stays EV4-only.
        input.ev4.as_mut().unwrap().stock = true;
        input.ev4.as_mut().unwrap().guidance.external = false;
        input.ev4.as_mut().unwrap().guidance.hold = true;
        input.ev4.as_mut().unwrap().guidance.confirmed = true;
        input.ev4.as_mut().unwrap().guidance.mapped = 3;
        input.ev4.as_mut().unwrap().guidance.fork_lane = 4;
        input.ev4.as_mut().unwrap().guidance.turn = 4;
        input.ev4.as_mut().unwrap().guidance.distance = 120.0;
        input.ev4.as_mut().unwrap().guidance.stamp = 3_900_000_000;
        input.ev4.as_mut().unwrap().lane = 3;
        input.indicator.boot = 4.0;
        assert!(!p.hold_route_lane(&input, State::PreLaneChange, false, (0, 0, 0)));
        assert!(p.hold_route_lane(&input, State::PreLaneChange, true, (0, 0, 0)));
    }

    #[test]
    fn ev4_late_atc_move_vetoes_unlocated_repeat_city_and_unmatched_projected_exit() {
        let mut input = Input::default();
        input.car.v_ego = 10.0;
        input.navigation.atc_type = "atc right".into();
        input.navigation.x_turn_info = 2;
        input.navigation.x_dist_to_turn = 40.0;
        let mut r = Road {
            stock: true,
            turn_source: 1,
            mainline: false,
            guidance: Guidance {
                turn: 2,
                distance: 40.0,
                ..Default::default()
            },
            ..Default::default()
        };
        assert!(!ev4_late_atc_move(&r, &input, false));
        assert!(ev4_late_atc_move(&r, &input, true));
        // Known lane position disables late-move veto.
        r.lane = 1;
        r.count = 2;
        assert!(!ev4_late_atc_move(&r, &input, true));

        // Unmatched projected 0x93 right exit within 4 s.
        input.car.v_ego = 20.0;
        input.navigation.atc_type = "fork right".into();
        input.navigation.x_turn_info = 4;
        input.navigation.x_dist_to_turn = 70.0;
        r = Road {
            stock: true,
            turn_source: 1,
            mainline: true,
            turn_display_type: 0x93,
            curve_route_state: 0,
            guidance: Guidance {
                turn: 4,
                distance: 70.0,
                ..Default::default()
            },
            ..Default::default()
        };
        assert!(ev4_late_atc_move(&r, &input, false));
        // Matching exit junction clears veto.
        r.is_exit = true;
        r.junction_side = 2;
        r.junction_distance = 75.0;
        assert!(!ev4_late_atc_move(&r, &input, false));
    }
}
