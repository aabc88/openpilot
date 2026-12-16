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
            self.cooldown = self
                .cooldown
                .max(f64::from(setting).max(if cancelled { 60. } else { 30. }));
        }
        self.reset();
    }
    #[cfg(test)]
    pub(super) fn cooldown(&self) -> f64 {
        self.cooldown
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finish_preserves_existing_larger_cooldown_and_long_setting() {
        let mut kr = KeepRight {
            active: true,
            cooldown: 120.,
            ..Default::default()
        };
        kr.finish(90, true);
        assert!(!kr.active);
        assert_eq!(kr.cooldown, 120.);

        kr.active = true;
        kr.cooldown = 0.;
        kr.finish(90, true);
        assert_eq!(kr.cooldown, 90.);

        kr.active = true;
        kr.cooldown = 0.;
        kr.finish(15, true);
        assert_eq!(kr.cooldown, 60.);

        kr.active = true;
        kr.cooldown = 0.;
        kr.finish(15, false);
        assert_eq!(kr.cooldown, 30.);

        kr.active = true;
        kr.cooldown = 75.;
        kr.finish(15, false);
        assert_eq!(kr.cooldown, 75.);
    }
}
