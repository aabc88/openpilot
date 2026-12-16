mod approach;
use crate::{
    geometry::{path_after_distance, relative_xy, Point},
    geos::Geos,
    Error,
};
use approach::{Approach, Turns, DISPLAY_M, MAP_STEP_M};
use openpilot_navd::geometry::{limit_route_points, Coordinate};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, Serialize)]
pub struct RouteState {
    pub points: Vec<Point>,
    pub start_index: i64,
    pub active: bool,
    pub navd_active: bool,
    pub last_active_carrot: i64,
    pub session_id: String,
    pub sequence: i64,
    pub owned: bool,
    #[serde(skip)]
    pub(crate) sources: RouteSources,
}

#[derive(Debug, Deserialize)]
pub struct RouteUpdate {
    pub session_id: String,
    pub sequence: i64,
    pub present: bool,
    pub polyline: Vec<Point>,
    pub force: bool,
    pub onroad: bool,
}

/// Borrow the selected polyline until a route publication is actually needed.
pub(crate) struct RouteRef<'a> {
    pub session_id: &'a str,
    pub sequence: i64,
    pub points: &'a [Point],
    pub onroad: bool,
}

#[derive(Debug, Deserialize)]
pub struct RouteInput {
    pub onroad: bool,
    pub active_carrot: i64,
    pub position: Point,
    pub heading_deg: f64,
    pub road_limit: f64,
    pub deceleration: f64,
    pub v_ego: f64,
    #[serde(default = "unit_factor")]
    pub map_turn_factor: f64,
    #[serde(default)]
    pub curve_floor: f64,
}

fn unit_factor() -> f64 {
    1.
}

#[derive(Debug, Serialize)]
pub struct RouteOutput {
    pub points: Vec<Point>,
    pub distances: Vec<f64>,
    pub speed: f64,
}

pub(crate) const MAX_ROUTE_POINTS: usize = 4096;

#[derive(Clone, Debug, Default)]
pub(crate) struct RouteSources {
    // Both input caches use (latitude, longitude). RouteState.points, used
    // for geometry, uses (longitude, latitude).
    mapbox: Vec<Point>,
    legacy: Option<Vec<Point>>,
    external: bool,
    legacy_selected: bool,
    vehicle_navi: bool,
    route_id: u64,
    sent_at: u64,
}

fn valid_route(points: &[Point]) -> bool {
    points.len() <= MAX_ROUTE_POINTS
        && points
            .iter()
            .all(|&(lat, lon)| lat.abs() <= 85.05112878 && lon.abs() <= 180.)
}

impl RouteState {
    pub fn send_routes(
        &mut self,
        coordinates: &[Coordinate],
        from_navd: bool,
    ) -> Result<Vec<Coordinate>, Error> {
        let coordinates = limit_route_points(coordinates, 4096)?;
        if from_navd {
            self.points = coordinates
                .iter()
                .map(|c| (c.longitude, c.latitude))
                .collect();
            self.start_index = 0;
            self.active = !coordinates.is_empty();
            self.navd_active = self.active;
        }
        Ok(coordinates)
    }

    /// Stage a whole TCP route. Only the actor selecting the current TBT
    /// owner can publish it, so a partial packet cannot replace a live path.
    pub(crate) fn stage_binary(&mut self, points: Vec<Point>, complete: bool) -> bool {
        // The binary channel has no session identifier of its own. Never
        // queue it before a legacy session or while another source owns TBT.
        if !self.sources.legacy_selected || !complete || points.len() > MAX_ROUTE_POINTS {
            return false;
        }
        let route: Vec<_> = points.into_iter().map(|(lon, lat)| (lat, lon)).collect();
        if !valid_route(&route) {
            return false;
        }
        self.sources.legacy = Some(route);
        true
    }

    pub(crate) fn legacy_selected(&self) -> bool {
        self.sources.legacy_selected && self.sources.legacy.is_some()
    }

    /// Match navigation/source.py. An external session owns geometry even
    /// when it explicitly selects an empty route. Speed-only Waze does not.
    pub(crate) fn select_live(
        &mut self,
        mapbox: Option<Vec<Coordinate>>,
        legacy_session: Option<&str>,
        projected: Option<RouteRef<'_>>,
        vehicle_navi_active: bool,
    ) -> Option<Vec<Coordinate>> {
        if let Some(route) = mapbox {
            let points: Vec<_> = route
                .into_iter()
                .map(|p| (p.latitude, p.longitude))
                .collect();
            self.sources.mapbox = if valid_route(&points) {
                points
            } else {
                Vec::new()
            };
        }
        let session = projected.as_ref().map(|r| r.session_id).or(legacy_session);
        let external = session.is_some();
        let legacy = projected.is_none() && legacy_session.is_some_and(|s| !s.is_empty());
        let vehicle_navi = !external && self.sources.mapbox.is_empty() && vehicle_navi_active;
        let source_changed = external != self.sources.external
            || legacy != self.sources.legacy_selected
            || vehicle_navi != self.sources.vehicle_navi
            || self.session_id != session.unwrap_or_default();
        if source_changed || !legacy {
            self.sources.legacy = None;
        }
        if source_changed {
            self.session_id.clear();
            self.session_id.push_str(session.unwrap_or_default());
        }
        self.sources.external = external;
        self.sources.legacy_selected = legacy;
        self.sources.vehicle_navi = vehicle_navi;
        let points = if let Some(update) = projected {
            self.sequence = update.sequence;
            if valid_route(update.points) {
                update.points
            } else {
                &[]
            }
        } else {
            self.sequence = -1;
            if external {
                self.sources.legacy.as_deref().unwrap_or_default()
            } else {
                &self.sources.mapbox
            }
        };
        if !source_changed
            && self.points.len() == points.len()
            && self
                .points
                .iter()
                .zip(points)
                .all(|(&(lon, lat), &p)| p == (lat, lon))
        {
            return None;
        }
        self.points = points.iter().map(|&(lat, lon)| (lon, lat)).collect();
        self.start_index = 0;
        self.active = !points.is_empty();
        self.owned = external && self.active;
        self.navd_active = self.active;
        Some(
            points
                .iter()
                .map(|&(lat, lon)| Coordinate::new(lat, lon))
                .collect(),
        )
    }

