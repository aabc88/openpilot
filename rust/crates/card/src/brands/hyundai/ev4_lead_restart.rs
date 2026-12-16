//! EV4 camera SCC response to an already authorized lead restart.
//!
//! Direct port of `opendbc/car/hyundai/ev4_lead_restart.py`.
use super::{
    canfd_signals::Ev4StopMotion,
    stopping::{DT, SCC_STOP_JERK_UPPER, STOP_SPEED},
    Error,
};
use openpilot_cereal::{
    car_capnp::{
        car_control::{self, actuators::LongControlState},
        car_state::{self, GearShifter},
    },
    log_capnp::{
        event,
        longitudinal_plan::{self, LongitudinalPlanSource},
        radar_state,
    },
};
use openpilot_messaging::state::State as Subscribers;

pub const MAX_RADAR_GAP_NS: u64 = 150_000_000;
pub const RESTART_WINDOW_NS: u64 = 150_000_000;
pub const CONFIRM_WINDOW_NS: u64 = 200_000_000;
pub const HELD_WINDOW_NS: u64 = 300_000_000;
pub const INITIAL_ACCEL: f64 = 0.20;
pub const HELD_ACCEL: f64 = 0.40;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DeparturePlan {
    pub should_stop: bool,
    pub fcw: bool,
    pub allow_throttle: bool,
    pub smooth_lead_stop: bool,
    pub has_lead: bool,
    pub x_state: i32,
    pub traffic_state: i32,
    pub signal_assist_action: u8,
    pub source_allowed: bool,
    pub my_driving_mode: i32,
    pub fast_lead_mask: u8,
    pub fast_lead_track_id: i32,
    pub a_target: f64,
}

impl DeparturePlan {
    pub fn from_reader(plan: longitudinal_plan::Reader<'_>) -> Self {
        let source_allowed = matches!(
            plan.get_longitudinal_plan_source(),
            Ok(LongitudinalPlanSource::Lead0 | LongitudinalPlanSource::Cruise)
        );
        Self {
            should_stop: plan.get_should_stop(),
            fcw: plan.get_fcw(),
            allow_throttle: plan.get_allow_throttle(),
            smooth_lead_stop: plan.get_smooth_lead_stop(),
            has_lead: plan.get_has_lead(),
            x_state: plan.get_x_state(),
            traffic_state: plan.get_traffic_state(),
            signal_assist_action: plan.get_signal_assist_action(),
            source_allowed,
            my_driving_mode: plan.get_my_driving_mode(),
            fast_lead_mask: plan.get_fast_lead_mask(),
            fast_lead_track_id: plan.get_fast_lead_track_id(),
            a_target: f64::from(plan.get_a_target()),
        }
    }
}

/// Extract a fresh, non-experimental enabled `longitudinalPlan` snapshot for
/// `Ev4LeadRestart` (port of `ev4_lead_restart.restart_plan`).
pub fn restart_plan(subscribers: &Subscribers, now_s: f64) -> Option<DeparturePlan> {
    for name in [
        "longitudinalPlan",
        "carControl",
        "radarState",
        "selfdriveState",
    ] {
        let topic = subscribers.topic(name).ok()?;
        if !topic.valid || !topic.alive || !(0.0..=0.15).contains(&(now_s - topic.receive_time)) {
            return None;
        }
    }
    let event::Which::SelfdriveState(sd) = subscribers
        .topic("selfdriveState")
        .ok()?
        .event()
        .ok()?
        .which()
        .ok()?
    else {
        return None;
    };
    let sd = sd.ok()?;
    if sd.get_experimental_mode() || !sd.get_enabled() {
        return None;
    }
    let event::Which::LongitudinalPlan(plan) = subscribers
        .topic("longitudinalPlan")
        .ok()?
        .event()
        .ok()?
        .which()
        .ok()?
    else {
        return None;
    };
    Some(DeparturePlan::from_reader(plan.ok()?))
}

