//! Same-origin HTTP endpoints for the voice-assistant bridge.
//! Port of `openpilot/selfdrive/ssikssik/server/features/assistant_{connection,drive,settings,tools}.py`.
use super::{
    adapters::{self, AppDevice, AppJobs},
    permissions::{invalid, Fault, Permissions},
    services::{move_grants, proof, Device, Drive, Jobs, Settings, Tools, ROOT},
};
use crate::{
    http::{Application, Body, RequestBody},
    http_response::{parser_response, response, text},
    request_body::DecodeFailure,
    Error,
};
use http_body_util::BodyExt;
use hyper::{header, Method, Request, Response, StatusCode};
use serde_json::{json, Map, Value};
use std::{
    collections::BTreeMap,
    future::Future,
    path::PathBuf,
    pin::Pin,
    sync::{Arc, Mutex, MutexGuard},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

const CONNECTION_BODY_LIMIT: usize = 4096;
const DRIVE_BODY_LIMIT: usize = 2048;
const SETTINGS_BODY_LIMIT: usize = 4096;
const TOOLS_BODY_LIMIT: usize = 4096;

const DRIVE_EXPIRY_MAX_MS: f64 = 5000.0;
const SETTINGS_EXPIRY_MAX_MS: f64 = 30000.0;
const TOOLS_EXPIRY_MAX_MS: f64 = 30000.0;

const DRIVE_POLL_ATTEMPTS: usize = 4;
const DRIVE_POLL_INTERVAL: Duration = Duration::from_millis(50);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Route<'a> {
    Connection(&'a str),
    Drive(&'a str),
    Settings(&'a str),
    Tools(&'a str),
}

fn operation<'a>(path: &'a str, prefix: &str) -> Option<&'a str> {
    path.strip_prefix(prefix)
        .filter(|op| !op.is_empty() && !op.contains('/'))
}

pub fn route(path: &str) -> Option<Route<'_>> {
    if let Some(op) = operation(path, "/api/assistant/connection/") {
        return Some(Route::Connection(op));
    }
    if let Some(op) = operation(path, "/api/assistant/drive/") {
        return Some(Route::Drive(op));
    }
    if let Some(op) = operation(path, "/api/assistant/settings/") {
        return Some(Route::Settings(op));
    }
    if let Some(op) = operation(path, "/api/assistant/tools/") {
        return Some(Route::Tools(op));
    }
    None
}

pub fn matches(path: &str) -> bool {
    route(path).is_some()
}

struct Stores {
    state_dir: PathBuf,
    drive_root: PathBuf,
    settings: Option<Settings>,
    drive: Option<Drive>,
    tools: Option<Tools>,
}

impl Stores {
    fn settings(&mut self) -> Result<&mut Settings, Fault> {
        if self.settings.is_none() {
            let path = self.state_dir.join("assistant_grants.json");
            self.settings = Some(Settings::new(&path)?);
        }
        self.settings
            .as_mut()
            .ok_or_else(|| invalid("Assistant settings unavailable"))
    }

    fn drive(&mut self) -> Result<&mut Drive, Fault> {
        if self.drive.is_none() {
            let path = self.state_dir.join("assistant_drive_grants.json");
            self.drive = Some(Drive::with_root(&path, self.drive_root.clone())?);
        }
        self.drive
            .as_mut()
            .ok_or_else(|| invalid("Assistant drive unavailable"))
    }

    fn tools(&mut self) -> Result<&mut Tools, Fault> {
        if self.tools.is_none() {
            let path = self.state_dir.join("assistant_tools_grants.json");
            self.tools = Some(Tools::new(&path)?);
        }
        self.tools
            .as_mut()
            .ok_or_else(|| invalid("Assistant tools unavailable"))
    }

    fn ensure_all(&mut self) -> Result<(), Fault> {
        let _ = self.settings()?;
        let _ = self.drive()?;
        let _ = self.tools()?;
        Ok(())
    }

    fn permissions_map(&self) -> BTreeMap<&'static str, &Permissions> {
        let mut map = BTreeMap::new();
        if let Some(settings) = &self.settings {
            map.insert("settings", &settings.permissions);
        }
        if let Some(drive) = &self.drive {
            map.insert("drive", &drive.permissions);
        }
        if let Some(tools) = &self.tools {
            map.insert("tools", &tools.permissions);
        }
        map
    }

    fn permissions_map_mut(&mut self) -> BTreeMap<&'static str, &mut Permissions> {
        let mut map = BTreeMap::new();
        if let Some(settings) = &mut self.settings {
            map.insert("settings", &mut settings.permissions);
        }
        if let Some(drive) = &mut self.drive {
            map.insert("drive", &mut drive.permissions);
        }
        if let Some(tools) = &mut self.tools {
            map.insert("tools", &mut tools.permissions);
        }
        map
    }

    fn cancel_owner(&mut self, role: &str, owner: &str) {
        match role {
            "settings" => {
                if let Some(settings) = &mut self.settings {
                    settings.cancel_owner(owner);
                }
            }
            "tools" => {
                if let Some(tools) = &mut self.tools {
                    tools.cancel_owner(owner);
                }
            }
            "drive" => {
                let root = self
                    .drive
                    .as_ref()
                    .map_or(self.drive_root.as_path(), Drive::root);
                Drive::cancel_owned(root, owner);
            }
            _ => {}
        }
    }
}

