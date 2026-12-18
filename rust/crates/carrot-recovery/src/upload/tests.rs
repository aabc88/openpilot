use super::*;
use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
    os::unix::fs::PermissionsExt,
    sync::mpsc,
    thread,
};

struct Captured {
    path: String,
    headers: String,
    body: Vec<u8>,
}

fn mock_server(
    replies: Vec<(u16, Option<&'static str>, &'static str)>,
) -> (String, mpsc::Receiver<Captured>, thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let (tx, rx) = mpsc::channel();
    let handle = thread::spawn(move || {
        for (status, location, body) in replies {
            let (socket, _) = listener.accept().unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(10)))
                .unwrap();
            let mut reader = BufReader::new(socket.try_clone().unwrap());
            let mut request_line = String::new();
            reader.read_line(&mut request_line).unwrap();
            let path = request_line
                .split_whitespace()
                .nth(1)
                .unwrap_or_default()
                .to_owned();
            let mut headers = String::new();
            let mut length = 0_usize;
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                if line == "\r\n" {
                    break;
                }
                if let Some((key, value)) = line.split_once(':') {
                    if key.eq_ignore_ascii_case("content-length") {
                        length = value.trim().parse().unwrap_or(0);
                    }
                }
                headers.push_str(&line.to_lowercase());
            }
            let mut req_body = vec![0_u8; length];
            reader.read_exact(&mut req_body).unwrap();
            tx.send(Captured {
                path,
                headers,
                body: req_body,
            })
            .unwrap();
            let mut out = socket;
            let extra = location
                .map(|loc| format!("Location: {loc}\r\n"))
                .unwrap_or_default();
            write!(
                out,
                "HTTP/1.1 {status} Test\r\nContent-Type: application/json\r\n{extra}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
        }
    });
    (base, rx, handle)
}

fn fixture_config(root: &std::path::Path) -> Config {
    fs::create_dir_all(root.join("params/d")).unwrap();
    fs::write(root.join("params/d/DongleId"), "test-dongle\n").unwrap();
    fs::write(root.join("params/d/CarName"), "HYUNDAI\n").unwrap();
    fs::write(root.join("tmux.log"), b"sample tmux capture").unwrap();
    Config {
        repository: root.to_owned(),
        web: root.to_owned(),
        launcher: root.join("launcher"),
        data: root.to_owned(),
        params: root.join("params"),
        tmux_log: root.join("tmux.log"),
    }
}

#[test]
fn tmux_upload_pins_to_default_nas_and_returns_only_dsm_destination() {
    let root = tempfile::tempdir().unwrap();
    let config = fixture_config(root.path());

    // Legacy override files (web_settings.json / private_upload.json) must be ignored.
    fs::create_dir_all(root.path().join("state")).unwrap();
    fs::write(
        root.path().join("state/web_settings.json"),
        r#"{"web_upload_url":"https://legacy.invalid"}"#,
    )
    .unwrap();
    let private_path = root.path().join("state/private_upload.json");
    fs::write(&private_path, "malformed legacy private config").unwrap();
    fs::set_permissions(&private_path, fs::Permissions::from_mode(0o600)).unwrap();

    let (base, rx, server) = mock_server(vec![
        (200, None, r#"{"ok":true,"token":"tok-recovery"}"#),
        (200, None, r#"{"ok":true}"#),
    ]);
    let reply = destinations_to(&config, "tmux_send", &base).unwrap();
    server.join().unwrap();

    assert!(reply.get("ok").truth());
    assert_eq!(reply.get("partial"), &Value::Bool(false));
    assert!(reply.get("error").text_eq(""));
    let Value::Object(dests) = reply.get("destinations") else {
        panic!("destinations must be an object");
    };
    assert_eq!(dests.len(), 1);
    assert!(reply.get("destinations").has("dsm"));
    assert!(!reply.get("destinations").has("carrot_logs"));
    assert!(!reply.get("destinations").has("discord"));
    assert!(reply.get("destinations").get("dsm").get("ok").truth());

    let session_req = rx.recv().unwrap();
    assert_eq!(session_req.path, "/api/v1/session");
    let session_json: serde_json::Value = serde_json::from_slice(&session_req.body).unwrap();
    assert_eq!(session_json["purpose"], "tmux");
    assert_eq!(session_json["deviceId"], "test-dongle");
    assert_eq!(session_json["tmux_why"], "tmux_send");
    assert_eq!(session_json["car_name"], "HYUNDAI");

    let upload_req = rx.recv().unwrap();
    assert_eq!(upload_req.path, "/api/v1/tmux/upload");
    assert!(upload_req
        .headers
        .contains("authorization: bearer tok-recovery\r\n"));
    let body_text = String::from_utf8_lossy(&upload_req.body);
    assert!(body_text.contains("name=\"files[0]\"; filename=\"tmux.log\""));
    assert!(body_text.contains("sample tmux capture"));

    // Session payload strips caller-supplied archiveTag and pins to DEFAULT_WEB_UPLOAD_URL.
    assert_eq!(
        openpilot_web_upload::DEFAULT_WEB_UPLOAD_URL,
        "https://logs.ssikssik.synology.me"
    );
    let encoded = session_payload(
        &[
            ("dongle_id", "test-dongle".into()),
            ("archiveTag", "forged-tag".into()),
        ],
        openpilot_web_upload::DEFAULT_WEB_UPLOAD_URL,
    )
    .unwrap();
    let parsed: serde_json::Value = serde_json::from_str(&encoded).unwrap();
    assert_ne!(parsed.get("archiveTag"), Some(&serde_json::json!("forged-tag")));
}

#[test]
fn tmux_upload_rejects_redirects_missing_session_and_unreadable_log() {
    let root = tempfile::tempdir().unwrap();
    let config = fixture_config(root.path());

    // Redirect on /api/v1/session is not followed.
    let (base, rx, server) = mock_server(vec![(302, Some("/forbidden"), r#"{"ok":true}"#)]);
    let reply = destinations_to(&config, "tmux_send", &base).unwrap();
    server.join().unwrap();
    assert!(!reply.get("ok").truth());
    assert_eq!(reply.get("partial"), &Value::Bool(false));
    assert_eq!(rx.try_iter().count(), 1);

    // Session without token fails cleanly without attempting upload.
    let (base, rx, server) = mock_server(vec![(200, None, r#"{"ok":true,"token":"   "}"#)]);
    let reply = destinations_to(&config, "tmux_send", &base).unwrap();
    server.join().unwrap();
    assert!(!reply.get("ok").truth());
    assert!(reply.get("error").text_eq("NAS did not issue a session"));
    assert_eq!(rx.try_iter().count(), 1);

    // Redirect on /api/v1/tmux/upload is not followed.
    let (base, rx, server) = mock_server(vec![
        (200, None, r#"{"ok":true,"token":"tok"}"#),
        (307, Some("/forbidden"), r#""#),
    ]);
    let reply = destinations_to(&config, "tmux_send", &base).unwrap();
    server.join().unwrap();
    assert!(!reply.get("ok").truth());
    assert_eq!(rx.try_iter().count(), 2);

    // Missing tmux.log returns read failure.
    fs::remove_file(&config.tmux_log).unwrap();
    let missing = destinations(&config, "tmux_send").unwrap();
    assert!(!missing.get("ok").truth());
    assert!(missing
        .get("error")
        .string()
        .unwrap()
        .starts_with("tmux log read failed:"));
}
