use crate::{
    config::Config,
    http::{decode_request, Application},
    params::Backend,
    web_sound::Shutdown,
    web_sound_http::Sessions,
    Error,
};
use bytes::Bytes;
use futures_util::StreamExt;
use http_body_util::{BodyExt, Full};
use hyper::{header, Method, Response, StatusCode};
use hyper_util::rt::TokioIo;
use openpilot_params::Params;
use openpilot_ssikssik::USB;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    convert::Infallible,
    fs,
    net::{Ipv4Addr, SocketAddr},
    path::Path,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::watch,
    task::JoinSet,
};
use tokio_tungstenite::{
    tungstenite::{protocol::frame::coding::CloseCode, Message},
    WebSocketStream,
};

type WsClient = WebSocketStream<TcpStream>;

struct HttpResponse {
    status: u16,
    headers: BTreeMap<String, String>,
    body: Vec<u8>,
}

impl HttpResponse {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .get(&name.to_ascii_lowercase())
            .map(String::as_str)
    }

    fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }

    fn json(&self) -> Result<serde_json::Value, Error> {
        serde_json::from_slice(&self.body).map_err(err)
    }
}

fn err(error: impl std::fmt::Display) -> Error {
    Error::Source(error.to_string())
}

fn temp_config(root: &Path) -> Config {
    let repo = root.join("repo");
    let data = root.join("data");
    let settings = root.join("settings.json");
    let mut config = Config::at(&repo, &data, &settings);
    config.legacy_state = data.join("legacy_state");
    config.params_backup = data.join("params_backup.json");
    config
}

fn temp_terminal_config(root: &Path) -> crate::terminal::Config {
    crate::terminal::Config {
        launcher: root.join("missing-launcher"),
        cli: root.join("missing-cli"),
        cli_cwd: root.to_path_buf(),
        start_dir: root.to_path_buf(),
        motd_dir: root.join("motd.d"),
        motd_cache: root.join("motd.dynamic"),
        tmux_log: root.join("tmux.log"),
        web_session: "test-session".into(),
        capture_lines: 80,
    }
}

fn temp_support_config(
    root: &Path,
    web: &Path,
    terminal: Arc<crate::terminal::Service>,
) -> crate::support_terminal::Config {
    crate::support_terminal::Config {
        terminal,
        web: web.to_path_buf(),
        data: root.join("data"),
        repository: root.join("repo"),
        launcher: root.join("missing-launcher"),
        params: None,
        default_ttl: 1800,
        default_command_timeout: 30,
        public_delay: 3.0,
        shared_http: true,
    }
}

async fn new_test_app(config: Config) -> Result<Arc<Application>, Error> {
    let state = config.state.clone();
    let mut app = Application::new(config, Backend::memory(state));
    let app_mut = Arc::get_mut(&mut app)
        .ok_or_else(|| Error::Source("fresh Application Arc not unique".into()))?;
    if let Some(service) = app_mut.support_terminal.take() {
        service.shutdown().await?;
    }
    if let Some(service) = app_mut.terminal.take() {
        service.shutdown().await?;
    }
    if let Some(service) = app_mut.live.take() {
        service.shutdown().await?;
    }
    app_mut.live_error = None;
    Ok(app)
}

async fn shutdown_app(app: &Application) -> Result<(), Error> {
    if let Some(service) = &app.support_terminal {
        service.shutdown().await?;
    }
    if let Some(service) = &app.terminal {
        service.shutdown().await?;
    }
    if let Some(service) = &app.live {
        service.shutdown().await?;
    }
    if let Some(service) = &app.viz_can {
        service.shutdown().await?;
    }
    if let Some(service) = &app.web_navi {
        service.shutdown().await?;
    }
    if let Some(service) = &app.tools {
        service.shutdown().await?;
    }
    app.dashcam_sync_uploads.shutdown().await?;
    app.bluetooth_http.shutdown().await?;
    Ok(())
}

fn decode_chunked(mut raw: &[u8]) -> Result<Vec<u8>, Error> {
    let mut out = Vec::new();
    loop {
        let Some(pos) = raw.windows(2).position(|window| window == b"\r\n") else {
            return Err(Error::Source("malformed chunked response".into()));
        };
        let size_str = std::str::from_utf8(&raw[..pos])
            .map_err(err)?
            .split(';')
            .next()
            .unwrap_or("")
            .trim();
        let size = usize::from_str_radix(size_str, 16).map_err(err)?;
        raw = &raw[pos + 2..];
        if size == 0 {
            break;
        }
        if raw.len() < size + 2 {
            return Err(Error::Source("truncated chunked response".into()));
        }
        out.extend_from_slice(&raw[..size]);
        raw = &raw[size + 2..];
    }
    Ok(out)
}

fn parse_http_response(raw: &[u8], head: bool) -> Result<HttpResponse, Error> {
    let Some(split) = raw.windows(4).position(|window| window == b"\r\n\r\n") else {
        return Err(Error::Source(format!(
            "missing header terminator in response: {:?}",
            String::from_utf8_lossy(raw)
        )));
    };
    let header_text = std::str::from_utf8(&raw[..split]).map_err(err)?;
    let mut lines = header_text.split("\r\n");
    let status_line = lines
        .next()
        .ok_or_else(|| Error::Source("empty HTTP response".into()))?;
    let status = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|code| code.parse::<u16>().ok())
        .ok_or_else(|| Error::Source(format!("invalid status line: {status_line:?}")))?;
    let mut headers = BTreeMap::new();
    for line in lines {
        if let Some((name, value)) = line.split_once(':') {
            headers.insert(name.trim().to_ascii_lowercase(), value.trim().to_owned());
        }
    }
    let body_bytes = &raw[split + 4..];
    let body = if head {
        body_bytes.to_vec()
    } else if headers
        .get("transfer-encoding")
        .is_some_and(|value| value.to_ascii_lowercase().contains("chunked"))
    {
        decode_chunked(body_bytes)?
    } else {
        body_bytes.to_vec()
    };
    Ok(HttpResponse {
        status,
        headers,
        body,
    })
}