/// Persistent lazy-loaded permission stores and active proposal/result caches.
pub struct State {
    stores: Mutex<Stores>,
}

impl State {
    pub fn new(state_dir: PathBuf) -> Self {
        Self::with_drive_root(state_dir, PathBuf::from(ROOT))
    }

    pub fn with_drive_root(state_dir: PathBuf, drive_root: PathBuf) -> Self {
        Self {
            stores: Mutex::new(Stores {
                state_dir,
                drive_root,
                settings: None,
                drive: None,
                tools: None,
            }),
        }
    }

    fn lock(&self) -> Result<MutexGuard<'_, Stores>, Fault> {
        self.stores
            .lock()
            .map_err(|_| invalid("Assistant state lock poisoned"))
    }
}

pub(super) trait Runtime: Send + Sync {
    fn stationary(&self) -> bool;
    fn device(&self) -> Box<dyn Device + '_>;
    fn jobs(&self) -> Box<dyn Jobs + '_>;
    fn speeds(&self) -> Pin<Box<dyn Future<Output = Value> + Send + '_>>;
    fn unix_ms(&self) -> f64 {
        unix_ms_now()
    }
    fn drive_poll_interval(&self) -> Duration {
        DRIVE_POLL_INTERVAL
    }
}

struct AppRuntime {
    app: Arc<Application>,
}

impl Runtime for AppRuntime {
    fn stationary(&self) -> bool {
        adapters::stationary(&self.app)
    }

    fn device(&self) -> Box<dyn Device + '_> {
        Box::new(AppDevice::new(&self.app))
    }

    fn jobs(&self) -> Box<dyn Jobs + '_> {
        Box::new(AppJobs::new(&self.app))
    }

    fn speeds(&self) -> Pin<Box<dyn Future<Output = Value> + Send + '_>> {
        Box::pin(async move { adapters::read_speeds(&self.app).await })
    }
}

fn unix_ms_now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64()
        * 1000.0
}

fn same_origin<T>(request: &Request<T>) -> Result<String, &'static str> {
    if request
        .headers()
        .get_all("sec-fetch-site")
        .iter()
        .any(|value| value.as_bytes().eq_ignore_ascii_case(b"cross-site"))
    {
        return Err("Same-origin requests only");
    }
    let mut origins = request.headers().get_all(header::ORIGIN).iter();
    let Some(origin) = origins.next().and_then(|value| value.to_str().ok()) else {
        return Err("Same-origin requests only");
    };
    if origins.next().is_some() {
        return Err("Same-origin requests only");
    }
    let host = request
        .headers()
        .get(header::HOST)
        .and_then(|value| value.to_str().ok())
        .or_else(|| request.uri().authority().map(hyper::http::uri::Authority::as_str))
        .filter(|host| !host.is_empty())
        .ok_or("Same-origin requests only")?;
    let scheme = request.uri().scheme_str().unwrap_or("http");
    let expected = format!("{scheme}://{host}");
    if origin != expected {
        return Err("Same-origin requests only");
    }
    Ok(origin.to_owned())
}

