//! Jetlink Wi-Fi sharing state and actions (`openpilot/jetlink_wifi.py`).
use super::adapter::{USB_KEY, WIFI_KEY, WIFI_STATUS};
use crate::{
    params::{store::Store, Read},
    Error,
};
use serde_json::{json, Map, Value};

pub const LABELS: &[(&str, &str)] = &[
    ("search", "finding Jetson"),
    ("confirm", "confirm Jetson"),
    ("paired", "paired"),
    ("sent", "sent"),
    ("missing", "connect Wi-Fi"),
    ("unsupported", "WPA2/3 only"),
    ("different", "different Jetson"),
    ("upgrade", "update server"),
    ("failed", "retry"),
    ("busy", "Jetson busy"),
];

pub fn label_for(state: &str) -> Option<&'static str> {
    LABELS
        .iter()
        .find_map(|(key, label)| (*key == state).then_some(*label))
}

pub fn is_valid_peer(peer: &str) -> bool {
    peer.len() == 64
        && peer
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WifiConfig {
    raw: Option<Map<String, Value>>,
}

impl WifiConfig {
    pub fn is_empty(&self) -> bool {
        self.raw.is_none()
    }

    pub fn pair(&self) -> bool {
        self.raw
            .as_ref()
            .and_then(|map| map.get("pair"))
            .is_some_and(|value| value == &Value::Bool(true))
    }

    pub fn peer(&self) -> Option<&str> {
        self.raw
            .as_ref()
            .and_then(|map| map.get("peer"))
            .and_then(Value::as_str)
            .filter(|peer| is_valid_peer(peer))
    }

    pub fn retry_truthy(&self) -> bool {
        match self.raw.as_ref().and_then(|map| map.get("retry")) {
            None | Some(Value::Null) => false,
            Some(Value::Bool(flag)) => *flag,
            Some(Value::Number(num)) => num.as_f64().is_some_and(|n| n != 0.0),
            Some(Value::String(text)) => !text.is_empty(),
            Some(Value::Array(items)) => !items.is_empty(),
            Some(Value::Object(map)) => !map.is_empty(),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WifiStatus {
    raw: Option<Map<String, Value>>,
}

impl WifiStatus {
    pub fn is_empty(&self) -> bool {
        self.raw.is_none()
    }

    pub fn state(&self) -> Option<&str> {
        self.raw
            .as_ref()
            .and_then(|map| map.get("state"))
            .and_then(Value::as_str)
    }

    pub fn peer(&self) -> Option<&str> {
        self.raw
            .as_ref()
            .and_then(|map| map.get("peer"))
            .and_then(Value::as_str)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Choice<'a> {
    /// Request a public fingerprint (`peer=None` in Python).
    Find,
    /// Disable Wi-Fi sharing (`peer=""` in Python).
    Disable,
    /// Trust the confirmed 64-char hex peer fingerprint (`peer="<64hex>"` in Python).
    Trust(&'a str),
}

fn read_json_object(params: &impl Read, key: &str) -> Result<Option<Map<String, Value>>, Error> {
    let Some(bytes) = params.bytes(key)? else {
        return Ok(None);
    };
    let Ok(Value::Object(map)) = serde_json::from_slice::<Value>(&bytes) else {
        return Ok(None);
    };
    Ok(Some(map))
}

pub fn permitted(params: &impl Read, in_park: bool) -> Result<bool, Error> {
    Ok(params.boolean(USB_KEY)? && (params.boolean("IsOffroad")? || in_park))
}

/// Reads and validates `(config, status)` from `WIFI_KEY` and `WIFI_STATUS` (`jetlink_wifi.py:state`).
pub fn state(params: &impl Read) -> Result<(WifiConfig, WifiStatus), Error> {
    let config = match read_json_object(params, WIFI_KEY)? {
        Some(map)
            if map.get("pair") == Some(&Value::Bool(true))
                || map
                    .get("peer")
                    .and_then(Value::as_str)
                    .is_some_and(is_valid_peer) =>
        {
            WifiConfig { raw: Some(map) }
        }
        _ => WifiConfig::default(),
    };
    let status = match read_json_object(params, WIFI_STATUS)? {
        Some(map) if map.get("state").and_then(Value::as_str).is_some() => {
            WifiStatus { raw: Some(map) }
        }
        _ => WifiStatus::default(),
    };
    Ok((config, status))
}

/// Returns the valid 64-char peer awaiting confirmation (`jetlink.py:57-59`).
pub fn confirm_peer<'a>(config: &WifiConfig, status: &'a WifiStatus) -> Option<&'a str> {
    if !config.pair() || status.state() != Some("confirm") {
        return None;
    }
    status.peer().filter(|peer| is_valid_peer(peer))
}

/// Summary label displayed on the `Jetson Wi-Fi` button (`jetlink.py:118-120`).
pub fn status_label(config: &WifiConfig, status: &WifiStatus) -> &'static str {
    if config.is_empty() {
        return "off";
    }
    let default = if config.peer().is_some() {
        "paired"
    } else {
        "finding Jetson"
    };
    status.state().and_then(label_for).unwrap_or(default)
}

/// Applies a Wi-Fi sharing transition (`jetlink_wifi.py:select`).
pub fn select_with(
    params: &Store,
    choice: Choice<'_>,
    in_park: bool,
    mut on_park_request: impl FnMut(),
) -> Result<bool, Error> {
    if !permitted(params, in_park)? {
        return Ok(false);
    }
    match choice {
        Choice::Disable => {
            params.remove(WIFI_KEY)?;
            params.remove(WIFI_STATUS)?;
            Ok(true)
        }
        Choice::Trust(peer) => {
            let (config, status) = state(params)?;
            if !config.pair() {
                return Ok(false);
            }
            if !is_valid_peer(peer)
                || status.state() != Some("confirm")
                || status.peer() != Some(peer)
            {
                return Ok(false);
            }
            let status_bytes = serde_json::to_vec(&json!({ "state": "paired" }))
                .map_err(|error| Error::Io(std::io::Error::other(error)))?;
            let config_bytes = serde_json::to_vec(&json!({ "peer": peer }))
                .map_err(|error| Error::Io(std::io::Error::other(error)))?;
            params.put(WIFI_STATUS, &status_bytes)?;
            params.put(WIFI_KEY, &config_bytes)?;
            on_park_request();
            Ok(true)
        }
        Choice::Find => {
            let status_bytes = serde_json::to_vec(&json!({ "state": "search" }))
                .map_err(|error| Error::Io(std::io::Error::other(error)))?;
            let config_bytes = serde_json::to_vec(&json!({ "pair": true }))
                .map_err(|error| Error::Io(std::io::Error::other(error)))?;
            params.put(WIFI_STATUS, &status_bytes)?;
            params.put(WIFI_KEY, &config_bytes)?;
            on_park_request();
            Ok(true)
        }
    }
}

pub fn select(params: &Store, choice: Choice<'_>) -> Result<bool, Error> {
    let in_park = super::park::in_park();
    select_with(params, choice, in_park, || {
        super::park::request();
    })
}

/// Wakes the parked worker for the same trusted Jetson (`jetlink_wifi.py:retry`).
pub fn retry_with(
    params: &Store,
    config: &WifiConfig,
    in_park: bool,
    mut on_park_request: impl FnMut(),
) -> Result<bool, Error> {
    if !permitted(params, in_park)? {
        return Ok(false);
    }
    let Some(peer) = config.peer() else {
        return Ok(false);
    };
    let current = read_json_object(params, WIFI_KEY)?;
    if config.raw.is_none() || current != config.raw {
        return Ok(false);
    }
    let status_bytes = serde_json::to_vec(&json!({ "state": "search" }))
        .map_err(|error| Error::Io(std::io::Error::other(error)))?;
    let config_bytes = serde_json::to_vec(&json!({
        "peer": peer,
        "retry": !config.retry_truthy(),
    }))
    .map_err(|error| Error::Io(std::io::Error::other(error)))?;
    params.put(WIFI_STATUS, &status_bytes)?;
    params.put(WIFI_KEY, &config_bytes)?;
    on_park_request();
    Ok(true)
}

pub fn retry(params: &Store, config: &WifiConfig) -> Result<bool, Error> {
    let in_park = super::park::in_park();
    retry_with(params, config, in_park, || {
        super::park::request();
    })
}
