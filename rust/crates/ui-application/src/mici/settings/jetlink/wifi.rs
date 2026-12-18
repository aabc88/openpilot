//! Jetlink Wi-Fi sharing state and `jetlinkd-rs` Unix socket RPC actions.
use super::adapter::{USB_KEY, WIFI_KEY, WIFI_STATUS};
use crate::{
    params::{store::Store, Read},
    Error,
};
pub use openpilot_jetlink::wifi::{
    Action as RpcAction, Fault as RpcFault, Request as RpcRequest, Stage as RpcStage,
    View as RpcView,
};
use serde_json::{Map, Value};
use std::rc::Rc;

pub type Rpc = Rc<dyn Fn(RpcRequest, u64) -> Result<RpcView, RpcFault>>;

pub fn native_rpc() -> Rpc {
    Rc::new(openpilot_jetlink::wifi::request_issued)
}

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

pub fn stage_label(stage: RpcStage) -> &'static str {
    match stage {
        RpcStage::Off => "off",
        RpcStage::Search => "finding Jetson",
        RpcStage::Confirm => "confirm Jetson",
        RpcStage::Paired => "paired",
        RpcStage::Sent => "sent",
        RpcStage::Missing => "connect Wi-Fi",
        RpcStage::Unsupported => "WPA2/3 only",
        RpcStage::Different => "different Jetson",
        RpcStage::Upgrade => "update server",
        RpcStage::Failed => "retry",
        RpcStage::Busy => "Jetson busy",
        RpcStage::Disconnected => "disconnected",
    }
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

    /// Trusted peer persisted by `jetlinkd-rs` (`{"rust_peer": "<64hex>"}`).
    pub fn rust_peer(&self) -> Option<&str> {
        self.raw
            .as_ref()
            .and_then(|map| map.get("rust_peer"))
            .and_then(Value::as_str)
            .filter(|peer| is_valid_peer(peer))
    }

    /// Legacy Python trusted peer (`{"peer": "<64hex>"}`).
    pub fn legacy_peer(&self) -> Option<&str> {
        self.raw
            .as_ref()
            .and_then(|map| map.get("peer"))
            .and_then(Value::as_str)
            .filter(|peer| is_valid_peer(peer))
    }

    /// Trusted peer fingerprint, preferring `rust_peer` over legacy `peer`.
    pub fn peer(&self) -> Option<&str> {
        self.rust_peer().or_else(|| self.legacy_peer())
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

#[derive(Debug, PartialEq, Eq)]
pub enum WifiSource {
    /// Live state returned by `jetlinkd-rs` over the local Unix socket RPC.
    Live(RpcView),
    /// Offline fallback read from `SsikssikJetlinkWifi` / `SsikssikJetlinkWifiStatus`
    /// when `jetlinkd-rs` is unavailable (off / tests / offline).
    Fallback {
        config: WifiConfig,
        status: WifiStatus,
    },
}

#[derive(Debug, PartialEq, Eq)]
pub struct WifiSnapshot {
    pub source: WifiSource,
    pub saved_config: WifiConfig,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PrimaryAction {
    Sync {
        peer: String,
        value: &'static str,
        can_run: bool,
    },
    Trust {
        peer: String,
        can_run: bool,
    },
    Find {
        value: &'static str,
        can_run: bool,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StopAction {
    pub peer: Option<String>,
    pub can_run: bool,
}

impl WifiSnapshot {
    /// Summary label displayed on the `Jetson Wi-Fi` button.
    pub fn label(&self) -> &'static str {
        match &self.source {
            WifiSource::Live(view) => {
                if view.state == RpcStage::Off && self.saved_config.rust_peer().is_some() {
                    "paired"
                } else {
                    stage_label(view.state)
                }
            }
            WifiSource::Fallback { config, status } => status_label(config, status),
        }
    }

    pub fn primary_action(&self) -> PrimaryAction {
        match &self.source {
            WifiSource::Live(view) => {
                let valid_peer = view.peer.as_deref().filter(|peer| is_valid_peer(peer));
                if view.trusted {
                    if let Some(peer) = valid_peer {
                        let (value, can_run) = match view.state {
                            RpcStage::Search => ("finding Jetson", false),
                            RpcStage::Different => ("different Jetson", false),
                            _ => ("current Wi-Fi", view.editable),
                        };
                        return PrimaryAction::Sync {
                            peer: peer.to_owned(),
                            value,
                            can_run,
                        };
                    }
                }
                if view.state == RpcStage::Confirm {
                    if let Some(peer) = valid_peer {
                        return PrimaryAction::Trust {
                            peer: peer.to_owned(),
                            can_run: view.editable,
                        };
                    }
                }
                if view.state == RpcStage::Disconnected {
                    if let Some(rust_peer) = self.saved_config.rust_peer() {
                        return PrimaryAction::Sync {
                            peer: rust_peer.to_owned(),
                            value: "disconnected",
                            can_run: false,
                        };
                    }
                    return PrimaryAction::Find {
                        value: "disconnected",
                        can_run: false,
                    };
                }
                if view.state == RpcStage::Search {
                    return PrimaryAction::Find {
                        value: "finding Jetson",
                        can_run: false,
                    };
                }
                if let Some(rust_peer) = self.saved_config.rust_peer() {
                    return PrimaryAction::Sync {
                        peer: rust_peer.to_owned(),
                        value: "current Wi-Fi",
                        can_run: view.editable,
                    };
                }
                PrimaryAction::Find {
                    value: "USB only",
                    can_run: view.editable,
                }
            }
            WifiSource::Fallback { config, status } => {
                if let Some(peer) = config.peer() {
                    PrimaryAction::Sync {
                        peer: peer.to_owned(),
                        value: "current Wi-Fi",
                        can_run: true,
                    }
                } else if let Some(peer) = confirm_peer(config, status) {
                    PrimaryAction::Trust {
                        peer: peer.to_owned(),
                        can_run: true,
                    }
                } else {
                    PrimaryAction::Find {
                        value: "USB only",
                        can_run: true,
                    }
                }
            }
        }
    }

    pub fn stop_action(&self) -> Option<StopAction> {
        match &self.source {
            WifiSource::Live(view) => {
                let valid_peer = view.peer.as_deref().filter(|peer| is_valid_peer(peer));
                if view.trusted {
                    return Some(StopAction {
                        peer: valid_peer
                            .or_else(|| self.saved_config.rust_peer())
                            .map(str::to_owned),
                        can_run: view.editable,
                    });
                }
                if view.state == RpcStage::Disconnected {
                    return self.saved_config.rust_peer().map(|peer| StopAction {
                        peer: Some(peer.to_owned()),
                        can_run: true,
                    });
                }
                if view.state == RpcStage::Off {
                    return self.saved_config.rust_peer().map(|peer| StopAction {
                        peer: Some(peer.to_owned()),
                        can_run: view.editable,
                    });
                }
                Some(StopAction {
                    peer: valid_peer.map(str::to_owned),
                    can_run: view.editable,
                })
            }
            WifiSource::Fallback { config, status } => {
                if config.is_empty() {
                    return None;
                }
                let peer = config
                    .peer()
                    .or_else(|| confirm_peer(config, status))
                    .map(str::to_owned);
                Some(StopAction {
                    peer,
                    can_run: true,
                })
            }
        }
    }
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

/// Reads and validates `(config, status)` from `WIFI_KEY` and `WIFI_STATUS`.
/// Recognizes `jetlinkd-rs`'s `{"rust_peer": "<64hex>"}` as well as legacy
/// `{"peer": "<64hex>"}` and `{"pair": true}`.
pub fn state(params: &impl Read) -> Result<(WifiConfig, WifiStatus), Error> {
    let config = match read_json_object(params, WIFI_KEY)? {
        Some(map)
            if map
                .get("rust_peer")
                .and_then(Value::as_str)
                .is_some_and(is_valid_peer)
                || map
                    .get("peer")
                    .and_then(Value::as_str)
                    .is_some_and(is_valid_peer)
                || map.get("pair") == Some(&Value::Bool(true)) =>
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

/// Returns the valid 64-char legacy peer awaiting confirmation.
pub fn confirm_peer<'a>(config: &WifiConfig, status: &'a WifiStatus) -> Option<&'a str> {
    if config.peer().is_some() || !config.pair() || status.state() != Some("confirm") {
        return None;
    }
    status.peer().filter(|peer| is_valid_peer(peer))
}

/// Fallback summary label when `jetlinkd-rs` socket is unavailable.
pub fn status_label(config: &WifiConfig, status: &WifiStatus) -> &'static str {
    if config.is_empty() {
        return "off";
    }
    if config.rust_peer().is_some() {
        return "paired";
    }
    let default = if config.legacy_peer().is_some() {
        "paired"
    } else {
        "finding Jetson"
    };
    status.state().and_then(label_for).unwrap_or(default)
}

/// Reads live `jetlinkd-rs` state via `Action::View`, falling back cleanly to
/// `SsikssikJetlinkWifi` (including `rust_peer` and legacy `peer`) when the
/// Unix socket is unavailable.
pub fn view_with(
    params: &impl Read,
    now_ns: u64,
    rpc: &dyn Fn(RpcRequest, u64) -> Result<RpcView, RpcFault>,
) -> Result<WifiSnapshot, Error> {
    let (saved_config, saved_status) = state(params)?;
    let source = match rpc(
        RpcRequest {
            action: RpcAction::View,
            peer: None,
        },
        now_ns,
    ) {
        Ok(view) => WifiSource::Live(view),
        Err(_) => WifiSource::Fallback {
            config: saved_config.clone(),
            status: saved_status,
        },
    };
    Ok(WifiSnapshot {
        source,
        saved_config,
    })
}

pub fn view(params: &impl Read) -> Result<WifiSnapshot, Error> {
    view_with(
        params,
        openpilot_jetlink::now_ns(),
        &openpilot_jetlink::wifi::request_issued,
    )
}

/// Requests Jetson discovery via `jetlinkd-rs` `Action::Find`.
/// Never writes legacy `{"pair": true}` to `SsikssikJetlinkWifi` and never
/// overwrites a persisted `rust_peer`.
pub fn find_with(
    params: &Store,
    in_park: bool,
    now_ns: u64,
    rpc: &dyn Fn(RpcRequest, u64) -> Result<RpcView, RpcFault>,
) -> Result<bool, Error> {
    if !permitted(params, in_park)? {
        return Ok(false);
    }
    if state(params)?.0.rust_peer().is_some() {
        return Ok(false);
    }
    Ok(rpc(
        RpcRequest {
            action: RpcAction::Find,
            peer: None,
        },
        now_ns,
    )
    .is_ok())
}

pub fn find(params: &Store) -> Result<bool, Error> {
    find_with(
        params,
        super::park::in_park(),
        openpilot_jetlink::now_ns(),
        &openpilot_jetlink::wifi::request_issued,
    )
}

/// Confirms the exact 64-hex pending Jetson via `jetlinkd-rs` `Action::Trust`.
pub fn trust_with(
    params: &Store,
    peer: &str,
    in_park: bool,
    now_ns: u64,
    rpc: &dyn Fn(RpcRequest, u64) -> Result<RpcView, RpcFault>,
) -> Result<bool, Error> {
    if !permitted(params, in_park)? || !is_valid_peer(peer) {
        return Ok(false);
    }
    Ok(rpc(
        RpcRequest {
            action: RpcAction::Trust,
            peer: Some(peer.to_owned()),
        },
        now_ns,
    )
    .is_ok())
}

pub fn trust(params: &Store, peer: &str) -> Result<bool, Error> {
    trust_with(
        params,
        peer,
        super::park::in_park(),
        openpilot_jetlink::now_ns(),
        &openpilot_jetlink::wifi::request_issued,
    )
}

/// Triggers a one-shot Wi-Fi sync to the trusted Jetson via `jetlinkd-rs` `Action::Sync`.
pub fn sync_with(
    params: &Store,
    peer: &str,
    in_park: bool,
    now_ns: u64,
    rpc: &dyn Fn(RpcRequest, u64) -> Result<RpcView, RpcFault>,
) -> Result<bool, Error> {
    if !permitted(params, in_park)? || !is_valid_peer(peer) {
        return Ok(false);
    }
    Ok(rpc(
        RpcRequest {
            action: RpcAction::Sync,
            peer: Some(peer.to_owned()),
        },
        now_ns,
    )
    .is_ok())
}

pub fn sync(params: &Store, peer: &str) -> Result<bool, Error> {
    sync_with(
        params,
        peer,
        super::park::in_park(),
        openpilot_jetlink::now_ns(),
        &openpilot_jetlink::wifi::request_issued,
    )
}

/// Stops Wi-Fi sharing / clears trust via `jetlinkd-rs` `Action::Stop`.
/// Only falls back to clearing `SsikssikJetlinkWifi` when the daemon socket is
/// `Fault::Unavailable` and the persisted config matches `expected_config`.
pub fn stop_with(
    params: &Store,
    peer: Option<&str>,
    expected_config: &WifiConfig,
    in_park: bool,
    now_ns: u64,
    rpc: &dyn Fn(RpcRequest, u64) -> Result<RpcView, RpcFault>,
) -> Result<bool, Error> {
    if !permitted(params, in_park)? {
        return Ok(false);
    }
    if peer.is_some_and(|p| !is_valid_peer(p)) {
        return Ok(false);
    }
    match rpc(
        RpcRequest {
            action: RpcAction::Stop,
            peer: peer.map(str::to_owned),
        },
        now_ns,
    ) {
        Ok(_) => Ok(true),
        Err(RpcFault::Unavailable) => {
            if expected_config.is_empty() || state(params)?.0 != *expected_config {
                return Ok(false);
            }
            params.remove(WIFI_KEY)?;
            params.remove(WIFI_STATUS)?;
            Ok(true)
        }
        Err(_) => Ok(false),
    }
}

pub fn stop(
    params: &Store,
    peer: Option<&str>,
    expected_config: &WifiConfig,
) -> Result<bool, Error> {
    stop_with(
        params,
        peer,
        expected_config,
        super::park::in_park(),
        openpilot_jetlink::now_ns(),
        &openpilot_jetlink::wifi::request_issued,
    )
}
