//! Bounded, read-only eGPU evidence appended by tmux capture workers.
//! Mirrors `openpilot/common/egpu_diagnostics.py`.
use regex::Regex;
use serde_json::{json, Map, Value};
use std::{
    collections::VecDeque,
    env,
    fs::{self, File, OpenOptions},
    io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Write},
    os::unix::process::ExitStatusExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::OnceLock,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const LIMIT: usize = 64 * 1024;
const PARAM_KEYS: [&str; 8] = [
    "UsbGpuPresent",
    "UsbGpuHardwareSeen",
    "UsbGpuCompiled",
    "UsbGpuLoading",
    "UsbGpuActive",
    "UsbGpuStartupFailed",
    "GitCommit",
    "GitBranch",
];
pub(crate) const MARKER: &str = "\n===== EGPU DIAGNOSTICS v1 =====\n";
const END_MARKER: &str = "\n===== END EGPU DIAGNOSTICS =====\n";

fn credential_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)token|password|authorization|cookie|secret").expect("valid regex")
    })
}

fn url_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r#"https?://[^\s"'<>]+"#).expect("valid regex"))
}

fn kernel_usb_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)usb|pcie|xhci|over.?current|voltage|unavailable|permitted|denied")
            .expect("valid regex")
    })
}

fn kernel_usb_line_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)usb|pcie|xhci|over.?current|voltage|unavailable|permitted|denied|^exit=")
            .expect("valid regex")
    })
}

fn download_error_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)error|failed|unavailable|reject|precompiled|certificate|download")
            .expect("valid regex")
    })
}

fn io_error_name(error: &io::Error) -> &'static str {
    match error.kind() {
        io::ErrorKind::NotFound => "FileNotFoundError",
        io::ErrorKind::PermissionDenied => "PermissionError",
        io::ErrorKind::IsADirectory => "IsADirectoryError",
        _ => "OSError",
    }
}

fn tail_chars(text: &str, limit: usize) -> &str {
    let mut iter = text.char_indices().rev();
    match iter.nth(limit) {
        Some((idx, ch)) => &text[idx + ch.len_utf8()..],
        None => text,
    }
}

