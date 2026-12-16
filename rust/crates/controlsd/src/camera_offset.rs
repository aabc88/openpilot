//! Laneless camera-offset corrector (`CameraOffsetCorrector`).
//!
//! Direct port of `CameraOffsetCorrector` in
//! `openpilot/selfdrive/controls/lib/drive_helpers.py`.
//!
//! Sign convention (matching `controlsd`): positive curvature steers right
//! (`+y` is right). Positive `CameraOffset` (cm) shifts the vehicle right;
//! negative shifts left; `0` disables the corrector.
//!
//! Active only when the lane-line probability gate confirms either:
//! - `left_only`: left line `[1]` active and right line `[2]` inactive, OR
//! - `leftmost`: left line `[1]` active and far-left line `[0]` inactive,
//! debounced 1.0 s on and 2.0 s off.
use crate::{ev4_path::setting, inputs::Inputs, parameters::Parameters, Error};

const MIN_SPEED: f64 = 1.0;
const CAMERA_OFFSET_PROB_ON: f64 = 0.5;
const CAMERA_OFFSET_PROB_OFF: f64 = 0.3;
const CAMERA_OFFSET_FAR_PROB_ON: f64 = 0.35;
const CAMERA_OFFSET_FAR_PROB_OFF: f64 = 0.25;
const CAMERA_OFFSET_LOOKAHEAD_TIME: f64 = 1.0;
const CAMERA_OFFSET_LOOKAHEAD_MIN: f64 = 5.0;
const CAMERA_OFFSET_LOOKAHEAD_MAX: f64 = 30.0;
const CAMERA_OFFSET_MAX_LAT_ACCEL: f64 = 1.5;
const CAMERA_OFFSET_MAX_CURVATURE: f64 = 0.02;
const CAMERA_OFFSET_DEFAULT_M: f64 = 0.0;
const CAMERA_OFFSET_MAX_M: f64 = 0.5;
const CAMERA_OFFSET_LANE_CHANGE_HOLDOFF_SEC: f64 = 2.0;
const CAMERA_OFFSET_SLEW_RATE: f64 = 0.01;
const CAMERA_OFFSET_GATE_ON_SEC: f64 = 1.0;
const CAMERA_OFFSET_GATE_OFF_HOLD_SEC: f64 = 2.0;

#[derive(Default)]
pub struct CameraOffsetCorrector {
    left_active: bool,
    right_active: bool,
    far_left_active: bool,
    pub last_correction: f64,
    lane_change_holdoff_until: Option<f64>,
    prev_kappa: f64,
    prev_time: Option<f64>,
    gate_on: bool,
    gate_cond_since: Option<f64>,
    gate_lost_since: Option<f64>,
}

impl CameraOffsetCorrector {
    fn reset_gate(&mut self) {
        self.gate_on = false;
        self.gate_cond_since = None;
        self.gate_lost_since = None;
    }

    fn read_offset_m(params: &mut impl Parameters) -> Result<f64, Error> {
        let raw_cm = setting(params, "CameraOffset", 0.0)?;
        let offset_m = raw_cm * 0.01;
        if !offset_m.is_finite() {
            return Ok(CAMERA_OFFSET_DEFAULT_M);
        }
        Ok(offset_m.clamp(-CAMERA_OFFSET_MAX_M, CAMERA_OFFSET_MAX_M))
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
        let max_delta = CAMERA_OFFSET_SLEW_RATE * dt;
        self.prev_kappa += (kappa - self.prev_kappa).clamp(-max_delta, max_delta);
        self.prev_kappa
    }