async fn send_http(
    addr: SocketAddr,
    method: Method,
    target: &str,
    extra_headers: &[(&str, &str)],
    body: &[u8],
) -> Result<HttpResponse, Error> {
    let mut stream = TcpStream::connect(addr).await?;
    let has_connection = extra_headers
        .iter()
        .any(|(name, _)| name.eq_ignore_ascii_case("connection"));
    let mut raw = format!("{method} {target} HTTP/1.1\r\nHost: 127.0.0.1\r\n");
    if !has_connection {
        raw.push_str("Connection: close\r\n");
    }
    let has_content_length = extra_headers
        .iter()
        .any(|(name, _)| name.eq_ignore_ascii_case("content-length"));
    if (!body.is_empty() || method == Method::POST) && !has_content_length {
        raw.push_str(&format!("Content-Length: {}\r\n", body.len()));
    }
    for (name, value) in extra_headers {
        raw.push_str(&format!("{name}: {value}\r\n"));
    }
    raw.push_str("\r\n");
    stream.write_all(raw.as_bytes()).await?;
    if !body.is_empty() {
        stream.write_all(body).await?;
    }
    stream.flush().await?;
    let mut buf = Vec::new();
    tokio::time::timeout(Duration::from_secs(5), stream.read_to_end(&mut buf))
        .await
        .map_err(err)??;
    parse_http_response(&buf, method == Method::HEAD)
}

async fn spawn_dispatch_server(
    app: Arc<Application>,
    sound: Sessions,
) -> Result<(SocketAddr, tokio::task::JoinHandle<()>), Error> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let addr = listener.local_addr()?;
    let handle = tokio::spawn(async move {
        let mut connections = JoinSet::new();
        loop {
            let Ok((socket, peer)) = listener.accept().await else {
                break;
            };
            let app = Arc::clone(&app);
            let sound = sound.clone();
            connections.spawn(async move {
                let handler = hyper::service::service_fn(move |mut req| {
                    let app = Arc::clone(&app);
                    let sound = sound.clone();
                    async move {
                        req.extensions_mut().insert(peer);
                        let req = decode_request(req);
                        crate::http_routes::dispatch(req, app, sound).await
                    }
                });
                let _ = hyper::server::conn::http1::Builder::new()
                    .serve_connection(TokioIo::new(socket), handler)
                    .with_upgrades()
                    .await;
            });
        }
    });
    Ok((addr, handle))
}

async fn connect_ws(addr: SocketAddr, path_and_query: &str) -> Result<WsClient, Error> {
    let socket = TcpStream::connect(addr).await?;
    let url = format!("ws://{addr}{path_and_query}");
    let (ws, response) = tokio_tungstenite::client_async(&url, socket)
        .await
        .map_err(err)?;
    assert_eq!(response.status(), StatusCode::SWITCHING_PROTOCOLS);
    Ok(ws)
}

async fn recv_json(ws: &mut WsClient) -> Result<serde_json::Value, Error> {
    let msg = tokio::time::timeout(Duration::from_secs(3), ws.next())
        .await
        .map_err(err)?
        .ok_or_else(|| Error::Source("unexpected websocket eof before json".into()))?
        .map_err(err)?;
    match msg {
        Message::Text(text) => serde_json::from_str(text.as_ref()).map_err(err),
        other => Err(Error::Source(format!(
            "expected text frame, got {other:?}"
        ))),
    }
}

async fn recv_close(ws: &mut WsClient) -> Result<(u16, String), Error> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    loop {
        let left = deadline.saturating_duration_since(tokio::time::Instant::now());
        let item = tokio::time::timeout(left, ws.next())
            .await
            .map_err(err)?
            .ok_or_else(|| Error::Source("websocket closed without close frame".into()))?
            .map_err(err)?;
        match item {
            Message::Close(Some(frame)) => {
                return Ok((u16::from(frame.code), frame.reason.to_string()));
            }
            Message::Close(None) => return Ok((u16::from(CloseCode::Normal), String::new())),
            Message::Ping(_) | Message::Pong(_) => continue,
            other => {
                return Err(Error::Source(format!(
                    "expected close frame, got {other:?}"
                )));
            }
        }
    }
}

async fn wait_live_idle(service: &crate::live::Service) -> Result<(), Error> {
    let mut changes = service.subscribe();
    tokio::time::timeout(Duration::from_secs(3), async {
        while !service.is_idle() {
            if changes.changed().await.is_err() {
                break;
            }
        }
    })
    .await
    .map_err(err)?;
    assert!(service.is_idle());
    Ok(())
}

fn write_ready_web_tree(web: &Path) -> Result<(), Error> {
    let index_html = concat!(
        "<!doctype html>\n",
        "<html><head><title>Carrot</title>",
        "<script id=\"carrotAssetManifest\" type=\"application/json\"></script>",
        "</head><body>ok</body></html>\n",
    );
    let models_json = br#"{"models":[]}"#;
    let hash = format!("{:x}", Sha256::digest(models_json));
    let manifest = serde_json::json!({
        "schemaVersion": 1,
        "assets": [
            {
                "id": "models.catalog",
                "kind": "worker",
                "path": "assets/models.json",
                "hash": hash,
            }
        ]
    });
    fs::create_dir_all(web.join("assets"))?;
    fs::create_dir_all(web.join("generated"))?;
    fs::write(web.join("index.html"), index_html)?;
    fs::write(web.join("assets/models.json"), models_json)?;
    fs::write(
        web.join("generated/asset-manifest.json"),
        serde_json::to_vec(&manifest).map_err(err)?,
    )?;
    Ok(())
}

