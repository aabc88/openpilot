//! Distance-domain navigation curve speeds, ported 1:1 from
//! `openpilot/selfdrive/ssikssik/route_speed.py`.
use super::Point;

pub(super) const DISPLAY_M: f64 = 300.;
pub(super) const ROUTE_STEP_M: f64 = 10.;
pub(super) const ROUTE_RESPONSE_SECONDS: f64 = 2.0;
pub(super) const ROUTE_EXTRA_LEAD_SECONDS: f64 = 2.0;

const V_CURVE_LOOKUP_BP: [f64; 13] = [
    0.,
    1. / 800.,
    1. / 670.,
    1. / 560.,
    1. / 440.,
    1. / 360.,
    1. / 265.,
    1. / 190.,
    1. / 135.,
    1. / 85.,
    1. / 55.,
    1. / 30.,
    1. / 25.,
];
const V_CURVE_LOOKUP_VALS: [f64; 13] = [
    300., 150., 120., 110., 100., 90., 80., 70., 60., 50., 40., 15., 5.,
];

/// Bound work while covering braking distance, the lead and geometry support.
pub fn route_horizon(v_ego: f64, deceleration: f64) -> f64 {
    let v = if v_ego.is_finite() { v_ego.max(0.) } else { 0. };
    let a = if deceleration.is_finite() {
        deceleration.max(0.1)
    } else {
        1.5
    };
    let distance =
        v * (ROUTE_RESPONSE_SECONDS + ROUTE_EXTRA_LEAD_SECONDS) + v * v / (2. * a) + 160.;
    distance.clamp(DISPLAY_M, 800.)
}

/// `v² = next_v² + 2*a*distance`; past bends never remain in this table.
pub fn backward_route_speed(speeds: &[f64], step_m: f64, deceleration: f64) -> Vec<f64> {
    if speeds.is_empty() {
        return Vec::new();
    }
    let a = if deceleration.is_finite() {
        deceleration.max(0.1)
    } else {
        1.5
    };
    let mut result = speeds.to_vec();
    for i in (0..result.len().saturating_sub(1)).rev() {
        let reachable = ((result[i + 1] / 3.6).powi(2) + 2. * a * step_m).sqrt() * 3.6;
        result[i] = result[i].min(reachable);
    }
    result
}

/// Linear interpolation matching `numpy.interp` on non-decreasing `xp`,
/// including duplicate x-knots and endpoint clamping.
fn interp(x: f64, xp: &[f64], fp: &[f64]) -> f64 {
    debug_assert_eq!(xp.len(), fp.len());
    let n = xp.len();
    if n == 0 {
        return 0.;
    }
    if x.is_nan() {
        return f64::NAN;
    }
    if n == 1 || x < xp[0] {
        return fp[0];
    }
    if x >= xp[n - 1] {
        return fp[n - 1];
    }
    let idx = xp.partition_point(|&v| v <= x);
    if idx == 0 {
        return fp[0];
    }
    if idx >= n {
        return fp[n - 1];
    }
    let j = idx - 1;
    if x == xp[j] {
        return fp[j];
    }
    let t = (x - xp[j]) / (xp[j + 1] - xp[j]);
    fp[j] + t * (fp[j + 1] - fp[j])
}

/// Single step of `numpy.diff(numpy.unwrap(headings))` into `(-pi, pi]`.
fn wrap_angle_diff(dd: f64) -> f64 {
    const PI: f64 = std::f64::consts::PI;
    const TWO_PI: f64 = 2. * PI;
    if dd.abs() < PI {
        return dd;
    }
    let mut ddmod = (dd + PI).rem_euclid(TWO_PI) - PI;
    if ddmod == -PI && dd > 0. {
        ddmod = PI;
    }
    ddmod
}

fn curve_windows(count: usize) -> (Vec<usize>, Vec<usize>, Vec<usize>) {
    let m = count.saturating_sub(2);
    let mut spans = Vec::with_capacity(m);
    let mut middle = Vec::with_capacity(m);
    let mut end = Vec::with_capacity(m);
    for i in 0..m {
        let span = 4.min((count - 1 - i) / 2);
        spans.push(span);
        middle.push(i + span);
        end.push(i + 2 * span);
    }
    (spans, middle, end)
}

