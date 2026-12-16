//! Native providers used only by the device collector and its owned upload child.
use super::{
    collector::{Collector, Provider},
    store,
};
use openpilot_logging::{Fields, Value};
use std::{
    collections::BTreeMap,
    env, fs, io,
    os::unix::process::CommandExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    thread,
    time::Duration,
};

pub struct Native {
    pub executable: PathBuf,
    pub launcher: PathBuf,
    pub tmux: PathBuf,
}
struct UploadChild(std::process::Child);
impl Drop for UploadChild {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
impl Native {
    pub fn start() -> io::Result<Collector> {
        let data = env::var_os("CARROT_DATA_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| "/data/carrot".into());
        Collector::start(
            data.join("process_crashes"),
            openpilot_process_supervision::crash::SOCKET_PATH.into(),
            Arc::new(Self {
                executable: env::current_exe()?,
                launcher: env::current_exe()?.with_file_name("openpilot-process-child"),
                tmux: "tmux".into(),
            }),
        )
    }
}
impl Provider for Native {
    fn capture(&self, event: &Fields) -> io::Result<String> {
        let mut argv = vec![
            self.tmux.clone().into_os_string(),
            "capture-pane".into(),
            "-p".into(),
            "-J".into(),
            "-S".into(),
            "-1000".into(),
        ];
        if let Some(pane) = store::text(event, "pane").filter(|pane| !pane.is_empty()) {
            argv.extend(["-t".into(), pane.into()]);
        }
        let result = env::current_dir()
            .map_err(openpilot_process_supervision::CaptureError::Io)
            .and_then(|cwd| {
                openpilot_process_supervision::CapturedCommand {
                    launcher: self.launcher.clone(),
                    cwd,
                    argv,
                }
                .capture(Duration::from_secs(3), None)
            });
        let failure = match result {
            Ok(output) if output.status.success() => return Ok(store::tail(&output.stdout)),
            Ok(_) => "CalledProcessError",
            Err(openpilot_process_supervision::CaptureError::Timeout { .. }) => "TimeoutExpired",
            Err(openpilot_process_supervision::CaptureError::Io(error))
            | Err(openpilot_process_supervision::CaptureError::Launch(
                openpilot_process_supervision::Error::Io(error),
            )) => match error.kind() {
                io::ErrorKind::NotFound => "FileNotFoundError",
                io::ErrorKind::PermissionDenied => "PermissionError",
                _ => "OSError",
            },
            Err(_) => "OSError",
        };
        Ok(format!(
            "Tmux capture unavailable: {failure}. Exit metadata retained.\n"
        ))
    }
    fn payload(&self, event: &Fields) -> io::Result<Fields> {
        let params = openpilot_params::Params::for_runtime().map_err(io::Error::other)?;
        let mut payload: Fields = [("tmux_why".into(), Value::Text("process_crash".into()))]
            .into_iter()
            .collect();
        for (field, key) in [
            ("car_name", "CarName"),
            ("git_branch", "GitBranch"),
            ("git_commit", "GitCommit"),
            ("git_commit_date", "GitCommitDate"),
            ("github_id", "GithubUsername"),
            ("git_remote", "GitRemote"),
            ("dongle_id", "DongleId"),
            ("device_serial", "HardwareSerial"),
        ] {
            let value = store::text(event, field)
                .filter(|v| !v.is_empty())
                .map(str::to_owned);
            let value = match value {
                Some(v) => v,
                None => params
                    .get(key)
                    .map_err(io::Error::other)?
                    .map(|v| String::from_utf8_lossy(&v).into_owned())
                    .unwrap_or_default(),
            };
            payload.insert(field.into(), Value::Text(value));
        }
        Ok(payload)
    }
    fn upload(
        &self,
        target: &str,
        _payload: &Fields,
        path: &Path,
        stop: &AtomicBool,
    ) -> io::Result<bool> {
        if stop.load(Ordering::Relaxed) {
            return Ok(false);
        }
        let child = Command::new(&self.executable)
            .arg("--process-crash-upload")
            .arg(target)
            .arg(path.with_extension("json"))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .process_group(0)
            .spawn()?;
        let mut child = UploadChild(child);
        // Keep HTTP entirely outside the collector. Cancellation kills/reaps this
        // owner even during DNS/TLS/slow response, preserving manager shutdown.
        loop {
            match child.0.try_wait() {
                Ok(Some(status)) => break Ok(status.success()),
                Err(error) => break Err(error),
                Ok(None) => {}
            }
            if stop.load(Ordering::Relaxed) {
                break Ok(false);
            }
            thread::sleep(Duration::from_millis(20));
        }
    }
}

pub fn upload_child(target: &str, path: &Path) -> io::Result<bool> {
    if target != "dsm" {
        return Err(io::Error::other("invalid crash upload destination"));
    }
    if env::var("FAKEUPLOAD").as_deref() == Ok("1") {
        return Ok(false);
    }
    let report = store::fields(&fs::read(path)?)?;
    let Some(Value::Object(payload)) = report.get("payload") else {
        return Err(io::Error::other("invalid crash payload"));
    };
    upload_dsm_to(openpilot_web_upload::DEFAULT_WEB_UPLOAD_URL, payload, path)
}

fn dsm_endpoint(base: &str, session_token: &str) -> io::Result<openpilot_web_upload::Target> {
    let token = session_token.trim();
    if token.is_empty() {
        return Err(io::Error::other("NAS upload session is required"));
    }
    let url =
        openpilot_web_upload::api_url(base, &["tmux", "upload"]).map_err(io::Error::other)?;
    Ok(openpilot_web_upload::Target {
        url,
        headers: BTreeMap::from([("Authorization".into(), format!("Bearer {token}"))]),
    })
}

fn upload_dsm_to(base: &str, payload: &Fields, path: &Path) -> io::Result<bool> {
    let token = openpilot_web_upload::create_session_with_purpose(
        base,
        payload,
        "tmux",
        openpilot_web_upload::SessionMode::Sync,
    )
    .map_err(io::Error::other)?;
    let endpoint = dsm_endpoint(base, &token)?;
    let response = openpilot_web_upload::TmuxUpload {
        target: &endpoint,
        payload,
        tmux_path: &path.with_extension("txt"),
        settings_path: None,
    }
    .post()
    .map_err(io::Error::other)?;
    Ok((200..300).contains(&response.status))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    #[test]
    fn owned_capture_argv_missing_provider_and_timeout_keep_metadata() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("tmux-provider");
        let mut native = Native {
            executable: PathBuf::new(),
            launcher: env::var_os("OPENPILOT_CRASH_CAPTURE_LAUNCHER")
                .map(PathBuf::from)
                .unwrap_or_else(|| {
                    env::current_exe()
                        .unwrap()
                        .parent()
                        .unwrap()
                        .parent()
                        .unwrap()
                        .join("openpilot-process-child")
                }),
            tmux: path.clone(),
        };
        let event = store::fields(br#"{"pane":"owned:0.0"}"#).unwrap();
        assert_eq!(
            native.capture(&event).unwrap(),
            "Tmux capture unavailable: FileNotFoundError. Exit metadata retained.\n"
        );
        fs::write(&path, "#!/bin/sh\nprintf '%s\\n' \"$@\"\n").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(
            native.capture(&event).unwrap(),
            "capture-pane\n-p\n-J\n-S\n-1000\n-t\nowned:0.0\n"
        );
        fs::write(&path, "#!/bin/sh\nexit 7\n").unwrap();
        assert_eq!(
            native.capture(&event).unwrap(),
            "Tmux capture unavailable: CalledProcessError. Exit metadata retained.\n"
        );
        fs::write(&path, "#!/bin/sh\nexec sleep 30\n").unwrap();
        let started = std::time::Instant::now();
        assert_eq!(
            native.capture(&event).unwrap(),
            "Tmux capture unavailable: TimeoutExpired. Exit metadata retained.\n"
        );
        assert!(started.elapsed() < Duration::from_secs(5));
        // Upload helper cancellation is independent of a blocked provider and
        // reaps its exact direct child; no HTTP/provider is contacted here.
        native.executable = path;
        let stop = Arc::new(AtomicBool::new(false));
        let cancel = Arc::clone(&stop);
        let task = thread::spawn(move || {
            thread::sleep(Duration::from_millis(100));
            cancel.store(true, Ordering::Relaxed);
        });
        let started = std::time::Instant::now();
        assert!(!native
            .upload(
                "dsm",
                &Fields::new(),
                &root.path().join("report.txt"),
                &stop
            )
            .unwrap());
        assert!(started.elapsed() < Duration::from_secs(2));
        task.join().unwrap();
    }

    struct EnvGuard {
        key: &'static str,
        previous: Option<std::ffi::OsString>,
    }

    impl EnvGuard {
        fn new(key: &'static str) -> Self {
            Self {
                key,
                previous: env::var_os(key),
            }
        }
    }

    impl Drop for EnvGuard {
        fn drop(&mut self) {
            match &self.previous {
                Some(value) => env::set_var(self.key, value),
                None => env::remove_var(self.key),
            }
        }
    }

    fn receive_http(stream: &mut std::net::TcpStream) -> (String, Vec<u8>) {
        use std::io::{BufRead, BufReader, Read};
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
            .find_map(|s| s.strip_prefix("content-length:"))
        {
            body.resize(size.trim().parse().unwrap(), 0);
            reader.read_exact(&mut body).unwrap();
        }
        (header, body)
    }

    fn exchange<T>(
        replies: Vec<(u16, &str)>,
        run: impl FnOnce(&str) -> T,
    ) -> (T, Vec<(String, Vec<u8>)>) {
        use std::{io::Write, net::TcpListener, time::Instant};
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        listener.set_nonblocking(true).unwrap();
        thread::scope(|scope| {
            let worker = scope.spawn(|| {
                let mut received = Vec::new();
                for (code, body) in replies {
                    let deadline = Instant::now() + Duration::from_secs(5);
                    let mut stream = loop {
                        if let Ok((stream, _)) = listener.accept() {
                            break stream;
                        }
                        assert!(Instant::now() < deadline, "expected another loopback request");
                        thread::sleep(Duration::from_millis(2));
                    };
                    received.push(receive_http(&mut stream));
                    write!(
                        stream,
                        "HTTP/1.1 {code} Mock\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
                        body.len()
                    )
                    .unwrap();
                }
                drop(listener);
                received
            });
            let result = run(&base);
            (result, worker.join().unwrap())
        })
    }

    #[test]
    fn dsm_endpoint_requires_non_empty_bearer_token_without_carrot_logs_fallback() {
        let base = openpilot_web_upload::DEFAULT_WEB_UPLOAD_URL;
        assert!(dsm_endpoint(base, "").is_err());
        assert!(dsm_endpoint(base, "  \t\n").is_err());

        let target = dsm_endpoint(base, " sess-123 ").unwrap();
        assert_eq!(
            target.url,
            format!("{}/api/v1/tmux/upload", base.trim_end_matches('/'))
        );
        assert_eq!(
            target.headers.get("Authorization").map(String::as_str),
            Some("Bearer sess-123")
        );
    }

    #[test]
    fn upload_child_rejects_retired_carrot_logs_and_honors_fakeupload() {
        let _fake = EnvGuard::new("FAKEUPLOAD");
        let _url = EnvGuard::new("CARROT_WEB_UPLOAD_URL");
        let _tok = EnvGuard::new("CARROT_WEB_UPLOAD_TOKEN");
        let _tmux = EnvGuard::new("CARROT_TMUX_WEB_UPLOAD_URL");

        env::set_var("CARROT_WEB_UPLOAD_URL", "https://override.invalid");
        env::set_var("CARROT_WEB_UPLOAD_TOKEN", "static-override-token");
        env::set_var("CARROT_TMUX_WEB_UPLOAD_URL", "https://logs.invalid/upload");

        let root = tempfile::tempdir().unwrap();
        let json_path = root.path().join("1-2-3.json");

        env::remove_var("FAKEUPLOAD");
        assert!(upload_child("carrot_logs", &json_path).is_err());
        assert!(upload_child("unknown", &json_path).is_err());

        env::set_var("FAKEUPLOAD", "1");
        assert!(upload_child("carrot_logs", &json_path).is_err());
        assert!(!upload_child("dsm", &json_path).unwrap());
    }

    #[test]
    fn upload_dsm_to_creates_tmux_session_and_uploads_with_bearer_token() {
        let root = tempfile::tempdir().unwrap();
        let json_path = root.path().join("1-2-3.json");
        let txt_path = root.path().join("1-2-3.txt");
        fs::write(&txt_path, "saved crash snapshot").unwrap();
        let payload: Fields = [
            ("tmux_why".into(), Value::Text("process_crash".into())),
            ("dongle_id".into(), Value::Text("test-dongle".into())),
        ]
        .into_iter()
        .collect();

        let (delivered, requests) = exchange(
            vec![
                (200, r#"{"ok":true,"token":"session-token-123"}"#),
                (200, r#"{"ok":true}"#),
            ],
            |base| upload_dsm_to(base, &payload, &json_path),
        );
        assert!(delivered.unwrap());
        assert_eq!(requests.len(), 2);

        let (session_header, session_body) = &requests[0];
        assert!(session_header.starts_with("POST /api/v1/session "));
        assert!(!session_header.to_ascii_lowercase().contains("authorization:"));
        let session_json: serde_json::Value = serde_json::from_slice(session_body).unwrap();
        assert_eq!(session_json["purpose"], "tmux");

        let (upload_header, upload_body) = &requests[1];
        assert!(upload_header.starts_with("POST /api/v1/tmux/upload "));
        assert!(upload_header
            .to_ascii_lowercase()
            .lines()
            .any(|line| line.trim() == "authorization: bearer session-token-123"));
        assert!(String::from_utf8_lossy(upload_body).contains("saved crash snapshot"));

        // Empty session token must fail without falling back to an unauthenticated upload.
        let (rejected, rejected_requests) =
            exchange(vec![(200, r#"{"ok":true,"token":""}"#)], |base| {
                upload_dsm_to(base, &payload, &json_path)
            });
        assert!(rejected.is_err());
        assert_eq!(rejected_requests.len(), 1);
    }
}
