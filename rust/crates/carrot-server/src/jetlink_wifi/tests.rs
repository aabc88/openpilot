//! Exercise the real HTTP decoder over an in-memory connection with a mock
//! device. No socket to jetlinkd-rs, USB or physical Params is involved.
use super::{gate, handle_with, usb_disabled, Device};
use hyper::{server::conn::http1, service::service_fn};
use hyper_util::rt::TokioIo;
use openpilot_jetlink::wifi::{Action, Fault, Request, Stage, View};
use serde_json::{json, Value};
use std::{
    convert::Infallible,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc, Mutex,
    },
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const PEER: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
const SECRET: &str = "home-network-secret-password";
const SAME: &str = "Origin: http://device.test:8000\r\nContent-Type: application/json\r\n";

struct Mock {
    permitted: bool,
    usb_off: bool,
    stall: std::time::Duration,
    fault: Option<Fault>,
    calls: AtomicUsize,
    seen: Mutex<Vec<Request>>,
    stamps: Mutex<Vec<(u64, u64)>>,
}

impl Mock {
    fn new(permitted: bool, fault: Option<Fault>) -> Arc<Self> {
        Arc::new(Self {
            permitted,
            usb_off: false,
            stall: std::time::Duration::ZERO,
            fault,
            calls: AtomicUsize::new(0),
            seen: Mutex::new(Vec::new()),
            stamps: Mutex::new(Vec::new()),
        })
    }
    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

impl Device for Mock {
    fn permitted(&self) -> bool {
        // Stands in for a contended Params backend lock on the worker.
        std::thread::sleep(self.stall);
        self.permitted
    }
    fn usb_disabled(&self) -> bool {
        self.usb_off
    }
    fn request(&self, request: Request, issued_ns: u64) -> Result<View, Fault> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.stamps
            .lock()
            .unwrap()
            .push((issued_ns, openpilot_jetlink::now_ns()));
        let action = request.action;
        self.seen.lock().unwrap().push(request);
        if let Some(fault) = self.fault {
            return Err(fault);
        }
        Ok(View {
            enabled: true,
            editable: true,
            state: if action == Action::Find {
                Stage::Search
            } else {
                Stage::Paired
            },
            trusted: action != Action::Find,
            peer: (action != Action::Find).then(|| PEER.to_owned()),
        })
    }
}

struct Reply {
    code: u16,
    headers: String,
    body: String,
}

impl Reply {
    fn json(&self) -> Value {
        serde_json::from_str(&self.body).unwrap()
    }
    fn no_store(&self) -> bool {
        self.headers
            .lines()
            .any(|line| line.eq_ignore_ascii_case("cache-control: no-store"))
    }
}

async fn wire(mock: &Arc<Mock>, raw: String) -> Reply {
    let (mut client, server) = tokio::io::duplex(64 * 1024);
    let serve = service_fn(|req| async {
        Ok::<_, Infallible>(handle_with(crate::http::decode_request(req), mock.clone()).await)
    });
    let connection = http1::Builder::new().serve_connection(TokioIo::new(server), serve);
    let exchange = async {
        client.write_all(raw.as_bytes()).await.unwrap();
        let mut response = String::new();
        client.read_to_string(&mut response).await.unwrap();
        response
    };
    let (result, response) = tokio::join!(connection, exchange);
    result.unwrap();
    let (headers, body) = response.split_once("\r\n\r\n").unwrap();
    Reply {
        code: headers[9..12].parse().unwrap(),
        headers: headers.to_owned(),
        body: body.to_owned(),
    }
}

async fn get(mock: &Arc<Mock>) -> Reply {
    wire(
        mock,
        "GET /api/jetlink/wifi HTTP/1.1\r\nHost: device.test:8000\r\nConnection: close\r\n\r\n"
            .into(),
    )
    .await
}

async fn raw_post(mock: &Arc<Mock>, headers: &str, body: &str) -> Reply {
    wire(
        mock,
        format!(
            "POST /api/jetlink/wifi HTTP/1.1\r\nHost: device.test:8000\r\nConnection: close\r\n\
             {headers}\r\n{body}"
        ),
    )
    .await
}

