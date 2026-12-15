use super::{
    snapshot,
    upload::{self, Upload},
    Config,
};
use crate::{
    http::{Application, Body, RequestBody},
    http_response::{error_response, json_response, text},
    Error, Value,
};
use hyper::{header, Method, Request, Response, StatusCode};
use std::sync::Arc;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Route {
    Snapshot,
    Upload,
}

fn route(raw_path: &str) -> Option<Route> {
    let path = percent_encoding::percent_decode_str(raw_path)
        .decode_utf8()
        .ok()?;
    match path.as_ref() {
        "/api/vision_diag/server_snapshot" => Some(Route::Snapshot),
        "/api/vision_diag/upload" | "/api/vision_diag/upload_discord" => Some(Route::Upload),
        _ => None,
    }
}

pub fn matches(raw_path: &str) -> bool {
    route(raw_path).is_some()
}

fn json(status: StatusCode, value: Value, head: bool) -> Response<Body> {
    json_response(status, value, head, "")
        .unwrap_or_else(|error| error_response(error.to_string(), head))
}
fn reject(status: StatusCode, message: &str) -> Response<Body> {
    json(
        status,
        Value::object([("ok", Value::Bool(false)), ("error", Value::text(message))]),
        false,
    )
}
pub async fn handle(request: Request<RequestBody>, app: Arc<Application>) -> Response<Body> {
    let head = request.method() == Method::HEAD;
    let Some(route) = route(request.uri().path()) else {
        return text(StatusCode::NOT_FOUND, "404: Not Found", head);
    };
    let snapshot_route = route == Route::Snapshot;
    if !(if snapshot_route {
        request.method() == Method::GET || head
    } else {
        request.method() == Method::POST
    }) {
        let mut response = text(
            StatusCode::METHOD_NOT_ALLOWED,
            "405: Method Not Allowed",
            head,
        );
        response.headers_mut().insert(
            header::ALLOW,
            header::HeaderValue::from_static(if snapshot_route { "GET,HEAD" } else { "POST" }),
        );
        return response;
    }
    if !snapshot_route {
        if let Err(message) = crate::nas::check_origin(request.headers()) {
            return reject(StatusCode::FORBIDDEN, message);
        }
    }
    let config = match &app.vision_diag {
        Some(config) => Ok(config.clone()),
        None => Config::original(&app),
    };
    let config = match config {
        Ok(config) => config,
        Err(error) => return error_response(error.to_string(), head),
    };
    let history = app
        .stream_proxy
        .as_ref()
        .map(|service| service.history.clone())
        .unwrap_or_default();
    if snapshot_route {
        return match snapshot::collect(config, history).await {
            Ok(snapshot) => json(
                StatusCode::OK,
                Value::object([("ok", Value::Bool(true)), ("snapshot", snapshot)]),
                head,
            ),
            Err(error) => error_response(error.to_string(), head),
        };
    }
    let body = match crate::http_request::read_json_detailed(request).await {
        Ok(body) => body,
        Err(Error::Source(message)) if message == "Request Entity Too Large" => {
            return reject(StatusCode::PAYLOAD_TOO_LARGE, "diagnostic upload too large");
        }
        Err(error) => {
            return crate::http_response::parser_response(&error, false).unwrap_or_else(|| {
                reject(
                    StatusCode::BAD_REQUEST,
                    &format!("invalid diagnostic upload json: {error}"),
                )
            });
        }
    };
    let input = match Upload::parse(&body) {
        Ok(input) => input,
        Err(_) => return reject(StatusCode::BAD_REQUEST, "invalid diagnostic upload json"),
    };
    if input
        .bundle
        .trim_matches(crate::tools::text::whitespace)
        .is_empty()
    {
        return reject(StatusCode::BAD_REQUEST, "missing diagnostic bundle");
    }
    match upload::send(config, history, input).await {
        Ok(result) => json(
            if result.get("ok").truth() {
                StatusCode::OK
            } else {
                StatusCode::BAD_GATEWAY
            },
            Value::object([
                ("ok", Value::Bool(result.get("ok").truth())),
                ("nas", result),
            ]),
            false,
        ),
        Err(error) => error_response(error.to_string(), false),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diagnostic_paths_are_decoded_once_and_only_named_uploads_can_send() {
        for name in ["server_snapshot", "%73erver_snapshot", "server%5fsnapshot"] {
            let path = format!("/api/vision_diag/{name}");
            assert!(matches(&path));
            assert_eq!(route(&path), Some(Route::Snapshot));
        }
        for name in ["upload", "%75pload", "upload_discord", "upload%5Fdiscord"] {
            assert_eq!(
                route(&format!("/api/vision_diag/{name}")),
                Some(Route::Upload)
            );
        }
        for name in ["", "unknown", "%2575pload", "upload%2f", "%ff"] {
            assert!(!matches(&format!("/api/vision_diag/{name}")));
        }
    }
}
