//! `GET/POST /api/jetlink/wifi` from carrot's `server/features/egpu_model.py`
//! (`api_jetlink_wifi`). jetlinkd-rs owns trust, approval and transmission;
//! this route only checks the browser request and forwards one call to it.
//! It never opens USB, writes Params or returns a network profile.
use crate::{
    http::{Application, Body, RequestBody},
    http_response,
};
use http_body_util::BodyExt;
use hyper::{header, Method, Request, Response, StatusCode};
use openpilot_jetlink::wifi::{self, Action, Fault, Stage, View};
use std::{fs, path::Path, sync::Arc};

pub const ROUTE: &str = "/api/jetlink/wifi";
const LIMIT: usize = 1024;

/// The device side of the route. Tests substitute it so no socket is opened.
pub(crate) trait Device: Send + Sync + 'static {
    /// Read-only USB and parking precondition for actions (Python `editable`).
    fn permitted(&self) -> bool;
    /// The USB setting is recorded as anything but "1" (Python `enabled`
    /// false). jetlinkd-rs is not started then, so its socket is absent.
    fn usb_disabled(&self) -> bool;
    /// Exactly one blocking call to jetlinkd-rs per accepted HTTP request,
    /// stamped with the HTTP arrival time so worker queueing counts as age.
    fn request(&self, request: wifi::Request, issued_ns: u64) -> Result<View, Fault>;
}

/// Mirror jetlinkd-rs `Approval::gates` on the server's already-open Params
/// namespace: fresh raw values, explicit "1"/"0", no cache, no lock file or
/// directory creation. Missing/malformed keys or no namespace (memory backend)
/// deny. The daemon repeats this gate before anything is sent.
fn gate(directory: Option<&Path>) -> bool {
    let Some(directory) = directory else {
        return false;
    };
    let flag = |key: &str, value: &[u8]| fs::read(directory.join(key)).is_ok_and(|v| v == value);
    flag(openpilot_ssikssik::USB, b"1")
        && (openpilot_jetlink::park::in_park()
            || (flag("IsOffroad", b"1") && flag("IsOnroad", b"0")))
}

/// Python `enabled` is false unless the value is exactly "1"; a missing key
/// is disabled. Any other read error, or no namespace (memory backend), is
/// unknown rather than disabled, so the service stays reported unreachable.
fn usb_disabled(directory: Option<&Path>) -> bool {
    directory.is_some_and(|d| match fs::read(d.join(openpilot_ssikssik::USB)) {
        Ok(value) => value != b"1",
        Err(error) => error.kind() == std::io::ErrorKind::NotFound,
    })
}

/// What Python `wifi_view` shows with the USB setting off, so the screen can
/// ask for USB instead of reporting the service as unreachable.
fn usb_off_view() -> View {
    View {
        enabled: false,
        editable: false,
        state: Stage::Off,
        trusted: false,
        peer: None,
    }
}

struct Jetlink(Arc<Application>);

impl Device for Jetlink {
    fn permitted(&self) -> bool {
        // Runs on the blocking worker after the arrival stamp, so a contended
        // backend lock neither stalls the async runtime nor freshens a command.
        let Ok(backend) = self.0.params.lock() else {
            return false;
        };
        gate(backend.native_params().map(|p| p.directory()))
    }

    fn usb_disabled(&self) -> bool {
        let Ok(backend) = self.0.params.lock() else {
            return false;
        };
        usb_disabled(backend.native_params().map(|p| p.directory()))
    }

    fn request(&self, request: wifi::Request, issued_ns: u64) -> Result<View, Fault> {
        wifi::request_issued(request, issued_ns)
    }
}

pub async fn handle(request: Request<RequestBody>, app: Arc<Application>) -> Response<Body> {
    handle_with(request, Arc::new(Jetlink(app))).await
}

fn reply(code: StatusCode, bytes: Vec<u8>, head: bool) -> Response<Body> {
    let mut response =
        http_response::response(code, bytes, "application/json; charset=utf-8", head);
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        header::HeaderValue::from_static("no-store"),
    );
    response
}

// Fixed codes only: never reflect the request, a fault detail or device data.
fn refuse(code: StatusCode, reason: &'static str, head: bool) -> Response<Body> {
    reply(
        code,
        serde_json::json!({"ok": false, "error": reason})
            .to_string()
            .into_bytes(),
        head,
    )
}

fn fault(fault: Fault, head: bool) -> Response<Body> {
    match fault {
        Fault::Invalid => refuse(StatusCode::BAD_REQUEST, "invalid", head),
        Fault::Denied => refuse(StatusCode::FORBIDDEN, "denied", head),
        Fault::Conflict => refuse(StatusCode::CONFLICT, "conflict", head),
        Fault::Expired => refuse(StatusCode::GONE, "expired", head),
        Fault::Unavailable => refuse(StatusCode::SERVICE_UNAVAILABLE, "unavailable", head),
    }
}