fn check_content_type<T>(request: &Request<T>) -> Result<(), &'static str> {
    let media_type = request
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("")
        .split(';')
        .next()
        .unwrap_or("")
        .trim();
    if media_type.eq_ignore_ascii_case("application/json") {
        Ok(())
    } else {
        Err("JSON required")
    }
}

fn bearer_token<T>(request: &Request<T>) -> String {
    let raw = request
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("");
    raw.strip_prefix("Bearer ").unwrap_or(raw).to_owned()
}

fn too_large_message(limit: usize, actual: usize) -> String {
    format!("Maximum request body size {limit} exceeded, actual body size {actual}")
}

enum BodyError {
    TooLarge(usize),
    Decode(DecodeFailure),
}

async fn read_body(mut body: RequestBody, limit: usize) -> Result<Vec<u8>, BodyError> {
    let cap = limit + 1;
    let mut bytes = Vec::new();
    while let Some(frame) = body.frame().await {
        let frame = frame.map_err(BodyError::Decode)?;
        if let Ok(data) = frame.into_data() {
            let count = data.len().min(cap - bytes.len());
            bytes.extend_from_slice(&data[..count]);
            if bytes.len() > limit {
                return Err(BodyError::TooLarge(bytes.len()));
            }
        }
    }
    Ok(bytes)
}

fn json_reply(status: StatusCode, payload: &Value, cache_no_store: bool) -> Response<Body> {
    let bytes = match serde_json::to_vec(payload) {
        Ok(bytes) => bytes,
        Err(error) => return text(StatusCode::INTERNAL_SERVER_ERROR, &error.to_string(), false),
    };
    let mut reply = response(status, bytes, "application/json; charset=utf-8", false);
    if cache_no_store {
        reply.headers_mut().insert(
            header::CACHE_CONTROL,
            header::HeaderValue::from_static("no-store"),
        );
    }
    reply
}

fn ok_reply(result: Value) -> Response<Body> {
    let mut map = match result {
        Value::Object(map) => map,
        _ => Map::new(),
    };
    map.insert("ok".into(), Value::Bool(true));
    json_reply(StatusCode::OK, &Value::Object(map), true)
}

fn fault_reply(fault: Fault) -> Response<Body> {
    let (status, message) = match fault {
        Fault::Permission(msg) => (StatusCode::FORBIDDEN, msg),
        Fault::Invalid(msg) => (StatusCode::BAD_REQUEST, msg),
    };
    json_reply(status, &json!({ "ok": false, "error": message }), false)
}

fn check_expiry(
    command: &Map<String, Value>,
    now_ms: f64,
    max_ms: f64,
    message: &str,
) -> Result<(), Fault> {
    let expiry = match command.get("expires_at") {
        Some(Value::Number(number)) => number.as_f64(),
        _ => None,
    };
    let valid = expiry.filter(|value| value.is_finite()).is_some_and(|value| {
        let remaining = value - now_ms;
        remaining > 0.0 && remaining <= max_ms
    });
    if valid {
        Ok(())
    } else {
        Err(invalid(message))
    }
}

fn handle_connection(
    state: &State,
    origin: &str,
    operation: &str,
    body: &Map<String, Value>,
) -> Result<Value, Fault> {
    let mut stores = state.lock()?;
    stores.ensure_all()?;
    match operation {
        "proof" => {
            let map = stores.permissions_map();
            proof(
                &map,
                origin,
                body.get("previous_origin").unwrap_or(&Value::Null),
                body.get("nonce").unwrap_or(&Value::Null),
                body.get("identifiers").unwrap_or(&Value::Null),
            )
        }
        "move" => {
            let (moved, cancelled) = {
                let mut map = stores.permissions_map_mut();
                move_grants(
                    &mut map,
                    origin,
                    body.get("previous_origin").unwrap_or(&Value::Null),
                    body.get("credentials").unwrap_or(&Value::Null),
                )?
            };
            for (role, owner) in cancelled {
                stores.cancel_owner(&role, &owner);
            }
            Ok(json!({ "moved": moved }))
        }
        _ => Err(invalid("Unknown operation")),
    }
}

