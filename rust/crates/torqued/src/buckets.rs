use crate::{random::RandomState, Error};
use std::collections::VecDeque;
const EDGES: [f64; 9] = [-0.5, -0.3, -0.2, -0.1, 0., 0.1, 0.2, 0.3, 0.5];
const MINIMUM: [usize; 8] = [100, 300, 500, 500, 500, 500, 300, 100];

pub struct Buckets {
    points: [VecDeque<[f64; 3]>; 8],
    decimated: bool,
}
impl Buckets {
    pub fn new(decimated: bool) -> Self {
        Self {
            points: std::array::from_fn(|_| VecDeque::new()),
            decimated,
        }
    }
    pub fn add(&mut self, x: f64, y: f64) {
        for (index, edges) in EDGES.windows(2).enumerate() {
            if x >= edges[0] && x < edges[1] {
                let bucket = &mut self.points[index];
                if bucket.len() == 1500 {
                    bucket.pop_front();
                }
                bucket.push_back([x, 1., y]);
                break;
            }
        }
    }
    pub fn counts(&self) -> [usize; 8] {
        std::array::from_fn(|i| self.points[i].len())
    }
    pub fn len(&self) -> usize {
        self.points.iter().map(VecDeque::len).sum()
    }
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
    pub fn calculable(&self) -> bool {
        self.points.iter().all(|bucket| !bucket.is_empty())
    }
    fn minimum(&self, i: usize) -> usize {
        MINIMUM[i] / if self.decimated { 10 } else { 1 }
    }
    fn total_minimum(&self) -> usize {
        if self.decimated {
            600
        } else {
            4000
        }
    }
    pub fn valid(&self) -> bool {
        self.points
            .iter()
            .enumerate()
            .all(|(i, bucket)| bucket.len() >= self.minimum(i))
            && self.len() >= self.total_minimum()
    }
    pub fn percent(&self) -> i8 {
        // All values are bounded nonnegative bucket counts, and the result is in 0..=100.
        let total = (self.len() as f64 / self.total_minimum() as f64 * 100.).min(100.);
        let individual = self
            .points
            .iter()
            .enumerate()
            .map(|(i, b)| b.len() as f64 / self.minimum(i) as f64 * 100.)
            .fold(100., f64::min);
        ((total + individual) / 2.) as i8
    }
    pub fn points(&self) -> Vec<[f64; 3]> {
        self.points.iter().flat_map(|b| b.iter().copied()).collect()
    }
    pub fn sample(&self, random: &mut RandomState) -> Result<Vec<[f64; 3]>, Error> {
        let points = self.points();
        Ok(random
            .sample_indices(points.len(), if self.decimated { 600 } else { 2000 })?
            .into_iter()
            .map(|i| points[i])
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edges_use_half_open_intervals_and_ignore_out_of_range() {
        let mut buckets = Buckets::new(false);
        for out in [-0.5001, 0.5, 0.5001, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            buckets.add(out, 0.1);
        }
        assert!(buckets.is_empty());

        for x in [-0.5, -0.3, -0.2, -0.1, 0.0, 0.1, 0.2, 0.3, 0.4999] {
            buckets.add(x, 0.1);
        }
        assert_eq!(buckets.counts(), [1, 1, 1, 1, 1, 1, 1, 2]);
        assert_eq!(buckets.len(), 9);
    }

    #[test]
    fn fifo_evicts_oldest_points_past_1500_per_bucket() {
        let mut buckets = Buckets::new(false);
        for i in 0_i32..1505 {
            buckets.add(0.05, f64::from(i) * 1e-4);
        }
        assert_eq!(buckets.counts()[4], 1500);
        assert_eq!(buckets.len(), 1500);
        let points = buckets.points();
        assert_eq!(points.len(), 1500);
        assert!((points[0][2] - 5e-4).abs() < 1e-12);
        assert!((points[1499][2] - 1504e-4).abs() < 1e-12);
    }

    #[test]
    fn calculable_valid_and_percent_require_both_bucket_and_total_minimums() {
        let centers = [-0.4, -0.25, -0.15, -0.05, 0.05, 0.15, 0.25, 0.4];

        let mut decimated = Buckets::new(true);
        assert!(!decimated.calculable());
        assert!(!decimated.valid());
        assert_eq!(decimated.percent(), 0);

        for &x in &centers[..7] {
            decimated.add(x, 0.1);
        }
        assert!(!decimated.calculable());
        decimated.add(centers[7], 0.1);
        assert!(decimated.calculable());
        assert!(!decimated.valid());

        for (&x, min) in centers.iter().zip(MINIMUM) {
            let need = min / 10 - 1;
            for _ in 0..need {
                decimated.add(x, 0.1);
            }
        }
        assert_eq!(decimated.len(), 280);
        assert!(decimated.calculable());
        assert!(!decimated.valid());
        assert!(decimated.percent() < 100);

        for _ in 0..319 {
            decimated.add(0.05, 0.1);
        }
        assert_eq!(decimated.len(), 599);
        assert!(!decimated.valid());

        decimated.add(0.05, 0.1);
        assert_eq!(decimated.len(), 600);
        assert!(decimated.valid());
        assert_eq!(decimated.percent(), 100);

        let mut full = Buckets::new(false);
        for (&x, min) in centers.iter().zip(MINIMUM) {
            for _ in 0..min {
                full.add(x, 0.1);
            }
        }
        assert_eq!(full.len(), 2800);
        assert!(full.calculable());
        assert!(!full.valid());
        for _ in 0..600 {
            full.add(0.05, 0.1);
            full.add(-0.05, 0.1);
        }
        assert_eq!(full.len(), 4000);
        assert!(full.valid());
        assert_eq!(full.percent(), 100);
    }
}
