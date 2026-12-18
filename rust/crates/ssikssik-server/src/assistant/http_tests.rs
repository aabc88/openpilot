//! Offline unit and HTTP round-trip tests for the 4 voice-assistant endpoints.
use super::{
    adapters::{format_speeds, AppDevice, AppJobs},
    http::{handle_with_runtime, matches, route, Route, Runtime, State},
    permissions::{digest, Fault},
    services::{monotonic, proof_id, Device, Jobs},
};
use crate::{
    config::Config, http::Application, live::CarStateSample, params::Backend, Value as CarrotValue,
};
use hmac::{Hmac, Mac};
use hyper::{server::conn::http1, service::service_fn};
use hyper_util::rt::TokioIo;
use openpilot_params::Params;
use serde_json::{json, Map, Value};
use sha2::Sha256;
use std::{
    collections::HashMap,
    convert::Infallible,
    fs,
    future::Future,
    pin::Pin,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const JSON_CT: &str = "Content-Type: application/json; charset=utf-8\r\n";

struct MockDeviceState {
    catalog: Map<String, Value>,
    values: HashMap<String, Option<i64>>,
    writes: Vec<(String, i64)>,
    history: Vec<(String, i64, i64)>,
    readback_override: Option<i64>,
}

struct MockDevice {
    inner: Arc<Mutex<MockDeviceState>>,
}

impl Device for MockDevice {
    fn catalog(&self) -> Result<Map<String, Value>, Fault> {
        Ok(self.inner.lock().unwrap().catalog.clone())
    }

    fn read(&self, name: &str) -> Result<Option<i64>, Fault> {
        let state = self.inner.lock().unwrap();
        if let Some(overridden) = state.readback_override {
            return Ok(Some(overridden));
        }
        Ok(state.values.get(name).copied().flatten())
    }

    fn write(&self, name: &str, value: i64) -> Result<(), Fault> {
        let mut state = self.inner.lock().unwrap();
        state.writes.push((name.to_owned(), value));
        if state.readback_override.is_none() {
            state.values.insert(name.to_owned(), Some(value));
        }
        Ok(())
    }

    fn record(&self, name: &str, before: i64, after: i64) {
        self.inner
            .lock()
            .unwrap()
            .history
            .push((name.to_owned(), before, after));
    }
}

struct MockJobsState {
    starts: Vec<Value>,
    jobs: HashMap<String, Value>,
    records: Vec<bool>,
}

struct MockJobs {
    inner: Arc<Mutex<MockJobsState>>,
}

impl Jobs for MockJobs {
    fn running(&self) -> bool {
        self.inner
            .lock()
            .unwrap()
            .jobs
            .values()
            .any(|job| job.get("status").and_then(Value::as_str) == Some("running"))
    }

    fn start(&self, body: Value) -> Result<String, Fault> {
        let mut state = self.inner.lock().unwrap();
        state.starts.push(body);
        let id = format!("{:012x}", state.starts.len());
        state
            .jobs
            .insert(id.clone(), json!({ "status": "running", "result": null }));
        Ok(id)
    }

    fn snapshot(&self, id: &str) -> Option<Value> {
        self.inner.lock().unwrap().jobs.get(id).cloned()
    }

    fn record(&self, enabled: bool) -> Result<(), Fault> {
        self.inner.lock().unwrap().records.push(enabled);
        Ok(())
    }
}

struct MockRuntime {
    stationary: AtomicBool,
    device: Arc<Mutex<MockDeviceState>>,
    jobs: Arc<Mutex<MockJobsState>>,
    speeds: Mutex<Value>,
    poll_interval: Duration,
}

impl MockRuntime {
    fn new() -> Arc<Self> {
        let mut catalog = Map::new();
        catalog.insert(
            "ShowCustomBrightness".into(),
            json!({ "title": "Brightness", "min": 0, "max": 100, "unit": 1 }),
        );
        let mut values = HashMap::new();
        values.insert("ShowCustomBrightness".into(), Some(50));
        Arc::new(Self {
            stationary: AtomicBool::new(true),
            device: Arc::new(Mutex::new(MockDeviceState {
                catalog,
                values,
                writes: Vec::new(),
                history: Vec::new(),
                readback_override: None,
            })),
            jobs: Arc::new(Mutex::new(MockJobsState {
                starts: Vec::new(),
                jobs: HashMap::new(),
                records: Vec::new(),
            })),
            speeds: Mutex::new(json!({ "status": "unavailable", "reason": "no_fresh_data" })),
            poll_interval: Duration::from_millis(30),
        })
    }

    fn set_stationary(&self, value: bool) {
        self.stationary.store(value, Ordering::SeqCst);
    }
}

impl Runtime for MockRuntime {
    fn stationary(&self) -> bool {
        self.stationary.load(Ordering::SeqCst)
    }

    fn device(&self) -> Box<dyn Device + '_> {
        Box::new(MockDevice {
            inner: Arc::clone(&self.device),
        })
    }

    fn jobs(&self) -> Box<dyn Jobs + '_> {
        Box::new(MockJobs {
            inner: Arc::clone(&self.jobs),
        })
    }

    fn speeds(&self) -> Pin<Box<dyn Future<Output = Value> + Send + '_>> {
        let reading = self.speeds.lock().unwrap().clone();
        Box::pin(async move { reading })
    }

    fn drive_poll_interval(&self) -> Duration {
        self.poll_interval
    }
}

fn unix_ms() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64()
        * 1000.0
}

struct WireResponse {
    status: u16,
    headers: String,
    body: String,
}

impl WireResponse {
    fn json(&self) -> Value {
        serde_json::from_str(&self.body).unwrap_or_else(|e| panic!("bad json {:?}: {e}", self.body))
    }

    fn has_header(&self, needle: &str) -> bool {
        let lower = needle.to_ascii_lowercase();
        self.headers
            .lines()
            .any(|line| line.to_ascii_lowercase() == lower)
    }
}

