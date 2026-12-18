use super::{
    http::{handle, matches},
    schema::{current_schema_catalog, field_definition, service_definition},
    semantics::{field_semantics, registry_provenance, service_semantics},
    Replay, REPLAY_CACHE_VERSION, REPLAY_TIMELINE_MAGIC, REPLAY_TIMELINE_VERSION,
};
use crate::http::decode_request;
use bytes::Bytes;
use capnp::{message::Builder, serialize};
use hyper::{
    header,
    server::conn::http1,
    service::service_fn,
    HeaderMap, Method, StatusCode,
};
use hyper_util::rt::TokioIo;
use openpilot_cereal::log_capnp::{event, init_data, sentinel};
use serde_json::{json, Value as JsonValue};
use std::{convert::Infallible, fs, io::Write, path::Path, sync::Arc};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

fn encode_event(build: impl FnOnce(event::Builder<'_>)) -> Vec<u8> {
    let mut msg = Builder::new_default();
    build(msg.init_root::<event::Builder<'_>>());
    serialize::write_message_to_words(&msg)
}

fn write_sample_rlog_zst(dir: &Path) {
    let base_ns: u64 = 10_000_000_000;
    let mut raw = Vec::new();

    raw.extend(encode_event(|mut ev| {
        ev.set_log_mono_time(1);
        ev.set_valid(true);
        let mut init = ev.init_init_data();
        init.set_git_commit("abc123def");
        init.set_git_branch("ssikssik-rust");
        init.set_git_src_commit("src456");
        init.set_version("0.9.9-test");
        init.set_device_type(init_data::DeviceType::Tici);
        init.set_dirty(true);
        init.set_passive(false);
    }));

    raw.extend(encode_event(|mut ev| {
        ev.set_log_mono_time(base_ns);
        ev.set_valid(true);
        let mut s = ev.init_sentinel();
        s.set_type(sentinel::SentinelType::StartOfSegment);
    }));

    // 201 carState frames with a spike at index 100 and one invalid frame at index 150.
    for index in 0..201u64 {
        raw.extend(encode_event(|mut ev| {
            ev.set_log_mono_time(base_ns + index * 10_000_000);
            ev.set_valid(index != 150);
            let mut cs = ev.init_car_state();
            cs.set_v_ego(if index == 100 { 80.0 } else { (index % 7) as f32 });
            let mut cruise = cs.init_cruise_state();
            cruise.set_enabled(index >= 120);
        }));
    }

    // Two modelV2 frames with nested leads list.
    raw.extend(encode_event(|mut ev| {
        ev.set_log_mono_time(base_ns + 50_000_000);
        ev.set_valid(true);
        let mut m = ev.init_model_v2();
        m.set_frame_id(1);
        let mut leads = m.init_leads_v3(2);
        leads.reborrow().get(0).set_prob(0.1);
        leads.reborrow().get(1).set_prob(0.9);
    }));
    raw.extend(encode_event(|mut ev| {
        ev.set_log_mono_time(base_ns + 150_000_000);
        ev.set_valid(true);
        let mut m = ev.init_model_v2();
        m.set_frame_id(2);
        let mut leads = m.init_leads_v3(1);
        leads.reborrow().get(0).set_prob(0.3);
    }));

    // Two gpsLocation frames for snapshot + redaction check.
    raw.extend(encode_event(|mut ev| {
        ev.set_log_mono_time(base_ns);
        ev.set_valid(true);
        let mut gps = ev.init_gps_location();
        gps.set_latitude(37.1);
        gps.set_longitude(127.1);
        gps.set_speed(1.0);
    }));
    raw.extend(encode_event(|mut ev| {
        ev.set_log_mono_time(base_ns + 2_000_000_000);
        ev.set_valid(false);
        let mut gps = ev.init_gps_location();
        gps.set_latitude(37.2);
        gps.set_longitude(127.2);
        gps.set_speed(2.0);
    }));

    // Selfdrive engage transition for eventIndex.
    raw.extend(encode_event(|mut ev| {
        ev.set_log_mono_time(base_ns + 100_000_000);
        ev.set_valid(true);
        ev.init_selfdrive_state().set_enabled(false);
    }));
    raw.extend(encode_event(|mut ev| {
        ev.set_log_mono_time(base_ns + 500_000_000);
        ev.set_valid(true);
        ev.init_selfdrive_state().set_enabled(true);
    }));

    raw.extend(encode_event(|mut ev| {
        ev.set_log_mono_time(base_ns + 2_000_000_000);
        ev.set_valid(true);
        let mut s = ev.init_sentinel();
        s.set_type(sentinel::SentinelType::EndOfSegment);
    }));

    let mut encoder = zstd::stream::write::Encoder::new(Vec::new(), 1).unwrap();
    encoder.write_all(&raw).unwrap();
    let compressed = encoder.finish().unwrap();
    fs::write(dir.join("rlog.zst"), compressed).unwrap();
}

async fn send(
    replay: Arc<Replay>,
    method: Method,
    uri: &str,
    body: Option<JsonValue>,
) -> (StatusCode, HeaderMap, Bytes) {
    let bytes = body
        .map(|v| serde_json::to_vec(&v).unwrap())
        .unwrap_or_default();
    let (client, server) = tokio::io::duplex(256 * 1024);
    let server_task = tokio::spawn(async move {
        let svc = service_fn(move |req| {
            let replay = Arc::clone(&replay);
            async move { Ok::<_, Infallible>(handle(decode_request(req), replay).await) }
        });
        let _ = http1::Builder::new()
            .keep_alive(false)
            .serve_connection(TokioIo::new(server), svc)
            .await;
    });

    let (mut reader, mut writer) = tokio::io::split(client);
    let mut raw_req = format!(
        "{} {} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\nContent-Length: {}\r\n",
        method.as_str(),
        uri,
        bytes.len()
    );
    if !bytes.is_empty() {
        raw_req.push_str("Content-Type: application/json\r\n");
    }
    raw_req.push_str("\r\n");
    writer.write_all(raw_req.as_bytes()).await.unwrap();
    if !bytes.is_empty() {
        writer.write_all(&bytes).await.unwrap();
    }
    writer.flush().await.unwrap();

    let mut raw_resp = Vec::new();
    reader.read_to_end(&mut raw_resp).await.unwrap();
    drop(writer);
    let _ = server_task.await;

    let split = raw_resp
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .expect("HTTP header separator");
    let head_str = std::str::from_utf8(&raw_resp[..split]).unwrap();
    let body_bytes = Bytes::copy_from_slice(&raw_resp[split + 4..]);
    let mut lines = head_str.split("\r\n");
    let status_line = lines.next().unwrap();
    let code: u16 = status_line.split_whitespace().nth(1).unwrap().parse().unwrap();
    let mut headers = HeaderMap::new();
    for line in lines {
        if let Some((name, val)) = line.split_once(':') {
            if let (Ok(k), Ok(v)) = (
                header::HeaderName::from_bytes(name.trim().as_bytes()),
                header::HeaderValue::from_str(val.trim()),
            ) {
                headers.insert(k, v);
            }
        }
    }
    (StatusCode::from_u16(code).unwrap(), headers, body_bytes)
}

#[test]
fn route_matching_covers_all_six_replay_endpoints() {
    for path in [
        "/api/dashcam/replay/00000001--route--0",
        "/api/dashcam/replay/00000001--route--0/timeline",
        "/api/dashcam/replay/00000001--route--0/stats",
        "/api/dashcam/replay/00000001--route--0/schema",
        "/api/dashcam/replay/00000001--route--0/query",
        "/api/dashcam/replay/00000001--route--0/snapshot",
    ] {
        assert!(matches(path), "expected match for {path}");
    }
    for path in [
        "/api/dashcam/replay",
        "/api/dashcam/replay/",
        "/api/dashcam/replay/00000001--route--0/unknown",
        "/api/dashcam/replay-source/00000001--route--0",
    ] {
        assert!(!matches(path), "unexpected match for {path}");
    }
}

#[test]
fn schema_catalog_and_semantics_match_curated_units_and_resources() {
    let catalog = current_schema_catalog();
    assert!(catalog.len() > 50);
    assert!(service_definition("carState").is_some());
    let v_ego = field_definition("carState", "carState.vEgo").expect("carState.vEgo");
    assert_eq!(v_ego["unit"], "m/s");
    assert_eq!(v_ego["unitStatus"], "verified-source");
    assert_eq!(v_ego["statisticsPolicy"], "continuous-numeric");
    assert_eq!(v_ego["recommendedView"], "graph");

    let gps_lat = field_semantics("gpsLocation", "gpsLocation.latitude", "float64");
    assert_eq!(gps_lat.privacy, "route-location");
    assert_eq!(gps_lat.unit, "deg");

    let svc = service_semantics("carState");
    assert_eq!(svc.group, "vehicle");

    let prov = registry_provenance();
    assert!(prov["fieldOverrideCount"].as_u64().unwrap_or(0) > 100);
    assert!(prov["serviceOverrideCount"].as_u64().unwrap_or(0) > 50);
}

#[tokio::test]
async fn end_to_end_six_replay_http_endpoints_and_errors() {
    let root = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    let segment = "00000001--replaytest--0";
    let seg_dir = root.path().join(segment);
    fs::create_dir(&seg_dir).unwrap();
    write_sample_rlog_zst(&seg_dir);

    let replay = Replay::for_test(root.path().to_path_buf(), cache.path().to_path_buf());

    // 1. GET /api/dashcam/replay/{segment} (manifest)
    let (status, _, body) = send(
        Arc::clone(&replay),
        Method::GET,
        &format!("/api/dashcam/replay/{segment}"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let manifest: JsonValue = serde_json::from_slice(&body).unwrap();
    assert_eq!(manifest["ok"], true);
    assert_eq!(manifest["version"], REPLAY_CACHE_VERSION);
    assert_eq!(manifest["segment"], segment);
    assert_eq!(manifest["source"], "rlog.zst");
    assert!(manifest.get("fingerprint").is_none());
    assert_eq!(manifest["rawDurationMs"], 2000);
    assert_eq!(manifest["rawDurationBasis"], "sentinel");
    assert_eq!(manifest["rawInvalidEventCount"], 2);
    assert_eq!(manifest["recordedSchema"]["gitCommit"], "abc123def");
    assert_eq!(manifest["recordedSchema"]["deviceType"], "tici");
    assert_eq!(manifest["rawServiceStats"]["carState"]["count"], 201);
    assert_eq!(manifest["rawServiceStats"]["carState"]["invalidCount"], 1);
    assert!(manifest["eventIndex"]
        .as_array()
        .unwrap()
        .iter()
        .any(|e| e["type"] == "control_engaged"));

    // 2. GET /api/dashcam/replay/{segment}/timeline (CVR1 binary)
    let (status, headers, body) = send(
        Arc::clone(&replay),
        Method::GET,
        &format!("/api/dashcam/replay/{segment}/timeline"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers[header::CONTENT_TYPE], "application/octet-stream");
    assert_eq!(headers[header::CACHE_CONTROL], "private, max-age=3600");
    assert_eq!(&body[..4], REPLAY_TIMELINE_MAGIC);
    assert_eq!(
        u16::from_le_bytes([body[4], body[5]]),
        REPLAY_TIMELINE_VERSION
    );

    // 3. GET /api/dashcam/replay/{segment}/stats
    let (status, _, body) = send(
        Arc::clone(&replay),
        Method::GET,
        &format!("/api/dashcam/replay/{segment}/stats"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let stats: JsonValue = serde_json::from_slice(&body).unwrap();
    assert_eq!(stats["ok"], true);
    assert_eq!(stats["rawDurationMs"], 2000);
    assert_eq!(stats["rawServiceStats"]["carState"]["count"], 201);

    // 4. GET /api/dashcam/replay/{segment}/schema
    let (status, _, body) = send(
        Arc::clone(&replay),
        Method::GET,
        &format!("/api/dashcam/replay/{segment}/schema?service=carState"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let schema: JsonValue = serde_json::from_slice(&body).unwrap();
    assert_eq!(schema["ok"], true);
    assert_eq!(schema["serviceCount"], 1);
    assert_eq!(schema["services"][0]["service"], "carState");
    assert_eq!(schema["services"][0]["observed"], true);
    assert!(!schema["services"][0]["fields"].as_array().unwrap().is_empty());

    let (status, _, _) = send(
        Arc::clone(&replay),
        Method::GET,
        &format!("/api/dashcam/replay/{segment}/schema?service=noSuchService"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // 5. POST /api/dashcam/replay/{segment}/query (numeric spike + downsample + cache hit)
    let (status, _, body) = send(
        Arc::clone(&replay),
        Method::POST,
        &format!("/api/dashcam/replay/{segment}/query"),
        Some(json!({
            "service": "carState",
            "fieldPath": "carState.vEgo",
            "maxPoints": 50
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let query_res: JsonValue = serde_json::from_slice(&body).unwrap();
    assert_eq!(query_res["ok"], true);
    assert_eq!(query_res["cacheHit"], false);
    assert_eq!(query_res["stats"]["numeric"]["count"], 201);
    assert_eq!(query_res["stats"]["numeric"]["max"], 80.0);
    assert_eq!(query_res["stats"]["numeric"]["invalidCount"], 1);
    assert_eq!(query_res["downsample"], "minmax-envelope");
    let series = query_res["series"].as_array().unwrap();
    assert!(series.len() <= 50);
    assert!(series.iter().any(|p| p["value"] == 80.0));

    // Second identical query hits the disk cache.
    let (status, _, body) = send(
        Arc::clone(&replay),
        Method::POST,
        &format!("/api/dashcam/replay/{segment}/query"),
        Some(json!({
            "service": "carState",
            "fieldPath": "carState.vEgo",
            "maxPoints": 50
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let cached_res: JsonValue = serde_json::from_slice(&body).unwrap();
    assert_eq!(cached_res["cacheHit"], true);

    // Nested list query (modelV2.leadsV3[].prob)
    let (status, _, body) = send(
        Arc::clone(&replay),
        Method::POST,
        &format!("/api/dashcam/replay/{segment}/query"),
        Some(json!({
            "service": "modelV2",
            "fieldPath": "modelV2.leadsV3[].prob"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let list_res: JsonValue = serde_json::from_slice(&body).unwrap();
    assert_eq!(list_res["kind"], "number-list");
    assert_eq!(list_res["stats"]["numeric"]["count"], 3);
    assert_eq!(list_res["stats"]["listLength"]["min"], 1);
    assert_eq!(list_res["stats"]["listLength"]["max"], 2);

    // State transition query (carState.cruiseState.enabled)
    let (status, _, body) = send(
        Arc::clone(&replay),
        Method::POST,
        &format!("/api/dashcam/replay/{segment}/query"),
        Some(json!({
            "service": "carState",
            "fieldPath": "carState.cruiseState.enabled"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let state_res: JsonValue = serde_json::from_slice(&body).unwrap();
    let vals: Vec<bool> = state_res["series"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["value"].as_bool().unwrap())
        .collect();
    assert_eq!(vals, vec![false, true]);
    assert_eq!(state_res["stats"]["distinctValueCount"], 2);

    // 6. POST /api/dashcam/replay/{segment}/snapshot (redacted vs includeSensitive)
    let (status, _, body) = send(
        Arc::clone(&replay),
        Method::POST,
        &format!("/api/dashcam/replay/{segment}/snapshot"),
        Some(json!({
            "service": "gpsLocation",
            "timeMs": 1700
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let snap: JsonValue = serde_json::from_slice(&body).unwrap();
    assert_eq!(snap["ok"], true);
    assert_eq!(snap["found"], true);
    assert_eq!(snap["timeMs"], 2000.0);
    assert_eq!(snap["valid"], false);
    assert_eq!(snap["snapshot"]["latitude"]["redacted"], true);
    assert_eq!(snap["snapshot"]["longitude"]["redacted"], true);
    assert_eq!(snap["snapshot"]["speed"]["redacted"], true);

    let (status, _, body) = send(
        Arc::clone(&replay),
        Method::POST,
        &format!("/api/dashcam/replay/{segment}/snapshot"),
        Some(json!({
            "service": "gpsLocation",
            "timeMs": 1700,
            "includeSensitive": true
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let unredacted: JsonValue = serde_json::from_slice(&body).unwrap();
    assert!((unredacted["snapshot"]["latitude"].as_f64().unwrap() - 37.2).abs() < 1e-6);
    assert!((unredacted["snapshot"]["speed"].as_f64().unwrap() - 2.0).abs() < 1e-6);

    // Non-sensitive service snapshot exposes values directly without includeSensitive.
    let (status, _, body) = send(
        Arc::clone(&replay),
        Method::POST,
        &format!("/api/dashcam/replay/{segment}/snapshot"),
        Some(json!({
            "service": "carState",
            "timeMs": 1000
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let car_snap: JsonValue = serde_json::from_slice(&body).unwrap();
    assert_eq!(car_snap["found"], true);
    assert_eq!(car_snap["snapshot"]["vEgo"], 80.0);

    // Error handling: bad method 405, bad segment 400, missing rlog 404.
    let (status, headers, _) = send(
        Arc::clone(&replay),
        Method::GET,
        &format!("/api/dashcam/replay/{segment}/query"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED);
    assert_eq!(headers[header::ALLOW], "POST");

    let (status, headers, _) = send(
        Arc::clone(&replay),
        Method::POST,
        &format!("/api/dashcam/replay/{segment}/stats"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED);
    assert_eq!(headers[header::ALLOW], "GET,HEAD");

    let (status, _, _) = send(
        Arc::clone(&replay),
        Method::GET,
        "/api/dashcam/replay/invalid_segment",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let (status, _, _) = send(
        Arc::clone(&replay),
        Method::GET,
        "/api/dashcam/replay/00000099--missing--0",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}
