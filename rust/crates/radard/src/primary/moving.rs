use super::{constants::*, Matcher, VisionMatch};
use crate::{
    math::{maximum, minimum},
    model::VisionLead,
    path::Path,
    point::Point,
};

fn laplacian(value: f64, mean: f64, scale: f64) -> f64 {
    let scale = maximum(scale.abs(), 0.1);
    (-(value - mean).abs() / scale).exp() / (2. * scale)
}

impl Matcher {
    pub fn match_moving(
        &mut self,
        vision: Option<VisionLead>,
        points: &[Point],
        path: &Path,
    ) -> Option<VisionMatch> {
        let Some(vision) = vision else {
            self.reset_moving();
            return None;
        };
        let high = vision.probability >= VISION_LEAD_MIN_PROB;
        let holding = !high
            && vision.probability > VISION_LEAD_HOLD_MIN_PROB
            && self.last_identity.is_some()
            && self.low_probability_hold_frames < VISION_LEAD_HOLD_MAX_FRAMES;
        if !high && !holding {
            self.reset_moving();
            return None;
        }
        let velocity_tolerance = maximum(
            5.,
            vision.velocity.abs()
                * (0.3 + 0.2 * minimum(maximum((vision.probability - 0.8) / 0.18, 0.), 1.)),
        );
        let distance_tolerance = maximum(
            maximum(5., vision.d_rel * 0.25),
            minimum(
                VISION_MATCH_XSTD_MAX_M,
                vision.x_std.abs() * VISION_MATCH_XSTD_SIGMA,
            ),
        );
        let mut candidates = Vec::new();
        for point in points {
            if point.source != "frontRadar" && point.source != "scc" {
                continue;
            }
            let held = self.last_identity.as_ref() == Some(&point.identity());
            if holding && !held {
                continue;
            }
            if !held && self.fresh_stationary_blocked(point) {
                continue;
            }
            if !(0.5 < point.d_rel && point.d_rel < 180.) {
                continue;
            }
            let score = laplacian(point.d_rel, vision.d_rel, vision.x_std)
                * if point.source == "scc" {
                    1.
                } else {
                    laplacian(point.y_rel, vision.y_rel, vision.y_std)
                }
                * laplacian(point.v_lead, vision.velocity, vision.v_std);
            let velocity_error = (point.v_lead - vision.velocity).abs();
            if (!held && score < VISION_MATCH_FRESH_MIN_SCORE)
                || (point.d_rel - vision.d_rel).abs() > VISION_RADAR_MAX_DISTANCE_ERROR_M
                || (point.d_rel - vision.d_rel).abs()
                    >= distance_tolerance
                        + if held {
                            VISION_MATCH_DISTANCE_HYSTERESIS_M
                        } else {
                            0.
                        }
                || (point.source != "scc" && (point.y_rel - vision.y_rel).abs() >= 2.)
                || !(velocity_error < velocity_tolerance
                    || (point.v_lead > 3.
                        && velocity_error < maximum(velocity_tolerance * 3., 20.)))
            {
                continue;
            }
            let d_path = if point.source == "scc" {
                0.
            } else {
                path.project(point.d_rel, point.y_rel).d_path
            };
            if d_path.abs()
                > if held {
                    VISION_MATCH_HELD_MAX_DPATH_M
                } else {
                    VISION_MATCH_FRESH_MAX_DPATH_M
                }
            {
                continue;
            }
            candidates.push(VisionMatch {
                point: point.clone(),
                probability: vision.probability,
                score,
                d_path,
            });
        }
        if candidates.is_empty() {
            self.reset_moving();
            return None;
        }
        if candidates
            .iter()
            .any(|candidate| candidate.point.source == "frontRadar")
        {
            candidates.retain(|candidate| candidate.point.source == "frontRadar");
        }
        let mut selected = candidates.remove(0);
        for candidate in candidates {
            let candidate_key = (
                candidate.score,
                -(candidate.point.d_rel - vision.d_rel).abs(),
            );
            let selected_key = (selected.score, -(selected.point.d_rel - vision.d_rel).abs());
            if candidate_key > selected_key {
                selected = candidate;
            }
        }
        self.last_identity = Some(selected.point.identity());
        self.low_probability_hold_frames = if holding {
            self.low_probability_hold_frames + 1
        } else {
            0
        };
        if let Some(time_s) = self._match_time_s {
            self._moving_selected = Some((time_s, selected.point.clone()));
        }
        Some(selected)
    }

