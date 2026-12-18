mod multipart;
pub mod network;

use crate::{config::Config, cwp::read_param, Error, Value};
use std::time::Duration;

fn string(value: &Value) -> Result<String, Error> {
    if value.truth() {
        Ok(value.string()?)
    } else {
        Ok(String::new())
    }
}

fn metadata(config: &Config, reason: &str) -> Vec<(&'static str, String)> {
    let local = crate::cwp::local_ip();
    let mut fields = vec![("tmux_why", reason.into())];
    for (name, key) in [
        ("car_name", "CarName"),
        ("git_branch", "GitBranch"),
        ("github_id", "GithubUsername"),
        ("git_remote", "GitRemote"),
        ("git_commit", "GitCommit"),
        ("git_commit_date", "GitCommitDate"),
        ("dongle_id", "DongleId"),
        ("device_serial", "HardwareSerial"),
    ] {
        fields.push((name, read_param(config, key, "")));
    }
    fields.push(("local_ip", local));
    fields
}

fn session_payload(fields: &[(&str, String)], base: &str) -> Result<String, Error> {
    let metadata: openpilot_web_upload::Fields = fields
        .iter()
        .map(|(key, value)| {
            (
                (*key).to_owned(),
                openpilot_web_upload::Value::Text(value.clone()),
            )
        })
        .collect();
    openpilot_web_upload::session_payload_for(&metadata, "tmux", base)
        .map_err(|error| Error::Source(error.to_string()))?
        .to_json()
        .map_err(|error| Error::Source(error.to_string()))
}

fn post_file(
    url: &str,
    headers: &[(&str, &str)],
    fields: &[(&str, String)],
    raw: &[u8],
) -> Result<Value, Error> {
    let (body, content_type) = multipart::encode(fields, "tmux.log", raw)?;
    let mut headers = headers.to_vec();
    headers.push(("Content-Type", &content_type));
    Ok(network::post_upload(
        url,
        &headers,
        &body,
        Duration::from_secs(30),
    ))
}

fn dsm_to(base: &str, fields: &[(&str, String)], raw: &[u8]) -> Result<Value, Error> {
    let payload = session_payload(fields, base)?;
    let session = network::post_upload(
        &format!("{base}/api/v1/session"),
        &[("Content-Type", "application/json")],
        payload.as_bytes(),
        Duration::from_secs(12),
    );
    let token = string(session.get("body").get("token"))?.trim().to_owned();
    if !session.get("ok").truth() || !session.get("body").get("ok").truth() || token.is_empty() {
        let error = if session.get("error").truth() {
            session.get("error").clone()
        } else {
            Value::text("NAS did not issue a session")
        };
        return Ok(Value::object([
            ("ok", Value::Bool(false)),
            ("error", error),
        ]));
    }
    post_file(
        &format!("{base}/api/v1/tmux/upload"),
        &[("Authorization", &format!("Bearer {token}"))],
        fields,
        raw,
    )
}

fn destinations_to(config: &Config, reason: &str, base: &str) -> Result<Value, Error> {
    let raw = match std::fs::read(&config.tmux_log) {
        Ok(raw) => raw,
        Err(error) => {
            let detail = error.raw_os_error().map_or_else(
                || error.to_string(),
                |code| {
                    format!(
                        "[Errno {code}] {}: '{}'",
                        error
                            .to_string()
                            .split(" (os error")
                            .next()
                            .unwrap_or("I/O error"),
                        config.tmux_log.display()
                    )
                },
            );
            return Ok(Value::object([
                ("ok", Value::Bool(false)),
                (
                    "error",
                    Value::text(&format!("tmux log read failed: {detail}")),
                ),
            ]));
        }
    };
    let fields = metadata(config, reason);
    let dsm = dsm_to(base, &fields, &raw).unwrap_or_else(network::failure);
    let ok = dsm.get("ok").truth();
    let error = if ok {
        String::new()
    } else if dsm.get("error").truth() {
        dsm.get("error").string()?
    } else {
        format!("NAS HTTP {}", dsm.get("status").string()?)
    };
    Ok(Value::object([
        ("ok", Value::Bool(ok)),
        ("partial", Value::Bool(false)),
        ("destinations", Value::object([("dsm", dsm)])),
        ("error", Value::text(&error)),
    ]))
}

pub fn destinations(config: &Config, reason: &str) -> Result<Value, Error> {
    destinations_to(config, reason, openpilot_web_upload::DEFAULT_WEB_UPLOAD_URL)
}

#[cfg(test)]
mod tests;