    /// A zero id means an unstamped legacy route to mapsd. Stamp explicit
    /// clears too. Late subscribers get the same id and path every two seconds.
    pub(crate) fn publication(
        &mut self,
        now: u64,
        changed: Option<Vec<Coordinate>>,
    ) -> Option<(u64, Vec<Coordinate>)> {
        if changed.is_some() || self.sources.route_id == 0 {
            self.sources.route_id = now.max(self.sources.route_id.saturating_add(1));
        } else if now.saturating_sub(self.sources.sent_at) < 2_000_000_000 {
            return None;
        }
        self.sources.sent_at = now;
        let coordinates = changed.unwrap_or_else(|| {
            self.points
                .iter()
                .map(|&(lon, lat)| Coordinate::new(lat, lon))
                .collect()
        });
        Some((self.sources.route_id, coordinates))
    }

    pub fn update(
        &mut self,
        update: Option<RouteUpdate>,
        force: bool,
    ) -> Result<Option<Vec<Coordinate>>, Error> {
        let borrowed = update.as_ref().map(|u| RouteRef {
            session_id: &u.session_id,
            sequence: u.sequence,
            points: if u.present { &u.polyline } else { &[] },
            onroad: u.onroad,
        });
        self.update_borrowed(borrowed, force)
    }

    pub(crate) fn update_borrowed(
        &mut self,
        update: Option<RouteRef<'_>>,
        force: bool,
    ) -> Result<Option<Vec<Coordinate>>, Error> {
        let points: &[Point] = match update {
            None => {
                if self.session_id.is_empty() {
                    return Ok(None);
                }
                self.session_id.clear();
                self.sequence = -1;
                if force {
                    self.owned = false;
                    return Ok(None);
                }
                if !self.owned {
                    return Ok(None);
                }
                &[]
            }
            Some(update) => {
                let new_session = update.session_id != self.session_id.as_str();
                if !force && !new_session && update.sequence == self.sequence {
                    let available = !update.points.is_empty();
                    if !available || self.active || !update.onroad {
                        return Ok(None);
                    }
                }
                self.session_id.clear();
                self.session_id.push_str(update.session_id);
                self.sequence = update.sequence;
                let points = update.points;
                if points.is_empty() && force {
                    self.owned = false;
                    return Ok(None);
                }
                if points.is_empty() && !self.owned {
                    return Ok(None);
                }
                points
            }
        };
        let coords: Vec<_> = points.iter().map(|p| Coordinate::new(p.0, p.1)).collect();
        self.points = points.iter().map(|p| (p.1, p.0)).collect();
        self.start_index = 0;
        self.active = !points.is_empty();
        self.owned = self.active;
        self.navd_active = self.active;
        Ok(Some(self.send_routes(&coords, false)?))
    }

    /// The route point `distance` m past the car's projection and the route's
    /// bearing there (north 0, east 90); None past the route's end.
    pub fn ahead(&self, position: Point, distance: f64) -> Option<(Point, f64)> {
        if !self.active || self.points.len() < 2 || !distance.is_finite() {
            return None;
        }
        let path = path_after_distance(self.start_index, &self.points, position, distance.max(1.));
        let total: f64 = path
            .points
            .windows(2)
            .map(|w| crate::geometry::haversine(w[0], w[1]))
            .sum();
        if total + 1. < distance {
            return None;
        }
        let end = *path.points.last()?;
        let from = path
            .points
            .iter()
            .rev()
            .find(|p| crate::geometry::haversine(**p, end) > 2.)?;
        let bearing = ((end.0 - from.0) * from.1.to_radians().cos())
            .atan2(end.1 - from.1)
            .to_degrees()
            .rem_euclid(360.);
        Some((end, bearing))
    }

    pub fn preview(
        &mut self,
        input: RouteInput,
        geos: Option<&Geos>,
    ) -> Result<RouteOutput, Error> {
        if !input.onroad
            || !self.active
            || geos.is_none()
            || (input.active_carrot <= 1 && !self.navd_active)
        {
            // A selected route can arrive before ignition or the geometry
            // backend. Pausing computation must not consume that selection.
            // Legacy packets without an owner still expire on disconnect.
            if input.onroad && self.active && !self.navd_active && input.active_carrot <= 1 {
                self.points.clear();
                self.active = false;
            }
            self.last_active_carrot = input.active_carrot;
            return Ok(RouteOutput {
                points: Vec::new(),
                distances: Vec::new(),
                speed: 300.,
            });
        }
        let geos = geos.ok_or(Error::Geometry)?;
        let approach = Approach::new(
            input.v_ego,
            input.deceleration,
            input.map_turn_factor,
            input.curve_floor,
        );
        let path = path_after_distance(
            self.start_index,
            &self.points,
            input.position,
            approach.horizon() + 40.,
        );
        self.start_index = path.start_index;
        let Some(reference) = path.closest else {
            return Ok(RouteOutput {
                points: Vec::new(),
                distances: Vec::new(),
                speed: 300.,
            });
        };
        let relative = relative_xy(&path.points, reference, input.heading_deg);
        let (mut points, mut distances) = geos.sample(&relative)?;
        // At the vertex the projection coincides with the next point.
        // Only that exact match may use the incoming leg from the source.
        let entry = if path.points.get(1) == Some(&reference) {
            let previous = self.points[path.start_index as usize];
            let p = relative_xy(&[previous], reference, input.heading_deg)[0];
            (p.0.hypot(p.1) > 1e-6).then(|| (-p.1).atan2(-p.0))
        } else {
            None
        };
        let speed = curve_speed(&relative, &approach, input.road_limit, entry);
        let visible = distances.partition_point(|&d| d <= DISPLAY_M);
        points.truncate(visible);
        distances.truncate(visible);
        Ok(RouteOutput {
            points,
            distances,
            speed,
        })
    }
}

