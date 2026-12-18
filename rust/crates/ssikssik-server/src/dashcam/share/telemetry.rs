//! Offline, allowlisted overlay for share_bundle.py v1. Never serialize a
//! Cap'n Proto message directly: it may contain locations, VINs or device IDs.
mod decel;
mod geometry;
mod state;
#[cfg(test)]
mod tests;

use super::Job;
use openpilot_cereal::log_capnp::event;
use serde_json::{json, Value};
use state::State;
use std::collections::BTreeMap;

const FPS: u32 = 20;
const MAX_MARKS: usize = 200;
const BAD_LOG: &str = "이 구간의 주행 기록을 읽지 못했어요.";
const ENABLED: u16 = 1;
const LAT: u16 = 1 << 1;
const LONG: u16 = 1 << 2;
const STEER: u16 = 1 << 3;
const GAS: u16 = 1 << 4;
const BRAKE: u16 = 1 << 5;

fn finite(value: f32) -> f64 {
    if value.is_finite() {
        f64::from(value)
    } else {
        0.
    }
}

// Decimal rounding (including halfway cases) matches Python's round(x, n).
pub(super) fn round(value: f64, digits: usize) -> f64 {
    let result = format!("{value:.digits$}")
        .parse::<f64>()
        .unwrap_or_default();
    if result == 0. {
        0.
    } else {
        result
    }
}

#[derive(Default)]
pub(super) struct Builder {
    state: State,
    first_mono: Option<u64>,
    series: BTreeMap<&'static str, Vec<Value>>,
    models: Vec<Value>,
    events: Vec<Value>,
    alerts: Vec<Value>,
    prev_flags: u16,
    prev_text: String,
}

impl Builder {
    // eofs are the selected frames, already checked for strict order by bundle.
    // Frame numbers in the overlay are relative to the clip, including across segments.
    pub(super) fn add(
        &mut self,
        events: &[event::Reader<'_>],
        _first: usize,
        eofs: &[u64],
        job: &Job,
    ) -> Result<(), &'static str> {
        if self.first_mono.is_none() {
            self.state.prelude(events, job)?;
        }
        let mut pending = eofs.iter().copied().peekable();
        for (i, ev) in events.iter().enumerate() {
            if i % 2000 == 0 {
                job.check()?;
            }
            // An event timestamped exactly at EOF belongs to the next frame.
            while let Some(mono) = pending.next_if(|mono| *mono <= ev.get_log_mono_time()) {
                self.snapshot(mono);
            }
            self.state.apply(*ev).map_err(|_| BAD_LOG)?;
        }
        for mono in pending {
            self.snapshot(mono);
        }
        Ok(())
    }

    fn snapshot(&mut self, mono: u64) {
        self.first_mono.get_or_insert(mono);
        let i = self.models.len();
        let t = i as f64 / f64::from(FPS);
        let state = &mut self.state;
        let car = &state.car;
        let ctl = &state.controls;
        let flags = car.flags | state.drive_flags | state.control_flags | state.lead.flags;
        let (decel, target) = state.decel.reason(flags, car.speed, car.set, car.cruise);
        let mut angle = |curv| {
            state
                .vehicle
                .as_mut()?
                .angle(&state.params, curv, car.speed)
        };
        let plan_angle = ctl.plan.and_then(&mut angle);
        let model_angle = state.model.curve.and_then(angle);
        let mut put = |key, value| self.series.entry(key).or_default().push(value);
        put("t", json!(t));
        for (key, value, digits) in [
            ("v", Some(car.speed), 2),
            ("a", Some(car.accel), 2),
            ("angle", Some(car.angle), 1),
            ("rate", Some(car.rate), 1),
            ("angleModel", model_angle, 1),
            ("anglePlan", plan_angle, 1),
            ("curv", Some(ctl.curve), 6),
            ("curvPlan", Some(ctl.plan.unwrap_or_default()), 6),
            ("curvModel", Some(state.model.curve.unwrap_or_default()), 6),
            ("torqueDriver", Some(car.torque), 2),
            ("torqueCmd", Some(state.torque), 3),
            ("latAccDes", ctl.desired, 2),
            ("latAccAct", ctl.actual, 2),
            ("accelCmd", Some(state.accel), 2),
            ("vSet", Some(car.set), 2),
            ("leadD", state.lead.distance, 1),
            ("leadY", state.lead.y, 2),
            ("leadV", state.lead.speed, 2),
        ] {
            put(key, Value::from(value.map(|v| round(v, digits))));
        }
        put("flags", json!(flags));
        put("decel", json!(decel));
        put("decelKph", json!(target));
        self.models.push(state.model.packed.clone());
        self.marks(i, t, flags);
    }

    fn marks(&mut self, i: usize, t: f64, flags: u16) {
        if i != 0 {
            let on = flags & !self.prev_flags;
            for (kind, emit) in [
                ("engage", on & ENABLED != 0),
                ("disengage", self.prev_flags & !flags & ENABLED != 0),
                ("steerOverride", on & STEER != 0 && flags & LAT != 0),
                ("brake", on & BRAKE != 0),
            ] {
                if emit && self.events.len() < MAX_MARKS {
                    self.events.push(json!({"t":t, "kind":kind}));
                }
            }
        }
        self.prev_flags = flags;
        let alert = &self.state.alert;
        if !alert.text.is_empty() {
            if self.prev_text != alert.text && self.events.len() < MAX_MARKS {
                self.events
                    .push(json!({"t":t, "kind":"alert", "text":alert.text,
                                        "text2":alert.detail, "status":alert.status}));
            }
            if let Some(last) = self.alerts.last_mut().filter(|last| {
                last["to"] == i - 1 && last["text"] == alert.text && last["text2"] == alert.detail
            }) {
                last["to"] = json!(i);
            } else if self.alerts.len() < MAX_MARKS {
                self.alerts.push(json!({"from":i, "to":i, "text":alert.text,
                                        "text2":alert.detail, "status":alert.status}));
            }
        }
        self.prev_text.clone_from(&alert.text);
    }

    pub(super) fn finish(self, segments: Vec<Value>, route: &str) -> Value {
        let meta = self.state.metadata(self.first_mono, segments, route);
        let mut out = json!({"v":1, "fps":FPS, "frames":self.models.len(), "meta":meta,
                             "model":{"units":{"x":0.1, "yz":0.01}}});
        out["series"] = Value::Object(
            self.series
                .into_iter()
                .map(|(key, values)| (key.to_owned(), Value::Array(values)))
                .collect(),
        );
        out["model"]["frames"] = Value::Array(self.models);
        out["events"] = Value::Array(self.events);
        out["alerts"] = Value::Array(self.alerts);
        out
    }
}
