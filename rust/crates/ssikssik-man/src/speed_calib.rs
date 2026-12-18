//! GPS speed calibration (`GpsSpeedCalib`) learner and camera target conversion.
//!
//! Offline-parity port of `openpilot/selfdrive/ssikssik/speed_calib.py`.
//! Learns `k = true_speed / carState.vEgo` from GPS Doppler speed into a cumulative
//! sparse histogram persisted in `GpsSpeedHist`, `GpsSpeedRatio`, and `GpsSpeedRatioWeight`.

use crate::Error;
use openpilot_params::Params;
use std::collections::{BTreeMap, VecDeque};

pub const GPS_LAG_NS: u64 = 350_000_000;
pub const MATCH_TOL_NS: u64 = 60_000_000;
pub const MIN_SPEED: f64 = 10.0;
pub const MAX_ACCEL: f64 = 0.3;
pub const MAX_STEER_DEG: f64 = 5.0;
pub const MAX_GRADE: f64 = 0.02;
pub const MAX_H_ACC: f64 = 5.0;
pub const MAX_SPEED_ACC: f64 = 0.5;

pub const BIN_LO: f64 = 0.90;
pub const BIN_STEP: f64 = 0.0005;
pub const N_BINS: usize = 401;
pub const MIN_SAMPLES: f64 = 300.0;
pub const SAVE_PERIOD_NS: u64 = 60_000_000_000;
pub const W_CAP: f64 = 30_000.0;
pub const K_MIN: f64 = 0.90;
pub const K_MAX: f64 = 1.05;
pub const CS_BUF_CAP: usize = 32;

pub fn bin_of(ratio: f64) -> Option<usize> {
    if !ratio.is_finite() {
        return None;
    }
    let idx = ((ratio - BIN_LO) / BIN_STEP).round_ties_even();
    if !idx.is_finite() || idx < 0.0 || idx >= N_BINS as f64 {
        return None;
    }
    Some(idx as usize)
}

pub fn hist_median(hist: &BTreeMap<usize, f64>) -> f64 {
    let total: f64 = hist.values().copied().sum();
    let half = total / 2.0;
    if !half.is_finite() || half <= 0.0 {
        return 0.0;
    }
    let mut acc = 0.0;
    for (&bin, &count) in hist {
        acc += count;
        if acc >= half {
            return BIN_LO + bin as f64 * BIN_STEP;
        }
    }
    0.0
}

pub fn camera_target_kph(target_kph: f64, k: f64, v_clu_ratio: f64) -> f64 {
    if !(K_MIN..=K_MAX).contains(&k)
        || !v_clu_ratio.is_finite()
        || v_clu_ratio <= 0.5
        || !target_kph.is_finite()
        || target_kph >= 250.0
    {
        return target_kph;
    }
    target_kph / (k * v_clu_ratio)
}

pub(crate) fn parse_f64(bytes: &[u8]) -> f64 {
    std::str::from_utf8(bytes)
        .ok()
        .and_then(|s| s.trim().parse::<f64>().ok())
        .filter(|v| v.is_finite())
        .unwrap_or(0.0)
}

fn read_param_f64(params: &Params, key: &str) -> Result<f64, Error> {
    Ok(params.get(key)?.as_deref().map_or(0.0, parse_f64))
}

fn parse_hist(bytes: &[u8]) -> Result<BTreeMap<usize, f64>, ()> {
    let text = std::str::from_utf8(bytes).map_err(|_| ())?.trim();
    if text.is_empty() {
        return Ok(BTreeMap::new());
    }
    let value: serde_json::Value = serde_json::from_str(text).map_err(|_| ())?;
    if value.is_null() {
        return Ok(BTreeMap::new());
    }
    let map = value.as_object().ok_or(())?;
    let mut hist = BTreeMap::new();
    for (key, val) in map {
        let idx = key.trim().parse::<i64>().map_err(|_| ())?;
        let count = match val {
            serde_json::Value::Number(n) => n.as_f64().ok_or(())?,
            serde_json::Value::String(s) => s.trim().parse::<f64>().map_err(|_| ())?,
            _ => return Err(()),
        };
        if !count.is_finite() {
            return Err(());
        }
        if (0..N_BINS as i64).contains(&idx) && count > 0.0 && count <= W_CAP {
            hist.insert(idx as usize, count);
        }
    }
    Ok(hist)
}