    pub(super) fn fresh_stationary_blocked(&self, point: &Point) -> bool {
        point.v_lead.abs() <= FRESH_STATIONARY_GATE_MAX_ABS_VLEAD_MPS
            && self._fresh_stationary_shield_d_rel.is_some_and(|shield| {
                point.d_rel + STATIONARY_CLOSER_THAN_MOVING_MIN_DREL_GAIN_M < shield
                    && shield <= point.d_rel + MOVING_LEAD_SHIELD_MAX_GAP_M
            })
            && !self.continues_last_selection(point)
    }

    pub(super) fn continues_last_selection(&self, point: &Point) -> bool {
        let (Some((last_s, last)), Some(match_time_s)) =
            (self._moving_selected.as_ref(), self._match_time_s)
        else {
            return false;
        };
        let dt = match_time_s - *last_s;
        0.0 < dt
            && dt <= VISION_LEAD_MAX_GAP_S
            && (point.d_rel - (last.d_rel + last.v_rel * dt)).abs()
                <= VISION_LEAD_MAX_POSITION_JUMP_M
            && (point.y_rel - last.y_rel).abs() <= MOVING_LEAD_SHIELD_MAX_DPATH_M
            && (point.v_lead - last.v_lead).abs() <= VISION_LEAD_MAX_SPEED_JUMP_MPS
    }

    pub(super) fn vision_jumped(
        &self,
        vision: Option<VisionLead>,
        time_s: Option<f64>,
        v_ego: Option<f64>,
    ) -> bool {
        let (Some(vision), Some(time_s), Some((last_s, last))) =
            (vision, time_s, self._vision_previous)
        else {
            return false;
        };
        let dt = time_s - last_s;
        if !(0.0 < dt && dt <= VISION_LEAD_MAX_GAP_S) {
            return true;
        }
        let position_ok = v_ego.is_none_or(|v_ego| {
            (vision.d_rel - (last.d_rel + (last.velocity - v_ego) * dt)).abs()
                <= VISION_LEAD_MAX_POSITION_JUMP_M
        });
        !position_ok || (vision.velocity - last.velocity).abs() > VISION_LEAD_MAX_SPEED_JUMP_MPS
    }

    pub(super) fn fresh_stationary_shield(
        &self,
        points: &[Point],
        path: &Path,
        time_s: Option<f64>,
    ) -> Option<f64> {
        let time_s = time_s?;
        let mut shield: Option<f64> = None;
        for point in points {
            let observed_since = self
                ._observed_since_s
                .get(&point.identity())
                .copied()
                .unwrap_or(time_s);
            if point.source != "frontRadar"
                || !point.measured
                || point.radar_track_state < STATIONARY_RADAR_ONLY_FRONT_MIN_TRACK_STATE
                || !(0.5 < point.d_rel && point.d_rel < 180.0)
                || point.v_lead <= STATIONARY_MAX_ABS_VLEAD_MPS
                || time_s - observed_since < VISION_CORROBORATED_MIN_OBSERVED_S
                || path.project(point.d_rel, point.y_rel).d_path.abs()
                    > MOVING_LEAD_SHIELD_MAX_DPATH_M
            {
                continue;
            }
            shield = Some(match shield {
                None => point.d_rel,
                Some(current) => minimum(current, point.d_rel),
            });
        }
        shield
    }
}
