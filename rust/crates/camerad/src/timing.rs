use serde::Serialize;

#[derive(Debug, Default)]
pub struct CameraEventTiming {
    last_sof: u64,
    last_report: u64,
    suppressed: u64,
}

#[derive(Debug, Serialize)]
pub struct TimingSample {
    pub sof_delta_ns: u64,
    pub event_age_ns: u64,
    pub suppressed: u64,
    pub report: bool,
}

impl CameraEventTiming {
    pub fn observe(&mut self, sof: u64, received: u64) -> TimingSample {
        let delta = if self.last_sof != 0 {
            sof.saturating_sub(self.last_sof)
        } else {
            0
        };
        let age = received.saturating_sub(sof);
        self.last_sof = sof;
        let anomalous = delta > 75_000_000 || age > 75_000_000;
        let report = anomalous
            && (self.last_report == 0 || received.wrapping_sub(self.last_report) >= 1_000_000_000);
        let sample = TimingSample {
            sof_delta_ns: delta,
            event_age_ns: age,
            suppressed: self.suppressed,
            report,
        };
        if report {
            self.last_report = received;
            self.suppressed = 0;
        } else if anomalous {
            self.suppressed = self.suppressed.wrapping_add(1);
        }
        sample
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normal_camera_cadence_does_not_log() {
        let mut timing = CameraEventTiming::default();
        let mut sof = 1_000_000_000u64;
        while sof < 10_000_000_000 {
            assert!(!timing.observe(sof, sof + 30_000_000).report);
            sof += 50_000_000;
        }
    }

    #[test]
    fn long_sof_interval_and_late_userspace_arrival_remain_distinguishable() {
        let mut timing = CameraEventTiming::default();
        timing.observe(1_000_000_000, 1_048_000_000);

        // Ioniq 5 594--7: consecutive frame/request IDs with a 102.044 ms SOF gap.
        let gap = timing.observe(1_102_044_320, 1_146_931_320);
        assert!(gap.report);
        assert_eq!(gap.sof_delta_ns, 102_044_320);
        assert_eq!(gap.event_age_ns, 44_887_000);

        let mut late = CameraEventTiming::default();
        late.observe(1_000_000_000, 1_030_000_000);
        let queued = late.observe(1_050_000_000, 1_140_000_000);
        assert!(queued.report);
        assert_eq!(queued.sof_delta_ns, 50_000_000);
        assert_eq!(queued.event_age_ns, 90_000_000);
    }

    #[test]
    fn persistent_stalls_have_bounded_logging_per_camera() {
        let mut timing = CameraEventTiming::default();
        assert!(timing.observe(1_000_000_000, 1_100_000_000).report);
        for i in 1..20u64 {
            assert!(
                !timing
                    .observe(1_000_000_000 + i * 50_000_000, 1_100_000_000 + i * 50_000_000)
                    .report
            );
        }
        let next = timing.observe(2_000_000_000, 2_100_000_000);
        assert!(next.report);
        assert_eq!(next.suppressed, 19);
        assert!(!timing.observe(2_050_000_000, 2_080_000_000).report);
    }

    #[test]
    fn startup_and_repeated_or_backward_sof_cannot_underflow_the_delta() {
        let mut timing = CameraEventTiming::default();
        assert_eq!(
            timing
                .observe(1_000_000_000_000, 1_000_030_000_000)
                .sof_delta_ns,
            0
        );
        let repeated = timing.observe(1_000_000_000_000, 1_000_040_000_000);
        assert_eq!(repeated.sof_delta_ns, 0);
        assert!(!repeated.report);
        let backwards = timing.observe(999_999_000_000, 1_000_050_000_000);
        assert_eq!(backwards.sof_delta_ns, 0);
        assert!(!backwards.report);
        let future = timing.observe(1_000_050_000_000, 1_000_040_000_000);
        assert_eq!(future.event_age_ns, 0);
        assert!(!future.report);
    }
}