/// Forward 80 m curvature, with bounded relaxation of isolated small kinks.
///
/// Full 160 m forward context must support relaxation, with the local bend
/// concentrated in 30 m. Absolute heading variation avoids cancelling S bends;
/// 20 degrees of total turn disables relaxation. Never halve a curvature more
/// than once. Sparse map vertices are not proof of road error.
/// The forward window releases a bend once it is behind the current position.
pub fn route_curvatures(points: &[Point]) -> Vec<f64> {
    let n = points.len();
    if n < 3 {
        return Vec::new();
    }
    let (half_span, middle, end) = curve_windows(n);
    let m = n - 2;
    let mut raw = Vec::with_capacity(m);
    let mut chord_angles = Vec::with_capacity(m);
    for i in 0..m {
        let p0 = points[i];
        let pm = points[middle[i]];
        let pe = points[end[i]];
        let v1 = (pm.0 - p0.0, pm.1 - p0.1);
        let v2 = (pe.0 - pm.0, pe.1 - pm.1);
        let cross = v1.0 * v2.1 - v1.1 * v2.0;
        let len1 = v1.0.hypot(v1.1);
        let len2 = v2.0.hypot(v2.1);
        let denominator = len1 * len2 * (v1.0 + v2.0).hypot(v1.1 + v2.1);
        let mut r = if denominator > 1e-6 {
            2. * cross.abs() / denominator
        } else {
            0.
        };
        // Unequal chords at sharp corners made the previous estimate conservative.
        // Keep that bound; only the explicitly qualified gentle-kink path may relax it.
        let old_denominator = len1 * len1 * len2;
        if old_denominator > 1e-6 {
            r = r.max(cross.abs() / old_denominator);
        }
        raw.push(r);
        chord_angles.push(cross.atan2(v1.0 * v2.0 + v1.1 * v2.1).abs());
    }
    let mut heading = Vec::with_capacity(m);
    for i in 0..m {
        heading.push((points[i + 2].1 - points[i].1).atan2(points[i + 2].0 - points[i].0));
    }
    let mut variation = vec![0.; m];
    for i in 1..m {
        variation[i] = variation[i - 1] + wrap_angle_diff(heading[i] - heading[i - 1]).abs();
    }
    let mut result = raw.clone();
    let supported = n.saturating_sub(16);
    let rad_20 = 20_f64.to_radians();
    let rad_10 = 10_f64.to_radians();
    let rad_60 = 60_f64.to_radians();
    for i in 0..supported {
        let turn = variation[14 + i] - variation[i];
        let mut weight = ((rad_20 - turn) / rad_10).clamp(0., 1.);
        // A sustained gentle arc must not be mistaken for one sparse angular vertex,
        // especially as the route sender trims already-travelled coordinates.
        let local = variation[6 + i] - variation[i];
        let mut concentrated = f64::NEG_INFINITY;
        for j in 0..4 {
            let swing = variation[i + j + 3] - variation[i + j];
            if swing > concentrated {
                concentrated = swing;
            }
        }
        if concentrated < 0.85 * local {
            weight = 0.;
        }
        let relaxed = (raw[i] * 0.5).max(raw[i].min(turn / 140.));
        result[i] = raw[i] + weight * (relaxed - raw[i]);
    }
    // A reversal can have collinear endpoints (zero cross product), yet is a
    // genuine U-turn. Do not let either estimator turn it into a straight.
    for i in 0..m {
        let local_turn = (variation[end[i] - 2] - variation[i]).max(chord_angles[i]);
        if local_turn >= rad_60 {
            result[i] = raw[i].max(local_turn / (2. * half_span[i] as f64 * ROUTE_STEP_M));
        }
    }
    result
}

/// Cache the received lon/lat polyline, not a resampled whole-trip speed map.
#[derive(Clone, Debug)]
pub(crate) struct RouteGeometry {
    coordinates: Vec<Point>,
    origin: Point,
    scale: Point,
    xy: Vec<Point>,
    distance: Vec<f64>,
    turn_at: Vec<f64>,
    turn_sum: Vec<f64>,
    signed_turn_sum: Vec<f64>,
    sharp_turns: Vec<f64>,
}

