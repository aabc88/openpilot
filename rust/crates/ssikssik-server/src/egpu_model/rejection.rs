//! Web side of modeld/egpu_rejection.py. A request is not a validation receipt.
//! Never clear the marker, restart the device, or invoke the installer here.
use super::{Backend, Error, ModelFiles, StatusCode, Value};
use serde_json::{json, Value as Json};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{Read, Write},
    path::Path,
};

const REQUEST: &str = "retry_request.json";
const CHANGED: &str = "model changed; refresh before requesting verification";
const UNAVAILABLE: &str =
    "turn ignition off and wait for offroad; matching blocked-model diagnostics are required";

const SPRINGBOCK_RUNTIME_SHA: &str =
    "f0660608e381557aa51103b8cc4c3058826caac87da707f9c830a2bd6e3cd5bf";

// Match the display classification in precompiled_model.gpu_restart_failure.
// This list has no effect on whether the installer accepts a model.
const USB_RUNTIMES: [&str; 5] = [
    "90970e01f2ba70d553294c0f9d5c6fe1678827f750705cab679a7b19b7bcb0b2",
    "c7c58622652231359ecea1a4253b63e157d002242bf596ede1b853f941f937ac",
    "cb9bf2cfa14746485f75b1dd89d8b7ab65011c10c8fc6c4aea4d41b45a47dc51",
    "96c6ecc92fe5085096cddb4a0683e10d5ed5c8693184af301cd5f21753acf2dd",
    SPRINGBOCK_RUNTIME_SHA,
];

fn read(path: &Path) -> Option<Vec<u8>> {
    let mut data = Vec::new();
    fs::File::open(path)
        .ok()?
        .take(65537)
        .read_to_end(&mut data)
        .ok()?;
    (data.len() <= 65536).then_some(data)
}

