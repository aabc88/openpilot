//! Model library API and offroad maintenance from carrot's
//! `server/features/egpu_model.py` (`api_library`, `library_maintenance`).
mod server_version;
use crate::http::{Body, RequestBody};
use http_body_util::BodyExt;
use hyper::{Method, Request, Response, StatusCode};
use openpilot_usbgpu::library::Library;
use std::path::Path;

pub const ROUTE: &str = "/api/egpu/model/library";
const PARK_REQUEST_PATH: &str = "/dev/shm/ssikssik-jetlink-request";

fn publish_park_request(path: &Path, now_ns: u64) -> bool {
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let mut tmp = path.as_os_str().to_os_string();
    tmp.push(format!(
        ".{}.{}.tmp",
        std::process::id(),
        SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    let tmp = std::path::PathBuf::from(tmp);
    if std::fs::write(&tmp, now_ns.to_string()).is_err() {
        let _ = std::fs::remove_file(&tmp);
        return false;
    }
    if std::fs::rename(&tmp, path).is_err() {
        let _ = std::fs::remove_file(&tmp);
        return false;
    }
    true
}

fn request_park_service(parked: bool, request_path: &Path) -> bool {
    if !parked {
        return false;
    }
    publish_park_request(request_path, openpilot_jetlink::now_ns())
}

pub fn monotonic() -> f64 {
    let t = rustix::time::clock_gettime(rustix::time::ClockId::Monotonic);
    t.tv_sec as f64 + t.tv_nsec as f64 * 1e-9
}

/// jetlinkd's model cache (`JETLINK_MODEL_CACHE`), where the App pick lives.
fn jetlink_cache() -> std::path::PathBuf {
    std::env::var_os("JETLINK_MODEL_CACHE")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::path::PathBuf::from("/data/jetlink"))
}

/// A Jetlink App switches models whenever asked, so a choice made here is
/// handed to it as a pick at the next connection while parked instead of
/// waiting for a reboot (the eGPU keeps its next-boot rule).
fn pick_for_app(library: &Library, key: &str) -> Result<(), String> {
    let at = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|e| e.to_string())?
        .as_secs_f64();
    write_pick(library, key, at)
}

/// The pick an untouched model library stands for: the card shows its
/// choice (N16 by default) as the model, but no pick was sent until one was
/// made here, so an App with no model loaded waited forever ("No such file
/// or directory" from the missing link socket). Dated 1970, it is older than
/// any pick made in the App, so a model chosen there still wins.
pub fn ensure_default_app_pick(repository: &Path) {
    let cache = jetlink_cache();
    if cache.join(openpilot_jetlink::app_pick::FILE).exists() {
        return;
    }
    let library = Library::for_runtime(repository);
    let result = library
        .preferred()
        .map_err(|e| e.to_string())
        .and_then(|key| write_pick(&library, &key, 1.));
    if let Err(error) = result {
        eprintln!("model library: default App pick not saved: {error}");
    }
}

fn write_pick(library: &Library, key: &str, at: f64) -> Result<(), String> {
    let catalog = library.catalog().map_err(|e| e.to_string())?;
    let spec = library.model_spec(key).map_err(|e| e.to_string())?;
    let spec = openpilot_jetlink::model_spec::ModelSpec::parse(
        &serde_json::to_vec(&spec).map_err(|e| e.to_string())?,
    )
    .map_err(|e| e.to_string())?;
    let pick = openpilot_jetlink::app_pick::AppPick {
        model: key.into(),
        name: catalog[key]["name"].as_str().unwrap_or(key).into(),
        url: library.onnx_url(key).map_err(|e| e.to_string())?,
        at,
        spec,
    };
    openpilot_jetlink::app_pick::write(&jetlink_cache(), &pick).map_err(|e| e.to_string())
}

/// The comma's own driving model (`InternalDrivingModel` = index here).
/// drivingd reads it when it starts, so a change applies from the next drive.
/// Keep in the order of drivingd's `internal_model::MODELS`.
const INTERNAL_KEY: &str = "InternalDrivingModel";
const INTERNAL_MODELS: [(&str, &str, &str); 6] = [
    ("cd210", "CD210", "driving-models"),
    ("cheddar", "Cheddar", "driving-models-cheddar"),
    ("popv2", "POPv2", "driving-models-popv2"),
    ("nd", "North Dakota", "driving-models-nd"),
    ("dtr6", "DTR6", "driving-models-dtr6"),
    ("springbock", "Scarab (1.0)", "driving-models-springbock"),
];

