//! Exercise the real HTTP decoder over an in-memory connection. No D-Bus,
//! radio, hardware commands or physical Params are involved.
use super::{support::Support, Service};
use hyper::{server::conn::http1, service::service_fn};
use hyper_util::rt::TokioIo;
use openpilot_bluetooth::{
    bluez::{gatt::B1_SERVICE, Device},
    Address,
};
use openpilot_params::Params;
use serde_json::{json, Value};
use std::{
    convert::Infallible,
    fs,
    path::Path,
    sync::{Arc, Mutex},
};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const FIRST: &str = "02:AA:00:00:00:01";
const SECOND: &str = "02:AA:00:00:00:02";
const DONGLE: &str = "02:AA:00:00:00:03";
const JSON: &str = "Content-Type: application/json; charset=utf-8\r\n";

fn device(mac: &str, paired: bool) -> Device {
    Device {
        address: Some(mac.into()),
        name: "fixture".into(),
        paired,
        connected: false,
        trusted: false,
        uuids: vec![],
        rssi: None,
        battery: None,
    }
}

fn fixture(root: &Path) -> Service {
    let mut service = Service::fields(
        root.join("config.json"),
        root.to_owned(),
        "/bin/true".into(),
        Some("unix:path=/nonexistent-bluetooth-test-bus".into()),
        Some(100.),
    );
    service.params = Some(Params::open(&root.join("params"), "d").unwrap());
    service.support = Support::at(root);
    service.devices = Some(vec![
        device(FIRST, true),
        device(SECOND, true),
        device(DONGLE, false),
    ]);
    write(
        root,
        "status.json",
        json!({"time":100., "started":true, "stationary":false}),
    );
    service
}

fn write(root: &Path, file: &str, value: Value) {
    fs::write(root.join(file), value.to_string()).unwrap();
}

fn read(root: &Path, file: &str) -> Value {
    serde_json::from_slice(&fs::read(root.join(file)).unwrap()).unwrap()
}

async fn wire(service: &Arc<Service>, request: &str, tail: &str) -> (u16, String) {
    let (mut client, server) = tokio::io::duplex(128 * 1024);
    let serve = service_fn(|req| async {
        Ok::<_, Infallible>(super::handle(crate::http::decode_request(req), service.clone()).await)
    });
    let connection = http1::Builder::new().serve_connection(TokioIo::new(server), serve);
    let exchange = async {
        client.write_all(request.as_bytes()).await.unwrap();
        if !tail.is_empty() {
            tokio::task::yield_now().await;
            client.write_all(tail.as_bytes()).await.unwrap();
        }
        let mut response = String::new();
        client.read_to_string(&mut response).await.unwrap();
        response
    };
    let (result, response) = tokio::join!(connection, exchange);
    result.unwrap();
    let (headers, body) = response.split_once("\r\n\r\n").unwrap();
    (headers[9..12].parse().unwrap(), body.into())
}

async fn request(
    service: &Arc<Service>,
    method: &str,
    path: &str,
    headers: &str,
    body: &str,
) -> (u16, String) {
    let req = format!("{method} /api/bluetooth{path} HTTP/1.1\r\nHost: test\r\nConnection: close\r\n{headers}Content-Length: {}\r\n\r\n{body}",body.len());
    wire(service, &req, "").await
}

async fn post(service: &Arc<Service>, op: &str, body: Value) -> (u16, String) {
    request(service, "POST", &format!("/{op}"), JSON, &body.to_string()).await
}

async fn status(service: &Arc<Service>) -> Value {
    let (code, body) = request(service, "GET", "", "", "").await;
    assert_eq!(code, 200, "{body}");
    serde_json::from_str(&body).unwrap()
}

#[tokio::test]
async fn heartbeat_must_be_present_fresh_and_not_stopped_even_while_waiting() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    let mut s = fixture(root);
    s.timestamp = Some(1.);
    fs::remove_file(root.join("status.json")).unwrap();
    assert!(!s.runtime().unwrap().get("alive").truth());
    s.timestamp = Some(100.);
    let s = Arc::new(s);
    let unavailable = (409, "Bluetooth input service unavailable".to_owned());
    assert_eq!(post(&s, "config", json!({})).await, unavailable);
    for invalid in [
        json!({"time":98,"stationary":true}),
        json!({"time":101}),
        json!({"time":100,"stopped":true}),
        json!({"time":"100"}),
        json!([]),
    ] {
        write(root, "status.json", invalid);
        assert_eq!(post(&s, "scan", json!({})).await, unavailable);
        assert_eq!(status(&s).await["runtime"]["alive"], false);
    }
    write(
        root,
        "status.json",
        json!({"time":98.001,"stationary":false}),
    );
    let runtime = &status(&s).await["runtime"];
    assert_eq!(runtime["alive"], true);
    assert_eq!(runtime["stationary"], false);
    let lock = s.mutation.lock().await;
    let queued = post(&s, "config", json!({}));
    tokio::pin!(queued);
    assert!(futures_util::poll!(&mut queued).is_pending());
    write(root, "status.json", json!({"time":100,"stopped":true}));
    drop(lock);
    assert_eq!(queued.await, unavailable);
    assert!(!s.config.exists());
}

