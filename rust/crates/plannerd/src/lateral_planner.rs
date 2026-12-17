use crate::{
    car_state::CarState,
    lane_planner::LanePlanner,
    lateral_mpc::{LateralInput, LateralMpc},
    model::{Model, Trajectory},
    parameters::Parameters,
    Error,
};
use openpilot_cereal::log_capnp::Desire;
use openpilot_control_policy::math::{clip, divide, interp, maximum};
use std::path::Path;

mod output;
pub use output::Output;

pub const PATH_COST: f64 = 2.0;
pub const LATERAL_MOTION_COST: f64 = 0.07;
pub const LATERAL_ACCEL_COST: f64 = 1.0;
pub const LATERAL_JERK_COST: f64 = 0.01;
pub const STEERING_RATE_COST: f64 = 7.0;
pub const LATERAL_MPC_WEIGHTS: [f64; 5] = [
    PATH_COST,
    LATERAL_MOTION_COST,
    LATERAL_ACCEL_COST,
    LATERAL_JERK_COST,
    STEERING_RATE_COST,
];

#[derive(Clone, Copy, Debug, serde::Deserialize)]
pub struct Vehicle {
    pub wheelbase: f64,
    pub center_to_front: f64,
    pub mass: f64,
    pub tire_stiffness_front: f64,
    pub tire_stiffness_rear: f64,
}

pub struct Input<'a> {
    pub car: &'a CarState,
    pub model: &'a Model,
    pub curvature: f64,
    pub curve_speed: f64,
    pub atc_active: bool,
    pub center_to_front_ratio: f64,
}

pub struct LateralPlanner {
    geometry: openpilot_control_policy::geometry::LateralGeometry,
    mass: f64,
    factor1: f64,
    factor2: f64,
    last_warning: f64,
    pub invalid_count: u64,
    pub path: [[f64; 3]; 33],
    pub planned_speed: [f64; 33],
    pub ego_speed: f64,
    pub lane: LanePlanner,
    params_countdown: i32,
    pub lanes_active: bool,
    path_offset: f64,
    pub yaw: [f64; 33],
    pub yaw_rate: [f64; 33],
    pub times: Vec<f64>,
    pub y: [f64; 33],
    pub mpc: LateralMpc,
    pub initial: [f64; 4],
    pub curve_speed: f64,
    weights: [f64; 5],
}

fn array(values: &[f64]) -> Result<[f64; 33], Error> {
    values
        .try_into()
        .map_err(|_| Error::Contract("lateral model trajectory dimensions"))
}
fn columns(value: &Trajectory) -> Result<[[f64; 3]; 33], Error> {
    let x = array(&value.x)?;
    let y = array(&value.y)?;
    let z = array(&value.z)?;
    Ok(std::array::from_fn(|i| [x[i], y[i], z[i]]))
}

fn refresh_periodic_params(
    params_countdown: &mut i32,
    path_offset: &mut f64,
    parameters: &mut impl Parameters,
) -> Result<(), Error> {
    *params_countdown -= 1;
    if *params_countdown <= 0 {
        *params_countdown = 10;
        *path_offset = f64::from(parameters.integer("PathOffset")?) * 0.01;
    }
    Ok(())
}

fn record_solution(
    invalid_count: &mut u64,
    status: i32,
    cost: f64,
    states: &[[f64; 4]],
    controls: &[[f64; 1]],
) -> bool {
    let failed = status != 0
        || !cost.is_finite()
        || states.iter().flatten().any(|x| !x.is_finite())
        || controls.iter().flatten().any(|u| !u.is_finite());
    *invalid_count = if failed || cost > 1e6 {
        invalid_count.saturating_add(1)
    } else {
        0
    };
    failed
}

