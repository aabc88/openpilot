//! Port of selfdrived/vehicle_faults.py: escalate current controller errors.
//! Historical counters alone are not faults.
use std::collections::{BTreeMap, BTreeSet, VecDeque};

const CAN_CONFIRM_S: f64 = 0.5;
const CAN_ERROR_RATE: f64 = 100.0;
const CAN_SAMPLE_GAP_S: f64 = 0.5;
const RECOVERY_S: f64 = 2.0;
const SCC_WINDOW_S: f64 = 1.0;
const SCC_CONFIRM_S: f64 = 0.10;
const SCC_MAX_FAULT_S: f64 = 0.20;
const SCC_SAMPLE_GAP_S: f64 = 0.05;
const SCC_TRANSIENT_RECOVERY_S: f64 = 0.4;

/// One CAN controller as reported by `pandaStates`.
#[derive(Clone, Copy, Debug, Default)]
pub struct CanSample {
    pub error_passive: bool,
    pub bus_off: bool,
    pub total_error_count: u32,
    pub interrupt_rate_fault: bool,
    /// The controller has received or sent at least one frame since boot.
    pub carried_traffic: bool,
}

#[derive(Clone, Debug, Default)]
pub struct PandaSample {
    pub uptime: u32,
    pub buses: [CanSample; 3],
}

#[derive(Debug, Default)]
pub struct VehicleFaultMonitor {
    previous: BTreeMap<(usize, usize), (f64, u32, u32)>,
    can_since: BTreeMap<(usize, usize), f64>,
    can_good_since: Option<f64>,
    can_fault: bool,
    scc_samples: VecDeque<(f64, f64)>,
    scc_last_time: Option<f64>,
    scc_recovered_until: Option<f64>,
    scc_pair_active: bool,
    scc_recovery_since: Option<f64>,
    scc_good_since: Option<f64>,
    scc_fault: bool,
}

impl VehicleFaultMonitor {
    pub fn update_pandas(&mut self, pandas: &[PandaSample], time: f64, valid: bool) -> bool {
        if !valid || !time.is_finite() {
            self.can_good_since = None;
            self.can_since.clear();
            return self.can_fault;
        }
        let (mut growing, mut confirmed, mut fresh) = (false, false, false);
        let mut healthy = !pandas.is_empty();
        let mut keys = BTreeSet::new();
        for (index, panda) in pandas.iter().enumerate() {
            for (bus, state) in panda.buses.iter().enumerate() {
                // A controller that never exchanged a frame is not part of this
                // car's control path: a Casper EV logged 10k errors/s on its
                // unused middle controller while both used buses were clean.
                // Losing a used bus is still caught by canError/canBusMissing.
                if !state.carried_traffic {
                    continue;
                }
                let key = (index, bus);
                keys.insert(key);
                healthy &= !(state.error_passive || state.bus_off);
                let count = state.total_error_count;
                let previous = self.previous.get(&key).copied();
                if previous.is_some_and(|sample| time <= sample.0) {
                    continue;
                }
                fresh = true;
                self.previous.insert(key, (time, count, panda.uptime));
                let dt = previous.map_or(0.0, |sample| time - sample.0);
                let continuous = previous.is_some_and(|sample| {
                    dt <= CAN_SAMPLE_GAP_S && panda.uptime >= sample.2 && count >= sample.1
                });
                if !continuous {
                    self.can_good_since = None;
                }
                let current = previous
                    .filter(|_| continuous && dt > 0.0)
                    .is_some_and(|sample| {
                        f64::from(count - sample.1) / dt >= CAN_ERROR_RATE
                            && (state.error_passive || state.bus_off)
                            && state.interrupt_rate_fault
                    });
                if current {
                    growing = true;
                    let since = *self
                        .can_since
                        .entry(key)
                        .or_insert_with(|| previous.map_or(time, |sample| sample.0));
                    confirmed |= time - since >= CAN_CONFIRM_S;
                } else {
                    self.can_since.remove(&key);
                }
            }
        }
        self.previous.retain(|key, _| keys.contains(key));
        self.can_since.retain(|key, _| keys.contains(key));
        if fresh {
            if growing || !healthy {
                self.can_good_since = None;
            } else if self.can_good_since.is_none() {
                self.can_good_since = Some(time);
            }
            if confirmed {
                self.can_fault = true;
            } else if self.can_fault
                && self
                    .can_good_since
                    .is_some_and(|since| time - since >= RECOVERY_S)
            {
                self.can_fault = false;
            }
        }
        self.can_fault
    }