async fn post(mock: &Arc<Mock>, body: &str) -> Reply {
    let headers = format!("{SAME}Content-Length: {}\r\n", body.len());
    raw_post(mock, &headers, body).await
}

#[tokio::test]
async fn get_returns_the_view_as_is_without_caching_or_gating() {
    let mock = Mock::new(false, None);
    let reply = get(&mock).await;
    assert_eq!(reply.code, 200, "{}", reply.body);
    assert!(reply.no_store(), "{}", reply.headers);
    assert_eq!(
        reply.json(),
        json!({"enabled": true, "editable": true, "state": "paired", "trusted": true, "peer": PEER})
    );
    assert_eq!(mock.calls(), 1);
    assert_eq!(
        mock.seen.lock().unwrap()[0],
        Request {
            action: Action::View,
            peer: None
        }
    );
}

#[tokio::test]
async fn post_forwards_each_action_exactly_once() {
    for (name, action, peer) in [
        ("find", Action::Find, None),
        ("trust", Action::Trust, Some(PEER)),
        ("sync", Action::Sync, Some(PEER)),
        ("stop", Action::Stop, Some(PEER)),
        ("stop", Action::Stop, None),
    ] {
        let mock = Mock::new(true, None);
        let body = json!({"action": name, "peer": peer}).to_string();
        let reply = post(&mock, &body).await;
        assert_eq!(reply.code, 200, "{name}: {}", reply.body);
        assert!(reply.no_store());
        assert!(reply.json()["state"].is_string());
        assert_eq!(mock.calls(), 1, "{name}");
        assert_eq!(
            mock.seen.lock().unwrap()[0],
            Request {
                action,
                peer: peer.map(str::to_owned)
            }
        );
    }
}

#[tokio::test]
async fn invalid_bodies_are_rejected_before_the_device() {
    let upper = PEER.to_uppercase();
    let short = &PEER[..63];
    let display = &PEER[..12];
    let long = format!("{PEER}0");
    for body in [
        json!({"action": "view", "peer": null}),
        json!({"action": "unknown", "peer": null}),
        json!({"action": "trust", "peer": upper}),
        json!({"action": "trust", "peer": short}),
        json!({"action": "trust", "peer": display}),
        json!({"action": "sync", "peer": long}),
        json!({"action": "sync", "peer": 12}),
        json!({"action": "find"}),
        json!({"peer": null}),
        json!({"action": "find", "peer": null, "password": SECRET}),
        json!(["find", null]),
        json!({"action": null, "peer": null}),
    ] {
        let mock = Mock::new(true, None);
        let reply = post(&mock, &body.to_string()).await;
        assert_eq!(reply.code, 400, "{body}");
        assert!(reply.no_store(), "{body}");
        assert!(!reply.body.contains(SECRET) && !reply.body.contains(PEER));
        assert_eq!(mock.calls(), 0, "{body}");
    }
    let mock = Mock::new(true, None);
    assert_eq!(post(&mock, "{not json").await.code, 400);
    assert_eq!(post(&mock, "").await.code, 400);
    assert_eq!(mock.calls(), 0);
}

#[tokio::test]
async fn foreign_origins_and_cross_site_requests_are_forbidden() {
    let body = json!({"action": "find", "peer": null}).to_string();
    let length = format!("Content-Length: {}\r\n", body.len());
    let json_type = "Content-Type: application/json\r\n";
    for headers in [
        format!("{json_type}{length}"),
        format!("Origin: http://evil.test\r\n{json_type}{length}"),
        format!("Origin: http://device.test:9000\r\n{json_type}{length}"),
        format!("Origin: null\r\n{json_type}{length}"),
        // carrot-server serves plain HTTP only; Python compares the scheme.
        format!("Origin: https://device.test:8000\r\n{json_type}{length}"),
        format!("{SAME}Origin: http://device.test:8000\r\n{length}"),
        format!("{SAME}Sec-Fetch-Site: cross-site\r\n{length}"),
    ] {
        let mock = Mock::new(true, None);
        let reply = raw_post(&mock, &headers, &body).await;
        assert_eq!(reply.code, 403, "{headers}");
        assert!(reply.no_store());
        assert_eq!(mock.calls(), 0, "{headers}");
    }
    // A second, conflicting Host is never matched against the Origin.
    let mock = Mock::new(true, None);
    let headers = format!("Host: evil.test\r\n{SAME}{length}");
    let reply = raw_post(&mock, &headers, &body).await;
    assert!(matches!(reply.code, 400 | 403), "{}", reply.code);
    assert_eq!(mock.calls(), 0);
    let mock = Mock::new(true, None);
    let headers = format!("{SAME}Sec-Fetch-Site: same-origin\r\n{length}");
    assert_eq!(raw_post(&mock, &headers, &body).await.code, 200);
    assert_eq!(mock.calls(), 1);
}