/// Route curve speed (km/h, 300 = none) for the route ahead, in the car's
/// frame (metres). carrot took the curvature of three points 40 m apart and a
/// fixed table: on the polyline's corners and digitisation it jumped, and at
/// intersection turns it allowed about 35 km/h more than drivers took (NAS
/// drives 2026-11-28: radius under 40 m, drivers 21 km/h, carrot +34.7, this
/// -1.2 to +1.5 km/h), while gentle highway curves of 500-600 m radius fell
/// to about 108 km/h. Here the route is resampled every STEP m, its heading
/// smoothed with a SIGMA m Gaussian (a polyline corner becomes the arc a car
/// takes), and each point allows sqrt(LATERAL / curvature), approached using
/// the configured deceleration and a speed-dependent response reserve.
fn curve_speed(path: &[Point], approach: &Approach, road_limit: f64, entry: Option<f64>) -> f64 {
    const STEP: f64 = 2.;
    const SIGMA: f64 = 6.;
    const SIGMA_MAX: f64 = 60.;
    const SPACING_SHARE: f64 = 0.25;
    // Right-hand traffic: a left junction turn crosses the opposing lanes, so
    // the same 90 deg route vertex is driven wider than a right turn. With 6 m
    // every left turn was capped at 13.4 km/h (route 00000d1d segment 4: 12
    // km/h at 0.7 m/s2 in a 15 m radius). Over 110 left turns in NAS drives to
    // 2026-12-14, with the vision cap, 8 m asks 1.4 m/s2 (p90 2.5), drivers
    // 1.3 (p90 2.6); 10 m passed 3 m/s2 in 11 of them. Right turns keep SIGMA.
    const LEFT_JUNCTION_SIGMA: f64 = 8.;
    const LATERAL: f64 = 1.8;
    const NONE: f64 = 300.;
    let Some(start) = (0..path.len()).min_by(|a, b| {
        path[*a]
            .0
            .hypot(path[*a].1)
            .total_cmp(&path[*b].0.hypot(path[*b].1))
    }) else {
        return NONE;
    };
    let path = &path[start..];
    let mut along = vec![0.];
    for pair in path.windows(2) {
        let last = *along.last().unwrap_or(&0.);
        along.push(last + (pair[1].0 - pair[0].0).hypot(pair[1].1 - pair[0].1));
    }
    let total = *along.last().unwrap_or(&0.);
    if !total.is_finite() || total < 4. * STEP {
        return NONE;
    }
    // Only geometry gets the additional 40 m needed by a centred window.
    let horizon = approach.horizon();
    let count = (total.min(horizon + 40.) / STEP) as usize + 1;
    let mut samples = Vec::with_capacity(count);
    let mut segment = 0;
    for i in 0..count {
        let s = i as f64 * STEP;
        while segment + 2 < along.len() && along[segment + 1] < s {
            segment += 1;
        }
        let span = (along[segment + 1] - along[segment]).max(1e-9);
        let f = ((s - along[segment]) / span).clamp(0., 1.);
        let (a, b) = (path[segment], path[segment + 1]);
        samples.push((a.0 + f * (b.0 - a.0), a.1 + f * (b.1 - a.1)));
    }
    // A chord straddling a junction loses its incoming heading as the
    // remaining leg shrinks below one step. Use the original heading for
    // this first interval only. Keep distances and displayed points intact.
    let mut first_heading = None;
    if path.len() >= 3 && along[1] < STEP {
        let incoming = if along[1] > 1e-6 {
            Some((path[1].1 - path[0].1).atan2(path[1].0 - path[0].0))
        } else {
            entry
        };
        if let Some(h) = incoming {
            let exit = (samples[2].1 - samples[1].1).atan2(samples[2].0 - samples[1].0);
            let delta = exit - h;
            if delta.sin().atan2(delta.cos()).abs() > approach::JUNCTION_DEG.to_radians() {
                first_heading = Some(h);
            }
        }
    }
    let mut heading = Vec::with_capacity(samples.len() - 1);
    for (i, pair) in samples.windows(2).enumerate() {
        let mut angle = (pair[1].1 - pair[0].1).atan2(pair[1].0 - pair[0].0);
        if i == 0 {
            angle = first_heading.unwrap_or(angle);
        }
        if let Some(previous) = heading.last() {
            while angle - previous > std::f64::consts::PI {
                angle -= 2. * std::f64::consts::PI;
            }
            while angle - previous < -std::f64::consts::PI {
                angle += 2. * std::f64::consts::PI;
            }
        }
        heading.push(angle);
    }
    // Spread each corner over its polyline: a route vertex between long
    // segments stands for a long gentle curve, not a kink. TMAP's polyline
    // has vertices 130-530 m apart on open roads: a 28 deg vertex on the ramp
    // from 중부대로 to 성남이천로 (00000cf5 segment 8, driven at a 365 m
    // radius) became a 31 m corner and a 24 km/h limit with a fixed 6 m
    // sigma. Each vertex now smooths over SPACING_SHARE of its shorter
    // segment (6..60 m); the car's projection and the horizon cut end are not
    // real vertices, so their truncated segments are not counted. A vertex
    // turning more than JUNCTION_DEG keeps its fixed junction sigma.
    let n = path.len();
    let sigmas: Vec<f64> = (0..n)
        .map(|v| {
            if v == 0 || v + 1 >= n {
                return SIGMA_MAX;
            }
            let prev = along[v] - along[v - 1];
            let next = along[v + 1] - along[v];
            // A junction turn stays a corner however long its segments are.
            let heading_in = (path[v].1 - path[v - 1].1).atan2(path[v].0 - path[v - 1].0);
            let heading_in = if along[v] <= 1e-6 {
                entry.unwrap_or(heading_in)
            } else {
                heading_in
            };
            let heading_out = (path[v + 1].1 - path[v].1).atan2(path[v + 1].0 - path[v].0);
            let turn = (heading_out - heading_in)
                .sin()
                .atan2((heading_out - heading_in).cos());
            if turn.abs() > approach::JUNCTION_DEG.to_radians() {
                // y points right, so a left turn is negative.
                return if turn < 0. {
                    LEFT_JUNCTION_SIGMA
                } else {
                    SIGMA
                };
            }
            let spacing = match (v == 1, v + 2 == n) {
                (true, true) => prev.max(next),
                (true, false) => next,
                (false, true) => prev,
                (false, false) => prev.min(next),
            };
            (SPACING_SHARE * spacing).clamp(SIGMA, SIGMA_MAX)
        })
        .collect();
    // The sample distances increase monotonically. Visit each vertex at
    // most once even on a dense 800 m route, keeping the first on ties.
    let mut nearest = 1;
    let mut sigma_at = |s: f64| -> f64 {
        if n <= 2 {
            return SIGMA;
        }
        while nearest + 2 < n && (along[nearest] + along[nearest + 1]) * 0.5 < s {
            nearest += 1;
        }
        sigmas[nearest]
    };
    let last = heading.len() as isize - 1;
    let smooth: Vec<f64> = (0..heading.len() as isize)
        .map(|i| {
            let sigma = sigma_at((i as f64 + 0.5) * STEP);
            let radius = (3. * sigma / STEP) as isize;
            let (mut sum, mut norm) = (0., 0.);
            for k in -radius..=radius {
                let w = (-0.5 * (k as f64 * STEP / sigma).powi(2)).exp();
                sum += w * heading[(i + k).clamp(0, last) as usize];
                norm += w;
            }
            sum / norm
        })
        .collect();
    let turns = Turns::new(path, &along, entry);
    let mut targets = Vec::with_capacity(smooth.len());
    for i in 0..smooth.len() {
        let (a, b) = (i.saturating_sub(1), (i + 1).min(smooth.len() - 1));
        let curvature = if b > a {
            ((smooth[b] - smooth[a]) / ((b - a) as f64 * STEP)).abs()
        } else {
            0.
        };
        targets.push((LATERAL / curvature.max(1e-6)).sqrt());
    }
    let mut best = f64::INFINITY;
    const HALF: usize = (40. / STEP) as usize;
    const STRIDE: usize = (MAP_STEP_M / STEP) as usize;
    // Like RouteGeometry.speeds, keep the last two 10 m samples for
    // geometry. Extra chord support must not extend the planning range.
    let last_constraint = ((horizon / MAP_STEP_M).floor() - 2.) * MAP_STEP_M;
    let last_map = last_constraint.min(((total / MAP_STEP_M).floor() - 2.) * MAP_STEP_M);
    if approach.has_floor() && last_map >= 0. {
        for (distance, speed) in turns.constraints(last_map, road_limit) {
            best = best.min(approach.ceiling(speed, distance, turns.extra(distance)));
        }
    }
    for (i, &target) in targets.iter().enumerate() {
        let distance = i as f64 * STEP;
        if distance > last_constraint {
            break;
        }
        let mut speed = target;
        if i % STRIDE == 0 {
            // Use the same forward support with or without travelled
            // coordinates. Only complete chords participate.
            let forward_only = i < HALF;
            let center = if forward_only { i + HALF } else { i };
            let end = center + HALF;
            let has_junction = end < samples.len()
                && if let Some(turn) = turns.junction(distance, end as f64 * STEP) {
                    let confirmed = approach.has_floor() && turn > approach::JUNCTION_DEG;
                    let junction = approach::junction_speed(
                        &samples[center - HALF..=end],
                        forward_only,
                        road_limit,
                        confirmed,
                    );
                    // Keep the calibrated apex for conflicting vertices and
                    // unfloored profiles. A confirmed turn also constrains
                    // the planned speed independently of the native radius.
                    let bound = if confirmed {
                        junction
                    } else {
                        let apex = targets[i..end].iter().copied().fold(target, f64::min);
                        junction.max(apex)
                    };
                    speed = speed.min(bound);
                    true
                } else {
                    false
                };
            if !has_junction && turns.has_turn(distance, distance + 80.) {
                if let Some(compact) =
                    approach::compact_turn_speed(&samples, i, HALF, center, end, road_limit)
                {
                    speed = speed.min(compact);
                }
            }
            // Anchor sharp vertices in the initial 80 m support window.
            // A centred short chord only sees the next 20 m.
            if i <= 2 * HALF && approach.has_floor() {
                let turn = turns.short_turn(distance, !forward_only);
                if turn > approach::JUNCTION_DEG {
                    speed = speed.min(approach::curvature_speed(
                        turn.to_radians() / 40.,
                        road_limit,
                    ));
                }
            }
        }
        best = best.min(approach.ceiling(speed, distance, turns.extra(distance)));
    }
    // serv/tick applies the map factor when selecting the route source.
    NONE.min(best * 3.6 / approach.factor)
}