fn is_sha256(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn is_safe_model_filename(name: &str) -> Option<(&str, &str)> {
    let (stem, ext) = if let Some(stem) = name.strip_suffix(".onnx") {
        (stem, ".onnx")
    } else if let Some(stem) = name.strip_suffix(".pkl") {
        (stem, ".pkl")
    } else {
        return None;
    };
    if !stem.is_empty()
        && stem
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    {
        Some((stem, ext))
    } else {
        None
    }
}

fn is_safe_runtime_dir(name: &str) -> bool {
    let Some(hex) = name.strip_prefix("runtime-") else {
        return false;
    };
    hex.len() == 16
        && hex
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

pub(crate) fn redact(text: &str) -> String {
    let cred = credential_regex();
    let lines: Vec<&str> = text
        .lines()
        .map(|line| {
            if cred.is_match(line) {
                "[credential line omitted]"
            } else {
                line
            }
        })
        .collect();
    url_regex()
        .replace_all(&lines.join("\n"), "[URL omitted]")
        .into_owned()
}

fn redact_values(value: Value) -> Value {
    match value {
        Value::String(text) => Value::String(redact(&text)),
        Value::Array(items) => Value::Array(items.into_iter().map(redact_values).collect()),
        Value::Object(entries) => Value::Object(
            entries
                .into_iter()
                .map(|(k, v)| (k, redact_values(v)))
                .collect(),
        ),
        other => other,
    }
}

fn read_text(path: &Path, limit: usize, tail: bool) -> String {
    let read = || -> io::Result<String> {
        let mut file = File::open(path)?;
        if tail {
            let size = file.metadata()?.len();
            file.seek(SeekFrom::Start(size.saturating_sub(limit as u64)))?;
        }
        let mut data = Vec::new();
        file.take(limit as u64).read_to_end(&mut data)?;
        Ok(String::from_utf8_lossy(&data).into_owned())
    };
    match read() {
        Ok(text) => text,
        Err(error) => format!("[unavailable: {}]", io_error_name(&error)),
    }
}

fn read_json(path: &Path) -> Map<String, Value> {
    let text = read_text(path, LIMIT, false);
    match serde_json::from_str::<Value>(&text) {
        Ok(Value::Object(map)) => map,
        Ok(_) => {
            let mut err = Map::new();
            err.insert("read_error".into(), Value::String("not an object".into()));
            err
        }
        Err(_) => {
            let mut err = Map::new();
            err.insert(
                "read_error".into(),
                Value::String("missing, unreadable, oversized or invalid JSON".into()),
            );
            err
        }
    }
}

fn select(value: &Map<String, Value>, keys: &[&str]) -> Map<String, Value> {
    let mut out = Map::new();
    for &key in keys {
        if let Some(item) = value.get(key) {
            match item {
                Value::String(text) => {
                    out.insert(key.into(), Value::String(tail_chars(text, 8192).to_owned()));
                }
                Value::Number(_) | Value::Bool(_) | Value::Null => {
                    out.insert(key.into(), item.clone());
                }
                Value::Array(_) | Value::Object(_) => {}
            }
        }
    }
    out
}

fn read_bounded_line(
    reader: &mut impl BufRead,
    max_bytes: usize,
    out: &mut Vec<u8>,
) -> io::Result<usize> {
    out.clear();
    let mut total = 0;
    loop {
        let buf = reader.fill_buf()?;
        if buf.is_empty() {
            break;
        }
        let take = buf.len().min(max_bytes - total);
        if let Some(pos) = buf[..take].iter().position(|&b| b == b'\n') {
            out.extend_from_slice(&buf[..=pos]);
            reader.consume(pos + 1);
            total += pos + 1;
            break;
        }
        out.extend_from_slice(&buf[..take]);
        reader.consume(take);
        total += take;
        if total >= max_bytes {
            break;
        }
    }
    Ok(total)
}

fn command_tail(
    program: &str,
    args: &[&str],
    cwd: Option<&Path>,
    pattern: Option<&Regex>,
) -> String {
    let run = || -> Result<String, &'static str> {
        let out = tempfile::tempfile().map_err(|_| "OSError")?;
        let err = out.try_clone().map_err(|_| "OSError")?;
        let mut reader = out.try_clone().map_err(|_| "OSError")?;
        let mut cmd = Command::new(program);
        cmd.args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::from(out))
            .stderr(Stdio::from(err));
        if let Some(dir) = cwd {
            cmd.current_dir(dir);
        }
        let mut child = cmd.spawn().map_err(|e| io_error_name(&e))?;
        let deadline = Instant::now() + Duration::from_secs(2);
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break status,
                Ok(None) => {
                    if Instant::now() >= deadline {
                        let _ = child.kill();
                        let _ = child.wait();
                        return Err("TimeoutExpired");
                    }
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(_) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err("OSError");
                }
            }
        };
        let code = status
            .code()
            .or_else(|| status.signal().map(|sig| -sig))
            .unwrap_or(-1);
        let data = if let Some(regex) = pattern {
            reader.seek(SeekFrom::Start(0)).map_err(|_| "OSError")?;
            let mut buf_reader = BufReader::new(reader);
            let mut line_bytes = Vec::new();
            let mut matched: VecDeque<String> = VecDeque::with_capacity(200);
            while read_bounded_line(&mut buf_reader, 8192, &mut line_bytes)
                .map_err(|_| "OSError")?
                > 0
            {
                let text = String::from_utf8_lossy(&line_bytes).into_owned();
                if regex.is_match(&text) {
                    if matched.len() == 200 {
                        matched.pop_front();
                    }
                    matched.push_back(text);
                }
            }
            let joined: String = matched.into_iter().collect();
            tail_chars(&joined, LIMIT).to_owned()
        } else {
            let end = reader.seek(SeekFrom::End(0)).map_err(|_| "OSError")?;
            reader
                .seek(SeekFrom::Start(end.saturating_sub(LIMIT as u64)))
                .map_err(|_| "OSError")?;
            let mut buf = Vec::new();
            reader
                .take(LIMIT as u64)
                .read_to_end(&mut buf)
                .map_err(|_| "OSError")?;
            String::from_utf8_lossy(&buf).into_owned()
        };
        Ok(format!("exit={code}\n{data}"))
    };
    match run() {
        Ok(text) => text,
        Err(kind) => format!("[unavailable: {kind}]"),
    }
}

