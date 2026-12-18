//! HTTP side of obdd's file queue. Only obdd opens the dongle.
mod decode;
mod queue;
#[cfg(test)]
mod tests;

use crate::http_response::{response, text};
use bytes::Bytes;
use http_body_util::BodyExt;
use hyper::{header, Method, Request, Response, StatusCode as Status};
use openpilot_params::Params;
use openpilot_ssikssik::{
    obd::{self, watched, CLEAR, ECUS},
    peripherals::hardware_context,
};
use serde_json::{json, Value};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

type Error = (Status, String);
type Result<T> = std::result::Result<T, Error>;

pub(crate) struct Service {
    params: Option<PathBuf>,
    queue: Option<PathBuf>,
    backups: PathBuf,
    parked: Arc<dyn Fn() -> bool + Send + Sync>,
    timeout: Duration,
    lock: tokio::sync::Mutex<()>,
}

fn bad(message: &str) -> Error {
    (Status::BAD_REQUEST, message.into())
}
fn conflict(message: &str) -> Error {
    (Status::CONFLICT, message.into())
}
fn failed(message: &str) -> Error {
    (Status::INTERNAL_SERVER_ERROR, message.into())
}

fn parse_ecu(s: &str) -> Option<u16> {
    let ecu = u16::from_str_radix(s.trim(), 16).ok()?;
    ECUS.iter().any(|entry| entry.0 == ecu).then_some(ecu)
}

// Match the Python live viewer's hexadecimal query syntax without
// changing the validation of diagnostic requests or clear operations.
fn watch_ecu(query: &str) -> Option<u16> {
    let value = query.trim();
    let digits = value
        .strip_prefix("0x")
        .or_else(|| value.strip_prefix("0X"))
        .unwrap_or(value);
    if !digits.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    parse_ecu(digits)
}

// Like bytes.fromhex(), accept ASCII whitespace between complete bytes only.
fn live_bytes(value: &str) -> Option<Vec<u8>> {
    let mut bytes = Vec::with_capacity(value.len() / 2);
    for group in value.split(|c: char| c.is_ascii_whitespace() || c == '\x0b') {
        if !group.is_empty() {
            bytes.extend(hex::decode(group).ok()?);
        }
    }
    (!bytes.is_empty()).then_some(bytes)
}

fn same_origin(headers: &hyper::HeaderMap) -> bool {
    if headers
        .get_all("sec-fetch-site")
        .iter()
        .any(|v| v.as_bytes().eq_ignore_ascii_case(b"cross-site"))
    {
        return false;
    }
    let mut origins = headers.get_all(header::ORIGIN).iter();
    let Some(origin) = origins.next() else {
        return true;
    };
    if origins.next().is_some() {
        return false;
    }
    let Some(uri) = origin
        .to_str()
        .ok()
        .and_then(|s| s.parse::<hyper::Uri>().ok())
    else {
        return false;
    };
    matches!(uri.scheme_str(), Some("http" | "https"))
        && uri
            .authority()
            .zip(headers.get(header::HOST))
            .is_some_and(|(a, h)| a.as_str().as_bytes().eq_ignore_ascii_case(h.as_bytes()))
}

impl Service {
    pub(crate) fn new(params: Option<&Params>) -> Self {
        let physical = Path::new("/TICI").is_file()
            && hardware_context()
            && params.is_some_and(|p| p.directory() == Path::new("/data/params/d"));
        Self {
            params: params.map(|p| p.directory().to_owned()),
            queue: physical.then(|| PathBuf::from(obd::DIR)),
            backups: "/data/media/0/obd_diag".into(),
            parked: Arc::new(queue::parked_now),
            timeout: Duration::from_secs(20),
            lock: Default::default(),
        }
    }

    fn state(&self) -> Value {
        let flag = |key: &str| {
            self.params
                .as_ref()
                .and_then(|dir| fs::read(dir.join(key)).ok())
                .as_deref()
                == Some(b"1")
        };
        let enabled = flag("ObdBleDongle");
        let onroad = flag("IsOnroad");
        let live = self
            .queue
            .as_ref()
            .and_then(|dir| queue::read(&dir.join("live.json")).ok())
            .unwrap_or_default();
        let running = live["time"]
            .as_f64()
            .is_some_and(|t| (0.0..5.).contains(&(queue::wall().as_secs_f64() - t)));
        let message = if running {
            ""
        } else if !enabled {
            "설정 › 차량·하드웨어 › 기기 하드웨어에서 OBD 동글(BLE) 수집·타이어 표시를 켜세요"
        } else if !onroad {
            "시동을 켜세요"
        } else {
            "obdd 시작 대기 중"
        };
        json!({"enabled":enabled,"onroad":onroad,"running":running,"message":message,"live":if running {live} else {json!({})}})
    }

