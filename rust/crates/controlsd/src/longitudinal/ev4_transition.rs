//! EV4 speed feedback during an acceleration ramp. Mirrors longcontrol.py.
//! Only the PID speed error changes. The feedforward, jerk and limits stay intact.
use crate::inputs::Inputs;

const CLEAR_FRAMES: u8 = 25; // 250 ms at DT_CTRL

pub(super) struct Response {
    clear: u8,
    cap: f64,
    lead: Option<i32>,
    lane_hold: u8,
}

impl Default for Response {
    fn default() -> Self {
        Self {
            clear: 0,
            cap: f64::INFINITY,
            lead: None,
            lane_hold: 0,
        }
    }
}

pub(super) fn curve_kph(s: &Inputs) -> f64 {
    if s.carrot_fresh
        && matches!(
            s.carrot.desired_source.as_str(),
            "route" | "vturn" | "hda_curve" | "hda_ramp"
        )
    {
        s.carrot.desired
    } else {
        f64::INFINITY
    }
}

impl Response {
    pub(super) fn reset(&mut self) {
        self.clear = 0;
    }

    pub(super) fn update(&mut self, s: &Inputs, active: bool, available: bool) -> bool {
        let cs = &s.car;
        // The propulsion cap requires a checked model. Feedback must also
        // stay blocked after a lane-change phase seen during a model gap.
        let holding = active && (s.model.lane_change || self.lane_hold > 0);
        self.lane_hold = if !active {
            0
        } else if s.model.lane_change {
            super::LANE_HOLD_FRAMES
        } else {
            self.lane_hold.saturating_sub(1)
        };
        if !active
            || !available
            || !s.transition.current
            || !(0.0..=0.1).contains(&s.plan_age)
            || self.lane_hold > 0
            || (holding && curve_kph(s).is_finite())
            || s.selfdrive.soft_disabling
            || (!s.monitoring_disabled && s.distracted)
        {
            self.reset();
            return false;
        }

        let cap = s.longitudinal.cruise_target.min(curve_kph(s));
        let lead = s.radar.lead.status.then_some(s.transition.track_id);
        let clear = cap >= self.cap
            && lead == self.lead
            && !(cs.brake || cs.gas || cs.paddle_pause || cs.standstill || s.longitudinal.stop);
        self.clear = if clear {
            (self.clear + 1).min(CLEAR_FRAMES)
        } else {
            0
        };
        self.cap = cap;
        self.lead = lead;
        true
    }

