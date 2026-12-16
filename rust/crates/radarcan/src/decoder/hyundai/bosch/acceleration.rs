//! Causal physical-PID-owned lead acceleration; held scans never update filters.
use super::physical::Object;
use crate::{lead_filter::LeadFilter, Error};
use serde::{ser::SerializeMap, Serialize, Serializer};
use std::collections::{BTreeMap, BTreeSet};
fn floats<S: Serializer>(values: &BTreeMap<u32, f64>, serializer: S) -> Result<S::Ok, S::Error> {
    struct Number(f64);
    impl Serialize for Number {
        fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
            crate::scalar::serialize_float(&self.0, s)
        }
    }
    let mut map = serializer.serialize_map(Some(values.len()))?;
    for (&key, &value) in values {
        map.serialize_entry(&key, &Number(value))?;
    }
    map.end()
}
#[derive(Clone, Serialize)]
pub struct State {
    #[serde(serialize_with = "crate::scalar::serialize_float")]
    pub v_lead_filtered: f64,
    pub lead_filter: LeadFilter,
    pub last_scan_ns: i64,
    pub update_count: usize,
    #[serde(serialize_with = "crate::scalar::serialize_float")]
    pub a_lead: f64,
    /// carrot 3dd1b605: the last raw lead speed, to bridge one skipped scan.
    #[serde(skip)]
    pub last_v_lead: f64,
}

impl State {
    fn step(&mut self, v_lead: f64) -> Result<f64, Error> {
        self.v_lead_filtered = 0.5 * self.v_lead_filtered + 0.5 * v_lead;
        let stationary =
            self.v_lead_filtered.abs() < 0.3 && (v_lead - self.v_lead_filtered).abs() < 0.05;
        self.lead_filter.update(v_lead, stationary)
    }
}

