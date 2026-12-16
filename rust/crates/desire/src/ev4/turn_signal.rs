//! EV4 CanfdBlinkerKick turn ownership. The command stays separate from
//! maneuver intent: a stopped queue can need the lamp before a turn desire.
use super::{Input, DT};

#[derive(Default)]
pub(crate) struct TurnSignal {
    side: u8,
    entered: bool,
    unwind: f64,
    tail: f64,
    completed: Option<(u8, String, f64)>,
}

impl TurnSignal {
    fn clear(&mut self) {
        self.side = 0;
        self.entered = false;
        self.unwind = 0.;
        self.tail = 0.;
    }

    fn complete(&mut self, cue: u8, kind: &str, distance: f64) {
        if cue == self.side {
            self.completed = Some((cue, kind.into(), distance));
        }
        self.clear();
    }

    pub(crate) fn update(
        &mut self,
        i: &Input,
        kind: &str,
        mask: u8,
        disabled: bool,
        allowed: bool,
    ) -> (u8, u8) {
        let c = &i.car;
        let d = i.navigation.x_dist_to_turn;
        let turn = match kind {
            "turn left" => 1,
            "turn right" => 2,
            _ => 0,
        };
        let mut cue = turn;
        if matches!(kind, "atc left" | "atc right")
            && matches!(i.navigation.x_turn_info, 1 | 2)
            && (0.0..=120.).contains(&d)
        {
            let candidate = if kind == "atc left" { 1 } else { 2 };
            if c.standstill || c.v_ego < 3. || self.side == candidate {
                cue = candidate;
            }
        }
        if let Some((last, old_kind, old_d)) = &mut self.completed {
            if cue != *last || kind != old_kind || (d >= 15. && d > *old_d + 20.) {
                self.completed = None;
            } else {
                *old_d = d;
            }
        }
        let lamps = u8::from(c.left_blinker) | (u8::from(c.right_blinker) << 1);
        let stopped = c.standstill
            && i.ev4.as_ref().is_some_and(|r| r.lat_enabled)
            && !c.steer_fault_temporary
            && !c.steer_fault_permanent;
        if !allowed
            || !(i.lateral_active || i.indicator.turn_hold_allowed || stopped)
            || !c.drive
            || c.cruise_cancel_state
            || c.trailer_connected
            || c.blinker_lever != 0
            || i.ev4.as_ref().is_none_or(|r| r.prohibited)
            || lamps == 3
        {
            if c.blinker_lever != 0 && self.side != 0 {
                self.complete(cue, kind, d);
            } else {
                self.clear();
            }
        } else {
            let angle = if c.steering_angle_deg.is_finite() {
                c.steering_angle_deg
            } else {
                0.
            };
            let sign = |s| if s == 1 { 1. } else { -1. };
            let entered = |s| {
                let a = angle * sign(s);
                turn == s
                    && c.v_ego >= 1. / 3.6
                    && ((d <= 25. && a >= 45.) || a >= 60. || (disabled && a >= 35.))
            };
            if self.side != 0 {
                self.entered |= entered(self.side);
                if self.entered {
                    let a = angle * sign(self.side);
                    let abort =
                        c.steering_pressed && c.steering_torque * sign(self.side) < 0. && a < -10.;
                    self.unwind = if a <= 30. { self.unwind + DT } else { 0. };
                    self.tail = if self.side == cue { 0. } else { self.tail + DT };
                    if abort || a <= 20. || self.unwind >= 0.15 || self.tail >= 5. {
                        self.complete(cue, kind, d);
                    }
                } else if cue != self.side {
                    self.clear();
                }
            }
            let available = |s| lamps == 0 || (lamps == s && mask & s != 0);
            if self.side == 0 && cue != 0 && self.completed.is_none() && available(cue) {
                self.side = cue;
                self.entered = entered(cue);
            }
            if self.side != 0 && !available(self.side) {
                self.clear();
            }
        }
        (self.side, self.completed.as_ref().map_or(0, |done| done.0))
    }
}