impl LateralPlanner {
    pub fn load(
        vehicle: Vehicle,
        directory: &Path,
        parameters: &mut impl Parameters,
    ) -> Result<Self, Error> {
        let factor1 = vehicle.wheelbase - vehicle.center_to_front;
        let factor2 = divide(
            vehicle.center_to_front * vehicle.mass,
            vehicle.wheelbase * vehicle.tire_stiffness_rear,
        )?;
        let path_offset = f64::from(parameters.integer("PathOffset")?) * 0.01;
        let mut mpc = LateralMpc::load(directory)?;
        mpc.reset([0.; 4])?;
        Ok(Self {
            geometry: openpilot_control_policy::geometry::LateralGeometry::new(
                vehicle.wheelbase,
                vehicle.center_to_front,
                vehicle.tire_stiffness_front,
                vehicle.tire_stiffness_rear,
            ),
            mass: vehicle.mass,
            factor1,
            factor2,
            last_warning: 0.,
            invalid_count: 0,
            path: [[0.; 3]; 33],
            planned_speed: [0.; 33],
            ego_speed: 1.,
            lane: LanePlanner::default(),
            params_countdown: 0,
            lanes_active: false,
            path_offset,
            yaw: [0.; 33],
            yaw_rate: [0.; 33],
            times: (0..33).map(f64::from).collect(),
            y: [0.; 33],
            mpc,
            initial: [0.; 4],
            curve_speed: 0.,
            weights: LATERAL_MPC_WEIGHTS,
        })
    }

    pub(crate) fn interrupt_model(&mut self) {
        self.lanes_active = false;
        self.lane.clear_observation();
    }

    pub fn update(
        &mut self,
        input: Input<'_>,
        parameters: &mut impl Parameters,
        clock: &mut impl FnMut() -> f64,
    ) -> Result<bool, Error> {
        if self.geometry.update(input.center_to_front_ratio) {
            self.factor1 = self.geometry.wheelbase - self.geometry.center_to_front;
            self.factor2 = divide(
                self.geometry.center_to_front * self.mass,
                self.geometry.wheelbase * self.geometry.stiffness_rear,
            )?;
        }
        refresh_periodic_params(&mut self.params_countdown, &mut self.path_offset, parameters)?;
        let speed = maximum(input.car.v_ego, 1.);
        self.ego_speed = speed;
        self.curve_speed = input.curve_speed;
        let model = input.model;
        if model.orientation.x.len() != 33 || model.position.t.len() != 33 {
            self.interrupt_model();
            return Err(Error::Contract("lateral model trajectory dimensions"));
        }
        self.path = columns(&model.position)?;
        self.times.clone_from(&model.position.t);
        self.yaw = array(&model.orientation.z)?;
        self.yaw_rate = array(&model.orientation_rate.z)?;
        self.planned_speed = columns(&model.velocity)?
            .map(|[x, y, z]| clip((x * x + y * y + z * z).sqrt(), 1., f64::INFINITY));
        self.ego_speed = self.planned_speed[0];
        self.lane.parse_model(model)?;
        self.lane.lane_change_multiplier = if model.meta.desire != Desire::None || input.atc_active
        {
            0.
        } else {
            1.
        };
        self.lane.side_widths = [model.meta.lane_width_left, model.meta.lane_width_right];
        self.lane.update_lane_geometry(speed)?;
        for point in &mut self.path {
            point[1] += self.path_offset;
        }
        self.lane
            .apply_min_distance_clamp(&mut self.path, speed, parameters)?;
        self.lanes_active = false;
        self.mpc.set_weights(self.weights)?;
        self.y = self.path.map(|row| row[1]);
        let params = self.planned_speed.map(|speed| {
            [
                speed,
                clip(
                    self.factor1 - (self.factor2 * speed.powi(2)),
                    0.,
                    f64::INFINITY,
                ),
            ]
        });
        self.mpc.run(LateralInput {
            initial: self.initial,
            parameters: &params,
            y: &self.y,
            heading: &self.yaw,
            yaw_rate: &self.yaw_rate,
        })?;
        // reset() clears cost and status. Count the actual solve first.
        let failed = record_solution(
            &mut self.invalid_count,
            self.mpc.status,
            self.mpc.cost,
            &self.mpc.x,
            &self.mpc.u,
        );
        let now = clock();
        let mut warning = false;
        if failed {
            self.initial = [0.; 4];
            self.mpc.reset(self.initial)?;
            let yaw_rate = input.curvature * self.ego_speed;
            if yaw_rate.is_finite() {
                self.initial[3] = yaw_rate;
            }
            if now > self.last_warning + 5. {
                self.last_warning = now;
                warning = true;
            }
        } else {
            self.initial[3] = interp(
                0.05,
                self.times
                    .get(..33)
                    .ok_or(Error::Contract("short lateral time trajectory"))?,
                &self.mpc.x.map(|row| row[3]),
            )?;
        }
        Ok(warning)
    }
}