#[tokio::test]
async fn request_guards_and_body_limits_apply_before_setup() {
    let tmp = TempDir::new().unwrap();
    let s = Arc::new(fixture(tmp.path()));
    for header in [
        "Origin: https://other.test\r\n",
        "Sec-Fetch-Site: cross-site\r\n",
    ] {
        assert_eq!(
            request(&s, "POST", "/config", &format!("{header}{JSON}"), "{}")
                .await
                .0,
            403
        );
    }
    assert_eq!(request(&s, "POST", "/config", "", "{}").await.0, 415);
    assert_eq!(request(&s, "GET", "/learn", "", "").await.0, 405);
    assert_eq!(request(&s, "HEAD", "", "", "").await, (200, String::new()));
    assert_eq!(request(&s, "POST", "/config", JSON, "{").await.0, 400);
    assert_eq!(
        post(&s, "config", json!([])).await,
        (400, "object required".into())
    );
    assert_eq!(
        post(&s, "fire", json!({"action":"accelCruise"})).await.0,
        404
    );
    assert_eq!(
        request(&s, "POST", "/config", JSON, &" ".repeat(32769))
            .await
            .0,
        413
    );
    let req = format!("POST /api/bluetooth/config HTTP/1.1\r\nHost: test\r\nConnection: close\r\n{JSON}Transfer-Encoding: chunked\r\n\r\n2\r\n{{}}\r\n");
    let tail = format!("7fff\r\n{}\r\n0\r\n\r\n", " ".repeat(32767));
    assert_eq!(wire(&s, &req, &tail).await.0, 413);
    assert!(!s.config.exists());
}

#[tokio::test]
async fn paired_mapping_and_learning_preserve_other_remotes_and_command_journals() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    let s = Arc::new(fixture(root));
    let device =
        json!({"profile":"generic","enabled":true,"mapping":{"key:115@double":"carrotCruise"}});
    let save = |mac: &str| json!({"address":mac,"device":device});
    assert_eq!(
        post(&s, "device-config", save(DONGLE)).await,
        (400, "pair devices before configuring input".into())
    );
    assert_eq!(
        post(&s, "learn", json!({"address":FIRST,"enabled":true}))
            .await
            .0,
        400
    );
    assert_eq!(
        post(&s, "config", json!({"devices":{FIRST:device}}))
            .await
            .0,
        200
    );
    assert_eq!(post(&s, "device-config", save(SECOND)).await.0, 200);
    let mut change = save(FIRST);
    change["device"]["mapping"] = json!({"key:115":"notACommand"});
    assert_eq!(post(&s, "device-config", change.clone()).await.0, 400);
    assert!(!root.join("cancelled.json").exists());
    change["device"]["mapping"] = json!({"1@long":"carrotCruise"});
    assert_eq!(post(&s, "device-config", change).await.0, 200);
    let view = status(&s).await;
    assert_eq!(
        view["config"]["devices"][SECOND]["mapping"],
        device["mapping"]
    );
    assert_eq!(
        view["config"]["devices"][FIRST]["gestures"],
        json!({"long":true,"double":false})
    );
    assert_eq!(view["actions"].as_array().unwrap().len(), 19);
    assert_eq!(view["actions"][18], "hazardFast");
    assert_eq!(read(root, "cancelled.json"), json!({FIRST:100.}));
    for channel in ["cruise", "lane", "blinker", "attention"] {
        assert!(!root.join(format!("{channel}.json")).exists());
    }
    let journal = json!({"events":[{"address":FIRST},{"address":SECOND}]});
    write(root, "cruise.json", journal.clone());
    for enabled in [json!(0), json!("true"), Value::Null] {
        assert_eq!(
            post(&s, "learn", json!({"address":SECOND,"enabled":enabled}))
                .await
                .0,
            400
        );
    }
    assert_eq!(
        post(&s, "learn", json!({"address":SECOND,"enabled":true}))
            .await
            .0,
        200
    );
    assert_eq!(
        read(root, "learn.json"),
        json!({"address":SECOND,"until":220.})
    );
    assert_eq!(
        read(root, "cancelled.json"),
        json!({FIRST:100.,SECOND:100.})
    );
    assert_eq!(
        post(&s, "learn", json!({"address":SECOND,"enabled":false}))
            .await
            .0,
        200
    );
    assert_eq!(read(root, "learn.json"), json!({}));
    assert_eq!(read(root, "cruise.json"), journal);
}

