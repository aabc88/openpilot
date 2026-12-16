use super::{Failure, Service, Value};
use crate::json_fields::set;
use openpilot_bluetooth::{Address, Config};
use std::{io::ErrorKind, path::Path};

const OBD_PARAM: &str = "ObdBleAddress";

fn read(path: &Path) -> Value {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|text| Value::parse(&text).ok())
        .unwrap_or_else(|| Value::Object(Vec::new()))
}

impl Service {
    pub(super) fn runtime(&self) -> Result<Value, Failure> {
        let mut state = read(&self.runtime.join("status.json"));
        if !matches!(state, Value::Object(_)) {
            state = Value::Object(Vec::new());
        }
        let age = match state.get("time") {
            stamp @ (Value::Integer(_) | Value::Float(_)) => {
                stamp.float().ok().map(|time| self.now() - time)
            }
            _ => None,
        };
        let alive =
            age.is_some_and(|age| (0. ..2.).contains(&age)) && !state.get("stopped").truth();
        let stationary = alive && state.get("stationary").truth();
        set(&mut state, "alive", Value::Bool(alive))?;
        set(&mut state, "stationary", Value::Bool(stationary))?;
        Ok(state)
    }

    pub(crate) fn stationary(&self) -> bool {
        self.runtime()
            .is_ok_and(|state| state.get("stationary").truth())
    }

    pub(super) fn settings(&self) -> Config {
        std::fs::read_to_string(&self.config)
            .ok()
            .and_then(|text| Config::parse(&text).ok())
            .unwrap_or_default()
    }

    pub(super) fn obd_address(&self) -> Option<Address> {
        let bytes = self.params.as_ref()?.get(OBD_PARAM).ok()??;
        Address::parse(std::str::from_utf8(&bytes).ok()?.trim()).ok()
    }

    pub(super) fn set_obd(&self, mac: Option<&Address>) -> Result<(), Failure> {
        let params = self.params.as_ref().ok_or_else(|| {
            Failure::Http(
                hyper::StatusCode::SERVICE_UNAVAILABLE,
                "OBD settings unavailable".into(),
            )
        })?;
        if let Some(mac) = mac {
            params.put(OBD_PARAM, mac.as_str().as_bytes())?;
        } else {
            match params.remove(OBD_PARAM) {
                Err(openpilot_params::Error::Io(e)) if e.kind() == ErrorKind::NotFound => {}
                result => result?,
            }
        }
        Ok(())
    }

    pub(super) fn forget_device(&self, mac: &Address) -> Result<(), Failure> {
        let mut settings = self.settings();
        settings.devices.shift_remove(mac);
        openpilot_bluetooth::atomic_json(&self.config, &settings)?;
        if self.obd_address().as_ref() == Some(mac) {
            self.set_obd(None)?;
        }
        Ok(())
    }

    pub(super) fn remove_enrollment(&self) -> Result<(), Failure> {
        match std::fs::remove_file(self.config.with_file_name("b1-monitor.json")) {
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
            result => Ok(result?),
        }
    }

    pub(super) fn cancel_pending(&self, address: &Address) -> Result<(), Failure> {
        let path = self.runtime.join("cancelled.json");
        let mut cancelled = read(&path);
        if !matches!(cancelled, Value::Object(_)) {
            cancelled = Value::Object(Vec::new());
        }
        set(&mut cancelled, address.as_str(), Value::Float(self.now()))?;
        atomic(&path, &cancelled)
    }
}

pub(super) fn atomic(path: &Path, value: &Value) -> Result<(), Failure> {
    Ok(openpilot_bluetooth::atomic_value(
        path,
        &openpilot_logmessaged::JsonValue::parse(&value.encode()?)?,
    )?)
}