impl RouteGeometry {
    pub fn new(coordinates: &[Point]) -> Option<Self> {
        if coordinates.len() < 2
            || !coordinates
                .iter()
                .all(|&(lon, lat)| lon.is_finite() && lat.is_finite())
        {
            return None;
        }
        let origin = coordinates[0];
        let scale = (
            40_008_000. / 360. * origin.1.to_radians().cos(),
            40_008_000. / 360.,
        );
        let xy: Vec<Point> = coordinates
            .iter()
            .map(|&(lon, lat)| ((lon - origin.0) * scale.0, (lat - origin.1) * scale.1))
            .collect();
        let mut distance = Vec::with_capacity(xy.len());
        distance.push(0.);
        let mut valid = Vec::new();
        for (i, pair) in xy.windows(2).enumerate() {
            let length = (pair[1].0 - pair[0].0).hypot(pair[1].1 - pair[0].1);
            let next = *distance.last().unwrap_or(&0.) + length;
            distance.push(next);
            if length > 1e-6 {
                valid.push(i);
            }
        }
        let mut turn_at = Vec::new();
        let mut turn_sum = vec![0.];
        let mut signed_turn_sum = vec![0.];
        let mut sharp_turns = Vec::new();
        if valid.len() >= 2 {
            let headings: Vec<f64> = valid
                .iter()
                .map(|&k| (xy[k + 1].1 - xy[k].1).atan2(xy[k + 1].0 - xy[k].0))
                .collect();
            let rad_20 = 20_f64.to_radians();
            turn_at.reserve(valid.len() - 1);
            turn_sum.reserve(valid.len() - 1);
            signed_turn_sum.reserve(valid.len() - 1);
            for k in 0..valid.len() - 1 {
                let at = distance[valid[k + 1]];
                let change = wrap_angle_diff(headings[k + 1] - headings[k]);
                turn_at.push(at);
                let abs_next = *turn_sum.last().unwrap_or(&0.) + change.abs();
                turn_sum.push(abs_next);
                let signed_next = *signed_turn_sum.last().unwrap_or(&0.) + change;
                signed_turn_sum.push(signed_next);
                if change.abs() >= rad_20 {
                    sharp_turns.push(at);
                }
            }
        }
        Some(Self {
            coordinates: coordinates.to_vec(),
            origin,
            scale,
            xy,
            distance,
            turn_at,
            turn_sum,
            signed_turn_sum,
            sharp_turns,
        })
    }

    pub fn coordinates(&self) -> &[Point] {
        &self.coordinates
    }

    fn interp_xy(&self, s: f64) -> Point {
        let n = self.distance.len();
        if n == 0 {
            return (0., 0.);
        }
        if n == 1 || s < self.distance[0] {
            return self.xy[0];
        }
        if s >= self.distance[n - 1] {
            return self.xy[n - 1];
        }
        let idx = self.distance.partition_point(|&d| d <= s);
        if idx == 0 {
            return self.xy[0];
        }
        if idx >= n {
            return self.xy[n - 1];
        }
        let j = idx - 1;
        if s == self.distance[j] {
            return self.xy[j];
        }
        let t = (s - self.distance[j]) / (self.distance[j + 1] - self.distance[j]);
        (
            self.xy[j].0 + t * (self.xy[j + 1].0 - self.xy[j].0),
            self.xy[j].1 + t * (self.xy[j + 1].1 - self.xy[j].1),
        )
    }

    /// Use original vertices: resampling one kink can manufacture several curved samples.
    pub fn extra_lead_mask(&self, positions: &[f64]) -> Vec<bool> {
        let rad_6 = 6_f64.to_radians();
        let rad_20 = 20_f64.to_radians();
        let mut mask = Vec::with_capacity(positions.len());
        for &pos in positions {
            let left = self.turn_at.partition_point(|&t| t < pos - 40.);
            let inner_left = self.turn_at.partition_point(|&t| t < pos - 10.);
            let inner_right = self.turn_at.partition_point(|&t| t < pos + 10.);
            let right = self.turn_at.partition_point(|&t| t < pos + 40.);
            let net = self.signed_turn_sum[right] - self.signed_turn_sum[left];
            let direction = if net > 0. {
                1.
            } else if net < 0. {
                -1.
            } else {
                0.
            };
            let support = ((self.signed_turn_sum[inner_left] - self.signed_turn_sum[left])
                * direction)
                .min(
                    (self.signed_turn_sum[right] - self.signed_turn_sum[inner_right]) * direction,
                );
            let sustained = net.abs() >= rad_6 && support >= 0.15 * net.abs();
            // Opposite sharp turns can cancel in the net heading of a short S bend.
            let first = self.sharp_turns.partition_point(|&t| t < pos - 40.);
            let last = self.sharp_turns.partition_point(|&t| t < pos + 40.);
            mask.push(last > first || net.abs() >= rad_20 || sustained);
        }
        mask
    }

    pub fn position(&self, index: usize, point: Point) -> f64 {
        let idx = index.min(self.xy.len().saturating_sub(2));
        let xy = (
            (point.0 - self.origin.0) * self.scale.0,
            (point.1 - self.origin.1) * self.scale.1,
        );
        let at = self.distance[idx] + (xy.0 - self.xy[idx].0).hypot(xy.1 - self.xy[idx].1);
        at.clamp(self.distance[idx], self.distance[idx + 1])
    }