async fn wire(
    state: &Arc<State>,
    runtime: &Arc<MockRuntime>,
    request: &str,
    tail: &str,
) -> WireResponse {
    let (mut client, server) = tokio::io::duplex(128 * 1024);
    let serve = service_fn(|req| {
        let state = Arc::clone(state);
        let runtime = Arc::clone(runtime);
        async move {
            let decoded = crate::http::decode_request(req);
            let path = percent_encoding::percent_decode_str(decoded.uri().path())
                .decode_utf8_lossy()
                .into_owned();
            Ok::<_, Infallible>(
                handle_with_runtime(decoded, &state, runtime.as_ref(), &path).await,
            )
        }
    });
    let connection = http1::Builder::new().serve_connection(TokioIo::new(server), serve);
    let exchange = async {
        client.write_all(request.as_bytes()).await.unwrap();
        if !tail.is_empty() {
            tokio::task::yield_now().await;
            client.write_all(tail.as_bytes()).await.unwrap();
        }
        let mut response = String::new();
        client.read_to_string(&mut response).await.unwrap();
        response
    };
    let (result, raw) = tokio::join!(connection, exchange);
    result.unwrap();
    let (headers, body) = raw.split_once("\r\n\r\n").unwrap();
    let status = headers[9..12].parse().unwrap();
    WireResponse {
        status,
        headers: headers.to_owned(),
        body: body.to_owned(),
    }
}

async fn send_raw(
    state: &Arc<State>,
    runtime: &Arc<MockRuntime>,
    method: &str,
    path: &str,
    host: &str,
    extra_headers: &str,
    body: &str,
) -> WireResponse {
    let req = format!(
        "{method} {path} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n{extra_headers}Content-Length: {}\r\n\r\n{body}",
        body.len()
    );
    wire(state, runtime, &req, "").await
}

async fn post_json(
    state: &Arc<State>,
    runtime: &Arc<MockRuntime>,
    path: &str,
    host: &str,
    token: Option<&str>,
    body: &Value,
) -> WireResponse {
    let mut headers = format!("Origin: http://{host}\r\n{JSON_CT}");
    if let Some(token) = token {
        headers.push_str(&format!("Authorization: Bearer {token}\r\n"));
    }
    send_raw(state, runtime, "POST", path, host, &headers, &body.to_string()).await
}

#[test]
fn route_matching_accepts_single_operation_segment_only() {
    assert_eq!(
        route("/api/assistant/connection/proof"),
        Some(Route::Connection("proof"))
    );
    assert_eq!(
        route("/api/assistant/drive/execute"),
        Some(Route::Drive("execute"))
    );
    assert_eq!(
        route("/api/assistant/settings/enable"),
        Some(Route::Settings("enable"))
    );
    assert_eq!(
        route("/api/assistant/tools/disable"),
        Some(Route::Tools("disable"))
    );
    for invalid in [
        "/api/assistant/connection/",
        "/api/assistant/drive/",
        "/api/assistant/settings/a/b",
        "/api/assistant/tools/a/b",
        "/api/assistant/unknown/enable",
        "/api/assistant",
    ] {
        assert!(!matches(invalid), "unexpected match for {invalid}");
    }
}

#[tokio::test]
async fn guards_methods_body_limits_and_json_errors() {
    let tmp = TempDir::new().unwrap();
    let state = Arc::new(State::with_drive_root(
        tmp.path().join("state"),
        tmp.path().join("runtime"),
    ));
    let runtime = MockRuntime::new();
    let host = "192.168.0.178:7000";

    // Method not allowed with Allow: POST (and empty body on HEAD).
    let get = send_raw(&state, &runtime, "GET", "/api/assistant/drive/enable", host, "", "").await;
    assert_eq!(get.status, 405);
    assert!(get.has_header("allow: POST"));
    let head = send_raw(&state, &runtime, "HEAD", "/api/assistant/settings/enable", host, "", "").await;
    assert_eq!(head.status, 405);
    assert!(head.has_header("allow: POST"));
    assert!(head.body.is_empty());

    // Origin / Sec-Fetch-Site checks.
    let no_origin = send_raw(
        &state,
        &runtime,
        "POST",
        "/api/assistant/settings/enable",
        host,
        JSON_CT,
        "{}",
    )
    .await;
    assert_eq!(no_origin.status, 403);
    assert_eq!(no_origin.body, "Same-origin requests only");

    for bad_header in [
        "Origin: http://evil.test\r\n",
        "Origin: https://192.168.0.178:7000\r\n",
        "Origin: http://192.168.0.178:7000\r\nOrigin: http://192.168.0.178:7000\r\n",
        "Origin: http://192.168.0.178:7000\r\nSec-Fetch-Site: cross-site\r\n",
    ] {
        let resp = send_raw(
            &state,
            &runtime,
            "POST",
            "/api/assistant/tools/enable",
            host,
            &format!("{bad_header}{JSON_CT}"),
            "{}",
        )
        .await;
        assert_eq!(resp.status, 403, "header={bad_header}");
    }

    // Content-Type check.
    let wrong_ct = send_raw(
        &state,
        &runtime,
        "POST",
        "/api/assistant/connection/proof",
        host,
        &format!("Origin: http://{host}\r\nContent-Type: text/plain\r\n"),
        "{}",
    )
    .await;
    assert_eq!(wrong_ct.status, 415);
    assert_eq!(wrong_ct.body, "JSON required");

    // Body size limits: 2048 for drive, 4096 for connection/settings/tools.
    let drive_big = post_json(
        &state,
        &runtime,
        "/api/assistant/drive/execute",
        host,
        None,
        &json!({ "padding": "x".repeat(3000) }),
    )
    .await;
    assert_eq!(drive_big.status, 413);

    // Chunked transfer encoding exceeding drive 2048-byte limit.
    let chunk_head = format!(
        "POST /api/assistant/drive/execute HTTP/1.1\r\nHost: {host}\r\nOrigin: http://{host}\r\nConnection: close\r\n{JSON_CT}Transfer-Encoding: chunked\r\n\r\n2\r\n{{}}\r\n"
    );
    let chunk_tail = format!("800\r\n{}\r\n0\r\n\r\n", " ".repeat(2048));
    assert_eq!(wire(&state, &runtime, &chunk_head, &chunk_tail).await.status, 413);

    for path in [
        "/api/assistant/connection/proof",
        "/api/assistant/settings/execute",
        "/api/assistant/tools/execute",
    ] {
        let big = post_json(
            &state,
            &runtime,
            path,
            host,
            None,
            &json!({ "padding": "x".repeat(5000) }),
        )
        .await;
        assert_eq!(big.status, 413, "path={path}");
    }

    // Malformed JSON and non-object JSON return 400 JSON error.
    let bad_json = send_raw(
        &state,
        &runtime,
        "POST",
        "/api/assistant/settings/enable",
        host,
        &format!("Origin: http://{host}\r\n{JSON_CT}"),
        "{",
    )
    .await;
    assert_eq!(bad_json.status, 400);
    assert_eq!(bad_json.json()["ok"], false);

    let non_obj = post_json(
        &state,
        &runtime,
        "/api/assistant/tools/enable",
        host,
        None,
        &json!([]),
    )
    .await;
    assert_eq!(non_obj.status, 400);
    assert_eq!(
        non_obj.json(),
        json!({ "ok": false, "error": "Object required" })
    );

    // Unknown operations return 400 JSON error on all 4 endpoints.
    for path in [
        "/api/assistant/connection/bind",
        "/api/assistant/drive/noop",
        "/api/assistant/settings/noop",
        "/api/assistant/tools/noop",
    ] {
        let resp = post_json(&state, &runtime, path, host, None, &json!({})).await;
        assert_eq!(resp.status, 400, "path={path}");
        assert_eq!(resp.json()["error"], "Unknown operation");
    }
}