#[tokio::test(flavor = "current_thread")]
async fn index_root_ready_degraded_recovering_head_and_method_not_allowed() -> Result<(), Error> {
    let (_stop_tx, stop_rx) = watch::channel(Shutdown::Running);
    let (sound, _sound_rx) = Sessions::channel(stop_rx);

    // 1. Ready 200 + HEAD 200 + POST 405
    let ready_dir = tempfile::tempdir()?;
    let ready_cfg = temp_config(ready_dir.path());
    write_ready_web_tree(&ready_cfg.web)?;
    let ready_app = new_test_app(ready_cfg).await?;
    let (addr, server) = spawn_dispatch_server(Arc::clone(&ready_app), sound.clone()).await?;

    let get_resp = send_http(addr, Method::GET, "/", &[], &[]).await?;
    assert_eq!(get_resp.status, 200);
    assert_eq!(get_resp.header("x-carrot-asset-status"), Some("ready"));
    assert_eq!(
        get_resp.header("cache-control"),
        Some("no-cache, no-store, must-revalidate")
    );
    let body = get_resp.text();
    assert!(body.contains("<script id=\"carrotAssetManifest\" type=\"application/json\">{\"schemaVersion\":1,\"assets\":["));
    assert!(body.contains("models.catalog"));
    assert!(body.contains("window.__CARROT_BOOTSTRAP__ = "));

    let head_resp = send_http(addr, Method::HEAD, "/", &[], &[]).await?;
    assert_eq!(head_resp.status, 200);
    assert!(head_resp.body.is_empty());
    assert_eq!(head_resp.header("x-carrot-asset-status"), Some("ready"));

    let post_resp = send_http(addr, Method::POST, "/", &[], &[]).await?;
    assert_eq!(post_resp.status, 405);
    assert_eq!(post_resp.header("allow"), Some("GET,HEAD"));

    server.abort();
    shutdown_app(&ready_app).await?;

    // 2. Degraded 200 (missing asset manifest / asset file, but valid index.html)
    let degraded_dir = tempfile::tempdir()?;
    let degraded_cfg = temp_config(degraded_dir.path());
    fs::create_dir_all(&degraded_cfg.web)?;
    fs::write(
        degraded_cfg.web.join("index.html"),
        "<!doctype html><html><head><script id=\"carrotAssetManifest\" type=\"application/json\"></script></head><body>degraded</body></html>",
    )?;
    let degraded_app = new_test_app(degraded_cfg).await?;
    let (degraded_addr, degraded_server) =
        spawn_dispatch_server(Arc::clone(&degraded_app), sound.clone()).await?;

    let degraded_resp = send_http(degraded_addr, Method::GET, "/", &[], &[]).await?;
    assert_eq!(degraded_resp.status, 200);
    assert_eq!(
        degraded_resp.header("x-carrot-asset-status"),
        Some("degraded")
    );
    assert_eq!(
        degraded_resp.header("cache-control"),
        Some("no-cache, no-store, must-revalidate")
    );
    let degraded_body = degraded_resp.text();
    assert!(degraded_body.contains("carrotAssetManifest"));
    assert!(degraded_body.contains("window.__CARROT_BOOTSTRAP__ = "));

    degraded_server.abort();
    shutdown_app(&degraded_app).await?;

    // 3. Recovering 503 (missing index.html)
    let recovering_dir = tempfile::tempdir()?;
    let recovering_cfg = temp_config(recovering_dir.path());
    fs::create_dir_all(&recovering_cfg.web)?;
    let recovering_app = new_test_app(recovering_cfg).await?;
    let (recovering_addr, recovering_server) =
        spawn_dispatch_server(Arc::clone(&recovering_app), sound).await?;

    let recovering_resp = send_http(recovering_addr, Method::GET, "/", &[], &[]).await?;
    assert_eq!(recovering_resp.status, 503);
    assert_eq!(recovering_resp.header("retry-after"), Some("1"));
    assert_eq!(
        recovering_resp.header("x-carrot-asset-status"),
        Some("recovering")
    );
    assert!(recovering_resp.text().contains("씩씩파일럿 웹 업데이트 적용 중"));

    recovering_server.abort();
    shutdown_app(&recovering_app).await?;
    Ok(())
}

#[tokio::test(flavor = "current_thread")]
async fn download_params_backup_filters_canonicalizes_and_validates_errors() -> Result<(), Error> {
    let dir = tempfile::tempdir()?;
    let cfg = temp_config(dir.path());
    let backup_path = cfg.params_backup.clone();
    fs::create_dir_all(
        backup_path
            .parent()
            .ok_or_else(|| Error::Source("missing backup parent".into()))?,
    )?;
    let app = new_test_app(cfg).await?;
    let (_stop_tx, stop_rx) = watch::channel(Shutdown::Running);
    let (sound, _sound_rx) = Sessions::channel(stop_rx);
    let (addr, server) = spawn_dispatch_server(Arc::clone(&app), sound).await?;

    // Missing file -> 404 JSON
    let missing = send_http(addr, Method::GET, "/download/params_backup.json", &[], &[]).await?;
    assert_eq!(missing.status, 404);
    assert_eq!(
        missing.json()?,
        serde_json::json!({"ok": false, "error": "file not found"})
    );

    // Valid object -> 200 filtered & canonicalized
    fs::write(
        &backup_path,
        r#"{"DriverMonitoringEnabled":true,"DriverMonitoringSessionDisabled":true,"ModelVSignalDecel":true,"SsikJetlinkUSB":true,"IsMetric":true}"#,
    )?;
    let ok = send_http(addr, Method::GET, "/download/params_backup.json", &[], &[]).await?;
    assert_eq!(ok.status, 200);
    assert_eq!(
        ok.header("content-disposition"),
        Some("attachment; filename=params_backup.json")
    );
    assert_eq!(ok.header("cache-control"), Some("no-store"));
    let parsed = ok.json()?;
    let obj = parsed
        .as_object()
        .ok_or_else(|| Error::Source("expected JSON object".into()))?;
    assert!(!obj.contains_key("DriverMonitoringEnabled"));
    assert!(!obj.contains_key("DriverMonitoringSessionDisabled"));
    assert!(!obj.contains_key("ModelVSignalDecel"));
    assert!(!obj.contains_key("SsikJetlinkUSB"));
    assert_eq!(obj.get(USB), Some(&serde_json::Value::Bool(true)));
    assert_eq!(obj.get("IsMetric"), Some(&serde_json::Value::Bool(true)));

    // HEAD -> 200 empty body
    let head = send_http(addr, Method::HEAD, "/download/params_backup.json", &[], &[]).await?;
    assert_eq!(head.status, 200);
    assert!(head.body.is_empty());
    assert_eq!(
        head.header("content-disposition"),
        Some("attachment; filename=params_backup.json")
    );
    assert_eq!(head.header("cache-control"), Some("no-store"));

    // POST -> 405
    let post = send_http(addr, Method::POST, "/download/params_backup.json", &[], &[]).await?;
    assert_eq!(post.status, 405);
    assert_eq!(post.header("allow"), Some("GET,HEAD"));

    // Invalid JSON -> 500 JSON
    fs::write(&backup_path, "{not valid json")?;
    let invalid = send_http(addr, Method::GET, "/download/params_backup.json", &[], &[]).await?;
    assert_eq!(invalid.status, 500);
    let invalid_json = invalid.json()?;
    assert_eq!(invalid_json["ok"], false);
    assert!(invalid_json["error"].as_str().is_some_and(|s| !s.is_empty()));

    // Non-object JSON -> 500 JSON
    fs::write(&backup_path, "[1, 2, 3]")?;
    let non_obj = send_http(addr, Method::GET, "/download/params_backup.json", &[], &[]).await?;
    assert_eq!(non_obj.status, 500);
    let non_obj_json = non_obj.json()?;
    assert_eq!(non_obj_json["ok"], false);
    assert!(non_obj_json["error"]
        .as_str()
        .is_some_and(|s| s.contains("bad json format (must be object)")));

    server.abort();
    shutdown_app(&app).await?;
    Ok(())
}