fn internal_status(
    repository: &Path,
    params: Option<&openpilot_params::Params>,
) -> serde_json::Value {
    let read = |key| params.and_then(|params| params.get(key).ok().flatten());
    let value = read(INTERNAL_KEY).unwrap_or_default();
    let index = std::str::from_utf8(value.trim_ascii())
        .ok()
        .and_then(|text| text.parse::<usize>().ok())
        .filter(|index| *index < INTERNAL_MODELS.len())
        .unwrap_or(0);
    // What drivingd actually loaded on the last start: {selected, running,
    // error}. Missing until the first drive after the comma starts.
    let last = read("InternalDrivingModelStatus")
        .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
        .unwrap_or(serde_json::Value::Null);
    let models: Vec<_> = INTERNAL_MODELS
        .iter()
        .map(|&(id, name, directory)| {
            // A bundle that failed to unpack cannot run; the web marks it.
            let marker = if directory == "driving-models-springbock" {
                "graph.json"
            } else {
                "current.json"
            };
            let available = repository
                .join("rust/bin")
                .join(directory)
                .join(marker)
                .is_file();
            serde_json::json!({"id": id, "name": name, "available": available})
        })
        .collect();
    serde_json::json!({
        "selected": INTERNAL_MODELS[index].0,
        "models": models,
        "last": last,
    })
}

fn select_internal(params: &openpilot_params::Params, key: &str) -> Result<(), String> {
    let index = INTERNAL_MODELS
        .iter()
        .position(|(id, _, _)| *id == key)
        .ok_or("unknown internal model")?;
    params
        .put(INTERNAL_KEY, index.to_string().as_bytes())
        .map_err(|error| error.to_string())
}

fn server_version_path() -> Option<std::path::PathBuf> {
    // jetlink_adapter.model_root() is separate from the eGPU and App caches.
    let root = if openpilot_hardware_info::paths::Platform::detect().agnos {
        std::path::PathBuf::from("/data")
    } else {
        openpilot_hardware_info::paths::Paths::default()
            .comma_home()
            .ok()?
            .into()
    };
    Some(root.join("media/0/models/jetlink/server-version.json"))
}

fn add_server_version(value: &mut serde_json::Value, path: Option<&Path>) {
    if value["orin_enabled"] == true {
        value["orin_server"] = server_version::read(path);
    } else if let Some(fields) = value.as_object_mut() {
        fields.remove("orin_server");
    }
}

fn orin_status_with(
    value: &mut serde_json::Value,
    params: Option<&openpilot_params::Params>,
    parked: bool,
) {
    if let Some(p) = params {
        if openpilot_ssikssik::library(p, value, parked).is_ok() {
            add_server_version(value, server_version_path().as_deref());
            return;
        }
    }
    value["orin_editable"] = false.into();
    value["orin_can_schedule"] = false.into();
    value["orin_enabled"] = false.into();
}

fn status_with_parked(
    library: &Library,
    repository: &Path,
    params: Option<&openpilot_params::Params>,
    parked: bool,
) -> serde_json::Value {
    let mut value = library
        .status(monotonic())
        .unwrap_or_else(|error| serde_json::json!({"error": error.to_string()}));
    value["internal_model"] = internal_status(repository, params);
    orin_status_with(&mut value, params, parked);
    let cache = jetlink_cache();
    if let Some(pick) = openpilot_jetlink::app_pick::read(&cache) {
        let failed = openpilot_jetlink::app_pick::current(&cache).is_none();
        value["app_pick"] =
            serde_json::json!({"model": pick.model, "sha256": pick.spec.sha256, "failed": failed});
    }
    value
}

/// `model_library.status()` for the status payload, with the App pick.
pub fn status(repository: &Path) -> serde_json::Value {
    let library = Library::for_runtime(repository);
    let params = openpilot_params::Params::for_runtime().ok();
    status_with_parked(
        &library,
        repository,
        params.as_ref(),
        openpilot_jetlink::park::in_park(),
    )
}