    fn pending_scc_duration(&self) -> f64 {
        self.scc_samples
            .iter()
            .filter(|(time, _)| self.scc_recovered_until.is_none_or(|end| *time > end))
            .map(|(_, duration)| duration)
            .sum()
    }

    fn reset_scc_evidence(&mut self) {
        // Losing a provisional pair cannot erase a fault already over threshold.
        if self.scc_pair_active && self.pending_scc_duration() >= SCC_CONFIRM_S - 1e-9 {
            self.scc_fault = true;
        }
        self.scc_pair_active = false;
        self.scc_recovery_since = None;
        self.scc_good_since = None;
        self.scc_samples.clear();
    }

    pub fn update_scc(&mut self, fault: bool, time: f64, valid: bool) -> bool {
        self.update_scc_with_evidence(fault, time, valid, false, false, false, false)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn update_scc_with_evidence(
        &mut self,
        mut fault: bool,
        time: f64,
        valid: bool,
        no_lead_recovery: bool,
        no_lead_interruption: bool,
        confirmed: bool,
        fca_fault: bool,
    ) -> bool {
        if !valid || !time.is_finite() {
            self.reset_scc_evidence();
            return self.scc_fault;
        }
        let previous = self.scc_last_time;
        if previous.is_some_and(|last| time <= last) {
            return self.scc_fault;
        }
        // The camera monitor has already qualified persistent faults. A raw
        // FCA indication can hold a confirmed fault, never start one by itself.
        if confirmed || (self.scc_fault && fca_fault) {
            self.scc_fault = true;
            fault = true;
        }
        self.scc_last_time = Some(time);
        let mut dt = previous.map_or(0.0, |last| time - last);
        if dt > CAN_SAMPLE_GAP_S {
            self.reset_scc_evidence();
            dt = 0.0;
        }
        while self
            .scc_samples
            .front()
            .is_some_and(|sample| time - sample.0 > SCC_WINDOW_S)
        {
            self.scc_samples.pop_front();
        }
        let pending = self
            .scc_samples
            .back()
            .is_some_and(|(t, _)| self.scc_recovered_until.is_none_or(|end| *t > end));
        let fresh = dt > 0. && dt <= SCC_SAMPLE_GAP_S;
        if fault {
            // A second fault before recovery is not an isolated interruption.
            let continuous = self.scc_pair_active && self.scc_good_since.is_none();
            self.scc_pair_active = no_lead_interruption && fresh && (!pending || continuous);
            self.scc_samples.push_back((time, dt.min(SCC_SAMPLE_GAP_S)));
            self.scc_good_since = None;
        } else {
            self.scc_pair_active &= no_lead_recovery && fresh;
            self.scc_good_since.get_or_insert(time);
        }
        if fault || !no_lead_recovery || self.scc_fault || !pending {
            self.scc_recovery_since = None;
        } else if !fresh || self.scc_recovery_since.is_none() {
            self.scc_recovery_since = Some(time);
        } else if self
            .scc_recovery_since
            .is_some_and(|start| time - start >= SCC_TRANSIENT_RECOVERY_S)
        {
            // Separate recovered bursts, retaining them in the hard rolling limit.
            self.scc_recovered_until = Some(time);
            self.scc_pair_active = false;
        }
        let total: f64 = self.scc_samples.iter().map(|sample| sample.1).sum();
        if total >= SCC_MAX_FAULT_S - 1e-9
            || (!self.scc_pair_active && self.pending_scc_duration() >= SCC_CONFIRM_S - 1e-9)
        {
            self.scc_fault = true;
        } else if self.scc_fault
            && self
                .scc_good_since
                .is_some_and(|since| time - since >= RECOVERY_S)
        {
            self.scc_fault = false;
        }
        self.scc_fault
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn panda(count: u32, bad: bool) -> PandaSample {
        let bus = CanSample {
            error_passive: bad,
            bus_off: false,
            total_error_count: count,
            interrupt_rate_fault: bad,
            carried_traffic: true,
        };
        PandaSample {
            uptime: 100,
            buses: [bus, CanSample::default(), CanSample::default()],
        }
    }

    #[test]
    fn errors_on_a_controller_that_never_carried_traffic_are_not_a_fault() {
        let mut monitor = VehicleFaultMonitor::default();
        let mut count = 0;
        for step in 0..30 {
            count += 1000;
            let mut sample = panda(0, false);
            sample.buses[1] = CanSample {
                error_passive: true,
                bus_off: false,
                total_error_count: count,
                interrupt_rate_fault: true,
                carried_traffic: false,
            };
            assert!(!monitor.update_pandas(&[sample], f64::from(step) * 0.1, true));
        }
    }

    #[test]
    fn growing_can_errors_latch_after_confirmation_and_recover_when_healthy() {
        let mut monitor = VehicleFaultMonitor::default();
        let mut count = 0;
        let mut time = 0.0;
        assert!(!monitor.update_pandas(&[panda(count, true)], time, true));
        for _ in 0..4 {
            time += 0.1;
            count += 50;
            assert!(!monitor.update_pandas(&[panda(count, true)], time, true));
        }
        time += 0.1;
        count += 50;
        assert!(monitor.update_pandas(&[panda(count, true)], time, true));
        time += 0.1;
        assert!(monitor.update_pandas(&[panda(count, false)], time, true));
        time += RECOVERY_S + 0.1;
        // A sample gap restarts the recovery window instead of clearing the fault.
        assert!(monitor.update_pandas(&[panda(count, false)], time, true));
        for _ in 0..25 {
            time += 0.1;
            monitor.update_pandas(&[panda(count, false)], time, true);
        }
        assert!(!monitor.update_pandas(&[panda(count, false)], time + 0.1, true));
    }

    #[test]
    fn old_error_counter_without_growth_is_not_a_fault() {
        let mut monitor = VehicleFaultMonitor::default();
        for step in 0..30 {
            assert!(!monitor.update_pandas(&[panda(5000, true)], f64::from(step) * 0.1, true));
        }
    }

    #[test]
    fn scc_fault_needs_confirmed_duration_and_clears_after_recovery() {
        let mut monitor = VehicleFaultMonitor::default();
        let mut time = 0.0;
        assert!(!monitor.update_scc(true, time, true));
        time += 0.05;
        assert!(!monitor.update_scc(true, time, true));
        time += 0.05;
        assert!(monitor.update_scc(true, time, true));
        for _ in 0..50 {
            time += 0.05;
            monitor.update_scc(false, time, true);
        }
        assert!(!monitor.update_scc(false, time + 0.05, true));
    }

    #[test]
    fn only_continuous_verified_recovery_separates_short_bursts() {
        for case in ["verified", "unverified", "short", "lost", "missing"] {
            let mut m = VehicleFaultMonitor::default();
            let second = if case == "short" { 44 } else { 68 };
            for i in 0..second + 8 {
                if case == "missing" && (24..=34).contains(&i) {
                    continue;
                }
                let recovered = case != "unverified" && !(case == "lost" && i == 30);
                m.update_scc_with_evidence(
                    i < 6 || i >= second,
                    1. + f64::from(i) * 0.01,
                    true,
                    recovered,
                    false,
                    false,
                    false,
                );
            }
            assert_eq!(m.scc_fault, case != "verified", "{case}");
        }
    }

    #[test]
    fn loss_of_provisional_pair_restores_normal_confirmation() {
        for case in [
            "stale",
            "invalid",
            "gap",
            "recurrence",
            "lost_recovery",
            "nonfinite",
        ] {
            let mut m = VehicleFaultMonitor::default();
            for i in 0..=12 {
                assert!(!m.update_scc_with_evidence(
                    i > 0,
                    1. + f64::from(i) * 0.01,
                    true,
                    false,
                    true,
                    false,
                    false,
                ));
            }
            // Duplicate delivery is not another fault or a recovery.
            assert!(!m.update_scc(false, 1.12, true));
            let confirmed = match case {
                "recurrence" => {
                    assert!(!m.update_scc_with_evidence(
                        false, 1.13, true, true, false, false, false
                    ));
                    m.update_scc_with_evidence(true, 1.14, true, false, true, false, false)
                }
                "nonfinite" => m.update_scc(false, f64::NAN, true),
                "gap" => m.update_scc(false, 2., true),
                _ => m.update_scc(case == "stale", 1.13, case != "invalid"),
            };
            assert!(confirmed, "{case}");
        }
    }

    #[test]
    fn recovered_pairs_still_count_towards_one_second_limit() {
        for (start, end, expected) in [
            (61, 68, Some(68)),
            (13, 20, Some(20)),
            (61, 67, None),
            (125, 136, None),
        ] {
            let mut m = VehicleFaultMonitor::default();
            for i in 0..150 {
                let fault = (1..=12).contains(&i) || (start..=end).contains(&i);
                let latched = m.update_scc_with_evidence(
                    fault,
                    1. + f64::from(i) * 0.01,
                    true,
                    !fault,
                    fault,
                    false,
                    false,
                );
                assert_eq!(
                    latched,
                    expected.is_some_and(|at| i >= at),
                    "{start} {end} {i}"
                );
            }
        }
    }

    #[test]
    fn recovery_evidence_never_shortens_a_confirmed_fault() {
        let mut m = VehicleFaultMonitor::default();
        for i in 0..=10 {
            assert_eq!(
                m.update_scc_with_evidence(
                    true,
                    1. + f64::from(i) * 0.01,
                    true,
                    true,
                    false,
                    false,
                    false,
                ),
                i == 10
            );
        }
        for i in 0..200 {
            assert!(m.update_scc_with_evidence(
                false,
                1.11 + f64::from(i) * 0.01,
                true,
                true,
                false,
                false,
                false,
            ));
        }
        assert!(!m.update_scc_with_evidence(false, 3.12, true, true, false, false, false));
    }

    #[test]
    fn casper_fca_observation_does_not_start_or_release_a_confirmed_fault() {
        let mut m = VehicleFaultMonitor::default();
        assert!(!m.update_scc_with_evidence(false, 1.0, true, false, false, false, true));
        // Duplicate timestamp cannot confirm a fault.
        assert!(!m.update_scc_with_evidence(false, 1.0, true, false, false, true, false));
        assert!(!m.update_scc_with_evidence(false, 1.01, false, false, false, true, false));
        assert!(m.update_scc_with_evidence(false, 1.02, true, false, false, true, false));
        for i in 1..=250 {
            assert!(m.update_scc_with_evidence(
                false,
                1.02 + f64::from(i) * 0.01,
                true,
                false,
                false,
                false,
                i % 60 == 0,
            ));
        }
        assert!(m.update_scc(false, 3.6, false));
        for i in 0..200 {
            assert!(m.update_scc(false, 3.61 + f64::from(i) * 0.01, true));
        }
        assert!(!m.update_scc(false, 5.62, true));
    }

    #[test]
    fn explicit_controller_failure_keeps_normal_confirmation() {
        let mut m = VehicleFaultMonitor::default();
        assert!(!m.update_scc(false, 1.0, true));
        for i in 1..=10 {
            assert_eq!(
                m.update_scc(true, 1.0 + f64::from(i) * 0.01, true),
                i == 10
            );
        }
    }
}