async fn handle_drive(
    state: &State,
    runtime: &dyn Runtime,
    origin: &str,
    token: &str,
    operation: &str,
    body: &Map<String, Value>,
) -> Result<Value, Fault> {
    match operation {
        "enable" => {
            if body.get("confirmed") != Some(&Value::Bool(true)) {
                return Err(invalid("Explicit driving permission required"));
            }
            let stationary = runtime.stationary();
            let mut stores = state.lock()?;
            let issued = stores.drive()?.permissions.enable(origin, stationary)?;
            Ok(json!({ "token": issued }))
        }
        "disable" => {
            let mut stores = state.lock()?;
            stores.drive()?.revoke(token, origin)?;
            Ok(json!({ "revoked": true }))
        }
        "speeds" => {
            {
                let mut stores = state.lock()?;
                stores.drive()?.permissions.authorize(token, origin)?;
            }
            Ok(runtime.speeds().await)
        }
        "execute" => {
            let command = body
                .get("command")
                .and_then(Value::as_object)
                .ok_or_else(|| invalid("Command required"))?;
            check_expiry(
                command,
                runtime.unix_ms(),
                DRIVE_EXPIRY_MAX_MS,
                "Driving request expired; do not retry it automatically",
            )?;
            let command_value = Value::Object(command.clone());
            let mut result = {
                let mut stores = state.lock()?;
                stores.drive()?.execute(token, origin, &command_value)?
            };
            let mut status_command = command.clone();
            status_command.insert("operation".into(), Value::String("status".into()));
            let status_value = Value::Object(status_command);
            // One tool call can include the local controller acknowledgement.
            for _ in 0..DRIVE_POLL_ATTEMPTS {
                if result.get("status").and_then(Value::as_str) != Some("waiting") {
                    break;
                }
                tokio::time::sleep(runtime.drive_poll_interval()).await;
                let mut stores = state.lock()?;
                result = stores.drive()?.execute(token, origin, &status_value)?;
            }
            Ok(result)
        }
        _ => Err(invalid("Unknown operation")),
    }
}

fn handle_settings(
    state: &State,
    runtime: &dyn Runtime,
    origin: &str,
    token: &str,
    operation: &str,
    body: &Map<String, Value>,
) -> Result<Value, Fault> {
    match operation {
        "enable" => {
            if body.get("confirmed") != Some(&Value::Bool(true)) {
                return Err(invalid("Explicit local permission confirmation required"));
            }
            let stationary = runtime.stationary();
            let mut stores = state.lock()?;
            let issued = stores.settings()?.permissions.enable(origin, stationary)?;
            Ok(json!({ "token": issued }))
        }
        "disable" => {
            let mut stores = state.lock()?;
            stores.settings()?.revoke(token, origin)?;
            Ok(json!({ "revoked": true }))
        }
        "execute" => {
            let command = body
                .get("command")
                .and_then(Value::as_object)
                .ok_or_else(|| invalid("Command required"))?;
            check_expiry(
                command,
                runtime.unix_ms(),
                SETTINGS_EXPIRY_MAX_MS,
                "Voice request expired; ask again",
            )?;
            let device = runtime.device();
            let command_value = Value::Object(command.clone());
            let mut stores = state.lock()?;
            stores
                .settings()?
                .execute(device.as_ref(), token, origin, &command_value)
        }
        _ => Err(invalid("Unknown operation")),
    }
}