fn binding(root: &Path) -> Option<(Json, Json)> {
    let installed: Json = serde_json::from_slice(&read(&root.join("installed.json"))?).ok()?;
    let raw = read(&root.join("last_failure.json"))?;
    let failure: Json = serde_json::from_slice(&raw).ok()?;
    let pickle = installed["pickle"]["sha256"].as_str()?;
    let runtime = installed["runtime"]["sha256"].as_str()?;
    if ![pickle, runtime]
        .iter()
        .all(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
        || read(&root.join("rejected"))? != pickle.as_bytes()
        || failure["pickle_sha256"] != pickle
        || failure["rejected"] != true
    {
        return None;
    }
    Some((
        json!({"pickle_sha256":pickle,"runtime_sha256":runtime,
                 "failure_sha256":hex::encode(Sha256::digest(&raw))}),
        failure,
    ))
}

fn restart_failure(detail: &str, runtime: &str) -> bool {
    if !USB_RUNTIMES.contains(&runtime) {
        return false;
    }
    let terminal = detail.trim_end().rsplit('\n').next().unwrap_or_default();
    let message = terminal.strip_prefix("RuntimeError: ").unwrap_or(terminal);
    message == "Device hang detected"
        || message == "AMD failed with -7"
        || message
            .strip_prefix("AMD:")
            .and_then(|s| s.strip_suffix(" failed with -7"))
            .is_some_and(|device| !device.is_empty() && device.bytes().all(|b| b.is_ascii_digit()))
}

fn boot_id(path: &Path) -> Option<String> {
    fs::read_to_string(path)
        .ok()
        .map(|id| id.trim().to_owned())
        .filter(|id| !id.is_empty())
}

pub(super) fn status(root: &Path, boot: &Path, allowed: bool) -> Result<Value, Error> {
    let Some((identity, failure)) = binding(root) else {
        return Ok(Value::object([
            ("blocked", Value::Bool(true)),
            ("retry_pending", Value::Bool(false)),
            ("can_request", Value::Bool(false)),
            ("reason", Value::text("diagnostics_missing")),
        ]));
    };
    let pending = read(&root.join(REQUEST))
        .and_then(|data| serde_json::from_slice::<Json>(&data).ok())
        .is_some_and(|request| {
            request["binding"] == identity
                && request["boot_id"].as_str().is_some_and(|s| !s.is_empty())
        });
    let error = failure["error"].as_str().unwrap_or_default();
    let automatic = failure["boot_id"].as_str().is_some_and(|id| !id.is_empty())
        && matches!(
            failure["phase"].as_str(),
            Some("load" | "boot_validation" | "inference")
        )
        && restart_failure(
            error,
            identity["runtime_sha256"].as_str().unwrap_or_default(),
        );
    let line = error.trim().lines().next_back().unwrap_or("str");
    let summary: String = line
        .chars()
        .skip(line.chars().count().saturating_sub(600))
        .collect();
    Ok(Value::object([
        ("blocked", Value::Bool(true)),
        ("retry_pending", Value::Bool(pending)),
        (
            "can_request",
            Value::Bool(allowed && boot_id(boot).is_some()),
        ),
        ("phase", Value::parse(&failure["phase"].to_string())?),
        ("error", Value::text(&summary)),
        (
            "reason",
            Value::text(if automatic {
                "device_restart_required"
            } else {
                "verification_required"
            }),
        ),
    ]))
}

impl ModelFiles {
    fn queue_retry(&self, params: &Backend, body: Value) -> Result<(), Error> {
        let manifest = self
            .active_manifest()?
            .ok_or_else(|| Error::Source(CHANGED.into()))?;
        if !matches!(&body, Value::Object(fields) if fields.len() == 1)
            || !body.get("sha256").text_eq(&manifest.sha256)
        {
            return Err(Error::Source(CHANGED.into()));
        }
        // Params caches other processes' writes. Recheck the active model and
        // offroad gates with uncached reads before writing the request.
        let directory = params
            .native_params()
            .ok_or_else(|| Error::Source(UNAVAILABLE.into()))?
            .directory();
        let status = self.status_with(|key| match fs::read(directory.join(key)) {
            Ok(value) if value == b"1" => Ok(true),
            Ok(value) if value == b"0" => Ok(false),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
            _ => Err(Error::Source(UNAVAILABLE.into())),
        })?;
        if !status.get("rejection").get("can_request").truth()
            || !status.get("sha256").text_eq(&manifest.sha256)
        {
            return Err(Error::Source(UNAVAILABLE.into()));
        }
        let root = self.paths.cache.join("precompiled").join(&manifest.sha256);
        let (identity, _) = binding(&root).ok_or_else(|| Error::Source(UNAVAILABLE.into()))?;
        let boot = boot_id(&self.telemetry.boot_id)
            .ok_or_else(|| Error::Source("current boot identity unavailable".into()))?;
        let request = json!({"binding":identity, "boot_id":boot});
        let mut file = tempfile::NamedTempFile::new_in(&root)?;
        file.write_all(request.to_string().as_bytes())?;
        file.as_file().sync_all()?;
        file.persist(root.join(REQUEST)).map_err(|e| e.error)?;
        Ok(())
    }

    pub(super) fn retry(
        &self,
        params: &Backend,
        body: Result<Value, Error>,
    ) -> Result<(StatusCode, Value), Error> {
        let reject = |code, text: &str| {
            (
                code,
                Value::object([("ok", Value::Bool(false)), ("error", Value::text(text))]),
            )
        };
        if !params.has_params() {
            return Ok(reject(
                StatusCode::SERVICE_UNAVAILABLE,
                "params unavailable",
            ));
        }
        Ok(match body.and_then(|body| self.queue_retry(params, body)) {
            Ok(()) => (
                StatusCode::OK,
                Value::object([
                    ("ok", Value::Bool(true)),
                    ("reboot_required", Value::Bool(true)),
                ]),
            ),
            Err(err) => reject(StatusCode::CONFLICT, &err.to_string()),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn springbock_runtime_classifies_usb_restart_failure() {
        assert!(USB_RUNTIMES.contains(&SPRINGBOCK_RUNTIME_SHA));
        assert!(restart_failure(
            "RuntimeError: AMD failed with -7\nRuntimeError: Device hang detected",
            SPRINGBOCK_RUNTIME_SHA,
        ));
        assert!(restart_failure(
            "RuntimeError: AMD:0 failed with -7",
            SPRINGBOCK_RUNTIME_SHA,
        ));
        assert!(!restart_failure(
            "ValueError: invalid precompiled model output",
            SPRINGBOCK_RUNTIME_SHA,
        ));
        let unknown = "0".repeat(64);
        assert!(!restart_failure(
            "RuntimeError: Device hang detected",
            &unknown,
        ));

        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let sha = "a".repeat(64);
        fs::write(
            root.join("installed.json"),
            json!({
                "pickle": {"sha256": &sha},
                "runtime": {"sha256": SPRINGBOCK_RUNTIME_SHA}
            })
            .to_string(),
        )
        .unwrap();
        fs::write(root.join("rejected"), &sha).unwrap();
        fs::write(
            root.join("last_failure.json"),
            json!({
                "pickle_sha256": &sha,
                "rejected": true,
                "boot_id": "previous",
                "phase": "boot_validation",
                "error": "RuntimeError: AMD failed with -7\nRuntimeError: Device hang detected"
            })
            .to_string(),
        )
        .unwrap();
        let boot = root.join("boot_id");
        fs::write(&boot, b"boot-now\n").unwrap();

        let result = status(root, &boot, true).unwrap();
        assert!(result.get("blocked").truth());
        assert!(result.get("can_request").truth());
        assert!(!result.get("retry_pending").truth());
        assert!(result.get("reason").text_eq("device_restart_required"));
    }
}