    pub fn update(
        &mut self,
        input: &Inputs,
        lane_changing: bool,
        params: &mut impl Parameters,
    ) -> Result<f64, Error> {
        let kappa = self.update_impl(input, lane_changing, params)?;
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
        let offset_m = Self::read_offset_m(params)?;
        if offset_m == 0.0 {
            self.left_active = false;
            self.right_active = false;
            self.far_left_active = false;
            self.reset_gate();
            return Ok(0.0);
        }
        let now = input.now;
        if !now.is_finite() {
            self.reset_gate();
            return Ok(0.0);
        }
        if lane_changing {
            self.left_active = false;
            self.right_active = false;
            self.far_left_active = false;
            self.reset_gate();
            self.lane_change_holdoff_until = Some(now + CAMERA_OFFSET_LANE_CHANGE_HOLDOFF_SEC);
            return Ok(0.0);
        }
        if self
            .lane_change_holdoff_until
            .is_some_and(|until| now < until)
        {
            self.reset_gate();
            return Ok(0.0);
        }
        let v_ego = input.car.speed;
        if !v_ego.is_finite() {
            self.reset_gate();
            return Ok(0.0);
        }
        let strength = ((v_ego * 3.6 - 5.0) / 5.0).clamp(0.0, 1.0);
        if strength <= 0.0 {
            self.reset_gate();
            return Ok(0.0);
        }
        Ok(self.compute(input, now, v_ego, offset_m, strength))
    }

