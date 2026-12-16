//! Laneless lane-center corrector (`LaneCenterCorrector`).
//!
//! Direct port of `LaneCenterCorrector` in
//! `openpilot/selfdrive/controls/lib/drive_helpers.py` and the `laneAvoidance`
//! attenuation gate in `openpilot/selfdrive/controls/controlsd.py`.
//!
//! Sign convention (matching `controlsd`): positive curvature steers right
//! (`+y` is right). When the model path drifts left of lane center (`offset < 0`),
//! this adds a positive curvature nudge; when right (`offset > 0`), negative.
use crate::{
    ev4_path::{at, flag, setting},
    inputs::{Inputs, LaneAvoidance},
    parameters::Parameters,
    Error,
};

const MIN_SPEED: f64 = 1.0;
const LANE_CENTER_PROB_ON: f64 = 0.5;
const LANE_CENTER_PROB_OFF: f64 = 0.3;
const LANE_CENTER_LOOKAHEAD_TIME: f64 = 1.0;
const LANE_CENTER_LOOKAHEAD_MIN: f64 = 5.0;
const LANE_CENTER_LOOKAHEAD_MAX: f64 = 30.0;
const LANE_CENTER_MAX_LAT_ACCEL: f64 = 1.5;
const LANE_CENTER_MAX_CURVATURE: f64 = 0.02;
const LANE_CENTER_GAIN_DEFAULT: f64 = 1.0;
const LANE_CENTER_GAIN_MAX: f64 = 2.0;
const LANE_CENTER_THRESHOLD_DEFAULT: f64 = 0.20;
const LANE_CENTER_MIN_SPEED_MAX_KPH: f64 = 150.0;
const LANE_CENTER_LANE_CHANGE_HOLDOFF_SEC: f64 = 2.0;
const LANE_CENTER_SLEW_RATE: f64 = 0.01;
const LANE_CENTER_ENTRY_HOLD_NS: u64 = 300_000_000;
const LANE_CENTER_ENTRY_RAMP_NS: u64 = 400_000_000;
const LANE_CENTER_ENTRY_MAX_FRAME_GAP_NS: u64 = 150_000_000;
const LANE_CENTER_GEOMETRY_WINDOW_NS: u64 = 320_000_000;
const LANE_CENTER_GEOMETRY_HOLD_NS: u64 = 1_000_000_000;
const LANE_CENTER_GEOMETRY_RECOVERY_NS: u64 = 200_000_000;

/// Match `controlsd.py:319-327`: accept `lateralPlan.laneAvoidance` only when
/// enabled, fresh, model-aligned, not lane-changing or driver-overridden, and
/// within valid side/strength/approach bounds.
pub fn active_avoidance(input: &Inputs, lane_changing: bool) -> Option<LaneAvoidance> {
    let avoidance = input.lateral.lane_avoidance;
    let cs = &input.car;
    let lat_age = input.now - input.times.lateral as f64 * 1e-9;
    let valid = avoidance.apply_enabled
        && input.lateral.valid
        && !lane_changing
        && !(cs.steering_pressed || cs.brake || cs.gas)
        && (0.0..=0.20).contains(&lat_age)
        && input.model_time.abs_diff(input.lateral.model_mono_time) <= 150_000_000
        && matches!(avoidance.side, -1 | 1)
        && avoidance.strength > 0.0
        && avoidance.strength <= 1.0
        && avoidance.approach_start.is_finite();
    valid.then_some(avoidance)
}

#[derive(Clone, Copy)]
struct GeometrySample {
    stamp: u64,
    lookahead: f64,
    path_y: f64,
    center_y: f64,
    relative_center: f64,
    width: f64,
    confidence: f64,
}

#[derive(Default)]
pub struct LaneCenterCorrector {
    left_active: bool,
    right_active: bool,
    pub last_correction: f64,
    lane_change_holdoff_until: Option<f64>,
    prev_kappa: f64,
    prev_time: Option<f64>,
    correction_active: bool,
    entry_since: Option<u64>,
    entry_side: i8,
    entry_last_frame: Option<u64>,
    entry_threshold: Option<f64>,
    ramp_since: Option<u64>,
    geometry_history: Vec<GeometrySample>,
    geometry_hold_until: u64,
    geometry_suppressed: bool,
}

impl LaneCenterCorrector {
    fn reset_entry(&mut self) {
        self.correction_active = false;
        self.entry_since = None;
        self.entry_side = 0;
        self.entry_last_frame = None;
        self.entry_threshold = None;
        self.ramp_since = None;
    }