#[derive(Clone, Copy, Debug, Default)]
pub struct SpeedCalibInput {
    pub device_alive: bool,
    pub device_started: bool,
    pub device_mono_ns: u64,
    pub car_updated: bool,
    pub car_mono_ns: u64,
    pub v_ego: f64,
    pub a_ego: f64,
    pub steering_angle_deg: f64,
    pub standstill: bool,
    pub gps_updated: bool,
    pub gps_mono_ns: u64,
    pub gps_has_fix: bool,
    pub gps_horizontal_accuracy: f64,
    pub gps_speed_accuracy: f64,
    pub gps_speed: f64,
    pub gps_v_ned_down: Option<f64>,
}

#[derive(Clone, Debug, Default)]
pub struct GpsSpeedCalib {
    pub hist: BTreeMap<usize, f64>,
    pub n: u64,
    pub n_saved: u64,
    cs_buf: VecDeque<(u64, bool, f64)>,
    pub started: bool,
    last_gps_ns: u64,
    last_save_ns: u64,
}

impl GpsSpeedCalib {
    pub fn load(&mut self, params: &Params) -> Result<(), Error> {
        let mut hist = match params.get("GpsSpeedHist")? {
            Some(bytes) => match parse_hist(&bytes) {
                Ok(hist) => hist,
                Err(()) => {
                    let preview = String::from_utf8_lossy(&bytes);
                    let snippet: String = preview.chars().take(80).collect();
                    eprintln!("GpsSpeedCalib: bad GpsSpeedHist {snippet:?}, starting empty");
                    BTreeMap::new()
                }
            },
            None => BTreeMap::new(),
        };
        if hist.is_empty() {
            let k = read_param_f64(params, "GpsSpeedRatio")?;
            let w = read_param_f64(params, "GpsSpeedRatioWeight")?;
            if (K_MIN..=K_MAX).contains(&k) && w > 0.0 && w.is_finite() {
                if let Some(bin) = bin_of(k) {
                    hist.insert(bin, w.min(W_CAP));
                }
            }
        }
        self.hist = hist;
        self.n = 0;
        self.n_saved = 0;
        Ok(())
    }

    pub fn add_ratio(&mut self, ratio: f64) {
        let Some(bin) = bin_of(ratio) else {
            return;
        };
        *self.hist.entry(bin).or_insert(0.0) += 1.0;
        self.n += 1;
    }

    pub fn median(&self) -> f64 {
        hist_median(&self.hist)
    }

    pub fn update(&mut self, params: &Params, input: &SpeedCalibInput) -> Result<(), Error> {
        let started = input.device_alive && input.device_started;
        if self.started && !started {
            self.started = false;
            self.finish(params)?;
        }
        if started && !self.started {
            self.load(params)?;
            self.last_save_ns = input.device_mono_ns;
            self.started = true;
        }
        if !started {
            return Ok(());
        }
        let now_ns = input.device_mono_ns;
        if now_ns.saturating_sub(self.last_save_ns) > SAVE_PERIOD_NS
            && self.save(params)?.is_some()
        {
            self.last_save_ns = now_ns;
        }

        if input.car_updated {
            let ok = input.v_ego.is_finite()
                && input.v_ego > MIN_SPEED
                && input.a_ego.abs() < MAX_ACCEL
                && input.steering_angle_deg.abs() < MAX_STEER_DEG
                && !input.standstill;
            if self.cs_buf.len() >= CS_BUF_CAP {
                self.cs_buf.pop_front();
            }
            self.cs_buf.push_back((input.car_mono_ns, ok, input.v_ego));
        }

        let gps_ns = input.gps_mono_ns;
        if !input.gps_updated || gps_ns == self.last_gps_ns {
            return Ok(());
        }
        self.last_gps_ns = gps_ns;
        let Some(v_down) = input.gps_v_ned_down else {
            return Ok(());
        };
        if !(input.gps_has_fix
            && input.gps_horizontal_accuracy < MAX_H_ACC
            && input.gps_speed_accuracy < MAX_SPEED_ACC
            && input.gps_speed.is_finite()
            && input.gps_speed > MIN_SPEED
            && v_down.abs() < MAX_GRADE * input.gps_speed)
        {
            return Ok(());
        }
        let want = i128::from(gps_ns) - i128::from(GPS_LAG_NS);
        let best = self
            .cs_buf
            .iter()
            .copied()
            .min_by_key(|s| (i128::from(s.0) - want).abs());
        let Some((car_ns, ok, v_ego)) = best else {
            return Ok(());
        };
        if (i128::from(car_ns) - want).abs() > i128::from(MATCH_TOL_NS) || !ok {
            return Ok(());
        }
        self.add_ratio(input.gps_speed / v_ego);
        Ok(())
    }

