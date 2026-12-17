//! Jetlink param keys and status formatting (`openpilot/jetlink_adapter.py`).
use crate::params::Read;
use serde_json::Value;
use std::{
    fs,
    path::{Path, PathBuf},
};

pub const USB_KEY: &str = "SsikssikJetlinkUSB";
pub const MODEL_KEY: &str = "SsikssikJetlinkModel";
pub const NEXT_MODEL_KEY: &str = "SsikssikJetlinkNextModel";
pub const WIFI_KEY: &str = "SsikssikJetlinkWifi";
pub const WIFI_STATUS: &str = "SsikssikJetlinkWifiStatus";
pub const PROGRESS_KEY: &str = "SsikssikJetlinkProgress";
pub const SPEC_KEY: &str = "SsikssikJetlinkSpec";

pub const OWNER_STATUS_PATH: &str = "/dev/shm/jetlink/status.json";
pub const MODELD_STATUS_PATH: &str = "/dev/shm/jetlink/modeld.json";
pub const HEARTBEAT_TIMEOUT_S: f64 = 3.0;
pub const OUTPUT_FRESH_S: f64 = 0.25;
pub const ACTIVE_FRESH_S: f64 = 2.0;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Progress {
    pub stage: Option<String>,
    pub frac: f64,
    pub code: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct StatusSnapshot {
    pub enabled: bool,
    pub reason: Option<String>,
    pub active: bool,
    pub running: Option<String>,
    pub runnable: bool,
    pub progress: Option<Progress>,
}

impl StatusSnapshot {
    /// Exact `Status.phase` decision order from `jetlink/openpilot/status.py`.
    pub fn phase(&self) -> &'static str {
        if self.reason.is_some() {
            return "unavailable";
        }
        if !self.enabled {
            return "off";
        }
        if self.active {
            return "active";
        }
        if self.running.as_deref() == Some("ready") {
            return "waiting";
        }
        if matches!(self.running.as_deref(), Some("retrying" | "running")) {
            return "reconnecting";
        }
        let stage = self
            .progress
            .as_ref()
            .and_then(|progress| progress.stage.as_deref())
            .unwrap_or("");
        if stage == "failed" {
            return "failed";
        }
        if !matches!(stage, "" | "ready" | "connect") {
            return "preparing";
        }
        if self.running.as_deref() == Some("joining") || stage == "connect" {
            return "connecting";
        }
        if self.runnable {
            "prepared"
        } else {
            "preparing"
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct OwnerRecord {
    pub stopping: bool,
    pub mode: String,
    pub present: bool,
    pub dormant: bool,
    pub server_sleep_after: Option<f64>,
}

#[derive(Clone, Debug)]
pub struct StatusPaths {
    pub owner_status: PathBuf,
    pub modeld_status: PathBuf,
    pub link_status: PathBuf,
    pub model_status: PathBuf,
    pub dormant_marker: PathBuf,
}

impl StatusPaths {
    pub fn native() -> Self {
        Self {
            owner_status: PathBuf::from(OWNER_STATUS_PATH),
            modeld_status: PathBuf::from(MODELD_STATUS_PATH),
            link_status: PathBuf::from(openpilot_jetlink::status::LINK_STATUS),
            model_status: PathBuf::from(openpilot_jetlink::status::MODEL_STATUS),
            dormant_marker: PathBuf::from(openpilot_jetlink::lifecycle::DORMANT_PATH),
        }
    }

    pub fn in_dir(dir: &Path) -> Self {
        Self {
            owner_status: dir.join("jetlink/status.json"),
            modeld_status: dir.join("jetlink/modeld.json"),
            link_status: dir.join("carrot-jetlink.json"),
            model_status: dir.join("carrot-jetlink-model.json"),
            dormant_marker: dir.join("jetlink-dormant"),
        }
    }
}

/// Pure formatter matching `openpilot/jetlink_adapter.py:status_label`.
pub fn format_status_label(
    offroad: bool,
    status: Option<&StatusSnapshot>,
    live_owner: Option<&OwnerRecord>,
) -> String {
    let Some(status) = status else {
        return "unavailable".into();
    };
    if offroad && status.enabled {
        if let Some(progress) = &status.progress {
            if progress.code.as_deref() == Some("n16_upgrade") {
                return "N16 server needed".into();
            }
            if let Some(stage @ ("download" | "upload" | "build" | "load")) =
                progress.stage.as_deref()
            {
                let frac = if progress.frac.is_finite() {
                    progress.frac
                } else {
                    0.0
                };
                let pct = (100.0 * frac).trunc() as i64;
                return format!("{stage} {pct}%");
            }
        }
    }
    let phase = status.phase();
    if offroad
        && status.enabled
        && status.reason.is_none()
        && !status.active
        && phase != "failed"
    {
        if let Some(live) = live_owner {
            if !live.stopping && live.mode == "usb" && live.present {
                if live.dormant {
                    return "USB idle".into();
                }
                if live.server_sleep_after == Some(0.0) && phase == "prepared" {
                    return "Sleep off".into();
                }
            }
        }
    }
    phase.into()
}

fn read_json_object(path: &Path) -> Option<serde_json::Map<String, Value>> {
    let data = fs::read(path).ok()?;
    let Value::Object(map) = serde_json::from_slice::<Value>(&data).ok()? else {
        return None;
    };
    Some(map)
}

fn read_param_object(params: &impl Read, key: &str) -> Option<serde_json::Map<String, Value>> {
    let bytes = params.bytes(key).ok()??;
    let Value::Object(map) = serde_json::from_slice::<Value>(&bytes).ok()? else {
        return None;
    };
    Some(map)
}

fn progress_from_object(map: &serde_json::Map<String, Value>) -> Progress {
    let stage = map.get("stage").and_then(Value::as_str).map(str::to_owned);
    let frac = map
        .get("frac")
        .or_else(|| map.get("fraction"))
        .and_then(Value::as_f64)
        .filter(|value| value.is_finite())
        .unwrap_or(0.0);
    let code = map.get("code").and_then(Value::as_str).map(str::to_owned);
    Progress { stage, frac, code }
}

fn spec_runnable(params: &impl Read) -> bool {
    let Some(spec) = read_param_object(params, SPEC_KEY) else {
        return false;
    };
    spec.get("ready") == Some(&Value::Bool(true))
        && spec
            .get("sha256")
            .and_then(Value::as_str)
            .is_some_and(|sha| !sha.is_empty())
}

fn dormant_marker_active(path: &Path) -> bool {
    fs::read_to_string(path)
        .ok()
        .is_some_and(|text| text.trim().parse::<u32>().is_ok_and(|pid| pid > 0))
}

fn owner_alive(record: &serde_json::Map<String, Value>, now_s: f64) -> bool {
    record
        .get("at")
        .and_then(Value::as_f64)
        .is_some_and(|at| (now_s - at) < HEARTBEAT_TIMEOUT_S)
}

fn parse_owner_record(record: &serde_json::Map<String, Value>) -> OwnerRecord {
    let server_sleep_after = record
        .get("server")
        .and_then(Value::as_object)
        .and_then(|server| server.get("sleep_after"))
        .and_then(Value::as_f64);
    OwnerRecord {
        stopping: record
            .get("stopping")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        mode: record
            .get("mode")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned(),
        present: record
            .get("present")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        dormant: record
            .get("dormant")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        server_sleep_after,
    }
}

fn parse_modeld_runtime(
    path: &Path,
    now_s: f64,
) -> (Option<String>, bool) {
    let Some(record) = read_json_object(path) else {
        return (None, false);
    };
    if record.get("stopping") == Some(&Value::Bool(true)) || !owner_alive(&record, now_s) {
        return (None, false);
    }
    let Some(at) = record.get("at").and_then(Value::as_f64) else {
        return (None, false);
    };
    let last_output_at = record
        .get("last_output_at")
        .and_then(Value::as_f64)
        .unwrap_or(0.0);
    let answered = (at - last_output_at) < OUTPUT_FRESH_S;
    let active = record.get("active") == Some(&Value::Bool(true))
        && answered
        && (now_s - at) < ACTIVE_FRESH_S;
    let state = record
        .get("state")
        .and_then(Value::as_str)
        .map(str::to_owned);
    (state, active)
}

/// Reads cached owner/runtime status without probing USB (never wakes a sleeping Jetson).
pub fn read_status(
    params: &impl Read,
    paths: &StatusPaths,
    now_s: f64,
) -> (Option<StatusSnapshot>, Option<OwnerRecord>) {
    let enabled = params.boolean(USB_KEY).unwrap_or(false);
    let param_progress = read_param_object(params, PROGRESS_KEY).map(|map| progress_from_object(&map));
    let built = spec_runnable(params);

    if let Some(raw_owner) = read_json_object(&paths.owner_status) {
        let alive = owner_alive(&raw_owner, now_s);
        let stopping = raw_owner.get("stopping") == Some(&Value::Bool(true));
        let (record, live) = if alive {
            (Some(&raw_owner), Some(&raw_owner))
        } else if stopping {
            (None, None)
        } else {
            (Some(&raw_owner), None)
        };
        let reason = if enabled {
            match (record, live) {
                (Some(_), None) => Some("service stopped".into()),
                (Some(rec), Some(_)) => rec
                    .get("error")
                    .and_then(Value::as_str)
                    .filter(|text| !text.is_empty())
                    .map(str::to_owned),
                (None, _) => None,
            }
        } else {
            None
        };
        let (running, active) = if enabled {
            parse_modeld_runtime(&paths.modeld_status, now_s)
        } else {
            (None, false)
        };
        let snapshot = StatusSnapshot {
            enabled,
            reason,
            active,
            running,
            runnable: built,
            progress: param_progress,
        };
        return (Some(snapshot), live.map(parse_owner_record));
    }

    let link = openpilot_jetlink::status::read_fresh(&paths.link_status, now_s);
    let model = openpilot_jetlink::status::read_fresh(&paths.model_status, now_s);
    let dormant = dormant_marker_active(&paths.dormant_marker);
    let link_state = link.get("state").and_then(Value::as_str);

    let active = enabled && model.get("active") == Some(&Value::Bool(true));
    let progress = param_progress.or_else(|| {
        if link_state == Some("loading") {
            link.get("preparation")
                .and_then(Value::as_object)
                .map(progress_from_object)
        } else {
            None
        }
    });
    let reason = if enabled && link_state == Some("blocked") {
        let detail = link
            .get("error")
            .and_then(Value::as_str)
            .filter(|text| !text.is_empty())
            .unwrap_or("blocked");
        Some(detail.to_owned())
    } else {
        None
    };
    let running = if enabled {
        match link_state {
            Some("retrying") => Some("retrying".into()),
            Some("connecting") => Some("joining".into()),
            _ => None,
        }
    } else {
        None
    };
    let runnable = built || link_state == Some("ready");

    let live_owner = if dormant || link_state.is_some() {
        let transport = link.get("transport").and_then(Value::as_str).unwrap_or("");
        let configured = link
            .get("configured_transport")
            .and_then(Value::as_str)
            .unwrap_or("");
        let mode = if dormant || transport == "usb" || configured == "usb" {
            "usb"
        } else {
            transport
        };
        let present = dormant
            || matches!(
                link_state,
                Some("ready" | "connecting" | "loading" | "retrying" | "updating")
            );
        let server_sleep_after = link
            .get("peer")
            .and_then(Value::as_object)
            .and_then(|peer| peer.get("sleep_after"))
            .and_then(Value::as_f64);
        Some(OwnerRecord {
            stopping: false,
            mode: mode.to_owned(),
            present,
            dormant,
            server_sleep_after,
        })
    } else {
        None
    };

    let snapshot = StatusSnapshot {
        enabled,
        reason,
        active,
        running,
        runnable,
        progress,
    };
    (Some(snapshot), live_owner)
}

pub fn status_label_with(
    offroad: bool,
    params: &impl Read,
    paths: &StatusPaths,
    now_s: f64,
) -> String {
    let (status, live_owner) = read_status(params, paths, now_s);
    format_status_label(offroad, status.as_ref(), live_owner.as_ref())
}

pub fn status_label(offroad: bool, params: &impl Read) -> String {
    let now_s = openpilot_jetlink::now_ns() as f64 / 1e9;
    status_label_with(offroad, params, &StatusPaths::native(), now_s)
}
