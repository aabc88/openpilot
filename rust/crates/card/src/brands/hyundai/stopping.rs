//! Pinned Hyundai CAN-FD zero-aReq stopping sequence, without release/retry.
//!
//! Normally zero aReq at StopReq. EV4 final taper can carry braking across
//! entry, reinforce confirmed two-wheel reverse motion, and unwind only the
//! residual EV4 handoff braking at `SCC_STOP_JERK_UPPER` on departure.
use super::canfd_signals::{Ev4StopMotion, EV4_STOP_MAX_AGE_NS};
use serde::{Deserialize, Serialize};
use std::borrow::Cow;

pub const DT: f64 = 0.02;
pub const ENTRY_SPEED: f64 = 0.1;
pub const STOP_SPEED: f64 = 0.05;
pub const MOVING_SPEED: f64 = 0.10;
pub const STOP_CONFIRM_TIME: f64 = 0.2;
pub const APPROACH_ACCEL: f64 = -0.5;
pub const STOP_LOWER_BAND: f64 = 0.20;
pub const FINAL_TAPER_SPEED: f64 = 0.8;
pub const FINAL_TAPER_ACCEL: f64 = -0.15;
pub const FINAL_TAPER_MAX_RATE: f64 = 1.0;
pub const FINAL_TAPER_MAX_TIME: f64 = 3.0;
pub const FINAL_TAPER_TRACKING_TAU: f64 = 0.5;
pub const FINAL_TAPER_TRACKING_MIN: f64 = 0.3;
pub const FINAL_TAPER_TRACKING_MAX: f64 = 1.2;
pub const FINAL_TAPER_URGENT_ACCEL: f64 = -1.0;
pub const EV4_STOP_RELEASE_RATE: f64 = 0.5;
pub const EV4_BRAKE_HANDOVER_SPEED: f64 = 0.3;
pub const SCC_ACCEL_RESOLUTION: f64 = 0.01;
pub const SCC_STOP_JERK_UPPER: f64 = 2.0;

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum StopPhase {
    #[default]
    Idle,
    Approach,
    Request,
    Held,
}

impl StopPhase {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Approach => "approach",
            Self::Request => "request",
            Self::Held => "held",
        }
    }
}

#[derive(Clone, Copy, Deserialize, Serialize)]
pub struct StopInput {
    pub active: bool,
    pub requested: bool,
    pub speed: f64,
    pub held: bool,
    pub accel: f64,
    pub previous_value: f64,
    pub jerk_u: f64,
    pub jerk_l: f64,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
pub struct StopCommand {
    pub stop_req: u8,
    pub raw: f64,
    pub value: f64,
    pub lower: f64,
    #[serde(default)]
    pub jerk_upper: Option<f64>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(default)]
pub struct CanfdStopping {
    #[serde(skip)]
    pub smooth_lead: bool,
    #[serde(skip)]
    pub final_taper: bool,
    #[serde(skip)]
    pub taper_value: Option<f64>,
    #[serde(skip)]
    pub taper_tracking: f64,
    #[serde(skip)]
    pub taper_min_rate: f64,
    #[serde(skip)]
    pub ev4_motion: Option<Ev4StopMotion>,
    pub last_scc_stop_req: u8,
    pub last_scc_jerk_upper: f64,
    pub phase: StopPhase,
    pub reason: Cow<'static, str>,
    pub stopped_time: f64,
    #[serde(skip)]
    pub warnings: Vec<String>,
    #[serde(skip)]
    pub stop_object_active: bool,
    #[serde(skip)]
    pub unheld_brake: bool,
    #[serde(skip)]
    pub unheld_motion: bool,
    #[serde(skip)]
    pub scc_held_seen: bool,
    #[serde(skip)]
    pub reverse_stamp: Option<u64>,
    #[serde(skip)]
    pub reverse_confirmed: bool,
    #[serde(skip)]
    pub ev4_extra_brake: f64,
}

impl Default for CanfdStopping {
    fn default() -> Self {
        Self {
            smooth_lead: false,
            final_taper: false,
            taper_value: None,
            taper_tracking: 1.0,
            taper_min_rate: 0.0,
            ev4_motion: None,
            last_scc_stop_req: 0,
            last_scc_jerk_upper: 1.,
            phase: StopPhase::Idle,
            reason: Cow::Borrowed("inactive"),
            stopped_time: 0.,
            warnings: Vec::new(),
            stop_object_active: false,
            unheld_brake: false,
            unheld_motion: false,
            scc_held_seen: false,
            reverse_stamp: None,
            reverse_confirmed: false,
            ev4_extra_brake: 0.,
        }
    }
}

impl CanfdStopping {
    pub fn limit_scc_jerk_upper(&mut self, stop_req: u8, mut jerk_upper: f64) -> f64 {
        if stop_req == 1 && self.last_scc_stop_req != 1 {
            jerk_upper = if self.last_scc_jerk_upper < jerk_upper {
                self.last_scc_jerk_upper
            } else {
                jerk_upper
            };
        }
        self.last_scc_stop_req = stop_req;
        self.last_scc_jerk_upper = jerk_upper;
        jerk_upper
    }