    pub fn save(&mut self, params: &Params) -> Result<Option<(f64, f64)>, Error> {
        if self.n <= self.n_saved {
            return Ok(None);
        }
        let total: f64 = self.hist.values().copied().sum();
        let mut scaled = BTreeMap::new();
        for (&bin, &count) in &self.hist {
            let c = if total > W_CAP {
                count * W_CAP / total
            } else {
                count
            };
            let rounded = (c * 100.0).round_ties_even() / 100.0;
            if rounded > 0.0 {
                scaled.insert(bin, rounded);
            }
        }
        self.hist = scaled;
        let total: f64 = self.hist.values().copied().sum();
        let k = if total >= MIN_SAMPLES {
            self.median().clamp(K_MIN, K_MAX)
        } else {
            0.0
        };
        let hist_json = serde_json::to_vec(&self.hist)?;
        let ratio_str = format!("{k:.6}");
        let weight_str = format!("{total:.2}");
        params.put("GpsSpeedHist", &hist_json)?;
        params.put("GpsSpeedRatio", ratio_str.as_bytes())?;
        params.put("GpsSpeedRatioWeight", weight_str.as_bytes())?;
        self.n_saved = self.n;
        eprintln!(
            "GpsSpeedCalib: +{} this drive -> k {k:.4} total {total:.0}",
            self.n
        );
        Ok(Some((k, total)))
    }

    pub fn finish(&mut self, params: &Params) -> Result<Option<(f64, f64)>, Error> {
        let out = self.save(params);
        self.n = 0;
        self.n_saved = 0;
        self.cs_buf.clear();
        out
    }
}

#[cfg(test)]
mod tests {
    use super::{
        bin_of, camera_target_kph, parse_f64, parse_hist, GpsSpeedCalib, SpeedCalibInput, BIN_LO,
        BIN_STEP, GPS_LAG_NS, K_MAX, K_MIN, MIN_SAMPLES, W_CAP,
    };
    use crate::serv::settings::Settings;
    use openpilot_params::Params;
    use std::collections::BTreeMap;

    const NS: u64 = 1_000_000_000;

    #[derive(Clone, Copy)]
    struct StepOpts {
        a_ego: f64,
        steer: f64,
        standstill: bool,
        down: Option<f64>,
        h_acc: f64,
        s_acc: f64,
        has_fix: bool,
    }

    impl Default for StepOpts {
        fn default() -> Self {
            Self {
                a_ego: 0.0,
                steer: 0.0,
                standstill: false,
                down: Some(0.0),
                h_acc: 1.0,
                s_acc: 0.2,
                has_fix: true,
            }
        }
    }

    fn test_params() -> (tempfile::TempDir, Params) {
        let dir = tempfile::tempdir().unwrap();
        let params = Params::open(dir.path(), "d").unwrap();
        params.put("AutoCurveSpeedLowerLimit", b"25").unwrap();
        (dir, params)
    }

