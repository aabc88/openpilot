//! Pinned Hyundai CAN-FD zero-aReq stopping sequence, without release/retry.
use serde::{Deserialize, Serialize};
use std::borrow::Cow;
pub const DT: f64 = 0.02;
pub const ENTRY_SPEED: f64 = 0.7;
pub const MOVING_SPEED: f64 = 0.10;
pub const APPROACH_ACCEL: f64 = -0.5;
pub const STOP_LOWER_BAND: f64 = 0.20;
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
}
#[derive(Debug, Deserialize, Serialize)]
#[serde(default)]
pub struct CanfdStopping {
    #[serde(skip)]
    pub ev4: bool,
    #[serde(skip)]
    pub smooth_lead: bool,
    #[serde(skip)]
    pub final_taper: bool,
    #[serde(skip)]
    pub taper: Option<Taper>,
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
}
impl Default for CanfdStopping {
    fn default() -> Self {
        Self {
            ev4: false,
            smooth_lead: false,
            final_taper: false,
            taper: None,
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
        }
    }
}
// Follow the observed fraction of the requested deceleration while approaching
// standstill. A new stop always starts from the last SCC value, never from zero.
#[derive(Debug)]
pub struct Taper {
    value: f64,
    tracking: f64,
    min_rate: f64,
}
impl Taper {
    fn step(&mut self, speed: f64, accel: f64) -> f64 {
        if self.value < -0.05 {
            let share = (accel / self.value).clamp(0.3, 1.2);
            self.tracking += (share - self.tracking) * (DT / 0.5);
        }
        if self.value < -0.15 {
            let mean = (-(self.value - 0.15) * 0.5 * self.tracking).max(0.03);
            let left = (speed - MOVING_SPEED).max(0.) / mean;
            let rate = if left > DT {
                (-0.15 - self.value) / left
            } else {
                1.
            };
            self.value = (self.value + rate.max(self.min_rate).min(1.) * DT).min(-0.15);
        }
        self.value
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
        self.taper = None;
        self.phase = StopPhase::Idle;
        self.reason = Cow::Borrowed("inactive");
        self.stopped_time = 0.;
        self.unheld_motion = false;
        self.scc_held_seen = false;
    }
    pub fn enter(&mut self, phase: StopPhase, reason: impl Into<Cow<'static, str>>) {
        self.phase = phase;
        self.reason = reason.into();
    }
    pub fn update(&mut self, i: StopInput) -> Option<StopCommand> {
        self.update_motion(i, 0., false)
    }
    pub fn update_motion(
        &mut self,
        i: StopInput,
        a_ego: f64,
        soft_hold: bool,
    ) -> Option<StopCommand> {
        let entry = if self.ev4 { MOVING_SPEED } else { ENTRY_SPEED };
        let smooth = self.ev4 && self.smooth_lead && !soft_hold;
        if !i.active || !i.requested {
            self.reset();
            return None;
        }
        if self.phase == StopPhase::Idle {
            self.enter(
                if i.speed > entry {
                    StopPhase::Approach
                } else {
                    StopPhase::Request
                },
                "stop_requested",
            );
        }
        if self.phase == StopPhase::Approach && i.speed <= entry {
            self.enter(StopPhase::Request, "entry_speed");
        }
        self.stopped_time = if i.speed <= 0.05 {
            self.stopped_time + DT
        } else {
            0.
        };
        let stopped = (i.held && i.speed <= MOVING_SPEED) || self.stopped_time >= 0.2;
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
        if self.phase != StopPhase::Approach {
            self.taper = None;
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
            });
        }
        if matches!(self.phase, StopPhase::Request | StopPhase::Held) {
            return Some(StopCommand {
                stop_req: 1,
                raw: 0.,
                value: 0.,
                lower: STOP_LOWER_BAND,
            });
        }
        // Preserve Python min/max operand order as well as approach braking.
        if self.ev4
            && self.final_taper
            && !smooth
            && !self.scc_held_seen
            && i.accel >= -1.
            && i.speed < 0.8
            && a_ego.is_finite()
        {
            let start = i.previous_value.min(0.);
            let taper = self.taper.get_or_insert(Taper {
                value: start,
                tracking: 1.,
                min_rate: ((-0.15 - start) / 3.).max(0.),
            });
            let value = taper.step(i.speed, a_ego);
            return Some(StopCommand {
                stop_req: 0,
                raw: value,
                value,
                lower: STOP_LOWER_BAND,
            });
        }
        self.taper = None;
        let ceiling = if smooth { 0. } else { APPROACH_ACCEL };
        let raw = if ceiling < i.accel { ceiling } else { i.accel };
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
    #[test]
    fn ev4_approach_holds_until_entry_and_restarts_without_old_taper() {
        let mut c = CanfdStopping {
            ev4: true,
            final_taper: true,
            ..Default::default()
        };
        assert_eq!(
            CanfdStopping::default()
                .update(approach())
                .unwrap()
                .stop_req,
            1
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
        assert!(c.taper.is_none());
        assert!(c
            .update(StopInput {
                active: false,
                ..approach()
            })
            .is_none());
        let urgent = c
            .update(StopInput {
                accel: -1.1,
                ..approach()
            })
            .unwrap();
        assert_eq!(urgent.raw, -1.1);
        assert!(c.taper.is_none());
    }
    #[test]
    fn soft_hold_never_consumes_smooth_lead_flag() {
        let mut c = CanfdStopping {
            ev4: true,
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
}