#[tokio::test]
async fn only_scanned_obd_choices_are_saved_and_forgetting_is_selective() {
    let tmp = TempDir::new().unwrap();
    let s = Arc::new(fixture(tmp.path()));
    let params = s.params.as_ref().unwrap();
    let selected = json!({"address":DONGLE.to_lowercase()});
    for mac in ["bad", "02:AA:00:00:00:09"] {
        assert_eq!(post(&s, "obd-select", json!({"address":mac})).await.0, 400);
    }
    assert_eq!(params.get("ObdBleAddress").unwrap(), None);
    assert_eq!(post(&s, "obd-select", selected.clone()).await.0, 200);
    assert_eq!(status(&s).await["obd"]["address"], DONGLE);
    assert_eq!(
        params.get("ObdBleAddress").unwrap().unwrap(),
        DONGLE.as_bytes()
    );
    s.forget_device(&Address::parse(FIRST).unwrap()).unwrap();
    assert_eq!(status(&s).await["obd"]["address"], DONGLE);
    s.forget_device(&Address::parse(DONGLE).unwrap()).unwrap();
    assert_eq!(params.get("ObdBleAddress").unwrap(), None);
    assert_eq!(post(&s, "obd-select", selected.clone()).await.0, 200);
    for _ in 0..2 {
        assert_eq!(post(&s, "obd-forget", json!({})).await.0, 200);
        assert_eq!(status(&s).await["obd"]["address"], "");
    }
    let mut s = Arc::try_unwrap(s).ok().unwrap();
    s.params = None;
    assert_eq!(post(&Arc::new(s), "obd-select", selected).await.0, 503);
}

#[tokio::test]
async fn b1_registration_requires_compatible_scan_and_never_exposes_enrollment_key() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    let mut s = fixture(root);
    let first = &mut s.devices.as_mut().unwrap()[0];
    first.name = "Carrot-B1".into();
    first.uuids = vec![B1_SERVICE.into()];
    s.b1 = Some(Arc::new(crate::b1::Shared {
        state: Mutex::new("idle".into()),
        firmware: Mutex::new("waiting".into()),
        next_discovery: Mutex::new(25.),
    }));
    let s = Arc::new(s);
    write(
        root,
        "b1-monitor.json",
        json!({"address":FIRST,"key":"private-fixture-key"}),
    );
    let view = status(&s).await;
    assert_eq!(
        view["b1"],
        json!({"address":FIRST,"state":"idle","firmware":"waiting"})
    );
    assert!(!view.to_string().contains("private-fixture-key"));
    write(
        root,
        "b1-monitor.json",
        json!({"address":{"key":"private-fixture-key"}}),
    );
    assert_eq!(status(&s).await["b1"]["address"], Value::Null);
    assert_eq!(
        post(&s, "b1-register", json!({"address":SECOND})).await,
        (400, "Scan for a ssikssik B1 service first".into())
    );
    assert!(root.join("b1-monitor.json").exists());
    assert_eq!(
        post(&s, "b1-register", json!({"address":FIRST})).await.0,
        200
    );
    assert_eq!(read(root, "b1-discovery.json"), json!({"selected":FIRST}));
    assert!(!root.join("b1-monitor.json").exists());
    assert_eq!(*s.b1.as_ref().unwrap().next_discovery.lock().unwrap(), 0.);
    assert_eq!(post(&s, "b1-forget", json!({})).await.0, 200);
    assert_eq!(read(root, "b1-discovery.json"), json!({"disabled":true}));
}

#[tokio::test]
async fn image_required_and_radio_off_are_distinct_and_migration_is_boot_bound() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    let put = |name: &str, contents: &str| {
        let path = root.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, contents).unwrap();
    };
    put("sys/firmware/devicetree/base/model", "comma mici\0");
    put("VERSION", "20.8\n");
    put("proc/sys/kernel/random/boot_id", "test-boot\n");
    let mut s = fixture(root);
    s.command = root.join("must-not-run");
    let s = Arc::new(s);
    let view = status(&s).await;
    assert_eq!(view["imageRequired"], true);
    assert_eq!(view["bt2Status"], "waiting");
    assert_eq!(view["radioEnabled"], false);
    assert_eq!(view["available"], false);
    assert_eq!(view["devices"], json!([]));
    assert!(view.get("error").is_none());
    for operation in [
        "radio",
        "scan",
        "pair",
        "connect",
        "obd-select",
        "b1-register",
    ] {
        let (code, body) = post(&s, operation, json!({})).await;
        assert_eq!(code, 409);
        assert!(body.contains("OS"));
    }
    for (marker, expected) in [
        ("ready another-boot", "paused"),
        ("ready test-boot", "ready"),
        ("rollback", "paused"),
    ] {
        put("data/ssikssik-bt2-migration", marker);
        assert_eq!(status(&s).await["bt2Status"], expected);
    }
    put("usr/comma/bluetooth-radio", "");
    assert!(Support::at(root).image_required);
    put("usr/libexec/bluetooth/bluetoothd", "");
    put(
        "etc/ssikssik-bluetooth-release",
        "VARIANT=20.8-ssikssik-bt2\n",
    );
    let mut off = fixture(root);
    off.command = "/bin/false".into();
    let view = status(&Arc::new(off)).await;
    assert_eq!(view["imageRequired"], false);
    assert_eq!(view["bt2Status"], Value::Null);
    assert_eq!(view["radioEnabled"], false);
    assert_eq!(view["available"], false);
    assert_eq!(view["adapters"], json!([]));
    assert!(view.get("error").is_none());
}
