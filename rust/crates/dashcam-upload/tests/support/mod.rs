//! Drive the real manager and worker through a scripted loopback receiver.
use openpilot_dashcam_upload::{manager::Manager, worker::Settings};
use serde_json::{json, Value};
use std::{
    fs,
    io::{BufRead, BufReader, ErrorKind, Read, Write},
    net::{TcpListener, TcpStream},
    thread,
    time::{Duration, Instant},
};

const SEGMENT: &str = "fixture--0";
const FILE: &[u8] = b"mock log bytes";
pub const KEY: &str = "ABCDEF_0123456789-abcdef_0123456789-abcdef0";
pub const OTHER: &str = "ZZZZZZ_0123456789-abcdef_0123456789-abcdef0";
pub const EXPIRY: i64 = 4_102_444_800; // 2100-01-01 UTC

pub enum Step {
    Session(u16),
    Put(u16),
    Cancel,
    Complete(u16, Value),
}

pub fn receipt() -> Value {
    json!({"ok":true, "shares":{SEGMENT:KEY,"other--1":OTHER},"expiresAt":EXPIRY})
}

fn line(reader: &mut impl BufRead) -> String {
    let mut text = String::new();
    assert!(reader.read_line(&mut text).unwrap() > 0);
    text.trim_end().to_owned()
}

fn request(socket: &mut TcpStream) -> (String, Option<String>, Vec<u8>) {
    socket
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let mut reader = BufReader::new(socket);
    let start = line(&mut reader);
    let mut auth = None;
    let mut chunked = false;
    let mut length = 0;
    loop {
        let header = line(&mut reader);
        if header.is_empty() {
            break;
        }
        let (name, value) = header.split_once(':').unwrap();
        let value = value.trim();
        match name.to_ascii_lowercase().as_str() {
            "authorization" => auth = Some(value.to_owned()),
            "content-length" => length = value.parse().unwrap(),
            "transfer-encoding" => chunked = value.eq_ignore_ascii_case("chunked"),
            "x-file-size" => assert_eq!(value, FILE.len().to_string()),
            _ => {}
        }
    }
    let mut body = Vec::new();
    loop {
        if chunked {
            length = usize::from_str_radix(&line(&mut reader), 16).unwrap();
        }
        let offset = body.len();
        assert!(length <= 64 * 1024 - offset);
        body.resize(offset + length, 0);
        reader.read_exact(&mut body[offset..]).unwrap();
        if !chunked {
            break;
        }
        assert_eq!(line(&mut reader), "");
        if length == 0 {
            break;
        }
    }
    (start, auth, body)
}

pub fn run(share: Option<Value>, script: Vec<Step>) -> Value {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    listener.set_nonblocking(true).unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let segment = tmp.path().join(SEGMENT);
    fs::create_dir(&segment).unwrap();
    fs::write(segment.join("rlog"), FILE).unwrap();
    fs::write(segment.join("not-selected"), b"private fixture").unwrap();
    let mut metadata =
        json!({"carName":"MockCar","dongleId":"testdevice","_dashcamNote":"test note"});
    let opted_in = share == Some(Value::Bool(true));
    if let Some(value) = share {
        metadata["_dashcamShare"] = value;
    }
    let settings = Settings {
        root: tmp.path().into(),
        base_url: format!("http://{}", listener.local_addr().unwrap()),
        token: String::new(),
        metadata,
        webhook: String::new(),
        concurrency: 1,
        private_upload: None,
    };
    let mut manager = Manager::new(env!("CARGO_BIN_EXE_openpilot-dashcam-upload").into());
    let started = manager
        .start(tmp.path(), &[SEGMENT.into()], Some(settings))
        .unwrap();
    let id = started["job_id"].as_str().unwrap();
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut steps = script.into_iter();
    loop {
        assert!(Instant::now() < deadline, "worker did not finish");
        let mut socket = match listener.accept() {
            Ok((socket, _)) => socket,
            Err(e) if e.kind() == ErrorKind::WouldBlock => {
                let snapshot = manager.snapshot(id).unwrap();
                let encoded = snapshot.to_string();
                for private in [
                    "fixture-key",
                    "_dashcamNote",
                    "_dashcamShare",
                    "private fixture",
                    "mock log bytes",
                    OTHER,
                ] {
                    assert!(
                        !encoded.contains(private),
                        "private receiver data in snapshot"
                    );
                }
                if !opted_in {
                    assert!(!encoded.contains(KEY));
                }
                if snapshot["done"] == true {
                    assert_eq!(steps.len(), 0, "worker ended before the expected requests");
                    return snapshot;
                }
                thread::sleep(Duration::from_millis(5));
                continue;
            }
            Err(error) => panic!("{error}"),
        };
        let (start, auth, body) = request(&mut socket);
        assert!(!start.contains("/trap"), "redirect followed");
        let step = steps.next().expect("unexpected extra HTTP request");
        if !matches!(step, Step::Session(_)) {
            assert_eq!(auth.as_deref(), Some("Bearer fixture-key"));
        }
        let (code, value) = match step {
            Step::Session(status) => {
                assert_eq!(start, "POST /api/v1/session HTTP/1.1");
                assert!(auth.is_none());
                let session: Value = serde_json::from_slice(&body).unwrap();
                assert_eq!(session["purpose"], "dashcam");
                assert!(!session.to_string().contains("_dashcam"));
                (status, json!({"ok":true,"token":"fixture-key"}))
            }
            Step::Put(_) | Step::Cancel => {
                assert_eq!(
                    start,
                    "PUT /api/v1/upload/testdevice/fixture--0/rlog HTTP/1.1"
                );
                assert_eq!(body, FILE);
                let code = if let Step::Put(code) = step {
                    code
                } else {
                    assert_eq!(manager.cancel(id).unwrap()["cancel_requested"], true);
                    // Hold the in-flight PUT open while the worker reads its control pipe.
                    thread::sleep(Duration::from_millis(150));
                    503
                };
                (
                    code,
                    json!({"ok":code==200,"size":FILE.len(),"error":"fixture-key"}),
                )
            }
            Step::Complete(status, receipt) => {
                assert_eq!(start, "POST /api/v1/complete HTTP/1.1");
                let payload: Value = serde_json::from_slice(&body).unwrap();
                assert_eq!(payload["share"], opted_in);
                assert_eq!(payload["note"], "test note");
                assert!(payload.get("shareText").is_none());
                assert!(!payload.to_string().contains("_dashcam"));
                (status, receipt)
            }
        };
        let json = value.to_string();
        write!(socket, "HTTP/1.1 {code} fixture\r\nContent-Type: application/json\r\nConnection: close\r\nLocation: /trap\r\nContent-Length: {}\r\n\r\n{json}",json.len()).unwrap();
    }
}