#[tokio::test(flavor = "current_thread")]
async fn download_tmux_log_serves_temp_file_missing_404_head_and_post_405() -> Result<(), Error> {
    let dir = tempfile::tempdir()?;
    let cfg = temp_config(dir.path());
    let mut app = new_test_app(cfg).await?;
    let term_cfg = temp_terminal_config(dir.path());
    let tmux_log_path = term_cfg.tmux_log.clone();
    let terminal = crate::terminal::Service::start(term_cfg)?;
    Arc::get_mut(&mut app)
        .ok_or_else(|| Error::Source("app Arc not unique".into()))?
        .terminal = Some(terminal);

    let (_stop_tx, stop_rx) = watch::channel(Shutdown::Running);
    let (sound, _sound_rx) = Sessions::channel(stop_rx);
    let (addr, server) = spawn_dispatch_server(Arc::clone(&app), sound).await?;

    // Missing -> 404 JSON
    let missing = send_http(addr, Method::GET, "/download/tmux.log", &[], &[]).await?;
    assert_eq!(missing.status, 404);
    assert_eq!(
        missing.json()?,
        serde_json::json!({"ok": false, "error": "file not found"})
    );

    // Existing file -> 200 with Content-Disposition & exact bytes
    let payload = b"tmux boot line 1\ntmux line 2\n";
    fs::write(&tmux_log_path, payload)?;
    let ok = send_http(addr, Method::GET, "/download/tmux.log", &[], &[]).await?;
    assert_eq!(ok.status, 200);
    assert_eq!(
        ok.header("content-disposition"),
        Some("attachment; filename=tmux.log")
    );
    assert_eq!(ok.body, payload);

    // HEAD -> 200 empty body
    let head = send_http(addr, Method::HEAD, "/download/tmux.log", &[], &[]).await?;
    assert_eq!(head.status, 200);
    assert!(head.body.is_empty());
    assert_eq!(
        head.header("content-disposition"),
        Some("attachment; filename=tmux.log")
    );

    // POST -> 405
    let post = send_http(addr, Method::POST, "/download/tmux.log", &[], &[]).await?;
    assert_eq!(post.status, 405);
    assert_eq!(post.header("allow"), Some("GET,HEAD"));

    server.abort();
    shutdown_app(&app).await?;
    Ok(())
}

#[tokio::test(flavor = "current_thread")]
async fn navigation_page_serves_html_percent_encoded_path_missing_404_and_methods(
) -> Result<(), Error> {
    let dir = tempfile::tempdir()?;
    let cfg = temp_config(dir.path());
    let nav_path = cfg.web.join("navigation.html");
    fs::create_dir_all(&cfg.web)?;
    let nav_html = "<!doctype html><html><body>Carrot Navigation</body></html>";
    fs::write(&nav_path, nav_html)?;

    let app = new_test_app(cfg).await?;
    let (_stop_tx, stop_rx) = watch::channel(Shutdown::Running);
    let (sound, _sound_rx) = Sessions::channel(stop_rx);
    let (addr, server) = spawn_dispatch_server(Arc::clone(&app), sound).await?;

    let ok = send_http(addr, Method::GET, "/navigation", &[], &[]).await?;
    assert_eq!(ok.status, 200);
    assert_eq!(ok.header("cache-control"), Some("no-cache"));
    assert_eq!(ok.text(), nav_html);

    // Regression: percent-encoded /%6eavigation decodes and serves navigation.html
    let encoded = send_http(addr, Method::GET, "/%6eavigation", &[], &[]).await?;
    assert_eq!(encoded.status, 200);
    assert_eq!(encoded.header("cache-control"), Some("no-cache"));
    assert_eq!(encoded.text(), nav_html);

    let head = send_http(addr, Method::HEAD, "/navigation", &[], &[]).await?;
    assert_eq!(head.status, 200);
    assert!(head.body.is_empty());
    assert_eq!(head.header("cache-control"), Some("no-cache"));

    let post = send_http(addr, Method::POST, "/navigation", &[], &[]).await?;
    assert_eq!(post.status, 405);
    assert_eq!(post.header("allow"), Some("GET,HEAD"));

    // Missing navigation.html -> 404 without Cache-Control: no-cache
    fs::remove_file(&nav_path)?;
    let missing = send_http(addr, Method::GET, "/navigation", &[], &[]).await?;
    assert_eq!(missing.status, 404);
    assert_ne!(missing.header("cache-control"), Some("no-cache"));

    server.abort();
    shutdown_app(&app).await?;
    Ok(())
}