#[cfg(test)]
mod curve_speed_tests {
    use super::{Approach, Point};

    fn curve_speed(path: &[Point], v: f64, a: f64) -> f64 {
        super::curve_speed(path, &Approach::new(v, a, 1., 0.), 50., None)
    }

    fn straight_then(turn_at: f64, radius: f64, angle_deg: f64) -> Vec<(f64, f64)> {
        let mut path: Vec<(f64, f64)> =
            (0..=(turn_at as i32)).map(|x| (f64::from(x), 0.)).collect();
        let steps = (radius * angle_deg.to_radians()).ceil().max(1.) as i32;
        for i in 1..=steps {
            let a = angle_deg.to_radians() * f64::from(i) / f64::from(steps);
            path.push((turn_at + radius * a.sin(), -radius * (1. - a.cos())));
        }
        let end = *path.last().unwrap();
        let heading = -angle_deg.to_radians();
        for d in 1..=200 {
            path.push((
                end.0 + f64::from(d) * heading.cos(),
                end.1 + f64::from(d) * heading.sin(),
            ));
        }
        path
    }

    #[test]
    fn a_junction_turn_stays_sharp_between_long_segments() {
        // One 90 deg vertex 6 m ahead, 200 m of straight after it: the long
        // segment must not spread the junction turn.
        let path = [(0., 0.), (6., 0.), (6., 200.)];
        let limit = curve_speed(&path, 30. / 3.6, 1.);
        assert!(limit < 30., "junction turn: {limit:.0} km/h");
    }