    fn reset_geometry(&mut self) {
        self.reset_entry();
        self.geometry_history.clear();
        self.geometry_hold_until = 0;
        self.geometry_suppressed = false;
    }

    fn entry_scale(&mut self, stamp: u64, offset: f64, threshold: f64) -> f64 {
        if stamp == 0 {
            self.reset_entry();
            return 0.0;
        }
        if let Some(last) = self.entry_last_frame {
            if stamp < last
                || stamp - last > LANE_CENTER_ENTRY_MAX_FRAME_GAP_NS
                || (!self.correction_active && self.entry_threshold != Some(threshold))
            {
                self.reset_entry();
            }
        }
        // controlsd runs faster than the model, so repeated samples do not accrue time.
        if self.entry_last_frame != Some(stamp) {
            self.entry_last_frame = Some(stamp);
            self.entry_threshold = Some(threshold);
            let magnitude = offset.abs();
            let side: i8 = if offset > 0.0 { 1 } else { -1 };
            if self.correction_active && (magnitude < threshold / 2.0 || side != self.entry_side) {
                self.correction_active = false;
                self.entry_since = None;
                self.entry_side = 0;
            }
            if !self.correction_active {
                if magnitude > threshold {
                    if self.entry_since.is_none() || side != self.entry_side {
                        self.entry_since = Some(stamp);
                        self.entry_side = side;
                    }
                    if let Some(since) = self.entry_since {
                        if stamp.saturating_sub(since) >= LANE_CENTER_ENTRY_HOLD_NS {
                            self.correction_active = true;
                            self.ramp_since = Some(stamp);
                        }
                    }
                } else {
                    self.entry_since = None;
                    self.entry_side = 0;
                }
            }
        }
        if !self.correction_active {
            return 0.0;
        }
        let ramp_since = self.ramp_since.unwrap_or(stamp);
        let progress = ((stamp.saturating_sub(ramp_since)) as f64
            / LANE_CENTER_ENTRY_RAMP_NS as f64)
            .min(1.0);
        progress * progress * (3.0 - 2.0 * progress)
    }

    fn geometry_usable(
        &mut self,
        stamp: u64,
        lookahead: f64,
        path_y: f64,
        center_y: f64,
        width: f64,
        confidence: f64,
    ) -> bool {
        // Each camera frame supplies one sample even though controlsd runs at 100 Hz.
        if stamp == 0 {
            return !self.geometry_suppressed;
        }
        if let Some(last) = self.geometry_history.last() {
            let previous = last.stamp;
            if stamp == previous {
                return !self.geometry_suppressed;
            }
            if stamp < previous || stamp - previous > 500_000_000 {
                self.geometry_history.clear();
                if stamp < previous && self.geometry_suppressed {
                    self.geometry_hold_until = stamp.saturating_add(LANE_CENTER_GEOMETRY_HOLD_NS);
                }
            }
        }

        let relative_center = center_y - path_y;
        self.geometry_history
            .retain(|sample| stamp.saturating_sub(sample.stamp) <= LANE_CENTER_GEOMETRY_WINDOW_NS);
        for old in &self.geometry_history {
            let relative_shift = (relative_center - old.relative_center).abs();
            let weakest = confidence.min(old.confidence);
            if stamp - old.stamp >= 40_000_000
                && (lookahead - old.lookahead).abs() <= 1.5
                && confidence.max(old.confidence) >= LANE_CENTER_PROB_OFF
                && (center_y - old.center_y).abs() >= 0.18
                && relative_shift >= 0.24
                && (path_y - old.path_y).abs() <= 0.18
                && ((width - old.width).abs() >= 0.25
                    || relative_shift >= 0.65
                    || (relative_shift >= 0.40 && weakest < 0.80))
            {
                // A boundary switch moves the inferred center without a matching model-path change.
                self.geometry_suppressed = true;
                self.geometry_hold_until = stamp.saturating_add(LANE_CENTER_GEOMETRY_HOLD_NS);
                break;
            }
        }

        self.geometry_history.push(GeometrySample {
            stamp,
            lookahead,
            path_y,
            center_y,
            relative_center,
            width,
            confidence,
        });
        if self.geometry_suppressed && stamp >= self.geometry_hold_until {
            // Wait for a span of fresh, consistent geometry before restoring the correction.
            let first_stamp = self.geometry_history[0].stamp;
            let mut min_conf = f64::INFINITY;
            let mut min_width = f64::INFINITY;
            let mut max_width = f64::NEG_INFINITY;
            let mut min_offset = f64::INFINITY;
            let mut max_offset = f64::NEG_INFINITY;
            for sample in &self.geometry_history {
                min_conf = min_conf.min(sample.confidence);
                min_width = min_width.min(sample.width);
                max_width = max_width.max(sample.width);
                min_offset = min_offset.min(sample.relative_center);
                max_offset = max_offset.max(sample.relative_center);
            }
            if stamp - first_stamp >= LANE_CENTER_GEOMETRY_RECOVERY_NS
                && min_conf > LANE_CENTER_PROB_ON
                && 2.5 <= min_width
                && max_width <= 4.7
                && max_width - min_width <= 0.22
                && max_offset - min_offset <= 0.16
            {
                self.geometry_suppressed = false;
            }
        }
        !self.geometry_suppressed
    }

