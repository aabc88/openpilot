mod approach;
use crate::{
    geometry::{path_after_distance, Point},
    geos::Geos,
    Error,
};
pub use approach::{
    backward_route_speed, route_curvatures, route_horizon, route_turn_speed_preview,
};
use approach::{RouteGeometry, DISPLAY_M, ROUTE_STEP_M};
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
    #[serde(skip)]
    pub(crate) geometry: Option<RouteGeometry>,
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
pub struct RouteRef<'a> {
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
            self.geometry = None;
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
    pub fn select_live(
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
        self.geometry = None;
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
        self.geometry = None;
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

    /// Match `origin/main` `ssikssik_man.py::ssikssik_navi_route()` +
    /// `route_speed.py`: cache `RouteGeometry` for the received polyline,
    /// apply factor/floor to physical targets before approach planning, and
    /// return the 300 m rotated display path.
    pub fn preview(
        &mut self,
        input: RouteInput,
        _geos: Option<&Geos>,
    ) -> Result<RouteOutput, Error> {
        if !input.onroad || !self.active || (input.active_carrot <= 1 && !self.navd_active) {
            // A selected route can arrive before ignition. Pausing computation
            // must not consume that selection. Legacy packets without an owner
            // still expire on disconnect.
            if input.onroad && self.active && !self.navd_active && input.active_carrot <= 1 {
                self.points.clear();
                self.geometry = None;
                self.active = false;
            }
            self.last_active_carrot = input.active_carrot;
            return Ok(RouteOutput {
                points: Vec::new(),
                distances: Vec::new(),
                speed: 300.,
            });
        }
        let path = path_after_distance(self.start_index, &self.points, input.position, 0.);
        self.start_index = path.start_index;
        let Some(reference) = path.closest else {
            return Ok(RouteOutput {
                points: Vec::new(),
                distances: Vec::new(),
                speed: 300.,
            });
        };
        let needs_rebuild = self
            .geometry
            .as_ref()
            .is_none_or(|g| g.coordinates() != self.points.as_slice());
        if needs_rebuild {
            self.geometry = RouteGeometry::new(&self.points);
        }
        let Some(geometry) = self.geometry.as_ref() else {
            return Ok(RouteOutput {
                points: Vec::new(),
                distances: Vec::new(),
                speed: 300.,
            });
        };
        let index = usize::try_from(self.start_index).unwrap_or(0);
        let at = geometry.position(index, reference);
        let horizon = route_horizon(input.v_ego, input.deceleration);
        let (points, distances, speeds) = geometry.speeds(at, horizon, input.road_limit);
        // Plan against the same physical targets that serv/tick will select.
        // Apply the user's factor/floor before braking, not to the braking slope.
        let factor = if input.map_turn_factor.is_finite() {
            input.map_turn_factor.max(0.01)
        } else {
            1.
        };
        let floor = if input.curve_floor.is_finite() {
            input.curve_floor
        } else {
            0.
        };
        let targets: Vec<f64> = speeds.iter().map(|&s| (s * factor).max(floor)).collect();
        let lead_positions: Vec<f64> = distances
            .iter()
            .take(targets.len())
            .map(|&d| at + d)
            .collect();
        let lead_mask = geometry.extra_lead_mask(&lead_positions);
        let speed = route_turn_speed_preview(
            &targets,
            ROUTE_STEP_M,
            input.v_ego,
            input.deceleration,
            Some(&lead_mask),
        ) / factor;

        // Keep the existing display coordinate convention and 300 m display horizon.
        let heading = input.heading_deg.to_radians();
        let (sin_h, cos_h) = (heading.sin(), heading.cos());
        let visible = distances.partition_point(|&d| d <= DISPLAY_M);
        let rotated: Vec<Point> = points[..visible]
            .iter()
            .map(|&(x, y)| (x * sin_h + y * cos_h, x * cos_h - y * sin_h))
            .collect();
        Ok(RouteOutput {
            points: rotated,
            distances: distances[..visible].to_vec(),
            speed,
        })
    }
}

#[cfg(test)]
mod route_preview_tests {
    use super::{
        route_horizon, route_turn_speed_preview, Coordinate, Error, Point, RouteGeometry,
        RouteInput, RouteState, ROUTE_STEP_M,
    };

    fn lonlat(points: &[Point]) -> Vec<Point> {
        let scale = 40_008_000. / 360.;
        let cos_lat = 37_f64.to_radians().cos();
        points
            .iter()
            .map(|&(x, y)| (127. + x / (scale * cos_lat), 37. + y / scale))
            .collect()
    }

    fn state_from_xy(points: &[Point]) -> (RouteState, Vec<Point>) {
        let ll = lonlat(points);
        let coords: Vec<Coordinate> = ll.iter().map(|&(lon, lat)| Coordinate::new(lat, lon)).collect();
        let mut state = RouteState::default();
        state.send_routes(&coords, true).unwrap();
        (state, ll)
    }