pub struct RestartInput<'a> {
    pub cs: car_state::Reader<'a>,
    pub cc: car_control::Reader<'a>,
    pub radar: Option<radar_state::Reader<'a>>,
    pub plan: Option<DeparturePlan>,
    pub motion: Option<Ev4StopMotion>,
    pub soft_hold: i16,
    pub paddle: u8,
    pub paddle_hold: u8,
    pub has_scc_control: bool,
    pub scc_hold: bool,
    pub now_ns: u64,
    pub previous: f64,
    pub upper: f64,
}

#[derive(Clone, Copy)]
struct LeadSample {
    track_id: i32,
    d_rel: f64,
    v_rel: f64,
    v_lead: f64,
}

#[derive(Debug, Clone)]
pub struct Ev4LeadRestart {
    track: i32,
    stamp: u64,
    quiet_since: u64,
    anchor: Option<f64>,
    distance: Option<f64>,
    opening_since: u64,
    start: u64,
    start_distance: Option<f64>,
    last_request: f64,
    confirmed: bool,
}

impl Default for Ev4LeadRestart {
    fn default() -> Self {
        Self {
            track: -1,
            stamp: 0,
            quiet_since: 0,
            anchor: None,
            distance: None,
            opening_since: 0,
            start: 0,
            start_distance: None,
            last_request: 0.,
            confirmed: false,
        }
    }
}

impl Ev4LeadRestart {
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    fn observe(&mut self, lead: LeadSample, stamp: u64) {
        // carStateMonoTime changes with the full radar selection. Reusing the
        // same input on multiple SCC frames cannot establish motion.
        if self.track != lead.track_id || stamp < self.stamp || stamp - self.stamp > MAX_RADAR_GAP_NS
        {
            self.reset();
        }
        if stamp == self.stamp {
            return;
        }
        // A range jump may be a reassigned ID. Require a new stationary history.
        if let Some(distance) = self.distance {
            let dt = (stamp - self.stamp) as f64 * 1e-9;
            if (lead.d_rel - distance).abs() > 0.35 + lead.v_rel.abs() * dt {
                self.reset();
            }
        }
        self.track = lead.track_id;
        self.stamp = stamp;
        self.distance = Some(lead.d_rel);
        if lead.v_rel.abs() <= 0.15 && lead.v_lead.abs() <= 0.15 {
            if self.quiet_since == 0 {
                self.quiet_since = stamp;
            }
            if stamp >= self.quiet_since && stamp - self.quiet_since >= 200_000_000 {
                self.anchor = Some(lead.d_rel);
            }
        } else {
            self.quiet_since = 0;
        }
        if self.anchor.is_some_and(|anchor| {
            (3.5..=12.).contains(&lead.d_rel)
                && lead.d_rel >= anchor + 0.15
                && lead.v_rel.min(lead.v_lead) >= 0.30
        }) {
            if self.opening_since == 0 {
                self.opening_since = stamp;
            }
        } else {
            self.opening_since = 0;
        }
    }

