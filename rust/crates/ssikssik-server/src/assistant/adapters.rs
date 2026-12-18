//! Runtime adapters wiring `Application` into the voice-assistant services.
use super::{
    permissions::{invalid, Fault},
    services::{monotonic, Device, Jobs},
};
use crate::{
    http::Application, live::CarStateSample, param_changes::Change, Value as CarrotValue,
};
use serde_json::{json, Map, Value};
use std::io::ErrorKind;

fn parse_device_int(bytes: &[u8]) -> Result<i64, Fault> {
    let text = std::str::from_utf8(bytes)
        .map_err(|_| invalid("Invalid current device value"))?
        .trim();
    if text.is_empty() {
        return Err(invalid("Invalid current device value"));
    }
    if let Ok(integer) = text.parse::<i64>() {
        return Ok(integer);
    }
    let value = text
        .parse::<f64>()
        .map_err(|_| invalid("Invalid current device value"))?;
    if !value.is_finite()
        || value.fract() != 0.0
        || !(-9_007_199_254_740_992.0..=9_007_199_254_740_992.0).contains(&value)
    {
        return Err(invalid("Invalid current device value"));
    }
    Ok(value as i64)
}

/// Settings device adapter backed by `Application`'s catalog, native Params, and history.
pub struct AppDevice<'a> {
    app: &'a Application,
}

impl<'a> AppDevice<'a> {
    pub fn new(app: &'a Application) -> Self {
        Self { app }
    }
}

impl Device for AppDevice<'_> {
    fn catalog(&self) -> Result<Map<String, Value>, Fault> {
        let params = self
            .app
            .params
            .lock()
            .map_err(|_| invalid("Params lock poisoned"))?;
        let catalog = self
            .app
            .catalog(&params)
            .map_err(|error| Fault::Invalid(error.to_string()))?;
        let encoded = catalog
            .by_name
            .encode()
            .map_err(|error| Fault::Invalid(error.to_string()))?;
        let parsed: Value = serde_json::from_str(&encoded)
            .map_err(|error| Fault::Invalid(error.to_string()))?;
        parsed
            .as_object()
            .cloned()
            .ok_or_else(|| invalid("Invalid settings catalog"))
    }

    fn read(&self, name: &str) -> Result<Option<i64>, Fault> {
        let params = self
            .app
            .params
            .lock()
            .map_err(|_| invalid("Params lock poisoned"))?;
        let Some(native) = params.native_params() else {
            return Err(invalid("Device Params unavailable"));
        };
        let raw = if openpilot_params::metadata(name).is_some() {
            native
                .get(name)
                .map_err(|error| Fault::Invalid(error.to_string()))?
        } else {
            if name.is_empty()
                || !name.is_ascii()
                || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
            {
                return Err(invalid("Invalid param name"));
            }
            match std::fs::read(native.directory().join(name)) {
                Ok(bytes) => Some(bytes),
                Err(error) if error.kind() == ErrorKind::NotFound => None,
                Err(error) => return Err(Fault::Invalid(error.to_string())),
            }
        };
        raw.as_deref().map(parse_device_int).transpose()
    }

    fn write(&self, name: &str, value: i64) -> Result<(), Fault> {
        let mut params = self
            .app
            .params
            .lock()
            .map_err(|_| invalid("Params lock poisoned"))?;
        if !params.has_params() {
            return Err(invalid("Device Params unavailable"));
        }
        let catalog = self
            .app
            .catalog(&params)
            .map_err(|error| Fault::Invalid(error.to_string()))?;
        let definition = catalog.by_name.get(name);
        if matches!(definition, CarrotValue::Null) {
            return Err(invalid("This setting is not available for voice access"));
        }
        params
            .put(name, &CarrotValue::integer(value), Some(definition))
            .map_err(|error| Fault::Invalid(error.to_string()))
    }

    fn record(&self, name: &str, before: i64, after: i64) {
        self.app.history.append(Change {
            name: &CarrotValue::text(name),
            previous: &CarrotValue::integer(before),
            next: &CarrotValue::integer(after),
            source: &CarrotValue::text("voice_assistant"),
            engaged: self.app.drive_engaged(),
        });
    }
}