    fn compute(
        &mut self,
        input: &Inputs,
        now: f64,
        v_ego: f64,
        offset_m: f64,
        strength: f64,
    ) -> f64 {
        let m = &input.model;
        if m.lane_probs_len < 4 {
            return 0.0;
        }
        let (l_prob, r_prob, f_prob) = (m.left_prob, m.right_prob, m.far_left_prob);
        if l_prob > CAMERA_OFFSET_PROB_ON {
            self.left_active = true;
        } else if l_prob < CAMERA_OFFSET_PROB_OFF {
            self.left_active = false;
        }
        if r_prob > CAMERA_OFFSET_PROB_ON {
            self.right_active = true;
        } else if r_prob < CAMERA_OFFSET_PROB_OFF {
            self.right_active = false;
        }
        if f_prob > CAMERA_OFFSET_FAR_PROB_ON {
            self.far_left_active = true;
        } else if f_prob < CAMERA_OFFSET_FAR_PROB_OFF {
            self.far_left_active = false;
        }

        let left_only = self.left_active && !self.right_active;
        let leftmost = self.left_active && !self.far_left_active;
        let cond = left_only || leftmost;
        if cond {
            let since = *self.gate_cond_since.get_or_insert(now);
            self.gate_lost_since = None;
            if now - since >= CAMERA_OFFSET_GATE_ON_SEC {
                self.gate_on = true;
            }
        } else {
            let since = *self.gate_lost_since.get_or_insert(now);
            self.gate_cond_since = None;
            if now - since >= CAMERA_OFFSET_GATE_OFF_HOLD_SEC {
                self.gate_on = false;
            }
        }
        if !self.gate_on {
            return 0.0;
        }

        let lookahead = (v_ego * CAMERA_OFFSET_LOOKAHEAD_TIME)
            .clamp(CAMERA_OFFSET_LOOKAHEAD_MIN, CAMERA_OFFSET_LOOKAHEAD_MAX);
        let kappa = 2.0 * offset_m * strength / (lookahead * lookahead);
        let max_kappa = (CAMERA_OFFSET_MAX_LAT_ACCEL / v_ego.max(MIN_SPEED).powi(2))
            .min(CAMERA_OFFSET_MAX_CURVATURE);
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
    const SLEW_STEP: f64 = CAMERA_OFFSET_SLEW_RATE * STEP;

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

    fn prob_input(speed: f64, probs: [f64; 4]) -> Inputs {
        let mut s = Inputs::default();
        s.car.speed = speed;
        s.model.lane_probs_len = 4;
        s.model.far_left_prob = probs[0];
        s.model.left_prob = probs[1];
        s.model.right_prob = probs[2];
        s.model.outer_prob = probs[3];
        s
    }

    fn step(
        corr: &mut CameraOffsetCorrector,
        clock: &mut f64,
        input: &mut Inputs,
        params: &mut MockParams,
        lane_changing: bool,
    ) -> f64 {
        *clock += STEP;
        input.now = *clock;
        corr.update(input, lane_changing, params).unwrap()
    }

    #[test]
    fn disabled_or_zero_offset_returns_zero() {
        let mut corr = CameraOffsetCorrector::default();
        let mut params = MockParams::default();
        let mut clock = 10.0;
        let mut input = prob_input(15.0, [0.0, 0.9, 0.9, 0.0]);
        for _ in 0..40 {
            assert_eq!(step(&mut corr, &mut clock, &mut input, &mut params, false), 0.0);
        }
        params.0.insert("CameraOffset", "0".into());
        for _ in 0..40 {
            assert_eq!(step(&mut corr, &mut clock, &mut input, &mut params, false), 0.0);
        }
    }

    #[test]
    fn offset_conversion_sign_gate_debounce_and_clamping() {
        for (cm, sign) in [("30", 1.0), ("-30", -1.0)] {
            let mut corr = CameraOffsetCorrector::default();
            let mut params = MockParams::default();
            params.0.insert("CameraOffset", cm.into());
            let mut clock = 10.0;
            // Leftmost lane: left active, right active, far-left inactive.
            let mut input = prob_input(15.0, [0.05, 0.9, 0.9, 0.0]);
            // Needs 1.0 s (20 steps of 0.05 s) of continuous condition before turning on.
            for _ in 0..20 {
                assert_eq!(step(&mut corr, &mut clock, &mut input, &mut params, false), 0.0);
            }
            let mut val = 0.0;
            for _ in 0..40 {
                val = step(&mut corr, &mut clock, &mut input, &mut params, false);
            }
            let expected = sign * 2.0 * 0.30 / (15.0 * 15.0);
            assert!((val - expected).abs() < 1e-12, "{val} vs {expected}");

            // Losing gate condition (middle lane: far-left > 0.35) holds for 2.0 s before dropping.
            input.model.far_left_prob = 0.40;
            for _ in 0..39 {
                let held = step(&mut corr, &mut clock, &mut input, &mut params, false);
                assert!((held - expected).abs() < 1e-12);
            }
            // Brief recovery resets gate_lost_since; losing again starts fresh 2.0 s hold.
            input.model.far_left_prob = 0.10;
            assert!((step(&mut corr, &mut clock, &mut input, &mut params, false) - expected).abs() < 1e-12);
            input.model.far_left_prob = 0.40;
            for _ in 0..40 {
                step(&mut corr, &mut clock, &mut input, &mut params, false);
            }
            let releasing = step(&mut corr, &mut clock, &mut input, &mut params, false);
            assert!((sign * (expected - releasing) - SLEW_STEP).abs() < 1e-12);
            let mut last = releasing;
            for _ in 0..20 {
                last = step(&mut corr, &mut clock, &mut input, &mut params, false);
            }
            assert_eq!(last, 0.0);
        }

        // Clamping: +/-50 cm param cap, 0.02 1/m low-speed cap, 1.5 m/s^2 high-speed cap.
        let mut corr = CameraOffsetCorrector::default();
        let mut params = MockParams::default();
        params.0.insert("CameraOffset", "100".into()); // clamped to 0.50 m
        let mut clock = 10.0;
        let mut input = prob_input(5.0, [0.0, 0.9, 0.0, 0.0]);
        for _ in 0..80 {
            step(&mut corr, &mut clock, &mut input, &mut params, false);
        }
        // 2 * 0.50 / 25 = 0.04, capped by CAMERA_OFFSET_MAX_CURVATURE = 0.02.
        assert!((corr.last_correction - 0.02).abs() < 1e-12);
        input.car.speed = 40.0;
        for _ in 0..80 {
            step(&mut corr, &mut clock, &mut input, &mut params, false);
        }
        // lookahead=30 => raw=2*0.5/900=0.001111, capped by 1.5/1600 = 0.0009375.
        let high_cap = 1.5 / (40.0 * 40.0);
        assert!((corr.last_correction - high_cap).abs() < 1e-12);
    }

    #[test]
    fn gate_accepts_left_only_and_rejects_right_only_middle_lane_and_short_probs() {
        // Right-only must stay 0.
        let mut corr = CameraOffsetCorrector::default();
        let mut params = MockParams::default();
        params.0.insert("CameraOffset", "30".into());
        let mut clock = 10.0;
        let mut right_only = prob_input(15.0, [0.0, 0.1, 0.9, 0.0]);
        for _ in 0..40 {
            assert_eq!(
                step(&mut corr, &mut clock, &mut right_only, &mut params, false),
                0.0
            );
        }

        // Middle lane (left + right + far-left all active) must stay 0.
        let mut middle = prob_input(15.0, [0.40, 0.9, 0.9, 0.0]);
        for _ in 0..40 {
            assert_eq!(
                step(&mut corr, &mut clock, &mut middle, &mut params, false),
                0.0
            );
        }

        // Short lane_probs_len (< 4) must stay 0.
        let mut short = prob_input(15.0, [0.0, 0.9, 0.0, 0.0]);
        short.model.lane_probs_len = 3;
        for _ in 0..40 {
            assert_eq!(
                step(&mut corr, &mut clock, &mut short, &mut params, false),
                0.0
            );
        }

        // Left-only (even if far-left is visible) activates after 1.0 s.
        let mut left_only = prob_input(15.0, [0.8, 0.9, 0.1, 0.0]);
        let mut out = 0.0;
        for _ in 0..40 {
            out = step(&mut corr, &mut clock, &mut left_only, &mut params, false);
        }
        assert!((out - 2.0 * 0.30 / 225.0).abs() < 1e-12);
    }

    #[test]
    fn speed_fade_and_lane_change_suppression() {
        let mut corr = CameraOffsetCorrector::default();
        let mut params = MockParams::default();
        params.0.insert("CameraOffset", "25".into());
        let mut clock = 10.0;

        // <= 5 km/h stays 0 and keeps gate reset.
        let mut input = prob_input(5.0 / 3.6, [0.0, 0.9, 0.0, 0.0]);
        for _ in 0..30 {
            assert_eq!(step(&mut corr, &mut clock, &mut input, &mut params, false), 0.0);
        }

        // 7.5 km/h => strength = 0.5, lookahead clamped to 5.0 m => 2 * 0.25 * 0.5 / 25 = 0.01.
        input.car.speed = 7.5 / 3.6;
        let mut mid = 0.0;
        for _ in 0..60 {
            mid = step(&mut corr, &mut clock, &mut input, &mut params, false);
        }
        assert!((mid - 0.01).abs() < 1e-12, "{mid}");

        // Lane change slews correction down to 0 and enforces 2.0 s holdoff + 1.0 s gate re-arm.
        let first_drop = step(&mut corr, &mut clock, &mut input, &mut params, true);
        assert!((mid - first_drop - SLEW_STEP).abs() < 1e-12);
        // Drain to 0 during holdoff (2.0 s = 40 steps; 20 steps reach 0.0).
        let mut val = first_drop;
        for _ in 0..39 {
            val = step(&mut corr, &mut clock, &mut input, &mut params, false);
        }
        assert_eq!(val, 0.0);
        // After 2.0 s holdoff ends, gate still needs 1.0 s (20 steps) to re-enable.
        for _ in 0..20 {
            assert_eq!(step(&mut corr, &mut clock, &mut input, &mut params, false), 0.0);
        }
        assert!(step(&mut corr, &mut clock, &mut input, &mut params, false) > 0.0);

        // Live disable (CameraOffset = 0) slews down cleanly.
        for _ in 0..40 {
            mid = step(&mut corr, &mut clock, &mut input, &mut params, false);
        }
        assert!((mid - 0.01).abs() < 1e-12, "{mid}");
        params.0.insert("CameraOffset", "0".into());
        let drop = step(&mut corr, &mut clock, &mut input, &mut params, false);
        assert!((mid - drop - SLEW_STEP).abs() < 1e-12);
    }
}