#[tokio::test(flavor = "current_thread")]
async fn xiaoge_redirect_and_page_serving_and_methods() -> Result<(), Error> {
    let dir = tempfile::tempdir()?;
    let cfg = temp_config(dir.path());
    let xiaoge_page = cfg
        .repository
        .join("openpilot/selfdrive/ssikssik/xiaoge/v_asm_web.html");
    fs::create_dir_all(
        xiaoge_page
            .parent()
            .ok_or_else(|| Error::Source("missing xiaoge parent".into()))?,
    )?;
    let page_html = "<!doctype html><html><body>Xiaoge Web</body></html>";
    fs::write(&xiaoge_page, page_html)?;

    let app = new_test_app(cfg).await?;
    let (_stop_tx, stop_rx) = watch::channel(Shutdown::Running);
    let (sound, _sound_rx) = Sessions::channel(stop_rx);
    let (addr, server) = spawn_dispatch_server(Arc::clone(&app), sound).await?;

    let redir = send_http(addr, Method::GET, "/xiaoge", &[], &[]).await?;
    assert_eq!(redir.status, 302);
    assert_eq!(redir.header("location"), Some("/xiaoge/"));

    let redir_query = send_http(addr, Method::GET, "/xiaoge?foo=1", &[], &[]).await?;
    assert_eq!(redir_query.status, 302);
    assert_eq!(redir_query.header("location"), Some("/xiaoge/?foo=1"));

    let head_redir = send_http(addr, Method::HEAD, "/xiaoge", &[], &[]).await?;
    assert_eq!(head_redir.status, 302);
    assert_eq!(head_redir.header("location"), Some("/xiaoge/"));
    assert!(head_redir.body.is_empty());

    let post_redir = send_http(addr, Method::POST, "/xiaoge", &[], &[]).await?;
    assert_eq!(post_redir.status, 405);
    assert_eq!(post_redir.header("allow"), Some("GET,HEAD"));

    let page = send_http(addr, Method::GET, "/xiaoge/", &[], &[]).await?;
    assert_eq!(page.status, 200);
    assert_eq!(page.header("cache-control"), Some("no-store"));
    assert_eq!(page.text(), page_html);

    let head_page = send_http(addr, Method::HEAD, "/xiaoge/", &[], &[]).await?;
    assert_eq!(head_page.status, 200);
    assert_eq!(head_page.header("cache-control"), Some("no-store"));
    assert!(head_page.body.is_empty());

    let post_page = send_http(addr, Method::POST, "/xiaoge/", &[], &[]).await?;
    assert_eq!(post_page.status, 405);
    assert_eq!(post_page.header("allow"), Some("GET,HEAD"));

    // Missing page -> 404
    fs::remove_file(&xiaoge_page)?;
    let missing = send_http(addr, Method::GET, "/xiaoge/", &[], &[]).await?;
    assert_eq!(missing.status, 404);

    server.abort();
    shutdown_app(&app).await?;
    Ok(())
}

#[tokio::test(flavor = "current_thread")]
async fn stream_proxy_forwards_with_cluster_hud_preserves_status_handles_unreachable_and_records_history(
) -> Result<(), Error> {
    let dir = tempfile::tempdir()?;
    let params = Params::for_runtime_at(&dir.path().join("params"))?;
    params.put("ClusterHud", b"1")?;

    // Local mock upstream HTTP server on 127.0.0.1:0
    let mock_reply: Arc<Mutex<(StatusCode, &'static str, Vec<u8>)>> = Arc::new(Mutex::new((
        StatusCode::OK,
        "application/json",
        br#"{"sdp":"v=0","type":"answer"}"#.to_vec(),
    )));
    let upstream_listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let upstream_addr = upstream_listener.local_addr()?;
    let upstream_state = Arc::clone(&mock_reply);
    let upstream_server = tokio::spawn(async move {
        let mut connections = JoinSet::new();
        loop {
            let Ok((socket, _)) = upstream_listener.accept().await else {
                break;
            };
            let state = Arc::clone(&upstream_state);
            connections.spawn(async move {
                let handler = hyper::service::service_fn(move |req: hyper::Request<hyper::body::Incoming>| {
                    let state = Arc::clone(&state);
                    async move {
                        let _ = req.into_body().collect().await;
                        let (status, ct, body) = state
                            .lock()
                            .expect("mock reply lock")
                            .clone();
                        let mut resp = Response::new(Full::new(Bytes::from(body)));
                        *resp.status_mut() = status;
                        if let Ok(value) = header::HeaderValue::from_str(ct) {
                            resp.headers_mut().insert(header::CONTENT_TYPE, value);
                        }
                        Ok::<_, Infallible>(resp)
                    }
                });
                let _ = hyper::server::conn::http1::Builder::new()
                    .serve_connection(TokioIo::new(socket), handler)
                    .await;
            });
        }
    });

    let stream_service = Arc::new(crate::stream_proxy::Service::new(
        format!("http://{upstream_addr}/stream"),
        Some(params.clone()),
    )?);
    let cfg = temp_config(dir.path());
    let mut app = new_test_app(cfg).await?;
    Arc::get_mut(&mut app)
        .ok_or_else(|| Error::Source("app Arc not unique".into()))?
        .stream_proxy = Some(Arc::clone(&stream_service));

    let (_stop_tx, stop_rx) = watch::channel(Shutdown::Running);
    let (sound, _sound_rx) = Sessions::channel(stop_rx);
    let (addr, server) = spawn_dispatch_server(Arc::clone(&app), sound.clone()).await?;

    // Even with ClusterHud=1, POST /stream forwards and preserves upstream 200
    let ok_resp = send_http(
        addr,
        Method::POST,
        "/stream",
        &[("Content-Type", "application/json")],
        br#"{"sdp":"offer","type":"offer","cameras":["road"]}"#,
    )
    .await?;
    assert_eq!(ok_resp.status, 200);
    assert_eq!(ok_resp.header("content-type"), Some("application/json"));
    assert_eq!(ok_resp.body, br#"{"sdp":"v=0","type":"answer"}"#);

    // Still with ClusterHud=1, preserves upstream 409 Conflict
    {
        let mut guard = mock_reply
            .lock()
            .map_err(|_| Error::Source("mock reply lock poisoned".into()))?;
        *guard = (
            StatusCode::CONFLICT,
            "text/plain; charset=utf-8",
            b"stream busy".to_vec(),
        );
    }
    let conflict_resp = send_http(
        addr,
        Method::POST,
        "/stream",
        &[("Content-Type", "application/json")],
        br#"{"sdp":"offer","type":"offer"}"#,
    )
    .await?;
    assert_eq!(conflict_resp.status, 409);
    assert_eq!(
        conflict_resp.header("content-type"),
        Some("text/plain; charset=utf-8")
    );
    assert_eq!(conflict_resp.body, b"stream busy");

    // GET /stream -> 405 Allow: POST
    let get_resp = send_http(addr, Method::GET, "/stream", &[], &[]).await?;
    assert_eq!(get_resp.status, 405);
    assert_eq!(get_resp.header("allow"), Some("POST"));

    // Verify history recorded both upstream responses
    let history_json: serde_json::Value =
        serde_json::from_str(&stream_service.history.snapshot()?.encode()?).map_err(err)?;
    let entries = history_json
        .as_array()
        .ok_or_else(|| Error::Source("expected history array".into()))?;
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0]["status"], 200);
    assert_eq!(entries[0]["ok"], true);
    assert_eq!(entries[1]["status"], 409);
    assert_eq!(entries[1]["ok"], false);

    server.abort();
    upstream_server.abort();
    shutdown_app(&app).await?;

    // Unreachable upstream -> 502 JSON {"ok":false,"error":...} + history recorded
    let closed_listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let closed_addr = closed_listener.local_addr()?;
    drop(closed_listener);

    let unreachable_service = Arc::new(crate::stream_proxy::Service::new(
        format!("http://{closed_addr}/stream"),
        Some(params),
    )?);
    let cfg2 = temp_config(dir.path());
    let mut app2 = new_test_app(cfg2).await?;
    Arc::get_mut(&mut app2)
        .ok_or_else(|| Error::Source("app2 Arc not unique".into()))?
        .stream_proxy = Some(Arc::clone(&unreachable_service));
    let (addr2, server2) = spawn_dispatch_server(Arc::clone(&app2), sound).await?;

    let bad_gw = send_http(
        addr2,
        Method::POST,
        "/stream",
        &[("Content-Type", "application/json")],
        b"{}",
    )
    .await?;
    assert_eq!(bad_gw.status, 502);
    let bad_gw_json = bad_gw.json()?;
    assert_eq!(bad_gw_json["ok"], false);
    assert!(bad_gw_json["error"]
        .as_str()
        .is_some_and(|s| !s.is_empty()));

    let err_history: serde_json::Value =
        serde_json::from_str(&unreachable_service.history.snapshot()?.encode()?).map_err(err)?;
    let err_entries = err_history
        .as_array()
        .ok_or_else(|| Error::Source("expected error history array".into()))?;
    assert_eq!(err_entries.len(), 1);
    assert_eq!(err_entries[0]["status"], 502);
    assert_eq!(err_entries[0]["ok"], false);

    server2.abort();
    shutdown_app(&app2).await?;
    Ok(())
}