#[tokio::test]
async fn connection_proof_and_move_rebind_and_cancel_pending() {
    let tmp = TempDir::new().unwrap();
    let drive_root = tmp.path().join("runtime");
    let state = Arc::new(State::with_drive_root(
        tmp.path().join("state"),
        drive_root.clone(),
    ));
    let runtime = MockRuntime::new();

    let old_host = "10.225.84.19:7000";
    let new_host = "192.168.0.178:7000";
    let old_origin = format!("http://{old_host}");
    let new_origin = format!("http://{new_host}");

    // Enable all 3 scopes on the old origin.
    let settings_token = post_json(
        &state,
        &runtime,
        "/api/assistant/settings/enable",
        old_host,
        None,
        &json!({ "confirmed": true }),
    )
    .await
    .json()["token"]
        .as_str()
        .unwrap()
        .to_owned();
    let drive_token = post_json(
        &state,
        &runtime,
        "/api/assistant/drive/enable",
        old_host,
        None,
        &json!({ "confirmed": true }),
    )
    .await
    .json()["token"]
        .as_str()
        .unwrap()
        .to_owned();
    let tools_token = post_json(
        &state,
        &runtime,
        "/api/assistant/tools/enable",
        old_host,
        None,
        &json!({ "confirmed": true }),
    )
    .await
    .json()["token"]
        .as_str()
        .unwrap()
        .to_owned();

    // Create pending settings proposal, pending tools proposal, and pending drive request.json.
    let s_prep = post_json(
        &state,
        &runtime,
        "/api/assistant/settings/execute",
        old_host,
        Some(&settings_token),
        &json!({ "command": {
            "id": "s".repeat(43),
            "operation": "prepare",
            "name": "ShowCustomBrightness",
            "mode": "delta",
            "value": 5,
            "expires_at": unix_ms() + 20_000.0
        }}),
    )
    .await
    .json();
    let s_prop_id = s_prep["proposal_id"].as_str().unwrap().to_owned();

    let t_prep = post_json(
        &state,
        &runtime,
        "/api/assistant/tools/execute",
        old_host,
        Some(&tools_token),
        &json!({ "command": {
            "id": "t".repeat(43),
            "operation": "prepare",
            "action": "git_pull",
            "expires_at": unix_ms() + 20_000.0
        }}),
    )
    .await
    .json();
    let t_prop_id = t_prep["proposal_id"].as_str().unwrap().to_owned();

    let drive_req_id = "d".repeat(43);
    let drive_owner = digest(&drive_token);
    fs::create_dir_all(drive_root.join("speed")).unwrap();
    fs::write(
        drive_root.join("speed/request.json"),
        json!({ "id": drive_req_id, "owner": drive_owner, "time": monotonic() }).to_string(),
    )
    .unwrap();

    // Proof request from new origin.
    let nonce = "n".repeat(43);
    let proof_body = json!({
        "previous_origin": old_origin,
        "nonce": nonce,
        "identifiers": {
            "settings": proof_id(&digest(&settings_token)),
            "drive": proof_id(&digest(&drive_token)),
            "tools": proof_id(&digest(&tools_token)),
        }
    });
    let proof_resp = post_json(
        &state,
        &runtime,
        "/api/assistant/connection/proof",
        new_host,
        None,
        &proof_body,
    )
    .await;
    assert_eq!(proof_resp.status, 200);
    assert!(proof_resp.has_header("cache-control: no-store"));
    let proofs = proof_resp.json()["proofs"].clone();
    for (role, tok) in [
        ("settings", &settings_token),
        ("drive", &drive_token),
        ("tools", &tools_token),
    ] {
        let mut mac = Hmac::<Sha256>::new_from_slice(digest(tok).as_bytes()).unwrap();
        mac.update(format!("{nonce}\n{old_origin}\n{new_origin}").as_bytes());
        let expected = hex::encode(mac.finalize().into_bytes());
        assert_eq!(proofs[role], expected);
    }

    // Invalid partial move (wrong role token) must fail with 403 and change nothing.
    let bad_move = post_json(
        &state,
        &runtime,
        "/api/assistant/connection/move",
        new_host,
        None,
        &json!({
            "previous_origin": old_origin,
            "credentials": { "settings": settings_token, "drive": "z".repeat(43) }
        }),
    )
    .await;
    assert_eq!(bad_move.status, 403);
    assert!(!drive_root.join("speed/cancel.json").exists());

    // Valid move across all 3 scopes.
    let move_body = json!({
        "previous_origin": old_origin,
        "credentials": {
            "settings": settings_token,
            "drive": drive_token,
            "tools": tools_token,
        }
    });
    let moved = post_json(
        &state,
        &runtime,
        "/api/assistant/connection/move",
        new_host,
        None,
        &move_body,
    )
    .await;
    assert_eq!(moved.status, 200);
    assert!(moved.has_header("cache-control: no-store"));
    let mut roles: Vec<String> = moved.json()["moved"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap().to_owned())
        .collect();
    roles.sort();
    assert_eq!(roles, vec!["drive", "settings", "tools"]);

    // Pending drive request was cancelled on disk.
    let cancel: Value =
        serde_json::from_slice(&fs::read(drive_root.join("speed/cancel.json")).unwrap()).unwrap();
    assert_eq!(cancel, json!({ "id": drive_req_id }));

    // Old origin is now rejected with 403.
    let old_read = post_json(
        &state,
        &runtime,
        "/api/assistant/settings/execute",
        old_host,
        Some(&settings_token),
        &json!({ "command": {
            "id": "r".repeat(43),
            "operation": "read",
            "name": "ShowCustomBrightness",
            "expires_at": unix_ms() + 20_000.0
        }}),
    )
    .await;
    assert_eq!(old_read.status, 403);

    // New origin is authorized, AND previous pending proposals were cleared by move.
    let new_read = post_json(
        &state,
        &runtime,
        "/api/assistant/settings/execute",
        new_host,
        Some(&settings_token),
        &json!({ "command": {
            "id": "r".repeat(43),
            "operation": "read",
            "name": "ShowCustomBrightness",
            "expires_at": unix_ms() + 20_000.0
        }}),
    )
    .await;
    assert_eq!(new_read.status, 200);
    assert_eq!(new_read.json()["current"], 50);

    let stale_s_commit = post_json(
        &state,
        &runtime,
        "/api/assistant/settings/execute",
        new_host,
        Some(&settings_token),
        &json!({ "command": {
            "id": "c".repeat(43),
            "operation": "commit",
            "proposal_id": s_prop_id,
            "expires_at": unix_ms() + 20_000.0
        }}),
    )
    .await;
    assert_eq!(stale_s_commit.status, 400);

    let stale_t_commit = post_json(
        &state,
        &runtime,
        "/api/assistant/tools/execute",
        new_host,
        Some(&tools_token),
        &json!({ "command": {
            "id": "k".repeat(43),
            "operation": "commit",
            "proposal_id": t_prop_id,
            "expires_at": unix_ms() + 20_000.0
        }}),
    )
    .await;
    assert_eq!(stale_t_commit.status, 400);

    // Retrying move is idempotent; unknown role fails with 403.
    assert_eq!(
        post_json(
            &state,
            &runtime,
            "/api/assistant/connection/move",
            new_host,
            None,
            &move_body
        )
        .await
        .status,
        200
    );
    assert_eq!(
        post_json(
            &state,
            &runtime,
            "/api/assistant/connection/move",
            new_host,
            None,
            &json!({ "previous_origin": old_origin, "credentials": { "unknown": settings_token } })
        )
        .await
        .status,
        403
    );
}