#[cfg(test)]
mod tests {
    use super::{
        output::format_debug_text, record_solution, refresh_periodic_params, LanePlanner,
        Parameters, Error, LATERAL_MPC_WEIGHTS,
    };

    #[test]
    fn solver_failures_count_before_reset_and_a_healthy_solve_recovers() {
        let mut count = 0;
        let states = [[0.; 4]];
        let controls = [[0.]];
        assert!(record_solution(&mut count, 4, 0., &states, &controls));
        assert_eq!(count, 1);
        assert!(record_solution(&mut count, 3, 0., &states, &controls));
        assert_eq!(count, 2);
        assert!(!record_solution(&mut count, 0, 1e6, &states, &controls));
        assert_eq!(count, 0);
        let costly = 1e6 + 1.;
        assert!(!record_solution(&mut count, 0, costly, &states, &controls));
        assert_eq!(count, 1);
    }

    #[test]
    fn nonfinite_heading_control_or_cost_also_requires_reset() {
        let mut count = 0;
        let mut states = [[0.; 4]];
        let controls = [[0.]];
        states[0][2] = f64::NAN;
        assert!(record_solution(&mut count, 0, 0., &states, &controls));
        states[0][2] = 0.;
        let bad = [[f64::INFINITY]];
        assert!(record_solution(&mut count, 0, 0., &states, &bad));
        let cost = f64::NAN;
        assert!(record_solution(&mut count, 0, cost, &states, &controls));
        assert_eq!(count, 3);
    }

    #[test]
    fn lateral_mpc_weights_match_python_and_refresh_ignores_removed_legacy_keys() {
        struct PathOffsetOnly(i32);
        impl Parameters for PathOffsetOnly {
            fn integer(&mut self, key: &'static str) -> Result<i32, Error> {
                assert_eq!(key, "PathOffset");
                Ok(self.0)
            }
            fn float(&mut self, key: &'static str) -> Result<f64, Error> {
                panic!("legacy float param {key} must not be read");
            }
        }
        assert_eq!(LATERAL_MPC_WEIGHTS, [2.0, 0.07, 1.0, 0.01, 7.0]);
        let mut countdown = 0;
        let mut path_offset = 0.0;
        let mut params = PathOffsetOnly(15);
        refresh_periodic_params(&mut countdown, &mut path_offset, &mut params).unwrap();
        assert_eq!(countdown, 10);
        assert!((path_offset - 0.15).abs() < 1e-12);
    }

    #[test]
    fn lateral_debug_text_matches_python_format_with_and_without_clamp() {
        let mut lane = LanePlanner::default();
        lane.side_widths = [3.4, 3.6];
        lane.lane_width = 3.2;
        assert_eq!(format_debug_text(&lane), "3.4m | 3.2m | 3.6m");
        lane.clamp_max_correction = 0.12;
        lane.clamp_sides = "L".into();
        assert_eq!(format_debug_text(&lane), "3.4m | 3.2m | 3.6m | clamp=L12cm");
    }
}
