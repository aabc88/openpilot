//! Distance and response policy shared with ssikssik/route_speed.py.
//! Speeds here are in m/s except at the settings and route output boundaries.
use super::Point;

pub(super) const DISPLAY_M: f64 = 300.;
pub(super) const MAP_STEP_M: f64 = 10.;
const BASE_S: f64 = 2.;
const EXTRA_S: f64 = 2.;

pub(super) struct Approach {
    v: f64,
    a: f64,
    pub factor: f64,
    floor: f64,
}

impl Approach {
    pub fn new(speed: f64, decel: f64, factor: f64, floor_kph: f64) -> Self {
        Self {
            v: if speed.is_finite() { speed.max(0.) } else { 0. },
            a: if decel.is_finite() {
                decel.max(0.1)
            } else {
                1.5
            },
            factor: factor.max(0.01),
            floor: floor_kph.max(0.) / 3.6,
        }
    }

    pub fn horizon(&self) -> f64 {
        (self.v * (BASE_S + EXTRA_S) + self.v * self.v / (2. * self.a) + 160.)
            .clamp(DISPLAY_M, 800.)
    }

    fn target(&self, speed: f64) -> f64 {
        (speed * self.factor).max(self.floor)
    }

    pub fn ceiling(&self, speed: f64, distance: f64, extra: bool) -> f64 {
        let target = self.target(speed);
        let response =
            ((self.v - target) / self.a).clamp(0., BASE_S + if extra { EXTRA_S } else { 0. });
        // Solve d = (u² - target²)/(2a) + u*T. Limit the extra lead to
        // half the remaining distance before the original plateau.
        let reachable = |d: f64, t: f64| {
            let at = self.a * t;
            (target * target + at * at + 2. * self.a * d).sqrt() - at
        };
        let base = response.min(BASE_S);
        let near = distance - 0.5 * (distance - target * base).max(0.);
        target
            .max(reachable(distance, response))
            .max(reachable(near, base))
    }

    /// Apply the current-position constraint from RouteGeometry.speeds
    /// separately from the Gaussian apex used to plan the approach.
    pub fn limit_junction(&self, planned: f64, turns: &Turns, road_limit: f64) -> f64 {
        // A missing floor is the legacy raw left/right calibration path.
        if self.floor <= 0. {
            return planned;
        }
        const WINDOW: f64 = 40.;
        const NEAR: f64 = (WINDOW + MAP_STEP_M) / 2.;
        let ahead = &turns.0[..turns.0.partition_point(|&(d, _)| d < WINDOW)];
        let net: f64 = ahead.iter().map(|&(_, delta)| delta).sum();
        if net.abs() <= JUNCTION_DEG {
            return planned;
        }

        let mut best = planned;
        for &(distance, delta) in ahead {
            // Smooth arcs and opposite changes cannot create a junction.
            let angle = (delta * net.signum()).min(net.abs());
            if angle <= JUNCTION_DEG {
                continue;
            }
            let target = self.target(curvature_speed(angle.to_radians() / WINDOW, road_limit));
            if target >= best {
                continue;
            }
            // Use the full bound within half a window plus half a map
            // sample. Blend squared speeds over the remaining distance
            // so crossing that boundary cannot introduce a speed step.
            let weight = ((distance - NEAR) / (WINDOW - NEAR)).max(0.);
            let cap = (target * target + weight * (planned * planned - target * target)).sqrt();
            best = best.min(cap);
        }
        best
    }
}

// Only original vertices can establish a sustained bend. Sampling one
// isolated kink more densely must not qualify it for additional lead.
pub(super) struct Turns(Vec<(f64, f64)>);

impl Turns {
    pub fn new(path: &[Point], along: &[f64], entry: Option<f64>) -> Self {
        let mut turns = Vec::new();
        let mut previous = entry;
        for (i, pair) in path.windows(2).enumerate() {
            if along[i + 1] - along[i] <= 1e-6 {
                continue;
            }
            let heading = (pair[1].1 - pair[0].1).atan2(pair[1].0 - pair[0].0);
            if let Some(last) = previous {
                let delta = heading - last;
                let change = delta.sin().atan2(delta.cos()).to_degrees();
                if change.abs() > 1e-8 {
                    turns.push((along[i], change));
                }
            }
            previous = Some(heading);
        }
        Self(turns)
    }

    pub fn extra(&self, s: f64) -> bool {
        let start = self.0.partition_point(|&(d, _)| d < s - 40.);
        let (mut net, mut before, mut after) = (0_f64, 0_f64, 0_f64);
        for &(d, turn) in &self.0[start..] {
            if d >= s + 40. {
                break;
            }
            if turn.abs() >= 20. {
                return true;
            }
            net += turn;
            if d < s - 10. {
                before += turn;
            }
            if d >= s + 10. {
                after += turn;
            }
        }
        let support = (before * net.signum()).min(after * net.signum());
        net.abs() >= 20. || (net.abs() >= 6. && support >= 0.15 * net.abs())
    }

    // At a junction the Gaussian apex and the first 10 m map sample
    // that requires braking need not coincide.
    pub fn junction_ahead(&self, s: f64, end: f64) -> bool {
        let first = self.0.partition_point(|&(d, _)| d < s);
        self.0[first..]
            .iter()
            .take_while(|&&(d, _)| d < end)
            .any(|&(_, turn)| turn.abs() > JUNCTION_DEG)
    }
}

pub(super) const JUNCTION_DEG: f64 = 40.;