    pub fn speeds(&self, at: f64, horizon: f64, road_limit: f64) -> (Vec<Point>, Vec<f64>, Vec<f64>) {
        let total_dist = *self.distance.last().unwrap_or(&0.);
        let remaining = horizon.min(total_dist - at);
        if !remaining.is_finite() || remaining < 0. {
            return (Vec::new(), Vec::new(), Vec::new());
        }
        let count = (remaining / ROUTE_STEP_M).floor() as usize + 1;
        let offsets: Vec<f64> = (0..count).map(|i| i as f64 * ROUTE_STEP_M).collect();
        let sample_at: Vec<f64> = offsets.iter().map(|&o| at + o).collect();
        let points: Vec<Point> = sample_at.iter().map(|&s| self.interp_xy(s)).collect();

        // The three-point estimate describes its middle support point, not the
        // start of its 80 m window. Keep the position of a curve separate from
        // the braking distance calculated below. Extra context is bounded and is
        // used only for geometry, never as additional speed-planning distance.
        let ctx_start = at - 40.;
        let ctx_stop = (at + horizon + 160.).min(total_dist) + 1e-6;
        let ctx_len = if ctx_stop > ctx_start {
            ((ctx_stop - ctx_start) / ROUTE_STEP_M).ceil() as usize
        } else {
            0
        };
        let context_at: Vec<f64> = (0..ctx_len)
            .map(|i| ctx_start + i as f64 * ROUTE_STEP_M)
            .collect();
        let context: Vec<Point> = context_at.iter().map(|&s| self.interp_xy(s)).collect();
        let forward = route_curvatures(&context);
        let curv_len = count.saturating_sub(2);
        let mut curvature = if !forward.is_empty() && curv_len > 0 {
            let (_, middle, _) = curve_windows(context.len());
            let centers: Vec<f64> = middle.into_iter().map(|m| context_at[m]).collect();
            sample_at[..curv_len]
                .iter()
                .map(|&s| interp(s, &centers, &forward))
                .collect()
        } else {
            Vec::new()
        };

        // At the beginning of a trimmed route there is no past support. Use the
        // supported one-sided estimate rather than inventing travelled geometry.
        if sample_at[..curvature.len()].iter().any(|&s| s < 40.) {
            let fallback = route_curvatures(&points);
            for (i, k) in curvature.iter_mut().enumerate() {
                if sample_at[i] < 40. {
                    *k = fallback[i];
                }
            }
        }

        // An 80 m window can flatten a compact multi-vertex city turn. Add a
        // centred 40 m estimate only for large chord-heading changes (30..45 deg
        // fade). Gentle map kinks and broad curves keep the existing estimator.
        // Require real support on both sides; do not extrapolate route endpoints.
        let rad_30 = 30_f64.to_radians();
        let rad_15 = 15_f64.to_radians();
        for (i, k) in curvature.iter_mut().enumerate() {
            let pos = sample_at[i];
            let before = self.interp_xy(pos - 20.);
            let after = self.interp_xy(pos + 20.);
            let p = points[i];
            let v1 = (p.0 - before.0, p.1 - before.1);
            let v2 = (after.0 - p.0, after.1 - p.1);
            let cross = v1.0 * v2.1 - v1.1 * v2.0;
            let angle = cross.atan2(v1.0 * v2.0 + v1.1 * v2.1).abs();
            if angle > rad_30 && pos >= 20. && pos + 20. <= total_dist {
                let denominator =
                    v1.0.hypot(v1.1) * v2.0.hypot(v2.1) * (v1.0 + v2.0).hypot(v1.1 + v2.1);
                let tight = if denominator > 1e-6 {
                    2. * cross.abs() / denominator
                } else {
                    0.
                };
                let weight = ((angle - rad_30) / rad_15).clamp(0., 1.);
                *k += weight * (tight - *k).max(0.);
            }
        }

        // A centred window still contains the bend just passed. Use original
        // vertices to release it once the next 80 m are straight; resampled chords
        // would retain up to one extra sample of the already travelled turn.
        for (i, k) in curvature.iter_mut().enumerate() {
            let pos = sample_at[i];
            let begin = self.turn_at.partition_point(|&t| t < pos - 1e-4);
            let end = self.turn_at.partition_point(|&t| t <= pos + 80.);
            if !(self.turn_sum[end] - self.turn_sum[begin] > 1e-5) {
                *k = 0.;
            }
        }

        let speeds: Vec<f64> = curvature
            .iter()
            .map(|&k| {
                let s = interp(k, &V_CURVE_LOOKUP_BP, &V_CURVE_LOOKUP_VALS);
                if k < 0.02 {
                    s.max(road_limit)
                } else {
                    s
                }
            })
            .collect();
        let origin = points[0];
        let relative: Vec<Point> = points
            .into_iter()
            .map(|(x, y)| (x - origin.0, y - origin.1))
            .collect();
        (relative, offsets, speeds)
    }
}