fn reply(code: StatusCode, value: serde_json::Value) -> Response<Body> {
    let mut response = Response::new(Body::from(value.to_string()));
    *response.status_mut() = code;
    response.headers_mut().insert(
        hyper::header::CONTENT_TYPE,
        hyper::header::HeaderValue::from_static("application/json; charset=utf-8"),
    );
    response
}

fn handle_action(
    library: &Library,
    repository: &Path,
    params: Result<&openpilot_params::Params, &str>,
    bytes: &[u8],
) -> Result<serde_json::Value, String> {
    handle_action_with(
        library,
        repository,
        params,
        bytes,
        openpilot_jetlink::park::in_park(),
        Path::new(PARK_REQUEST_PATH),
    )
}

fn handle_action_with(
    library: &Library,
    repository: &Path,
    params: Result<&openpilot_params::Params, &str>,
    bytes: &[u8],
    parked: bool,
    park_request_path: &Path,
) -> Result<serde_json::Value, String> {
    let body: serde_json::Value =
        serde_json::from_slice(bytes).map_err(|_| "invalid model action")?;
    let fields = body.as_object().ok_or("invalid model action")?;
    if fields.len() != 2 || !fields.contains_key("action") || !fields.contains_key("model") {
        return Err("invalid model action".into());
    }
    let key = body["model"].as_str().unwrap_or_default();
    let params_opt = params.ok();
    if body["action"] == "orin" || body["action"] == "orin_usb" {
        let p = params.map_err(str::to_owned)?;
        if body["action"] == "orin_usb" {
            let enabled = body["model"].as_bool().ok_or("invalid Jetlink setting")?;
            let offroad = p.get_bool("IsOffroad").map_err(|e| e.to_string())?
                && !p.get_bool("IsOnroad").map_err(|e| e.to_string())?;
            if !offroad && !parked {
                return Err("park before changing Jetlink USB".into());
            }
            p.put_bool(openpilot_ssikssik::USB, enabled)
                .map_err(|e| e.to_string())?;
            if enabled {
                request_park_service(parked, park_request_path);
            }
        } else {
            let current = openpilot_ssikssik::selected(p).map_err(|e| e.to_string())?;
            let target = openpilot_ssikssik::model(key);
            if !openpilot_ssikssik::schedule(p, key).map_err(|e| e.to_string())? {
                return Err("enable Jetlink USB and select a listed model".into());
            }
            if let (Some(current), Some(target)) = (current, target) {
                if current.0 == target.0 {
                    // Re-selecting the active model must wake the parked worker even without a slot change.
                    request_park_service(parked, park_request_path);
                }
            }
        }
        return Ok(serde_json::json!({
            "ok": true,
            "library": status_with_parked(library, repository, Some(p), parked),
        }));
    }
    if body["action"] == "select_internal" {
        library.select_internal(key).map_err(|e| e.to_string())?;
        let mut status = library.status(monotonic()).map_err(|e| e.to_string())?;
        status["internal_model"] = internal_status(repository, params_opt);
        orin_status_with(&mut status, params_opt, parked);
        return Ok(serde_json::json!({"ok": true, "library": status}));
    }
    if body["action"] == "internal" {
        if !INTERNAL_MODELS.iter().any(|(id, _, _)| *id == key) {
            return Err("unknown internal model".into());
        }
        let p = params.map_err(str::to_owned)?;
        select_internal(p, key)?;
        let mut status = library.status(monotonic()).map_err(|e| e.to_string())?;
        status["internal_model"] = internal_status(repository, Some(p));
        orin_status_with(&mut status, Some(p), parked);
        return Ok(serde_json::json!({"ok": true, "library": status}));
    }
    let available = library.available().map_err(|e| e.to_string())?;
    if body["action"] != "select" || !available.contains_key(key) {
        return Err("unknown model action".into());
    }
    library.select(key).map_err(|e| e.to_string())?;
    let app_pick = pick_for_app(library, key);
    if let Err(error) = &app_pick {
        eprintln!("model library: App pick not saved: {error}");
    }
    let mut status = library.status(monotonic()).map_err(|e| e.to_string())?;
    status["internal_model"] = internal_status(repository, params_opt);
    orin_status_with(&mut status, params_opt, parked);
    if app_pick.is_ok() {
        status["app_pick"] = serde_json::json!({"model": key});
    }
    Ok(serde_json::json!({"ok": true, "library": status, "app_pick_error": app_pick.err()}))
}