/// carrot 3dd1b605: more than 1.5 sample periods means the provider skipped one 10 Hz scan.
const INTERP_GAP_NS: i64 = 150_000_000;
/// Same 300 ms stale upper bound as `BOSCH_STALE_NS` in `radar_bosch.py`.
const STALE_NS: i64 = 300_000_000;
#[derive(Serialize)]
pub struct Estimator {
    #[serde(skip)]
    empty: BTreeMap<u32, f64>,
    pub states: BTreeMap<u32, State>,
    #[serde(rename = "_a_lead_by_pid", serialize_with = "floats")]
    pub a_lead_by_pid: BTreeMap<u32, f64>,
    pub last_scan_ns: Option<i64>,
    pub reset_count: usize,
    pub last_reset_reason: String,
    pub last_publication_kind: String,
    pub expired_count: usize,
    pub last_expiry_reason: String,
    pub update_count: usize,
    pub peak_state_count: usize,
    pub allocation_count: usize,
    pub held_publication_count: usize,
    pub held_update_count: usize,
    pub invalid_input_count: usize,
    pub corrupt_state_count: usize,
    pub clock_reset_count: usize,
    pub gap_reset_count: usize,
}
impl Estimator {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn debug_snapshot(&self, now_ns: i64) -> serde_json::Value {
        serde_json::json!({
            "last_scan_ns":self.last_scan_ns,"reset_count":self.reset_count,
            "last_reset_reason":self.last_reset_reason,"last_publication_kind":self.last_publication_kind,
            "expired_count":self.expired_count,"last_expiry_reason":self.last_expiry_reason,
            "update_count":self.update_count,"state_count":self.states.len(),"peak_state_count":self.peak_state_count,
            "allocation_count":self.allocation_count,"held_publication_count":self.held_publication_count,
            "held_update_count":self.held_update_count,"invalid_input_count":self.invalid_input_count,
            "corrupt_state_count":self.corrupt_state_count,"clock_reset_count":self.clock_reset_count,
            "gap_reset_count":self.gap_reset_count,
            "states":self.states.iter().map(|(&pid,state)|serde_json::json!({
                "physical_pid":pid,"source_scan_timestamp_ns":state.last_scan_ns,
                "estimator_update_count":state.update_count,"estimated_aLead":state.a_lead,
                "state_age_ns":(i128::from(now_ns)-i128::from(state.last_scan_ns)).max(0) as u64,
            })).collect::<Vec<_>>(),
        })
    }
    pub fn reset(&mut self, reason: &str) {
        self.states.clear();
        self.a_lead_by_pid.clear();
        self.last_scan_ns = None;
        self.reset_count += 1;
        self.last_reset_reason = reason.into();
        self.last_publication_kind = "RESET".into();
    }
    pub fn update(
        &mut self,
        objects: &[Object],
        scan_ns: Option<i64>,
        v_ego: f64,
        live_pids: &BTreeSet<u32>,
    ) -> Result<&BTreeMap<u32, f64>, Error> {
        let Some(scan_ns) = scan_ns else {
            self.last_publication_kind = "NO_SCAN".into();
            return Ok(&self.empty);
        };
        if scan_ns < 0 {
            self.reset("INVALID_SCAN_TIMESTAMP");
            self.invalid_input_count += objects.len();
            return Ok(&self.a_lead_by_pid);
        }
        if Some(scan_ns) == self.last_scan_ns {
            self.last_publication_kind = "HELD".into();
            self.held_publication_count += 1;
            return Ok(&self.a_lead_by_pid);
        }
        let mut previous_scan = self.last_scan_ns;
        if let Some(last) = self.last_scan_ns {
            if scan_ns < last {
                self.clock_reset_count += 1;
                self.reset("CLOCK_RESET");
                previous_scan = None;
            } else if scan_ns - last >= STALE_NS {
                self.gap_reset_count += 1;
                self.reset("SCAN_GAP");
                previous_scan = None;
            }
        }
        let skipped_scan = previous_scan.is_some_and(|last| scan_ns - last > INTERP_GAP_NS);
        self.a_lead_by_pid.clear();
        for object in objects {
            let pid = object.physical_track_id;
            let needs_update = self
                .states
                .get(&pid)
                .is_none_or(|s| s.last_scan_ns != scan_ns);
            if needs_update {
                let v_lead = v_ego
                    + object
                        .published_surface
                        .as_ref()
                        .map_or(object.v_rel, |s| s.v_rel);
                if !v_lead.is_finite() {
                    self.states.remove(&pid);
                    self.a_lead_by_pid.insert(pid, f64::NAN);
                    self.invalid_input_count += 1;
                    continue;
                }
                if let Some(state) = self.states.get_mut(&pid) {
                    // Bridge one provider skip, not an object that was already absent.
                    let object_gap = scan_ns - state.last_scan_ns;
                    if skipped_scan && object_gap > INTERP_GAP_NS && object_gap < STALE_NS {
                        let previous = if state.last_v_lead.is_finite() {
                            state.last_v_lead
                        } else {
                            state.v_lead_filtered
                        };
                        if !state.step(0.5 * (previous + v_lead))?.is_finite() {
                            self.states.remove(&pid);
                            self.a_lead_by_pid.insert(pid, f64::NAN);
                            self.corrupt_state_count += 1;
                            continue;
                        }
                    }
                    let filtered = state.step(v_lead)?;
                    if !filtered.is_finite() {
                        self.states.remove(&pid);
                        self.a_lead_by_pid.insert(pid, f64::NAN);
                        self.corrupt_state_count += 1;
                        continue;
                    }
                    state.last_scan_ns = scan_ns;
                    state.last_v_lead = v_lead;
                    state.update_count += 1;
                    state.a_lead = if state.update_count >= 6 {
                        filtered
                    } else {
                        0.
                    };
                } else {
                    self.states.insert(
                        pid,
                        State {
                            v_lead_filtered: v_lead,
                            lead_filter: LeadFilter::new(v_lead, 0.1)?,
                            last_scan_ns: scan_ns,
                            update_count: 1,
                            a_lead: 0.,
                            last_v_lead: v_lead,
                        },
                    );
                    self.allocation_count += 1;
                }
                self.update_count += 1;
            }
            self.a_lead_by_pid.insert(pid, self.states[&pid].a_lead);
        }
        let expired: Vec<_> = self
            .states
            .keys()
            .copied()
            .filter(|pid| !live_pids.contains(pid) && !self.a_lead_by_pid.contains_key(pid))
            .collect();
        for pid in expired {
            self.states.remove(&pid);
            self.expired_count += 1;
            self.last_expiry_reason = "PID_DEATH".into();
        }
        if self.states.len() > 128 {
            let mut victims: Vec<_> = self
                .states
                .iter()
                .map(|(&pid, s)| (self.a_lead_by_pid.contains_key(&pid), s.last_scan_ns, pid))
                .collect();
            victims.sort_unstable();
            for &(_, _, pid) in &victims[..self.states.len() - 128] {
                self.states.remove(&pid);
                if let Some(value) = self.a_lead_by_pid.get_mut(&pid) {
                    *value = f64::NAN;
                }
                self.expired_count += 1;
                self.last_expiry_reason = "STATE_CAP".into();
            }
        }
        self.last_scan_ns = Some(scan_ns);
        self.last_publication_kind = "FRESH".into();
        self.peak_state_count = self.peak_state_count.max(self.states.len());
        Ok(&self.a_lead_by_pid)
    }
}