    pub fn reset(&mut self) {
        self.stop_object_active = false;
        self.phase = StopPhase::Idle;
        self.reason = Cow::Borrowed("inactive");
        self.stopped_time = 0.;
        self.unheld_motion = false;
        self.scc_held_seen = false;
        self.taper_value = None;
        self.reverse_stamp = None;
        self.reverse_confirmed = false;
        self.ev4_extra_brake = 0.;
    }

    pub fn enter(&mut self, phase: StopPhase, reason: impl Into<Cow<'static, str>>) {
        self.phase = phase;
        self.reason = reason.into();
    }

    fn ev4_handoff(
        &mut self,
        motion: Ev4StopMotion,
        speed: f64,
        accel: f64,
        previous_value: f64,
        jerk_u: f64,
        jerk_l: f64,
    ) -> StopCommand {
        // Two separate, consecutive wheel samples must agree. A near-zero
        // unsigned speed alone can also describe rolling backwards on a grade.
        if !motion.reversing {
            self.reverse_stamp = None;
            self.reverse_confirmed = false;
        } else if Some(motion.wheel_stamp) != self.reverse_stamp {
            self.reverse_confirmed = self.reverse_stamp.is_some_and(|prev| {
                motion.wheel_stamp > prev && motion.wheel_stamp - prev <= EV4_STOP_MAX_AGE_NS
            });
            self.reverse_stamp = Some(motion.wheel_stamp);
        }
        let target = if motion.stationary
            && (self.stopped_time >= STOP_CONFIRM_TIME
                || (speed <= STOP_SPEED && previous_value >= 0.))
        {
            0.
        } else {
            // The direction indication can outlast motion. Do not leave the stronger
            // request in effect as wheel speed falls to the noise floor.
            let fraction = if self.reverse_confirmed {
                ((speed - STOP_SPEED) / (MOVING_SPEED - STOP_SPEED))
                    .min(1.)
                    .max(0.)
            } else {
                0.
            };
            let limit = FINAL_TAPER_ACCEL + fraction * (APPROACH_ACCEL - FINAL_TAPER_ACCEL);
            accel.max(limit).min(0.)
        };
        // Start from what was actually sent, even when the driver has just
        // handed braking back to ACC. Never add propulsion or toggle StopReq.
        let value = target
            .min(previous_value + jerk_u.min(EV4_STOP_RELEASE_RATE) * DT)
            .max(previous_value - jerk_l * DT)
            .min(0.);
        StopCommand {
            stop_req: 1,
            raw: value,
            value,
            lower: STOP_LOWER_BAND,
            jerk_upper: None,
        }
    }

    pub fn update(&mut self, i: StopInput) -> Option<StopCommand> {
        self.update_full(i, None, self.smooth_lead, None, false)
    }

