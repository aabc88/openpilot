use crate::{
    buckets::Buckets,
    history::{History, Input},
    random::RandomState,
    Error, Fit,
};
use openpilot_runtime_core::filters::FirstOrderFilter;

pub const MIN_FILTER_DECAY: f64 = 50.;
pub const MAX_FILTER_DECAY: f64 = 250.;
pub const LAT_ACC_THRESHOLD: f64 = 1.;

#[derive(Clone, Debug, PartialEq)]
pub struct Identity {
    pub fingerprint: String,
    pub tuning: u16,
    pub torque: Option<[f64; 2]>,
}
#[derive(Clone, Debug)]
pub struct Car {
    pub identity: Identity,
    pub allowed_brand: bool,
}
#[derive(Debug)]
pub struct Packet {
    pub raw: [f64; 3],
    pub filtered: [f64; 3],
    pub live_valid: bool,
    pub use_params: bool,
    pub points: Option<Vec<[f64; 3]>>,
    pub count: usize,
    pub percent: i8,
    pub decay: f64,
    pub resets: f64,
}
pub struct Estimator {
    pub car: Car,
    pub buckets: Buckets,
    pub history: History,
    pub decay: f64,
    pub resets: f64,
    pub all_points: Vec<[f64; 2]>,
    pub filters: [FirstOrderFilter; 3],
    decimated: bool,
    track_all: bool,
    bounds: [[f64; 2]; 2],
    random: RandomState,
}
impl Estimator {
    pub fn new(car: Car, mode: (bool, bool), random: RandomState) -> Self {
        let (decimated, track_all) = mode;
        let [friction, factor] = car.identity.torque.unwrap_or([0.; 2]);
        let sanity = if decimated { [0.5, 0.8] } else { [0.3, 0.5] };
        Self {
            car,
            buckets: Buckets::new(decimated),
            history: History::default(),
            decay: MIN_FILTER_DECAY,
            resets: 1.,
            all_points: Vec::new(),
            filters: [factor, 0., friction]
                .map(|x| FirstOrderFilter::new(x, MIN_FILTER_DECAY, 0.05, true)),
            decimated,
            track_all,
            bounds: [
                [(1. - sanity[0]) * factor, (1. + sanity[0]) * factor],
                [(1. - sanity[1]) * friction, (1. + sanity[1]) * friction],
            ],
            random,
        }
    }
    pub fn bounds(&self) -> [[f64; 2]; 2] {
        self.bounds
    }
    pub fn reset(&mut self) {
        self.resets += 1.;
        self.decay = MIN_FILTER_DECAY;
        self.buckets = Buckets::new(self.decimated);
        self.history.clear_samples();
        self.all_points.clear();
    }
    pub fn handle(&mut self, input: Input) -> Result<Option<[f64; 2]>, Error> {
        let point = self.history.handle(input)?;
        if let Some([x, y]) = point {
            if y.abs() <= LAT_ACC_THRESHOLD {
                self.buckets.add(x, y);
            }
            if self.track_all {
                self.all_points.push([x, y]);
            }
        }
        Ok(point)
    }
    pub fn message(&mut self, fit: &mut impl Fit, points: bool) -> Result<Packet, Error> {
        let mut raw = [0.; 3];
        let mut live_valid = false;
        if self.buckets.calculable() {
            raw = fit.estimate(&self.buckets.sample(&mut self.random)?)?;
            if self.buckets.valid() {
                if raw.iter().any(|v| !v.is_finite()) {
                    self.reset();
                } else {
                    live_valid = true;
                    let value = self.decay + 0.05;
                    self.decay = if value > MAX_FILTER_DECAY {
                        MAX_FILTER_DECAY
                    } else {
                        value
                    };
                    let values = [
                        clip(raw[0], self.bounds[0]),
                        raw[1],
                        clip(raw[2], self.bounds[1]),
                    ];
                    for (filter, value) in self.filters.iter_mut().zip(values) {
                        filter.update(value);
                        filter.update_alpha(self.decay);
                    }
                }
            }
        }
        Ok(Packet {
            raw,
            filtered: std::array::from_fn(|i| self.filters[i].value()),
            live_valid,
            use_params: self.car.allowed_brand && self.car.identity.torque.is_some(),
            points: points.then(|| self.buckets.points()),
            count: self.buckets.len(),
            percent: self.buckets.percent(),
            decay: self.decay,
            resets: self.resets,
        })
    }
}
fn clip(value: f64, [low, high]: [f64; 2]) -> f64 {
    if low.is_nan() || high.is_nan() {
        f64::NAN
    } else {
        value.max(low).min(high)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct StubFit([f64; 3]);
    impl Fit for StubFit {
        fn estimate(&mut self, _points: &[[f64; 3]]) -> Result<[f64; 3], Error> {
            Ok(self.0)
        }
    }

    fn torque_car() -> Car {
        Car {
            identity: Identity {
                fingerprint: "TEST_CAR".to_owned(),
                tuning: 3,
                torque: Some([0.1, 2.5]),
            },
            allowed_brand: true,
        }
    }

    fn fill_valid_decimated(estimator: &mut Estimator) {
        let centers = [-0.4, -0.25, -0.15, -0.05, 0.05, 0.15, 0.25, 0.4];
        let counts = [10, 30, 50, 50, 50, 50, 30, 330];
        for (x, count) in centers.into_iter().zip(counts) {
            for _ in 0..count {
                estimator.buckets.add(x, 0.2);
            }
        }
        assert!(estimator.buckets.valid());
    }

    #[test]
    fn non_finite_raw_estimates_trigger_reset_without_poisoning_filters() -> Result<(), Error> {
        for bad in [
            [2.5, f64::INFINITY, 0.1],
            [2.5, f64::NEG_INFINITY, 0.1],
            [f64::INFINITY, 0.0, 0.1],
            [2.5, 0.0, f64::NAN],
        ] {
            let mut estimator = Estimator::new(torque_car(), (true, false), RandomState::seeded(7));
            fill_valid_decimated(&mut estimator);

            let first = estimator.message(&mut StubFit([2.6, 0.05, 0.11]), false)?;
            assert!(first.live_valid);
            assert_eq!(estimator.resets, 1.);
            assert!(estimator.decay > MIN_FILTER_DECAY);
            let before = estimator.filters.each_ref().map(|f| f.value());

            let rejected = estimator.message(&mut StubFit(bad), false)?;
            assert!(!rejected.live_valid);
            assert_eq!(estimator.resets, 2.);
            assert_eq!(estimator.decay, MIN_FILTER_DECAY);
            assert!(estimator.buckets.is_empty());
            assert_eq!(estimator.filters.each_ref().map(|f| f.value()), before);
            assert!(estimator.filters.iter().all(|f| f.value().is_finite()));
        }
        Ok(())
    }

    #[test]
    fn finite_estimate_clips_to_bounds_and_caps_decay() -> Result<(), Error> {
        let mut estimator = Estimator::new(torque_car(), (true, false), RandomState::seeded(3));
        fill_valid_decimated(&mut estimator);
        estimator.decay = MAX_FILTER_DECAY;
        let bounds = estimator.bounds();

        let packet = estimator.message(&mut StubFit([100., 0.25, 100.]), false)?;
        assert!(packet.live_valid);
        assert_eq!(packet.decay, MAX_FILTER_DECAY);
        assert!(packet.filtered[0] <= bounds[0][1]);
        assert!(packet.filtered[2] <= bounds[1][1]);
        assert!(packet.filtered[1] > 0.);
        Ok(())
    }
}