    #[test]
    fn a_left_junction_turn_is_driven_wider_than_a_right_one() {
        // y points right. At the corner itself: before the MapTurnSpeedFactor.
        let left = curve_speed(&[(0., 0.), (6., 0.), (6., -200.)], 0., 1.);
        let right = curve_speed(&[(0., 0.), (6., 0.), (6., 200.)], 0., 1.);
        assert!((17.5..19.5).contains(&left), "left {left:.1} km/h");
        assert!((15.5..17.5).contains(&right), "right {right:.1} km/h");
    }

    #[test]
    fn a_sparse_route_vertex_is_a_gentle_curve_not_a_kink() {
        // 00000cf5 segment 8: vertices 487, 131 and 286 m apart turning 27.6
        // and 25.4 deg (a ramp driven at a 365 m radius); the car 100 m before
        // the first one at 50 km/h. The fixed 6 m sigma allowed 24 km/h.
        let mut path = vec![(0., 0.), (100., 0.)];
        let mut heading: f64 = 0.;
        for (length, turn) in [(131., 27.6), (286., 25.4), (233., 0.)] {
            heading += f64::to_radians(turn);
            let last = *path.last().unwrap();
            path.push((
                last.0 + length * heading.cos(),
                last.1 + length * heading.sin(),
            ));
        }
        let limit = curve_speed(&path, 50. / 3.6, 1.);
        assert!(limit > 55., "gentle ramp: {limit:.0} km/h");
    }

    #[test]
    fn a_straight_route_sets_no_limit() {
        let path: Vec<(f64, f64)> = (-20..=300).map(|x| (f64::from(x), 0.)).collect();
        assert!(curve_speed(&path, 20., 1.2) >= 299.);
    }

    #[test]
    fn a_gentle_highway_curve_keeps_highway_speed() {
        // radius 560 m from 20 m ahead: carrot's table gave ~108 km/h here
        let speed = curve_speed(&straight_then(20., 560., 25.), 30.5, 1.2);
        assert!((110. ..120.).contains(&speed), "{speed}");
    }

    #[test]
    fn a_sharp_corner_ahead_slows_an_approach() {
        // a polyline corner (radius 0) 30 m ahead, at 40 km/h
        let corner = straight_then(30., 0.01, 90.);
        let speed = curve_speed(&corner, 40. / 3.6, 1.2);
        assert!((15. ..35.).contains(&speed), "{speed}");
        // With up to 4 s of lead the unfloored cap at 120 m is lower
        // than the old fixed 2 s cap but still above the approach speed.
        let path = straight_then(120., 0.01, 90.);
        let far = curve_speed(&path, 40. / 3.6, 1.2);
        // The 110 m constraint uses the calibrated junction speed,
        // bounded by 15..20 km/h, and a full four seconds of response.
        let expected = |kph: f64| {
            ((kph / 3.6).powi(2) + 2. * 1.2 * 110. + 4.8_f64.powi(2)).sqrt() * 3.6 - 4.8 * 3.6
        };
        assert!((expected(15.)..expected(20.)).contains(&far), "{far}");
        let floored = super::curve_speed(&path, &Approach::new(40. / 3.6, 1.2, 1., 25.), 50., None);
        // Two 45 degree vertices do not create a single 90 degree anchor.
        assert!((floored - 50.356254).abs() < 1e-5, "{floored}");
    }

    #[test]
    fn long_approach_matches_python_at_the_same_physical_targets() {
        // Every metre through the part of the horizon with full support,
        // including positions between the 2 m native and 10 m map samples.
        // Here the time reserve, not the half-distance bound, is limiting.
        for side in [-1., 1.] {
            for (v, end) in [(40., 300), (110., 500)] {
                let plan = Approach::new(v / 3.6, 1.5, 1., 25.);
                let at = ((v - 25.) / 3.6).min(1.5 * 4.);
                for d in (108..=end).map(f64::from) {
                    let path = [(0., 0.), (d, 0.), (d, side * 300.)];
                    let speed = super::curve_speed(&path, &plan, 50., None);
                    let distance = d - 20. - (150. - d).max(0.) / 4.;
                    let expected = ((25_f64 / 3.6).powi(2) + 3. * distance + at * at).sqrt() - at;
                    assert!(
                        (speed - expected * 3.6).abs() < 1e-4,
                        "{v} {d} {side} {speed}"
                    );
                }
            }
        }
    }

    #[test]
    fn horizon_tracks_speed_and_deceleration_and_releases_passed_turns() {
        let path = [(0., 0.), (425., 0.), (425., 300.)];
        let low = Approach::new(50. / 3.6, 1.5, 1., 25.);
        assert_eq!(super::curve_speed(&path, &low, 50., None), 300.);
        let early = Approach::new(90. / 3.6, 0.7, 1., 25.);
        assert!(super::curve_speed(&path, &early, 50., None) < 90.);
        assert_eq!(
            super::curve_speed(&[(-425., 0.), (0., 0.), (0., 300.)], &early, 50., None),
            300.
        );
        let distant = [(0., 0.), (850., 0.), (850., 300.)];
        assert_eq!(super::curve_speed(&distant, &early, 50., None), 300.);
    }

    #[test]
    fn closing_on_a_junction_does_not_release_the_cap_at_the_window_boundary() {
        for side in [-1., 1.] {
            let plan = Approach::new(110. / 3.6, 1.5, 1., 25.);
            let mut previous = 300.;
            for d in (1..=130).rev().map(f64::from) {
                let path = [(0., 0.), (d, 0.), (d, side * 300.)];
                let speed = super::curve_speed(&path, &plan, 50., None);
                assert!(speed <= previous + 1e-6, "{d}: {previous} -> {speed}");
                if d <= 50. {
                    assert!((speed - 25.).abs() < 1e-6, "{d}: {speed}");
                }
                previous = speed;
            }
        }
    }