    pub fn update_motion(
        &mut self,
        i: StopInput,
        a_ego: f64,
        soft_hold: bool,
    ) -> Option<StopCommand> {
        self.update_full(
            i,
            a_ego.is_finite().then_some(a_ego),
            self.smooth_lead && !soft_hold,
            None,
            false,
        )
    }

    pub fn update_full(
        &mut self,
        i: StopInput,
        a_ego: Option<f64>,
        smooth_lead_stop: bool,
        mut ev4_motion: Option<Ev4StopMotion>,
        allow_ev4_release: bool,
    ) -> Option<StopCommand> {
        // Caller validates sensor values and applies pedal/CAN/hold interlocks.
        // A single reverse wheel, mixed directions or absent data cannot authorize
        // faster release. Require a consistent observation across the transition.
        let can_release = allow_ev4_release
            && self.final_taper
            && !smooth_lead_stop
            && !i.held
            && ev4_motion.is_some_and(|motion| {
                i.speed <= EV4_BRAKE_HANDOVER_SPEED
                    && (motion.forward || (motion.stationary && i.speed <= STOP_SPEED))
            });
        let mut extra_brake = if can_release {
            self.ev4_extra_brake
        } else {
            0.
        };
        self.ev4_extra_brake = 0.;
        if !i.active || !i.requested {
            self.reset();
            // Keep the stop rate only to unwind braking added by the EV4 handoff.
            // Never cross zero with it or alter the planner's target. A cancelled
            // departure or a change of direction discards the remaining allowance.
            if i.active
                && extra_brake > 0.
                && i.accel >= SCC_ACCEL_RESOLUTION
                && i.jerk_u > 0.
                && i.jerk_u < SCC_STOP_JERK_UPPER
            {
                let normal = i.previous_value + i.jerk_u * DT;
                let release = extra_brake
                    .min((SCC_STOP_JERK_UPPER - i.jerk_u) * DT)
                    .min(-normal);
                // A rounding residue must not prolong the higher packet limit.
                if release >= SCC_ACCEL_RESOLUTION / 2. {
                    self.ev4_extra_brake = extra_brake - release;
                    return Some(StopCommand {
                        stop_req: 0,
                        raw: i.accel,
                        value: normal + release,
                        lower: STOP_LOWER_BAND,
                        jerk_upper: Some(SCC_STOP_JERK_UPPER),
                    });
                }
            }
            return None;
        }

        if self.phase == StopPhase::Idle {
            self.enter(
                if i.speed > ENTRY_SPEED {
                    StopPhase::Approach
                } else {
                    StopPhase::Request
                },
                "stop_requested",
            );
        }
        if self.phase == StopPhase::Approach && i.speed <= ENTRY_SPEED {
            self.enter(StopPhase::Request, "entry_speed");
        }

        self.stopped_time = if i.speed <= STOP_SPEED {
            self.stopped_time + DT
        } else {
            0.
        };
        let stopped =
            (i.held && i.speed <= MOVING_SPEED) || self.stopped_time >= STOP_CONFIRM_TIME;
        if i.held {
            self.unheld_motion = false;
            self.scc_held_seen = true;
        }
        if stopped {
            if self.phase != StopPhase::Held {
                self.enter(StopPhase::Held, "stop_observed");
            }
        } else if self.phase == StopPhase::Held {
            self.enter(StopPhase::Request, "motion_after_hold");
            self.unheld_motion = self.unheld_motion || !self.scc_held_seen;
        }

        if !self.final_taper
            || smooth_lead_stop
            || i.accel < FINAL_TAPER_URGENT_ACCEL
            || self.scc_held_seen
        {
            ev4_motion = None;
        }
        if ev4_motion.is_none() {
            self.reverse_stamp = None;
            self.reverse_confirmed = false;
        }
        if self.unheld_brake
            && matches!(self.phase, StopPhase::Request | StopPhase::Held)
            && self.unheld_motion
        {
            let value = (i.previous_value - i.jerk_l * DT)
                .max(APPROACH_ACCEL)
                .min(0.);
            return Some(StopCommand {
                stop_req: 1,
                raw: APPROACH_ACCEL,
                value,
                lower: STOP_LOWER_BAND,
                jerk_upper: None,
            });
        }
        if matches!(self.phase, StopPhase::Request | StopPhase::Held) {
            if let Some(motion) = ev4_motion {
                let cmd =
                    self.ev4_handoff(motion, i.speed, i.accel, i.previous_value, i.jerk_u, i.jerk_l);
                if can_release && cmd.value >= FINAL_TAPER_ACCEL && cmd.value < 0. {
                    self.ev4_extra_brake = -cmd.value;
                }
                return Some(cmd);
            }
            return Some(StopCommand {
                stop_req: 1,
                raw: 0.,
                value: 0.,
                lower: STOP_LOWER_BAND,
                jerk_upper: None,
            });
        }

        // Preserve Python min/max operand order as well as approach braking.
        let ceiling = if smooth_lead_stop {
            0.
        } else {
            APPROACH_ACCEL
        };
        let raw = if ceiling < i.accel { ceiling } else { i.accel };
        if self.final_taper
            && !smooth_lead_stop
            && i.accel >= FINAL_TAPER_URGENT_ACCEL
            && i.speed < FINAL_TAPER_SPEED
        {
            let mut taper_value = match self.taper_value {
                Some(value) => value,
                None => {
                    extra_brake = 0.;
                    let start = i.previous_value.min(0.);
                    self.taper_tracking = 1.0;
                    self.taper_min_rate =
                        ((FINAL_TAPER_ACCEL - start) / FINAL_TAPER_MAX_TIME).max(0.);
                    start
                }
            };
            if ev4_motion.is_some()
                && i.speed <= EV4_BRAKE_HANDOVER_SPEED
                && taper_value >= FINAL_TAPER_ACCEL
            {
                // Count only braking rebuilt after pedal release. The original approach
                // value must still unwind at the ordinary rate, even at a rolling restart.
                let before = taper_value;
                let rebuilt = i
                    .accel
                    .max(FINAL_TAPER_ACCEL)
                    .max(taper_value - i.jerk_l * DT);
                taper_value = taper_value.min(rebuilt);
                if can_release {
                    self.ev4_extra_brake = extra_brake + (before - taper_value);
                }
            }
            if let Some(a_ego) = a_ego {
                if taper_value < -0.05 {
                    let share = (a_ego / taper_value)
                        .max(FINAL_TAPER_TRACKING_MIN)
                        .min(FINAL_TAPER_TRACKING_MAX);
                    self.taper_tracking +=
                        (share - self.taper_tracking) * (DT / FINAL_TAPER_TRACKING_TAU).min(1.0);
                }
            }
            if taper_value < FINAL_TAPER_ACCEL {
                let remaining_dv = (i.speed - ENTRY_SPEED).max(0.);
                let mean_decel =
                    (-(taper_value + FINAL_TAPER_ACCEL) / 2.0 * self.taper_tracking).max(0.03);
                let time_left = remaining_dv / mean_decel;
                let rate = if time_left > DT {
                    (FINAL_TAPER_ACCEL - taper_value) / time_left
                } else {
                    FINAL_TAPER_MAX_RATE
                };
                let rate = rate.max(self.taper_min_rate).min(FINAL_TAPER_MAX_RATE);
                taper_value = (taper_value + rate * DT).min(FINAL_TAPER_ACCEL);
            }
            self.taper_value = Some(taper_value);
            return Some(StopCommand {
                stop_req: 0,
                raw: taper_value,
                value: taper_value,
                lower: STOP_LOWER_BAND,
                jerk_upper: None,
            });
        }
        self.taper_value = None;
        let upper = i.previous_value + i.jerk_u * DT;
        let limited = if upper < raw { upper } else { raw };
        let lower = i.previous_value - i.jerk_l * DT;
        let limited = if limited > lower { limited } else { lower };
        let value = if limited < 0. { limited } else { 0. };
        Some(StopCommand {
            stop_req: 0,
            raw,
            value,
            lower: STOP_LOWER_BAND,
            jerk_upper: None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn step(c: &mut CanfdStopping, speed: f64, held: bool, prev: f64) -> StopCommand {
        c.update(StopInput {
            active: true,
            requested: true,
            speed,
            held,
            accel: -0.5,
            previous_value: prev,
            jerk_u: 1.0,
            jerk_l: 3.0,
        })
        .unwrap()
    }

    #[test]
    fn unheld_brake_brakes_roll_after_unconfirmed_stop() {
        let mut c = CanfdStopping {
            unheld_brake: true,
            ..CanfdStopping::default()
        };
        for _ in 0..11 {
            let cmd = step(&mut c, 0.0, false, 0.0);
            assert_eq!(cmd.stop_req, 1);
            assert_eq!(cmd.raw, 0.0);
        }
        assert_eq!(c.phase, StopPhase::Held);
        let cmd = step(&mut c, 0.2, false, 0.0);
        assert_eq!(cmd.stop_req, 1);
        assert_eq!(cmd.raw, APPROACH_ACCEL);
        assert!(cmd.value < 0.0);
        // Once SCC confirms hold, zero aReq resumes.
        let cmd = step(&mut c, 0.0, true, cmd.value);
        assert_eq!(cmd.stop_req, 1);
        assert_eq!(cmd.raw, 0.0);
    }

    #[test]
    fn without_unheld_brake_keeps_zero_areq() {
        let mut c = CanfdStopping::default();
        for _ in 0..11 {
            step(&mut c, 0.0, false, 0.0);
        }
        let cmd = step(&mut c, 0.2, false, 0.0);
        assert_eq!(cmd.stop_req, 1);
        assert_eq!(cmd.raw, 0.0);
        assert_eq!(cmd.value, 0.0);
    }
}

#[cfg(test)]
mod ev4_tests {
    use super::*;

    fn approach() -> StopInput {
        StopInput {
            active: true,
            requested: true,
            speed: 0.6,
            held: false,
            accel: -0.7,
            previous_value: -0.7,
            jerk_u: 1.,
            jerk_l: 1.,
        }
    }

    fn motion(frame: u64, reversing: bool, stationary: bool, forward: bool) -> Ev4StopMotion {
        Ev4StopMotion {
            wheel_stamp: 1_000_000_000 + frame * 20_000_000,
            reversing,
            stationary,
            forward,
        }
    }

    #[test]
    fn all_canfd_approach_holds_until_entry_speed_and_resets_taper() {
        let mut c = CanfdStopping {
            final_taper: true,
            ..Default::default()
        };
        // ENTRY_SPEED is 0.1 for all CAN-FD cars, so 0.6 m/s stays in Approach.
        assert_eq!(
            CanfdStopping::default()
                .update(approach())
                .unwrap()
                .stop_req,
            0
        );
        let cmd = c.update_motion(approach(), -0.4, false).unwrap();
        assert_eq!(cmd.stop_req, 0);
        assert!(cmd.raw > -0.7 && cmd.raw <= -0.68);
        let cmd = c
            .update(StopInput {
                speed: 0.1,
                ..approach()
            })
            .unwrap();
        assert_eq!((cmd.stop_req, cmd.value), (1, 0.));
        assert!(c
            .update(StopInput {
                active: false,
                ..approach()
            })
            .is_none());
        assert!(c.taper_value.is_none());
        let urgent = c
            .update(StopInput {
                accel: -1.1,
                ..approach()
            })
            .unwrap();
        assert_eq!(urgent.raw, -1.1);
        assert!(c.taper_value.is_none());
    }

    #[test]
    fn soft_hold_never_consumes_smooth_lead_flag() {
        let mut c = CanfdStopping {
            smooth_lead: true,
            ..Default::default()
        };
        let i = || StopInput {
            accel: -0.2,
            ..approach()
        };
        assert_eq!(c.update_motion(i(), -0.3, false).unwrap().raw, -0.2);
        assert_eq!(c.update_motion(i(), -0.3, true).unwrap().raw, -0.5);
    }

    #[test]
    fn ev4_taper_carries_braking_across_stop_request_and_eases_at_rest() {
        let mut c = CanfdStopping {
            final_taper: true,
            ..Default::default()
        };
        let mut value = -0.15;
        for i in 0..65_u64 {
            let stopped = i >= 20;
            let cmd = c
                .update_full(
                    StopInput {
                        active: true,
                        requested: true,
                        speed: if stopped { 0.02 } else { 0.09 },
                        held: false,
                        accel: -0.5,
                        previous_value: value,
                        jerk_u: 1.0,
                        jerk_l: 1.0,
                    },
                    Some(0.),
                    false,
                    Some(motion(i, false, stopped, false)),
                    true,
                )
                .unwrap();
            assert_eq!(cmd.stop_req, 1);
            assert_eq!(cmd.raw, cmd.value);
            assert!(value <= cmd.value + 1e-9 && cmd.value <= value + 0.010001);
            if i < 29 {
                assert!((cmd.value - (-0.15)).abs() < 1e-9);
            }
            value = cmd.value;
        }
        assert_eq!(value, 0.);
        assert_eq!(c.phase, StopPhase::Held);
    }

    #[test]
    fn ev4_reverse_needs_distinct_samples_and_scales_with_speed() {
        let mut c = CanfdStopping {
            final_taper: true,
            ..Default::default()
        };
        let mut cmd = None;
        for i in [0_u64, 0, 0, 8] {
            let out = c
                .update_full(
                    StopInput {
                        active: true,
                        requested: true,
                        speed: 0.10,
                        held: false,
                        accel: -0.5,
                        previous_value: -0.15,
                        jerk_u: 1.0,
                        jerk_l: 1.0,
                    },
                    Some(0.),
                    false,
                    Some(motion(i, true, false, false)),
                    true,
                )
                .unwrap();
            assert_eq!(out.stop_req, 1);
            assert!((out.value - (-0.15)).abs() < 1e-9);
            cmd = Some(out);
        }
        let mut prev = cmd.unwrap().value;
        for i in 9..32_u64 {
            let out = c
                .update_full(
                    StopInput {
                        active: true,
                        requested: true,
                        speed: 0.14,
                        held: false,
                        accel: -0.5,
                        previous_value: prev,
                        jerk_u: 1.0,
                        jerk_l: 1.0,
                    },
                    Some(0.),
                    false,
                    Some(motion(i, true, false, false)),
                    true,
                )
                .unwrap();
            assert_eq!(out.stop_req, 1);
            assert!((-0.5..=-0.15).contains(&out.value) && out.value < -0.15);
            prev = out.value;
        }
        assert!((prev - (-0.5)).abs() < 1e-9);
        for i in 32..72_u64 {
            let out = c
                .update_full(
                    StopInput {
                        active: true,
                        requested: true,
                        speed: 0.04,
                        held: false,
                        accel: -0.5,
                        previous_value: prev,
                        jerk_u: 1.0,
                        jerk_l: 1.0,
                    },
                    Some(0.),
                    false,
                    Some(motion(i, true, false, false)),
                    true,
                )
                .unwrap();
            prev = out.value;
        }
        assert!((prev - (-0.15)).abs() < 1e-6);
        let held_out = c
            .update_full(
                StopInput {
                    active: true,
                    requested: true,
                    speed: 0.0,
                    held: true,
                    accel: -0.5,
                    previous_value: prev,
                    jerk_u: 1.0,
                    jerk_l: 1.0,
                },
                Some(0.),
                false,
                Some(motion(72, false, false, false)),
                true,
            )
            .unwrap();
        assert_eq!(held_out.value, 0.);
    }

    #[test]
    fn ev4_restart_releases_only_remaining_extra_braking() {
        let mut c = CanfdStopping {
            final_taper: true,
            ..Default::default()
        };
        let first = c
            .update_full(
                StopInput {
                    active: true,
                    requested: true,
                    speed: 0.03,
                    held: false,
                    accel: -0.5,
                    previous_value: -0.15,
                    jerk_u: 1.0,
                    jerk_l: 1.0,
                },
                Some(0.),
                false,
                Some(motion(1, false, true, false)),
                true,
            )
            .unwrap();
        assert!((first.value - (-0.15)).abs() < 1e-9);
        let mut previous = first.value;
        for (idx, expected) in [-0.11_f64, -0.07, -0.03, 0.0].into_iter().enumerate() {
            let out = c
                .update_full(
                    StopInput {
                        active: true,
                        requested: false,
                        speed: 0.03,
                        held: false,
                        accel: 0.3,
                        previous_value: previous,
                        jerk_u: 1.0,
                        jerk_l: 1.0,
                    },
                    Some(0.),
                    false,
                    Some(motion(2 + idx as u64, false, true, false)),
                    true,
                )
                .unwrap();
            assert_eq!(out.stop_req, 0);
            assert!((out.raw - 0.3).abs() < 1e-9);
            assert!((out.value - expected).abs() < 1e-6);
            assert_eq!(out.jerk_upper, Some(SCC_STOP_JERK_UPPER));
            previous = out.value;
        }
        // Once extra brake is unwound to 0, ordinary SCC takes over (returns None).
        assert!(c
            .update_full(
                StopInput {
                    active: true,
                    requested: false,
                    speed: 0.03,
                    held: false,
                    accel: 0.3,
                    previous_value: previous,
                    jerk_u: 1.0,
                    jerk_l: 1.0,
                },
                Some(0.),
                false,
                Some(motion(6, false, true, false)),
                true,
            )
            .is_none());
    }

    #[test]
    fn ev4_creep_restart_recovers_only_extra_pedal_handoff_braking() {
        let mut c = CanfdStopping {
            final_taper: true,
            ..Default::default()
        };
        let mut previous = -0.09;
        for i in 0..5_u64 {
            let out = c
                .update_full(
                    StopInput {
                        active: true,
                        requested: true,
                        speed: 0.18,
                        held: false,
                        accel: -0.5,
                        previous_value: previous,
                        jerk_u: 1.0,
                        jerk_l: 1.0,
                    },
                    Some(0.),
                    false,
                    Some(motion(1 + i, false, false, true)),
                    true,
                )
                .unwrap();
            previous = out.value;
        }
        assert!((previous - (-0.15)).abs() < 1e-9);
        for (idx, expected) in [-0.11_f64, -0.07, -0.03].into_iter().enumerate() {
            let out = c
                .update_full(
                    StopInput {
                        active: true,
                        requested: false,
                        speed: 0.18,
                        held: false,
                        accel: 0.06,
                        previous_value: previous,
                        jerk_u: 1.0,
                        jerk_l: 1.0,
                    },
                    Some(0.),
                    false,
                    Some(motion(6 + idx as u64, false, false, true)),
                    true,
                )
                .unwrap();
            assert!((out.value - expected).abs() < 1e-6);
            assert_eq!(out.jerk_upper, Some(SCC_STOP_JERK_UPPER));
            previous = out.value;
        }
        // Extra 0.06 m/s^2 allowance is now exhausted; remaining 0.03 unwinds normally.
        assert!(c
            .update_full(
                StopInput {
                    active: true,
                    requested: false,
                    speed: 0.18,
                    held: false,
                    accel: 0.06,
                    previous_value: previous,
                    jerk_u: 1.0,
                    jerk_l: 1.0,
                },
                Some(0.),
                false,
                Some(motion(9, false, false, true)),
                true,
            )
            .is_none());
    }
}
