//! Port of openpilot/tools/joystick/joystickd.py; original MIT license applies.
use crate::Error;
use openpilot_control_policy::{
    math::{clip, maximum},
    vehicle::{Physical, VehicleModel},
};
use serde::{Deserialize, Serialize};

#[derive(Clone, Deserialize)]
pub struct Config {
    pub physical: Physical,
    pub stopping_speed: f64,
    pub openpilot_longitudinal: bool,
    pub pcm_cruise: bool,
}

#[derive(Default, Deserialize)]
#[serde(default)]
pub struct Input {
    pub enabled: bool,
    pub active: bool,
    pub steer_fault_temporary: bool,
    pub steer_fault_permanent: bool,
    pub override_longitudinal: bool,
    pub cruise_enabled: bool,
    pub speed: f64,
    pub steering_angle: f64,
    pub roll: f64,
    pub angle_offset: f64,
    pub frame: i64,
    pub joystick_frame: i64,
    pub axes: Vec<f64>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum LongState {
    #[default]
    Off,
    Pid,
    Stopping,
}

#[derive(Default)]
pub struct Command {
    pub enabled: bool,
    pub lat_active: bool,
    pub long_active: bool,
    pub cancel: bool,
    pub resume: bool,
    pub long_state: LongState,
    pub accel: f32,
    pub torque: f32,
    pub steering_angle: f32,
    pub curvature: f32,
}

pub struct Controller {
    config: Config,
    vehicle: VehicleModel,
}

impl Controller {
    pub fn new(config: Config) -> Self {
        let vehicle = VehicleModel::new(config.physical.clone());
        Self { config, vehicle }
    }

    pub fn control(&self, input: &Input) -> Result<Command, Error> {
        let mut command = Command {
            enabled: input.enabled,
            lat_active: input.active
                && !input.steer_fault_temporary
                && !input.steer_fault_permanent,
            long_active: input.enabled
                && !input.override_longitudinal
                && self.config.openpilot_longitudinal,
            cancel: input.cruise_enabled && (!input.enabled || !self.config.pcm_cruise),
            ..Command::default()
        };
        let axes = match input.axes.as_slice() {
            [gas, steer, ..]
                if input.joystick_frame > 0
                    && (0..=20).contains(&input.frame.saturating_sub(input.joystick_frame))
                    && gas.is_finite()
                    && steer.is_finite() =>
            {
                [*gas, *steer]
            }
            _ => [0.0; 2],
        };
        if command.long_active {
            let axis = axes[0];
            // Cereal Float32 assignments round before later source calculations.
            command.accel = (4.0 * clip(axis, -1.0, 1.0)) as f32;
            command.long_state = if input.speed > self.config.stopping_speed {
                LongState::Pid
            } else {
                LongState::Stopping
            };
            command.resume = command.accel > 0.0;
        }
        if command.lat_active {
            let max_curvature = 3.0 / maximum(input.speed.powi(2), 5.0);
            let max_angle = self
                .vehicle
                .steer(max_curvature, input.speed, input.roll)?
                .to_degrees();
            let axis = axes[1];
            command.torque = clip(axis, -1.0, 1.0) as f32;
            command.steering_angle = (f64::from(command.torque) * max_angle) as f32;
            command.curvature = (f64::from(command.torque) * -max_curvature) as f32;
        }
        Ok(command)
    }

    // Source publishes carControl before calculating measured curvature, which can fail.
    pub fn curvature(&self, input: &Input) -> Result<f32, Error> {
        Ok(-self.vehicle.curvature(
            (input.steering_angle - input.angle_offset).to_radians(),
            input.speed,
            input.roll,
        )? as f32)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bad_or_expired_axes_clear_both_requests() -> Result<(), Error> {
        let controller = Controller::new(Config {
            physical: Physical {
                mass: 1500.0,
                inertia: 2500.0,
                wheelbase: 2.7,
                center_front: 1.2,
                rear_ratio: 0.0,
                stiffness_front: 90000.0,
                stiffness_rear: 95000.0,
                steer_ratio: 15.0,
            },
            stopping_speed: 0.5,
            openpilot_longitudinal: true,
            pcm_cruise: true,
        });
        let mut input = Input {
            enabled: true,
            active: true,
            speed: 15.0,
            frame: 30,
            joystick_frame: 10,
            axes: vec![0.25, -0.5],
            ..Input::default()
        };
        let fresh = controller.control(&input)?;
        assert_eq!((fresh.accel, fresh.torque, fresh.resume), (1.0, -0.5, true));
        for (frame, axes) in [
            (9, vec![1.0, 1.0]),
            (31, vec![1.0, 1.0]),
            (0, vec![1.0, 1.0]),
            (30, vec![1.0]),
            (30, vec![f64::NAN, 1.0]),
            (30, vec![1.0, f64::INFINITY]),
        ] {
            input.joystick_frame = frame;
            input.axes = axes;
            let c = controller.control(&input)?;
            assert_eq!(
                (c.accel, c.torque, c.curvature, c.steering_angle, c.resume),
                (0.0, 0.0, 0.0, 0.0, false)
            );
        }
        Ok(())
    }
}
