//! End-to-end HTTP checks for NAS calls and the two legacy webhook clients.
use openpilot_web_upload::{
    create_session, create_session_with_purpose, health, post_bytes_socket, post_json_total,
    send_complete, Fields, FolderUpload, Observer, SessionMode, Target, TmuxUpload, Value,
};
use serde_json::json;
use std::{
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    thread,
    time::{Duration, Instant},
};

fn receive(stream: &mut TcpStream) -> (String, Vec<u8>) {
    stream
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    let mut reader = BufReader::new(stream);
    let mut header = String::new();
    while !header.ends_with("\r\n\r\n") {
        assert_ne!(reader.read_line(&mut header).unwrap(), 0);
    }
    let lower = header.to_ascii_lowercase();
    let mut body = Vec::new();
    if lower.contains("transfer-encoding: chunked") {
        loop {
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            let size = usize::from_str_radix(line.trim(), 16).unwrap();
            let before = body.len();
            body.resize(before + size, 0);
            reader.read_exact(&mut body[before..]).unwrap();
            reader.read_exact(&mut [0; 2]).unwrap();
            if size == 0 {
                break;
            }
        }
    } else if let Some(size) = lower
        .lines()
        .find_map(|s| s.strip_prefix("content-length: "))
    {
        body.resize(size.parse().unwrap(), 0);
        reader.read_exact(&mut body).unwrap();
    }
    (header, body)
}

// Serve a finite request sequence. A separate listener detects cross-origin redirects.
fn exchange<T>(
    replies: Vec<(u16, &str, &str)>,
    run: impl FnOnce(&str) -> T,
) -> (T, Vec<(String, Vec<u8>)>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    listener.set_nonblocking(true).unwrap();
    thread::scope(|scope| {
        let worker = scope.spawn(|| {
            let mut received = Vec::new();
            for (code, extra, body) in replies {
                let deadline = Instant::now() + Duration::from_secs(5);
                let mut stream = loop {
                    if let Ok((stream, _)) = listener.accept() {
                        break stream;
                    }
                    assert!(Instant::now() < deadline, "expected another loopback request");
                    thread::sleep(Duration::from_millis(2));
                };
                received.push(receive(&mut stream));
                // A dropped connection exercises a fresh upload from offset zero.
                if code != 0 {
                    write!(stream, "HTTP/1.1 {code} Mock\r\nConnection: close\r\nContent-Type: application/json\r\n{extra}Content-Length: {}\r\n\r\n{body}", body.len()).unwrap();
                }
            }
            // Shut down the listening socket as soon as all replies have been sent.
            drop(listener);
            received
        });
        let result = run(&base);
        (result, worker.join().unwrap())
    })
}

