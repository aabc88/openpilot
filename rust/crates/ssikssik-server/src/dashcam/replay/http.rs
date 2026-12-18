//! HTTP router for the 6 `/api/dashcam/replay/{segment}/*` endpoints.
use super::{
    query::{query_field_file, query_snapshot_file, QueryError},
    schema::{field_definition, schema_response, service_definition},
    Replay,
};
use crate::{
    dashcam::{paths, Failure},
    http::{Body, RequestBody},
    http_response::{response, text},
    Error, Value,
};
use http_body_util::BodyExt;
use hyper::{
    header::{self, HeaderMap, HeaderValue},
    Method, Request, Response, StatusCode,
};
use serde_json::{json, Map, Value as JsonValue};
use std::{
    collections::HashSet,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
};

#[derive(Clone, Copy)]
enum Route<'a> {
    Manifest(&'a str),
    Timeline(&'a str),
    Stats(&'a str),
    Schema(&'a str),
    Query(&'a str),
    Snapshot(&'a str),
}

fn decoded_is(raw: &str, literal: &str) -> bool {
    percent_encoding::percent_decode_str(raw)
        .decode_utf8()
        .is_ok_and(|value| value == literal)
}

fn route(path: &str) -> Option<Route<'_>> {
    let mut parts = path.strip_prefix('/')?.split('/');
    if !decoded_is(parts.next()?, "api")
        || !decoded_is(parts.next()?, "dashcam")
        || !decoded_is(parts.next()?, "replay")
    {
        return None;
    }
    let segment = parts.next().filter(|value| !value.is_empty())?;
    let suffix = parts.next();
    if parts.next().is_some() {
        return None;
    }
    match suffix {
        None => Some(Route::Manifest(segment)),
        Some(sub) if decoded_is(sub, "timeline") => Some(Route::Timeline(segment)),
        Some(sub) if decoded_is(sub, "stats") => Some(Route::Stats(segment)),
        Some(sub) if decoded_is(sub, "schema") => Some(Route::Schema(segment)),
        Some(sub) if decoded_is(sub, "query") => Some(Route::Query(segment)),
        Some(sub) if decoded_is(sub, "snapshot") => Some(Route::Snapshot(segment)),
        Some(_) => None,
    }
}

pub fn matches(path: &str) -> bool {
    route(path).is_some()
}

fn decoded(raw: &str) -> String {
    percent_encoding::percent_decode_str(raw)
        .decode_utf8_lossy()
        .into_owned()
}

fn query_param(request: &Request<RequestBody>, name: &str) -> Option<String> {
    url::form_urlencoded::parse(request.uri().query().unwrap_or("").as_bytes())
        .find(|(key, _)| key == name)
        .map(|(_, value)| value.into_owned())
}

fn json_reply(status: StatusCode, value: &JsonValue, head: bool) -> Response<Body> {
    let bytes = serde_json::to_vec(value).unwrap_or_else(|_| b"{\"ok\":false}".to_vec());
    response(status, bytes, "application/json; charset=utf-8", head)
}

fn rejected(status: u16, message: &str, head: bool) -> Response<Body> {
    json_reply(
        StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
        &json!({ "ok": false, "error": message }),
        head,
    )
}

fn failure_reply(error: Failure, head: bool) -> Response<Body> {
    match error {
        Failure::Http { status, message } => rejected(status, &message, head),
        Failure::InvalidRecent => rejected(400, "invalid recent segment", head),
        Failure::Runtime(err) => rejected(500, &err.to_string(), head),
    }
}

fn method_not_allowed(allow: &'static str, head: bool) -> Response<Body> {
    let mut result = text(
        StatusCode::METHOD_NOT_ALLOWED,
        "405: Method Not Allowed",
        head,
    );
    result
        .headers_mut()
        .insert(header::ALLOW, HeaderValue::from_static(allow));
    result
}

struct CancelOnDrop(Arc<AtomicBool>);

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

async fn read_body_json(request: Request<RequestBody>) -> JsonValue {
    let mut body = request.into_body();
    let mut bytes = Vec::new();
    while let Some(frame) = body.frame().await {
        let Ok(frame) = frame else {
            return json!({});
        };
        if let Ok(data) = frame.into_data() {
            if bytes.len().saturating_add(data.len()) >= crate::config::BODY_LIMIT {
                return json!({});
            }
            bytes.extend_from_slice(&data);
        }
    }
    serde_json::from_slice::<JsonValue>(&bytes).unwrap_or_else(|_| json!({}))
}

fn optional_float(body: &JsonValue, name: &str) -> Result<Option<f64>, String> {
    let Some(value) = body.get(name) else {
        return Ok(None);
    };
    if value.is_null() {
        return Ok(None);
    }
    if let Some(s) = value.as_str() {
        if s.is_empty() {
            return Ok(None);
        }
        return s
            .trim()
            .parse::<f64>()
            .ok()
            .filter(|v| v.is_finite())
            .map(Some)
            .ok_or_else(|| format!("bad {name}"));
    }
    value
        .as_f64()
        .filter(|v| v.is_finite())
        .map(Some)
        .ok_or_else(|| format!("bad {name}"))
}

fn body_string(body: &JsonValue, name: &str) -> String {
    match body.get(name) {
        Some(JsonValue::String(s)) => s.trim().to_owned(),
        Some(JsonValue::Number(n)) => n.to_string(),
        Some(JsonValue::Bool(b)) => b.to_string(),
        _ => String::new(),
    }
}

fn parse_base_mono_ns(manifest: &Map<String, JsonValue>) -> u64 {
    manifest
        .get("rawFirstMonoTimeNanos")
        .and_then(JsonValue::as_str)
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(0)
}

pub async fn handle(request: Request<RequestBody>, replay: Arc<Replay>) -> Response<Body> {
    let head = request.method() == Method::HEAD;
    let Some(route) = route(request.uri().path()) else {
        return text(StatusCode::NOT_FOUND, "404: Not Found", head);
    };
    let is_post_route = matches!(route, Route::Query(_) | Route::Snapshot(_));
    if is_post_route {
        if request.method() != Method::POST {
            return method_not_allowed("POST", head);
        }
    } else if !matches!(request.method(), &Method::GET | &Method::HEAD) {
        return method_not_allowed("GET,HEAD", head);
    }

    match route {
        Route::Manifest(raw_seg) => {
            let segment = decoded(raw_seg);
            let result = tokio::task::spawn_blocking(move || replay.prepare_replay(&segment)).await;
            match result {
                Ok(Ok((mut manifest, _))) => {
                    manifest.remove("fingerprint");
                    json_reply(StatusCode::OK, &JsonValue::Object(manifest), head)
                }
                Ok(Err(error)) => failure_reply(error, head),
                Err(_) => rejected(500, "replay operation failed", head),
            }
        }
        Route::Timeline(raw_seg) => {
            let segment = decoded(raw_seg);
            let result = tokio::task::spawn_blocking(move || replay.prepare_replay(&segment)).await;
            let timeline_path = match result {
                Ok(Ok((_, path))) => path,
                Ok(Err(error)) => return failure_reply(error, head),
                Err(_) => return rejected(500, "replay operation failed", head),
            };
            let mut headers = HeaderMap::new();
            headers.insert(
                header::CONTENT_TYPE,
                HeaderValue::from_static("application/octet-stream"),
            );
            headers.insert(
                header::CACHE_CONTROL,
                HeaderValue::from_static("private, max-age=3600"),
            );
            crate::static_web::file_response_with_headers(&timeline_path, &request, headers)
                .await
                .unwrap_or_else(|error| rejected(500, &error.to_string(), head))
        }
        Route::Stats(raw_seg) => {
            let segment = decoded(raw_seg);
            let result = tokio::task::spawn_blocking(move || {
                let (manifest, _) = replay.prepare_replay(&segment)?;
                let fingerprint = manifest
                    .get("fingerprint")
                    .and_then(JsonValue::as_str)
                    .unwrap_or("");
                let canonical_seg = manifest
                    .get("segment")
                    .and_then(JsonValue::as_str)
                    .unwrap_or(&segment);
                let mut stats = replay
                    .indexed_segment_stats(canonical_seg, fingerprint)
                    .unwrap_or_else(|| {
                        let mut out = Map::new();
                        for key in [
                            "segment",
                            "source",
                            "recordedSchema",
                            "rawDurationMs",
                            "rawEventCount",
                            "rawValidEventCount",
                            "rawInvalidEventCount",
                            "rawParseStatus",
                            "rawParseError",
                            "syncMode",
                            "rawServiceStats",
                        ] {
                            out.insert(
                                key.into(),
                                manifest.get(key).cloned().unwrap_or(JsonValue::Null),
                            );
                        }
                        out
                    });
                stats.insert("ok".into(), json!(true));
                Ok::<_, Failure>(JsonValue::Object(stats))
            })
            .await;
            match result {
                Ok(Ok(value)) => json_reply(StatusCode::OK, &value, head),
                Ok(Err(error)) => failure_reply(error, head),
                Err(_) => rejected(500, "replay stats failed", head),
            }
        }
        Route::Schema(raw_seg) => {
            let segment = decoded(raw_seg);
            let service_filter = query_param(&request, "service")
                .unwrap_or_default()
                .trim()
                .to_owned();
            let include_fields = !service_filter.is_empty()
                || query_param(&request, "all").as_deref() == Some("1");
            let result = tokio::task::spawn_blocking(move || {
                let (manifest, _) = replay.prepare_replay(&segment)?;
                let observed: HashSet<String> = manifest
                    .get("rawServiceStats")
                    .and_then(JsonValue::as_object)
                    .map(|m| m.keys().cloned().collect())
                    .unwrap_or_default();
                let recorded = manifest
                    .get("recordedSchema")
                    .and_then(JsonValue::as_object)
                    .cloned()
                    .unwrap_or_default();
                let mut payload = schema_response(&recorded, &observed, &service_filter, include_fields);
                let empty_services = payload
                    .get("services")
                    .and_then(JsonValue::as_array)
                    .is_some_and(Vec::is_empty);
                if !service_filter.is_empty() && empty_services {
                    return Err(Failure::http(404, "service schema not found"));
                }
                if let Some(obj) = payload.as_object_mut() {
                    obj.insert("ok".into(), json!(true));
                }
                Ok(payload)
            })
            .await;
            match result {
                Ok(Ok(value)) => json_reply(StatusCode::OK, &value, head),
                Ok(Err(error)) => failure_reply(error, head),
                Err(_) => rejected(500, "replay schema failed", head),
            }
        }
        Route::Query(raw_seg) => {
            let segment = match paths::safe_segment(&Value::text(&decoded(raw_seg)))
                .and_then(|v| v.string().map_err(Error::from).map_err(Failure::from))
            {
                Ok(seg) => seg,
                Err(error) => return failure_reply(error, head),
            };
            let body = read_body_json(request).await;
            let service = body_string(&body, "service");
            let field_path = body_string(&body, "fieldPath");
            if service.is_empty() || field_path.is_empty() {
                return rejected(400, "missing service or fieldPath", head);
            }
            let Some(field_meta) = field_definition(&service, &field_path) else {
                return rejected(404, "field schema not found", head);
            };
            let max_points = body
                .get("maxPoints")
                .and_then(|v| {
                    v.as_i64()
                        .or_else(|| v.as_str().and_then(|s| s.trim().parse::<i64>().ok()))
                })
                .filter(|&v| v != 0)
                .unwrap_or(1500)
                .clamp(50, 3000) as usize;
            let start_ms = match optional_float(&body, "startMs") {
                Ok(v) => v,
                Err(msg) => return rejected(400, &msg, head),
            };
            let end_ms = match optional_float(&body, "endMs") {
                Ok(v) => v,
                Err(msg) => return rejected(400, &msg, head),
            };
            if let (Some(s), Some(e)) = (start_ms, end_ms) {
                if e < s {
                    return rejected(400, "endMs precedes startMs", head);
                }
            }
            let include_sensitive = body
                .get("includeSensitive")
                .and_then(JsonValue::as_bool)
                == Some(true);

            let cancel = Arc::new(AtomicBool::new(false));
            let _cancel_guard = CancelOnDrop(Arc::clone(&cancel));
            let result = tokio::task::spawn_blocking(move || {
                let (manifest, _) = replay.prepare_replay(&segment)?;
                let (rlog_path, _) = replay.rlog_source(&segment)?;
                let base_mono_ns = parse_base_mono_ns(&manifest);
                let fingerprint = manifest
                    .get("fingerprint")
                    .and_then(JsonValue::as_str)
                    .unwrap_or("");
                match query_field_file(
                    &replay.query_slot,
                    &replay.paths.cache,
                    &rlog_path,
                    &segment,
                    fingerprint,
                    &service,
                    &field_path,
                    base_mono_ns,
                    &field_meta,
                    max_points,
                    start_ms,
                    end_ms,
                    include_sensitive,
                    &cancel,
                ) {
                    Ok(mut map) => {
                        map.insert("ok".into(), json!(true));
                        Ok(JsonValue::Object(map))
                    }
                    Err(QueryError::Cancelled) => {
                        Err(Failure::http(408, "field query cancelled"))
                    }
                    Err(QueryError::BadRequest(msg)) => Err(Failure::http(400, &msg)),
                    Err(QueryError::Io(msg)) => Err(Error::Source(msg).into()),
                }
            })
            .await;
            match result {
                Ok(Ok(value)) => json_reply(StatusCode::OK, &value, head),
                Ok(Err(error)) => failure_reply(error, head),
                Err(_) => rejected(500, "replay query failed", head),
            }
        }
        Route::Snapshot(raw_seg) => {
            let segment = match paths::safe_segment(&Value::text(&decoded(raw_seg)))
                .and_then(|v| v.string().map_err(Error::from).map_err(Failure::from))
            {
                Ok(seg) => seg,
                Err(error) => return failure_reply(error, head),
            };
            let body = read_body_json(request).await;
            let service = body_string(&body, "service");
            if service.is_empty() {
                return rejected(400, "missing service", head);
            }
            let Some(definition) = service_definition(&service) else {
                return rejected(404, "service schema not found", head);
            };
            let target_ms = match optional_float(&body, "timeMs") {
                Ok(Some(v)) => v.max(0.0),
                Ok(None) => 0.0,
                Err(msg) => return rejected(400, &msg, head),
            };
            let include_sensitive = body
                .get("includeSensitive")
                .and_then(JsonValue::as_bool)
                == Some(true);

            let cancel = Arc::new(AtomicBool::new(false));
            let _cancel_guard = CancelOnDrop(Arc::clone(&cancel));
            let result = tokio::task::spawn_blocking(move || {
                let (manifest, _) = replay.prepare_replay(&segment)?;
                let duration_cap = manifest
                    .get("rawDurationMs")
                    .and_then(JsonValue::as_f64)
                    .filter(|&v| v > 0.0)
                    .or_else(|| {
                        manifest
                            .get("durationMs")
                            .and_then(JsonValue::as_f64)
                            .filter(|&v| v > 0.0)
                    })
                    .unwrap_or(target_ms);
                let clamped_target = target_ms.min(duration_cap);
                let (rlog_path, _) = replay.rlog_source(&segment)?;
                let base_mono_ns = parse_base_mono_ns(&manifest);
                match query_snapshot_file(
                    &replay.query_slot,
                    &rlog_path,
                    &service,
                    clamped_target,
                    base_mono_ns,
                    &definition.fields,
                    include_sensitive,
                    &cancel,
                ) {
                    Ok(mut map) => {
                        map.insert("ok".into(), json!(true));
                        Ok(JsonValue::Object(map))
                    }
                    Err(QueryError::Cancelled) => {
                        Err(Failure::http(408, "snapshot query cancelled"))
                    }
                    Err(QueryError::BadRequest(msg)) => Err(Failure::http(400, &msg)),
                    Err(QueryError::Io(msg)) => Err(Error::Source(msg).into()),
                }
            })
            .await;
            match result {
                Ok(Ok(value)) => json_reply(StatusCode::OK, &value, head),
                Ok(Err(error)) => failure_reply(error, head),
                Err(_) => rejected(500, "replay snapshot failed", head),
            }
        }
    }
}