    fn read_settings(params: &mut impl Parameters) -> Result<(bool, f64, f64), Error> {
        let enabled = flag(params, "LaneCenterEnable", true)?;
        let threshold = params
            .string("LaneCenterThreshold")?
            .and_then(|v| v.trim().parse::<f64>().ok())
            .map(|cm| cm * 0.01)
            .filter(|n| n.is_finite())
            .map_or(LANE_CENTER_THRESHOLD_DEFAULT, |m| m.clamp(0.0, 1.0));
        let gain = params
            .string("LaneCenterGain")?
            .and_then(|v| v.trim().parse::<f64>().ok())
            .map(|raw| raw * 0.1)
            .filter(|n| n.is_finite())
            .map_or(LANE_CENTER_GAIN_DEFAULT, |g| {
                g.clamp(0.0, LANE_CENTER_GAIN_MAX)
            });
        Ok((enabled, threshold, gain))
    }

    fn slew_limit(&mut self, now: f64, kappa: f64) -> f64 {
        if !now.is_finite() {
            self.prev_time = None;
            self.prev_kappa = 0.0;
            return 0.0;
        }
        let Some(prev) = self.prev_time else {
            self.prev_time = Some(now);
            self.prev_kappa = 0.0;
            return 0.0;
        };
        if now - prev > 0.5 {
            self.prev_time = Some(now);
            self.prev_kappa = 0.0;
            return 0.0;
        }
        let dt = (now - prev).clamp(0.0, 0.1);
        self.prev_time = Some(now);
        let max_delta = LANE_CENTER_SLEW_RATE * dt;
        self.prev_kappa += (kappa - self.prev_kappa).clamp(-max_delta, max_delta);
        self.prev_kappa
    }

    pub fn update(
        &mut self,
        input: &Inputs,
        lane_changing: bool,
        avoidance: Option<LaneAvoidance>,
        params: &mut impl Parameters,
    ) -> Result<f64, Error> {
        let mut kappa = self.update_impl(input, lane_changing, params)?;
        if let Some(av) = avoidance {
            if kappa * f64::from(av.side) > 0.0
                && input.car.speed.is_finite()
                && av.approach_start.is_finite()
                && av.strength.is_finite()
            {
                let lookahead = (input.car.speed * LANE_CENTER_LOOKAHEAD_TIME)
                    .clamp(LANE_CENTER_LOOKAHEAD_MIN, LANE_CENTER_LOOKAHEAD_MAX);
                let approach = ((lookahead - av.approach_start) / 5.0).clamp(0.0, 1.0);
                kappa *= 1.0 - approach * av.strength;
            }
        }
        let kappa = self.slew_limit(input.now, kappa);
        self.last_correction = kappa;
        Ok(kappa)
    }

    fn update_impl(
        &mut self,
        input: &Inputs,
        lane_changing: bool,
        params: &mut impl Parameters,
    ) -> Result<f64, Error> {
        self.last_correction = 0.0;
        let (enabled, threshold, gain) = Self::read_settings(params)?;
        if !enabled || gain <= 0.0 {
            self.left_active = false;
            self.right_active = false;
            self.reset_geometry();
            return Ok(0.0);
        }
        let now = input.now;
        if !now.is_finite() {
            self.reset_geometry();
            return Ok(0.0);
        }
        if lane_changing {
            self.left_active = false;
            self.right_active = false;
            self.reset_geometry();
            self.lane_change_holdoff_until = Some(now + LANE_CENTER_LANE_CHANGE_HOLDOFF_SEC);
            return Ok(0.0);
        }
        if self
            .lane_change_holdoff_until
            .is_some_and(|until| now < until)
        {
            self.reset_entry();
            return Ok(0.0);
        }
        let v_ego = input.car.speed;
        if !v_ego.is_finite() {
            self.reset_entry();
            return Ok(0.0);
        }
        let strength = ((v_ego * 3.6 - 5.0) / 5.0).clamp(0.0, 1.0);
        if strength <= 0.0 {
            self.reset_geometry();
            return Ok(0.0);
        }
        let min_speed_kph = setting(params, "LaneCenterMinSpeed", 0.0)?;
        let min_speed = min_speed_kph.clamp(0.0, LANE_CENTER_MIN_SPEED_MAX_KPH) / 3.6;
        Ok(self.compute(input, v_ego, threshold, gain, strength, v_ego >= min_speed))
    }