/// Current ceiling from spatial curve targets and speed-dependent response.
///
/// Use RAW targets, not an already braked profile. For each constraint, reserve
/// response time bounded by the remaining speed-reduction time (up to 4 s).
/// The extra 2 s can consume at most half the distance still available
/// before the original curve-speed plateau. Keep the original release point.
/// Invert `distance = (approach_speed² - target_speed²)/(2*a) + approach_speed*T`.
/// The allowance vanishes when ego speed reaches target, instead of dragging
/// a low-speed plateau upstream by a fixed `ego_speed*5 s`. The target itself
/// is a lower bound: a response reserve must never demand a slower curve speed.
/// All intervening constraints participate, including the current curve.
pub fn route_turn_speed_preview(
    speeds: &[f64],
    step_m: f64,
    v_ego: f64,
    deceleration: f64,
    extra_lead_mask: Option<&[bool]>,
) -> f64 {
    if speeds.is_empty() {
        return 300.0;
    }
    if !step_m.is_finite() || step_m <= 0. {
        return speeds[0];
    }
    let a = if deceleration.is_finite() {
        deceleration.max(0.1)
    } else {
        1.5
    };
    let v = if v_ego.is_finite() { v_ego.max(0.) } else { 0. };
    let mut best = f64::INFINITY;
    for (i, &speed) in speeds.iter().enumerate() {
        let target = speed / 3.6;
        let extra = match extra_lead_mask {
            None => ROUTE_EXTRA_LEAD_SECONDS,
            Some(mask) => {
                if mask.get(i).copied().unwrap_or(false) {
                    ROUTE_EXTRA_LEAD_SECONDS
                } else {
                    0.
                }
            }
        };
        let response = ((v - target) / a).clamp(0., ROUTE_RESPONSE_SECONDS + extra);
        let distance = i as f64 * step_m;
        let at = a * response;
        let ceiling = (target * target + at * at + 2. * a * distance).sqrt() - at;
        // Invert both limits on the extra lead: speed * extra time, and half
        // the remaining approach distance. The smaller advance gives the higher
        // ceiling. At d <= target * base the advance is zero.
        let base = response.min(ROUTE_RESPONSE_SECONDS);
        let remaining = distance - 0.5 * (distance - target * base).max(0.);
        let ab = a * base;
        let near = (target * target + ab * ab + 2. * a * remaining).sqrt() - ab;
        let value = target.max(ceiling.max(near));
        if value < best {
            best = value;
        }
    }
    best * 3.6
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lonlat(points: &[Point]) -> Vec<Point> {
        let scale = 40_008_000. / 360.;
        let cos_lat = 37_f64.to_radians().cos();
        points
            .iter()
            .map(|&(x, y)| (127. + x / (scale * cos_lat), 37. + y / scale))
            .collect()
    }

    fn resample(points: &[Point]) -> Vec<Point> {
        let mut s = vec![0.];
        for pair in points.windows(2) {
            let last = *s.last().unwrap();
            s.push(last + (pair[1].0 - pair[0].0).hypot(pair[1].1 - pair[0].1));
        }
        let xs: Vec<f64> = points.iter().map(|p| p.0).collect();
        let ys: Vec<f64> = points.iter().map(|p| p.1).collect();
        let total = *s.last().unwrap();
        let n = ((total + 1e-6) / 10.).ceil() as usize;
        (0..n)
            .map(|i| {
                let d = i as f64 * 10.;
                (interp(d, &s, &xs), interp(d, &s, &ys))
            })
            .collect()
    }

    #[test]
    fn bounded_horizon_matches_route_geometry() {
        assert_eq!(route_horizon(0., 1.), 300.);
        assert_eq!(route_horizon(-10., 1.), 300.);
        assert_eq!(route_horizon(f64::INFINITY, 1.), 300.);
        assert_eq!(route_horizon(30., f64::NAN), 580.);
        assert_eq!(route_horizon(30., 0.), 800.);
        assert!((route_horizon(110. / 3.6, 1.5) - 593.436214).abs() < 1e-5);
        assert_eq!(route_horizon(0., 1.5), 300.);
        assert!(route_horizon(100. / 3.6, 1.5) > 470.);
        assert_eq!(route_horizon(100., 0.1), 800.);
    }

    #[test]
    fn straight_heading_and_point_spacing_do_not_create_curve() {
        for angle in [0.0_f64, 0.5, 1., 2.] {
            let pts: Vec<Point> = [0., 10., 21., 100., 500., 900.]
                .iter()
                .map(|&d| (d * angle.cos(), d * angle.sin()))
                .collect();
            let g = RouteGeometry::new(&lonlat(&pts)).unwrap();
            for at in [0., 100., 420., 700.] {
                let (_, _, speeds) = g.speeds(at, 300., 0.);
                let min_speed = speeds.iter().copied().fold(f64::INFINITY, f64::min);
                assert!(min_speed > 299.9, "angle={angle} at={at} min={min_speed}");
            }
        }
    }

    #[test]
    fn sustained_circle_keeps_actual_curvature() {
        for radius in [30., 60., 200., 400., 800.] {
            let max_theta = std::f64::consts::PI.min(600. / radius);
            let n = (max_theta * radius).ceil() as usize;
            let raw: Vec<Point> = (0..n)
                .map(|i| {
                    let t = i as f64 / radius;
                    (radius * t.sin(), radius * (1. - t.cos()))
                })
                .collect();
            let p = resample(&raw);
            let k = route_curvatures(&p);
            assert!(!k.is_empty());
            let expected = 1. / radius;
            for &ki in &k {
                assert!(
                    (ki - expected).abs() <= 0.035 * expected + 1e-5,
                    "radius={radius} got={ki} expected={expected}"
                );
            }
        }
    }

    #[test]
    fn only_isolated_gentle_kink_is_relaxed() {
        let p = resample(&[
            (0., 0.),
            (240., 0.),
            (500., 260. * 6_f64.to_radians().tan()),
        ]);
        let k = route_curvatures(&p);
        let max_k = k.iter().copied().fold(0_f64, f64::max);
        assert!(max_k < 0.0015, "max_k={max_k}");
        assert!(max_k > 0.001, "max_k={max_k}");
    }

    #[test]
    fn trimmed_route_keeps_supported_future_curve_and_conservative_boundary() {
        let tail = [(240., 0.), (500., 260. * 6_f64.to_radians().tan())];
        let full = RouteGeometry::new(&lonlat(&[(0., 0.), tail[0], tail[1]])).unwrap();
        let trimmed = RouteGeometry::new(&lonlat(&[(200., 0.), tail[0], tail[1]])).unwrap();
        let (_, _, expected) = full.speeds(200., 300., 0.);
        let (_, _, actual) = trimmed.speeds(0., 300., 0.);
        assert_eq!(actual.len(), expected.len());
        for (&a, &e) in actual[4..].iter().zip(&expected[4..]) {
            assert!((a - e).abs() < 0.01, "actual={a} expected={e}");
        }
        assert!(
            route_turn_speed_preview(&actual, 10., 30., 1.5, None)
                <= route_turn_speed_preview(&expected, 10., 30., 1.5, None)
        );
    }

    #[test]
    fn s_bend_does_not_cancel_opposite_turns() {
        for amplitude in [10., 20., 40.] {
            let p = resample(&[
                (0., 0.),
                (150., 0.),
                (190., amplitude),
                (230., 0.),
                (380., 0.),
            ]);
            let max_k = route_curvatures(&p).into_iter().fold(0_f64, f64::max);
            assert!(max_k > 0.006, "amp={amplitude} max_k={max_k}");
        }
    }

    #[test]
    fn hairpin_collinear_reversal_and_short_destination() {
        for radius in [10., 20., 40.] {
            let mut p: Vec<Point> = (0..=100).step_by(5).map(|d| (0., f64::from(d))).collect();
            for i in 1..100 {
                let t = std::f64::consts::PI * i as f64 / 99.;
                p.push((radius * (1. - t.cos()), 100. + radius * t.sin()));
            }
            let g = RouteGeometry::new(&lonlat(&p)).unwrap();
            let (_, _, speeds) = g.speeds(90., 300., 0.);
            let min_speed = speeds.iter().copied().fold(f64::INFINITY, f64::min);
            assert!(min_speed < 45., "radius={radius} min={min_speed}");
            let end_dist = *g.distance.last().unwrap();
            assert!(g.speeds(end_dist, 300., 0.).2.is_empty());
        }
        let rev = resample(&[(0., 0.), (100., 0.), (0., 0.)]);
        let max_k = route_curvatures(&rev).into_iter().fold(0_f64, f64::max);
        assert!(max_k >= std::f64::consts::PI / 80., "max_k={max_k}");
    }

    #[test]
    fn distance_braking_obeys_deceleration_and_releases_past_curve() {
        let mut speeds = vec![130.; 30];
        speeds.extend([40.; 20]);
        speeds.extend([130.; 30]);
        let out = backward_route_speed(&speeds, 10., 1.5);
        let expected0 = 130_f64.min(((40. / 3.6_f64).powi(2) + 2. * 1.5 * 300.).sqrt() * 3.6);
        assert!((out[0] - expected0).abs() < 1e-6);
        assert_eq!(
            out[30..50].iter().copied().fold(0_f64, f64::max),
            40.
        );
        assert_eq!(
            out[50..].iter().copied().fold(f64::INFINITY, f64::min),
            130.
        );
        assert!(
            (route_turn_speed_preview(&speeds[49..], 10., 30., 1.5, None) - 40.).abs() < 1e-6
        );
        assert!(
            (route_turn_speed_preview(&speeds[50..], 10., 30., 1.5, None) - 130.).abs() < 1e-6
        );
    }

    #[test]
    fn geometric_curve_exit_and_right_angle_centering() {
        let r = 40.;
        let mut path: Vec<Point> = (0..100)
            .map(|i| {
                let t = std::f64::consts::FRAC_PI_2 * i as f64 / 99.;
                (r * t.sin(), r * (1. - t.cos()))
            })
            .collect();
        for d in (10..=400).step_by(10) {
            path.push((r, r + f64::from(d)));
        }
        let g = RouteGeometry::new(&lonlat(&path)).unwrap();
        let end = g.distance[99];
        let (_, _, inside) = g.speeds((end - 40.).max(0.), 300., 0.);
        let (_, _, outside) = g.speeds(end + 0.01, 300., 0.);
        assert!(inside.iter().copied().fold(f64::INFINITY, f64::min) < 60.);
        assert!(route_turn_speed_preview(&outside, 10., 20., 1.5, None) > 299.9);

        let corner = RouteGeometry::new(&lonlat(&[(0., 0.), (300., 0.), (300., 300.)])).unwrap();
        let (_, offsets, speeds) = corner.speeds(100., 400., 0.);
        let low: Vec<f64> = offsets
            .iter()
            .zip(&speeds)
            .filter_map(|(&o, &s)| (s < 22.).then_some(o))
            .collect();
        assert!(!low.is_empty());
        assert!(low[0] >= 190. && low[0] <= 200.);
        let passed = corner.speeds(311., 200., 0.).2;
        assert!(passed.iter().copied().fold(f64::INFINITY, f64::min) > 299.);
    }

    #[test]
    fn compact_multi_vertex_turn_and_small_kink_guard() {
        for side in [-1.0_f64, 1.0] {
            let mut points = vec![(0., 0.), (300., 0.)];
            let mut heading = 0.0_f64;
            for (turn, length) in [(-38.6_f64, 8.5), (-11.1, 6.), (-10.2, 26.), (-24.7, 200.)] {
                heading += side * turn.to_radians();
                let &(x, y) = points.last().unwrap();
                points.push((x + length * heading.cos(), y + length * heading.sin()));
            }
            let g = RouteGeometry::new(&lonlat(&points)).unwrap();
            for phase in [0., 2.5, 5., 7.5] {
                let (_, offsets, speeds) = g.speeds(200. + phase, 300., 70.);
                let targets: Vec<f64> = speeds.iter().map(|&s| (s * 1.17).max(18.)).collect();
                let (min_idx, &min_target) = targets
                    .iter()
                    .enumerate()
                    .min_by(|a, b| a.1.total_cmp(b.1))
                    .unwrap();
                assert!(
                    min_target <= 25.,
                    "side={side} phase={phase} min_target={min_target}"
                );
                assert!(
                    offsets[min_idx] <= 120.,
                    "side={side} phase={phase} offset={}",
                    offsets[min_idx]
                );
            }
            let passed = g.speeds(342., 100., 70.).2;
            assert!(passed.iter().copied().fold(f64::INFINITY, f64::min) > 299.);
        }

        for angle in [6.0_f64, 12., 20., 29.] {
            let pts = [(0., 0.), (300., 0.), (600., 300. * angle.to_radians().tan())];
            let g = RouteGeometry::new(&lonlat(&pts)).unwrap();
            let (_, _, speeds) = g.speeds(200., 300., 0.);
            let context = resample(&pts);
            let max_k = route_curvatures(&context).into_iter().fold(0_f64, f64::max);
            let expected = interp(max_k, &V_CURVE_LOOKUP_BP, &V_CURVE_LOOKUP_VALS);
            let min_speed = speeds.iter().copied().fold(f64::INFINITY, f64::min);
            assert!(
                (min_speed - expected).abs() < 0.01,
                "angle={angle} got={min_speed} expected={expected}"
            );
        }
    }

    #[test]
    fn duplicate_points_and_short_routes_stay_finite() {
        for pts in [
            vec![(0., 0.), (0., 0.), (500., 0.)],
            vec![(0., 0.), (0., 0.)],
            vec![(0., 0.), (5., 0.)],
        ] {
            let g = RouteGeometry::new(&lonlat(&pts)).unwrap();
            let (xy, distances, speeds) = g.speeds(0., 300., 50.);
            assert!(xy.iter().all(|&(x, y)| x.is_finite() && y.is_finite()));
            assert!(speeds.iter().all(|v| v.is_finite()));
            assert!(*distances.last().unwrap() <= 300.);
        }
    }

    #[test]
    fn preview_response_lead_plateau_and_extra_lead_mask() {
        // Large speed gap moves braking onset up to 2 s earlier without extending plateau.
        for kph in [60., 80., 100.] {
            let (v, t, a) = (kph / 3.6, 20. / 3.6, 1.5);
            let previous = (v * v - t * t) / (2. * a) + v * 2.;
            assert!(route_turn_speed_preview(&[300., 20.], previous + v * 1.5, v, a, None) < kph);
            assert!(route_turn_speed_preview(&[300., 20.], previous + v * 2.01, v, a, None) > kph);
        }
        for target in [18., 25., 40., 60.] {
            let boundary = target / 3.6 * 2.;
            assert!(route_turn_speed_preview(&[300., target], boundary + 1., 30., 1.5, None) > target);
            assert!(
                (route_turn_speed_preview(&[300., target], boundary - 1., 30., 1.5, None) - target)
                    .abs()
                    < 1e-6
            );
        }

        // Invalid or stationary speed matches backward_route_speed without extra margin.
        let targets = [300., 300., 300., 300., 300., 300., 300., 300., 300., 300., 30.];
        let back0 = backward_route_speed(&targets, 10., 1.5)[0];
        for v in [0., -1., f64::NAN, f64::INFINITY] {
            assert!((route_turn_speed_preview(&targets, 10., v, 1.5, None) - back0).abs() < 1e-6);
        }

        // Extra lead is local to each target.
        let mut local_targets = vec![300.; 20];
        local_targets.push(60.);
        local_targets.extend([300.; 25]);
        local_targets.push(30.);
        let mut mask = vec![false; local_targets.len()];
        *mask.last_mut().unwrap() = true;
        let first = route_turn_speed_preview(&local_targets, 10., 30., 1.5, Some(&mask));
        assert!((first - 96.40373).abs() < 1e-4, "{first}");
        mask[20] = true;
        let second = route_turn_speed_preview(&local_targets, 10., 30., 1.5, Some(&mask));
        assert!((second - 87.22353).abs() < 1e-4, "{second}");

        // Extra lead requires sustained or sharp geometry; isolated map offset gets none.
        for offset in [0., 4., 8., 10., 12.] {
            let g = RouteGeometry::new(&lonlat(&[
                (0., 0.),
                (400., 0.),
                (500., offset),
                (600., 0.),
                (1100., 0.),
            ]))
            .unwrap();
            for at in (100..500).step_by(7) {
                let (_, dists, raw) = g.speeds(f64::from(at), 600., 100.);
                let positions: Vec<f64> =
                    dists.iter().take(raw.len()).map(|&d| f64::from(at) + d).collect();
                assert!(!g.extra_lead_mask(&positions).into_iter().any(|b| b));
            }
        }
        for sign in [-1.0_f64, 1.0] {
            for (radius, step, supported) in [(360.0_f64, 2.0_f64, true), (900., 2., false), (900., 150., false)]
            {
                let n = (601. / step).ceil() as usize;
                let pts: Vec<Point> = (0..n)
                    .map(|i| {
                        let a = i as f64 * step / radius;
                        (radius * a.sin(), sign * radius * (1. - a.cos()))
                    })
                    .collect();
                let g = RouteGeometry::new(&lonlat(&pts)).unwrap();
                assert_eq!(g.extra_lead_mask(&[150.])[0], supported);
            }
            let g = RouteGeometry::new(&lonlat(&[
                (0., 0.),
                (200., 0.),
                (220., sign * 20.),
                (500., sign * 20.),
            ]))
            .unwrap();
            assert_eq!(g.extra_lead_mask(&[50., 210., 400.]), vec![false, true, false]);
            assert!(g.extra_lead_mask(&[]).is_empty());
        }
    }
}