fn chord(a: Point, b: Point, c: Point) -> (f64, f64) {
    let u = (b.0 - a.0, b.1 - a.1);
    let v = (c.0 - b.0, c.1 - b.1);
    let cross = (u.0 * v.1 - u.1 * v.0).abs();
    let angle = cross.atan2(u.0 * v.0 + u.1 * v.1);
    let denominator = u.0.hypot(u.1) * v.0.hypot(v.1) * (c.0 - a.0).hypot(c.1 - a.1);
    let k = if denominator > 1e-6 {
        2. * cross / denominator
    } else {
        0.
    };
    (k, angle)
}

pub(super) fn junction_speed(window: &[Point], forward_only: bool, road_limit: f64) -> f64 {
    let mid = window.len() / 2;
    let (a, b, c) = (window[0], window[mid], window[2 * mid]);
    let (mut k, angle) = chord(a, b, c);
    k = k.max(crate::geometry::curvature(a, b, c).abs());
    if angle >= 60_f64.to_radians() {
        k = k.max(angle / 80.);
    }

    // Use the shorter 40 m chord only for compact turns. The same
    // 30..45 degree fade also works on a forward-only start window.
    let (tight, delta) = if forward_only {
        chord(a, window[mid / 2], b)
    } else {
        chord(window[mid / 2], b, window[mid + mid / 2])
    };
    let weight = ((delta.to_degrees() - 30.) / 15.).clamp(0., 1.);
    k += weight * (tight - k).max(0.);

    curvature_speed(k, road_limit)
}

fn curvature_speed(k: f64, road_limit: f64) -> f64 {
    // V_CURVE_LOOKUP_BP / V_CRUVE_LOOKUP_VALS in route_speed.py
    let table = [
        (0., 300.),
        (1. / 800., 150.),
        (1. / 670., 120.),
        (1. / 560., 110.),
        (1. / 440., 100.),
        (1. / 360., 90.),
        (1. / 265., 80.),
        (1. / 190., 70.),
        (1. / 135., 60.),
        (1. / 85., 50.),
        (1. / 55., 40.),
        (1. / 30., 15.),
        (1. / 25., 5.),
    ];
    let mut limit = 5.;
    for pair in table.windows(2) {
        let (x, y) = pair[0];
        let (z, w) = pair[1];
        if k <= z {
            limit = y + (k - x) / (z - x) * (w - y);
            break;
        }
    }
    if k < 0.02 {
        limit = limit.max(road_limit);
    }
    limit / 3.6
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bounded_horizon_matches_route_geometry() {
        let horizon = |v, a| Approach::new(v, a, 1., 0.).horizon();
        assert_eq!(horizon(0., 1.), 300.);
        assert_eq!(horizon(-10., 1.), 300.);
        assert_eq!(horizon(f64::INFINITY, 1.), 300.);
        assert_eq!(horizon(30., f64::NAN), 580.);
        assert_eq!(horizon(30., 0.), 800.);
        assert!((horizon(110. / 3.6, 1.5) - 593.436214).abs() < 1e-5);
    }

    #[test]
    fn factor_and_floor_apply_to_physical_target_before_braking() {
        let plan = Approach::new(110. / 3.6, 1.5, 0.8, 25.);
        let normal = Approach::new(110. / 3.6, 1.5, 1., 25.);
        for distance in [0., 10., 25., 410.] {
            assert_eq!(
                plan.ceiling(10., distance, true),
                normal.ceiling(8., distance, true)
            );
            assert_eq!(
                plan.ceiling(4., distance, true),
                normal.ceiling(4., distance, true)
            );
        }
        let cap = plan.ceiling(4., 410., true);
        assert!((cap * 3.6 - 108.908084).abs() < 1e-5);
        assert!(cap < plan.ceiling(4., 410., false));
        assert_eq!(plan.ceiling(4., 10., true), 25. / 3.6);
        let at_target = Approach::new(8., 1.5, 1., 0.);
        assert_eq!(at_target.ceiling(8., 12., true), 10.);
    }

    #[test]
    fn current_bound_needs_a_matching_sharp_vertex_and_cannot_raise_the_plan() {
        let plan = Approach::new(20., 1.5, 1.2, 15.);
        let cap = |turns| plan.limit_junction(8., &Turns(turns), 50.);
        assert_eq!(cap(vec![]), 8.);
        assert_eq!(cap(vec![(10., 90.), (30., -90.)]), 8.);
        assert_eq!(cap(vec![(10., 35.), (15., 35.), (20., 20.)]), 8.);
        assert_eq!(cap(vec![(40., 90.)]), 8.);
        assert_eq!(cap(vec![(5., 90.)]), 15. / 3.6);
        assert_eq!(plan.limit_junction(4., &Turns(vec![(5., 90.)]), 50.), 4.);
        let mut last = 8.;
        for d in (0..=400).rev() {
            let current = cap(vec![(f64::from(d) / 10., -90.)]);
            assert!(current <= last && current >= 15. / 3.6);
            assert!(last - current < 0.05);
            last = current;
        }
    }

    #[test]
    fn only_supported_turns_receive_extra_lead() {
        assert!(!Turns(vec![(95., 10.)]).extra(100.));
        assert!(!Turns(vec![(75., 8.), (125., -8.)]).extra(100.));
        assert!(Turns(vec![(75., 4.), (125., 4.)]).extra(100.));
        assert!(Turns(vec![(75., 25.), (125., -25.)]).extra(100.));
        let right = Turns::new(
            &[(0., 0.), (100., 0.), (100., 0.), (100., 20.)],
            &[0., 100., 100., 120.],
            None,
        );
        assert!(right.extra(100.));
        assert!(!right.extra(60.));
        assert!(!right.extra(141.));
    }
}
