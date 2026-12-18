//! Raw rlog scan statistics matching `features/dashcam/replay_stats.py`.
use capnp::dynamic_value;
use openpilot_ssikssik_state::value as cval;
use openpilot_messaging::services;
use serde_json::{json, Map, Value as JsonValue};
use std::collections::BTreeMap;

fn round_dp(value: f64, places: i32) -> f64 {
    let factor = 10_f64.powi(places);
    (value * factor).round() / factor
}

#[derive(Default)]
pub struct ServiceAccumulator {
    pub count: u64,
    pub valid_count: u64,
    pub invalid_count: u64,
    pub missing_time_count: u64,
    pub first_mono_ns: u64,
    pub last_mono_ns: u64,
    pub max_gap_ns: u64,
    pub large_gap_count: u64,
}

impl ServiceAccumulator {
    pub fn observe(&mut self, mono_ns: u64, valid: bool, nominal_hz: f64) {
        self.count += 1;
        if valid {
            self.valid_count += 1;
        } else {
            self.invalid_count += 1;
        }
        if mono_ns == 0 {
            self.missing_time_count += 1;
            return;
        }
        if self.first_mono_ns == 0 {
            self.first_mono_ns = mono_ns;
        }
        if self.last_mono_ns > 0 {
            let gap_ns = mono_ns.saturating_sub(self.last_mono_ns);
            if gap_ns > self.max_gap_ns {
                self.max_gap_ns = gap_ns;
            }
            if nominal_hz > 0.0 {
                let threshold = 1_000_000_000_u64.max((3_000_000_000.0 / nominal_hz) as u64);
                if gap_ns > threshold {
                    self.large_gap_count += 1;
                }
            }
        }
        if mono_ns > self.last_mono_ns {
            self.last_mono_ns = mono_ns;
        }
    }

    pub fn as_json(&self, service: &str, raw_duration_ns: u64) -> JsonValue {
        let config = services::lookup(service);
        let nominal_hz = config.map(|c| c.frequency).unwrap_or(0.0);
        let span_ns = self.last_mono_ns.saturating_sub(self.first_mono_ns);
        let observed_hz = if self.count > 1 && span_ns > 0 {
            (self.count - 1) as f64 * 1_000_000_000.0 / span_ns as f64
        } else {
            0.0
        };
        let expected_count = if nominal_hz > 0.0 && raw_duration_ns > 0 {
            nominal_hz * raw_duration_ns as f64 / 1_000_000_000.0
        } else {
            0.0
        };
        let coverage_pct = if expected_count > 0.0 {
            let pct = (self.count as f64 * 100.0 / expected_count).min(100.0);
            pct.is_finite().then(|| round_dp(pct, 3))
        } else {
            None
        };
        let invalid_pct = if self.count > 0 {
            round_dp(self.invalid_count as f64 * 100.0 / self.count as f64, 4)
        } else {
            0.0
        };
        json!({
            "count": self.count,
            "validCount": self.valid_count,
            "invalidCount": self.invalid_count,
            "invalidPct": invalid_pct,
            "missingTimeCount": self.missing_time_count,
            "firstMonoTimeNanos": if self.first_mono_ns > 0 { self.first_mono_ns.to_string() } else { String::new() },
            "lastMonoTimeNanos": if self.last_mono_ns > 0 { self.last_mono_ns.to_string() } else { String::new() },
            "observedHz": round_dp(observed_hz, 4),
            "nominalHz": nominal_hz,
            "coveragePct": coverage_pct,
            "maxGapMs": round_dp(self.max_gap_ns as f64 / 1_000_000.0, 3),
            "largeGapCount": self.large_gap_count,
            "shouldLog": config.map(|c| c.should_log),
            "qlogDecimation": config.and_then(|c| c.decimation),
        })
    }
}

pub struct ReplayScanStats {
    pub services: BTreeMap<String, ServiceAccumulator>,
    pub total_count: u64,
    pub valid_count: u64,
    pub invalid_count: u64,
    pub first_event_mono_ns: u64,
    pub last_event_mono_ns: u64,
    pub sentinel_start_ns: u64,
    pub sentinel_end_ns: u64,
    pub parse_status: String,
    pub parse_error: String,
    pub schema: Map<String, JsonValue>,
}

impl Default for ReplayScanStats {
    fn default() -> Self {
        Self {
            services: BTreeMap::new(),
            total_count: 0,
            valid_count: 0,
            invalid_count: 0,
            first_event_mono_ns: 0,
            last_event_mono_ns: 0,
            sentinel_start_ns: 0,
            sentinel_end_ns: 0,
            parse_status: "complete".into(),
            parse_error: String::new(),
            schema: Map::new(),
        }
    }
}

