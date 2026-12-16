//! Model library API and offroad maintenance from carrot's
//! `server/features/egpu_model.py` (`api_library`, `library_maintenance`).
mod server_version;
use crate::http::{Body, RequestBody};
use http_body_util::BodyExt;
use hyper::{Method, Request, Response, StatusCode};
use openpilot_usbgpu::library::Library;
use std::path::Path;

pub const ROUTE: &str = "/api/egpu/model/library";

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

fn orin_status(value: &mut serde_json::Value, params: Option<&openpilot_params::Params>) {
    if let Some(p) = params {
        if openpilot_ssikssik::library(p, value, openpilot_jetlink::park::in_park()).is_ok() {
            add_server_version(value, server_version_path().as_deref());
            return;
        }
    }
    value["orin_editable"] = false.into();
    value["orin_can_schedule"] = false.into();
    value["orin_enabled"] = false.into();
}

fn status_with(
    library: &Library,
    repository: &Path,
    params: Option<&openpilot_params::Params>,
) -> serde_json::Value {
    let mut value = library
        .status(monotonic())
        .unwrap_or_else(|error| serde_json::json!({"error": error.to_string()}));
    value["internal_model"] = internal_status(repository, params);
    orin_status(&mut value, params);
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
    status_with(&library, repository, params.as_ref())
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
            if !offroad && !openpilot_jetlink::park::in_park() {
                return Err("park before changing Jetlink USB".into());
            }
            p.put_bool(openpilot_ssikssik::USB, enabled)
                .map_err(|e| e.to_string())?;
        } else if !openpilot_ssikssik::schedule(p, key).map_err(|e| e.to_string())? {
            return Err("enable Jetlink USB and select a listed model".into());
        }
        return Ok(serde_json::json!({"ok": true, "library": status_with(library, repository, Some(p))}));
    }
    if body["action"] == "select_internal" {
        library.select_internal(key).map_err(|e| e.to_string())?;
        let mut status = library.status(monotonic()).map_err(|e| e.to_string())?;
        status["internal_model"] = internal_status(repository, params_opt);
        orin_status(&mut status, params_opt);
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
        orin_status(&mut status, Some(p));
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
    orin_status(&mut status, params_opt);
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
}
