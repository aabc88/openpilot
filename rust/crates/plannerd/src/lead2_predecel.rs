//! Bounded, multi-gate longitudinal assist for a braking vehicle ahead of leadOne (L2).
//!
//! Uses multi-object front/corner radar tracks (liveTracks) aligned against the
//! modelV2 predicted path to softly suppress unnecessary acceleration and slightly
//! expand following time (t_follow) when a verified moving vehicle ahead of the
//! primary lead decelerates sharply.

use crate::{
    lead::Lead,
    radar::{RadarPoint, RadarSource},
};
use openpilot_control_policy::math::interp;
use std::collections::{BTreeMap, BTreeSet};

// Eligibility & geometric alignment thresholds
pub const LEAD2_MIN_EGO_SPEED_MPS: f64 = 30.0 / 3.6;
pub const LEAD2_MIN_L1_DIST_M: f64 = 3.0;
pub const LEAD2_MAX_L1_DIST_M: f64 = 80.0;
pub const LEAD2_MIN_BEHIND_L1_M: f64 = 5.0;
pub const LEAD2_MAX_DIST_M: f64 = 110.0;
pub const LEAD2_MAX_GAP_FROM_L1_M: f64 = 65.0;
pub const LEAD2_MAX_ABS_DPATH_M: f64 = 1.15;
pub const LEAD2_MAX_Y_DIFF_FROM_L1_M: f64 = 1.10;

// Moving-to-braking clutter rejection & braking confirmation thresholds
pub const LEAD2_MOVING_SPEED_MPS: f64 = 15.0 / 3.6;
pub const LEAD2_MIN_MOVING_HISTORY_S: f64 = 0.40;
pub const LEAD2_BRAKE_ACCEL_THRESH: f64 = -1.2;
pub const LEAD2_HARD_BRAKE_ACCEL: f64 = -3.0;
pub const LEAD2_BRAKE_DVDT_THRESH: f64 = -0.5;
pub const LEAD2_DEBOUNCE_S: f64 = 0.25;
pub const LEAD2_HOLD_S: f64 = 1.0;
pub const LEAD2_STALE_TRACK_S: f64 = 0.35;
pub const LEAD2_MAX_TIME_GAP_S: f64 = 1.0;

// Gentle 2-stage output bounds (never hard-brakes on L2 alone)
pub const LEAD2_MIN_ACCEL_LIMIT: f64 = -0.25;
pub const LEAD2_MAX_ACCEL_LIMIT: f64 = 0.15;
pub const LEAD2_MIN_T_FOLLOW_ADD_S: f64 = 0.15;
pub const LEAD2_MAX_T_FOLLOW_ADD_S: f64 = 0.35;
pub const LEAD2_T_FOLLOW_RISE_RATE: f64 = 0.40;
pub const LEAD2_T_FOLLOW_DECAY_RATE: f64 = 0.25;
pub const LEAD2_T_FOLLOW_FAST_DECAY_RATE: f64 = 0.60;
pub const LEAD2_MAX_ACCEL_STEP: f64 = 0.05;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Lead2PreDecelDecision {
    pub active: bool,
    pub holding: bool,
    pub accel_limit: Option<f64>,
    pub t_follow_offset: f64,
    pub d_rel: f64,
    pub v_lead: f64,
    pub a_lead: f64,
}

#[derive(Clone, Copy, Debug)]
pub struct Lead2PreDecelInput<'a> {
    pub enabled: bool,
    pub reset_state: bool,
    pub dt: f64,
    pub v_ego: f64,
    pub a_ego: f64,
    pub gas_pressed: bool,
    pub blinker_active: bool,
    pub lane_change_active: bool,
    pub lead_one: &'a Lead,
    pub live_tracks: Option<&'a [RadarPoint]>,
    pub live_tracks_ns: u64,
    pub model_x: &'a [f64],
    pub model_y: &'a [f64],
}