/// Preserve the driver's veto for the same exit. A delayed lamp is feedback
/// until it goes dark or the driver issues a new physical request.
#[derive(Default)]
pub(crate) struct ForkCancel {
    fork: u8,
    distance: f64,
    veto: u8,
    tail: u8,
    dark_since: Option<f64>,
    released: bool,
    cancelled_cue: bool,
    handoff: Option<(f64, f64)>,
    pub(super) confirm_left: bool,
}

impl ForkCancel {
    fn update_handoff(&mut self, i: &Input) {
        self.confirm_left = false;
        let Some(r) = i
            .ev4
            .as_ref()
            .filter(|r| i.car.can_valid && !r.guidance.external)
        else {
            self.handoff = None;
            return;
        };
        let now = i.indicator.now;
        let cue = i.navigation.atc_type.as_str();
        let stock = r.stock && r.mainline && r.turn_source == 1;
        if stock
            && self.cancelled_cue
            && self.veto == 2
            && cue == "fork right canceled"
            && self.distance > 0.
            && self.distance <= 100.
        {
            self.handoff = Some((now, 500.));
        } else if let Some((last, limit)) = self.handoff.take() {
            if !(0.0..=0.5).contains(&(now - last)) {
                return;
            }
            if self.fork == 0 && cue == "none" {
                self.handoff = Some((last, limit));
            } else if stock
                && self.fork == 1
                && matches!(cue, "fork left" | "fork left prepare")
                && self.distance > 0.
                && self.distance <= limit
            {
                self.confirm_left = true;
                self.handoff = Some((now, limit.min(self.distance + 100.)));
            }
        }
    }

    pub(crate) fn oppose(&mut self, i: &Input, lamp: u8) {
        let c = &i.car;
        if i.indicator.navigation_valid
            && self.distance > 0.
            && self.distance <= 2000.
            && c.steering_pressed
            && ((self.fork == 1 && c.steering_torque < 0.)
                || (self.fork == 2 && c.steering_torque > 0.))
        {
            self.veto = self.fork;
            self.dark_since = None;
            self.released = false;
            if lamp == self.veto {
                self.tail = lamp;
            }
        }
    }

    pub(crate) fn mask_lamp(&mut self, i: &Input, lamp: u8, stalk: u8, commanded: u8) -> bool {
        if !i.lateral_active {
            *self = Self::default();
            return false;
        }
        if i.indicator.navigation_valid {
            let nav = &i.navigation;
            let fork = match nav.x_turn_info {
                3 => 1,
                4 => 2,
                _ => 0,
            };
            if fork != self.fork || nav.x_dist_to_turn > self.distance + 100. {
                self.veto = 0;
                self.dark_since = None;
                self.cancelled_cue = false;
            }
            self.fork = fork;
            self.distance = nav.x_dist_to_turn;
            if matches!(
                nav.atc_type.as_str(),
                "fork left canceled" | "fork right canceled"
            ) {
                if !self.cancelled_cue {
                    self.oppose(i, lamp);
                    self.cancelled_cue = self.veto != 0;
                }
            } else {
                self.cancelled_cue = false;
            }
            self.update_handoff(i);
        }
        if !i.indicator.valid || !i.car.can_valid {
            self.dark_since = None;
        } else {
            if lamp != self.tail || stalk == self.tail {
                self.tail = 0;
            }
            if self.veto != 0 {
                let fresh = lamp == self.veto
                    && self.tail != lamp
                    && self.released
                    && commanded & lamp == 0;
                if stalk == self.veto || fresh && (!i.car.steering_pressed || !self.cancelled_cue) {
                    self.veto = 0;
                    self.tail = 0;
                } else if lamp == self.veto {
                    self.tail = self.veto;
                }
                if lamp != 0 || i.car.steering_pressed {
                    self.dark_since = None;
                } else {
                    let now = i.indicator.now;
                    self.released |= now - *self.dark_since.get_or_insert(now) >= 0.5;
                }
            }
        }
        lamp != 0 && (lamp == self.veto || lamp == self.tail)
    }
}

