use crate::{
    interpolation::{engagement_times, interp},
    Error,
};
use openpilot_calibrationd::orientation::rotation;
use std::collections::VecDeque;

#[derive(Clone, Debug)]
pub enum Input {
    Control {
        time: f64,
        active: bool,
    },
    Output {
        time: f64,
        torque: f64,
    },
    State {
        time: f64,
        speed: f64,
        pressed: bool,
    },
    Calibration(Vec<f64>),
    Delay(f64),
    Pose {
        time: f64,
        roll: f64,
        angular: [f64; 3],
        valid: bool,
    },
}
#[derive(Default)]
struct Samples(VecDeque<[f64; 3]>);
impl Samples {
    fn push(&mut self, row: [f64; 3]) {
        if self.0.len() == 100 {
            self.0.pop_front();
        }
        self.0.push_back(row);
    }
    fn at(&self, query: &[f64], column: usize) -> Result<Vec<f64>, Error> {
        interp(
            query,
            &self.0.iter().map(|row| row[0]).collect::<Vec<_>>(),
            &self.0.iter().map(|row| row[column]).collect::<Vec<_>>(),
        )
    }
}
pub struct History {
    control: Samples,
    output: Samples,
    state: Samples,
    pub lag: f64,
    device_from_calib: [[f64; 3]; 3],
}
impl Default for History {
    fn default() -> Self {
        Self {
            control: Samples::default(),
            output: Samples::default(),
            state: Samples::default(),
            lag: 0.,
            device_from_calib: rotation([0.; 3]),
        }
    }
}
impl History {
    pub fn clear_samples(&mut self) {
        self.control = Samples::default();
        self.output = Samples::default();
        self.state = Samples::default();
    }
    pub fn handle(&mut self, input: Input) -> Result<Option<[f64; 2]>, Error> {
        match input {
            Input::Control { time, active } => {
                self.control.push([time + self.lag, f64::from(active), 0.])
            }
            Input::Output { time, torque } => self.output.push([time + self.lag, -torque, 0.]),
            Input::State {
                time,
                speed,
                pressed,
            } => self
                .state
                .push([time + self.lag, speed, f64::from(pressed)]),
            Input::Delay(lag) => self.lag = lag,
            Input::Calibration(rpy) => {
                self.device_from_calib = rotation(
                    rpy.try_into()
                        .map_err(|_| Error::Contract("calibration RPY must have three entries"))?,
                );
            }
            Input::Pose {
                time,
                roll,
                angular,
                valid,
            } => {
                if self.output.0.len() == 100 && valid {
                    let times = engagement_times(time, self.lag)?;
                    let active = self.control.at(&times, 1)?;
                    let pressed = self.state.at(&times, 2)?;
                    let speed = self.state.at(&[time], 1)?[0];
                    let steer = self.output.at(&[time], 1)?[0];
                    let yaw = self.device_from_calib[0][2] * angular[0]
                        + self.device_from_calib[1][2] * angular[1]
                        + self.device_from_calib[2][2] * angular[2];
                    let acceleration = speed * yaw - roll.sin() * 9.81;
                    if active.iter().all(|v| *v != 0.)
                        && pressed.iter().all(|v| *v == 0.)
                        && speed > 15.
                        && steer.abs() > 0.02
                    {
                        return Ok(Some([steer, acceleration]));
                    }
                }
            }
        }
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn push_sample(
        history: &mut History,
        time: f64,
        active: bool,
        speed: f64,
        pressed: bool,
        torque: f64,
    ) -> Result<(), Error> {
        history.handle(Input::Control { time, active })?;
        history.handle(Input::Output { time, torque })?;
        history.handle(Input::State {
            time,
            speed,
            pressed,
        })?;
        Ok(())
    }

    fn pose(time: f64, valid: bool) -> Input {
        Input::Pose {
            time,
            roll: 0.0,
            angular: [0.0, 0.0, 0.02],
            valid,
        }
    }

    #[test]
    fn requires_full_history_and_valid_pose_then_computes_steer_and_lat_accel() -> Result<(), Error>
    {
        let mut history = History::default();
        for i in 0_i32..99 {
            push_sample(&mut history, f64::from(i) * 0.05, true, 20.0, false, -0.25)?;
        }
        assert_eq!(history.handle(pose(4.90, true))?, None);

        push_sample(&mut history, 4.95, true, 20.0, false, -0.25)?;
        assert_eq!(history.handle(pose(4.95, false))?, None);

        let point = history
            .handle(pose(4.95, true))?
            .expect("valid point after 100 samples");
        assert!((point[0] - 0.25).abs() < 1e-12);
        assert!((point[1] - 0.4).abs() < 1e-12);

        history.clear_samples();
        assert_eq!(history.handle(pose(4.95, true))?, None);
        Ok(())
    }

    #[test]
    fn gates_speed_steer_threshold_override_engagement_and_calibration_len() -> Result<(), Error> {
        // vEgo <= 15.0 is rejected.
        let mut low_speed = History::default();
        for i in 0_i32..100 {
            push_sample(&mut low_speed, f64::from(i) * 0.05, true, 15.0, false, -0.25)?;
        }
        assert_eq!(low_speed.handle(pose(4.95, true))?, None);

        // |steer| <= 0.02 is rejected.
        let mut low_steer = History::default();
        for i in 0_i32..100 {
            push_sample(&mut low_steer, f64::from(i) * 0.05, true, 20.0, false, -0.02)?;
        }
        assert_eq!(low_steer.handle(pose(4.95, true))?, None);

        // Steering override anywhere inside the 2s engagement window is rejected.
        let mut override_hist = History::default();
        for i in 0_i32..100 {
            push_sample(
                &mut override_hist,
                f64::from(i) * 0.05,
                true,
                20.0,
                i == 70,
                -0.25,
            )?;
        }
        assert_eq!(override_hist.handle(pose(4.95, true))?, None);

        // Disengagement anywhere inside the 2s engagement window is rejected.
        let mut inactive_hist = History::default();
        for i in 0_i32..100 {
            push_sample(
                &mut inactive_hist,
                f64::from(i) * 0.05,
                !(70..=71).contains(&i),
                20.0,
                false,
                -0.25,
            )?;
        }
        assert_eq!(inactive_hist.handle(pose(4.95, true))?, None);

        // Calibration RPY with wrong length errors cleanly.
        assert!(matches!(
            inactive_hist.handle(Input::Calibration(vec![0.0, 0.0])),
            Err(Error::Contract("calibration RPY must have three entries"))
        ));
        Ok(())
    }
}