#[derive(Clone, Copy, Debug)]
struct TrackHistory {
    last_t: f64,
    last_v: f64,
    moving_s: f64,
    dv_dt: f64,
    braking_s: f64,
}

/// Apply the gentle L2 acceleration cap without relaxing existing tighter limits.
pub fn apply_accel_limit(
    maximum_accel: f64,
    a_desired: f64,
    predecel_limit: Option<f64>,
) -> f64 {
    let Some(target) = predecel_limit else {
        return maximum_accel;
    };
    if !target.is_finite() || target >= maximum_accel {
        return maximum_accel;
    }
    let stepped = target.max(a_desired - LEAD2_MAX_ACCEL_STEP);
    maximum_accel.min(stepped)
}

fn allowed_source(source: RadarSource) -> bool {
    source.is_front_radar() || source.is_corner235()
}

#[derive(Debug)]
pub struct Lead2PreDecelTracker {
    history: BTreeMap<(RadarSource, u64), TrackHistory>,
    last_tracks_ns: u64,
    last_update_s: f64,
    active_until_s: f64,
    active_severity: f64,
    active_d_rel: f64,
    active_v_lead: f64,
    active_a_lead: f64,
    t_follow_offset: f64,
}

impl Default for Lead2PreDecelTracker {
    fn default() -> Self {
        Self {
            history: BTreeMap::new(),
            last_tracks_ns: 0,
            last_update_s: -1.0,
            active_until_s: -1.0,
            active_severity: 0.0,
            active_d_rel: 0.0,
            active_v_lead: 0.0,
            active_a_lead: 0.0,
            t_follow_offset: 0.0,
        }
    }
}

impl Lead2PreDecelTracker {
    pub fn reset(&mut self) {
        self.history.clear();
        self.last_tracks_ns = 0;
        self.last_update_s = -1.0;
        self.active_until_s = -1.0;
        self.active_severity = 0.0;
        self.active_d_rel = 0.0;
        self.active_v_lead = 0.0;
        self.active_a_lead = 0.0;
        self.t_follow_offset = 0.0;
    }

    fn decay_inactive(&mut self, dt: f64, fast: bool) -> Lead2PreDecelDecision {
        self.active_until_s = -1.0;
        self.active_severity = 0.0;
        let rate = if fast {
            LEAD2_T_FOLLOW_FAST_DECAY_RATE
        } else {
            LEAD2_T_FOLLOW_DECAY_RATE
        };
        self.t_follow_offset = (self.t_follow_offset - rate * dt).max(0.0);
        Lead2PreDecelDecision {
            t_follow_offset: self.t_follow_offset,
            ..Lead2PreDecelDecision::default()
        }
    }

    fn update_track_history(&mut self, now_s: f64, v_ego: f64, points: &[RadarPoint]) {
        for p in points {
            if !allowed_source(p.radar_source) || !p.v_rel.is_finite() {
                continue;
            }
            let v_lead = v_ego + p.v_rel;
            if !v_lead.is_finite() {
                continue;
            }
            let key = (p.radar_source, p.track_id);
            match self.history.get_mut(&key) {
                Some(hist) if now_s >= hist.last_t && now_s - hist.last_t <= LEAD2_STALE_TRACK_S => {
                    let dt_tr = now_s - hist.last_t;
                    if dt_tr > 1e-3 {
                        let inst_dv = ((v_lead - hist.last_v) / dt_tr).clamp(-8.0, 6.0);
                        let alpha = (dt_tr / 0.20).min(1.0);
                        hist.dv_dt += alpha * (inst_dv - hist.dv_dt);
                        if v_lead >= LEAD2_MOVING_SPEED_MPS {
                            hist.moving_s = (hist.moving_s + dt_tr).min(10.0);
                        }
                    }
                    hist.last_t = now_s;
                    hist.last_v = v_lead;
                }
                _ => {
                    self.history.insert(
                        key,
                        TrackHistory {
                            last_t: now_s,
                            last_v: v_lead,
                            moving_s: 0.0,
                            dv_dt: 0.0,
                            braking_s: 0.0,
                        },
                    );
                }
            }
        }
        self.history
            .retain(|_, h| now_s - h.last_t <= LEAD2_STALE_TRACK_S);
    }