    #[test]
    fn production_uses_physical_targets_once_and_reuses_geometry_cache() -> Result<(), Error> {
        for (factor, floor) in [(1., 18.), (1.17, 18.), (0.8, 30.)] {
            let (mut state, ll) = state_from_xy(&[(0., 0.), (200., 0.), (200., 200.)]);
            let make_input = || RouteInput {
                onroad: true,
                active_carrot: 2,
                position: ll[0],
                heading_deg: 90.,
                road_limit: 0.,
                deceleration: 1.5,
                v_ego: 20.,
                map_turn_factor: factor,
                curve_floor: floor,
            };
            let first = state.preview(make_input(), None)?;
            assert!(state.geometry.is_some());
            let second = state.preview(make_input(), None)?;
            assert_eq!(first.speed, second.speed);
            assert_eq!(first.points, second.points);
            assert_eq!(first.distances, second.distances);

            let g = RouteGeometry::new(&ll).unwrap();
            let (_, distances, raw) = g.speeds(0., route_horizon(20., 1.5), 0.);
            let targets: Vec<f64> = raw.iter().map(|&s| (s * factor).max(floor)).collect();
            let positions: Vec<f64> = distances.iter().take(targets.len()).copied().collect();
            let mask = g.extra_lead_mask(&positions);
            let expected = route_turn_speed_preview(&targets, ROUTE_STEP_M, 20., 1.5, Some(&mask));
            assert!(
                (first.speed * factor - expected).abs() < 1e-6,
                "factor={factor} floor={floor} got={} expected={expected}",
                first.speed * factor
            );
            assert_eq!(first.distances.last().copied(), Some(300.));
            assert_eq!(first.points.len(), 31);
            // Facing east (90 deg): 100 m east is (100, 0); (200 E, 100 N) is (200, -100).
            assert!((first.points[10].0 - 100.).abs() < 1e-3);
            assert!(first.points[10].1.abs() < 1e-3);
            assert!((first.points[30].0 - 200.).abs() < 1e-3);
            assert!((first.points[30].1 + 100.).abs() < 1e-3);
        }
        Ok(())
    }

    #[test]
    fn compact_multi_vertex_turn_and_passed_bend_release_through_preview() -> Result<(), Error> {
        let mut pts = vec![(0., 0.), (300., 0.)];
        let mut heading = 0.0_f64;
        for (turn, length) in [(-38.6_f64, 8.5), (-11.1, 6.), (-10.2, 26.), (-24.7, 200.)] {
            heading += turn.to_radians();
            let &(x, y) = pts.last().unwrap();
            pts.push((x + length * heading.cos(), y + length * heading.sin()));
        }
        let (mut state, ll) = state_from_xy(&pts);
        let at_280 = lonlat(&[(280., 0.)])[0];
        let near = state.preview(
            RouteInput {
                onroad: true,
                active_carrot: 2,
                position: at_280,
                heading_deg: 90.,
                road_limit: 70.,
                deceleration: 1.5,
                v_ego: 60. / 3.6,
                map_turn_factor: 1.17,
                curve_floor: 18.,
            },
            None,
        )?;
        assert!(
            near.speed * 1.17 <= 25.,
            "compact turn near cap={:.2}",
            near.speed * 1.17
        );

        // Past the exit bend on the final straight leg, route speed releases to 300 km/h.
        let p4 = pts[4];
        let p5 = pts[5];
        let mid_exit = lonlat(&[(0.5 * (p4.0 + p5.0), 0.5 * (p4.1 + p5.1))])[0];
        let passed = state.preview(
            RouteInput {
                onroad: true,
                active_carrot: 2,
                position: mid_exit,
                heading_deg: 0.,
                road_limit: 70.,
                deceleration: 1.5,
                v_ego: 60. / 3.6,
                map_turn_factor: 1.17,
                curve_floor: 18.,
            },
            None,
        )?;
        assert!(
            (passed.speed - 300.).abs() < 1e-6,
            "passed bend should release to 300, got {}",
            passed.speed
        );
        // Replacing points invalidates cached RouteGeometry.
        let straight = [Coordinate::new(37., 127.), Coordinate::new(37., 127.005)];
        state.send_routes(&straight, true)?;
        assert!(state.geometry.is_none());
        let straight_out = state.preview(
            RouteInput {
                onroad: true,
                active_carrot: 2,
                position: ll[0],
                heading_deg: 90.,
                road_limit: 60.,
                deceleration: 1.5,
                v_ego: 20.,
                map_turn_factor: 1.,
                curve_floor: 20.,
            },
            None,
        )?;
        assert!((straight_out.speed - 300.).abs() < 1e-6);
        Ok(())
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
        let offroad = state.preview(
            super::RouteInput {
                onroad: false,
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
        assert_eq!(offroad.speed, 300.);
        assert!(offroad.points.is_empty());
        assert!(state.active && state.owned);
        assert_eq!(state.points, [(127., 37.), (127.001, 37.001)]);

        // Going onroad previews directly from RouteGeometry without needing GEOS.
        let onroad = state.preview(
            super::RouteInput {
                onroad: true,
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
        assert_eq!(onroad.speed, 300.);
        assert!(!onroad.points.is_empty());
        assert!(state.active && state.owned);
        assert_eq!(state.points, [(127., 37.), (127.001, 37.001)]);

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