pub(crate) fn collect_report(
    cache: &Path,
    params: &Path,
    usb_root: &Path,
    repo: &Path,
    update_log: &Path,
) -> Value {
    let captured_unix = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0);
    let captured_monotonic = crate::egpu_library::monotonic();

    let mut param_map = Map::new();
    for key in PARAM_KEYS {
        param_map.insert(
            key.into(),
            Value::String(read_text(&params.join(key), 256, false).trim().to_owned()),
        );
    }

    let status = select(
        &read_json(&cache.join("status.json")),
        &[
            "state",
            "detail",
            "error_code",
            "retry_count",
            "retry_in_seconds",
            "sha256",
            "downloaded_bytes",
            "total_bytes",
            "updated_at",
            "read_error",
        ],
    );

    let mut report = Map::new();
    report.insert("schema_version".into(), json!(1));
    report.insert("captured_unix".into(), json!(captured_unix));
    report.insert("captured_monotonic".into(), json!(captured_monotonic));
    report.insert("params".into(), Value::Object(param_map));
    report.insert(
        "git_head".into(),
        Value::String(command_tail("git", &["rev-parse", "HEAD"], Some(repo), None)),
    );
    report.insert(
        "git_changed_files".into(),
        Value::String(command_tail(
            "git",
            &["diff", "HEAD", "--name-only"],
            Some(repo),
            None,
        )),
    );
    report.insert("status".into(), Value::Object(status));

    let state = read_json(&cache.join("state.json"));
    let active = state.get("active").and_then(Value::as_object);
    let active_model = match active {
        Some(active_map) => Value::Object(select(
            active_map,
            &["model_id", "sha256", "filename", "size"],
        )),
        None => state
            .get("read_error")
            .cloned()
            .unwrap_or_else(|| Value::String("no active model".into())),
    };
    report.insert("active_model".into(), active_model);

    let active_sha = active
        .and_then(|map| map.get("sha256"))
        .and_then(Value::as_str);
    if let (Some(active_map), Some(sha)) = (active, active_sha.filter(|sha| is_sha256(sha))) {
        if let Some((stem, ext)) = active_map
            .get("filename")
            .and_then(Value::as_str)
            .and_then(is_safe_model_filename)
        {
            let source = cache.join(format!("{stem}-{}{ext}", &sha[..16]));
            let exists = source.is_file();
            let bytes = if exists {
                fs::metadata(&source).ok().map(|m| m.len())
            } else {
                None
            };
            report.insert(
                "active_source".into(),
                json!({
                    "exists": exists,
                    "bytes": bytes,
                    "expected_bytes": active_map.get("size").cloned().unwrap_or(Value::Null),
                }),
            );
        }
    }

    let mut roots: Vec<PathBuf> = fs::read_dir(cache.join("precompiled"))
        .ok()
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| {
            path.is_dir()
                && path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(is_sha256)
        })
        .collect();
    roots.sort();
    roots.sort_by_key(|path| path.file_name().and_then(|name| name.to_str()) != active_sha);

    let mut artifacts = Vec::new();
    for root in roots.into_iter().take(4) {
        let root_name = root
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or_default()
            .to_owned();
        let installed = read_json(&root.join("installed.json"));
        let runtime_name = installed
            .get("runtime_directory")
            .and_then(Value::as_str)
            .unwrap_or("");
        let runtime_safe = is_safe_runtime_dir(runtime_name);
        let entry = if installed.get("format").and_then(Value::as_str) == Some("comma-generic-onnx")
        {
            "examples/openpilot/compile_warp.py"
        } else {
            "model_runtime.py"
        };
        let model_file = root.join("model.pkl");
        let model_exists = model_file.is_file();
        let model_bytes = if model_exists {
            fs::metadata(&model_file).ok().map(|m| m.len())
        } else {
            None
        };
        let failure = read_json(&root.join("last_failure.json"));
        let mut failure_report = select(
            &failure,
            &[
                "time",
                "phase",
                "rejected",
                "pickle_sha256",
                "error",
                "boot_id",
                "read_error",
            ],
        );
        if let Some(worker) = failure.get("worker").and_then(Value::as_object) {
            failure_report.insert(
                "worker".into(),
                Value::Object(select(
                    worker,
                    &[
                        "pid",
                        "stage",
                        "frame",
                        "stage_age_ms",
                        "thread_cpu_seconds",
                        "thread_id",
                        "stat",
                        "schedstat",
                        "wchan",
                    ],
                )),
            );
        }
        let pickle = installed
            .get("pickle")
            .and_then(Value::as_object)
            .map(|p| select(p, &["sha256", "size"]))
            .unwrap_or_default();
        let catalog = select(
            &installed,
            &["format", "gpu_arch", "runtime_directory", "read_error"],
        );
        artifacts.push(json!({
            "model_sha256": root_name,
            "is_active": Some(root_name.as_str()) == active_sha,
            "model_exists": model_exists,
            "model_bytes": model_bytes,
            "pickle": Value::Object(pickle),
            "catalog": Value::Object(catalog),
            "runtime_entry_exists": runtime_safe && root.join(runtime_name).join(entry).is_file(),
            "runtime_tinygrad_exists": runtime_safe && root.join(runtime_name).join("tinygrad/__init__.py").is_file(),
            "rejected": root.join("rejected").exists(),
            "rejected_hash": read_text(&root.join("rejected"), 128, false).trim().to_owned(),
            "last_failure": Value::Object(failure_report),
            "boot_validation_exists": root.join("boot_validation.json").is_file(),
        }));
    }
    report.insert("artifacts".into(), Value::Array(artifacts));

    let mut usb_entries: Vec<PathBuf> = fs::read_dir(usb_root)
        .ok()
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .collect();
    usb_entries.sort();
    let mut usb_devices = Vec::new();
    for device in usb_entries {
        let vendor = read_text(&device.join("idVendor"), 16, false)
            .trim()
            .to_lowercase();
        let product = read_text(&device.join("idProduct"), 16, false)
            .trim()
            .to_lowercase();
        if matches!(
            (vendor.as_str(), product.as_str()),
            ("add1", "0001") | ("3801", "0001")
        ) {
            let mut item = Map::new();
            item.insert(
                "port".into(),
                Value::String(
                    device
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_default(),
                ),
            );
            item.insert("vendor".into(), Value::String(vendor));
            item.insert("product".into(), Value::String(product));
            for key in [
                "speed",
                "authorized",
                "power/runtime_status",
                "power/control",
            ] {
                item.insert(
                    key.into(),
                    Value::String(read_text(&device.join(key), 128, false).trim().to_owned()),
                );
            }
            usb_devices.push(Value::Object(item));
        }
    }
    report.insert("usb_devices".into(), Value::Array(usb_devices));

    let kernel = command_tail("dmesg", &[], None, Some(kernel_usb_regex()));
    let kernel_line_re = kernel_usb_line_regex();
    let kernel_filtered = kernel
        .lines()
        .filter(|line| kernel_line_re.is_match(line))
        .collect::<Vec<_>>()
        .join("\n");
    report.insert(
        "kernel_usb_tail".into(),
        Value::String(tail_chars(&kernel_filtered, 12_000).to_owned()),
    );

    let dl_re = download_error_regex();
    let dl_filtered = read_text(update_log, LIMIT, true)
        .lines()
        .filter(|line| dl_re.is_match(line))
        .collect::<Vec<_>>()
        .join("\n");
    report.insert(
        "download_error_tail".into(),
        Value::String(tail_chars(&dl_filtered, 8_000).to_owned()),
    );
    report.insert(
        "limits".into(),
        Value::String(
            "No model hashing, GPU initialization, reset or network probe. Missing evidence does not prove hardware health.".into(),
        ),
    );
    Value::Object(report)
}