pub async fn handle(request: Request<RequestBody>, repository: &Path) -> Response<Body> {
    if request.method() != Method::POST {
        return reply(
            StatusCode::METHOD_NOT_ALLOWED,
            serde_json::json!({"ok": false, "error": "405"}),
        );
    }
    let Ok(collected) = request.into_body().collect().await else {
        return reply(
            StatusCode::CONFLICT,
            serde_json::json!({"ok": false, "error": "invalid body"}),
        );
    };
    let bytes = collected.to_bytes();
    let repository = repository.to_owned();
    let result = tokio::task::spawn_blocking(move || -> Result<serde_json::Value, String> {
        let library = Library::for_runtime(&repository);
        let params = openpilot_params::Params::for_runtime().map_err(|e| e.to_string());
        handle_action(
            &library,
            &repository,
            params.as_ref().map_err(String::as_str),
            &bytes,
        )
    })
    .await;
    match result {
        Ok(Ok(value)) => reply(StatusCode::OK, value),
        Ok(Err(error)) => reply(
            StatusCode::CONFLICT,
            serde_json::json!({"ok": false, "error": error}),
        ),
        Err(error) => reply(
            StatusCode::CONFLICT,
            serde_json::json!({"ok": false, "error": error.to_string()}),
        ),
    }
}