#[tokio::test]
async fn json_type_and_declared_length_are_required() {
    let body = json!({"action": "find", "peer": null}).to_string();
    let origin = "Origin: http://device.test:8000\r\n";
    let mock = Mock::new(true, None);
    let headers = format!(
        "{origin}Content-Type: text/plain\r\nContent-Length: {}\r\n",
        body.len()
    );
    let reply = raw_post(&mock, &headers, &body).await;
    assert_eq!(reply.code, 415);
    assert!(reply.no_store());

    // Chunked transfer declares no length.
    let chunked = format!("{:x}\r\n{body}\r\n0\r\n\r\n", body.len());
    let headers = format!("{SAME}Transfer-Encoding: chunked\r\n");
    let reply = raw_post(&mock, &headers, &chunked).await;
    assert_eq!(reply.code, 400);
    assert!(reply.no_store());

    let padded = format!("{body}{}", " ".repeat(1025 - body.len()));
    let reply = post(&mock, &padded).await;
    assert_eq!(reply.code, 400);
    assert!(reply.no_store());
    assert_eq!(mock.calls(), 0);

    let padded = format!("{body}{}", " ".repeat(1024 - body.len()));
    assert_eq!(post(&mock, &padded).await.code, 200);
    assert_eq!(mock.calls(), 1);
}

#[tokio::test]
async fn usb_and_parking_precondition_denies_actions_before_the_device() {
    let mock = Mock::new(false, None);
    let reply = post(&mock, &json!({"action": "stop", "peer": null}).to_string()).await;
    assert_eq!(reply.code, 403);
    assert!(reply.no_store());
    assert_eq!(mock.calls(), 0);
}

#[tokio::test]
async fn faults_map_to_fixed_status_codes_without_details() {
    for (fault, code, reason) in [
        (Fault::Invalid, 400, "invalid"),
        (Fault::Denied, 403, "denied"),
        (Fault::Conflict, 409, "conflict"),
        (Fault::Expired, 410, "expired"),
        (Fault::Unavailable, 503, "unavailable"),
    ] {
        for method in ["GET", "POST"] {
            let mock = Mock::new(true, Some(fault));
            let reply = if method == "GET" {
                get(&mock).await
            } else {
                post(&mock, &json!({"action": "sync", "peer": PEER}).to_string()).await
            };
            assert_eq!(reply.code, code, "{fault:?} {method}");
            assert!(reply.no_store());
            assert_eq!(reply.json(), json!({"ok": false, "error": reason}));
            assert!(!reply.body.contains(PEER));
            assert_eq!(mock.calls(), 1, "{fault:?} {method}");
        }
    }
}

#[tokio::test]
async fn other_methods_are_not_allowed() {
    let mock = Mock::new(true, None);
    let reply = wire(
        &mock,
        "DELETE /api/jetlink/wifi HTTP/1.1\r\nHost: device.test:8000\r\nConnection: close\r\n\r\n"
            .into(),
    )
    .await;
    assert_eq!(reply.code, 405);
    assert!(reply.no_store());
    assert!(reply
        .headers
        .lines()
        .any(|line| line.eq_ignore_ascii_case("allow: GET,HEAD,POST")));
    assert_eq!(mock.calls(), 0);
}