    fn drive(
        cal: &mut GpsSpeedCalib,
        params: &Params,
        n_gps: u64,
        v_fn: impl Fn(f64) -> f64,
        k_true: f64,
        opts: StepOpts,
    ) {
        let mut last_gps_ns = 0_u64;
        for i in 0..(n_gps * 2) {
            let t = i * NS / 20;
            let t_s = t as f64 / NS as f64;
            let has_gps = i % 2 == 0 && t_s > 0.4;
            let gps_speed = if has_gps {
                last_gps_ns = t;
                k_true * v_fn(t_s - 0.35)
            } else {
                0.0
            };
            let input = SpeedCalibInput {
                device_alive: true,
                device_started: true,
                device_mono_ns: t,
                car_updated: true,
                car_mono_ns: t,
                v_ego: v_fn(t_s),
                a_ego: opts.a_ego,
                steering_angle_deg: opts.steer,
                standstill: opts.standstill,
                gps_updated: has_gps,
                gps_mono_ns: last_gps_ns,
                gps_has_fix: opts.has_fix,
                gps_horizontal_accuracy: opts.h_acc,
                gps_speed_accuracy: opts.s_acc,
                gps_speed,
                gps_v_ned_down: opts.down,
            };
            cal.update(params, &input).unwrap();
        }
    }

    fn offroad(cal: &mut GpsSpeedCalib, params: &Params) {
        let input = SpeedCalibInput {
            device_alive: true,
            device_started: false,
            ..SpeedCalibInput::default()
        };
        cal.update(params, &input).unwrap();
    }

    fn hist_total(params: &Params) -> f64 {
        let bytes = params.get("GpsSpeedHist").unwrap().unwrap();
        parse_hist(&bytes).unwrap().values().copied().sum()
    }

    fn read_ratio(params: &Params) -> f64 {
        params
            .get("GpsSpeedRatio")
            .unwrap()
            .as_deref()
            .map_or(0.0, parse_f64)
    }

    fn read_weight(params: &Params) -> f64 {
        params
            .get("GpsSpeedRatioWeight")
            .unwrap()
            .as_deref()
            .map_or(0.0, parse_f64)
    }

    #[test]
    fn lag_compensation_learns_the_true_ratio_under_a_ramp() {
        let (_dir, params) = test_params();
        let mut cal = GpsSpeedCalib::default();
        drive(
            &mut cal,
            &params,
            1000,
            |t| 20.0 + 0.25 * t.rem_euclid(20.0),
            0.978,
            StepOpts::default(),
        );
        assert!(cal.n > 900);
        assert!((cal.median() - 0.978).abs() < 0.001);
    }