#[test]
fn completion_requires_a_boolean_receipt_and_explicit_consent() {
    let mut payload = Fields::new();
    for (status, body) in [
        (200, r#"{"ok":false}"#),
        (200, r#"{"ok":1}"#),
        (201, r#"{"ok":"true"}"#),
        (200, "[]"),
        (204, ""),
        (202, "invalid json"),
        (500, r#"{"ok":true,"private":"detail"}"#),
    ] {
        let (result, _) = exchange(vec![(status, "", body)], |url| {
            send_complete(url, "test", &payload)
        });
        assert_eq!(
            result,
            json!({"ok":false,"status":status,"error":"invalid upload completion"})
        );
    }
    let reply = r#"{"ok":true,"shares":{"segment":"mock"},"expiresAt":123,"other":"private"}"#;
    for consent in [
        None,
        Some(Value::Bool(false)),
        Some(Value::Text("true".into())),
        Some(Value::Bool(true)),
    ] {
        let enabled = consent == Some(Value::Bool(true));
        if let Some(value) = consent {
            payload.insert("share".into(), value);
        }
        let (result, _) = exchange(vec![(201, "", reply)], |url| {
            send_complete(url, "test", &payload)
        });
        let expected = if enabled {
            json!({"ok":true,"status":201,"shares":{"segment":"mock"},"expiresAt":123})
        } else {
            json!({"ok":true,"status":201})
        };
        assert_eq!(result, expected);
    }
    for body in [
        r#"{"ok":true}"#,
        r#"{"ok":true,"shares":[],"expiresAt":123}"#,
    ] {
        let (result, _) = exchange(vec![(200, "", body)], |url| {
            send_complete(url, "test", &payload)
        });
        assert_eq!(result, json!({"ok":true,"status":200}));
    }
}

#[test]
fn health_requires_exactly_200_and_json_true() {
    for (code, body, ok) in [
        (200, r#"{"ok":true}"#, true),
        (201, r#"{"ok":true}"#, false),
        (200, r#"{"ok":1}"#, false),
        (200, r#"{"ok":false}"#, false),
        (200, "{}", false),
        (200, "invalid", false),
    ] {
        let (result, _) = exchange(vec![(code, "", body)], |url| health(url, "test"));
        assert_eq!(result["ok"], ok);
        assert_eq!(result["status"], code);
        assert!(result["elapsed_ms"].is_number());
    }
}

#[test]
fn redirects_never_replay_a_nas_request_or_file() {
    let destination = TcpListener::bind("127.0.0.1:0").unwrap();
    destination.set_nonblocking(true).unwrap();
    let location = format!(
        "Location: http://{}/sink\r\n",
        destination.local_addr().unwrap()
    );
    let path = tempfile::tempdir().unwrap();
    let file = path.path().join("synthetic");
    std::fs::write(&file, b"test").unwrap();
    let fields = Fields::new();
    for code in [301, 302, 303, 307, 308] {
        let reply = (code, location.as_str(), r#"{"ok":true,"token":"x"}"#);
        let (result, _) = exchange(vec![reply], |url| {
            create_session(url, &fields, SessionMode::Async)
        });
        assert!(result.unwrap_err().to_string().contains(&code.to_string()));
        let (result, _) = exchange(vec![reply], |url| {
            create_session_with_purpose(url, &fields, "tmux", SessionMode::Sync)
        });
        assert!(result.unwrap_err().to_string().contains(&code.to_string()));
        let (result, _) = exchange(vec![reply], |url| health(url, "test"));
        assert_eq!(result["ok"], false);
        let (result, _) = exchange(vec![reply], |url| send_complete(url, "test", &fields));
        assert_eq!(result["ok"], false);
        let (result, calls) = exchange(vec![reply], |url| {
            TmuxUpload {
                target: &Target {
                    url: url.into(),
                    headers: Default::default(),
                },
                payload: &fields,
                tmux_path: &file,
                settings_path: None,
            }
            .post()
        });
        assert!(result.unwrap_err().to_string().contains(&code.to_string()));
        assert!(calls[0].1.windows(4).any(|w| w == b"test"));
        let (result, calls) = exchange(vec![reply, reply], |url| {
            FolderUpload {
                local_folder: path.path(),
                directory: "test",
                remote_path: "synthetic",
                base_url: url,
                token: "test",
                filenames: None,
            }
            .run(&mut Observer::default())
        });
        assert!(result.is_err());
        assert!(calls
            .iter()
            .all(|(headers, data)| headers.starts_with("PUT ") && data == b"test"));
        assert_eq!(
            destination.accept().unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
    }
}

#[test]
fn interrupted_upload_retries_the_whole_file() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("test"), b"test").unwrap();
    let (result, calls) = exchange(
        vec![(0, "", ""), (200, "", r#"{"ok":true,"size":4}"#)],
        |url| {
            FolderUpload {
                local_folder: dir.path(),
                directory: "test",
                remote_path: "test",
                base_url: url,
                token: "test",
                filenames: None,
            }
            .run(&mut Observer::default())
        },
    );
    assert!(result.unwrap());
    assert_eq!(calls[0].1, b"test");
    assert_eq!(calls[1].1, b"test");
}

#[test]
fn webhooks_keep_their_existing_redirect_policy() {
    for bytes in [false, true] {
        let (response, calls) = exchange(
            vec![(307, "Location: /next\r\n", ""), (200, "", "{}")],
            |url| {
                if bytes {
                    post_bytes_socket(url, "text/plain", b"mock".to_vec(), 2)
                } else {
                    post_json_total(url, &Fields::new())
                }
            },
        );
        assert_eq!(response.unwrap().status, 200);
        assert!(calls[1].0.starts_with("POST /next "));
        assert_eq!(calls[0].1, calls[1].1);
    }
}

#[test]
fn session_requires_boolean_success_before_using_a_token() {
    for mode in [SessionMode::Async, SessionMode::Sync] {
        for flag in [json!("false"), json!(1), json!([true])] {
            let body = json!({"ok":flag,"token":"fixture"}).to_string();
            let (result, _) = exchange(vec![(200, "", &body)], |url| {
                create_session(url, &Fields::new(), mode)
            });
            assert!(result.is_err(), "accepted malformed session: {flag}");
            assert!(!result.unwrap_err().to_string().contains("fixture"));
        }
        for token in [json!(1), json!(true), json!(["fixture"]), json!("  ")] {
            let body = json!({"ok":true,"token":token}).to_string();
            let (result, _) = exchange(vec![(200, "", &body)], |url| {
                create_session(url, &Fields::new(), mode)
            });
            assert!(result.is_err(), "accepted malformed token: {token}");
        }
    }
}

#[test]
fn file_requires_boolean_success_even_if_the_size_matches() {
    let path = tempfile::tempdir().unwrap();
    std::fs::write(path.path().join("fixture"), b"test").unwrap();
    for (flag, size) in [
        (json!("false"), json!(4)),
        (json!(1), json!(4)),
        (json!([true]), json!(4)),
        (json!(true), json!(4.5)),
        (json!(true), json!("private-marker")),
    ] {
        let body = json!({"ok":flag,"size":size,"error":"private-marker"}).to_string();
        let reply = (200, "", body.as_str());
        let (result, calls) = exchange(vec![reply, reply], |url| {
            FolderUpload {
                local_folder: path.path(),
                directory: "test",
                remote_path: "synthetic",
                base_url: url,
                token: "fixture",
                filenames: None,
            }
            .run(&mut Observer::default())
        });
        assert!(result.is_err(), "accepted malformed file receipt: {body}");
        assert!(!result.unwrap_err().to_string().contains("private-marker"));
        assert_eq!(calls.len(), 2);
    }
}

#[test]
fn session_request_strips_caller_archive_tag_on_non_default_url() {
    let mut metadata = Fields::new();
    metadata.insert("dongleId".into(), Value::Text("0123456789abcdef".into()));
    metadata.insert(
        "archiveTag".into(),
        Value::Text("supplied-by-caller".into()),
    );
    let reply = (200, "", r#"{"ok":true,"token":"short-lived-session"}"#);

    let (token, calls) = exchange(vec![reply], |url| {
        create_session(url, &metadata, SessionMode::Async)
    });
    assert_eq!(token.unwrap(), "short-lived-session");
    assert_eq!(calls.len(), 1);
    assert!(calls[0].0.starts_with("POST /api/v1/session "));
    let body: serde_json::Value = serde_json::from_slice(&calls[0].1).unwrap();
    assert_eq!(body["deviceId"], "0123456789abcdef");
    assert_eq!(body["purpose"], "dashcam");
    assert!(body.get("archiveTag").is_none());

    let (token, calls) = exchange(vec![reply], |url| {
        create_session_with_purpose(url, &metadata, "tmux", SessionMode::Sync)
    });
    assert_eq!(token.unwrap(), "short-lived-session");
    assert_eq!(calls.len(), 1);
    assert!(calls[0].0.starts_with("POST /api/v1/session "));
    let body: serde_json::Value = serde_json::from_slice(&calls[0].1).unwrap();
    assert_eq!(body["deviceId"], "0123456789abcdef");
    assert_eq!(body["purpose"], "tmux");
    assert!(body.get("archiveTag").is_none());
}
