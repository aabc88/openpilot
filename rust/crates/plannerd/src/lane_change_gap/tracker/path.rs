use super::{GapLead, Input, Plan, Reason, Tracker};
use crate::{
    lane_change_gap::{
        check_time, FAST_CONFIDENCE_RISE_S, FAST_MIN_OFFSET_M, FAST_MIN_PROGRESS_M,
        FAST_MIN_RATE_MPS,
    },
    Error,
};
use openpilot_control_policy::math::{interp, maximum, minimum};

fn valid_path(times: &[f64], path_x: &[f64], path_y: &[f64]) -> bool {
    times.len() >= 6
        && times.len() == path_x.len()
        && times.len() == path_y.len()
        && times
            .iter()
            .chain(path_x)
            .chain(path_y)
            .all(|v| v.is_finite())
        && !times.windows(2).any(|pair| pair[1] <= pair[0])
        && times[0] <= 0.1
        && times[times.len() - 1] >= 3.
}

impl Tracker {
    pub(super) fn check_path(
        &mut self,
        input: &Input<impl AsRef<[f64]>>,
        lead: GapLead,
        base: Plan,
        repeated: bool,
    ) -> Result<Plan, Error> {
        let sin = self.heading.sin();
        let cos = self.heading.cos();
        let front_y = self.ego_y + lead.distance * sin - lead.lateral * cos;
        if !repeated {
            self.history.push_back((input.now, self.ego_y, front_y));
            while self
                .history
                .front()
                .is_some_and(|sample| input.now - sample.0 > 0.5)
            {
                self.history.pop_front();
            }
        }
        let Some(&(old_t, old_y, old_front_y)) = self.history.front() else {
            return Err(Error::Contract("missing lane-change history"));
        };
        if self.history.len() < 6 || input.now - old_t < 0.25 {
            self.confirmed_since = None;
            return Ok(Plan {
                reason: Reason::ConfirmMotion,
                ..base
            });
        }
        let direction = f64::from(input.direction);
        let progress = direction * (self.ego_y - old_y);
        let rate = progress / (input.now - old_t);
        if self.fast {
            return self.fast_departure(input, direction, rate, progress, front_y, base, repeated);
        }
        if direction * self.ego_y < 0.25
            || progress < 0.10
            || rate < 0.25
            || (front_y - old_front_y).abs() > 0.10
            || input.now - self.targets_since < 0.30
        {
            self.confirmed_since = None;
            return Ok(Plan {
                reason: Reason::UnconfirmedMotion,
                ..base
            });
        }
        let times = input.path_t.as_ref();
        let path_x = input.path_x.as_ref();
        let path_y = input.path_y.as_ref();
        if !valid_path(times, path_x, path_y) {
            self.confirmed_since = None;
            return Ok(Plan {
                reason: Reason::InvalidPath,
                ..base
            });
        }
        let mut first = None;
        let mut reentry = false;
        let mut previous_y = None;
        for sample in 0..61 {
            let time = check_time(sample);
            let x = interp(time, times, path_x)?;
            let y = interp(time, times, path_y)?;
            let predicted = self.ego_y + x * sin + y * cos;
            let separation = minimum(
                direction * (predicted - front_y),
                direction * (self.ego_y - front_y) + rate * time,
            );
            let clear = separation > 2.5 + 0.2 * time;
            if first.is_none() && clear && (0.35..=2.5).contains(&time) {
                first = Some(time);
            }
            if first.is_some() && !clear {
                reentry = true;
            }
            if previous_y.is_some_and(|previous| direction * (predicted - previous) < -0.02) {
                reentry = true;
            }
            previous_y = Some(predicted);
        }
        let Some(clearance) = first else {
            self.confirmed_since = None;
            return Ok(Plan {
                reason: Reason::NoClearance,
                ..base
            });
        };
        if reentry {
            self.confirmed_since = None;
            return Ok(Plan {
                reason: Reason::PathReentry,
                ..base
            });
        }
        let confidence = minimum(
            1.,
            maximum(0., (input.now - self.targets_since - 0.30) / 0.30),
        );
        Ok(Plan {
            clearance,
            confidence,
            reason: Reason::ConfirmedDeparture,
            ..base
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn fast_departure(
        &mut self,
        input: &Input<impl AsRef<[f64]>>,
        direction: f64,
        observed_rate: f64,
        actual_progress: f64,
        front_y: f64,
        base: Plan,
        repeated: bool,
    ) -> Result<Plan, Error> {
        if direction * self.ego_y < FAST_MIN_OFFSET_M
            || actual_progress < FAST_MIN_PROGRESS_M
            || observed_rate < FAST_MIN_RATE_MPS
        {
            self.confirmed_since = None;
            return Ok(Plan {
                reason: Reason::UnconfirmedMotion,
                ..base
            });
        }
        let times = input.path_t.as_ref();
        let path_x = input.path_x.as_ref();
        let path_y = input.path_y.as_ref();
        if !valid_path(times, path_x, path_y) {
            self.confirmed_since = None;
            return Ok(Plan {
                reason: Reason::InvalidPath,
                ..base
            });
        }
        let sin = self.heading.sin();
        let cos = self.heading.cos();
        let mut first = None;
        let mut all_clear_after_first = true;
        let mut previous_y = None;
        for sample in 0..61 {
            let time = check_time(sample);
            let x = interp(time, times, path_x)?;
            let y = interp(time, times, path_y)?;
            let predicted = self.ego_y + x * sin + y * cos;
            if previous_y.is_some_and(|previous| direction * (predicted - previous) < -0.02) {
                self.confirmed_since = None;
                return Ok(Plan {
                    reason: Reason::PathReentry,
                    ..base
                });
            }
            previous_y = Some(predicted);
            let separation = minimum(
                direction * (predicted - front_y),
                direction * (self.ego_y - front_y) + observed_rate * time,
            );
            let clear = separation > 2.5 + 0.2 * time;
            if first.is_none() && clear && (0.35..=2.5).contains(&time) {
                first = Some(time);
            } else if first.is_some() && !clear {
                all_clear_after_first = false;
            }
        }
        let clearance = first.filter(|_| all_clear_after_first).unwrap_or(0.0);
        let since = match self.confirmed_since {
            Some(since) => since,
            None => {
                if !repeated {
                    self.confirmed_since = Some(input.now);
                }
                input.now
            }
        };
        let confidence = minimum(1.0, (input.now - since + 0.05) / FAST_CONFIDENCE_RISE_S);
        Ok(Plan {
            clearance,
            confidence,
            reason: if clearance > 0.0 {
                Reason::ConfirmedDeparture
            } else {
                Reason::MovingInLaneCheck
            },
            ..base
        })
    }
}