impl Default for Estimator {
    fn default() -> Self {
        Self {
            empty: BTreeMap::new(),
            states: BTreeMap::new(),
            a_lead_by_pid: BTreeMap::new(),
            last_scan_ns: None,
            reset_count: 0,
            last_reset_reason: "INITIAL".into(),
            last_publication_kind: "INITIAL".into(),
            expired_count: 0,
            last_expiry_reason: "NONE".into(),
            update_count: 0,
            peak_state_count: 0,
            allocation_count: 0,
            held_publication_count: 0,
            held_update_count: 0,
            invalid_input_count: 0,
            corrupt_state_count: 0,
            clock_reset_count: 0,
            gap_reset_count: 0,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn object(pid: u32, timestamp_ns: i64, v_rel: f64) -> Object {
        Object {
            physical_track_id: pid,
            timestamp_ns,
            members: Vec::new(),
            representative_raw_track_id: pid,
            d_rel: 25.,
            y_rel: 0.,
            v_rel,
            oem_selected: false,
            vision_supported: false,
            age_scans: 1,
            grouping_evidence: String::new(),
            published_surface: None,
        }
    }

    #[test]
    fn bridges_single_skipped_scan_within_stale_limit() -> Result<(), Error> {
        const STEP_NS: i64 = 100_000_000;
        let pid = 1_000_777;
        let t0 = 1_000_000_000;
        let v_ego = 20.;
        let live = BTreeSet::from([pid]);

        for accel in [2.0_f64, -3.0] {
            let mut full = Estimator::new();
            let mut skip = Estimator::new();
            let mut a_full_after = None;
            let mut a_skip_after = None;
            for idx in 0..16_i64 {
                let ns = t0 + idx * STEP_NS;
                let obj = object(pid, ns, accel * (idx as f64 * 0.1));
                let full_out = full.update(&[obj.clone()], Some(ns), v_ego, &live)?;
                let full_val = full_out[&pid];
                if idx != 10 {
                    let skip_out = skip.update(&[obj], Some(ns), v_ego, &live)?;
                    if idx == 11 {
                        a_full_after = Some(full_val);
                        a_skip_after = Some(skip_out[&pid]);
                    }
                }
            }
            let (Some(full_a), Some(skip_a)) = (a_full_after, a_skip_after) else {
                panic!("expected post-skip acceleration samples");
            };
            assert!(
                (skip_a - full_a).abs() < 1e-6,
                "accel={accel}: skip={skip_a} full={full_a}"
            );
            assert_eq!(skip.states[&pid].update_count, 15);
            assert_eq!(skip.gap_reset_count, 0);
        }
        Ok(())
    }

    #[test]
    fn absent_object_at_or_above_stale_bound_does_not_midpoint_interpolate() -> Result<(), Error> {
        const STEP_NS: i64 = 100_000_000;
        let t0 = 1_000_000_000;
        let v_ego = 20.;
        let pid_present = 1;
        let pid_absent_300 = 2;
        let pid_absent_400 = 3;
        let live = BTreeSet::from([pid_present, pid_absent_300, pid_absent_400]);

        let mut est = Estimator::new();
        for idx in 0..6_i64 {
            let ns = t0 + idx * STEP_NS;
            let objs = [
                object(pid_present, ns, 0.),
                object(pid_absent_300, ns, 0.),
                object(pid_absent_400, ns, 0.),
            ];
            est.update(&objs, Some(ns), v_ego, &live)?;
        }

        // t = 1.6s: pid_absent_400 drops out while remaining in live_pids.
        let t6 = t0 + 6 * STEP_NS;
        est.update(
            &[object(pid_present, t6, 0.), object(pid_absent_300, t6, 0.)],
            Some(t6),
            v_ego,
            &live,
        )?;
        // t = 1.7s: pid_absent_300 also drops out while remaining in live_pids.
        let t7 = t0 + 7 * STEP_NS;
        est.update(&[object(pid_present, t7, 0.)], Some(t7), v_ego, &live)?;
        // t = 1.8s: provider skips one 10 Hz scan.
        // t = 1.9s: all three reappear with +6 m/s step.
        let t9 = t0 + 9 * STEP_NS;
        let out = est.update(
            &[
                object(pid_present, t9, 6.),
                object(pid_absent_300, t9, 6.),
                object(pid_absent_400, t9, 6.),
            ],
            Some(t9),
            v_ego,
            &live,
        )?;
        let a_300 = out[&pid_absent_300];
        let a_400 = out[&pid_absent_400];

        // Baseline: single uninterpolated step from v_lead=20 to v_lead=26.
        let mut no_interp = Estimator::new();
        let solo_live = BTreeSet::from([pid_absent_300]);
        for idx in 0..7_i64 {
            let ns = t0 + idx * STEP_NS;
            no_interp.update(&[object(pid_absent_300, ns, 0.)], Some(ns), v_ego, &solo_live)?;
        }
        let expected_a = no_interp.update(
            &[object(pid_absent_300, t0 + 7 * STEP_NS, 6.)],
            Some(t0 + 7 * STEP_NS),
            v_ego,
            &solo_live,
        )?[&pid_absent_300];

        // Continuously present object (200 ms gap < 300 ms) interpolates midpoint: 20 -> 21.5 -> 23.75.
        assert!((est.states[&pid_present].v_lead_filtered - 23.75).abs() < 1e-12);
        // Objects absent for 300 ms (== STALE_NS) and 400 ms (> STALE_NS) must NOT interpolate: 20 -> 23.0.
        assert!((est.states[&pid_absent_300].v_lead_filtered - 23.0).abs() < 1e-12);
        assert!((est.states[&pid_absent_400].v_lead_filtered - 23.0).abs() < 1e-12);
        assert!((a_300 - expected_a).abs() < 1e-12);
        assert!((a_400 - expected_a).abs() < 1e-12);
        Ok(())
    }

    #[test]
    fn absent_object_without_provider_skip_does_not_midpoint_interpolate() -> Result<(), Error> {
        const STEP_NS: i64 = 100_000_000;
        let t0 = 1_000_000_000;
        let v_ego = 20.;
        let pid_present = 1;
        let pid_absent = 2;
        let live = BTreeSet::from([pid_present, pid_absent]);

        let mut est = Estimator::new();
        for idx in 0..6_i64 {
            let ns = t0 + idx * STEP_NS;
            est.update(
                &[object(pid_present, ns, 0.), object(pid_absent, ns, 0.)],
                Some(ns),
                v_ego,
                &live,
            )?;
        }
        // Normal 100 ms scan with pid_absent missing, then normal 100 ms scan with pid_absent back.
        let t6 = t0 + 6 * STEP_NS;
        est.update(&[object(pid_present, t6, 0.)], Some(t6), v_ego, &live)?;
        let t7 = t0 + 7 * STEP_NS;
        est.update(
            &[object(pid_present, t7, 0.), object(pid_absent, t7, 6.)],
            Some(t7),
            v_ego,
            &live,
        )?;

        assert!((est.states[&pid_absent].v_lead_filtered - 23.0).abs() < 1e-12);
        Ok(())
    }
}
