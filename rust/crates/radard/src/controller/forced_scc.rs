use super::{constants::*, scc, Controller};
use crate::{
    model::{Model, VisionLead},
    path::Path,
    point::Point,
    predictor::CutOutPredictor,
    primary::{constants::VISION_RADAR_MAX_DISTANCE_ERROR_M, VisionMatch},
};

const BESIDE_PATH_M: f64 = 2.5;

// Mode 3 only, after accepting the SCC fallback. Report the corresponding
// measured front track when present so a single vehicle retains its identity.
pub(super) fn front_body(
    scc: &VisionMatch,
    points: &[Point],
    path: &Path,
    vision: Option<VisionLead>,
) -> Option<VisionMatch> {
    let (_, _, point, d_path) = points
        .iter()
        .filter_map(|point| {
            let distance = (point.d_rel - scc.point.d_rel).abs();
            let speed = (point.v_lead - scc.point.v_lead).abs();
            if point.source != "frontRadar" || !point.measured || !(distance <= 2. && speed <= 1.) {
                return None;
            }
            let offset = path.project(point.d_rel, point.y_rel).d_path;
            (offset.abs() < BESIDE_PATH_M).then_some((distance, speed, point, offset))
        })
        .min_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.total_cmp(&b.1)))?;
    let probability = vision
        .filter(|v| (v.d_rel - point.d_rel).abs() <= VISION_RADAR_MAX_DISTANCE_ERROR_M)
        .map_or(0., |v| v.probability);
    Some(VisionMatch {
        point: point.clone(),
        d_path,
        probability,
        score: scc.score,
    })
}
fn evidence(
    scc: &Point,
    points: &[Point],
    path: &Path,
    vision: Option<VisionLead>,
    model: &Model,
) -> (bool, bool) {
    if matches!(
        model.lane_change_state.as_str(),
        "preLaneChange" | "laneChangeStarting" | "laneChangeFinishing"
    ) && scc.v_lead < 5.
    {
        return (false, true);
    }
    if vision.is_some_and(|v| {
        v.probability >= 0.5
            && (v.d_rel - scc.d_rel).abs()
                <= SCC_PHYSICAL_MATCH_MIN_DREL_M.max(scc.d_rel * SCC_PHYSICAL_MATCH_DREL_FRACTION)
            && v.y_rel.abs() <= 2.
    }) {
        return (false, true);
    }
    let supports: Vec<_> = [
        scc::physical_support(
            scc,
            points.iter().filter(|p| p.source == "frontRadar"),
            path,
            false,
        ),
        scc::physical_support(scc, points.iter().filter(|p| p.corner()), path, false),
    ]
    .into_iter()
    .flatten()
    .collect();
    if supports.is_empty() {
        return (false, false);
    }
    let offsets: Vec<_> = supports
        .iter()
        .map(|p| path.project(p.d_rel, p.y_rel).d_path.abs())
        .collect();
    if offsets.iter().copied().fold(f64::INFINITY, f64::min) < 2.
        || supports.iter().any(|p| p.y_rel.abs() < 2.)
    {
        return (false, true);
    }
    let agree = supports.len() < 2
        || (supports[0].y_rel - supports[1].y_rel).abs() <= SCC_CORNER_MATCH_MAX_YREL_DELTA_M;
    let beside = offsets.iter().copied().fold(f64::NEG_INFINITY, f64::max) >= BESIDE_PATH_M
        && (agree || offsets.iter().all(|v| *v >= BESIDE_PATH_M));
    (beside, false)
}
impl<P: CutOutPredictor> Controller<P> {
    pub(super) fn reject_forced_scc(
        &mut self,
        scc: &Point,
        points: &[Point],
        path: &Path,
        vision: Option<VisionLead>,
        model: &Model,
        time: f64,
    ) -> bool {
        let continuous = self._forced_scc_previous.as_ref().is_some_and(|(t, p)| {
            let dt = time - t;
            (0.0..=1.).contains(&dt)
                && scc.identity() == p.identity()
                && (scc.d_rel - (p.d_rel + p.v_rel * dt)).abs() <= 2.
                && (scc.v_rel - p.v_rel).abs() <= 3.
        });
        if !continuous {
            self.forced_scc_rejected_s = None;
        }
        self._forced_scc_previous = Some((time, scc.clone()));
        let (beside, in_lane) = evidence(scc, points, path, vision, model);
        if in_lane {
            self.forced_scc_rejected_s = None;
            return false;
        }
        if beside {
            self.forced_scc_rejected_s = Some(time);
            return true;
        }
        self.forced_scc_rejected_s
            .is_some_and(|t| (0.0..=1.).contains(&(time - t)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::point::TrackId;

    fn body(id: i128, distance: f64, speed: f64, y: f64) -> Point {
        Point {
            source: "frontRadar".into(),
            measured: true,
            track_id: TrackId(id),
            d_rel: distance,
            v_lead: speed,
            y_rel: y,
            ..Default::default()
        }
    }

    fn fallback() -> VisionMatch {
        let mut point = body(0, 50., 20., 0.);
        point.source = "scc".into();
        VisionMatch {
            point,
            d_path: 0.,
            probability: 0.,
            score: 0.7,
        }
    }

    #[test]
    fn mode_three_prefers_range_then_speed_then_original_order() {
        let path = Path::new(&[[0., 0.], [120., 0.]]).unwrap();
        let points = [
            body(3, 51., 20., 0.),
            body(4, 50., 19., 0.),
            body(5, 50., 19.5, 1.),
            body(6, 50., 20.5, 0.),
        ];
        let vision = VisionLead {
            probability: 0.8,
            d_rel: 65.,
            ..Default::default()
        };
        let matched = front_body(&fallback(), &points, &path, Some(vision)).unwrap();
        assert_eq!(matched.point.track_id, TrackId(5));
        assert_eq!(matched.d_path.abs(), 1.);
        assert_eq!((matched.score, matched.probability), (0.7, 0.8));
        let distant = VisionLead {
            d_rel: 65.1,
            ..vision
        };
        assert_eq!(
            front_body(&fallback(), &points, &path, Some(distant))
                .unwrap()
                .probability,
            0.
        );
    }

    #[test]
    fn same_body_requires_a_measured_in_path_front_track() {
        let path = Path::new(&[[0., 0.], [120., 0.]]).unwrap();
        let mut corner = body(7, 50., 20., 0.);
        corner.source = "corner235".into();
        let mut predicted = body(8, 50., 20., 0.);
        predicted.measured = false;
        let invalid = [
            corner,
            predicted,
            body(1, 52.01, 20., 0.),
            body(2, 50., 21.01, 0.),
            body(3, 50., 20., 2.5),
            body(4, 50., 20., -2.5),
            body(5, f64::NAN, 20., 0.),
        ];
        assert!(front_body(&fallback(), &invalid, &path, None).is_none());
        assert!(front_body(&fallback(), &[body(6, 52., 19., 2.49)], &path, None).is_some());
    }
}