#[tokio::test]
async fn commands_are_stamped_at_http_arrival_before_the_worker() {
    // If the stamp were taken on the worker (after the Params lock), a stalled
    // lock would hand the daemon a fresh-looking command.
    let stall = std::time::Duration::from_millis(600);
    let mock = Arc::new(Mock {
        stall,
        ..Arc::into_inner(Mock::new(true, None)).unwrap()
    });
    let before = openpilot_jetlink::now_ns();
    let reply = post(&mock, &json!({"action": "find", "peer": null}).to_string()).await;
    assert_eq!(reply.code, 200, "{}", reply.body);
    let stamps = mock.stamps.lock().unwrap();
    assert_eq!(stamps.len(), 1);
    let (issued, called) = stamps[0];
    assert!(before <= issued, "{before} {issued}");
    assert!(
        called - issued >= stall.as_nanos() as u64,
        "stamp taken after the stall: {issued} {called}"
    );
}

#[test]
fn precondition_reads_fresh_raw_values_and_denies_unknown_state() {
    let dir = tempfile::tempdir().unwrap();
    let write = |key: &str, value: &str| std::fs::write(dir.path().join(key), value).unwrap();
    let remove = |key: &str| {
        let _ = std::fs::remove_file(dir.path().join(key));
    };
    let permitted = || gate(Some(dir.path()));
    assert!(!gate(None), "memory backend");
    assert!(!permitted(), "nothing recorded");
    write(openpilot_ssikssik::USB, "1");
    write("IsOffroad", "1");
    // IsOnroad missing must not read as offroad (Params::get_bool would say false).
    assert!(!permitted(), "IsOnroad missing");
    write("IsOnroad", "");
    assert!(!permitted(), "IsOnroad malformed");
    write("IsOnroad", "0");
    assert!(permitted(), "parked offroad with USB enabled");
    write("IsOnroad", "1");
    assert!(!permitted(), "onroad");
    write("IsOnroad", "0");
    write(openpilot_ssikssik::USB, "0");
    assert!(!permitted(), "USB disabled");
    remove(openpilot_ssikssik::USB);
    assert!(!permitted(), "USB missing");
    // Reading never creates files in the namespace.
    let mut names: Vec<_> = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    assert_eq!(names, ["IsOffroad", "IsOnroad"]);
}

#[tokio::test]
async fn get_without_the_service_reports_usb_off_like_python() {
    let usb_off = |fault| {
        Arc::new(Mock {
            usb_off: true,
            ..Arc::into_inner(Mock::new(true, fault)).unwrap()
        })
    };
    // jetlinkd-rs only runs with the USB setting on; its absence then means
    // "turn USB on", which the screen shows for enabled=false.
    let mock = usb_off(Some(Fault::Unavailable));
    let reply = get(&mock).await;
    assert_eq!(reply.code, 200, "{}", reply.body);
    assert!(reply.no_store());
    assert_eq!(
        reply.json(),
        json!({"enabled": false, "editable": false, "state": "off", "trusted": false, "peer": null})
    );
    assert_eq!(mock.calls(), 1);
    // Other faults, and actions, are reported as they are.
    let mock = usb_off(Some(Fault::Invalid));
    assert_eq!(get(&mock).await.code, 400);
    let mock = usb_off(Some(Fault::Unavailable));
    let reply = post(&mock, &json!({"action": "find", "peer": null}).to_string()).await;
    assert_eq!(reply.code, 503);
    assert_eq!(mock.calls(), 1);
    // USB on (or unknown) and no service: unreachable.
    let mock = Mock::new(true, Some(Fault::Unavailable));
    assert_eq!(get(&mock).await.code, 503);
}

#[test]
fn usb_setting_is_disabled_unless_exactly_one() {
    let dir = tempfile::tempdir().unwrap();
    let write = |value: &str| {
        std::fs::write(dir.path().join(openpilot_ssikssik::USB), value).unwrap()
    };
    assert!(!usb_disabled(None), "memory backend is unknown");
    assert!(usb_disabled(Some(dir.path())), "missing");
    write("0");
    assert!(usb_disabled(Some(dir.path())));
    write("true");
    assert!(usb_disabled(Some(dir.path())));
    write("1");
    assert!(!usb_disabled(Some(dir.path())));
    // An unreadable value (here a directory) is unknown, not "USB off".
    std::fs::remove_file(dir.path().join(openpilot_ssikssik::USB)).unwrap();
    std::fs::create_dir(dir.path().join(openpilot_ssikssik::USB)).unwrap();
    assert!(!usb_disabled(Some(dir.path())));
}
