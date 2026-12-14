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
}

impl Policy {
    pub(crate) fn hold_route_lane(&self, i: &Input, state: State) -> bool {
        let Some(r) = &i.ev4 else { return false };
        i.indicator.valid
            && i.indicator.navigation_valid
            && i.indicator.assistant_valid
            && i.car.can_valid
            && matches!(state, State::Off | State::PreLaneChange)
            && r.guidance.satisfied(r, i, self.lane_position())
    }
}

impl Guidance {
    fn satisfied(&self, r: &Road, i: &Input, sensor: (u8, u8, u8)) -> bool {
        let n = &i.navigation;
        let turn = n.x_turn_info;
        let d = n.x_dist_to_turn;
        let kind = n.atc_type.as_str();
        if !d.is_finite() || d <= 0.0 {
            return false;
        }
        if r.stock {
            if !self.hold
                || self.external
                || !self.confirmed
                || self.stamp == 0
                || !(0.0..=0.55).contains(&(i.indicator.now - self.stamp as f64 * 1e-9))
                || turn != i32::from(self.turn)
                || !(30.0..=700.0).contains(&self.distance)
                || (d - f64::from(self.distance)).abs() > 30.0
                || !(2..=5).contains(&self.mapped)
                || !(self.mapped..=self.mapped + 1).contains(&r.count)
                || !r.known()
            {
                return false;
            }
            return match (turn, kind) {
                (3, "fork left" | "fork left prepare" | "atc left") => {
                    r.lane == self.fork_lane && r.lane < self.mapped
                }
                (4, "fork right" | "fork right prepare" | "atc right") => {
                    self.fork_lane == self.mapped + 1 && r.lane >= self.mapped
                }
                _ => false,
            };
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
}