pub(crate) fn append_report_with(
    tmux_path: &Path,
    cache: &Path,
    params: &Path,
    usb_root: &Path,
    repo: &Path,
    update_log: &Path,
) -> bool {
    let write = || -> io::Result<()> {
        let report = redact_values(collect_report(cache, params, usb_root, repo, update_log));
        let payload = serde_json::to_string_pretty(&report)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
        let mut tmux = OpenOptions::new()
            .create(true)
            .append(true)
            .open(tmux_path)?;
        write!(tmux, "{MARKER}{payload}{END_MARKER}")?;

        let parent = tmux_path.parent().unwrap_or_else(|| Path::new("."));
        let destination = tmux_path.with_file_name("egpu_diagnostics.json");
        let mut temporary = tempfile::Builder::new()
            .prefix(".egpu-")
            .tempfile_in(parent)?;
        temporary.write_all(payload.as_bytes())?;
        temporary.write_all(b"\n")?;
        temporary.persist(destination).map_err(|e| e.error)?;
        Ok(())
    };
    match write() {
        Ok(()) => true,
        Err(error) => {
            if let Ok(mut tmux) = OpenOptions::new()
                .create(true)
                .append(true)
                .open(tmux_path)
            {
                let _ = writeln!(tmux, "{MARKER}collection failed: {}", io_error_name(&error));
            }
            false
        }
    }
}

