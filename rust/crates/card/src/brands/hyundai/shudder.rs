//! EV4, 100 Hz. See opendbc/car/hyundai/shudder_damping.py.
use super::Error;
use openpilot_control_policy::math::interp;
use std::collections::VecDeque;

const DT: f64 = 0.01;
const FULL: f64 = 250.;

#[derive(Default)]
pub struct Smoother(Option<f64>);
impl Smoother {
    pub fn update(&mut self, target: f64, speed: f64, active: bool) -> Result<f64, Error> {
        if !target.is_finite() || !speed.is_finite() {
            return Err(Error::Numeric);
        }
        let tau = interp(speed, &[0., 11.1, 13.9], &[0.018, 0.015, 0.])?;
        let angle = match self.0 {
            Some(previous) if active && tau > 0. => {
                previous + DT / (tau + DT) * (target - previous)
            }
            _ => target,
        };
        self.0 = Some(angle);
        Ok(angle)
    }
}

pub struct Damper {
    low: Option<f64>,
    energy: f64,
    sign: i8,
    last_flip: u64,
    flips: VecDeque<u64>,
    frame: u64,
    hold: u8,
    cap: f64,
}
impl Default for Damper {
    fn default() -> Self {
        Self {
            low: None,
            energy: 0.,
            sign: 0,
            last_flip: 0,
            flips: VecDeque::new(),
            frame: 0,
            hold: 0,
            cap: FULL,
        }
    }
}
impl Damper {
    pub fn update(&mut self, torque: f64, speed: f64, active: bool) -> Result<f64, Error> {
        if !active {
            if self.low.is_some() {
                *self = Self::default();
            }
            return Ok(FULL);
        }
        if !speed.is_finite() || !torque.is_finite() {
            return Err(Error::Numeric);
        }
        self.frame += 1;
        let low = self.low.get_or_insert(torque);
        *low += DT / (0.03 + DT) * (torque - *low);
        let high = torque - *low;
        self.energy += DT / (0.10 + DT) * (high * high - self.energy);
        let sign = if high > 12. {
            1
        } else if high < -12. {
            -1
        } else {
            0
        };
        if sign != 0 && self.sign != sign {
            if self.sign != 0 && (3..=8).contains(&(self.frame - self.last_flip)) {
                self.flips.push_back(self.frame);
            }
            self.last_flip = self.frame;
            self.sign = sign;
        }
        while self
            .flips
            .front()
            .is_some_and(|first| self.frame - first > 40)
        {
            self.flips.pop_front();
        }
        let threshold = if self.hold > 0 { 18. } else { 30. };
        self.hold = if self.flips.len() >= 5 && self.energy.sqrt() >= threshold {
            30
        } else {
            self.hold.saturating_sub(1)
        };
        let target = if self.hold > 0 {
            interp(speed, &[8.3, 16.7], &[150., 190.])?
        } else {
            FULL
        };
        self.cap = target.clamp(self.cap - 10., self.cap + 4.);
        Ok(self.cap)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_sustained_oscillation_reduces_cap_and_driver_resets_filter() {
        let mut damper = Damper::default();
        for i in 0..120 {
            let cap = damper
                .update(if i % 10 < 5 { 100. } else { -100. }, 4., true)
                .unwrap();
            if i < 25 {
                assert_eq!(cap, FULL);
            }
            if i > 50 {
                assert_eq!(cap, 150.);
            }
        }
        assert_eq!(damper.update(100., 4., false).unwrap(), FULL);
        for _ in 0..60 {
            assert_eq!(damper.update(110., 4., true).unwrap(), FULL);
        }
    }
}