    #[test]
    fn junction_heading_survives_the_last_sample_but_not_passage() {
        let plan = Approach::new(110. / 3.6, 1.5, 1., 25.);
        for side in [-1., 1.] {
            for d in [1.99, 1., 0.75, 0.25, 0.01, 0.] {
                let path = [(0., 0.), (d, 0.), (d, side * 300.)];
                let entry = (d == 0.).then_some(0.);
                let cap = super::curve_speed(&path, &plan, 50., entry);
                assert!((cap - 25.).abs() < 1e-6, "{side} {d}: {cap}");
            }
            let exit = [(0., 0.), (0., 0.), (0., side * 300.)];
            assert_eq!(super::curve_speed(&exit, &plan, 50., None), 300.);
        }
    }

    #[test]
    fn approach_matches_the_map_profile_for_both_turn_directions() {
        // Physical caps from the paired RouteGeometry fixtures. The
        // projection may fall on either side of a sampling boundary.
        for (distance, ego, factor, floor, expected) in [
            (25., 20., 1.2, 15., 15.),
            (46., 20., 1.2, 20., 20.),
            (70., 110., 1.2, 15., 22.16725648),
            (79., 20., 1.2, 15., 37.24403863),
            (93.5, 40., 1., 17., 33.75395198),
            (100., 110., 1.2, 15., 35.98437288),
        ] {
            let plan = Approach::new(ego / 3.6, 1.5, factor, floor);
            for side in [-1., 1.] {
                for d in [distance - 1e-9, distance, distance + 1e-9] {
                    let path = [(0., 0.), (d, 0.), (d, 0.), (d, side * 300.)];
                    let cap = super::curve_speed(&path, &plan, 50., None) * factor;
                    assert!((cap - expected).abs() < 1e-5, "{d} {side}: {cap}");
                }
            }
        }
    }

    #[test]
    fn junction_caps_are_continuous_between_map_samples() {
        for side in [-1., 1.] {
            for (v, factor, floor) in [
                (20., 1., 20.),
                (20., 0.8, 15.),
                (40., 1., 25.),
                (110., 1., 25.),
            ] {
                let plan = Approach::new(v / 3.6, 1.5, factor, floor);
                let mut previous = None;
                for step in 650..=1550 {
                    let d = f64::from(step) / 10.;
                    let path = [(0., 0.), (d, 0.), (d, side * 300.)];
                    let cap = super::curve_speed(&path, &plan, 50., None) * factor;
                    if let Some(last) = previous {
                        assert!((-1e-6..0.4).contains(&(cap - last)), "{d}: {last} -> {cap}");
                    }
                    previous = Some(cap);
                }
            }
        }
    }

    #[test]
    fn low_floor_does_not_release_on_approach() {
        for side in [-1., 1.] {
            for (ego, factor, floor) in [(20., 1.2, 15.), (110., 0.8, 20.)] {
                let plan = Approach::new(ego / 3.6, 1.5, factor, floor);
                let mut previous = 300.;
                for step in (1..=200).rev() {
                    let d = f64::from(step) * 0.5;
                    let path = [(0., 0.), (d, 0.), (d, side * 300.)];
                    let cap = super::curve_speed(&path, &plan, 50., None) * factor;
                    assert!(
                        cap >= floor - 1e-6 && cap <= previous + 1e-6,
                        "{d}: {previous} -> {cap}"
                    );
                    if d <= 40. {
                        assert!((cap - floor).abs() < 1e-6);
                    }
                    previous = cap;
                }
            }
        }
    }

    #[test]
    fn sharp_turn_keeps_the_physical_floor_after_map_scaling() {
        // Python RouteGeometry.speeds anchors the current constraint on
        // the original 90 degree turn. Compare after serv/tick scaling.
        for floor in 15..=20 {
            for factor in [0.8, 1., 1.2] {
                for side in [-1., 1.] {
                    for d in [22., 20., 15., 5., 1., 0.5, 0.01, 0.] {
                        let plan = Approach::new(20. / 3.6, 1.5, factor, f64::from(floor));
                        let path = [(0., 0.), (d, 0.), (d, 0.), (d, side * 300.)];
                        let entry = (d == 0.).then_some(0.);
                        let cap = super::curve_speed(&path, &plan, 50., entry) * factor;
                        assert!(
                            (cap - f64::from(floor)).abs() < 1e-6,
                            "floor {floor}, factor {factor}, side {side}, distance {d}: {cap}"
                        );
                    }
                    let plan = Approach::new(20. / 3.6, 1.5, factor, f64::from(floor));
                    let exit = [(0., 0.), (0., side * 300.)];
                    assert_eq!(super::curve_speed(&exit, &plan, 50., None), 300.);
                }
            }
        }
    }

    #[test]
    fn too_little_route_sets_no_limit() {
        assert!(curve_speed(&[(0., 0.), (3., 0.)], 10., 1.2) >= 299.);
        assert!(curve_speed(&[], 10., 1.2) >= 299.);
    }

    fn trim_from(path: &[Point], at: f64) -> Vec<Point> {
        let mut along = vec![0.];
        for pair in path.windows(2) {
            let last = *along.last().unwrap();
            along.push(last + (pair[1].0 - pair[0].0).hypot(pair[1].1 - pair[0].1));
        }
        for i in 0..path.len() - 1 {
            if along[i + 1] >= at {
                let span = (along[i + 1] - along[i]).max(1e-9);
                let f = ((at - along[i]) / span).clamp(0., 1.);
                let origin = (
                    path[i].0 + f * (path[i + 1].0 - path[i].0),
                    path[i].1 + f * (path[i + 1].1 - path[i].1),
                );
                let mut out = vec![(0., 0.)];
                out.extend(
                    path[i + 1..]
                        .iter()
                        .map(|p| (p.0 - origin.0, p.1 - origin.1)),
                );
                return out;
            }
        }
        Vec::new()
    }