    #[test]
    fn filters_drop_bad_samples_and_early_gps_does_not_underflow() {
        let bad_cases = [
            StepOpts {
                a_ego: 0.5,
                ..StepOpts::default()
            },
            StepOpts {
                steer: 8.0,
                ..StepOpts::default()
            },
            StepOpts {
                standstill: true,
                ..StepOpts::default()
            },
            StepOpts {
                down: Some(1.0),
                ..StepOpts::default()
            },
            StepOpts {
                down: None,
                ..StepOpts::default()
            },
            StepOpts {
                h_acc: 6.0,
                ..StepOpts::default()
            },
            StepOpts {
                s_acc: 0.8,
                ..StepOpts::default()
            },
            StepOpts {
                has_fix: false,
                ..StepOpts::default()
            },
        ];
        for (idx, opts) in bad_cases.into_iter().enumerate() {
            let (_dir, params) = test_params();
            let mut cal = GpsSpeedCalib::default();
            drive(&mut cal, &params, 50, |_| 25.0, 0.978, opts);
            assert_eq!(cal.n, 0, "bad case {idx}");
        }

        // Slow speed dropped.
        let (_dir, params) = test_params();
        let mut cal = GpsSpeedCalib::default();
        drive(&mut cal, &params, 50, |_| 9.0, 0.978, StepOpts::default());
        assert_eq!(cal.n, 0);

        // Early GPS timestamp (< GPS_LAG_NS) must not underflow u64.
        let mut early = GpsSpeedCalib::default();
        let early_input = SpeedCalibInput {
            device_alive: true,
            device_started: true,
            device_mono_ns: 100_000_000,
            car_updated: true,
            car_mono_ns: 0,
            v_ego: 25.0,
            a_ego: 0.0,
            steering_angle_deg: 0.0,
            standstill: false,
            gps_updated: true,
            gps_mono_ns: 100_000_000,
            gps_has_fix: true,
            gps_horizontal_accuracy: 1.0,
            gps_speed_accuracy: 0.2,
            gps_speed: 24.45,
            gps_v_ned_down: Some(0.0),
        };
        assert!(early_input.gps_mono_ns < GPS_LAG_NS);
        early.update(&params, &early_input).unwrap();
        assert_eq!(early.n, 0);

        // Invalid carState frames are still buffered so GPS cannot fall back to an earlier valid one.
        let mut mask = GpsSpeedCalib::default();
        mask.update(
            &params,
            &SpeedCalibInput {
                device_alive: true,
                device_started: true,
                device_mono_ns: 500_000_000,
                car_updated: true,
                car_mono_ns: 500_000_000,
                v_ego: 25.0,
                ..SpeedCalibInput::default()
            },
        )
        .unwrap();
        mask.update(
            &params,
            &SpeedCalibInput {
                device_alive: true,
                device_started: true,
                device_mono_ns: 550_000_000,
                car_updated: true,
                car_mono_ns: 550_000_000,
                v_ego: 25.0,
                a_ego: 0.8,
                ..SpeedCalibInput::default()
            },
        )
        .unwrap();
        mask.update(
            &params,
            &SpeedCalibInput {
                device_alive: true,
                device_started: true,
                device_mono_ns: 900_000_000,
                gps_updated: true,
                gps_mono_ns: 900_000_000,
                gps_has_fix: true,
                gps_horizontal_accuracy: 1.0,
                gps_speed_accuracy: 0.2,
                gps_speed: 24.45,
                gps_v_ned_down: Some(0.0),
                ..SpeedCalibInput::default()
            },
        )
        .unwrap();
        assert_eq!(mask.n, 0);

        // Duplicate GPS logMonoTime is counted only once.
        let mut dedup = GpsSpeedCalib::default();
        dedup
            .update(
                &params,
                &SpeedCalibInput {
                    device_alive: true,
                    device_started: true,
                    device_mono_ns: 500_000_000,
                    car_updated: true,
                    car_mono_ns: 500_000_000,
                    v_ego: 25.0,
                    ..SpeedCalibInput::default()
                },
            )
            .unwrap();
        let dup_gps = SpeedCalibInput {
            device_alive: true,
            device_started: true,
            device_mono_ns: 850_000_000,
            gps_updated: true,
            gps_mono_ns: 850_000_000,
            gps_has_fix: true,
            gps_horizontal_accuracy: 1.0,
            gps_speed_accuracy: 0.2,
            gps_speed: 24.45,
            gps_v_ned_down: Some(0.0),
            ..SpeedCalibInput::default()
        };
        dedup.update(&params, &dup_gps).unwrap();
        dedup.update(&params, &dup_gps).unwrap();
        assert_eq!(dedup.n, 1);
    }

    #[test]
    fn short_drives_accumulate_and_offroad_saves() {
        let (_dir, params) = test_params();
        let mut cal = GpsSpeedCalib::default();
        drive(&mut cal, &params, 100, |_| 25.0, 0.978, StepOpts::default());
        let n1 = cal.n;
        assert!(n1 > 0 && (n1 as f64) < MIN_SAMPLES);
        offroad(&mut cal, &params);
        assert_eq!(read_ratio(&params), 0.0);
        assert!((hist_total(&params) - n1 as f64).abs() < 1e-9);
        assert!((read_weight(&params) - n1 as f64).abs() < 1e-9);
        assert_eq!(cal.n, 0);

        drive(&mut cal, &params, 800, |_| 25.0, 0.978, StepOpts::default());
        let n2 = cal.n;
        offroad(&mut cal, &params);
        let expected_total = (n1 + n2) as f64;
        assert!((hist_total(&params) - expected_total).abs() < 1e-9);
        assert!((read_weight(&params) - expected_total).abs() < 1e-9);
        assert_eq!(cal.n, 0);
        assert!((read_ratio(&params) - 0.978).abs() < 0.001);
    }