fn handle_tools(
    state: &State,
    runtime: &dyn Runtime,
    origin: &str,
    token: &str,
    operation: &str,
    body: &Map<String, Value>,
) -> Result<Value, Fault> {
    match operation {
        "enable" => {
            if body.get("confirmed") != Some(&Value::Bool(true)) {
                return Err(invalid("Explicit local permission required"));
            }
            let stationary = runtime.stationary();
            let mut stores = state.lock()?;
            let issued = stores.tools()?.permissions.enable(origin, stationary)?;
            Ok(json!({ "token": issued }))
        }
        "disable" => {
            let mut stores = state.lock()?;
            stores.tools()?.revoke(token, origin)?;
            Ok(json!({ "revoked": true }))
        }
        "execute" => {
            let command = body
                .get("command")
                .and_then(Value::as_object)
                .ok_or_else(|| invalid("Command required"))?;
            check_expiry(
                command,
                runtime.unix_ms(),
                TOOLS_EXPIRY_MAX_MS,
                "Voice request expired; do not retry automatically",
            )?;
            let jobs = runtime.jobs();
            let stationary = runtime.stationary();
            let command_value = Value::Object(command.clone());
            let mut stores = state.lock()?;
            stores
                .tools()?
                .execute(jobs.as_ref(), stationary, token, origin, &command_value)
        }
        _ => Err(invalid("Unknown operation")),
    }
}

pub(super) async fn handle_with_runtime(
    request: Request<RequestBody>,
    state: &State,
    runtime: &dyn Runtime,
    path: &str,
) -> Response<Body> {
    let head = request.method() == Method::HEAD;
    let Some(matched) = route(path) else {
        return text(StatusCode::NOT_FOUND, "404: Not Found", head);
    };
    if request.method() != Method::POST {
        let mut reply = text(
            StatusCode::METHOD_NOT_ALLOWED,
            "405: Method Not Allowed",
            head,
        );
        reply
            .headers_mut()
            .insert(header::ALLOW, header::HeaderValue::from_static("POST"));
        return reply;
    }
    let origin = match same_origin(&request) {
        Ok(origin) => origin,
        Err(message) => return text(StatusCode::FORBIDDEN, message, false),
    };
    if let Err(message) = check_content_type(&request) {
        return text(StatusCode::UNSUPPORTED_MEDIA_TYPE, message, false);
    }
    let limit = match matched {
        Route::Connection(_) => CONNECTION_BODY_LIMIT,
        Route::Drive(_) => DRIVE_BODY_LIMIT,
        Route::Settings(_) => SETTINGS_BODY_LIMIT,
        Route::Tools(_) => TOOLS_BODY_LIMIT,
    };
    if let Some(size) = request
        .headers()
        .get(header::CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<usize>().ok())
    {
        if size > limit {
            return text(
                StatusCode::PAYLOAD_TOO_LARGE,
                &too_large_message(limit, size),
                false,
            );
        }
    }
    let token = bearer_token(&request);
    let bytes = match read_body(request.into_body(), limit).await {
        Ok(bytes) => bytes,
        Err(BodyError::TooLarge(size)) => {
            return text(
                StatusCode::PAYLOAD_TOO_LARGE,
                &too_large_message(limit, size),
                false,
            );
        }
        Err(BodyError::Decode(failure)) => {
            let error = Error::Request(failure);
            if let Some(reply) = parser_response(&error, false) {
                return reply;
            }
            return fault_reply(Fault::Invalid(error.to_string()));
        }
    };
    let parsed: Value = match serde_json::from_slice(&bytes) {
        Ok(value) => value,
        Err(error) => return fault_reply(Fault::Invalid(error.to_string())),
    };
    let Some(body) = parsed.as_object() else {
        return fault_reply(invalid("Object required"));
    };
    let result = match matched {
        Route::Connection(op) => handle_connection(state, &origin, op, body),
        Route::Drive(op) => handle_drive(state, runtime, &origin, &token, op, body).await,
        Route::Settings(op) => handle_settings(state, runtime, &origin, &token, op, body),
        Route::Tools(op) => handle_tools(state, runtime, &origin, &token, op, body),
    };
    match result {
        Ok(value) => ok_reply(value),
        Err(fault) => fault_reply(fault),
    }
}

pub async fn handle(
    request: Request<RequestBody>,
    app: Arc<Application>,
    path: &str,
) -> Response<Body> {
    let runtime = AppRuntime {
        app: Arc::clone(&app),
    };
    handle_with_runtime(request, &app.assistant, &runtime, path).await
}