#[tokio::test(flavor = "current_thread")]
async fn live_ws_routes_unavailable_method_validation_and_hello_handshakes() -> Result<(), Error> {
    assert!(crate::live::http::matches("/ws/compact_state"));
    assert!(crate::live::http::matches("/ws/raw_multiplex"));
    assert!(crate::live::http::matches("/ws/raw/carState"));
    assert!(crate::live::http::matches("/ws/camera/road"));
    assert!(!crate::live::http::matches("/ws/raw/"));
    assert!(!crate::live::http::matches("/ws/camera/"));

    let dir = tempfile::tempdir()?;
    let (_stop_tx, stop_rx) = watch::channel(Shutdown::Running);
    let (sound, _sound_rx) = Sessions::channel(stop_rx);

    // 1. live = None -> 503 exact Python error text & 405 on POST
    let none_app = new_test_app(temp_config(dir.path())).await?;
    assert!(none_app.live.is_none());
    let (none_addr, none_server) =
        spawn_dispatch_server(Arc::clone(&none_app), sound.clone()).await?;

    for (path, expected_msg) in [
        (
            "/ws/compact_state?services=carState",
            "realtime state hub unavailable",
        ),
        (
            "/ws/raw_multiplex?services=carState",
            "realtime raw hub unavailable",
        ),
        ("/ws/raw/carState", "realtime raw hub unavailable"),
        ("/ws/camera/road", "realtime camera hub unavailable"),
    ] {
        let post = send_http(none_addr, Method::POST, path, &[], &[]).await?;
        assert_eq!(post.status, 405, "POST {path}");
        assert_eq!(post.header("allow"), Some("GET,HEAD"));

        let unavail = send_http(none_addr, Method::GET, path, &[], &[]).await?;
        assert_eq!(unavail.status, 503, "GET {path}");
        assert_eq!(unavail.text(), expected_msg, "GET {path}");
    }

    none_server.abort();
    shutdown_app(&none_app).await?;

    // 2. With live::Service::start(None) -> query/path validation + 400 handshake + WS 101 hello
    let live = crate::live::Service::start(None)?;
    let mut app = new_test_app(temp_config(dir.path())).await?;
    Arc::get_mut(&mut app)
        .ok_or_else(|| Error::Source("app Arc not unique".into()))?
        .live = Some(Arc::clone(&live));
    let (addr, server) = spawn_dispatch_server(Arc::clone(&app), sound).await?;

    // /ws/compact_state validation
    let empty_compact = send_http(addr, Method::GET, "/ws/compact_state", &[], &[]).await?;
    assert_eq!(empty_compact.status, 400);
    assert_eq!(empty_compact.text(), "missing compact state services");

    let bogus_compact = send_http(
        addr,
        Method::GET,
        "/ws/compact_state?services=bogus",
        &[],
        &[],
    )
    .await?;
    assert_eq!(bogus_compact.status, 404);
    assert_eq!(bogus_compact.text(), "unknown compact state services: bogus");

    let no_ws_compact = send_http(
        addr,
        Method::GET,
        "/ws/compact_state?services=carState",
        &[],
        &[],
    )
    .await?;
    assert_eq!(no_ws_compact.status, 400);
    assert!(no_ws_compact.text().contains("No WebSocket UPGRADE hdr"));

    // /ws/raw_multiplex validation
    let empty_mux = send_http(addr, Method::GET, "/ws/raw_multiplex", &[], &[]).await?;
    assert_eq!(empty_mux.status, 400);
    assert_eq!(empty_mux.text(), "missing raw services");

    let bogus_mux = send_http(
        addr,
        Method::GET,
        "/ws/raw_multiplex?services=bogus",
        &[],
        &[],
    )
    .await?;
    assert_eq!(bogus_mux.status, 404);
    assert_eq!(bogus_mux.text(), "unknown raw services: bogus");

    let no_ws_mux = send_http(
        addr,
        Method::GET,
        "/ws/raw_multiplex?services=carState",
        &[],
        &[],
    )
    .await?;
    assert_eq!(no_ws_mux.status, 400);
    assert!(no_ws_mux.text().contains("No WebSocket UPGRADE hdr"));

    // /ws/raw/{service} validation
    let bogus_raw = send_http(addr, Method::GET, "/ws/raw/bogus", &[], &[]).await?;
    assert_eq!(bogus_raw.status, 404);
    assert_eq!(bogus_raw.text(), "unknown raw service: bogus");

    let no_ws_raw = send_http(addr, Method::GET, "/ws/raw/carState", &[], &[]).await?;
    assert_eq!(no_ws_raw.status, 400);
    assert!(no_ws_raw.text().contains("No WebSocket UPGRADE hdr"));

    // /ws/camera/{camera} validation
    let bogus_cam = send_http(addr, Method::GET, "/ws/camera/bogus", &[], &[]).await?;
    assert_eq!(bogus_cam.status, 404);
    assert_eq!(bogus_cam.text(), "unknown camera: bogus");

    let no_ws_cam = send_http(addr, Method::GET, "/ws/camera/road", &[], &[]).await?;
    assert_eq!(no_ws_cam.status, 400);
    assert!(no_ws_cam.text().contains("No WebSocket UPGRADE hdr"));

    // Real WS 101 + hello JSON for all 4 routes
    let mut compact_ws = connect_ws(addr, "/ws/compact_state?services=carState").await?;
    let compact_hello = recv_json(&mut compact_ws).await?;
    assert_eq!(compact_hello["mode"], "carrot-state-v1");
    assert_eq!(compact_hello["services"], serde_json::json!(["carState"]));
    let _ = compact_ws.close(None).await;
    drop(compact_ws);
    wait_live_idle(&live).await?;

    let mut mux_ws = connect_ws(addr, "/ws/raw_multiplex?services=carState").await?;
    let mux_hello = recv_json(&mut mux_ws).await?;
    assert_eq!(mux_hello["type"], "hello");
    assert_eq!(mux_hello["services"], serde_json::json!(["carState"]));
    assert_eq!(mux_hello["protocolVersion"], 1);
    assert_eq!(mux_hello["mode"], "raw-capnp-multiplex-relay");
    assert_eq!(mux_hello["wireFormat"], "service-name+capnp-frame");
    let _ = mux_ws.close(None).await;
    drop(mux_ws);
    wait_live_idle(&live).await?;

    let mut raw_ws = connect_ws(addr, "/ws/raw/carState").await?;
    let raw_hello = recv_json(&mut raw_ws).await?;
    assert_eq!(raw_hello["type"], "hello");
    assert_eq!(raw_hello["service"], "carState");
    assert_eq!(raw_hello["protocolVersion"], 1);
    assert_eq!(raw_hello["mode"], "raw-capnp-relay");
    assert_eq!(raw_hello["wireFormat"], "cereal-event-capnp");
    let _ = raw_ws.close(None).await;
    drop(raw_ws);
    wait_live_idle(&live).await?;

    let mut cam_ws = connect_ws(addr, "/ws/camera/road").await?;
    let cam_hello = recv_json(&mut cam_ws).await?;
    assert_eq!(cam_hello["type"], "hello");
    assert_eq!(cam_hello["camera"], "road");
    assert_eq!(cam_hello["mode"], "direct-encode-relay");
    let _ = cam_ws.close(None).await;
    drop(cam_ws);
    wait_live_idle(&live).await?;

    server.abort();
    shutdown_app(&app).await?;
    Ok(())
}