/// `library_maintenance`: apply catalog retirements every 30 s offroad.
pub fn start_maintenance(repository: &Path, params: Option<openpilot_params::Params>) {
    let Some(params) = params else {
        return;
    };
    let library = Library::for_runtime(repository);
    let _ = std::thread::Builder::new()
        .name("model-library".into())
        .spawn(move || loop {
            let offroad = || {
                params.get_bool("IsOffroad").unwrap_or(false)
                    && !params.get_bool("IsOnroad").unwrap_or(false)
            };
            library.reconcile_retired(&offroad);
            std::thread::sleep(std::time::Duration::from_secs(30));
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_library() -> (tempfile::TempDir, Library, std::path::PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let repo = Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../../..")).to_path_buf();
        let mut library = Library::for_runtime(&repo);
        library.storage = dir.path().join("models");
        library.boot_id_path = dir.path().join("boot_id");
        std::fs::write(&library.boot_id_path, "boot-test\n").unwrap();
        (dir, library, repo)
    }

    #[test]
    fn internal_models_match_drivingd_order_and_springbock_marker() {
        assert_eq!(
            INTERNAL_MODELS,
            [
                ("cd210", "CD210", "driving-models"),
                ("cheddar", "Cheddar", "driving-models-cheddar"),
                ("popv2", "POPv2", "driving-models-popv2"),
                ("nd", "North Dakota", "driving-models-nd"),
                ("dtr6", "DTR6", "driving-models-dtr6"),
                ("springbock", "Scarab (1.0)", "driving-models-springbock"),
            ]
        );
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("rust/bin");
        std::fs::create_dir_all(bin.join("driving-models-dtr6")).unwrap();
        std::fs::write(bin.join("driving-models-dtr6/current.json"), "{}").unwrap();
        std::fs::create_dir_all(bin.join("driving-models-springbock")).unwrap();
        std::fs::write(bin.join("driving-models-springbock/current.json"), "{}").unwrap();

        let status = internal_status(dir.path(), None);
        let models = status["models"].as_array().unwrap();
        let find = |id: &str| models.iter().find(|m| m["id"] == id).unwrap();
        assert_eq!(find("dtr6")["name"], "DTR6");
        assert_eq!(find("dtr6")["available"], true);
        assert_eq!(find("springbock")["name"], "Scarab (1.0)");
        assert_eq!(find("springbock")["available"], false);

        std::fs::write(bin.join("driving-models-springbock/graph.json"), "{}").unwrap();
        let status = internal_status(dir.path(), None);
        let models = status["models"].as_array().unwrap();
        let springbock = models.iter().find(|m| m["id"] == "springbock").unwrap();
        assert_eq!(springbock["available"], true);
    }

    #[test]
    fn select_internal_and_legacy_internal_actions_support_springbock_and_dtr6() {
        let (dir, library, repo) = test_library();
        let params = openpilot_params::Params::open(&dir.path().join("params"), "d").unwrap();

        for (key, name) in [
            ("cd210", "CD210"),
            ("cheddar", "Cheddar"),
            ("springbock", "Scarab (1.0)"),
            ("dtr6", "DTR6"),
        ] {
            let body = serde_json::json!({"action": "select_internal", "model": key}).to_string();
            let reply = handle_action(&library, &repo, Ok(&params), body.as_bytes()).unwrap();
            assert_eq!(reply["ok"], true);
            assert_eq!(library.internal_selected(), key);
            assert_eq!(library.internal_effective_id(), "springbock");
            let selection = &reply["library"]["internal_selection"];
            assert_eq!(selection["selected"], key);
            assert_eq!(selection["effective"], "springbock");
            assert_eq!(selection["reboot_required"], key != "springbock");
            assert_eq!(reply["library"]["internal"], "Scarab (1.0)");
            let row = selection["models"]
                .as_array()
                .unwrap()
                .iter()
                .find(|m| m["id"] == key)
                .unwrap();
            assert_eq!(row["name"], name);
        }

        // select_internal does not require Params to save internal-selection.json.
        let body = serde_json::json!({"action": "select_internal", "model": "cd210"}).to_string();
        let reply =
            handle_action(&library, &repo, Err("params unavailable"), body.as_bytes()).unwrap();
        assert_eq!(reply["ok"], true);
        assert_eq!(reply["library"]["internal_selection"]["selected"], "cd210");

        for (key, expected_index) in [("springbock", b"5".as_slice()), ("dtr6", b"4".as_slice())] {
            let body = serde_json::json!({"action": "internal", "model": key}).to_string();
            let reply = handle_action(&library, &repo, Ok(&params), body.as_bytes()).unwrap();
            assert_eq!(reply["ok"], true);
            assert_eq!(
                params.get(INTERNAL_KEY).unwrap().as_deref(),
                Some(expected_index)
            );
            assert_eq!(reply["library"]["internal_model"]["selected"], key);
        }

        for bad in [
            serde_json::json!({"action": "select_internal", "model": "unknown"}),
            serde_json::json!({"action": "select_internal", "model": "../cd210"}),
            serde_json::json!({"action": "select_internal", "model": "popv2"}),
            serde_json::json!({"action": "select_internal", "model": null}),
            serde_json::json!({"action": "internal", "model": "unknown"}),
            serde_json::json!({"action": "delete", "model": "springbock"}),
        ] {
            assert!(handle_action(&library, &repo, Ok(&params), bad.to_string().as_bytes()).is_err());
        }
    }

    #[test]
    fn orin_usb_enable_in_park_requests_service_window() {
        let (dir, library, repo) = test_library();
        let params = openpilot_params::Params::open(&dir.path().join("params"), "d").unwrap();
        let request_path = dir.path().join("ssikssik-jetlink-request");
        params.put_bool("IsOnroad", true).unwrap();

        let enable = serde_json::json!({"action": "orin_usb", "model": true}).to_string();
        let disable = serde_json::json!({"action": "orin_usb", "model": false}).to_string();

        // Onroad and not parked: rejected without modifying USB or writing a request.
        assert!(handle_action_with(
            &library,
            &repo,
            Ok(&params),
            enable.as_bytes(),
            false,
            &request_path,
        )
        .is_err());
        assert!(!params.get_bool(openpilot_ssikssik::USB).unwrap());
        assert!(!request_path.exists());

        // Onroad while parked: enables USB and publishes monotonic ns park request.
        let reply = handle_action_with(
            &library,
            &repo,
            Ok(&params),
            enable.as_bytes(),
            true,
            &request_path,
        )
        .unwrap();
        assert_eq!(reply["ok"], true);
        assert_eq!(reply["library"]["orin_enabled"], true);
        assert_eq!(reply["library"]["orin_editable"], true);
        assert!(params.get_bool(openpilot_ssikssik::USB).unwrap());
        let token: u64 = std::fs::read_to_string(&request_path)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        assert!(token > 0);

        // Disabling USB while parked must not publish a park service request.
        std::fs::remove_file(&request_path).unwrap();
        let reply = handle_action_with(
            &library,
            &repo,
            Ok(&params),
            disable.as_bytes(),
            true,
            &request_path,
        )
        .unwrap();
        assert_eq!(reply["ok"], true);
        assert!(!params.get_bool(openpilot_ssikssik::USB).unwrap());
        assert!(!request_path.exists());

        // Offroad without park window: enables USB without publishing a park request.
        params.put_bool("IsOnroad", false).unwrap();
        params.put_bool("IsOffroad", true).unwrap();
        let reply = handle_action_with(
            &library,
            &repo,
            Ok(&params),
            enable.as_bytes(),
            false,
            &request_path,
        )
        .unwrap();
        assert_eq!(reply["ok"], true);
        assert!(params.get_bool(openpilot_ssikssik::USB).unwrap());
        assert!(!request_path.exists());
    }

    #[test]
    fn orin_reselecting_active_model_in_park_requests_service_window() {
        let (dir, library, repo) = test_library();
        let params = openpilot_params::Params::open(&dir.path().join("params"), "d").unwrap();
        let request_path = dir.path().join("ssikssik-jetlink-request");
        params.put_bool("IsOnroad", true).unwrap();
        params.put_bool(openpilot_ssikssik::USB, true).unwrap();

        let default_model = openpilot_ssikssik::model("default").unwrap();
        let other_model = openpilot_ssikssik::model("n16-kr-v8").unwrap();
        assert_ne!(default_model.0, other_model.0);

        // Selecting a different model schedules NEXT without requesting a park retry.
        let pick_other = serde_json::json!({"action": "orin", "model": "n16-kr-v8"}).to_string();
        let reply = handle_action_with(
            &library,
            &repo,
            Ok(&params),
            pick_other.as_bytes(),
            true,
            &request_path,
        )
        .unwrap();
        assert_eq!(reply["ok"], true);
        assert_eq!(reply["library"]["orin_next_model"], other_model.0);
        assert!(!request_path.exists());

        // Re-selecting the active model when not parked must not write a park request.
        let pick_default_alias =
            serde_json::json!({"action": "orin", "model": "default"}).to_string();
        let reply = handle_action_with(
            &library,
            &repo,
            Ok(&params),
            pick_default_alias.as_bytes(),
            false,
            &request_path,
        )
        .unwrap();
        assert_eq!(reply["ok"], true);
        assert!(!request_path.exists());

        // Re-selecting the active model by alias while parked publishes a park request.
        let reply = handle_action_with(
            &library,
            &repo,
            Ok(&params),
            pick_default_alias.as_bytes(),
            true,
            &request_path,
        )
        .unwrap();
        assert_eq!(reply["ok"], true);
        let token: u64 = std::fs::read_to_string(&request_path)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        assert!(token > 0);

        // Re-selecting the active model by full SHA while parked also publishes a park request.
        std::fs::remove_file(&request_path).unwrap();
        let pick_default_sha =
            serde_json::json!({"action": "orin", "model": default_model.0}).to_string();
        let reply = handle_action_with(
            &library,
            &repo,
            Ok(&params),
            pick_default_sha.as_bytes(),
            true,
            &request_path,
        )
        .unwrap();
        assert_eq!(reply["ok"], true);
        let token: u64 = std::fs::read_to_string(&request_path)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        assert!(token > 0);

        // Active non-default model re-selection also triggers a park request; disabled USB rejects.
        std::fs::remove_file(&request_path).unwrap();
        params
            .put(
                openpilot_ssikssik::ACTIVE,
                serde_json::json!({"sha256": other_model.0, "displayName": other_model.1})
                    .to_string()
                    .as_bytes(),
            )
            .unwrap();
        let reply = handle_action_with(
            &library,
            &repo,
            Ok(&params),
            pick_other.as_bytes(),
            true,
            &request_path,
        )
        .unwrap();
        assert_eq!(reply["ok"], true);
        assert!(request_path.exists());

        std::fs::remove_file(&request_path).unwrap();
        params.put_bool(openpilot_ssikssik::USB, false).unwrap();
        assert!(handle_action_with(
            &library,
            &repo,
            Ok(&params),
            pick_other.as_bytes(),
            true,
            &request_path,
        )
        .is_err());
        assert!(!request_path.exists());
    }
}