    #[test]
    fn compact_multi_vertex_turn_is_not_smoothed_into_fast_curve() {
        // Port of test_compact_multi_vertex_turn_is_not_smoothed_into_fast_curve:
        // no single vertex exceeds 40 deg, yet 60 deg of turn occurs within 25 m.
        for side in [-1.0_f64, 1.0] {
            let mut points = vec![(0., 0.), (300., 0.)];
            let mut heading = 0.0_f64;
            for (turn, length) in [(-38.6_f64, 8.5), (-11.1, 6.), (-10.2, 26.), (-24.7, 200.)] {
                heading += side * turn.to_radians();
                let &(x, y) = points.last().unwrap();
                points.push((x + length * heading.cos(), y + length * heading.sin()));
            }
            for phase in [0., 2.5, 5., 7.5] {
                let sliced = trim_from(&points, 200. + phase);
                // Resample at 2 m just as curve_speed does and verify the centred 40 m
                // circumcircle produces a <= 25 km/h target within 120 m ahead.
                let mut along = vec![0.];
                for pair in sliced.windows(2) {
                    let last = *along.last().unwrap();
                    along.push(last + (pair[1].0 - pair[0].0).hypot(pair[1].1 - pair[0].1));
                }
                let total = *along.last().unwrap();
                let count = (total.min(340.) / 2.) as usize + 1;
                let mut samples = Vec::with_capacity(count);
                let mut seg = 0;
                for i in 0..count {
                    let s = i as f64 * 2.;
                    while seg + 2 < along.len() && along[seg + 1] < s {
                        seg += 1;
                    }
                    let f = ((s - along[seg]) / (along[seg + 1] - along[seg]).max(1e-9))
                        .clamp(0., 1.);
                    let (a, b) = (sliced[seg], sliced[seg + 1]);
                    samples.push((a.0 + f * (b.0 - a.0), a.1 + f * (b.1 - a.1)));
                }
                let mut min_target = f64::INFINITY;
                let mut min_offset = f64::INFINITY;
                for i in (0..samples.len()).step_by(5) {
                    let d = i as f64 * 2.;
                    if d > 280. {
                        break;
                    }
                    let forward_only = i < 20;
                    let center = if forward_only { i + 20 } else { i };
                    let end = center + 20;
                    if let Some(sp) =
                        super::approach::compact_turn_speed(&samples, i, 20, center, end, 70.)
                    {
                        let target = (sp * 3.6 * 1.17).max(18.);
                        if target < min_target {
                            min_target = target;
                            min_offset = d;
                        }
                    }
                }
                assert!(
                    min_target <= 25.,
                    "side={side} phase={phase} min_target={min_target:.2}"
                );
                assert!(
                    min_offset <= 120.,
                    "side={side} phase={phase} min_offset={min_offset:.1}"
                );
                let approach = Approach::new(70. / 3.6, 1.5, 1.17, 18.);
                let cap = super::curve_speed(&sliced, &approach, 70., None) * 1.17;
                assert!(cap < 47., "side={side} phase={phase} cap={cap:.2}");
            }
            // Close approach (20 m before first vertex) drops below 25 km/h.
            let near = trim_from(&points, 280.);
            let approach = Approach::new(60. / 3.6, 1.5, 1.17, 18.);
            let near_cap = super::curve_speed(&near, &approach, 70., None) * 1.17;
            assert!(near_cap <= 25., "side={side} near_cap={near_cap:.2}");

            // Once past the exit bend (342 m), the route releases completely.
            let passed = trim_from(&points, 342.);
            assert_eq!(super::curve_speed(&passed, &approach, 70., None), 300.);
        }

        // Small map kinks (<= 29 deg) must not trigger the 40 m circumcircle.
        for angle in [6.0_f64, 12., 20., 29.] {
            let mut samples = Vec::new();
            for i in 0..=120 {
                let s = i as f64 * 2.;
                if s <= 100. {
                    samples.push((s, 0.));
                } else {
                    let rem = s - 100.;
                    samples.push((
                        100. + rem * angle.to_radians().cos(),
                        rem * angle.to_radians().sin(),
                    ));
                }
            }
            assert_eq!(
                super::approach::compact_turn_speed(&samples, 50, 20, 50, 70, 0.),
                None,
                "angle={angle} should not activate 40 m chord"
            );
        }
    }
}

#[cfg(test)]
mod route_update_tests {
    use super::{Error, RouteRef, RouteState};

    #[test]
    fn malformed_binary_routes_cannot_replace_a_selected_path() -> Result<(), Error> {
        let mut state = RouteState::default();
        let path = vec![(127., 37.), (127.001, 37.), (127.002, 37.)];
        assert_eq!(state.select_live(None, Some("phone"), None, false), Some(vec![]));
        assert!(state.stage_binary(path.clone(), true));
        assert_eq!(
            state.select_live(None, Some("phone"), None, false).unwrap().len(),
            3
        );
        state.start_index = 1;
        for (incoming, complete) in [
            (vec![(128., 38.)], false),
            (vec![], false),
            (vec![(128., 38.), (f64::NAN, 38.)], true),
            (vec![(128., f64::INFINITY)], true),
            (vec![(181., 38.)], true),
            (vec![(128., -91.)], true),
        ] {
            assert!(!state.stage_binary(incoming, complete));
            assert!(state.select_live(None, Some("phone"), None, false).is_none());
            assert_eq!(state.points, path);
            assert!(state.active);
            assert_eq!(state.start_index, 1);
        }
        assert!(state.stage_binary(vec![], true));
        assert!(state
            .select_live(None, Some("phone"), None, false)
            .unwrap()
            .is_empty());
        assert!(!state.active && state.points.is_empty());
        Ok(())
    }

    #[test]
    fn external_geometry_and_tbt_never_mix_with_a_saved_mapbox_route() {
        let mut state = RouteState::default();
        let map = |lon| {
            vec![
                super::Coordinate::new(37., lon),
                super::Coordinate::new(37.01, lon),
            ]
        };
        assert_eq!(
            state.select_live(Some(map(127.)), None, None, false),
            Some(map(127.))
        );
        let projected = |points| RouteRef {
            session_id: "phone",
            sequence: 1,
            points,
            onroad: true,
        };
        let phone = [(37., 126.), (37.01, 126.)];
        assert_eq!(
            state.select_live(Some(map(128.)), None, Some(projected(&phone)), false),
            Some(map(126.))
        );
        // Leaving the route may leave the geometry revision unchanged.
        assert_eq!(
            state.select_live(None, None, Some(projected(&[])), false),
            Some(vec![])
        );
        assert!(state
            .select_live(Some(map(129.)), None, Some(projected(&[])), false)
            .is_none());
        assert!(!state.active && state.points.is_empty());
        assert_eq!(
            state.select_live(None, None, Some(projected(&phone)), false),
            Some(map(126.))
        );
        assert_eq!(state.select_live(None, None, None, false), Some(map(129.)));
        assert!(state.select_live(None, None, None, false).is_none());
    }

