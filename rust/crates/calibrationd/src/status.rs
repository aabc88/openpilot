use crate::{types::INPUTS_NEEDED, Calibrator, Error, Seed, Status};

impl Calibrator {
    pub fn update_status(&mut self) -> Result<(), Error> {
        let indices = self.valid_indices();
        if indices.is_empty() {
            self.spread = vec![0.0; 3];
        } else {
            let count = f64::from(
                u32::try_from(indices.len()).map_err(|_| Error::Contract("history too long"))?,
            );
            self.rpy.fill(0.0);
            self.wide.fill(0.0);
            self.height = 0.0;
            let first = &self.rpys[usize::from(indices[0])];
            let mut maximum = first.clone();
            let mut minimum = first.clone();
            for index in indices {
                let index = usize::from(index);
                for (axis, value) in self.rpys[index].iter().copied().enumerate() {
                    self.rpy[axis] += value;
                    // NumPy reductions propagate NaNs instead of f64::min/max's single-NaN rule.
                    maximum[axis] = if value.is_nan() {
                        value
                    } else if maximum[axis].is_nan() {
                        maximum[axis]
                    } else {
                        maximum[axis].max(value)
                    };
                    minimum[axis] = if value.is_nan() {
                        value
                    } else if minimum[axis].is_nan() {
                        minimum[axis]
                    } else {
                        minimum[axis].min(value)
                    };
                }
                for axis in 0..3 {
                    self.wide[axis] += self.wides[index][axis];
                }
                self.height += self.heights[index];
            }
            self.rpy.iter_mut().for_each(|value| *value /= count);
            self.wide.iter_mut().for_each(|value| *value /= count);
            self.height /= count;
            self.spread = maximum
                .iter()
                .zip(minimum)
                .map(|(max, min)| (max - min).abs())
                .collect();
        }
        self.status = if self.valid_blocks < INPUTS_NEEDED {
            if self.status == Status::Recalibrating {
                Status::Recalibrating
            } else {
                Status::Uncalibrated
            }
        } else if self.limits.valid(&self.rpy)? {
            Status::Calibrated
        } else {
            Status::Invalid
        };
        let pitch_spread = *self
            .spread
            .get(1)
            .ok_or(Error::Contract("pitch spread missing"))?;
        let spread_high = pitch_spread > 4.0_f64.to_radians()
            || *self
                .spread
                .get(2)
                .ok_or(Error::Contract("yaw spread missing"))?
                > 2.0_f64.to_radians();
        if spread_high && self.status == Status::Calibrated {
            let previous = usize::from((self.block_idx + 49) % 50);
            self.reset(
                Seed {
                    rpy: self.rpys[previous].clone(),
                    valid_blocks: 1,
                    ..Seed::default()
                },
                Some(self.rpy.clone()),
            )?;
            self.status = Status::Recalibrating;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use crate::{types::BLOCK_SIZE, Calibrator, Error, Limits, Odometry, Seed, Status};

    fn straight_odometry(yaw_rad: f64) -> Odometry {
        let x = 20.0;
        Odometry {
            trans: vec![x, x * yaw_rad.tan(), 0.0],
            rot: vec![0.0, 0.0, 0.0],
            trans_std: vec![0.01, 0.01, 0.01],
            wide: vec![0.0, 0.0, 0.0],
            road: vec![0.0, 0.0, 1.22],
            road_std: vec![0.01, 0.01, 0.01],
        }
    }

    #[test]
    fn spread_too_high_transitions_to_recalibrating_and_recovers() -> Result<(), Error> {
        let mut calibrator = Calibrator::new(
            Limits::standard(),
            Seed {
                rpy: vec![0.0, 0.0, 0.0],
                valid_blocks: 5,
                ..Seed::default()
            },
        )?;
        assert_eq!(calibrator.status, Status::Calibrated);

        // Shift yaw by 2.5 deg (> 2.0 deg spread threshold, within YAW_LIMITS) for one full block.
        calibrator.v_ego = 20.0;
        let shift = 2.5_f64.to_radians();
        let shifted = straight_odometry(shift);
        for _ in 0..(usize::from(BLOCK_SIZE) - 1) {
            calibrator.update(&shifted)?;
            assert_eq!(calibrator.status, Status::Calibrated);
        }
        calibrator.update(&shifted)?;
        assert_eq!(calibrator.status, Status::Recalibrating);
        assert_eq!(calibrator.valid_blocks, 1);
        assert_eq!(calibrator.old_weight, 1.0);
        assert!((calibrator.rpy[2] - shift).abs() < 1e-6);

        // Subsequent updates keep Status::Recalibrating until 5 new blocks complete.
        calibrator.v_ego = 20.0;
        let steady = straight_odometry(0.0);
        calibrator.update(&steady)?;
        assert_eq!(calibrator.status, Status::Recalibrating);
        assert!((calibrator.old_weight - 0.9).abs() < 1e-12);

        for _ in 1..(5 * usize::from(BLOCK_SIZE) - 1) {
            calibrator.update(&steady)?;
            assert_eq!(calibrator.status, Status::Recalibrating);
        }
        calibrator.update(&steady)?;
        assert_eq!(calibrator.status, Status::Calibrated);
        assert_eq!(calibrator.valid_blocks, 5);
        Ok(())
    }

    #[test]
    fn pitch_spread_above_four_degrees_triggers_recalibration() -> Result<(), Error> {
        let mut calibrator = Calibrator::new(
            Limits::standard(),
            Seed {
                rpy: vec![0.0, 0.0, 0.0],
                valid_blocks: 5,
                ..Seed::default()
            },
        )?;
        assert_eq!(calibrator.status, Status::Calibrated);

        let pitch_shift = 5.0_f64.to_radians();
        calibrator.rpys[0] = vec![0.0, pitch_shift, 0.0];
        calibrator.block_idx = 1;
        calibrator.update_status()?;

        assert_eq!(calibrator.status, Status::Recalibrating);
        assert_eq!(calibrator.valid_blocks, 1);
        assert_eq!(calibrator.old_weight, 1.0);
        assert!((calibrator.rpy[1] - pitch_shift).abs() < 1e-12);
        Ok(())
    }
}