#[tokio::test(flavor = "current_thread")]
async fn terminal_ws_routes_reject_post_and_missing_websocket_headers() -> Result<(), Error> {
    assert!(crate::terminal::http::matches("/ws/terminal"));
    assert!(crate::terminal::http::matches("/ws/terminal_pty"));

    let dir = tempfile::tempdir()?;
    let mut app = new_test_app(temp_config(dir.path())).await?;
    let terminal = crate::terminal::Service::start(temp_terminal_config(dir.path()))?;
    Arc::get_mut(&mut app)
        .ok_or_else(|| Error::Source("app Arc not unique".into()))?
        .terminal = Some(terminal);

    let (_stop_tx, stop_rx) = watch::channel(Shutdown::Running);
    let (sound, _sound_rx) = Sessions::channel(stop_rx);
    let (addr, server) = spawn_dispatch_server(Arc::clone(&app), sound).await?;

    for path in ["/ws/terminal", "/ws/terminal_pty"] {
        let post = send_http(addr, Method::POST, path, &[], &[]).await?;
        assert_eq!(post.status, 405, "POST {path}");
        assert_eq!(post.header("allow"), Some("GET,HEAD"));

        let missing_ws = send_http(addr, Method::GET, path, &[], &[]).await?;
        assert_eq!(missing_ws.status, 400, "GET {path}");
        assert!(missing_ws.text().contains("No WebSocket UPGRADE hdr"));
    }

    server.abort();
    shutdown_app(&app).await?;
    Ok(())
}

