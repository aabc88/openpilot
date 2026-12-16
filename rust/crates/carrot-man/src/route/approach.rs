//! Distance and response policy shared with ssikssik/route_speed.py.
//! Speeds here are in m/s except at the settings and route output boundaries.
use super::Point;

pub(super) const DISPLAY_M: f64 = 300.;
pub(super) const MAP_STEP_M: f64 = 10.;
// Match RouteGeometry's sub-millimetre tolerance at a window boundary.
const POSITION_EPS_M: f64 = 1e-4;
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

    pub fn has_floor(&self) -> bool {
        self.floor > 0.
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
        let start = self
            .0
            .partition_point(|&(d, _)| d < s - 40. - POSITION_EPS_M);
        let (mut net, mut before, mut after) = (0_f64, 0_f64, 0_f64);
        for &(d, turn) in &self.0[start..] {
            if d > s + 40. + POSITION_EPS_M {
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

    /// None when there is no sharp vertex. A small returned angle means
    /// opposite vertices cancel, so the native curve model keeps priority.
    pub fn junction(&self, start: f64, end: f64) -> Option<f64> {
        self.vertex_turn(start, end, end + POSITION_EPS_M)
    }

    /// True when the original polyline has a non-trivial heading change in
    /// `[start, end]`, matching `RouteGeometry.speeds`' passed-bend release.
    pub fn has_turn(&self, start: f64, end: f64) -> bool {
        let first = self.0.partition_point(|&(d, _)| d < start - POSITION_EPS_M);
        let total: f64 = self.0[first..]
            .iter()
            .take_while(|&&(d, _)| d <= end + POSITION_EPS_M)
            .map(|&(_, delta)| delta.abs())
            .sum();
        total.to_radians() > 1e-5
    }

    pub fn short_turn(&self, start: f64, centred: bool) -> f64 {
        let end = start + 40.;
        let last = if centred {
            start + 20. - POSITION_EPS_M
        } else {
            end + POSITION_EPS_M
        };
        self.vertex_turn(start, end, last).unwrap_or(0.)
    }

    // The last forward-only sample (30 m) reaches 40 m ahead. Blend
    // into centred support over one 80 m window, independently of grid phase.
    pub fn constraints(&self, last: f64, road_limit: f64) -> impl Iterator<Item = (f64, f64)> + '_ {
        self.0.iter().filter_map(move |&(d, angle)| {
            if angle.abs() <= JUNCTION_DEG || d < 20. || d >= last + 40. {
                return None;
            }
            let forward_end = 40. - MAP_STEP_M + 40.;
            let lead = 40. - 20. * ((d - forward_end) / 80.).clamp(0., 1.);
            let start = (d - lead).clamp(0., last);
            let first = self.0.partition_point(|&(s, _)| s < start - POSITION_EPS_M);
            let net: f64 = self.0[first..]
                .iter()
                .take_while(|&&(s, _)| s <= start + 40. + POSITION_EPS_M)
                .map(|&(_, turn)| turn)
                .sum();
            let turn = net.abs().min(angle * net.signum());
            if turn <= JUNCTION_DEG {
                return None;
            }
            // Geometry beyond the horizon cannot extend braking distance.
            let support = ((last + 40. - d) / 20.).min(1.);
            let k = turn.to_radians() * support.powi(2) / 40.;
            Some((start, curvature_speed(k, junction_floor(k, road_limit))))
        })
    }

    fn vertex_turn(&self, start: f64, end: f64, last: f64) -> Option<f64> {
        let first = self.0.partition_point(|&(d, _)| d < start - POSITION_EPS_M);
        let (mut net, mut left, mut right) = (0_f64, 0_f64, 0_f64);
        for &(d, delta) in &self.0[first..] {
            if d > end + POSITION_EPS_M {
                break;
            }
            net += delta;
            if d < last {
                left = left.max(-delta);
                right = right.max(delta);
            }
        }
        if left.max(right) <= JUNCTION_DEG {
            return None;
        }
        let strongest = if net < 0. { left } else { right };
        Some(strongest.min(net.abs()))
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

fn junction_floor(k: f64, road_limit: f64) -> f64 {
    road_limit * (1. - k / 0.02).max(0.)
}

pub(super) fn junction_speed(
    window: &[Point],
    forward_only: bool,
    road_limit: f64,
    confirmed: bool,
) -> f64 {
    let mid = window.len() / 2;
    let (a, b, c) = (window[0], window[mid], window[2 * mid]);
    let (mut k, angle) = chord(a, b, c);
    k = k.max(crate::geometry::curvature(a, b, c).abs());
    if forward_only && confirmed {
        // Match route_curvatures: sum absolute heading changes between
        // overlapping 20 m chords, spaced at 10 m, over this 80 m window.
        let step = mid / 4;
        let mut variation = 0.;
        let mut previous: Option<f64> = None;
        for i in (0..=2 * mid - 2 * step).step_by(step) {
            let (p, q) = (window[i], window[i + 2 * step]);
            let heading = (q.1 - p.1).atan2(q.0 - p.0);
            if let Some(last) = previous {
                let delta = heading - last;
                variation += delta.sin().atan2(delta.cos()).abs();
            }
            previous = Some(heading);
        }
        let turn = angle.max(variation);
        let weight = ((turn.to_degrees() - 45.) / 15.).clamp(0., 1.);
        k += weight * (turn / 80. - k).max(0.);
    } else if angle >= 60_f64.to_radians() {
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

    // Do not drop the entire road floor at radius 50 m on approach.
    let floor = if forward_only && confirmed {
        junction_floor(k, road_limit)
    } else {
        road_limit
    };
    curvature_speed(k, floor)
}

/// Centred 40 m circumcircle for compact multi-vertex turns where no single
/// vertex exceeds `JUNCTION_DEG` (`route_speed.py:169-182`). Requires real
/// 20 m support on both sides and fades in over 30..45 deg chord angles so
/// gentle map kinks and broad curves keep the existing estimator.
pub(super) fn compact_turn_speed(
    samples: &[Point],
    index: usize,
    half: usize,
    center: usize,
    end: usize,
    road_limit: f64,
) -> Option<f64> {
    let half_short = half / 2;
    if index < half_short || index + half_short >= samples.len() {
        return None;
    }
    let (tight, delta) = chord(
        samples[index - half_short],
        samples[index],
        samples[index + half_short],
    );
    let weight = ((delta.to_degrees() - 30.) / 15.).clamp(0., 1.);
    if weight <= 0. {
        return None;
    }
    let mut k = if end < samples.len() {
        let (a, b, c) = (samples[center - half], samples[center], samples[end]);
        let (k80, angle) = chord(a, b, c);
        let mut base = k80.max(crate::geometry::curvature(a, b, c).abs());
        if angle >= 60_f64.to_radians() {
            base = base.max(angle / 80.);
        }
        base
    } else {
        0.
    };
    k += weight * (tight - k).max(0.);
    Some(curvature_speed(k, road_limit))
}

pub(super) fn curvature_speed(k: f64, road_limit: f64) -> f64 {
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
    fn junction_requires_a_real_vertex_and_matching_net_turn() {
        assert_eq!(Turns(vec![]).junction(0., 40.), None);
        assert_eq!(
            Turns(vec![(10., 35.), (15., 35.), (20., 20.)]).junction(0., 40.),
            None
        );
        assert_eq!(
            Turns(vec![(10., 90.), (30., -90.)]).junction(0., 40.),
            Some(0.)
        );
        assert_eq!(
            Turns(vec![(10., -90.), (30., 15.)]).junction(0., 40.),
            Some(75.)
        );
        let turns = Turns(vec![(40., 90.)]);
        assert_eq!(turns.junction(0., 40. - 1e-9), Some(90.));
        assert_eq!(turns.junction(0., 39.99), None);
        assert_eq!(turns.junction(40.01, 80.), None);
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
        assert!(right.extra(60.));
        assert!(!right.extra(59.99));
        assert!(!right.extra(141.));
    }
}
