//! Original warning throttle and strict shutdown thresholds.
pub const MICI_DISPLAY_PACED_FPS_WARN: i32 = 25;

#[derive(Clone, Copy, Debug, serde::Deserialize)]
pub struct Sample {
    pub fps: i32,
    pub now: f64,
    pub strict: bool,
}
#[derive(Clone, Copy, Debug, serde::Serialize)]
pub struct Decision {
    pub warning: bool,
    pub critical: bool,
    pub last_log: f64,
}
pub struct Monitor {
    target: i32,
    display_paced: bool,
    last_log: f64,
}
impl Monitor {
    pub fn new(target: i32, now: f64) -> Self {
        Self::with_display_paced(target, false, now)
    }
    pub fn with_display_paced(target: i32, display_paced: bool, now: f64) -> Self {
        Self {
            target,
            display_paced,
            last_log: now,
        }
    }
    pub fn warn_label(&self) -> i32 {
        if self.display_paced {
            MICI_DISPLAY_PACED_FPS_WARN
        } else {
            self.target
        }
    }
    pub fn observe(&mut self, sample: Sample) -> Decision {
        let threshold = if self.display_paced {
            f64::from(MICI_DISPLAY_PACED_FPS_WARN)
        } else {
            f64::from(self.target) * 0.9
        };
        let warning = f64::from(sample.fps) < threshold && sample.now - self.last_log >= 5.0;
        if warning {
            self.last_log = sample.now;
        }
        Decision {
            warning,
            critical: sample.strict && f64::from(sample.fps) < f64::from(self.target) * 0.5,
            last_log: self.last_log,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mici_display_paced_uses_25_fps_warn_threshold() {
        let mut monitor = Monitor::with_display_paced(60, true, 0.0);
        assert_eq!(monitor.warn_label(), 25);

        // Healthy C4 driving FPS (35) and boundary (25) do not warn.
        assert!(!monitor.observe(Sample { fps: 35, now: 100.0, strict: false }).warning);
        assert!(!monitor.observe(Sample { fps: 25, now: 100.0, strict: false }).warning);

        // Genuine drop below 25 warns and throttles to 5.0s.
        let first = monitor.observe(Sample { fps: 24, now: 100.0, strict: false });
        assert!(first.warning);
        assert_eq!(first.last_log, 100.0);
        assert!(!monitor.observe(Sample { fps: 24, now: 104.9, strict: false }).warning);
        assert!(monitor.observe(Sample { fps: 24, now: 105.0, strict: false }).warning);

        // Critical threshold remains target * 0.5 in strict mode.
        assert!(monitor.observe(Sample { fps: 29, now: 110.0, strict: true }).critical);
        assert!(!monitor.observe(Sample { fps: 30, now: 110.0, strict: true }).critical);
    }

    #[test]
    fn non_display_paced_preserves_target_fps_threshold() {
        for (target, ok_fps, low_fps) in [(20, 18, 17), (60, 54, 53)] {
            let mut monitor = Monitor::new(target, 0.0);
            assert_eq!(monitor.warn_label(), target);
            assert!(!monitor.observe(Sample { fps: ok_fps, now: 100.0, strict: false }).warning);
            assert!(monitor.observe(Sample { fps: low_fps, now: 100.0, strict: false }).warning);
        }
    }
}