    #[test]
    fn periodic_save_and_two_drives_without_double_count() {
        let (_dir, params) = test_params();
        let bin_97 = bin_of(0.97).unwrap();
        params
            .put("GpsSpeedHist", format!(r#"{{"{bin_97}":1000.0}}"#).as_bytes())
            .unwrap();

        let mut cal = GpsSpeedCalib::default();
        drive(&mut cal, &params, 2000, |_| 25.0, 0.978, StepOpts::default());
        assert!(cal.started);
        let mid_total = hist_total(&params);
        assert!(mid_total > 1000.0 + MIN_SAMPLES && mid_total <= 1000.0 + cal.n as f64);
        assert!((mid_total - read_weight(&params)).abs() < 1e-9);

        let n1 = cal.n;
        offroad(&mut cal, &params);
        assert!((hist_total(&params) - (1000.0 + n1 as f64)).abs() < 1e-9);

        drive(&mut cal, &params, 600, |_| 25.0, 0.99, StepOpts::default());
        let n2 = cal.n;
        offroad(&mut cal, &params);
        assert!((hist_total(&params) - (1000.0 + (n1 + n2) as f64)).abs() < 1e-9);
        let expected = BIN_LO + bin_of(0.978).unwrap() as f64 * BIN_STEP;
        assert!((read_ratio(&params) - expected).abs() < 1e-6);
    }

    #[test]
    fn cap_scaling_keeps_the_median_moving() {
        let (_dir, params) = test_params();
        let bin_98 = bin_of(0.98).unwrap();
        params
            .put(
                "GpsSpeedHist",
                format!(r#"{{"{bin_98}":{}}}"#, W_CAP).as_bytes(),
            )
            .unwrap();

        let mut cal = GpsSpeedCalib::default();
        cal.load(&params).unwrap();
        let mut ks = Vec::new();
        for _ in 0..10 {
            for _ in 0..3000 {
                cal.add_ratio(0.97);
            }
            let (k, w) = cal.save(&params).unwrap().unwrap();
            assert!((w - W_CAP).abs() <= 1.0);
            ks.push((k * 10_000.0).round_ties_even() / 10_000.0);
        }
        assert!((ks[0] - 0.98).abs() < 1e-9);
        assert!((ks[ks.len() - 1] - 0.97).abs() < 1e-9);
    }

    #[test]
    fn migration_seed_bad_hist_noop_finish_and_clamp() {
        let (_dir, params) = test_params();
        params.put("GpsSpeedRatio", b"0.985").unwrap();
        params.put("GpsSpeedRatioWeight", b"50000.0").unwrap();

        let mut cal = GpsSpeedCalib::default();
        let expected_seed = BTreeMap::from([(bin_of(0.985).unwrap(), W_CAP)]);
        cal.load(&params).unwrap();
        assert_eq!(cal.hist, expected_seed);

        for corrupt in [
            br#""garbage""#.as_slice(),
            b"not-valid-json",
            br#"{"not_an_int": 10.0}"#,
            br#"{"140": "not_a_float"}"#,
            br#"{"140": null}"#,
        ] {
            params.put("GpsSpeedHist", corrupt).unwrap();
            cal.load(&params).unwrap();
            assert_eq!(cal.hist, expected_seed);
        }

        // Out-of-range bins/counts are filtered out while valid entries survive.
        let bin_97 = bin_of(0.97).unwrap();
        params
            .put(
                "GpsSpeedHist",
                format!(
                    r#"{{"-1":5.0,"401":5.0,"100":0.0,"101":-2.0,"102":40000.0,"{bin_97}":500.0}}"#
                )
                .as_bytes(),
            )
            .unwrap();
        cal.load(&params).unwrap();
        assert_eq!(cal.hist, BTreeMap::from([(bin_97, 500.0)]));

        // No new sample: finish is a no-op and does not overwrite params.
        assert_eq!(cal.finish(&params).unwrap(), None);
        assert!((read_ratio(&params) - 0.985).abs() < 1e-9);

        // Median above K_MAX clamps to K_MAX.
        let bin_108 = bin_of(1.08).unwrap();
        params
            .put("GpsSpeedHist", format!(r#"{{"{bin_108}":1000.0}}"#).as_bytes())
            .unwrap();
        cal.load(&params).unwrap();
        cal.add_ratio(1.08);
        assert_eq!(cal.save(&params).unwrap(), Some((K_MAX, 1001.0)));
        assert_eq!(read_ratio(&params), K_MAX);
    }

    #[test]
    fn learns_while_toggle_off_and_settings_read_preserves_exact_lower_bound() {
        let (_dir, params) = test_params();
        params.put_bool("GpsSpeedCalib", false).unwrap();

        let mut cal = GpsSpeedCalib::default();
        drive(&mut cal, &params, 400, |_| 25.0, 0.978, StepOpts::default());
        offroad(&mut cal, &params);
        assert!((read_ratio(&params) - 0.978).abs() < 0.001);

        // Toggle off -> Settings reports 0.0.
        assert_eq!(Settings::read(&params).unwrap().gps_speed_ratio, 0.0);

        // Toggle on -> Settings reads the learned ratio.
        params.put_bool("GpsSpeedCalib", true).unwrap();
        let learned = Settings::read(&params).unwrap().gps_speed_ratio;
        assert!((learned - 0.978).abs() < 0.001);

        // Exact lower bound 0.90 must not be truncated below K_MIN by f32 parsing.
        params.put("GpsSpeedRatio", b"0.90").unwrap();
        let exact_lo = Settings::read(&params).unwrap().gps_speed_ratio;
        assert_eq!(exact_lo, K_MIN);
        assert_eq!(camera_target_kph(100.0, exact_lo, 1.0), 100.0 / K_MIN);

        // Invalid or empty stored values degrade cleanly to 0.0.
        for bad in [b"".as_slice(), b"abc", b"nan", b"inf", b"-inf"] {
            params.put("GpsSpeedRatio", bad).unwrap();
            assert_eq!(Settings::read(&params).unwrap().gps_speed_ratio, 0.0);
        }
    }

    #[test]
    fn camera_target_kph_bounds_and_true_speed_chain() {
        let k = 1.0 / 1.022;
        let r = 1.022 / 1.063;
        let clu = camera_target_kph(100.0, k, r);
        assert!((clu - 106.3).abs() < 1e-6);
        let v_ego = clu / 3.6 * r;
        assert!((v_ego * k * 3.6 - 100.0).abs() < 1e-6);

        for valid_k in [K_MIN, 0.98, K_MAX] {
            assert_eq!(camera_target_kph(100.0, valid_k, 1.0), 100.0 / valid_k);
        }

        for (bad_k, bad_r, target) in [
            (0.0, r, 100.0),
            (0.8999, 1.0, 80.0),
            (1.0501, 1.0, 80.0),
            (0.01, 1.0, 80.0),
            (2.0, 1.0, 80.0),
            (f64::NAN, 1.0, 80.0),
            (f64::INFINITY, 1.0, 80.0),
            (k, 0.0, 100.0),
            (k, 0.5, 80.0),
            (1.0, f64::NAN, 80.0),
            (1.0, f64::INFINITY, 80.0),
            (k, r, 250.0),
            (k, r, 300.0),
        ] {
            assert_eq!(camera_target_kph(target, bad_k, bad_r), target);
        }
    }
}