#[tokio::test]
async fn drive_enable_expiry_poll_ack_gap_speeds_and_revoke() {
    let tmp = TempDir::new().unwrap();
    let drive_root = tmp.path().join("runtime");
    let state = Arc::new(State::with_drive_root(
        tmp.path().join("state"),
        drive_root.clone(),
    ));
    let runtime = MockRuntime::new();
    let host = "127.0.0.1:7000";

    // Enable requires stationary and confirmed: true.
    runtime.set_stationary(false);
    assert_eq!(
        post_json(
            &state,
            &runtime,
            "/api/assistant/drive/enable",
            host,
            None,
            &json!({ "confirmed": true })
        )
        .await
        .status,
        400
    );
    runtime.set_stationary(true);
    assert_eq!(
        post_json(
            &state,
            &runtime,
            "/api/assistant/drive/enable",
            host,
            None,
            &json!({ "confirmed": false })
        )
        .await
        .status,
        400
    );
    let enabled = post_json(
        &state,
        &runtime,
        "/api/assistant/drive/enable",
        host,
        None,
        &json!({ "confirmed": true }),
    )
    .await;
    assert_eq!(enabled.status, 200);
    assert!(enabled.has_header("cache-control: no-store"));
    let token = enabled.json()["token"].as_str().unwrap().to_owned();

    // Auth and expiry checks before touching request.json.
    let cmd = json!({
        "id": "a".repeat(43),
        "operation": "execute",
        "action": "speed_set",
        "value": 100,
        "expires_at": unix_ms() + 4000.0
    });
    assert_eq!(
        post_json(
            &state,
            &runtime,
            "/api/assistant/drive/execute",
            host,
            Some("wrong"),
            &json!({ "command": cmd })
        )
        .await
        .status,
        403
    );
    for bad_expiry in [json!(1), json!(true), json!(unix_ms() + 6000.0)] {
        let mut expired = cmd.clone();
        expired["expires_at"] = bad_expiry;
        assert_eq!(
            post_json(
                &state,
                &runtime,
                "/api/assistant/drive/execute",
                host,
                Some(&token),
                &json!({ "command": expired })
            )
            .await
            .status,
            400
        );
    }
    assert!(!drive_root.join("speed/request.json").exists());

    // Initial grant is parked-only; execution works while driving.
    runtime.set_stationary(false);
    let waiting = post_json(
        &state,
        &runtime,
        "/api/assistant/drive/execute",
        host,
        Some(&token),
        &json!({ "command": cmd }),
    )
    .await;
    assert_eq!(waiting.status, 200);
    assert_eq!(waiting.json()["status"], "waiting");
    let sent = fs::read_to_string(drive_root.join("speed/request.json")).unwrap();

    // Once result.json is written, duplicate execute returns the result without rewriting request.json.
    fs::write(
        drive_root.join("speed/result.json"),
        json!({
            "id": "a".repeat(43),
            "status": "rejected",
            "reason": "cruise_inactive",
            "time": monotonic()
        })
        .to_string(),
    )
    .unwrap();
    let ready = post_json(
        &state,
        &runtime,
        "/api/assistant/drive/execute",
        host,
        Some(&token),
        &json!({ "command": cmd }),
    )
    .await;
    assert_eq!(ready.status, 200);
    assert_eq!(ready.json()["status"], "rejected");
    assert_eq!(
        fs::read_to_string(drive_root.join("speed/request.json")).unwrap(),
        sent
    );

    // 4-tick ack poll picks up an asynchronous controller acknowledgement for gap_set with unit.
    let gap_id = "g".repeat(43);
    let gap_cmd = json!({
        "id": gap_id,
        "operation": "execute",
        "action": "gap_set",
        "value": 3,
        "expires_at": unix_ms() + 4000.0
    });
    let request_path = drive_root.join("speed/request.json");
    let result_path = drive_root.join("speed/result.json");
    let ack_id = gap_id.clone();
    let writer = tokio::spawn(async move {
        for _ in 0..200 {
            if fs::read_to_string(&request_path)
                .ok()
                .is_some_and(|raw| raw.contains(&ack_id))
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
        fs::write(
            result_path,
            json!({
                "id": ack_id,
                "status": "applied",
                "previous": 1,
                "current": 3,
                "unit": "gap_level",
                "time": monotonic()
            })
            .to_string(),
        )
        .unwrap();
    });
    let acked = post_json(
        &state,
        &runtime,
        "/api/assistant/drive/execute",
        host,
        Some(&token),
        &json!({ "command": gap_cmd }),
    )
    .await;
    writer.await.unwrap();
    assert_eq!(acked.status, 200);
    assert_eq!(acked.json()["status"], "applied");
    assert_eq!(acked.json()["unit"], "gap_level");
    assert_eq!(acked.json()["previous"], 1);
    assert_eq!(acked.json()["current"], 3);

    // Invalid gap_set and gap_max value rejections.
    for (action, value) in [
        ("gap_set", json!(0)),
        ("gap_set", json!(5)),
        ("gap_set", json!(1.5)),
        ("gap_max", json!(2)),
    ] {
        let resp = post_json(
            &state,
            &runtime,
            "/api/assistant/drive/execute",
            host,
            Some(&token),
            &json!({ "command": {
                "id": "z".repeat(43),
                "operation": "execute",
                "action": action,
                "value": value,
                "expires_at": unix_ms() + 4000.0
            }}),
        )
        .await;
        assert_eq!(resp.status, 400, "action={action} value={value}");
    }

    // Speeds endpoint auth and reading.
    assert_eq!(
        post_json(
            &state,
            &runtime,
            "/api/assistant/drive/speeds",
            host,
            Some("invalid"),
            &json!({})
        )
        .await
        .status,
        403
    );
    let unavailable = post_json(
        &state,
        &runtime,
        "/api/assistant/drive/speeds",
        host,
        Some(&token),
        &json!({}),
    )
    .await;
    assert_eq!(unavailable.status, 200);
    assert_eq!(
        unavailable.json(),
        json!({ "ok": true, "status": "unavailable", "reason": "no_fresh_data" })
    );
    *runtime.speeds.lock().unwrap() = json!({
        "status": "ok",
        "vehicle_speed_kph": 64.8,
        "set_speed_kph": 60.0,
        "sample_age_ms": 12
    });
    let live_speed = post_json(
        &state,
        &runtime,
        "/api/assistant/drive/speeds",
        host,
        Some(&token),
        &json!({}),
    )
    .await;
    assert_eq!(live_speed.status, 200);
    assert_eq!(live_speed.json()["vehicle_speed_kph"], 64.8);
    assert_eq!(live_speed.json()["set_speed_kph"], 60.0);

    // Disable revokes token for both execute and speeds.
    let disabled = post_json(
        &state,
        &runtime,
        "/api/assistant/drive/disable",
        host,
        Some(&token),
        &json!({}),
    )
    .await;
    assert_eq!(disabled.status, 200);
    assert_eq!(disabled.json(), json!({ "ok": true, "revoked": true }));
    assert_eq!(
        post_json(
            &state,
            &runtime,
            "/api/assistant/drive/execute",
            host,
            Some(&token),
            &json!({ "command": cmd })
        )
        .await
        .status,
        403
    );
    assert_eq!(
        post_json(
            &state,
            &runtime,
            "/api/assistant/drive/speeds",
            host,
            Some(&token),
            &json!({})
        )
        .await
        .status,
        403
    );
}

#[test]
fn format_speeds_enforces_fresh_can_valid_and_unset_target() {
    let now_s = 100.0;
    let base = CarStateSample {
        valid: true,
        alive: true,
        log_mono_time_ns: 99_950_000_000,
        can_valid: true,
        v_ego: 18.0,
        v_cruise: 60.0,
    };
    let ok = format_speeds(Some(&base), now_s);
    assert_eq!(ok["status"], "ok");
    assert_eq!(ok["vehicle_speed_kph"], 64.8);
    assert_eq!(ok["set_speed_kph"], 60.0);
    assert_eq!(ok["sample_age_ms"], 50);

    let unset = format_speeds(
        Some(&CarStateSample {
            v_ego: 0.0,
            v_cruise: 255.0,
            ..base
        }),
        now_s,
    );
    assert_eq!(unset["vehicle_speed_kph"], 0.0);
    assert!(unset["set_speed_kph"].is_null());

    assert_eq!(format_speeds(None, now_s)["status"], "unavailable");
    assert_eq!(
        format_speeds(Some(&CarStateSample { can_valid: false, ..base }), now_s)["status"],
        "unavailable"
    );
    assert_eq!(
        format_speeds(
            Some(&CarStateSample {
                log_mono_time_ns: 98_000_000_000,
                ..base
            }),
            now_s
        )["status"],
        "unavailable"
    );
    assert_eq!(
        format_speeds(
            Some(&CarStateSample {
                log_mono_time_ns: 102_000_000_000,
                ..base
            }),
            now_s
        )["status"],
        "unavailable"
    );
    assert_eq!(
        format_speeds(Some(&CarStateSample { valid: false, ..base }), now_s)["status"],
        "unavailable"
    );
    assert_eq!(
        format_speeds(Some(&CarStateSample { alive: false, ..base }), now_s)["status"],
        "unavailable"
    );

    let nan_ego = format_speeds(
        Some(&CarStateSample {
            v_ego: f64::NAN,
            v_cruise: 60.0,
            ..base
        }),
        now_s,
    );
    assert!(nan_ego["vehicle_speed_kph"].is_null());
    assert_eq!(nan_ego["set_speed_kph"], 60.0);

    let inf_cruise = format_speeds(
        Some(&CarStateSample {
            v_ego: 18.0,
            v_cruise: f64::INFINITY,
            ..base
        }),
        now_s,
    );
    assert_eq!(inf_cruise["vehicle_speed_kph"], 64.8);
    assert!(inf_cruise["set_speed_kph"].is_null());

    assert_eq!(
        format_speeds(
            Some(&CarStateSample {
                v_ego: f64::NAN,
                v_cruise: f64::INFINITY,
                ..base
            }),
            now_s
        )["status"],
        "unavailable"
    );
}

#[tokio::test]
async fn settings_prepare_commit_cancel_expiry_and_revoke() {
    let tmp = TempDir::new().unwrap();
    let state = Arc::new(State::with_drive_root(
        tmp.path().join("state"),
        tmp.path().join("runtime"),
    ));
    let runtime = MockRuntime::new();
    let host = "127.0.0.1:7000";

    assert_eq!(
        post_json(
            &state,
            &runtime,
            "/api/assistant/settings/enable",
            host,
            None,
            &json!({ "confirmed": false })
        )
        .await
        .status,
        400
    );
    let token = post_json(
        &state,
        &runtime,
        "/api/assistant/settings/enable",
        host,
        None,
        &json!({ "confirmed": true }),
    )
    .await
    .json()["token"]
        .as_str()
        .unwrap()
        .to_owned();

    // Expired command fails without writing.
    let stale = post_json(
        &state,
        &runtime,
        "/api/assistant/settings/execute",
        host,
        Some(&token),
        &json!({ "command": {
            "id": "r".repeat(43),
            "operation": "read",
            "name": "ShowCustomBrightness",
            "expires_at": unix_ms() - 1.0
        }}),
    )
    .await;
    assert_eq!(stale.status, 400);

    // Prepare 10% increase (50 -> 55).
    let prep = post_json(
        &state,
        &runtime,
        "/api/assistant/settings/execute",
        host,
        Some(&token),
        &json!({ "command": {
            "id": "p".repeat(43),
            "operation": "prepare",
            "name": "ShowCustomBrightness",
            "mode": "percent",
            "value": 10,
            "expires_at": unix_ms() + 20_000.0
        }}),
    )
    .await;
    assert_eq!(prep.status, 200);
    assert!(prep.has_header("cache-control: no-store"));
    let prep_json = prep.json();
    assert_eq!(prep_json["status"], "prepared");
    assert_eq!(prep_json["proposed"], 55);
    assert!(runtime.device.lock().unwrap().writes.is_empty());

    // Commit applies, verifies readback, records history, and deduplicates by id.
    let commit_body = json!({ "command": {
        "id": "c".repeat(43),
        "operation": "commit",
        "proposal_id": prep_json["proposal_id"],
        "expires_at": unix_ms() + 20_000.0
    }});
    let committed = post_json(
        &state,
        &runtime,
        "/api/assistant/settings/execute",
        host,
        Some(&token),
        &commit_body,
    )
    .await;
    assert_eq!(committed.status, 200);
    assert_eq!(committed.json()["status"], "applied");
    assert_eq!(committed.json()["current"], 55);
    let duplicate = post_json(
        &state,
        &runtime,
        "/api/assistant/settings/execute",
        host,
        Some(&token),
        &commit_body,
    )
    .await;
    assert_eq!(duplicate.json(), committed.json());
    assert_eq!(
        runtime.device.lock().unwrap().writes,
        vec![("ShowCustomBrightness".into(), 55)]
    );
    assert_eq!(
        runtime.device.lock().unwrap().history,
        vec![("ShowCustomBrightness".into(), 50, 55)]
    );

    // Cancel invalidates a pending proposal.
    let cancel_prep = post_json(
        &state,
        &runtime,
        "/api/assistant/settings/execute",
        host,
        Some(&token),
        &json!({ "command": {
            "id": "1".repeat(43),
            "operation": "prepare",
            "name": "ShowCustomBrightness",
            "mode": "absolute",
            "value": 60,
            "expires_at": unix_ms() + 20_000.0
        }}),
    )
    .await
    .json();
    let cancelled = post_json(
        &state,
        &runtime,
        "/api/assistant/settings/execute",
        host,
        Some(&token),
        &json!({ "command": {
            "id": "2".repeat(43),
            "operation": "cancel",
            "expires_at": unix_ms() + 20_000.0
        }}),
    )
    .await;
    assert_eq!(cancelled.status, 200);
    assert_eq!(cancelled.json()["status"], "cancelled");
    assert_eq!(
        post_json(
            &state,
            &runtime,
            "/api/assistant/settings/execute",
            host,
            Some(&token),
            &json!({ "command": {
                "id": "3".repeat(43),
                "operation": "commit",
                "proposal_id": cancel_prep["proposal_id"],
                "expires_at": unix_ms() + 20_000.0
            }})
        )
        .await
        .status,
        400
    );

    // Bad readback fails with 400 and caches failed result without replaying write.
    let rb_prep = post_json(
        &state,
        &runtime,
        "/api/assistant/settings/execute",
        host,
        Some(&token),
        &json!({ "command": {
            "id": "4".repeat(43),
            "operation": "prepare",
            "name": "ShowCustomBrightness",
            "mode": "absolute",
            "value": 70,
            "expires_at": unix_ms() + 20_000.0
        }}),
    )
    .await
    .json();
    runtime.device.lock().unwrap().readback_override = Some(55);
    let rb_commit = json!({ "command": {
        "id": "5".repeat(43),
        "operation": "commit",
        "proposal_id": rb_prep["proposal_id"],
        "expires_at": unix_ms() + 20_000.0
    }});
    let rb_first = post_json(
        &state,
        &runtime,
        "/api/assistant/settings/execute",
        host,
        Some(&token),
        &rb_commit,
    )
    .await;
    assert_eq!(rb_first.status, 400);
    let rb_retry = post_json(
        &state,
        &runtime,
        "/api/assistant/settings/execute",
        host,
        Some(&token),
        &rb_commit,
    )
    .await;
    assert_eq!(rb_retry.status, 200);
    assert_eq!(rb_retry.json()["status"], "failed");
    assert_eq!(runtime.device.lock().unwrap().writes.len(), 2);

    // Disable revokes permission.
    assert_eq!(
        post_json(
            &state,
            &runtime,
            "/api/assistant/settings/disable",
            host,
            Some(&token),
            &json!({})
        )
        .await
        .status,
        200
    );
    assert_eq!(
        post_json(
            &state,
            &runtime,
            "/api/assistant/settings/execute",
            host,
            Some(&token),
            &json!({ "command": {
                "id": "x".repeat(43),
                "operation": "read",
                "name": "ShowCustomBrightness",
                "expires_at": unix_ms() + 20_000.0
            }})
        )
        .await
        .status,
        403
    );
}

#[tokio::test]
async fn tools_enable_expiry_confirmation_record_status_and_revoke() {
    let tmp = TempDir::new().unwrap();
    let state = Arc::new(State::with_drive_root(
        tmp.path().join("state"),
        tmp.path().join("runtime"),
    ));
    let runtime = MockRuntime::new();
    let host = "127.0.0.1:7000";

    assert_eq!(
        post_json(
            &state,
            &runtime,
            "/api/assistant/tools/enable",
            host,
            None,
            &json!({ "confirmed": false })
        )
        .await
        .status,
        400
    );
    let token = post_json(
        &state,
        &runtime,
        "/api/assistant/tools/enable",
        host,
        None,
        &json!({ "confirmed": true }),
    )
    .await
    .json()["token"]
        .as_str()
        .unwrap()
        .to_owned();

    // Expiry bounds reject bool, 0, and >30s future.
    for expiry in [json!(true), json!(0), json!(unix_ms() + 60_000.0)] {
        let resp = post_json(
            &state,
            &runtime,
            "/api/assistant/tools/execute",
            host,
            Some(&token),
            &json!({ "command": {
                "id": "p".repeat(43),
                "operation": "prepare",
                "action": "git_pull",
                "expires_at": expiry
            }}),
        )
        .await;
        assert_eq!(resp.status, 400, "expiry={expiry}");
    }

    // Prepare + commit + idempotent retry + private status.
    let prepared = post_json(
        &state,
        &runtime,
        "/api/assistant/tools/execute",
        host,
        Some(&token),
        &json!({ "command": {
            "id": "p".repeat(43),
            "operation": "prepare",
            "action": "git_pull",
            "expires_at": unix_ms() + 20_000.0
        }}),
    )
    .await
    .json();
    assert_eq!(prepared["status"], "prepared");
    assert!(runtime.jobs.lock().unwrap().starts.is_empty());

    let commit_body = json!({ "command": {
        "id": "c".repeat(43),
        "operation": "commit",
        "proposal_id": prepared["proposal_id"],
        "expires_at": unix_ms() + 20_000.0
    }});
    let started = post_json(
        &state,
        &runtime,
        "/api/assistant/tools/execute",
        host,
        Some(&token),
        &commit_body,
    )
    .await
    .json();
    assert_eq!(started["status"], "running");
    assert_eq!(
        runtime.jobs.lock().unwrap().starts,
        vec![json!({ "action": "git_pull" })]
    );
    let retry = post_json(
        &state,
        &runtime,
        "/api/assistant/tools/execute",
        host,
        Some(&token),
        &commit_body,
    )
    .await
    .json();
    assert_eq!(retry, started);
    assert_eq!(runtime.jobs.lock().unwrap().starts.len(), 1);

    let job_id = started["job_id"].as_str().unwrap().to_owned();
    runtime.jobs.lock().unwrap().jobs.insert(
        job_id.clone(),
        json!({ "status": "done", "result": { "ok": true, "out": "SECRET LOG" }, "log": "SECRET" }),
    );
    let done = post_json(
        &state,
        &runtime,
        "/api/assistant/tools/execute",
        host,
        Some(&token),
        &json!({ "command": {
            "id": "s".repeat(43),
            "operation": "status",
            "job_id": job_id,
            "expires_at": unix_ms() + 20_000.0
        }}),
    )
    .await
    .json();
    assert_eq!(
        done,
        json!({ "ok": true, "status": "completed", "action": "git_pull", "job_id": job_id })
    );

    // Record toggle works while moving (not stationary).
    runtime.set_stationary(false);
    let rec_prep = post_json(
        &state,
        &runtime,
        "/api/assistant/tools/execute",
        host,
        Some(&token),
        &json!({ "command": {
            "id": "1".repeat(43),
            "operation": "prepare",
            "action": "record_start",
            "expires_at": unix_ms() + 20_000.0
        }}),
    )
    .await
    .json();
    let rec_commit = post_json(
        &state,
        &runtime,
        "/api/assistant/tools/execute",
        host,
        Some(&token),
        &json!({ "command": {
            "id": "2".repeat(43),
            "operation": "commit",
            "proposal_id": rec_prep["proposal_id"],
            "expires_at": unix_ms() + 20_000.0
        }}),
    )
    .await
    .json();
    assert_eq!(rec_commit["status"], "requested");
    assert_eq!(runtime.jobs.lock().unwrap().records, vec![true]);

    // Panel open.
    let panel = post_json(
        &state,
        &runtime,
        "/api/assistant/tools/execute",
        host,
        Some(&token),
        &json!({ "command": {
            "id": "3".repeat(43),
            "operation": "open",
            "action": "tools",
            "expires_at": unix_ms() + 20_000.0
        }}),
    )
    .await
    .json();
    assert_eq!(panel["status"], "open_requested");

    // Disable revokes permission.
    assert_eq!(
        post_json(
            &state,
            &runtime,
            "/api/assistant/tools/disable",
            host,
            Some(&token),
            &json!({})
        )
        .await
        .status,
        200
    );
    assert_eq!(
        post_json(
            &state,
            &runtime,
            "/api/assistant/tools/execute",
            host,
            Some(&token),
            &commit_body
        )
        .await
        .status,
        403
    );
}

#[tokio::test]
async fn application_adapters_and_http_routes_dispatch() {
    let tmp = TempDir::new().unwrap();
    let settings_file = tmp.path().join("settings.json");
    fs::write(
        &settings_file,
        json!({
            "params": [{
                "name": "ShowCustomBrightness",
                "title": "Brightness",
                "min": 0,
                "max": 100,
                "unit": 1,
                "default": 50
            }]
        })
        .to_string(),
    )
    .unwrap();

    let config = Config::at(tmp.path(), &tmp.path().join("data"), &settings_file);
    let params = Params::open(&tmp.path().join("params"), "d").unwrap();
    let app = Application::new(config.clone(), Backend::native(params.clone(), config.state));

    // AppDevice: missing value is None (not catalog default), write + readback + history append work.
    let device = AppDevice::new(&app);
    assert!(device.catalog().unwrap().contains_key("ShowCustomBrightness"));
    assert_eq!(device.read("ShowCustomBrightness").unwrap(), None);
    device.write("ShowCustomBrightness", 75).unwrap();
    assert_eq!(device.read("ShowCustomBrightness").unwrap(), Some(75));
    device.record("ShowCustomBrightness", 50, 75);
    let history_log = fs::read_to_string(&app.history.paths.log).unwrap();
    assert!(history_log.contains("\"voice_assistant\""));
    assert!(history_log.contains("\"ShowCustomBrightness\""));

    // AppJobs: ScreenRecord write/readback and delete-error log override.
    let jobs = AppJobs::new(&app);
    assert!(!jobs.running());
    jobs.record(true).unwrap();
    assert!(params.get_bool("ScreenRecord").unwrap());
    jobs.record(false).unwrap();
    assert!(!params.get_bool("ScreenRecord").unwrap());

    let tools_store = &app.tools.as_ref().unwrap().jobs;
    let job_id = tools_store
        .create(
            CarrotValue::text("delete_all_videos"),
            CarrotValue::object([]),
            None,
        )
        .unwrap();
    assert!(jobs.running());
    tools_store
        .append(&job_id, &CarrotValue::text("delete error: permission denied"))
        .unwrap();
    tools_store
        .finish(
            &job_id,
            true,
            CarrotValue::object([("ok", CarrotValue::Bool(true))]),
        )
        .unwrap();
    assert!(!jobs.running());
    assert_eq!(jobs.snapshot(&job_id), Some(json!({ "status": "failed" })));

    // Bluetooth stationary adapter reflects fresh vs stale status.json.
    let bt_dir = tmp.path().join("bt");
    fs::create_dir_all(&bt_dir).unwrap();
    let bt = crate::bluetooth_http::Service::at(
        bt_dir.join("config.json"),
        bt_dir.clone(),
        "/bin/true".into(),
        None,
        Some(100.0),
    );
    assert!(!bt.stationary());
    fs::write(
        bt_dir.join("status.json"),
        json!({ "time": 99.5, "stationary": true }).to_string(),
    )
    .unwrap();
    assert!(bt.stationary());
    fs::write(
        bt_dir.join("status.json"),
        json!({ "time": 97.0, "stationary": true }).to_string(),
    )
    .unwrap();
    assert!(!bt.stationary());

    // Full http_routes::dispatch round-trip for /api/assistant/connection/proof.
    let (_sound_stop, sound_rx) =
        tokio::sync::watch::channel(crate::web_sound::Shutdown::Running);
    let (sound, _launches) = crate::web_sound_http::Sessions::channel(sound_rx);
    let (mut client, server) = tokio::io::duplex(64 * 1024);
    let app_clone = Arc::clone(&app);
    let serve = service_fn(move |req| {
        let app = Arc::clone(&app_clone);
        let sound = sound.clone();
        async move {
            crate::http_routes::dispatch(crate::http::decode_request(req), app, sound).await
        }
    });
    let connection = http1::Builder::new().serve_connection(TokioIo::new(server), serve);
    let body = json!({
        "previous_origin": "http://10.225.84.19:7000",
        "nonce": "n".repeat(43),
        "identifiers": {}
    })
    .to_string();
    let raw_req = format!(
        "POST /api/assistant/connection/proof HTTP/1.1\r\nHost: 192.168.0.178:7000\r\nOrigin: http://192.168.0.178:7000\r\nConnection: close\r\n{JSON_CT}Content-Length: {}\r\n\r\n{body}",
        body.len()
    );
    let exchange = async {
        client.write_all(raw_req.as_bytes()).await.unwrap();
        let mut raw = String::new();
        client.read_to_string(&mut raw).await.unwrap();
        raw
    };
    let (served, raw_resp) = tokio::join!(connection, exchange);
    served.unwrap();
    let (headers, resp_body) = raw_resp.split_once("\r\n\r\n").unwrap();
    assert_eq!(&headers[9..12], "200");
    let payload: Value = serde_json::from_str(resp_body).unwrap();
    assert_eq!(payload, json!({ "ok": true, "proofs": {} }));
}