/// Tools dispatcher and ScreenRecord adapter backed by `Application`.
pub struct AppJobs<'a> {
    app: &'a Application,
}

impl<'a> AppJobs<'a> {
    pub fn new(app: &'a Application) -> Self {
        Self { app }
    }
}

impl Jobs for AppJobs<'_> {
    fn running(&self) -> bool {
        self.app
            .tools
            .as_ref()
            .is_some_and(|service| service.jobs.has_running().unwrap_or(false))
    }

    fn start(&self, body: Value) -> Result<String, Fault> {
        let Some(tools) = &self.app.tools else {
            return Err(invalid("Tools service unavailable"));
        };
        let payload = CarrotValue::parse(&body.to_string())
            .map_err(|error| Fault::Invalid(error.to_string()))?;
        let reply = tools
            .start(payload)
            .map_err(|error| Fault::Invalid(error.to_string()))?;
        if reply.status != 200 || !reply.value.get("ok").truth() {
            let message = reply
                .value
                .get("error")
                .string()
                .unwrap_or_else(|_| "Failed to start tool job".into());
            return Err(Fault::Invalid(message));
        }
        reply
            .value
            .get("job_id")
            .string()
            .map_err(|error| Fault::Invalid(error.to_string()))
    }

    fn snapshot(&self, id: &str) -> Option<Value> {
        let job = self.app.tools.as_ref()?.jobs.get(id).ok()??;
        let encoded = job.encode().ok()?;
        let parsed: Value = serde_json::from_str(&encoded).ok()?;
        // The legacy deletion dispatcher reports success even with per-file errors.
        if let Some(log) = parsed.get("log").and_then(Value::as_str) {
            if log.contains("delete error:") || log.contains("error removing ") {
                return Some(json!({ "status": "failed" }));
            }
        }
        Some(parsed)
    }

    fn record(&self, enabled: bool) -> Result<(), Fault> {
        let params = self
            .app
            .params
            .lock()
            .map_err(|_| invalid("Params lock poisoned"))?;
        let Some(native) = params.native_params() else {
            return Err(invalid("Device Params unavailable"));
        };
        native
            .put_bool("ScreenRecord", enabled)
            .map_err(|error| Fault::Invalid(error.to_string()))?;
        let actual = native
            .get_bool("ScreenRecord")
            .map_err(|error| Fault::Invalid(error.to_string()))?;
        if actual != enabled {
            return Err(invalid("화면 녹화 설정 저장을 확인하지 못했습니다."));
        }
        Ok(())
    }
}

fn round_1(value: f64) -> f64 {
    let rounded = (value * 10.0).round_ties_even() / 10.0;
    if rounded == 0.0 {
        0.0
    } else {
        rounded
    }
}

/// Format a `carState` sample into the `/api/assistant/drive/speeds` payload.
pub fn format_speeds(sample: Option<&CarStateSample>, now_s: f64) -> Value {
    let unavailable = || json!({ "status": "unavailable", "reason": "no_fresh_data" });
    let Some(sample) = sample else {
        return unavailable();
    };
    let age = now_s - (sample.log_mono_time_ns as f64) / 1e9;
    if !sample.valid || !sample.alive || !age.is_finite() || !(0.0..=1.0).contains(&age) {
        return unavailable();
    }
    if !sample.can_valid {
        return unavailable();
    }
    let actual = sample.v_ego.is_finite().then(|| round_1(sample.v_ego * 3.6));
    let target = (sample.v_cruise > 0.0 && sample.v_cruise < 255.0)
        .then(|| round_1(sample.v_cruise));
    if actual.is_none() && target.is_none() {
        return unavailable();
    }
    json!({
        "status": "ok",
        "vehicle_speed_kph": actual,
        "set_speed_kph": target,
        "sample_age_ms": (age * 1000.0).ceil() as i64,
    })
}

pub async fn read_speeds(app: &Application) -> Value {
    let sample = match &app.live {
        Some(service) => service.car_state().await,
        None => None,
    };
    format_speeds(sample.as_ref(), monotonic())
}

pub fn stationary(app: &Application) -> bool {
    app.bluetooth_http.stationary()
}
