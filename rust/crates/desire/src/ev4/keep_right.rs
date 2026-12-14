//! Return from the passing lane after the configured dwell and a clear right lane.
use super::Road;
use crate::{
    side::SideState,
    types::{Config, Input, State, DT},
};

#[derive(Default)]
pub(super) struct KeepRight {
    dwell: f64,
    clear: f64,
    cooldown: f64,
    pub active: bool,
    until: f64,
}
impl KeepRight {
    pub fn waiting(&self) -> bool {
        self.active || self.dwell > 0.
    }
    pub fn tick(&mut self) {
        self.cooldown = (self.cooldown - DT).max(0.);
    }
    pub fn reset(&mut self) {
        self.dwell = 0.;
        self.clear = 0.;
        self.active = false;
    }
    pub fn finish(&mut self, setting: i32, cancelled: bool) {
        if self.active {
            self.cooldown = f64::from(setting).max(if cancelled { 60. } else { 30. });
        }
        self.reset();
    }
    pub fn update(
        &mut self,
        i: &Input,
        r: &Road,
        cfg: &Config,
        sides: [&SideState; 2],
        state: State,
        gap: bool,
    ) -> bool {
        if cfg.ev4.keep_right_time <= 0
            || !r.cruise
            || !r.controlled
            || r.junction
            || i.car.v_ego < 60. / 3.6
            || self.cooldown > 0.
        {
            self.reset();
            return false;
        }
        if self.active {
            if !gap || i.indicator.now >= self.until {
                self.reset();
            }
            return self.active;
        }
        if state != State::Off {
            self.clear = 0.;
            return false;
        }
        let [left, right] = sides;
        let in_first = (right.lane_available || right.edge_available)
            && if r.known() && r.count >= 2 {
                r.lane == 1
            } else {
                left.lane_exist_count.counter <= 0
                    && !left.lane_change_available_geom
                    && left.dist_to_edge < 3.2
                    && i.model.lane_line_probs[0] < 0.3
            };
        if !in_first {
            self.dwell = if left.lane_available {
                0.
            } else {
                (self.dwell - 2. * DT).max(0.)
            };
            self.clear = 0.;
            return false;
        }
        self.dwell += DT;
        self.clear = if self.dwell >= f64::from(cfg.ev4.keep_right_time) && gap {
            self.clear + DT
        } else {
            0.
        };
        self.active = self.clear >= 3.;
        if self.active {
            self.until = i.indicator.now + super::pulse_duration(cfg);
        }
        self.active
    }
}