fn valid_peer(peer: &str) -> bool {
    peer.len() == 64
        && peer
            .bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
}

/// Python: exactly `{action, peer}`, action find/trust/sync/stop. The peer is
/// null or the full public fingerprint, never the shortened display form.
fn parse(bytes: &[u8]) -> Option<wifi::Request> {
    let body: serde_json::Value = serde_json::from_slice(bytes).ok()?;
    let fields = body.as_object()?;
    if fields.len() != 2 || !fields.contains_key("action") || !fields.contains_key("peer") {
        return None;
    }
    let action = match fields["action"].as_str()? {
        "find" => Action::Find,
        "trust" => Action::Trust,
        "sync" => Action::Sync,
        "stop" => Action::Stop,
        _ => return None,
    };
    let peer = match &fields["peer"] {
        serde_json::Value::Null => None,
        serde_json::Value::String(peer) if valid_peer(peer) => Some(peer.clone()),
        _ => return None,
    };
    Some(wifi::Request { action, peer })
}

async fn body(request: Request<RequestBody>) -> Option<Vec<u8>> {
    let mut body = request.into_body();
    let mut bytes = Vec::new();
    while let Some(frame) = body.frame().await {
        if let Ok(data) = frame.ok()?.into_data() {
            // A decoded body can be larger than its declared length.
            if bytes.len().saturating_add(data.len()) > LIMIT {
                return None;
            }
            bytes.extend_from_slice(&data);
        }
    }
    Some(bytes)
}

async fn admit(request: Request<RequestBody>) -> Result<wifi::Request, Response<Body>> {
    let headers = request.headers();
    // Python requires exactly one Origin equal to this server's scheme and
    // host. carrot-server only serves plain HTTP; nas::check_origin alone
    // accepts a missing Origin and an https:// one.
    let mut origins = headers.get_all(header::ORIGIN).iter();
    let mut hosts = headers.get_all(header::HOST).iter();
    let same = match (origins.next(), origins.next(), hosts.next(), hosts.next()) {
        (Some(origin), None, Some(host), None) => host
            .to_str()
            .is_ok_and(|host| origin.as_bytes() == format!("http://{host}").as_bytes()),
        _ => false,
    };
    if !same {
        return Err(refuse(StatusCode::FORBIDDEN, "origin", false));
    }
    match crate::nas::check_origin(headers) {
        Ok(()) => (),
        Err("json only") => {
            return Err(refuse(
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
                "json only",
                false,
            ))
        }
        Err(_) => return Err(refuse(StatusCode::FORBIDDEN, "origin", false)),
    }
    let declared = headers
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<usize>().ok());
    if !declared.is_some_and(|size| size <= LIMIT) {
        return Err(refuse(StatusCode::BAD_REQUEST, "invalid", false));
    }
    body(request)
        .await
        .as_deref()
        .and_then(parse)
        .ok_or_else(|| refuse(StatusCode::BAD_REQUEST, "invalid", false))
}

pub(crate) async fn handle_with<D: Device>(
    request: Request<RequestBody>,
    device: Arc<D>,
) -> Response<Body> {
    // Before the body read, worker queueing and the Params lock: all of that
    // counts against jetlinkd-rs's 500 ms command window.
    let issued_ns = openpilot_jetlink::now_ns();
    let method = request.method().clone();
    let head = method == Method::HEAD;
    let call = match method {
        Method::GET | Method::HEAD => wifi::Request {
            action: Action::View,
            peer: None,
        },
        Method::POST => match admit(request).await {
            Ok(call) => call,
            Err(response) => return response,
        },
        _ => {
            let mut response = refuse(StatusCode::METHOD_NOT_ALLOWED, "method", head);
            response.headers_mut().insert(
                header::ALLOW,
                header::HeaderValue::from_static("GET,HEAD,POST"),
            );
            return response;
        }
    };
    // Params reads and the local socket both block. No retry on any outcome.
    let result = tokio::task::spawn_blocking(move || {
        let view = call.action == Action::View;
        if !view && !device.permitted() {
            return Err(Fault::Denied);
        }
        match device.request(call, issued_ns) {
            // Reads only: actions keep their fault, and nothing is retried.
            Err(Fault::Unavailable) if view && device.usb_disabled() => Ok(usb_off_view()),
            result => result,
        }
    })
    .await
    .unwrap_or(Err(Fault::Unavailable));
    match result.map(|view| serde_json::to_vec(&view)) {
        Ok(Ok(bytes)) => reply(StatusCode::OK, bytes, head),
        Ok(Err(_)) => fault(Fault::Unavailable, head),
        Err(error) => fault(error, head),
    }
}

#[cfg(test)]
mod tests;