    #[test]
    fn reconnect_requires_new_legacy_geometry_and_invalid_mapbox_updates_clear() {
        let mut state = RouteState::default();
        let map = vec![super::Coordinate::new(37., 127.)];
        assert!(!state.stage_binary(vec![(126., 36.)], true));
        assert_eq!(
            state.select_live(Some(map.clone()), None, None, false),
            Some(map.clone())
        );
        assert_eq!(state.select_live(None, Some("phone"), None, false), Some(vec![]));
        assert!(state.stage_binary(vec![(126., 36.)], true));
        assert_eq!(
            state.select_live(None, Some("phone"), None, false),
            Some(vec![super::Coordinate::new(36., 126.)])
        );
        assert_eq!(state.select_live(None, Some("another"), None, false), Some(vec![]));
        assert_eq!(state.select_live(None, None, None, false), Some(map));
        assert_eq!(state.select_live(None, Some("phone"), None, false), Some(vec![]));
        let bad = vec![super::Coordinate::new(86., 126.)];
        assert_eq!(state.select_live(Some(bad), None, None, false), Some(vec![]));
        assert!(!state.stage_binary(vec![(126., 36.); super::MAX_ROUTE_POINTS + 1], true));
        assert_eq!(state.select_live(None, Some("phone"), None, false), Some(vec![]));
    }

    #[test]
    fn route_heartbeat_preserves_identity_and_a_clear_replaces_it() {
        let mut state = RouteState::default();
        let map = vec![
            super::Coordinate::new(37., 127.),
            super::Coordinate::new(37.1, 127.),
        ];
        let initial = state.select_live(Some(map.clone()), None, None, false);
        assert_eq!(state.publication(1, initial), Some((1, map.clone())));
        assert!(state.publication(2_000_000_000, None).is_none());
        assert_eq!(state.publication(2_000_000_001, None), Some((1, map)));
        let choice = RouteRef {
            session_id: "v2",
            sequence: 1,
            points: &[],
            onroad: true,
        };
        let clear = state.select_live(None, None, Some(choice), false);
        assert_eq!(
            state.publication(2_000_000_002, clear),
            Some((2_000_000_002, vec![]))
        );
        assert!(!state.stage_binary(vec![(126., 36.)], true));
        assert_eq!(state.select_live(None, Some("legacy"), None, false), Some(vec![]));
    }

    #[test]
    fn a_selected_route_survives_paused_preview_until_source_expiry() -> Result<(), Error> {
        let mut state = RouteState::default();
        let points = [(37., 127.), (37.001, 127.001)];
        let selected = RouteRef {
            session_id: "nav",
            sequence: 1,
            points: &points,
            onroad: false,
        };
        assert!(state.update_borrowed(Some(selected), false)?.is_some());
        for onroad in [false, true] {
            let preview = state.preview(
                super::RouteInput {
                    onroad,
                    active_carrot: 0,
                    position: (127., 37.),
                    heading_deg: 0.,
                    road_limit: 60.,
                    deceleration: 1.5,
                    v_ego: 0.,
                    map_turn_factor: 1.,
                    curve_floor: 25.,
                },
                None,
            )?;
            assert_eq!(preview.speed, 300.);
            assert!(preview.points.is_empty());
            assert!(state.active && state.owned);
            assert_eq!(state.points, [(127., 37.), (127.001, 37.001)]);
        }
        assert!(state.update_borrowed(None, false)?.unwrap().is_empty());
        assert!(!state.active && !state.owned && state.points.is_empty());
        Ok(())
    }

    #[test]
    fn unchanged_route_is_skipped_until_requested_again_or_cleared() -> Result<(), Error> {
        let mut state = RouteState::default();
        let points = [(37., 127.), (37.001, 127.001)];
        let update = || {
            Some(RouteRef {
                session_id: "nav",
                sequence: 1,
                points: &points,
                onroad: true,
            })
        };
        assert!(state.update_borrowed(update(), false)?.is_some());
        assert_eq!(state.points, [(127., 37.), (127.001, 37.001)]);
        assert!(state.update_borrowed(update(), false)?.is_none());
        assert!(state.update_borrowed(update(), true)?.is_some());
        state.active = false;
        assert!(state.update_borrowed(update(), false)?.is_some());
        let cleared = state.update_borrowed(None, false)?.expect("clear route");
        assert!(cleared.is_empty() && !state.active && !state.owned);
        assert!(state.update_borrowed(None, false)?.is_none());
        Ok(())
    }

    #[test]
    fn vehicle_navi_transitions_emit_fresh_route_ids_only_without_mapbox() {
        let mut state = RouteState::default();
        // Initial idle -> stock vNAVI emits empty route with a fresh carrotRouteId.
        let enter = state.select_live(None, None, None, true);
        assert_eq!(enter, Some(vec![]));
        let (id1, coords1) = state.publication(100, enter).unwrap();
        assert!(coords1.is_empty());

        // Steady stock vNAVI does not emit a change.
        assert!(state.select_live(None, None, None, true).is_none());

        // Leaving stock vNAVI emits empty route with a new carrotRouteId.
        let leave = state.select_live(None, None, None, false);
        assert_eq!(leave, Some(vec![]));
        let (id2, coords2) = state.publication(200, leave).unwrap();
        assert!(coords2.is_empty());
        assert!(id2 > id1);

        // When Mapbox geometry is active, stock vNAVI toggles do not trigger transitions.
        let map = vec![
            super::Coordinate::new(37., 127.),
            super::Coordinate::new(37.01, 127.01),
        ];
        let mb = state.select_live(Some(map.clone()), None, None, false);
        assert_eq!(mb, Some(map));
        assert!(state.select_live(None, None, None, true).is_none());
        assert!(state.select_live(None, None, None, false).is_none());
    }
}