/// Observe native EV4 feedback. No command is sent from the replay candidate.
#[derive(Default)]
pub(crate) struct CitySignal {
    request: u64,
    side: u8,
    source: u8,
    turn_distance: f64,
    confirmed: bool,
    first_light: Option<f64>,
    last_light: f64,
    last_update: f64,
    last_speed: f64,
    travel: f64,
    blocked: u8,
}
impl CitySignal {
    pub(crate) fn clear(&mut self, cancelled: bool) {
        let blocked = if cancelled { self.side } else { 0 };
        *self = Self {
            blocked,
            ..Default::default()
        };
    }
    pub(crate) fn pending(&self) -> bool {
        self.request != 0
    }
    pub(crate) fn request_ns(&self) -> u64 {
        self.request
    }

    pub(crate) fn cue(&mut self, i: &Input, enabled: bool) -> u8 {
        let n = &i.navigation;
        let side = match (n.atc_type.as_str(), n.x_turn_info) {
            ("atc left", 1) => 1,
            ("atc right", 2) => 2,
            _ => 0,
        };
        if i.indicator.navigation_valid && self.blocked != side {
            self.blocked = 0;
        }
        if enabled
            && n.x_dist_to_turn.is_finite()
            && n.x_dist_to_turn > 0.
            && i.ev4
                .as_ref()
                .is_some_and(|r| r.stock && !r.guidance.external && !r.controlled)
        {
            side
        } else {
            0
        }
    }