impl ReplayScanStats {
    pub fn observe(
        &mut self,
        service: &str,
        mono_ns: u64,
        valid: bool,
        payload: dynamic_value::Reader<'_>,
    ) {
        let nominal_hz = services::lookup(service).map(|c| c.frequency).unwrap_or(0.0);
        self.total_count += 1;
        if valid {
            self.valid_count += 1;
        } else {
            self.invalid_count += 1;
        }
        self.services
            .entry(service.to_owned())
            .or_default()
            .observe(mono_ns, valid, nominal_hz);

        if service != "initData" && mono_ns > 0 {
            if self.first_event_mono_ns == 0 || mono_ns < self.first_event_mono_ns {
                self.first_event_mono_ns = mono_ns;
            }
            if mono_ns > self.last_event_mono_ns {
                self.last_event_mono_ns = mono_ns;
            }
        }

        if service == "initData" && self.schema.is_empty() {
            let mut schema = Map::new();
            schema.insert("gitCommit".into(), json!(cval::text(cval::field(payload, "gitCommit"))));
            schema.insert("gitBranch".into(), json!(cval::text(cval::field(payload, "gitBranch"))));
            schema.insert(
                "gitSrcCommit".into(),
                json!(cval::text(cval::field(payload, "gitSrcCommit"))),
            );
            schema.insert("version".into(), json!(cval::text(cval::field(payload, "version"))));
            schema.insert(
                "deviceType".into(),
                json!(cval::text(cval::field(payload, "deviceType"))),
            );
            schema.insert("dirty".into(), json!(cval::truth(cval::field(payload, "dirty"))));
            schema.insert(
                "passive".into(),
                json!(cval::truth(cval::field(payload, "passive"))),
            );
            self.schema = schema;
        } else if service == "sentinel" {
            let kind = cval::text(cval::field(payload, "type"));
            if matches!(kind.as_str(), "startOfRoute" | "startOfSegment") {
                self.sentinel_start_ns = mono_ns;
            } else if matches!(kind.as_str(), "endOfRoute" | "endOfSegment") {
                self.sentinel_end_ns = mono_ns;
            }
        }
    }

    pub fn mark_partial(&mut self, error: &str) {
        self.parse_status = "partial".into();
        let cleaned = error.replace(['\r', '\n'], " ");
        self.parse_error = cleaned.chars().take(320).collect();
    }

    pub fn insert_metadata(&self, map: &mut Map<String, JsonValue>) {
        let (start_ns, end_ns, duration_basis) =
            if self.sentinel_start_ns > 0 && self.sentinel_end_ns > self.sentinel_start_ns {
                (self.sentinel_start_ns, self.sentinel_end_ns, "sentinel")
            } else {
                (
                    self.first_event_mono_ns,
                    self.last_event_mono_ns,
                    "event-span",
                )
            };
        let duration_ns = end_ns.saturating_sub(start_ns);
        let invalid_pct = if self.total_count > 0 {
            round_dp(
                self.invalid_count as f64 * 100.0 / self.total_count as f64,
                4,
            )
        } else {
            0.0
        };
        let mut service_stats = Map::new();
        for (service, acc) in &self.services {
            service_stats.insert(service.clone(), acc.as_json(service, duration_ns));
        }

        map.insert("rawEventCount".into(), json!(self.total_count));
        map.insert("rawValidEventCount".into(), json!(self.valid_count));
        map.insert("rawInvalidEventCount".into(), json!(self.invalid_count));
        map.insert("rawInvalidPct".into(), json!(invalid_pct));
        map.insert(
            "rawDurationMs".into(),
            json!((duration_ns as f64 / 1_000_000.0).round() as u64),
        );
        map.insert("rawDurationBasis".into(), json!(duration_basis));
        map.insert(
            "rawFirstMonoTimeNanos".into(),
            json!(if start_ns > 0 {
                start_ns.to_string()
            } else {
                String::new()
            }),
        );
        map.insert(
            "rawLastMonoTimeNanos".into(),
            json!(if end_ns > 0 {
                end_ns.to_string()
            } else {
                String::new()
            }),
        );
        map.insert("rawParseStatus".into(), json!(self.parse_status));
        map.insert("rawParseError".into(), json!(self.parse_error));
        map.insert(
            "recordedSchema".into(),
            JsonValue::Object(self.schema.clone()),
        );
        map.insert("rawServiceStats".into(), JsonValue::Object(service_stats));
    }
}
