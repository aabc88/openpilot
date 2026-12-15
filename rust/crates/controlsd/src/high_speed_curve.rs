//! EV4 high-speed curve entry. Compare lane fits at the same road station
//! using only observations already received (controls/lib/high_speed_curve.py).
use crate::{
    inputs::{Inputs, Model},
    Error,
};
use openpilot_control_policy::drive::clip_curvature_with_limits;
use std::{collections::VecDeque, sync::OnceLock};

#[derive(Default)]
pub struct HighSpeedCurve {
    history: VecDeque<Observation>,
    stamp: f64,
    distance: f64,
    target: f64,
    since: Option<f64>,
    previous: Option<f64>,
    extra: f64,
}
struct Observation {
    distance: f64,
    speed: f64,
    k: f64,
    bends: [f64; 3],
}

fn grid(i: usize) -> f64 {
    0.1875 * (i * i) as f64
}

struct Fit {
    coefficients: [f64; 17],
    distance: f64,
}
impl Fit {
    // Orthogonalize x² against 1,x. Twice its least-squares coefficient
    // is the second derivative. A cubic x³/6 gives the effective distance.
    fn new(start: usize, end: usize) -> Self {
        let mean =
            |n: i32| (start..end).map(|i| grid(i).powi(n)).sum::<f64>() / (end - start) as f64;
        let x = mean(1);
        let xx = mean(2);
        let slope = (mean(3) - x * xx) / (xx - x * x);
        let mut coefficients = [0.; 17];
        for i in start..end {
            coefficients[i] = grid(i).powi(2) - xx - slope * (grid(i) - x);
        }
        let norm = coefficients.iter().map(|v| v * v).sum::<f64>();
        for v in &mut coefficients {
            *v *= 2. / norm;
        }
        let distance = coefficients
            .iter()
            .enumerate()
            .map(|(i, v)| v * grid(i).powi(3) / 6.)
            .sum();
        Self {
            coefficients,
            distance,
        }
    }
    fn apply(&self, y: &[f64]) -> f64 {
        self.coefficients.iter().zip(y).map(|(a, b)| a * b).sum()
    }
}
fn fits() -> &'static [Fit; 3] {
    static FITS: OnceLock<[Fit; 3]> = OnceLock::new();
    FITS.get_or_init(|| [Fit::new(0, 13), Fit::new(6, 15), Fit::new(8, 17)])
}
fn lanes(m: &Model) -> Option<[f64; 3]> {
    if !m.confident_lanes {
        return None;
    }
    let (l, r) = (&m.left_y, &m.right_y);
    for (x, y) in [(&m.lane_x, l), (&m.right_x, r)] {
        if x.len() != y.len()
            || x.len() < 17
            || !(0..17).all(|i| (x[i] - grid(i)).abs() < 0.01 && y[i].is_finite())
        {
            return None;
        }
    }
    let (mut low, mut high) = (f64::INFINITY, 0_f64);
    for i in 0..17 {
        let w = r[i] - l[i];
        low = low.min(w);
        high = high.max(w);
    }
    if low < 3. || high > 4.1 || high - low >= 0.35 || (l[0] + r[0]).abs() >= 0.8 {
        return None;
    }
    let mut out = [0.; 3];
    for (v, f) in out.iter_mut().zip(fits()) {
        let (a, b) = (f.apply(l), f.apply(r));
        if (a - b).abs() >= 0.00045 {
            return None;
        }
        *v = (a + b) * 0.5;
    }
    Some(out)
}
impl HighSpeedCurve {
    fn clear(&mut self) {
        self.history.clear();
        self.distance = 0.;
        self.since = None;
        self.target = 0.;
    }
    fn target(&self, v: f64, k: f64, age: f64) -> f64 {
        let h = &self.history;
        let v2 = v * v;
        if h.len() < 8 || !(0.18..1.9).contains(&(k.abs() * v2)) {
            return 0.;
        }
        let sign = k.signum();
        let old = sign * h[h.len() - 7].k;
        let growth = k.abs() - old;
        let station = self.distance + v * age;
        if growth * v2 < 0.01 || old <= 0. || h[0].distance + fits()[2].distance > station {
            return 0.;
        }
        let mut aligned = [0.; 3];
        for (i, f) in fits().iter().enumerate() {
            let x = station - f.distance;
            let j = h.partition_point(|o| o.distance <= x);
            let a = &h[j.saturating_sub(1)];
            let b = &h[j.min(h.len() - 1)];
            let t = if b.distance > a.distance {
                (x - a.distance) / (b.distance - a.distance)
            } else {
                0.
            };
            aligned[i] = sign * (a.bends[i] + t * (b.bends[i] - a.bends[i]));
            if sign * h[h.len() - 1].bends[i] <= k.abs() + 0.08 / v2 {
                return 0.;
            }
        }
        aligned.sort_by(f64::total_cmp);
        let gap = aligned[1] - k.abs();
        if aligned[0] <= 0.
            || aligned[2] - aligned[0] > 0.00030
            || aligned[0] < k.abs() - 0.08 / v2
            || gap * v2 <= 0.035
        {
            return 0.;
        }
        sign * (0.04 / v2).min(0.08 * k.abs()).min(0.5 * gap).min(growth)
    }
    fn observe(&mut self, m: &Model, v: f64, age: f64) {
        let dt = m.eof - self.stamp;
        self.stamp = m.eof;
        let k = m.desired_curvature;
        if !(0.025..=0.09).contains(&dt) || self.history.back().is_some_and(|o| o.k * k < 0.) {
            self.clear();
        }
        let Some(bends) = lanes(m) else {
            self.clear();
            return;
        };
        if let Some(o) = self.history.back() {
            self.distance += (v + o.speed) * 0.5 * dt;
        }
        if self.history.len() == 48 {
            self.history.pop_front();
        }
        self.history.push_back(Observation {
            speed: v,
            distance: self.distance,
            k,
            bends,
        });
        let target = self.target(v, k, age);
        if target == 0. {
            self.since = None;
            self.target = 0.;
        } else if self.stamp - *self.since.get_or_insert(self.stamp) >= 0.15 {
            self.target = target;
        }
    }
    pub fn update(
        &mut self,
        s: &Inputs,
        eligible: bool,
        k: f64,
        lead: f64,
        limits: [f64; 3],
    ) -> Result<f64, Error> {
        let c = &s.car;
        let m = &s.model;
        let age = s.now - m.eof;
        let v = c.speed;
        let roll = s.live.roll;
        if !eligible
            || !s.curve_clear
            || !(80.0..=130.).contains(&(v * 3.6))
            || !c.can_valid
            || c.can_timeout
            || !c.drive
            || c.steering_pressed
            || c.brake
            || c.blinker
            || m.maneuver
            || m.lane_change
            || m.eof <= 0.
            || !(0.0..0.15).contains(&age)
            || ![m.desired_curvature, k, lead, roll]
                .iter()
                .all(|x| x.is_finite())
        {
            self.clear();
            self.stamp = 0.;
            self.previous = None;
            self.extra = 0.;
            return Ok(0.);
        }
        if self.stamp != m.eof {
            self.observe(m, v, age);
        }
        let base = k + lead;
        self.extra = if let Some(prev) = self
            .previous
            .filter(|_| k * lead > 0. && m.desired_curvature * k > 0.)
        {
            let sign = k.signum();
            let headroom = (0.35 * k.abs()).min(0.01) - lead.abs();
            let step = 0.002 / (v * v);
            let last = sign * self.extra;
            let amount = (sign * self.target)
                .max(0.)
                .clamp(last - step, last + step)
                .min(headroom)
                .min(0.04 / (v * v))
                .max(0.);
            let (bounded, _) =
                clip_curvature_with_limits(v, prev, base + sign * amount, roll, limits)?;
            sign * amount.min(sign * (bounded - base)).max(0.)
        } else {
            0.
        };
        self.previous = Some(base + self.extra);
        Ok(self.extra)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const LIMITS: [f64; 3] = [4.5, 3., 5.];

    // Same cubic lane profiles, sample grid and 20 Hz / 100 Hz clocks as
    // openpilot/selfdrive/controls/tests/test_high_speed_curve.py::drive.
    fn drive(side: f64) -> (HighSpeedCurve, Inputs) {
        let mut seq = HighSpeedCurve::default();
        let mut s = Inputs::default();
        s.car.speed = 27.;
        s.car.drive = true;
        s.car.can_valid = true;
        s.curve_clear = true;
        s.model.confident_lanes = true;
        s.model.lane_x = (0..17).map(grid).collect();
        s.model.right_x = s.model.lane_x.clone();
        for i in 0..48 {
            let k = 0.00025 + 0.000012 * 27. * i as f64 * 0.05;
            let m = &mut s.model;
            m.eof = (10_000_000_000u64 + i as u64 * 50_000_000) as f64 * 1e-9;
            m.desired_curvature = side * (k - 0.00010);
            let lane = |offset: f64| {
                m.lane_x
                    .iter()
                    .map(|x| side * (0.5 * k * x * x + 0.000012 * x.powi(3) / 6.) + offset)
                    .collect()
            };
            m.left_y = lane(-1.75);
            m.right_y = lane(1.75);
            for j in 0..5 {
                s.now = 10.06 + i as f64 * 0.05 + j as f64 * 0.01;
                let y = side
                    * seq
                        .update(&s, true, s.model.desired_curvature, side * 0.000025, LIMITS)
                        .unwrap();
                assert!((0.0..=0.040001).contains(&(y * 729.)));
                match 5 * i + j {
                    0..120 => assert_eq!(y, 0.),
                    120 => assert!((y - 0.002 / 729.).abs() < 1e-12),
                    145 => assert!((y - 0.000049584).abs() < 1e-11),
                    239 => assert!((y - 0.04 / 729.).abs() < 1e-12),
                    _ => {}
                }
            }
        }
        (seq, s)
    }
    #[test]
    fn python_curve_reference_both_directions_and_reset() {
        for side in [-1., 1.] {
            for case in 0..10 {
                let (mut seq, mut s) = drive(side);
                match case {
                    0 => s.car.steering_pressed = true,
                    1 => s.car.blinker = true,
                    2 => s.car.brake = true,
                    3 => s.car.can_valid = false,
                    4 => s.model.lane_change = true,
                    5 => s.curve_clear = false,
                    6 => s.now += 0.2,
                    7 => s.car.drive = false,
                    8 => s.car.speed = 21.,
                    _ => s.model.maneuver = true,
                }
                assert_eq!(
                    seq.update(&s, true, s.model.desired_curvature, side * 0.000025, LIMITS)
                        .unwrap(),
                    0.
                );
                assert!(seq.history.is_empty());
            }
        }
    }
    #[test]
    fn lane_loss_drains_lead_and_reacquisition_requires_new_history() {
        for side in [-1., 1.] {
            let (mut seq, mut s) = drive(side);
            let mut previous = seq.extra.abs();
            for i in 0..25 {
                if i % 5 == 0 {
                    s.model.eof += 0.05;
                    s.model.confident_lanes = i >= 20;
                }
                s.now += 0.01;
                let added = side
                    * seq
                        .update(&s, true, s.model.desired_curvature, side * 0.000025, LIMITS)
                        .unwrap();
                assert!((0.0..=previous).contains(&added));
                assert!(seq.history.len() <= 1);
                if i >= 20 {
                    assert!(added < 1e-12);
                }
                previous = added;
            }
        }
    }

    #[test]
    fn reject_unreliable_lanes_and_do_not_lead_on_unwind() {
        let (mut seq, mut s) = drive(1.);
        assert_eq!(
            seq.update(&s, true, s.model.desired_curvature, 0., LIMITS)
                .unwrap(),
            0.
        );
        s.model.right_y[2] = f64::NAN;
        assert!(lanes(&s.model).is_none());
        s.model.right_y[2] = s.model.left_y[2] + 1.;
        assert!(lanes(&s.model).is_none());
        s.model.right_x.clear();
        assert!(lanes(&s.model).is_none());
    }
}