/// Persist evidence and attach it to the captured tmux log; never block capture on failure.
pub(crate) fn append_report(tmux_path: &Path, repo: &Path) -> bool {
    let cache = env::var_os("CARROT_BIG_MODEL_DIR")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/data/media/0/carrot/models"));
    append_report_with(
        tmux_path,
        &cache,
        Path::new("/data/params/d"),
        Path::new("/sys/bus/usb/devices"),
        repo,
        Path::new("/tmp/big_model_update.log"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redact_strips_credentials_and_urls() {
        let sample = concat!(
            "normal line\n",
            "Authorization: Bearer super-secret\n",
            "password=123\n",
            "Cookie: sid=abc\n",
            "fetch failed https://example.com/private?a=1 ok\n",
            "plain http://127.0.0.1:8080/path end"
        );
        let cleaned = redact(sample);
        assert!(cleaned.contains("normal line"));
        assert!(!cleaned.contains("super-secret"));
        assert!(!cleaned.contains("password=123"));
        assert!(!cleaned.contains("sid=abc"));
        assert!(!cleaned.contains("https://example.com"));
        assert!(!cleaned.contains("http://127.0.0.1"));
        assert_eq!(cleaned.matches("[credential line omitted]").count(), 3);
        assert_eq!(cleaned.matches("[URL omitted]").count(), 2);
    }

    #[test]
    fn append_report_attaches_redacted_diagnostics_and_writes_json_snapshot() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let cache = root.join("cache");
        let params = root.join("params");
        let usb = root.join("usb");
        let repo = root.join("repo");
        let update_log = root.join("big_model_update.log");
        let tmux = root.join("tmux.log");

        let active_sha = "a".repeat(64);
        let other_sha = "b".repeat(64);
        let active_dir = cache.join("precompiled").join(&active_sha);
        let other_dir = cache.join("precompiled").join(&other_sha);
        fs::create_dir_all(&active_dir).unwrap();
        fs::create_dir_all(&other_dir).unwrap();
        fs::create_dir_all(&params).unwrap();
        fs::create_dir_all(usb.join("2-1/power")).unwrap();
        fs::create_dir_all(usb.join("9-9")).unwrap();
        fs::create_dir_all(&repo).unwrap();

        fs::write(params.join("UsbGpuPresent"), "1\n").unwrap();
        fs::write(params.join("GitBranch"), "main\n").unwrap();
        fs::write(
            cache.join("status.json"),
            json!({
                "state": "error",
                "detail": "download failed from https://mirror.example/model.onnx",
                "sha256": active_sha,
            })
            .to_string(),
        )
        .unwrap();
        fs::write(
            cache.join("state.json"),
            json!({
                "active": {
                    "model_id": "n16",
                    "sha256": active_sha,
                    "filename": "model.onnx",
                    "size": 5
                }
            })
            .to_string(),
        )
        .unwrap();
        fs::write(cache.join("model-aaaaaaaaaaaaaaaa.onnx"), b"12345").unwrap();
        fs::write(active_dir.join("model.pkl"), b"pkl").unwrap();
        fs::write(
            active_dir.join("installed.json"),
            json!({
                "format": "comma-generic-onnx",
                "runtime_directory": "runtime-0123456789abcdef",
                "pickle": {"sha256": active_sha, "size": 3}
            })
            .to_string(),
        )
        .unwrap();
        fs::write(
            active_dir.join("last_failure.json"),
            json!({
                "phase": "boot_validation",
                "error": "token=leak-me\nworker failed",
                "worker": {"stage": "load", "pid": 42}
            })
            .to_string(),
        )
        .unwrap();
        fs::write(usb.join("2-1/idVendor"), "ADD1\n").unwrap();
        fs::write(usb.join("2-1/idProduct"), "0001\n").unwrap();
        fs::write(usb.join("2-1/speed"), "5000\n").unwrap();
        fs::write(usb.join("2-1/authorized"), "1\n").unwrap();
        fs::write(usb.join("2-1/power/runtime_status"), "active\n").unwrap();
        fs::write(usb.join("2-1/power/control"), "on\n").unwrap();
        fs::write(usb.join("9-9/idVendor"), "1234\n").unwrap();
        fs::write(usb.join("9-9/idProduct"), "5678\n").unwrap();
        fs::write(
            &update_log,
            "info ok\ndownload error from https://host.invalid/file\nsecret=must-omit\n",
        )
        .unwrap();
        fs::write(&tmux, "captured pane output\n").unwrap();

        assert!(append_report_with(
            &tmux,
            &cache,
            &params,
            &usb,
            &repo,
            &update_log
        ));

        let combined = fs::read_to_string(&tmux).unwrap();
        assert!(combined.starts_with("captured pane output\n"));
        assert!(combined.contains(MARKER));
        assert!(combined.contains(END_MARKER));
        assert!(!combined.contains("leak-me"));
        assert!(!combined.contains("must-omit"));
        assert!(!combined.contains("https://mirror.example"));
        assert!(!combined.contains("https://host.invalid"));

        let saved: Value =
            serde_json::from_str(&fs::read_to_string(root.join("egpu_diagnostics.json")).unwrap())
                .unwrap();
        assert_eq!(saved["schema_version"], 1);
        assert_eq!(saved["params"]["UsbGpuPresent"], "1");
        assert_eq!(saved["params"]["GitBranch"], "main");
        assert_eq!(saved["active_source"]["exists"], true);
        assert_eq!(saved["active_source"]["bytes"], 5);
        assert_eq!(saved["artifacts"][0]["model_sha256"], active_sha);
        assert_eq!(saved["artifacts"][0]["is_active"], true);
        assert_eq!(saved["artifacts"][0]["last_failure"]["worker"]["stage"], "load");
        assert_eq!(saved["usb_devices"].as_array().unwrap().len(), 1);
        assert_eq!(saved["usb_devices"][0]["port"], "2-1");
        assert_eq!(saved["usb_devices"][0]["vendor"], "add1");
        assert!(saved["status"]["detail"]
            .as_str()
            .unwrap()
            .contains("[URL omitted]"));
    }
}
