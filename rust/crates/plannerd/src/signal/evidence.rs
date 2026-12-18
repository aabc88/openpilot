//! Per-frame evidence shared by diagnostics and the isolated closed-course experiment.
use super::{prepare_lead_blocked, transport::Mode};
use crate::{
    car_state::CarState,
    carrot::{CarrotPlanner, TrafficState, XState},
    driving_mode::DrivingMode,
    model::Model,
    radar::Radar,
    types::PlannerMode,
};
use openpilot_cereal::log_capnp::LaneChangeState;
use openpilot_control_policy::math::interp;

pub const CONFIRM_S: f64 = 0.5;
pub const MAX_GAP_S: f64 = 0.16;
pub const MISMATCH_GRACE_S: f64 = 0.25;
pub const MAX_MISMATCH_KPH: f64 = 8.0;

#[derive(Clone, Copy, Debug, Default)]
pub struct TopicStatus {
    pub valid: bool,
    pub alive: bool,
    pub receive_time: f64,
}

impl TopicStatus {
    pub fn fresh(self, received: f64) -> bool {
        self.valid && self.alive && (0. ..=MAX_GAP_S).contains(&(received - self.receive_time))
    }
}

pub struct EvidenceInput<'a> {
    pub now: f64,
    pub dt: f64,
    pub received: f64,
    /// `carState`, `carControl`, `radarState`, and `modelV2`.
    pub services: [TopicStatus; 4],
    pub can_valid: bool,
    pub long_active: bool,
    pub car: &'a CarState,
    pub model: &'a Model,
    pub radar: &'a Radar,
    pub carrot: &'a CarrotPlanner,
    pub prepare_mode: Option<Mode>,
    pub yaw_deg_s: Option<f64>,
    pub target: f64,
    pub should_stop: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ModelEvidence {
    pub reason: &'static str,
    pub enter: bool,
    pub bend: bool,
    pub v0: Option<f64>,
    pub v3: Option<f64>,
    pub v5: Option<f64>,
    pub y: Option<f64>,
    pub yaw: Option<f64>,
}

impl ModelEvidence {
    pub fn brief_mismatch(&self, now: f64, last_match: Option<f64>, ego: f64) -> bool {
        let (Some(last_match), Some(v0), Some(v3), Some(v5)) =
            (last_match, self.v0, self.v3, self.v5)
        else {
            return false;
        };
        if self.reason != "speed_mismatch" || !ego.is_finite() {
            return false;
        }
        let low = v0.min(ego);
        (0. ..=MISMATCH_GRACE_S + 1e-9).contains(&(now - last_match))
            && (v0 - ego).abs() <= MAX_MISMATCH_KPH
            && low - v3 >= 2.
            && low - v5 >= 4.
    }
}