    pub(super) fn error(&self, s: &Inputs, error: f64) -> f64 {
        let cs = &s.car;
        let p = &s.longitudinal;
        let t = &s.transition;
        let target = p.acceleration;
        let jerk = p.jerk;
        if !(s.radar_current
            && [error, target, jerk, cs.speed, cs.accel]
                .into_iter()
                .all(f64::is_finite)
            && cs.speed >= 5.
            && target * error < 0.
            && target * jerk > 0.
            && target * (target - cs.accel) > 0.
            && cs.can_valid
            && cs.drive
            && !(cs.standstill
                || cs.cruise_standstill
                || cs.brake_hold
                || cs.parking_brake
                || cs.paddle_pause
                || cs.gas
                || cs.brake
                || cs.carrot_cruise
                || p.stop
                || p.fcw
                || t.smooth_stop
                || p.coast_target > 0.))
        {
            return error;
        }
        let delta = 0.12_f64
            .min(0.15 * jerk.abs())
            .min(0.75 * error.abs())
            .min(target.abs())
            .min((target - cs.accel).abs());
        if target < 0. {
            return error - delta;
        }
        let lead = &s.radar.lead;
        if !(self.clear >= CLEAR_FRAMES
            && target + error > 0.
            && t.allow_throttle
            && p.cruise_source
            && matches!(p.x_state, 0..=2)
            && matches!(p.traffic_state, 0 | 2)
            && t.signal_action == 0
            && 0. < p.cruise_target
            && p.cruise_target <= cs.cruise
            && cs.cruise < 250.
            && curve_kph(s) >= p.cruise_target
            && 0.5 < cs.cluster_ratio
            && cs.cluster_ratio <= 1.05
            && p.cruise_target * (1. / 3.6) * cs.cluster_ratio.min(1.) > cs.speed + 1.
            && !t.closing_merge
            && !s.radar.cut_in
            && !s.radar.lead_two
            && p.has_lead == lead.status)
        {
            return error;
        }
        if lead.status
            && !(lead.radar
                && t.track_id >= 0
                && lead.distance.is_finite()
                && lead.distance >= 12_f64.max(1.5 * cs.speed).max(p.desired_distance)
                && (1.0..=30.0).contains(&lead.relative_speed)
                && (cs.speed + 0.5..80.).contains(&t.lead_speed)
                && (0.0..=4.0).contains(&t.lead_accel))
        {
            return error;
        }
        error + delta.min(target + error)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Same Float32 inputs as controls/tests/test_ev4_transition.py.
    fn drive() -> Inputs {
        let mut s = Inputs::default();
        s.car.speed = 20.;
        s.car.can_valid = true;
        s.car.drive = true;
        s.car.cruise = 90.;
        s.car.cluster_ratio = 0.96f32.into();
        s.longitudinal.speed = 19.8f32.into();
        s.longitudinal.acceleration = 0.5;
        s.longitudinal.jerk = 1.;
        s.longitudinal.cruise_source = true;
        s.longitudinal.cruise_target = 90.;
        s.radar_current = true;
        s.model_checks = true;
        s.transition.current = true;
        s.transition.allow_throttle = true;
        s
    }

    #[test]
    #[cfg(feature = "native")]
    fn pid_replays_ramp_and_reversal_without_changing_the_feedforward_or_jerk() {
        use super::super::Longitudinal;
        use crate::config::Config;
        use openpilot_cereal::car_capnp::car_params;
        let mut message = capnp::message::Builder::new_default();
        let mut cp = message.init_root::<car_params::Builder<'_>>();
        cp.set_brand("hyundai");
        cp.set_car_fingerprint("KIA_EV4");
        cp.set_openpilot_longitudinal_control(true);
        let mut config =
            Config::decode(&capnp::serialize::write_message_to_words(&message)).unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let mut params = openpilot_params::Params::open(tmp.path(), "d").unwrap();
        params.put("StoppingAccel", b"-50").unwrap();
        let mut control = Longitudinal::new(&config, &mut params).unwrap();
        let mut step = |s: &Inputs, cfg: &Config, expected: f64| {
            let [accel, target, jerk] = control
                .update(cfg, &mut params, true, s, [-3.5, 2.])
                .unwrap();
            assert!((accel - expected).abs() < 1e-5, "{accel} != {expected}");
            assert_eq!(target, s.longitudinal.acceleration);
            assert_eq!(jerk, s.longitudinal.jerk);
        };
        let mut s = drive();
        for _ in 0..25 {
            step(&s, &config, 0.30);
        }
        for _ in 0..6 {
            step(&s, &config, 0.42);
        }
        s.longitudinal.jerk = 0.2f32.into();
        step(&s, &config, 0.33);
        s.car.accel = 0.49f32.into();
        step(&s, &config, 0.31);
        s.longitudinal.speed = 20.2f32.into();
        s.longitudinal.acceleration = -0.5;
        s.longitudinal.jerk = -1.;
        s.transition.allow_throttle = false;
        step(&s, &config, -0.42);
        s.longitudinal.speed = 19.8f32.into();
        step(&s, &config, -0.70);
        s.longitudinal.speed = 20.;
        step(&s, &config, -0.5);
        s.longitudinal.speed = 20.2f32.into();
        s.transition.current = false;
        step(&s, &config, -0.30);
        s.transition.current = true;
        config.openpilot_long = false;
        step(&s, &config, -0.30);
        config.openpilot_long = true;
        config.fingerprint = "KIA_EV6".into();
        step(&s, &config, -0.30);
    }

    fn ready(s: &Inputs) -> Response {
        let mut response = Response::default();
        for _ in 0..40 {
            response.update(s, true, true);
        }
        response
    }

    #[test]
    fn no_extra_throttle_on_restricted_plan_or_vehicle_interlock() {
        let blocked: &[fn(&mut Inputs)] = &[
            |s| s.transition.allow_throttle = false,
            |s| s.longitudinal.x_state = 3,
            |s| s.longitudinal.traffic_state = 1,
            |s| s.transition.signal_action = 1,
            |s| s.longitudinal.fcw = true,
            |s| s.longitudinal.jerk = -1.,
            |s| s.transition.smooth_stop = true,
            |s| s.longitudinal.coast_target = 10.,
            |s| s.longitudinal.cruise_source = false,
            |s| s.longitudinal.has_lead = true,
            |s| s.longitudinal.cruise_target = 78.,
            |s| s.longitudinal.acceleration = 0.15,
            |s| s.car.cluster_ratio = 0.,
            |s| s.car.drive = false,
            |s| s.car.can_valid = false,
            |s| s.car.standstill = true,
            |s| s.car.cruise_standstill = true,
            |s| s.car.parking_brake = true,
            |s| s.car.brake_hold = true,
            |s| s.car.gas = true,
            |s| s.car.brake = true,
            |s| s.car.paddle_pause = true,
            |s| s.car.accel = 0.6,
            |s| s.car.accel = f64::NAN,
            |s| s.car.carrot_cruise = true,
            |s| s.longitudinal.stop = true,
        ];
        for (index, block) in blocked.iter().enumerate() {
            let mut s = drive();
            block(&mut s);
            assert_eq!(ready(&s).error(&s, -0.2), -0.2, "case {index}");
        }
    }

    fn opening_lead() -> Inputs {
        let mut s = drive();
        s.longitudinal.has_lead = true;
        s.radar.lead.status = true;
        s.radar.lead.radar = true;
        s.radar.lead.distance = 45.;
        s.radar.lead.relative_speed = 2.;
        s.transition.track_id = 32;
        s.transition.lead_speed = 22.;
        s.transition.lead_accel = 0.4;
        s
    }

    #[test]
    fn require_clear_opening_lead_and_stable_track() {
        let mut s = opening_lead();
        let mut response = ready(&s);
        assert!((response.error(&s, -0.2) + 0.08).abs() < 1e-9);
        let blocked: &[fn(&mut Inputs)] = &[
            |s| s.radar.lead.radar = false,
            |s| s.radar.lead.distance = 12.5,
            |s| s.longitudinal.desired_distance = 46.,
            |s| s.radar.lead.relative_speed = -1.5,
            |s| s.transition.lead_speed = 19.,
            |s| s.transition.lead_accel = -0.4,
            |s| s.transition.track_id = -1,
            |s| s.radar.lead_two = true,
            |s| s.radar_current = false,
            |s| s.transition.closing_merge = true,
            |s| s.radar.cut_in = true,
        ];
        for (index, block) in blocked.iter().enumerate() {
            let mut candidate = opening_lead();
            block(&mut candidate);
            assert_eq!(
                ready(&candidate).error(&candidate, -0.2),
                -0.2,
                "case {index}"
            );
        }
        s.transition.track_id += 1;
        response.update(&s, true, true);
        assert_eq!(response.error(&s, -0.2), -0.2);
        response = ready(&s);
        s.radar.lead.status = false;
        s.longitudinal.has_lead = false;
        response.update(&s, true, true);
        assert_eq!(response.error(&s, -0.2), -0.2);
    }

    #[test]
    fn stale_lane_change_phase_cannot_shortcut_the_hold() {
        let mut s = drive();
        let mut response = ready(&s);
        s.transition.current = false;
        s.model_checks = false;
        s.model.lane_change = true;
        assert!(!response.update(&s, true, true));
        let s = drive();
        for _ in 0..149 {
            assert!(!response.update(&s, true, true));
        }
        assert!(response.update(&s, true, true));
        assert_eq!(response.error(&s, -0.2), -0.2);
    }

    #[test]
    fn require_another_quarter_second_after_gaps_force_decel_or_falling_cap() {
        let blocked: &[fn(&mut Inputs)] = &[
            |s| s.transition.current = false,
            |s| s.plan_age = 0.11,
            |s| s.plan_age = -0.01,
            |s| s.selfdrive.soft_disabling = true,
            |s| s.distracted = true,
            |s| {
                s.carrot_fresh = true;
                s.carrot.desired_source = "route".into();
                s.carrot.desired = 80.;
            },
        ];
        for block in blocked {
            let s = drive();
            let mut response = ready(&s);
            let mut gap = drive();
            block(&mut gap);
            response.update(&gap, true, true);
            for _ in 0..24 {
                assert!(response.update(&s, true, true));
                assert_eq!(response.error(&s, -0.2), -0.2);
            }
            assert!(response.update(&s, true, true));
            assert!(response.error(&s, -0.2) > -0.2);
        }
    }
}