    fn live(&self, watch: Option<u16>, head: bool) -> Result<Value> {
        let mut state = self.state();
        let dids = state["live"]
            .as_object_mut()
            .and_then(|live| live.remove("dids"))
            .unwrap_or_default();
        if let Some(dir) = &self.queue {
            let path = dir.join("watch.json");
            if let Some(ecu) = watch.filter(|&ecu| {
                state["running"] == true
                    && state["enabled"] == true
                    && state["onroad"] == true
                    && !watched(ecu).is_empty()
            }) {
                if !head {
                    queue::write(&path, &json!({"ecu":ecu}), false)
                        .map_err(|_| failed("ECU 모니터링 요청을 저장하지 못했습니다"))?;
                }
                let mut rows = Vec::new();
                for did in watched(ecu) {
                    let item = &dids[format!("{ecu:03X}:{did:04X}")];
                    let decoded = item[0]
                        .as_str()
                        .and_then(live_bytes)
                        .map(|b| decode::payload(ecu, &format!("22{did:04X}"), &b));
                    rows.push(json!({"did":format!("{did:04X}"),"hex":item[0],"age":item[1],"decoded":decoded}));
                }
                state["ecuData"] = json!(rows);
            } else if !head {
                let _ = fs::remove_file(path);
            }
        }
        state["meta"] = decode::meta();
        Ok(state)
    }

    async fn run<B: hyper::body::Body<Data = Bytes> + Unpin>(
        &self,
        request: Request<B>,
        path: &str,
    ) -> Result<Value> {
        if !same_origin(request.headers()) {
            return Err((Status::FORBIDDEN, "same-origin requests only".into()));
        }
        if path == "/api/obd/live" && matches!(*request.method(), Method::GET | Method::HEAD) {
            let watch =
                url::form_urlencoded::parse(request.uri().query().unwrap_or_default().as_bytes())
                    .find(|(key, _)| key == "watch")
                    .and_then(|(_, value)| watch_ecu(&value));
            return self.live(watch, request.method() == Method::HEAD);
        }
        if request.method() != Method::POST
            || !matches!(path, "/api/obd/request" | "/api/obd/clear")
        {
            return Err((Status::METHOD_NOT_ALLOWED, "method not allowed".into()));
        }
        let mut body = request.into_body();
        let mut raw = Vec::new();
        while let Some(frame) = body.frame().await {
            if let Ok(data) = frame.map_err(|_| bad("invalid json"))?.into_data() {
                if raw.len().saturating_add(data.len()) > 4096 {
                    return Err((Status::PAYLOAD_TOO_LARGE, "request too large".into()));
                }
                raw.extend_from_slice(&data);
            }
        }
        let body: Value = serde_json::from_slice(&raw).map_err(|_| bad("invalid json"))?;
        if !body.is_object() {
            return Err(bad("object required"));
        }
        let ecu = body["ecu"]
            .as_str()
            .and_then(parse_ecu)
            .ok_or_else(|| bad("unknown ECU"))?;
        if path == "/api/obd/clear" {
            let _guard = self.lock.lock().await;
            return self.clear(ecu).await;
        }
        let cmd = body["req"]
            .as_str()
            .ok_or_else(|| bad("request must be hex text"))?
            .to_ascii_uppercase();
        if cmd == CLEAR {
            return Err(bad("clear goes through /api/obd/clear"));
        }
        if !obd::allowed(ecu, &cmd) {
            return Err(bad("허용되지 않는 요청"));
        }
        let _guard = self.lock.lock().await;
        self.ask(ecu, &cmd).await
    }

    pub(crate) async fn handle<B: hyper::body::Body<Data = Bytes> + Unpin>(
        &self,
        request: Request<B>,
        path: &str,
    ) -> Response<crate::http::Body> {
        let head = request.method() == Method::HEAD;
        let mut result = match self.run(request, path).await {
            Ok(data) => response(
                Status::OK,
                data.to_string().into_bytes(),
                "application/json; charset=utf-8",
                head,
            ),
            Err((status, message)) => text(status, &message, head),
        };
        result.headers_mut().insert(
            header::CACHE_CONTROL,
            header::HeaderValue::from_static("no-store"),
        );
        result
    }
}
