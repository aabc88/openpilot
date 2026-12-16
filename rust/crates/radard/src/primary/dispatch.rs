use super::{constants::*, stationary_geometry::equivalent, Frame, Matcher, VisionMatch};
use crate::{point::Point, scope::turning_entry_allowed};
use std::{borrow::Cow, collections::HashSet};

impl Matcher {
    pub fn update(
        &mut self,
        frame: &Frame<'_>,
        stationary_points: Option<&[Point]>,
    ) -> Option<VisionMatch> {
        self.update_vision_fallback(frame.vision);
        let mut points = Cow::Borrowed(frame.points);
        self._match_time_s = frame.time;
        let v_ego = points
            .iter()
            .find(|point| point.measured)
            .map(|point| point.v_lead - point.v_rel);
        if frame.vision.is_none() || self.vision_jumped(frame.vision, frame.time, v_ego) {
            self._vision_continuous_frames = 0;
        } else if self._vision_previous.is_none() {
            // A lead seen for the first time (jam tail, car pulling in from the side) is not a jump.
            self._vision_continuous_frames = FRESH_STATIONARY_VISION_CONTINUITY_FRAMES;
        } else {
            self._vision_continuous_frames = self._vision_continuous_frames.saturating_add(1);
        }
        self._vision_previous = frame.time.zip(frame.vision);
        let mut stationary_points: Vec<_> = stationary_points
            .unwrap_or(frame.points)
            .iter()
            .filter(|point| point.source != "scc")
            .cloned()
            .collect();
        if frame.yaw_rate.is_finite()
            && frame.yaw_rate.abs() >= STATIONARY_TURN_MIN_ABS_YAW_RATE_RAD_S
        {
            stationary_points.retain(|point| {
                !(point.corner()
                    && !self
                        .stationary_identity
                        .as_ref()
                        .is_some_and(|id| point.has_identity(id))
                    && frame.vision.is_none_or(|vision| {
                        vision.probability < STATIONARY_TURN_CORNER_MIN_VISION_PROB
                    })
                    && (point.v_lead.abs() <= STATIONARY_MAX_ABS_VLEAD_MPS
                        || !turning_entry_allowed(
                            point,
                            frame.path.project(point.d_rel, point.y_rel).d_path,
                            frame.yaw_rate,
                            false,
                        )))
            });
        }
        if let Some(now) = frame.time.filter(|now| now.is_finite()) {
            let mut current = HashSet::new();
            for point in points
                .iter()
                .chain(&stationary_points)
                .filter(|point| point.measured)
            {
                if !current.insert((point.source.as_str(), point.track_id)) {
                    continue;
                }
                let identity = point.identity();
                if self._observed_last_s.get(&identity).is_none_or(|last| {
                    now < *last || now - last > VISION_CORROBORATED_MAX_OBSERVATION_GAP_S
                }) {
                    self._observed_since_s.insert(identity.clone(), now);
                }
                self._observed_last_s.insert(identity, now);
            }
            self._observed_last_s.retain(|_, last| {
                (0. ..=VISION_CORROBORATED_MAX_OBSERVATION_GAP_S).contains(&(now - *last))
            });
            if self._observed_last_s.len() != self._observed_since_s.len() {
                self._observed_since_s
                    .retain(|id, _| self._observed_last_s.contains_key(id));
            }
        } else {
            self._observed_since_s.clear();
            self._observed_last_s.clear();
        }
        self.update_corner_motion_history(&stationary_points, frame.time);
        self.update_front_evidence(
            frame.vision,
            &stationary_points,
            frame.path,
            frame.time,
            frame.yaw_rate,
        );
        let conflicts = self.moving_vision_conflicts(
            frame.vision,
            &stationary_points,
            frame.path,
            frame.time,
            frame.yaw_rate,
        );
        if !conflicts.is_empty() {
            for identity in &conflicts {
                self._stationary_front_evidence.shift_remove(identity);
            }
            points
                .to_mut()
                .retain(|point| !conflicts.contains(&point.identity()));
            stationary_points.retain(|point| !conflicts.contains(&point.identity()));
            if self
                .stationary_identity
                .as_ref()
                .is_some_and(|identity| conflicts.contains(identity))
                || self
                    ._stationary_pending_identity
                    .as_ref()
                    .is_some_and(|identity| conflicts.contains(identity))
            {
                self.reset_stationary();
            }
            if self
                .last_identity
                .as_ref()
                .is_some_and(|identity| conflicts.contains(identity))
            {
                self.reset_moving();
            }
        }
        let stationary_frame = Frame {
            points: &stationary_points,
            ..*frame
        };
        let mut stationary = self.match_stationary(&stationary_frame);
        self._fresh_stationary_shield_d_rel =
            if self._vision_continuous_frames < FRESH_STATIONARY_VISION_CONTINUITY_FRAMES {
                self.fresh_stationary_shield(&points, frame.path, frame.time)
            } else {
                None
            };
        let moving = self.match_moving(frame.vision, &points, frame.path);
        let mut outputs = stationary_points;
        if let Some(allowed) = frame.allowed_output_sources {
            outputs.retain(|point| allowed.contains(&point.source));
        }
        let closing = self.match_closing_range(
            frame.vision,
            &outputs,
            frame.path,
            frame.time,
            frame.yaw_rate,
        );
        let far = self.match_far_corroborated(frame.vision, &outputs, frame.path, frame.time);
        if self.closer_handoff_ready(
            stationary.as_ref(),
            moving.as_ref(),
            frame.vision,
            frame.time,
        ) {
            if let Some(((matched, vision), now)) =
                moving.as_ref().zip(frame.vision).zip(frame.time)
            {
                self.adopt_closer_handoff(matched, vision, now);
                stationary = Some(matched.clone());
            }
        }
        let regular = if let Some((stationary, moving)) = stationary
            .as_ref()
            .zip(moving.as_ref())
            .filter(|(stationary, moving)| {
                (stationary.point.track_id != moving.point.track_id
                    || stationary.point.source != moving.point.source)
                    && !equivalent(&stationary.point, &moving.point)
                    && moving.point.v_lead.abs() > STATIONARY_MAX_ABS_VLEAD_MPS
            }) {
            let closer = stationary.point.source == "frontRadar"
                && stationary.point.measured
                && stationary.point.radar_track_state
                    >= STATIONARY_RADAR_ONLY_FRONT_MIN_TRACK_STATE
                && stationary.point.d_rel + STATIONARY_CLOSER_THAN_MOVING_MIN_DREL_GAIN_M
                    < moving.point.d_rel
                && stationary.d_path.abs() <= STATIONARY_RADAR_ONLY_FRONT_FAR_MAX_DPATH_M;
            if closer {
                Some(stationary.clone())
            } else {
                self.reset_stationary();
                Some(moving.clone())
            }
        } else {
            stationary.or_else(|| moving.clone())
        };
        let radar_moving = self.match_radar_moving(&outputs, frame.path, frame.time);
        if let Some(regular) = regular {
            if let Some((_, radar)) = moving
                .as_ref()
                .zip(radar_moving.as_ref())
                .filter(|(moving, radar)| radar.point.d_rel < moving.point.d_rel)
            {
                self.last_identity = Some(radar.point.identity());
                self.low_probability_hold_frames = 0;
                return Some(radar.clone());
            }
            return Some(regular);
        }
        let corroborated = self
            .match_corroborated(frame.vision, &outputs, frame.path, frame.time)
            .or(closing.or(far));
        if radar_moving.as_ref().is_some_and(|radar| {
            corroborated
                .as_ref()
                .is_none_or(|corroborated| radar.point.d_rel < corroborated.point.d_rel)
        }) {
            radar_moving
        } else {
            corroborated
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::constants::FRESH_STATIONARY_VISION_CONTINUITY_FRAMES;
    use super::{Frame, Matcher, Point};
    use crate::{model::VisionLead, path::Path, point::TrackId};

    fn front_point(id: i128, d_rel: f64, y_rel: f64, v_lead: f64, v_ego: f64) -> Point {
        Point {
            track_id: TrackId(id),
            source: "frontRadar".into(),
            d_rel,
            y_rel,
            v_rel: v_lead - v_ego,
            v_lead,
            measured: true,
            radar_track_state: 3,
            ..Point::default()
        }
    }

    fn vision_lead(d_rel: f64, velocity: f64, probability: f64) -> VisionLead {
        VisionLead {
            probability,
            d_rel,
            y_rel: 0.0,
            velocity,
            x_std: 2.0,
            y_std: 0.5,
            v_std: 1.5,
            acceleration: 0.0,
        }
    }

    #[test]
    fn observed_age_survives_short_gaps_but_not_missing_or_reversed_time() {
        let path = Path::new(&[[0., 0.], [80., 0.]]).unwrap();
        let points = [Point {
            track_id: TrackId(8),
            source: "frontRadar".into(),
            measured: true,
            d_rel: 30.,
            ..Point::default()
        }];
        let id = points[0].identity();
        let mut matcher = Matcher::default();
        let mut observed = |time, present: bool| {
            let frame = Frame {
                vision: None,
                points: if present { &points } else { &[] },
                path: &path,
                time,
                prefer_corner: false,
                prefer_primary: true,
                yaw_rate: 0.,
                allowed_output_sources: None,
            };
            let _ = matcher.update(&frame, None);
            matcher._observed_since_s.get(&id).copied()
        };
        assert_eq!(observed(Some(1.), true), Some(1.));
        assert_eq!(observed(Some(1.1), false), Some(1.));
        assert_eq!(observed(Some(0.99), false), None);
        assert_eq!(observed(Some(1.12), true), Some(1.12));
        assert_eq!(observed(None, false), None);
        assert_eq!(observed(Some(1.13), true), Some(1.13));
        assert_eq!(observed(Some(1.3), false), None);
    }

    #[test]
    fn tunnel_reflector_blocked_after_vision_jump_with_active_moving_shield() {
        let path = Path::new(&[[0., 0.], [100., 0.], [180., 0.]]).unwrap();
        let v_ego = 20.8;
        let mut matcher = Matcher::default();

        for i in 0..10 {
            let t = f64::from(i) * 0.05;
            let points = [
                front_point(38, 40.0, 0.0, 22.3, v_ego),
                front_point(42, 29.0 - f64::from(i), -0.1, 0.0, v_ego),
            ];
            let frame = Frame {
                vision: Some(vision_lead(40.0, 22.3, 0.95)),
                points: &points,
                path: &path,
                time: Some(t),
                prefer_corner: false,
                prefer_primary: true,
                yaw_rate: 0.0,
                allowed_output_sources: None,
            };
            let matched = matcher.update(&frame, None).expect("real lead matched");
            assert_eq!(matched.point.track_id, TrackId(38));
        }

        // Vision jumps onto the stationary reflector for 3 frames (continuous_frames = 0, 1, 2):
        // the moving lead at 40 m shields the reflector until continuity reaches 3 frames.
        for i in 0_u8..3 {
            let t = 0.50 + f64::from(i) * 0.05;
            let d = 19.0 - f64::from(i);
            let points = [
                front_point(38, 40.0, 0.0, 22.3, v_ego),
                front_point(42, d + 3.5, -0.1, 0.0, v_ego),
            ];
            let frame = Frame {
                vision: Some(vision_lead(d, 3.8, 0.995)),
                points: &points,
                path: &path,
                time: Some(t),
                prefer_corner: false,
                prefer_primary: true,
                yaw_rate: 0.0,
                allowed_output_sources: None,
            };
            let matched = matcher.update(&frame, None);
            assert_eq!(matcher._vision_continuous_frames, usize::from(i));
            assert_eq!(matcher._fresh_stationary_shield_d_rel, Some(40.0));
            assert_ne!(
                matched.as_ref().map(|m| m.point.track_id),
                Some(TrackId(42)),
                "reflector should stay blocked on jump frame {i}"
            );
        }

        // Once vision stays continuous for FRESH_STATIONARY_VISION_CONTINUITY_FRAMES, the gate lifts.
        let points = [
            front_point(38, 40.0, 0.0, 22.3, v_ego),
            front_point(42, 19.5, -0.1, 0.0, v_ego),
        ];
        let frame = Frame {
            vision: Some(vision_lead(16.0, 3.8, 0.995)),
            points: &points,
            path: &path,
            time: Some(0.65),
            prefer_corner: false,
            prefer_primary: true,
            yaw_rate: 0.0,
            allowed_output_sources: None,
        };
        let matched = matcher.update(&frame, None).expect("target adopted after dwell");
        assert_eq!(
            matcher._vision_continuous_frames,
            FRESH_STATIONARY_VISION_CONTINUITY_FRAMES
        );
        assert_eq!(matcher._fresh_stationary_shield_d_rel, None);
        assert_eq!(matched.point.track_id, TrackId(42));
    }

    #[test]
    fn first_appearance_vision_stopped_queue_not_blocked_by_shield() {
        let path = Path::new(&[[0., 0.], [100., 0.], [180., 0.]]).unwrap();
        let v_ego = 20.8;
        let mut matcher = Matcher::default();

        for i in 0..10 {
            let t = f64::from(i) * 0.05;
            let rolling_d = 105.0 + (6.0 - v_ego) * t;
            let points = [front_point(95, rolling_d, 0.0, 6.0, v_ego)];
            let frame = Frame {
                vision: None,
                points: &points,
                path: &path,
                time: Some(t),
                prefer_corner: false,
                prefer_primary: true,
                yaw_rate: 0.0,
                allowed_output_sources: None,
            };
            let _ = matcher.update(&frame, None);
        }

        // First appearance (None -> stopped queue) with a moving shield 17.6 m beyond it.
        let points = [
            front_point(95, 97.6, 0.0, 6.0, v_ego),
            front_point(30, 80.0, 0.0, 0.0, v_ego),
        ];
        let frame = Frame {
            vision: Some(vision_lead(80.0, 0.0, 0.90)),
            points: &points,
            path: &path,
            time: Some(0.50),
            prefer_corner: false,
            prefer_primary: true,
            yaw_rate: 0.0,
            allowed_output_sources: None,
        };
        let matched = matcher
            .update(&frame, None)
            .expect("first-appearance stopped queue adopted immediately");
        assert_eq!(
            matcher._vision_continuous_frames,
            FRESH_STATIONARY_VISION_CONTINUITY_FRAMES
        );
        assert_eq!(matcher._fresh_stationary_shield_d_rel, None);
        assert_eq!(matched.point.track_id, TrackId(30));
    }

    #[test]
    fn reassigned_decelerating_lead_passes_via_continues_last_selection() {
        let path = Path::new(&[[0., 0.], [100., 0.], [180., 0.]]).unwrap();
        let v_ego = 10.0;
        let mut matcher = Matcher::default();

        for i in 0_u8..10 {
            let t = f64::from(i) * 0.05;
            let d = 29.0 - 5.9 * t;
            let points = [
                front_point(40, d, 0.0, 4.1, v_ego),
                front_point(70, 50.0, 0.0, 12.0, v_ego),
            ];
            let frame = Frame {
                vision: Some(vision_lead(d, 4.1, 0.95)),
                points: &points,
                path: &path,
                time: Some(t),
                prefer_corner: false,
                prefer_primary: true,
                yaw_rate: 0.0,
                allowed_output_sources: None,
            };
            let matched = matcher.update(&frame, None).expect("braking lead matched");
            assert_eq!(matched.point.track_id, TrackId(40));
        }

        // Low-probability frame triggers reset_moving(), which must preserve _moving_selected.
        let dropout_points = [
            front_point(40, 26.05, 0.0, 4.1, v_ego),
            front_point(70, 50.0, 0.0, 12.0, v_ego),
        ];
        let dropout_frame = Frame {
            vision: Some(vision_lead(26.05, 4.1, 0.2)),
            points: &dropout_points,
            path: &path,
            time: Some(0.50),
            prefer_corner: false,
            prefer_primary: true,
            yaw_rate: 0.0,
            allowed_output_sources: None,
        };
        let _ = matcher.update(&dropout_frame, None);
        assert!(matcher.last_identity.is_none());
        assert!(matcher._moving_selected.is_some());

        // Next frame: vision jumps (activating shield at 50 m) while the radar re-numbers
        // the decelerating lead 40 -> 41 with |v_lead| <= 1.5 m/s.
        let reassigned_points = [
            front_point(41, 25.755, 0.0, 1.2, v_ego),
            front_point(70, 50.0, 0.0, 12.0, v_ego),
        ];
        let reassigned_frame = Frame {
            vision: Some(vision_lead(25.755, 0.5, 0.95)),
            points: &reassigned_points,
            path: &path,
            time: Some(0.55),
            prefer_corner: false,
            prefer_primary: true,
            yaw_rate: 0.0,
            allowed_output_sources: None,
        };
        let matched = matcher
            .update(&reassigned_frame, None)
            .expect("reassigned lead passes via continues_last_selection");
        assert_eq!(matcher._vision_continuous_frames, 0);
        assert_eq!(matcher._fresh_stationary_shield_d_rel, Some(50.0));
        assert_eq!(matched.point.track_id, TrackId(41));

        matcher.reset();
        assert!(matcher._vision_previous.is_none());
        assert_eq!(matcher._vision_continuous_frames, 0);
        assert!(matcher._moving_selected.is_none());
        assert!(matcher._match_time_s.is_none());
        assert!(matcher._fresh_stationary_shield_d_rel.is_none());
    }
}
