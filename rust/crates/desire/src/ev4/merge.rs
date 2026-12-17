//! Mainline on the left of an EV4 entrance ramp. The stock junction marker
//! locates the merge even when the stock lane number is unavailable.
use super::Road;
use crate::{
    side::SideState,
    types::{Config, Input, State, DT, MIN_SPEED},
};

#[derive(Default)]
pub(super) struct Merge {
    closest: Option<f64>,
    lost: f64,
    handled: bool,
    wait: Option<f64>,
    early_clear: f64,
    clear: f64,
    active: bool,
    until: f64,
    cooldown: f64,
}
impl Merge {
    pub fn active(&self) -> bool {
        self.active
    }
    pub fn finish(&mut self) {
        if self.active {
            self.cooldown = 20.;
            self.active = false;
        }
    }
    #[allow(clippy::too_many_arguments)]
    pub fn update(
        &mut self,
        i: &Input,
        r: &Road,
        sides: [&SideState; 2],
        config: &Config,
        busy: bool,
        turning: bool,
        state: State,
        route_blocks: bool,
    ) -> bool {
        self.update_for(
            i,
            r,
            sides,
            config,
            true,
            busy,
            false,
            false,
            turning,
            state,
            route_blocks,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn update_for(
        &mut self,
        i: &Input,
        r: &Road,
        sides: [&SideState; 2],
        config: &Config,
        ev4_strict: bool,
        driver_cancel: bool,
        soft_busy: bool,
        waiting_atc_left_pre: bool,
        turning: bool,
        state: State,
        route_blocks: bool,
    ) -> bool {
        self.cooldown = (self.cooldown - DT).max(0.);
        let hard_reset = if ev4_strict {
            !config.ev4.junction_assist
                || config.need_torque != 0
                || !r.cruise
                || !i.lateral_active
                || i.car.trailer_connected
                || !i.car.can_valid
                || !i.indicator.assistant_valid
                || !i.indicator.navigation_valid
                || !i.car.drive
                || i.car.vehicle_sensors_invalid
                || i.car.cruise_cancel_state
                || i.car.steer_fault_temporary
                || i.car.steer_fault_permanent
        } else {
            !config.ev4.junction_assist
                || !i.lateral_active
                || i.car.trailer_connected
                || !r.cruise
        };
        if hard_reset {
            *self = Self {
                cooldown: self.cooldown,
                ..Self::default()
            };
            return false;
        }
        let from_left = r.merge_from_left && r.controlled;
        let dist = r.junction_distance;
        if driver_cancel {
            if self.wait.is_some()
                || self.active
                || (from_left && dist <= 120.)
                || self.closest.is_some_and(|d| d <= 120.)
            {
                self.handled = true;
                self.closest = None;
            }
            self.wait = None;
            self.active = false;
            self.clear = 0.;
            self.early_clear = 0.;
            return false;
        }
        let passed = if from_left {
            self.lost = 0.;
            if dist > 1. && dist <= 600. {
                if dist > 150. {
                    self.handled = false;
                }
                self.closest = Some(self.closest.unwrap_or(dist).min(dist));
            }
            dist <= 1. && self.closest.is_some()
        } else if let Some(closest) = self.closest {
            self.lost += DT;
            if self.lost >= 3. {
                self.closest = None;
                self.handled = false;
            }
            r.controlled && closest <= 15.
        } else {
            if self.wait.is_none() && !self.active {
                self.handled = false;
            }
            false
        };
        if passed {
            self.closest = None;
            if !self.handled && self.wait.is_none() && !self.active && self.cooldown <= 0. {
                self.wait = Some(0.);
                self.clear = 0.;
            }
        }
        let early = self.wait.is_none()
            && from_left
            && self.closest.is_some()
            && dist > 1.
            && dist <= (i.car.v_ego * 3.5).clamp(30., 110.)
            && !self.handled
            && !self.active
            && self.cooldown <= 0.;
        if !early {
            self.early_clear = 0.;
        }
        if let Some(t) = self.wait.as_mut() {
            *t += DT;
        }
        if self.wait.is_some_and(|t| t >= 20.)
            || !r.controlled
            || config.need_torque != 0
            || route_blocks
            || (i.navigation.x_turn_info == 6
                && i.navigation.x_dist_to_turn > 0.
                && i.navigation.x_dist_to_turn <= 600.)
        {
            self.wait = None;
            self.active = false;
            self.clear = 0.;
            self.early_clear = 0.;
            return false;
        }
        let [left, right] = sides;
        let state_ok = state == State::Off || (!ev4_strict && waiting_atc_left_pre);
        let safe = if ev4_strict {
            right.lane_exist_count.counter <= 0
                && !right.lane_change_available_geom
                && left.lane_change_available
                && matches!(left.lane_line_info_mod, 0 | 5)
                && !i.car.left_blindspot
                && !r.oem_blind[0]
                && !r.vision_blind[0]
                && r.rear_available
                && !left.rear.far_blocked()
                && !left.rear.ttc_blocked()
                && !r.prohibited
                && !turning
                && i.car.v_ego >= MIN_SPEED
                && !i.car.steering_pressed
        } else {
            !soft_busy
                && !r.prohibited
                && !turning
                && i.car.v_ego >= MIN_SPEED
                && !i.car.steering_pressed
                && right.lane_exist_count.counter <= 0
                && !right.lane_change_available_geom
                && left.lane_change_available
                && matches!(left.lane_line_info_mod, 0 | 5)
                && !i.car.left_blindspot
                && !left.rear.far_blocked()
                && !left.rear.ttc_blocked()
        };
        if self.active {
            if matches!(state, State::Starting | State::Finishing) {
                return false;
            }
            if !safe || i.indicator.now >= self.until {
                self.active = false;
                self.wait = Some(0.);
            }
            return self.active;
        }
        if !state_ok || !safe || (!early && self.wait.is_none()) {
            self.clear = 0.;
            self.early_clear = 0.;
            return false;
        }
        let fire = if early {
            self.early_clear += DT;
            self.early_clear >= 0.8
        } else {
            self.clear += DT;
            self.clear >= 0.3
        };
        if fire {
            self.closest = None;
            self.wait = None;
            self.active = true;
            self.until = i.indicator.now + super::pulse_duration(config);
            self.cooldown = 20.;
            self.clear = 0.;
            self.early_clear = 0.;
        }
        fire
    }
}