#[tokio::test(flavor = "current_thread")]
async fn support_terminal_assets_guest_page_and_ws_inactive_lifecycle() -> Result<(), Error> {
    assert!(crate::support_terminal::http::matches(
        "/support-terminal-assets/base.css"
    ));
    assert!(crate::support_terminal::http::matches(
        "/support/terminal/session-1"
    ));
    assert!(crate::support_terminal::http::matches(
        "/ws/support_terminal/owner"
    ));
    assert!(crate::support_terminal::http::matches(
        "/ws/support_terminal/session-1"
    ));

    let dir = tempfile::tempdir()?;
    let cfg = temp_config(dir.path());
    let web = cfg.web.clone();
    fs::create_dir_all(web.join("css"))?;
    fs::create_dir_all(web.join("support_terminal"))?;
    fs::write(dir.path().join("secret.txt"), "do not expose")?;
    let css_body = "body { background: #000; }\n";
    fs::write(web.join("css/base.css"), css_body)?;
    fs::write(
        web.join("support_terminal/guest.html"),
        "<!doctype html><html><body data-session=\"__SESSION_ID__\">Guest</body></html>",
    )?;

    let terminal = crate::terminal::Service::start(temp_terminal_config(dir.path()))?;
    let support = crate::support_terminal::Service::start(temp_support_config(
        dir.path(),
        &web,
        Arc::clone(&terminal),
    ))?;

    let mut app = new_test_app(cfg).await?;
    {
        let app_mut = Arc::get_mut(&mut app)
            .ok_or_else(|| Error::Source("app Arc not unique".into()))?;
        app_mut.terminal = Some(terminal);
        app_mut.support_terminal = Some(support);
    }

    let (_stop_tx, stop_rx) = watch::channel(Shutdown::Running);
    let (sound, _sound_rx) = Sessions::channel(stop_rx);
    let (addr, server) = spawn_dispatch_server(Arc::clone(&app), sound).await?;

    // 1. /support-terminal-assets/{asset_name}
    let asset = send_http(addr, Method::GET, "/support-terminal-assets/base.css", &[], &[]).await?;
    assert_eq!(asset.status, 200);
    assert_eq!(asset.header("cache-control"), Some("no-store"));
    assert_eq!(asset.header("x-content-type-options"), Some("nosniff"));
    assert_eq!(asset.header("referrer-policy"), Some("no-referrer"));
    assert_eq!(asset.text(), css_body);

    let missing_file = send_http(
        addr,
        Method::GET,
        "/support-terminal-assets/guest.js",
        &[],
        &[],
    )
    .await?;
    assert_eq!(missing_file.status, 404);

    let unknown_asset = send_http(
        addr,
        Method::GET,
        "/support-terminal-assets/not-listed.css",
        &[],
        &[],
    )
    .await?;
    assert_eq!(unknown_asset.status, 404);

    for traversal in [
        "/support-terminal-assets/..",
        "/support-terminal-assets/..%2F..%2Fsecret.txt",
    ] {
        let resp = send_http(addr, Method::GET, traversal, &[], &[]).await?;
        assert_eq!(resp.status, 404, "traversal {traversal}");
    }

    let post_asset = send_http(
        addr,
        Method::POST,
        "/support-terminal-assets/base.css",
        &[],
        &[],
    )
    .await?;
    assert_eq!(post_asset.status, 405);
    assert_eq!(post_asset.header("allow"), Some("GET,HEAD"));

    // 2. /support/terminal/{session_id} with HTML-escaped session ID
    let guest_page = send_http(
        addr,
        Method::GET,
        "/support/terminal/s%3C1%3E%26%222",
        &[],
        &[],
    )
    .await?;
    assert_eq!(guest_page.status, 200);
    assert_eq!(
        guest_page.header("content-type"),
        Some("text/html; charset=utf-8")
    );
    assert_eq!(guest_page.header("cache-control"), Some("no-store"));
    assert_eq!(guest_page.header("x-frame-options"), Some("DENY"));
    assert_eq!(guest_page.header("x-content-type-options"), Some("nosniff"));
    assert_eq!(guest_page.header("referrer-policy"), Some("no-referrer"));
    assert!(guest_page
        .header("content-security-policy")
        .is_some_and(|csp| csp.contains("default-src 'none'") && csp.contains("frame-ancestors 'none'")));
    let html = guest_page.text();
    assert!(html.contains("data-session=\"s&lt;1&gt;&amp;&quot;2\""));
    assert!(!html.contains("s<1>&\"2"));

    let head_page = send_http(
        addr,
        Method::HEAD,
        "/support/terminal/s%3C1%3E%26%222",
        &[],
        &[],
    )
    .await?;
    assert_eq!(head_page.status, 200);
    assert!(head_page.body.is_empty());

    let post_page = send_http(addr, Method::POST, "/support/terminal/s1", &[], &[]).await?;
    assert_eq!(post_page.status, 405);
    assert_eq!(post_page.header("allow"), Some("GET,HEAD"));

    // 3. /ws/support_terminal/owner & /ws/support_terminal/{session_id}
    for ws_path in [
        "/ws/support_terminal/owner",
        "/ws/support_terminal/missing-id",
    ] {
        let post_ws = send_http(addr, Method::POST, ws_path, &[], &[]).await?;
        assert_eq!(post_ws.status, 405, "POST {ws_path}");
        assert_eq!(post_ws.header("allow"), Some("GET,HEAD"));

        let missing_ws = send_http(addr, Method::GET, ws_path, &[], &[]).await?;
        assert_eq!(missing_ws.status, 400, "GET {ws_path}");
        assert!(missing_ws.text().contains("No WebSocket UPGRADE hdr"));
    }

    let mut owner_ws = connect_ws(addr, "/ws/support_terminal/owner").await?;
    let owner_msg = recv_json(&mut owner_ws).await?;
    assert_eq!(owner_msg["type"], "session_status");
    assert_eq!(owner_msg["ok"], true);
    assert_eq!(owner_msg["active"], false);
    assert_eq!(owner_msg["state"], "idle");
    let (owner_close_code, _) = recv_close(&mut owner_ws).await?;
    assert_eq!(owner_close_code, 1000);
    let _ = owner_ws.close(None).await;
    drop(owner_ws);

    let mut guest_ws = connect_ws(addr, "/ws/support_terminal/missing-id").await?;
    let guest_msg = recv_json(&mut guest_ws).await?;
    assert_eq!(guest_msg["type"], "error");
    assert_eq!(guest_msg["message"], "session unavailable");
    let (guest_close_code, _) = recv_close(&mut guest_ws).await?;
    assert_eq!(guest_close_code, 1000);
    let _ = guest_ws.close(None).await;
    drop(guest_ws);

    server.abort();
    shutdown_app(&app).await?;
    Ok(())
}

#[tokio::test(flavor = "current_thread")]
async fn web_sound_ws_rejects_post_missing_headers_and_closed_session_channel() -> Result<(), Error> {
    let dir = tempfile::tempdir()?;
    let app = new_test_app(temp_config(dir.path())).await?;
    let (_stop_tx, stop_rx) = watch::channel(Shutdown::Running);
    let (sound, sound_rx) = Sessions::channel(stop_rx);
    let (addr, server) = spawn_dispatch_server(Arc::clone(&app), sound).await?;

    let post = send_http(addr, Method::POST, "/ws/web_sound", &[], &[]).await?;
    assert_eq!(post.status, 405);
    assert_eq!(post.header("allow"), Some("GET,HEAD"));

    let missing_upgrade = send_http(addr, Method::GET, "/ws/web_sound", &[], &[]).await?;
    assert_eq!(missing_upgrade.status, 400);
    assert!(missing_upgrade
        .text()
        .contains("No WebSocket UPGRADE hdr"));

    let missing_key = send_http(
        addr,
        Method::GET,
        "/ws/web_sound",
        &[
            ("Upgrade", "websocket"),
            ("Connection", "Upgrade, close"),
            ("Sec-WebSocket-Version", "13"),
        ],
        &[],
    )
    .await?;
    assert_eq!(missing_key.status, 400);
    assert!(missing_key.text().contains("Handshake error"));

    // Close the session channel receiver -> valid WS upgrade headers return 500
    drop(sound_rx);
    let closed_channel = send_http(
        addr,
        Method::GET,
        "/ws/web_sound",
        &[
            ("Upgrade", "websocket"),
            ("Connection", "Upgrade, close"),
            ("Sec-WebSocket-Version", "13"),
            ("Sec-WebSocket-Key", "dGhlIHNhbXBsZSBub25jZQ=="),
        ],
        &[],
    )
    .await?;
    assert_eq!(closed_channel.status, 500);

    server.abort();
    shutdown_app(&app).await?;
    Ok(())
}
