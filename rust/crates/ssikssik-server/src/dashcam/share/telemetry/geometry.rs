//! Compress the logged model for drawing in the viewer. The wheel-angle
//! estimates here are display data only and never feed a control loop.
use super::{
    finite, round,
    state::{name, text},
};
use openpilot_cereal::{
    car_capnp::car_params,
    log_capnp::{model_data_v2, x_y_z_t_data},
};
use serde_json::{json, Value};

#[derive(Default)]
pub(super) struct Model {
    pub curve: Option<f64>,
    pub packed: Value,
}

fn points(values: capnp::primitive_list::Reader<'_, f32>, scale: f64) -> Vec<i64> {
    values
        .iter()
        .take(33)
        .step_by(2)
        .map(|value| (finite(value) * scale).round_ties_even() as i64)
        .collect()
}

fn lines(
    values: capnp::struct_list::Reader<'_, x_y_z_t_data::Owned>,
    count: usize,
) -> capnp::Result<Vec<[Vec<i64>; 2]>> {
    values
        .iter()
        .take(count)
        .map(|line| Ok([points(line.get_y()?, 100.), points(line.get_z()?, 100.)]))
        .collect()
}

impl Model {
    pub fn read(m: model_data_v2::Reader<'_>) -> capnp::Result<Self> {
        let pos = m.get_position()?;
        let lanes = m.get_lane_lines()?;
        let lane_x = if lanes.is_empty() {
            vec![]
        } else {
            points(lanes.get(0).get_x()?, 10.)
        };
        let probs: Vec<_> = m
            .get_lane_line_probs()?
            .iter()
            .take(4)
            .map(|v| round(finite(v), 2))
            .collect();
        let packed = json!({
            "p":[points(pos.get_x()?,10.), points(pos.get_y()?,100.), points(pos.get_z()?,100.)],
            "lx":lane_x, "l":lines(lanes,4)?, "pr":probs, "e":lines(m.get_road_edges()?,2)?,
        });
        Ok(Self {
            packed,
            curve: Some(finite(m.get_action()?.get_desired_curvature())),
        })
    }
}

#[derive(Default)]
pub(super) struct Parameters {
    pub ratio: f64,
    pub stiffness: f64,
    pub offset: f64,
    pub roll: f64,
}

pub(super) struct Vehicle {
    pub car: String,
    pub control: String,
    pub wheelbase: f64,
    pub ratio: f64,
    rear_ratio: f64,
    slip: f64,
    effective_ratio: f64,
    stiffness: f64,
}

impl Vehicle {
    pub fn read(cp: car_params::Reader<'_>) -> capnp::Result<Self> {
        let wheelbase = finite(cp.get_wheelbase());
        let ratio = finite(cp.get_steer_ratio());
        let front = finite(cp.get_center_to_front());
        let cf = finite(cp.get_tire_stiffness_front());
        let cr = finite(cp.get_tire_stiffness_rear());
        // calc_slip_factor at factory stiffness. A common multiplier on both
        // tire stiffnesses divides the slip factor by that same multiplier.
        let slip = finite(cp.get_mass()) * (cf * front - cr * (wheelbase - front))
            / (wheelbase.powi(2) * cf * cr);
        Ok(Self {
            car: text(cp.get_car_fingerprint()?, 60),
            control: name(cp.get_steer_control_type()),
            wheelbase,
            ratio,
            rear_ratio: finite(cp.get_steer_ratio_rear()),
            slip,
            effective_ratio: ratio,
            stiffness: 1.,
        })
    }

    pub fn angle(&mut self, params: &Parameters, curve: f64, speed: f64) -> Option<f64> {
        if params.ratio > 1. {
            self.effective_ratio = params.ratio;
            self.stiffness = if params.stiffness == 0. {
                1.
            } else {
                params.stiffness.max(0.1)
            };
        }
        let slip = self.slip / self.stiffness;
        let v2 = speed.max(0.).powi(2);
        let factor = (1. - self.rear_ratio) / (1. - slip * v2) / self.wheelbase;
        if !factor.is_finite() || factor == 0. {
            return None;
        }
        let roll = if slip.abs() < 1e-6 {
            0.
        } else {
            9.81 * params.roll / (slip.recip() - v2)
        };
        let angle = ((-curve - roll) * self.effective_ratio / factor).to_degrees() + params.offset;
        angle.is_finite().then(|| angle.clamp(-900., 900.))
    }
}