    fn compute(
        &mut self,
        input: &Inputs,
        v_ego: f64,
        threshold: f64,
        gain: f64,
        strength: f64,
        speed_eligible: bool,
    ) -> f64 {
        let m = &input.model;
        let lines_ok = m.lane_lines_len >= 4
            && m.lane_x.len() >= 2
            && m.left_y.len() >= 2
            && m.right_x.len() >= 2
            && m.right_y.len() >= 2
            && m.lane_probs_len >= 3;
        let pos_ok = m.path_x.len() >= 2 && m.path_y.len() >= 2;
        if !pos_ok || !lines_ok {
            self.reset_entry();
            return 0.0;
        }

        let (l_prob, r_prob) = (m.left_prob, m.right_prob);
        if !(l_prob.is_finite() && r_prob.is_finite()) {
            self.left_active = false;
            self.right_active = false;
            self.reset_entry();
            return 0.0;
        }
        if l_prob > LANE_CENTER_PROB_ON {
            self.left_active = true;
        } else if l_prob < LANE_CENTER_PROB_OFF {
            self.left_active = false;
        }
        if r_prob > LANE_CENTER_PROB_ON {
            self.right_active = true;
        } else if r_prob < LANE_CENTER_PROB_OFF {
            self.right_active = false;
        }

        let lookahead = (v_ego * LANE_CENTER_LOOKAHEAD_TIME)
            .clamp(LANE_CENTER_LOOKAHEAD_MIN, LANE_CENTER_LOOKAHEAD_MAX);
        let (Some(path_y), Some(left_y), Some(right_y)) = (
            at(&m.path_x, &m.path_y, lookahead),
            at(&m.lane_x, &m.left_y, lookahead),
            at(&m.right_x, &m.right_y, lookahead),
        ) else {
            self.reset_entry();
            return 0.0;
        };

        let center_y = (left_y + right_y) / 2.0;
        let width = right_y - left_y;
        if !(center_y.is_finite() && width.is_finite()) {
            self.reset_entry();
            return 0.0;
        }
        let stamp = m.eof_ns;
        if !self.geometry_usable(
            stamp,
            lookahead,
            path_y,
            center_y,
            width,
            l_prob.min(r_prob),
        ) {
            self.reset_entry();
            return 0.0;
        }
        // Keep watching for boundary jumps below the selected speed, so crossing
        // the threshold cannot bypass an active geometry holdoff.
        if !speed_eligible || !(self.left_active && self.right_active) {
            self.reset_entry();
            return 0.0;
        }
        let offset = path_y - center_y;
        let y_corr = -offset * strength * self.entry_scale(stamp, offset, threshold);
        if y_corr == 0.0 {
            return 0.0;
        }

        let kappa = 2.0 * y_corr / (lookahead * lookahead) * gain;
        let max_kappa = (LANE_CENTER_MAX_LAT_ACCEL / v_ego.max(MIN_SPEED).powi(2))
            .min(LANE_CENTER_MAX_CURVATURE);
        let kappa = kappa.clamp(-max_kappa, max_kappa);
        self.last_correction = kappa;
        kappa
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    const STEP: f64 = 0.05;
    const SLEW_STEP: f64 = LANE_CENTER_SLEW_RATE * STEP;

    #[derive(Default)]
    struct MockParams(BTreeMap<&'static str, String>);

    impl Parameters for MockParams {
        fn integer(&mut self, key: &'static str) -> Result<i32, Error> {
            Ok(self
                .0
                .get(key)
                .and_then(|v| v.trim().parse().ok())
                .unwrap_or(0))
        }
        fn float(&mut self, key: &'static str) -> Result<f64, Error> {
            Ok(self
                .0
                .get(key)
                .and_then(|v| v.trim().parse().ok())
                .unwrap_or(0.0))
        }
        fn boolean(&mut self, key: &'static str) -> Result<bool, Error> {
            Ok(self
                .0
                .get(key)
                .is_some_and(|v| matches!(v.trim(), "1" | "true" | "True")))
        }
        fn string(&mut self, key: &'static str) -> Result<Option<String>, Error> {
            Ok(self.0.get(key).cloned())
        }
        fn put_integer(&mut self, key: &'static str, value: i32) -> Result<(), Error> {
            self.0.insert(key, value.to_string());
            Ok(())
        }
        fn put_boolean(&mut self, key: &'static str, value: bool) -> Result<(), Error> {
            self.0
                .insert(key, if value { "1" } else { "0" }.into());
            Ok(())
        }
    }

    fn model_input(path_y: f64, probs: [f64; 4]) -> Inputs {
        let mut s = Inputs::default();
        s.car.speed = 10.0;
        s.model.lane_lines_len = 4;
        s.model.lane_probs_len = 4;
        s.model.lane_x = vec![0.0, 40.0];
        s.model.left_y = vec![-1.7, -1.7];
        s.model.right_x = vec![0.0, 40.0];
        s.model.right_y = vec![1.7, 1.7];
        s.model.far_left_prob = probs[0];
        s.model.left_prob = probs[1];
        s.model.right_prob = probs[2];
        s.model.outer_prob = probs[3];
        s.model.path_x = vec![0.0, 40.0];
        s.model.path_y = vec![path_y, path_y];
        s
    }

    fn shift_center(s: &mut Inputs, delta: f64, width_delta: f64) {
        for y in &mut s.model.left_y {
            *y += delta - width_delta / 2.0;
        }
        for y in &mut s.model.right_y {
            *y += delta + width_delta / 2.0;
        }
    }

    fn step(
        center: &mut LaneCenterCorrector,
        clock: &mut f64,
        input: &mut Inputs,
        params: &mut MockParams,
        lane_changing: bool,
        avoidance: Option<LaneAvoidance>,
        fresh: bool,
    ) -> f64 {
        *clock += STEP;
        input.now = *clock;
        if fresh {
            input.model.eof_ns = (*clock * 1e9).round() as u64;
        }
        center
            .update(input, lane_changing, avoidance, params)
            .unwrap()
    }

    fn engage(
        center: &mut LaneCenterCorrector,
        clock: &mut f64,
        input: &mut Inputs,
        params: &mut MockParams,
        frames: usize,
    ) -> f64 {
        let mut last = 0.0;
        for _ in 0..frames {
            last = step(center, clock, input, params, false, None, true);
        }
        assert_ne!(last, 0.0);
        last
    }

    #[test]
    fn waits_for_continuous_offset_then_eases_in_with_bounded_slew() {
        for offset in [-0.4, 0.4] {
            let mut center = LaneCenterCorrector::default();
            let mut params = MockParams::default();
            let mut clock = 10.0;
            let mut input = model_input(offset, [0.0, 0.9, 0.9, 0.0]);
            let hold_frames = (LANE_CENTER_ENTRY_HOLD_NS as f64 / 1e9 / STEP).round() as usize;
            for _ in 0..hold_frames {
                assert_eq!(step(&mut center, &mut clock, &mut input, &mut params, false, None, true), 0.0);
            }
            let mut previous = 0.0;
            let mut result = 0.0;
            for _ in 0..100 {
                result = step(&mut center, &mut clock, &mut input, &mut params, false, None, true);
                assert!((result - previous).abs() <= SLEW_STEP + 1e-12);
                previous = result;
            }
            let expected = -2.0 * offset / 100.0;
            assert!((result - expected).abs() < 1e-12, "{result} vs {expected}");
        }
    }

    #[test]
    fn deadzone_threshold_hysteresis_and_entry_interruptions() {
        let mut center = LaneCenterCorrector::default();
        let mut params = MockParams::default();
        let mut clock = 10.0;
        let mut small = model_input(0.19, [0.0, 0.9, 0.9, 0.0]);
        for _ in 0..20 {
            assert_eq!(
                step(&mut center, &mut clock, &mut small, &mut params, false, None, true),
                0.0
            );
        }
        let mut above = model_input(0.21, [0.0, 0.9, 0.9, 0.0]);
        engage(&mut center, &mut clock, &mut above, &mut params, 40);
        let mut mid = model_input(0.15, [0.0, 0.9, 0.9, 0.0]);
        step(&mut center, &mut clock, &mut mid, &mut params, false, None, true);
        assert!(center.correction_active);
        let mut below_half = model_input(0.09, [0.0, 0.9, 0.9, 0.0]);
        step(
            &mut center,
            &mut clock,
            &mut below_half,
            &mut params,
            false,
            None,
            true,
        );
        assert!(!center.correction_active);

        // Repeated samples (same eof_ns) must not accrue entry hold time.
        let mut rep_center = LaneCenterCorrector::default();
        let mut rep_clock = 0.0;
        let mut rep_in = model_input(-0.18, [0.0, 0.99, 0.99, 0.0]);
        rep_in.car.speed = 12.0;
        params.0.insert("LaneCenterThreshold", "15".into());
        for _ in 0..5 {
            assert_eq!(
                step(
                    &mut rep_center,
                    &mut rep_clock,
                    &mut rep_in,
                    &mut params,
                    false,
                    None,
                    true,
                ),
                0.0
            );
        }
        for _ in 0..20 {
            assert_eq!(
                step(
                    &mut rep_center,
                    &mut rep_clock,
                    &mut rep_in,
                    &mut params,
                    false,
                    None,
                    false,
                ),
                0.0
            );
        }
        for _ in 0..7 {
            assert_eq!(
                step(
                    &mut rep_center,
                    &mut rep_clock,
                    &mut rep_in,
                    &mut params,
                    false,
                    None,
                    true,
                ),
                0.0
            );
        }
        assert!(
            step(
                &mut rep_center,
                &mut rep_clock,
                &mut rep_in,
                &mut params,
                false,
                None,
                true,
            ) > 0.0
        );

        // Threshold change while pending (with no frame gap) resets entry timer cleanly.
        let mut thr_center = LaneCenterCorrector::default();
        let mut thr_clock = 0.0;
        let mut thr_in = model_input(-0.18, [0.0, 0.99, 0.99, 0.0]);
        thr_in.car.speed = 12.0;
        params.0.insert("LaneCenterThreshold", "15".into());
        for _ in 0..5 {
            assert_eq!(
                step(
                    &mut thr_center,
                    &mut thr_clock,
                    &mut thr_in,
                    &mut params,
                    false,
                    None,
                    true,
                ),
                0.0
            );
        }
        params.0.insert("LaneCenterThreshold", "17".into());
        for _ in 0..7 {
            assert_eq!(
                step(
                    &mut thr_center,
                    &mut thr_clock,
                    &mut thr_in,
                    &mut params,
                    false,
                    None,
                    true,
                ),
                0.0
            );
        }
        assert!(
            step(
                &mut thr_center,
                &mut thr_clock,
                &mut thr_in,
                &mut params,
                false,
                None,
                true,
            ) > 0.0
        );
    }

    #[test]
    fn disabled_zero_gain_and_other_guards_release_at_slew_rate() {
        for guard in [
            "disabled",
            "gain_zero",
            "lane_change",
            "slow",
            "missing",
            "probability",
            "nan_probability",
            "nan_path",
            "nan_speed",
        ] {
            let mut center = LaneCenterCorrector::default();
            let mut params = MockParams::default();
            let mut clock = 10.0;
            let mut input = model_input(0.4, [0.0, 0.9, 0.9, 0.0]);
            let baseline = engage(&mut center, &mut clock, &mut input, &mut params, 40);
            assert!(baseline < 0.0);

            match guard {
                "disabled" => {
                    params.0.insert("LaneCenterEnable", "0".into());
                }
                "gain_zero" => {
                    params.0.insert("LaneCenterGain", "0".into());
                }
                "missing" => {
                    input.model.lane_lines_len = 0;
                }
                "probability" => {
                    input.model.left_prob = 0.1;
                }
                "nan_probability" => {
                    input.model.left_prob = f64::NAN;
                }
                "nan_path" => {
                    input.model.path_y = vec![f64::NAN, f64::NAN];
                }
                "slow" => {
                    input.car.speed = 1.0;
                }
                "nan_speed" => {
                    input.car.speed = f64::NAN;
                }
                _ => {}
            }
            let lc = guard == "lane_change";
            let first = step(&mut center, &mut clock, &mut input, &mut params, lc, None, true);
            assert!(
                (first - (baseline + SLEW_STEP)).abs() < 1e-12,
                "{guard}: {first} vs {}",
                baseline + SLEW_STEP
            );
            let mut last = first;
            for _ in 0..40 {
                last = step(&mut center, &mut clock, &mut input, &mut params, lc, None, true);
            }
            assert_eq!(last, 0.0, "{guard}");
            assert_eq!(center.last_correction, 0.0, "{guard}");
        }
    }

    #[test]
    fn speed_ramp_and_min_speed_preserve_geometry_jump_protection() {
        let mut params = MockParams::default();
        params.0.insert("LaneCenterMinSpeed", "45".into());
        let mut center = LaneCenterCorrector::default();
        let mut clock = 0.0;
        let mut input = model_input(-0.5, [0.0, 0.99, 0.99, 0.0]);
        let threshold = 45.0 / 3.6;
        input.car.speed = threshold - 1e-6;
        for _ in 0..20 {
            assert_eq!(
                step(&mut center, &mut clock, &mut input, &mut params, false, None, true),
                0.0
            );
        }
        // Jump while below min_speed must still trigger the 1 s geometry holdoff.
        shift_center(&mut input, 1.0, 0.0);
        assert_eq!(
            step(&mut center, &mut clock, &mut input, &mut params, false, None, true),
            0.0
        );
        input.car.speed = threshold;
        for _ in 0..19 {
            assert_eq!(
                step(&mut center, &mut clock, &mut input, &mut params, false, None, true),
                0.0
            );
        }
        let mut result = 0.0;
        for _ in 0..22 {
            result = step(&mut center, &mut clock, &mut input, &mut params, false, None, true);
        }
        assert!(result > 0.0);

        // Low-speed fade: 7.5 km/h produces half strength vs 10+ km/h.
        let mut fade_center = LaneCenterCorrector::default();
        let mut fade_params = MockParams::default();
        let mut fade_clock = 10.0;
        let mut slow_in = model_input(-0.4, [0.0, 0.9, 0.9, 0.0]);
        slow_in.car.speed = 7.5 / 3.6;
        let slow_out = engage(&mut fade_center, &mut fade_clock, &mut slow_in, &mut fade_params, 60);
        // lookahead clamped to 5 m, strength = 0.5 => 2 * 0.4 * 0.5 / 25 = 0.016, cap = min(1.5 / (7.5/3.6)^2, 0.02) = 0.02
        let expected = 2.0 * 0.4 * 0.5 / 25.0;
        assert!((slow_out - expected).abs() < 1e-12, "{slow_out} vs {expected}");
    }

    #[test]
    fn lane_change_holdoff_and_probability_hysteresis() {
        let mut center = LaneCenterCorrector::default();
        let mut params = MockParams::default();
        let mut clock = 10.0;
        let mut input = model_input(0.4, [0.0, 0.9, 0.9, 0.0]);
        step(&mut center, &mut clock, &mut input, &mut params, true, None, true);
        let holdoff_frames =
            (LANE_CENTER_LANE_CHANGE_HOLDOFF_SEC / STEP).round() as usize - 1;
        for _ in 0..holdoff_frames {
            assert_eq!(
                step(&mut center, &mut clock, &mut input, &mut params, false, None, true),
                0.0
            );
        }
        // Lane change forgets lane confidence: 0.4 alone cannot turn it back on.
        let mut weak = model_input(0.4, [0.0, 0.4, 0.4, 0.0]);
        for _ in 0..20 {
            assert_eq!(
                step(&mut center, &mut clock, &mut weak, &mut params, false, None, true),
                0.0
            );
        }
        engage(&mut center, &mut clock, &mut input, &mut params, 40);
        // Once active, 0.4 stays above the 0.3 off threshold.
        assert_ne!(
            step(&mut center, &mut clock, &mut weak, &mut params, false, None, true),
            0.0
        );
    }

    #[test]
    fn lane_avoidance_attenuates_opposing_correction_and_validates_gate() {
        for side in [-1i8, 1i8] {
            let mut center = LaneCenterCorrector::default();
            let mut params = MockParams::default();
            let mut clock = 0.0;
            let mut input = model_input(-0.5 * f64::from(side), [0.0, 0.99, 0.99, 0.0]);
            input.car.speed = 12.0;

            let opposing = Some(LaneAvoidance {
                apply_enabled: true,
                side,
                strength: 1.0,
                approach_start: 0.0,
            });
            let same_dir = Some(LaneAvoidance {
                apply_enabled: true,
                side: -side,
                strength: 1.0,
                approach_start: 0.0,
            });
            let far_away = Some(LaneAvoidance {
                apply_enabled: true,
                side,
                strength: 1.0,
                approach_start: 30.0,
            });

            let baseline = engage(&mut center, &mut clock, &mut input, &mut params, 31);
            assert!(f64::from(side) * baseline > 0.0);
            assert_eq!(
                step(&mut center, &mut clock, &mut input, &mut params, false, same_dir, true),
                baseline
            );
            assert_eq!(
                step(&mut center, &mut clock, &mut input, &mut params, false, far_away, true),
                baseline
            );
            let first = step(&mut center, &mut clock, &mut input, &mut params, false, opposing, true);
            assert!((f64::from(side) * (baseline - first) - SLEW_STEP).abs() < 1e-12);
            let mut last = first;
            for _ in 0..20 {
                last = step(&mut center, &mut clock, &mut input, &mut params, false, opposing, true);
            }
            assert_eq!(last, 0.0);
        }

        // Verify controlsd.py:321-327 active_avoidance gate.
        let mut s = Inputs::default();
        s.now = 10.10;
        s.times.lateral = 10_000_000_000;
        s.model_time = 10_050_000_000;
        s.lateral.valid = true;
        s.lateral.model_mono_time = 10_000_000_000;
        s.lateral.lane_avoidance = LaneAvoidance {
            apply_enabled: true,
            side: 1,
            strength: 0.8,
            approach_start: 5.0,
        };
        assert!(active_avoidance(&s, false).is_some());
        assert!(active_avoidance(&s, true).is_none());
        let checks: &[fn(&mut Inputs)] = &[
            |x| x.lateral.lane_avoidance.apply_enabled = false,
            |x| x.lateral.valid = false,
            |x| x.car.steering_pressed = true,
            |x| x.car.brake = true,
            |x| x.car.gas = true,
            |x| x.now = 10.21,
            |x| x.now = 9.99,
            |x| x.lateral.model_mono_time = 9_800_000_000,
            |x| x.lateral.lane_avoidance.side = 0,
            |x| x.lateral.lane_avoidance.strength = 0.0,
            |x| x.lateral.lane_avoidance.strength = 1.1,
            |x| x.lateral.lane_avoidance.approach_start = f64::NAN,
        ];
        for mutate in checks {
            let mut bad = Inputs::default();
            bad.now = s.now;
            bad.times.lateral = s.times.lateral;
            bad.model_time = s.model_time;
            bad.lateral.valid = s.lateral.valid;
            bad.lateral.model_mono_time = s.lateral.model_mono_time;
            bad.lateral.lane_avoidance = s.lateral.lane_avoidance;
            mutate(&mut bad);
            assert!(active_avoidance(&bad, false).is_none());
        }
    }

    #[test]
    fn suppresses_abrupt_geometry_jumps_and_recovers_after_stable_frames() {
        for side in [-1.0, 1.0] {
            for jump in ["midpoint", "one_boundary"] {
                let mut center = LaneCenterCorrector::default();
                let mut params = MockParams::default();
                let mut clock = 0.0;
                let mut input = model_input(-0.5 * side, [0.0, 0.99, 0.99, 0.0]);
                input.car.speed = 12.0;
                let baseline = engage(&mut center, &mut clock, &mut input, &mut params, 21);
                assert!(side * baseline > 0.0);

                if jump == "midpoint" {
                    shift_center(&mut input, side * 1.0, 0.0);
                } else {
                    shift_center(&mut input, side * 0.30, -0.60);
                }
                let mut first = step(&mut center, &mut clock, &mut input, &mut params, false, None, true);
                assert!((side * (baseline - first) - SLEW_STEP).abs() < 1e-12);
                for _ in 0..19 {
                    let prev = first;
                    first = step(&mut center, &mut clock, &mut input, &mut params, false, None, true);
                    let delta = side * (first - prev);
                    assert!(-(SLEW_STEP + 1e-12) <= delta && delta <= 0.0);
                }
                assert!(first.abs() < 1e-12);
                for _ in 0..28 {
                    let prev = first;
                    first = step(&mut center, &mut clock, &mut input, &mut params, false, None, true);
                    let delta = side * (first - prev);
                    assert!(0.0 <= delta && delta <= SLEW_STEP + 1e-12);
                }
                assert!(side * first > 0.0);
            }
        }
    }

    #[test]
    fn clamping_bounds_and_live_settings() {
        let mut params = MockParams::default();
        assert_eq!(
            LaneCenterCorrector::read_settings(&mut params).unwrap(),
            (true, 0.20, 1.0)
        );
        params.0.insert("LaneCenterEnable", "0".into());
        params.0.insert("LaneCenterThreshold", "30".into());
        params.0.insert("LaneCenterGain", "5".into());
        assert_eq!(
            LaneCenterCorrector::read_settings(&mut params).unwrap(),
            (false, 0.30, 0.5)
        );

        // Engage with huge offset at low, mid, and high speeds to verify exact caps.
        for speed in [3.0, 10.0, 30.0] {
            let mut center = LaneCenterCorrector::default();
            let mut cap_params = MockParams::default();
            cap_params.0.insert("LaneCenterGain", "20".into());
            let mut clock = 10.0;
            let mut input = model_input(100.0, [0.0, 0.9, 0.9, 0.0]);
            input.car.speed = speed;
            let out = engage(&mut center, &mut clock, &mut input, &mut cap_params, 80);
            let cap = (1.5 / speed.max(1.0).powi(2)).min(0.02);
            assert!(
                (out.abs() - cap).abs() < 1e-12,
                "speed={speed}: |{out}| vs cap={cap}"
            );
        }
    }
}