    pub fn update(&mut self, input: &Lead2PreDecelInput<'_>) -> Lead2PreDecelDecision {
        let dt_clean = if input.dt.is_finite() {
            input.dt.clamp(0.0, 0.2)
        } else {
            0.05
        };

        if !input.enabled || input.reset_state {
            self.reset();
            return Lead2PreDecelDecision::default();
        }

        let Some(points) = input.live_tracks else {
            return self.decay_inactive(dt_clean, true);
        };
        if input.live_tracks_ns == 0 {
            return self.decay_inactive(dt_clean, true);
        }

        let now_s = (input.live_tracks_ns as f64) * 1e-9;
        if self.last_update_s >= 0.0
            && (now_s < self.last_update_s || now_s - self.last_update_s > LEAD2_MAX_TIME_GAP_S)
        {
            self.reset();
        }

        let new_tracks_frame = input.live_tracks_ns > self.last_tracks_ns;
        let dt_tracks = if new_tracks_frame {
            let dt_raw = if self.last_update_s >= 0.0 {
                now_s - self.last_update_s
            } else {
                dt_clean
            };
            let dt_clamped = dt_raw.clamp(0.0, 0.2);
            self.update_track_history(now_s, input.v_ego, points);
            self.last_tracks_ns = input.live_tracks_ns;
            self.last_update_s = now_s;
            dt_clamped
        } else {
            0.0
        };

        // Immediate release on driver override, lane-change intent, low speed, or missing L1
        let l1 = input.lead_one;
        let l1_status = l1.status;
        let l1_d = if l1_status { l1.d_rel } else { 0.0 };
        let l1_y = if l1_status { l1.y_rel } else { 0.0 };
        let l1_v = if l1_status { l1.v_lead_k } else { 0.0 };
        let l1_a = if l1_status { l1.a_lead_k } else { 0.0 };

        if input.gas_pressed
            || input.blinker_active
            || input.lane_change_active
            || !input.v_ego.is_finite()
            || input.v_ego < LEAD2_MIN_EGO_SPEED_MPS
            || !l1_status
            || !(LEAD2_MIN_L1_DIST_M..=LEAD2_MAX_L1_DIST_M).contains(&l1_d)
        {
            return self.decay_inactive(dt_clean, true);
        }

        let mut model_x = Vec::with_capacity(input.model_x.len().min(input.model_y.len()));
        let mut model_y = Vec::with_capacity(model_x.capacity());
        for (&x, &y) in input.model_x.iter().zip(input.model_y.iter()) {
            if x.is_finite() && y.is_finite() {
                model_x.push(x);
                model_y.push(y);
            }
        }
        let has_model = model_x.len() >= 2;
        let max_l2_d = LEAD2_MAX_DIST_M.min(l1_d + LEAD2_MAX_GAP_FROM_L1_M);

        let mut best: Option<(f64, f64, f64)> = None; // (d_rel, v_l2, a_l2)
        let mut braking_keys: BTreeSet<(RadarSource, u64)> = BTreeSet::new();
        for p in points {
            if !allowed_source(p.radar_source) {
                continue;
            }
            if !(p.d_rel.is_finite()
                && p.y_rel.is_finite()
                && p.v_rel.is_finite()
                && p.a_rel.is_finite())
            {
                continue;
            }
            if !(l1_d + LEAD2_MIN_BEHIND_L1_M <= p.d_rel && p.d_rel <= max_l2_d) {
                continue;
            }

            // modelV2.position.y is +right while radar yRel is +left -> d_path = yRel + model_y
            let d_path = if has_model {
                p.y_rel + interp(p.d_rel, &model_x, &model_y).unwrap_or(0.0)
            } else {
                p.y_rel
            };
            if d_path.abs() > LEAD2_MAX_ABS_DPATH_M
                || (p.y_rel - l1_y).abs() > LEAD2_MAX_Y_DIFF_FROM_L1_M
            {
                continue;
            }

            let key = (p.radar_source, p.track_id);
            let Some(hist) = self.history.get_mut(&key) else {
                continue;
            };
            if hist.moving_s < LEAD2_MIN_MOVING_HISTORY_S {
                continue;
            }

            let v_l2 = input.v_ego + p.v_rel;
            let a_l2 = p.a_rel
                + if input.a_ego.is_finite() {
                    input.a_ego
                } else {
                    0.0
                };
            let converging = (v_l2 < l1_v - 0.5) || (v_l2 < l1_v + 1.5 && a_l2 <= l1_a - 0.8);
            let is_braking = a_l2 <= LEAD2_BRAKE_ACCEL_THRESH
                && hist.dv_dt <= LEAD2_BRAKE_DVDT_THRESH
                && converging;
            if is_braking {
                braking_keys.insert(key);
                if dt_tracks > 0.0 {
                    hist.braking_s = (hist.braking_s + dt_tracks).min(5.0);
                }
                if hist.braking_s >= LEAD2_DEBOUNCE_S && best.is_none_or(|b| a_l2 < b.2) {
                    best = Some((p.d_rel, v_l2, a_l2));
                }
            }
        }

        if dt_tracks > 0.0 {
            for (key, hist) in &mut self.history {
                if !braking_keys.contains(key) {
                    hist.braking_s = (hist.braking_s - 2.0 * dt_tracks).max(0.0);
                }
            }
        }

        if let Some((d_l2, v_l2, a_l2)) = best {
            let span = (LEAD2_HARD_BRAKE_ACCEL - LEAD2_BRAKE_ACCEL_THRESH)
                .abs()
                .max(0.1);
            let severity = ((LEAD2_BRAKE_ACCEL_THRESH - a_l2) / span).clamp(0.0, 1.0);
            self.active_until_s = now_s + LEAD2_HOLD_S;
            self.active_severity = severity.max(self.active_severity * 0.9);
            self.active_d_rel = d_l2;
            self.active_v_lead = v_l2;
            self.active_a_lead = a_l2;
            let target_tf = LEAD2_MIN_T_FOLLOW_ADD_S
                + (LEAD2_MAX_T_FOLLOW_ADD_S - LEAD2_MIN_T_FOLLOW_ADD_S) * self.active_severity;
            self.t_follow_offset =
                target_tf.min(self.t_follow_offset + LEAD2_T_FOLLOW_RISE_RATE * dt_clean);
            let accel_limit = LEAD2_MAX_ACCEL_LIMIT
                - (LEAD2_MAX_ACCEL_LIMIT - LEAD2_MIN_ACCEL_LIMIT) * self.active_severity;
            return Lead2PreDecelDecision {
                active: true,
                holding: false,
                accel_limit: Some(accel_limit),
                t_follow_offset: self.t_follow_offset,
                d_rel: d_l2,
                v_lead: v_l2,
                a_lead: a_l2,
            };
        }

        if now_s <= self.active_until_s {
            // Release early if L1 is clearly accelerating away with a safe open gap
            if l1_a > 0.6 && l1_v > input.v_ego + 1.5 {
                return self.decay_inactive(dt_clean, false);
            }
            self.t_follow_offset = (self.t_follow_offset - 0.15 * dt_clean).max(0.0);
            let accel_limit = LEAD2_MAX_ACCEL_LIMIT
                - 0.75 * (LEAD2_MAX_ACCEL_LIMIT - LEAD2_MIN_ACCEL_LIMIT) * self.active_severity;
            return Lead2PreDecelDecision {
                active: true,
                holding: true,
                accel_limit: Some(accel_limit),
                t_follow_offset: self.t_follow_offset,
                d_rel: self.active_d_rel,
                v_lead: self.active_v_lead,
                a_lead: self.active_a_lead,
            };
        }

        self.decay_inactive(dt_clean, false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lead(d_rel: f64, y_rel: f64, v_lead: f64, a_lead: f64, status: bool) -> Lead {
        Lead {
            status,
            d_rel,
            y_rel,
            v_lead,
            v_lead_k: v_lead,
            a_lead,
            a_lead_k: a_lead,
            ..Lead::default()
        }
    }

    fn pt(
        d_rel: f64,
        y_rel: f64,
        v_rel: f64,
        a_rel: f64,
        source: RadarSource,
        track_id: u64,
    ) -> RadarPoint {
        RadarPoint {
            track_id,
            measured: false,
            d_rel,
            y_rel,
            v_rel,
            a_rel,
            radar_source: source,
            ..RadarPoint::default()
        }
    }

    fn straight_x() -> [f64; 4] {
        [0.0, 50.0, 100.0, 150.0]
    }

    fn straight_y() -> [f64; 4] {
        [0.0, 0.0, 0.0, 0.0]
    }

    fn step(
        tracker: &mut Lead2PreDecelTracker,
        t_s: f64,
        pts: &[RadarPoint],
        v_ego: f64,
        a_ego: f64,
        lead_one: &Lead,
        model_x: &[f64],
        model_y: &[f64],
    ) -> Lead2PreDecelDecision {
        tracker.update(&Lead2PreDecelInput {
            enabled: true,
            reset_state: false,
            dt: 0.05,
            v_ego,
            a_ego,
            gas_pressed: false,
            blinker_active: false,
            lane_change_active: false,
            lead_one,
            live_tracks: Some(pts),
            live_tracks_ns: (t_s * 1e9).round() as u64,
            model_x,
            model_y,
        })
    }

    fn prime_and_brake(
        tracker: &mut Lead2PreDecelTracker,
        start_t: f64,
        a_l2: f64,
        y_rel: f64,
        l1_y: f64,
        model_x: &[f64],
        model_y: &[f64],
        source: RadarSource,
    ) -> (Lead2PreDecelDecision, f64) {
        let mut t = start_t;
        let v_ego = 18.0;
        let mut v_l2 = 18.0;
        let l1 = lead(35.0, l1_y, 18.0, 0.0, true);
        for _ in 0..12 {
            let p = [pt(75.0, y_rel, v_l2 - v_ego, 0.0, source, 10)];
            let d = step(tracker, t, &p, v_ego, 0.0, &l1, model_x, model_y);
            assert!(!d.active);
            t += 0.05;
        }
        let mut last = Lead2PreDecelDecision::default();
        for _ in 0..12 {
            v_l2 = (v_l2 + a_l2 * 0.05).max(0.0);
            let p = [pt(72.0, y_rel, v_l2 - v_ego, a_l2, source, 10)];
            last = step(tracker, t, &p, v_ego, 0.0, &l1, model_x, model_y);
            t += 0.05;
        }
        (last, t)
    }

    #[test]
    fn moving_then_braking_l2_activates_with_bounded_gentle_response() {
        for source in [RadarSource::FRONT_RADAR, RadarSource::CORNER235] {
            let mut tracker = Lead2PreDecelTracker::default();
            let (decision, _) = prime_and_brake(
                &mut tracker,
                10.0,
                -2.2,
                0.0,
                0.0,
                &straight_x(),
                &straight_y(),
                source,
            );
            assert!(decision.active);
            assert!(!decision.holding);
            let limit = decision.accel_limit.unwrap();
            assert!((LEAD2_MIN_ACCEL_LIMIT..=LEAD2_MAX_ACCEL_LIMIT).contains(&limit));
            assert!(decision.t_follow_offset > 0.0);
            assert!(decision.t_follow_offset <= LEAD2_MAX_T_FOLLOW_ADD_S);
            assert!((decision.a_lead - (-2.2)).abs() < 1e-9);
        }
    }

    #[test]
    fn stationary_clutter_never_triggers() {
        let mut tracker = Lead2PreDecelTracker::default();
        let l1 = lead(35.0, 0.0, 18.0, 0.0, true);
        let mut t = 10.0;
        for i in 0..40 {
            let p = [pt(
                75.0 - 0.5 * f64::from(i),
                0.0,
                -18.0 - 0.1 * f64::from(i),
                -3.0,
                RadarSource::FRONT_RADAR,
                99,
            )];
            let d = step(
                &mut tracker,
                t,
                &p,
                18.0,
                0.0,
                &l1,
                &straight_x(),
                &straight_y(),
            );
            assert!(!d.active);
            assert_eq!(d.accel_limit, None);
            assert_eq!(d.t_follow_offset, 0.0);
            t += 0.05;
        }
    }

    #[test]
    fn arel_spike_without_velocity_drop_is_rejected() {
        let mut tracker = Lead2PreDecelTracker::default();
        let l1 = lead(35.0, 0.0, 18.0, 0.0, true);
        let mut t = 10.0;
        for _ in 0..12 {
            let p = [pt(75.0, 0.0, -1.0, 0.0, RadarSource::FRONT_RADAR, 10)];
            step(&mut tracker, t, &p, 18.0, 0.0, &l1, &straight_x(), &straight_y());
            t += 0.05;
        }
        for _ in 0..15 {
            let p = [pt(75.0, 0.0, -1.0, -2.5, RadarSource::FRONT_RADAR, 10)];
            let d = step(&mut tracker, t, &p, 18.0, 0.0, &l1, &straight_x(), &straight_y());
            assert!(!d.active);
            t += 0.05;
        }
    }

    #[test]
    fn ego_accelerating_while_l2_cruises_does_not_false_trigger() {
        let mut tracker = Lead2PreDecelTracker::default();
        let mut t = 10.0;
        let mut v_ego = 16.0;
        let v_l2 = 16.0;
        let l1_init = lead(35.0, 0.0, 18.0, 0.0, true);
        for _ in 0..12 {
            let p = [pt(75.0, 0.0, 0.0, 0.0, RadarSource::FRONT_RADAR, 10)];
            step(&mut tracker, t, &p, v_ego, 0.0, &l1_init, &straight_x(), &straight_y());
            t += 0.05;
        }
        for _ in 0..15 {
            v_ego += 1.8 * 0.05;
            let l1 = lead(35.0, 0.0, v_ego, 1.8, true);
            let p = [pt(75.0, 0.0, v_l2 - v_ego, -1.8, RadarSource::FRONT_RADAR, 10)];
            let d = step(&mut tracker, t, &p, v_ego, 1.8, &l1, &straight_x(), &straight_y());
            assert!(!d.active);
            t += 0.05;
        }
    }

    #[test]
    fn curved_road_dpath_sign_matches_model_right_positive_and_radar_left_positive() {
        let curve_x = [0.0, 35.0, 75.0, 120.0];
        let curve_y = [0.0, 1.0, 3.0, 6.0];

        let mut in_lane = Lead2PreDecelTracker::default();
        let (d_in, _) = prime_and_brake(
            &mut in_lane,
            10.0,
            -2.2,
            -3.0,
            -2.2,
            &curve_x,
            &curve_y,
            RadarSource::FRONT_RADAR,
        );
        assert!(d_in.active);

        let mut adjacent = Lead2PreDecelTracker::default();
        let (d_adj, _) = prime_and_brake(
            &mut adjacent,
            10.0,
            -2.2,
            3.0,
            2.2,
            &curve_x,
            &curve_y,
            RadarSource::FRONT_RADAR,
        );
        assert!(!d_adj.active);
    }

    #[test]
    fn scc_source_and_diverging_faster_l2_are_ignored() {
        let l1 = lead(35.0, 0.0, 18.0, 0.0, true);
        let mut tracker_scc = Lead2PreDecelTracker::default();
        let mut t = 10.0;
        let mut v_l2 = 18.0;
        for _ in 0..12 {
            let p = [pt(75.0, 0.0, 0.0, 0.0, RadarSource::SCC, 10)];
            step(&mut tracker_scc, t, &p, 18.0, 0.0, &l1, &straight_x(), &straight_y());
            t += 0.05;
        }
        for _ in 0..12 {
            v_l2 -= 2.5 * 0.05;
            let p = [pt(75.0, 0.0, v_l2 - 18.0, -2.5, RadarSource::SCC, 10)];
            let d = step(&mut tracker_scc, t, &p, 18.0, 0.0, &l1, &straight_x(), &straight_y());
            assert!(!d.active);
            t += 0.05;
        }

        let mut tracker_fast = Lead2PreDecelTracker::default();
        t = 10.0;
        v_l2 = 26.0;
        for _ in 0..12 {
            let p = [pt(75.0, 0.0, v_l2 - 18.0, 0.0, RadarSource::FRONT_RADAR, 10)];
            step(&mut tracker_fast, t, &p, 18.0, 0.0, &l1, &straight_x(), &straight_y());
            t += 0.05;
        }
        for _ in 0..12 {
            v_l2 -= 1.8 * 0.05;
            let p = [pt(75.0, 0.0, v_l2 - 18.0, -1.8, RadarSource::FRONT_RADAR, 10)];
            let d = step(&mut tracker_fast, t, &p, 18.0, 0.0, &l1, &straight_x(), &straight_y());
            assert!(!d.active);
            t += 0.05;
        }
    }

    #[test]
    fn immediate_release_on_driver_override_or_ineligible_state() {
        let sx = straight_x();
        let sy = straight_y();
        for case in [
            "gas",
            "blinker",
            "lane_change",
            "low_speed",
            "no_lead_one",
            "reset",
            "disabled",
        ] {
            let mut tracker = Lead2PreDecelTracker::default();
            let (active_decision, t) =
                prime_and_brake(&mut tracker, 10.0, -2.2, 0.0, 0.0, &sx, &sy, RadarSource::FRONT_RADAR);
            assert!(active_decision.active);
            let prev_tf = active_decision.t_follow_offset;
            let l1 = lead(35.0, 0.0, 18.0, 0.0, case != "no_lead_one");
            let p = [pt(75.0, 0.0, -4.0, -2.5, RadarSource::FRONT_RADAR, 10)];
            let released = tracker.update(&Lead2PreDecelInput {
                enabled: case != "disabled",
                reset_state: case == "reset",
                dt: 0.05,
                v_ego: if case == "low_speed" { 25.0 / 3.6 } else { 18.0 },
                a_ego: 0.0,
                gas_pressed: case == "gas",
                blinker_active: case == "blinker",
                lane_change_active: case == "lane_change",
                lead_one: &l1,
                live_tracks: Some(&p),
                live_tracks_ns: (t * 1e9).round() as u64,
                model_x: &sx,
                model_y: &sy,
            });
            assert!(!released.active, "case {case} should release");
            assert_eq!(released.accel_limit, None);
            assert!(released.t_follow_offset <= prev_tf);
        }
    }

    #[test]
    fn brief_occlusion_hold_and_early_release_when_l1_accelerates_away() {
        let sx = straight_x();
        let sy = straight_y();
        let l1 = lead(35.0, 0.0, 18.0, 0.0, true);
        let mut tracker = Lead2PreDecelTracker::default();
        let (active_decision, t) =
            prime_and_brake(&mut tracker, 10.0, -2.2, 0.0, 0.0, &sx, &sy, RadarSource::FRONT_RADAR);
        assert!(active_decision.active);

        let held = step(&mut tracker, t, &[], 18.0, 0.0, &l1, &sx, &sy);
        assert!(held.active);
        assert!(held.holding);
        assert!(held.accel_limit.is_some());

        let accel_l1 = lead(40.0, 0.0, 20.5, 0.9, true);
        let released = step(&mut tracker, t + 0.05, &[], 18.0, 0.0, &accel_l1, &sx, &sy);
        assert!(!released.active);
        assert_eq!(released.accel_limit, None);

        let mut tracker2 = Lead2PreDecelTracker::default();
        let (_, mut t2) =
            prime_and_brake(&mut tracker2, 10.0, -2.2, 0.0, 0.0, &sx, &sy, RadarSource::FRONT_RADAR);
        let mut last = Lead2PreDecelDecision::default();
        for _ in 0..25 {
            last = step(&mut tracker2, t2, &[], 18.0, 0.0, &l1, &sx, &sy);
            t2 += 0.05;
        }
        assert!(!last.active);
        assert_eq!(last.accel_limit, None);
    }

    #[test]
    fn duplicate_timestamp_does_not_double_count_history_or_debounce() {
        let mut tracker = Lead2PreDecelTracker::default();
        let l1 = lead(35.0, 0.0, 18.0, 0.0, true);
        let p = [pt(75.0, 0.0, -2.0, -2.5, RadarSource::FRONT_RADAR, 10)];
        for _ in 0..20 {
            let d = step(
                &mut tracker,
                10.0,
                &p,
                18.0,
                0.0,
                &l1,
                &straight_x(),
                &straight_y(),
            );
            assert!(!d.active);
        }
    }

    #[test]
    fn leaving_lane_gate_decays_braking_debounce() {
        let mut tracker = Lead2PreDecelTracker::default();
        let l1 = lead(35.0, 0.0, 18.0, 0.0, true);
        let sx = straight_x();
        let sy = straight_y();
        let mut t = 10.0;
        let mut v_l2 = 18.0;
        for _ in 0..12 {
            let p = [pt(75.0, 0.0, 0.0, 0.0, RadarSource::FRONT_RADAR, 10)];
            step(&mut tracker, t, &p, 18.0, 0.0, &l1, &sx, &sy);
            t += 0.05;
        }
        for _ in 0..4 {
            v_l2 -= 2.2 * 0.05;
            let p = [pt(75.0, 0.0, v_l2 - 18.0, -2.2, RadarSource::FRONT_RADAR, 10)];
            let d = step(&mut tracker, t, &p, 18.0, 0.0, &l1, &sx, &sy);
            assert!(!d.active);
            t += 0.05;
        }
        for _ in 0..4 {
            v_l2 -= 2.2 * 0.05;
            let p = [pt(75.0, 3.5, v_l2 - 18.0, -2.2, RadarSource::FRONT_RADAR, 10)];
            let d = step(&mut tracker, t, &p, 18.0, 0.0, &l1, &sx, &sy);
            assert!(!d.active);
            t += 0.05;
        }
        v_l2 -= 2.2 * 0.05;
        let p = [pt(75.0, 0.0, v_l2 - 18.0, -2.2, RadarSource::FRONT_RADAR, 10)];
        let d = step(&mut tracker, t, &p, 18.0, 0.0, &l1, &sx, &sy);
        assert!(!d.active);
    }

    #[test]
    fn apply_accel_limit_bounds_step_and_never_relaxes_tighter_limit() {
        assert!((apply_accel_limit(1.5, 0.5, None) - 1.5).abs() < 1e-12);
        assert!(
            (apply_accel_limit(1.5, 0.5, Some(-0.10)) - (0.5 - LEAD2_MAX_ACCEL_STEP)).abs()
                < 1e-12
        );
        assert!((apply_accel_limit(-0.15, 0.0, Some(0.05)) - (-0.15)).abs() < 1e-12);
        assert!((apply_accel_limit(-0.15, 0.0, Some(-0.25)) - (-0.15)).abs() < 1e-12);
        assert!((apply_accel_limit(1.5, -0.5, Some(0.05)) - 0.05).abs() < 1e-12);
        assert!(LEAD2_MIN_T_FOLLOW_ADD_S < LEAD2_MAX_T_FOLLOW_ADD_S);
    }
}