    pub fn upper_limit(&mut self, input: RestartInput<'_>) -> Result<f64, Error> {
        let RestartInput {
            cs,
            cc,
            radar,
            plan,
            motion,
            soft_hold,
            paddle,
            paddle_hold,
            has_scc_control,
            scc_hold,
            now_ns,
            previous,
            upper,
        } = input;
        let wheels = cs.get_wheel_speeds()?;
        let speeds_stopped = [
            cs.get_v_ego(),
            cs.get_v_ego_raw(),
            wheels.get_fl(),
            wheels.get_fr(),
            wheels.get_rl(),
            wheels.get_rr(),
        ]
        .into_iter()
        .all(|v| f64::from(v).abs() <= STOP_SPEED);

        let (Some(plan), Some(radar)) = (plan, radar) else {
            self.reset();
            return Ok(upper);
        };
        let radar_stamp = radar.get_car_state_mono_time();
        if !cc.get_enabled()
            || !cc.get_long_active()
            || cc.get_cruise_control()?.get_override()
            || !cs.get_can_valid()
            || !cs.get_cruise_state()?.get_available()
            || cs.get_cruise_cancel_state()
            || cs.get_gear_shifter()? != GearShifter::Drive
            || !cs.get_standstill()
            || cs.get_brake_pressed()
            || cs.get_gas_pressed()
            || cs.get_brake_hold_active()
            || cs.get_parking_brake()
            || soft_hold != 0
            || paddle != 0
            || paddle_hold != 0
            || !has_scc_control
            || !scc_hold
            || motion.is_none_or(|m| !m.stationary)
            || !speeds_stopped
            || radar.get_lead_two()?.get_status()
            || radar.get_closing_merge()
            || radar.get_lead_cut_in_risk()?.get_status()
            || radar_stamp == 0
            || now_ns < radar_stamp
            || now_ns - radar_stamp > MAX_RADAR_GAP_NS
        {
            self.reset();
            return Ok(upper);
        }

        let lead = radar.get_lead_one()?;
        let d_rel = f64::from(lead.get_d_rel());
        let d_path = f64::from(lead.get_d_path());
        let v_rel = f64::from(lead.get_v_rel());
        let v_lead = f64::from(lead.get_v_lead());
        let a_lead_k = f64::from(lead.get_a_lead_k());
        let cut_out_time = f64::from(lead.get_cut_out_time());
        let track_id = lead.get_radar_track_id();
        if !lead.get_status()
            || !lead.get_radar()
            || track_id < 0
            || lead.get_fcw()
            || cut_out_time != 0.
            || d_rel <= 0.
            || ![d_rel, d_path, v_rel, v_lead, a_lead_k]
                .into_iter()
                .all(f64::is_finite)
            || d_path.abs() > 1.2
            || v_rel.min(v_lead) < -0.15
        {
            self.reset();
            return Ok(upper);
        }

        let actuators = cc.get_actuators()?;
        let long_state = actuators.get_long_control_state()?;
        if self.start != 0 && long_state == LongControlState::Stopping {
            self.reset();
        }
        let last_distance = self.distance;
        self.observe(
            LeadSample {
                track_id,
                d_rel,
                v_rel,
                v_lead,
            },
            radar_stamp,
        );
        if long_state == LongControlState::Stopping {
            return Ok(upper);
        }

        // Require the same opening track at both planning and sending time.
        // No new acceleration, StopReq release or re-arming in a moving episode.
        let act_accel = f64::from(actuators.get_accel());
        let act_jerk = f64::from(actuators.get_jerk());
        let Some(anchor) = self.anchor else {
            self.reset();
            return Ok(upper);
        };
        if long_state != LongControlState::Pid
            || actuators.get_smooth_lead_stop()
            || d_rel > 12.
            || d_rel < anchor
            || v_lead.min(v_rel) < 0.5
            || a_lead_k < 0.3
            || plan.should_stop
            || plan.fcw
            || !plan.allow_throttle
            || plan.smooth_lead_stop
            || !plan.has_lead
            || plan.x_state != 0
            || !matches!(plan.traffic_state, 0 | 2)
            || !matches!(plan.signal_assist_action, 0 | 3)
            || !plan.source_allowed
            || !matches!(plan.my_driving_mode, 2 | 3 | 4)
            || (plan.fast_lead_mask & 1) == 0
            || plan.fast_lead_track_id != self.track
            || ![plan.a_target, act_accel, act_jerk]
                .into_iter()
                .all(f64::is_finite)
            || plan.a_target < 0.10
            || act_accel < 0.10
            || act_accel <= previous
            || act_jerk < 0.
            || act_accel < self.last_request
            || !(0. ..HELD_ACCEL).contains(&previous)
            || !(upper > 0. && upper <= SCC_STOP_JERK_UPPER)
            || (self.start != 0 && (now_ns < self.start || now_ns - self.start >= HELD_WINDOW_NS))
        {
            self.reset();
            return Ok(upper);
        }

        // Range can trail velocity by a few radar samples. Keep the stationary
        // history briefly across PID entry, with the ordinary limit until both
        // agree. Never restart this window or retry after losing confirmation.
        if self.start == 0 {
            self.start = now_ns;
            self.start_distance = Some(d_rel);
        }
        self.last_request = act_accel;
        let elapsed = now_ns - self.start;
        let opening = self.opening_since != 0
            && radar_stamp >= self.opening_since
            && radar_stamp - self.opening_since >= 80_000_000
            && d_rel >= 3.5_f64.max(anchor + 0.20);
        if !self.confirmed
            && (elapsed >= CONFIRM_WINDOW_NS
                || previous >= INITIAL_ACCEL
                || (elapsed > 0 && last_distance.is_some_and(|last| d_rel < last)))
        {
            self.reset();
            return Ok(upper);
        }
        if !opening {
            if self.confirmed || last_distance.is_some_and(|last| d_rel < last) {
                self.reset();
            }
            return Ok(upper);
        }
        self.confirmed = true;

        // A slow hold release can outlast the initial ramp. Only follow a rising
        // request further if there is fresh, additional separation during PID.
        let pulling_away = self.start_distance.is_some_and(|sd| d_rel >= sd + 0.05)
            && last_distance.is_some_and(|last| d_rel >= last)
            && v_lead.min(v_rel) >= 0.8
            && a_lead_k >= 0.5
            && plan.a_target >= 0.20
            && act_jerk > 0.;
        let limit = if pulling_away {
            HELD_ACCEL
        } else {
            INITIAL_ACCEL
        };
        if previous >= limit || (!pulling_away && elapsed >= RESTART_WINDOW_NS) {
            self.reset();
            return Ok(upper);
        }
        // Keep the existing stop-phase upper limit briefly. The ordinary SCC
        // limiter still targets the original accel and retains its braking rate.
        Ok(upper.max(SCC_STOP_JERK_UPPER.min((limit - previous) / DT)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use capnp::{message::Builder, serialize};

    struct Fixture {
        gate: Ev4LeadRestart,
        plan: DeparturePlan,
        d_rel: f32,
        v_rel: f32,
        v_lead: f32,
        a_lead_k: f32,
        track_id: i32,
        long_state: LongControlState,
        accel: f32,
        jerk: f32,
        scc_hold: bool,
        brake_pressed: bool,
        lead_two: bool,
        closing_merge: bool,
        cut_in: bool,
    }

    impl Fixture {
        fn new() -> Self {
            Self {
                gate: Ev4LeadRestart::default(),
                plan: DeparturePlan {
                    should_stop: false,
                    fcw: false,
                    allow_throttle: true,
                    smooth_lead_stop: false,
                    has_lead: true,
                    x_state: 0,
                    traffic_state: 0,
                    signal_assist_action: 0,
                    source_allowed: true,
                    my_driving_mode: 3,
                    fast_lead_mask: 1,
                    fast_lead_track_id: 39,
                    a_target: 0.25,
                },
                d_rel: 4.0,
                v_rel: 0.0,
                v_lead: 0.0,
                a_lead_k: 0.0,
                track_id: 39,
                long_state: LongControlState::Stopping,
                accel: 0.25,
                jerk: 0.4,
                scc_hold: true,
                brake_pressed: false,
                lead_two: false,
                closing_merge: false,
                cut_in: false,
            }
        }

        fn step(&mut self, ms: u64, previous: f64, upper: f64, sample_ms: Option<u64>) -> f64 {
            let now = 1_000_000_000 + ms * 1_000_000;
            let sample = 1_000_000_000 + sample_ms.unwrap_or(ms) * 1_000_000;
            let mut cs_msg = Builder::new_default();
            {
                let mut cs = cs_msg.init_root::<car_state::Builder<'_>>();
                cs.set_standstill(true);
                cs.set_gear_shifter(GearShifter::Drive);
                cs.set_can_valid(true);
                cs.set_brake_pressed(self.brake_pressed);
                cs.reborrow().init_cruise_state().set_available(true);
                cs.init_wheel_speeds();
            }
            let mut cc_msg = Builder::new_default();
            {
                let mut cc = cc_msg.init_root::<car_control::Builder<'_>>();
                cc.set_enabled(true);
                cc.set_long_active(true);
                let mut act = cc.reborrow().init_actuators();
                act.set_long_control_state(self.long_state);
                act.set_accel(self.accel);
                act.set_jerk(self.jerk);
            }
            let mut radar_msg = Builder::new_default();
            {
                let mut radar = radar_msg.init_root::<radar_state::Builder<'_>>();
                radar.set_car_state_mono_time(sample);
                radar.set_closing_merge(self.closing_merge);
                radar.reborrow().init_lead_two().set_status(self.lead_two);
                radar
                    .reborrow()
                    .init_lead_cut_in_risk()
                    .set_status(self.cut_in);
                let mut lead = radar.init_lead_one();
                lead.set_status(true);
                lead.set_radar(true);
                lead.set_radar_track_id(self.track_id);
                lead.set_d_rel(self.d_rel);
                lead.set_v_rel(self.v_rel);
                lead.set_v_lead(self.v_lead);
                lead.set_a_lead_k(self.a_lead_k);
            }
            self.gate
                .upper_limit(RestartInput {
                    cs: cs_msg.get_root_as_reader().unwrap(),
                    cc: cc_msg.get_root_as_reader().unwrap(),
                    radar: Some(radar_msg.get_root_as_reader().unwrap()),
                    plan: Some(self.plan),
                    motion: Some(Ev4StopMotion {
                        wheel_stamp: now,
                        reversing: false,
                        stationary: true,
                        forward: false,
                    }),
                    soft_hold: 0,
                    paddle: 0,
                    paddle_hold: 0,
                    has_scc_control: true,
                    scc_hold: self.scc_hold,
                    now_ns: now,
                    previous,
                    upper,
                })
                .unwrap()
        }

        fn follow(&mut self) {
            for ms in (0..=250).step_by(50) {
                assert_eq!(self.step(ms, 0., 1., None), 1.);
            }
            self.d_rel = 4.25;
            self.v_rel = 0.7;
            self.v_lead = 0.7;
            self.a_lead_k = 0.6;
            for ms in [300, 350, 400] {
                assert_eq!(self.step(ms, 0., 1., None), 1.);
            }
            self.long_state = LongControlState::Pid;
        }
    }

    #[test]
    fn restart_shortens_rise_to_initial_accel_and_returns_to_normal() {
        let mut r = Fixture::new();
        r.follow();
        let mut prev = 0.0;
        for (i, expected_upper) in [2.0, 2.0, 2.0, 2.0, 2.0, 1.0, 1.0].into_iter().enumerate() {
            let upper = r.step(420 + (i as u64) * 20, prev, 1.0, None);
            assert!((upper - expected_upper).abs() < 1e-6, "step {i}: {upper}");
            prev = (prev + upper * DT).min(f64::from(r.accel));
        }
    }

    #[test]
    fn delayed_range_confirmation_extends_to_held_accel_while_pulling_away() {
        let mut r = Fixture::new();
        r.d_rel = 3.44;
        for ms in (0..=250).step_by(50) {
            r.step(ms, 0., 1., None);
        }
        r.long_state = LongControlState::Pid;
        r.a_lead_k = 1.1;
        for (ms, gap, speed, prev) in [
            (300, 3.56_f32, 0.78_f32, 0.0),
            (360, 3.61, 0.86, 0.06),
            (400, 3.71, 0.93, 0.10),
        ] {
            r.d_rel = gap;
            r.v_lead = speed;
            r.v_rel = speed;
            assert_eq!(r.step(ms, prev, 1., None), 1.);
        }
        r.d_rel = 3.80;
        r.v_lead = 1.02;
        r.v_rel = 1.02;
        r.accel = 0.30;
        assert_eq!(r.step(440, 0.14, 1., Some(400)), 1.);
        // At 460 ms with fresh radar sample, opening is confirmed and pulling_away extends to HELD_ACCEL.
        assert_eq!(r.step(460, 0.16, 1., None), 2.0);
        r.d_rel = 3.84;
        assert_eq!(r.step(480, 0.20, 1., None), 2.0);
        // Dropping the request cancels without re-arming.
        r.accel = 0.27;
        assert_eq!(r.step(500, 0.24, 1., None), 1.0);
        r.accel = 0.36;
        assert_eq!(r.step(520, 0.26, 1., None), 1.0);
    }

    #[test]
    fn interruption_revokes_without_resuming() {
        let mut r = Fixture::new();
        r.follow();
        assert_eq!(r.step(420, 0., 1., None), 2.0);
        r.brake_pressed = true;
        assert_eq!(r.step(440, 0.04, 1., None), 1.0);
        r.brake_pressed = false;
        assert_eq!(r.step(460, 0.06, 1., None), 1.0);
    }

    #[test]
    fn restart_plan_requires_fresh_non_experimental_enabled_inputs() {
        let mut subs = Subscribers::new(
            &[
                "longitudinalPlan",
                "carControl",
                "radarState",
                "selfdriveState",
            ],
            Default::default(),
        )
        .unwrap();
        let make_messages = |enabled: bool, experimental: bool| {
            let mut lp = Builder::new_default();
            {
                let mut ev = lp.init_root::<event::Builder<'_>>();
                ev.set_valid(true);
                let mut plan = ev.init_longitudinal_plan();
                plan.set_has_lead(true);
                plan.set_allow_throttle(true);
                plan.set_a_target(0.25);
                plan.set_fast_lead_mask(1);
                plan.set_fast_lead_track_id(7);
                plan.set_longitudinal_plan_source(LongitudinalPlanSource::Lead0);
                plan.set_my_driving_mode(3);
            }
            let mut cc = Builder::new_default();
            {
                let mut ev = cc.init_root::<event::Builder<'_>>();
                ev.set_valid(true);
                ev.init_car_control().set_long_active(true);
            }
            let mut rs = Builder::new_default();
            {
                let mut ev = rs.init_root::<event::Builder<'_>>();
                ev.set_valid(true);
                ev.init_radar_state();
            }
            let mut sd = Builder::new_default();
            {
                let mut ev = sd.init_root::<event::Builder<'_>>();
                ev.set_valid(true);
                let mut s = ev.init_selfdrive_state();
                s.set_enabled(enabled);
                s.set_experimental_mode(experimental);
            }
            vec![
                serialize::write_message_to_words(&lp),
                serialize::write_message_to_words(&cc),
                serialize::write_message_to_words(&rs),
                serialize::write_message_to_words(&sd),
            ]
        };

        let messages = make_messages(true, false);
        subs.update(9.95, &messages).unwrap();
        let plan = restart_plan(&subs, 10.0).expect("fresh valid plan");
        assert!(plan.has_lead && plan.source_allowed && plan.fast_lead_track_id == 7);
        assert!(restart_plan(&subs, 10.16).is_none());
        assert!(restart_plan(&subs, 9.94).is_none());

        let exp = make_messages(true, true);
        subs.update(10.0, &exp).unwrap();
        assert!(restart_plan(&subs, 10.05).is_none());

        let disabled = make_messages(false, false);
        subs.update(10.05, &disabled).unwrap();
        assert!(restart_plan(&subs, 10.06).is_none());
    }
}