pub fn evaluate(input: &EvidenceInput<'_>) -> ModelEvidence {
    let cs = input.car;
    let model = input.model;
    let carrot = input.carrot;
    let color = carrot.signal_observation_color;
    let mut reason = "";
    if !(input.dt > 0. && input.dt <= MAX_GAP_S) {
        reason = "model_gap";
    } else if input.prepare_mode != Some(Mode::Prepare)
        || carrot.config.traffic_light_mode == 0
        || carrot.signal_detection_suspended
        || carrot.driving_mode == DrivingMode::High
    {
        reason = "disabled";
    } else if !input.can_valid
        || !input.target.is_finite()
        || !(0. ..=MAX_GAP_S).contains(&(input.received - input.now))
        || !input
            .services
            .iter()
            .all(|service| service.fresh(input.received))
    {
        reason = "invalid_input";
    } else if cs.brake_pressed || cs.gas_pressed {
        reason = if cs.brake_pressed { "brake" } else { "gas" };
    } else if !input.long_active || carrot.mode != PlannerMode::Acc || cs.soft_hold_active != 0 {
        reason = "control_inactive";
    } else if cs.left_blinker
        || cs.right_blinker
        || model.meta.lane_change_state != LaneChangeState::Off
    {
        reason = "lane_change";
    } else if input.should_stop
        || carrot.traffic_state == TrafficState::Red
        || !matches!(carrot.x_state, XState::E2eCruise | XState::E2eStopPrepare)
    {
        reason = "planner_handover";
    } else if prepare_lead_blocked(input.radar) {
        reason = "lead";
    } else if !(25. ..82.).contains(&(cs.v_ego * 3.6)) {
        reason = "speed";
    } else if color != 1 {
        reason = match color {
            2 => "green",
            3 => "mixed",
            _ => "lost_red",
        };
    }

    let (mut v0, mut v3, mut v5, mut y) = (None, None, None, None);
    let yaw = input.yaw_deg_s.filter(|v| v.is_finite());
    if reason.is_empty() {
        let ts = &model.velocity.t;
        let vs = &model.velocity.x;
        let ys = &model.position.y;
        if ts.len() != 33
            || vs.len() != ts.len()
            || ys.len() != ts.len()
            || ts[0] != 0.
            || ts[32] < 5.
            || !ts.iter().all(|v| v.is_finite())
            || !vs.iter().all(|v| v.is_finite())
            || !ys[32].is_finite()
            || ts.windows(2).any(|pair| pair[0] >= pair[1])
        {
            reason = "invalid_trajectory";
        } else if let (Ok(v0_raw), Ok(v3_raw), Ok(v5_raw)) =
            (interp(0., ts, vs), interp(3., ts, vs), interp(5., ts, vs))
        {
            let v0_val = v0_raw * 3.6;
            let v3_val = v3_raw * 3.6;
            let v5_val = v5_raw * 3.6;
            if ![v0_val, v3_val, v5_val].iter().all(|v| v.is_finite()) {
                reason = "invalid_trajectory";
            } else {
                let y_val = ys[32];
                v0 = Some(v0_val);
                v3 = Some(v3_val);
                v5 = Some(v5_val);
                y = Some(y_val);
                if (v0_val - cs.v_ego * 3.6).abs() > 5. {
                    reason = "speed_mismatch";
                } else if v0_val - v3_val < 2. || v0_val - v5_val < 4. {
                    reason = "model_recovered";
                }
            }
        } else {
            reason = "invalid_trajectory";
        }
    }

    let enter = reason.is_empty()
        && carrot.x_state == XState::E2eCruise
        && !carrot.prepare_control_active
        && matches!((v0, v3, v5), (Some(v0), Some(v3), Some(v5)) if v0 - v3 >= 4. && v0 - v5 >= 8.);
    let bend = y.is_some_and(|v| v.abs() >= 5.) || yaw.is_some_and(|v| v.abs() > 1.5);
    ModelEvidence {
        reason,
        enter,
        bend,
        v0,
        v3,
        v5,
        y,
        yaw,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn brief_mismatch_enforces_time_offset_and_both_speed_drops() {
        let base = ModelEvidence {
            reason: "speed_mismatch",
            enter: false,
            bend: true,
            v0: Some(78.),
            v3: Some(62.),
            v5: Some(50.),
            y: Some(-8.),
            yaw: Some(0.),
        };
        assert!(base.brief_mismatch(10.25, Some(10.0), 72.));
        assert!(!base.brief_mismatch(10.26, Some(10.0), 72.));
        assert!(!base.brief_mismatch(9.99, Some(10.0), 72.));
        assert!(!base.brief_mismatch(10.1, None, 72.));
        assert!(!base.brief_mismatch(10.1, Some(10.0), 69.9));
        assert!(!base.brief_mismatch(10.1, Some(10.0), f64::NAN));

        let non_mismatch = ModelEvidence {
            reason: "lost_red",
            ..base
        };
        assert!(!non_mismatch.brief_mismatch(10.1, Some(10.0), 72.));

        let shallow_v3 = ModelEvidence {
            v3: Some(70.5),
            ..base
        };
        assert!(!shallow_v3.brief_mismatch(10.1, Some(10.0), 72.));

        let shallow_v5 = ModelEvidence {
            v5: Some(68.5),
            ..base
        };
        assert!(!shallow_v5.brief_mismatch(10.1, Some(10.0), 72.));
    }

    #[test]
    fn topic_status_fresh_bounds_age_and_flags() {
        let ok = TopicStatus {
            valid: true,
            alive: true,
            receive_time: 10.0,
        };
        assert!(ok.fresh(10.0));
        assert!(ok.fresh(10.15));
        assert!(TopicStatus {
            receive_time: 0.0,
            ..ok
        }
        .fresh(MAX_GAP_S));
        assert!(!ok.fresh(10.17));
        assert!(!ok.fresh(9.99));
        assert!(!TopicStatus { valid: false, ..ok }.fresh(10.05));
        assert!(!TopicStatus { alive: false, ..ok }.fresh(10.05));
    }
}