    pub(crate) fn ready(&mut self, i: &Input, direction: u8, mask: u8) -> bool {
        let Some(r) = &i.ev4 else {
            return false;
        };
        let now = i.indicator.now;
        let d = i.navigation.x_dist_to_turn;
        let c = &i.car;
        let lamps = u8::from(c.left_blinker) | u8::from(c.right_blinker) << 1;
        if self.blocked == direction || !matches!(direction, 1 | 2) {
            return false;
        }
        if !self.pending() {
            if lamps != 0 || c.blinker_lamp != 0 {
                return false;
            }
            self.side = direction;
            self.source = r.turn_source;
            self.request = (now * 1e9) as u64;
            self.last_update = now;
            self.turn_distance = d;
            self.last_speed = c.v_ego;
            return false;
        }
        let dt = now - self.last_update;
        let confirmed =
            r.city_signal_valid && r.city_signal_sent == self.request && mask & direction != 0;
        if !(0. ..=0.2).contains(&dt)
            || now - self.request as f64 * 1e-9 >= 8.
            || self.side != direction
            || self.source != r.turn_source
            || d > self.turn_distance + 30.
            || lamps != 0 && lamps != direction
            || c.blinker_lamp != 0 && c.blinker_lamp != direction
            || self.confirmed && !confirmed
        {
            self.clear(true);
            return false;
        }
        self.confirmed = confirmed;
        self.turn_distance = d;
        self.last_update = now;
        if confirmed && c.blinker_lamp == direction {
            self.last_light = now;
            self.first_light.get_or_insert(now);
        }
        if self.first_light.is_some_and(|first| now > first) {
            if now - self.last_light >= 1. {
                self.clear(true);
                return false;
            }
            self.travel += 0.5 * (self.last_speed + c.v_ego) * dt;
        }
        self.last_speed = c.v_ego;
        self.first_light.is_some_and(|first| now - first >= 2.) && self.travel >= 30.
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn opposed_exit_requires_confirmation_for_a_close_left_handoff() {
        let mut i = Input::default();
        i.ev4 = Some(super::super::Road {
            stock: true,
            mainline: true,
            turn_source: 1,
            ..Default::default()
        });
        i.lateral_active = true;
        i.car.can_valid = true;
        i.car.steering_pressed = true;
        i.car.steering_torque = 1.;
        i.indicator.navigation_valid = true;
        i.indicator.valid = true;
        let mut state = ForkCancel::default();
        for (stamp, turn, cue, d, expected) in [
            (1., 4, "fork right canceled", 99., false),
            (1.1, 0, "none", 0., false),
            (1.5, 3, "fork left prepare", 490., true),
            (1.8, 3, "fork left", 100., true),
            (2., 3, "fork left", 201., false),
            (3., 4, "fork right canceled", 100., false),
            (3.51, 3, "fork left", 40., false),
        ] {
            i.navigation.atc_type = cue.into();
            i.navigation.x_turn_info = turn;
            i.navigation.x_dist_to_turn = d;
            i.indicator.now = stamp;
            state.mask_lamp(&i, 0, 0, 0);
            assert_eq!(state.confirm_left, expected, "{stamp}");
        }
    }
    #[test]
    fn city_receipt_requires_the_same_request_and_actual_lamp_time_and_travel() {
        let mut i = Input::default();
        i.ev4 = Some(super::super::Road {
            city_signal_valid: true,
            ..Default::default()
        });
        let mut signal = CitySignal::default();
        i.indicator.now = 1.;
        assert!(!signal.ready(&i, 2, 0));
        i.car.blinker_lamp = 2;
        i.car.v_ego = 10.;
        for n in 1..=40 {
            i.indicator.now = 1. + n as f64 * DT;
            assert!(!signal.ready(&i, 2, 2));
        }
        i.ev4.as_mut().unwrap().city_signal_sent = 1_000_000_000;
        for n in 41..=100 {
            i.indicator.now = 1. + n as f64 * DT;
            assert!(!signal.ready(&i, 2, 2));
        }
        i.indicator.now += 0.1;
        assert!(signal.ready(&i, 2, 2));
        i.ev4.as_mut().unwrap().city_signal_sent = 0;
        assert!(!signal.ready(&i, 2, 2));
        assert!(!signal.pending());
    }
    #[test]
    fn veto_masks_delayed_feedback_but_respects_the_next_lever_press() {
        let mut i = Input::default();
        i.indicator.valid = true;
        i.indicator.navigation_valid = true;
        i.navigation.x_turn_info = 4;
        i.navigation.x_dist_to_turn = 490.;
        let mut cancel = ForkCancel::default();
        assert!(!cancel.mask_lamp(&i, 0, 0, 0));
        i.car.steering_pressed = true;
        i.car.steering_torque = 5.;
        cancel.oppose(&i, 0);
        i.indicator.now += 1.;
        i.car.steering_pressed = false;
        assert!(cancel.mask_lamp(&i, 2, 0, 0));
        i.navigation.x_dist_to_turn = 850.;
        assert!(cancel.mask_lamp(&i, 2, 0, 0));
        assert!(!cancel.mask_lamp(&i, 2, 2, 0));
    }

    #[test]
    fn a_turn_is_not_rearmed_on_the_same_cue_after_unwind() {
        let mut i = Input::default();
        i.ev4 = Some(super::super::Road::default());
        i.navigation.x_dist_to_turn = 20.;
        i.car.steering_angle_deg = 50.;
        let mut signal = TurnSignal::default();
        assert_eq!(signal.update(&i, "turn left", 0, false, true).0, 1);
        i.car.steering_angle_deg = 15.;
        assert_eq!(signal.update(&i, "turn left", 0, false, true), (0, 1));
        assert_eq!(signal.update(&i, "turn left", 0, false, true), (0, 1));
        i.navigation.x_dist_to_turn = 60.;
        assert_eq!(signal.update(&i, "turn left", 0, false, true).0, 1);
        i.car.blinker_lever = 1;
        assert_eq!(signal.update(&i, "turn left", 0, false, true).0, 0);
    }
}
