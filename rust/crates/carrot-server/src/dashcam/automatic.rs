//! Personal archive preference. Enrollment is local and never writable over HTTP.
use crate::{
    http::{Body, RequestBody},
    http_response::response,
    nas::check_origin,
};
use bytes::Bytes;
use http_body_util::BodyExt;
use hyper::{header, Method, Request, Response, StatusCode};
use openpilot_web_upload::archive;
use serde::Deserialize;
use serde_json::json;
use std::io;
use tokio::task::spawn_blocking;

pub(crate) const ROUTE: &str = "/api/dashcam/upload/automatic";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Setting {
    enabled: bool,
}

async fn parse<B: hyper::body::Body<Data = Bytes> + Unpin>(
    request: Request<B>,
) -> Result<bool, StatusCode> {
    let headers = request.headers();
    if headers.get_all(header::CONTENT_TYPE).iter().count() != 1
        || headers.get_all(header::ORIGIN).iter().count() > 1
        || check_origin(headers).is_err()
    {
        return Err(StatusCode::FORBIDDEN);
    }
    let mut body = request.into_body();
    let mut raw = Vec::new();
    while let Some(frame) = body.frame().await {
        let frame = frame.map_err(|_| StatusCode::BAD_REQUEST)?;
        if let Ok(bytes) = frame.into_data() {
            if raw.len().saturating_add(bytes.len()) > 1024 {
                return Err(StatusCode::PAYLOAD_TOO_LARGE);
            }
            raw.extend_from_slice(&bytes);
        }
    }
    // Serde also accepts positional arrays when deserializing a struct.
    if !raw.trim_ascii_start().starts_with(b"{") {
        return Err(StatusCode::BAD_REQUEST);
    }
    serde_json::from_slice::<Setting>(&raw)
        .map(|setting| setting.enabled)
        .map_err(|_| StatusCode::BAD_REQUEST)
}

async fn handle_with<B: hyper::body::Body<Data = Bytes> + Unpin>(
    request: Request<B>,
    read: impl FnOnce() -> Option<bool> + Send + 'static,
    write: impl FnOnce(bool) -> io::Result<bool> + Send + 'static,
) -> Response<Body> {
    let head = request.method() == Method::HEAD;
    // A browser cannot select a device by supplying metadata or a query string.
    let result = match spawn_blocking(read).await {
        Ok(None) => Err(StatusCode::NOT_FOUND),
        Err(_) => Err(StatusCode::INTERNAL_SERVER_ERROR),
        Ok(Some(current)) if head || request.method() == Method::GET => Ok(current),
        Ok(Some(_)) if request.method() != Method::POST => Err(StatusCode::METHOD_NOT_ALLOWED),
        Ok(Some(_)) => match parse(request).await {
            Err(status) => Err(status),
            // The setter rechecks enrollment after reading the request body.
            Ok(enabled) => match spawn_blocking(move || write(enabled)).await {
                Ok(Ok(saved)) => Ok(saved),
                Ok(Err(e)) if e.kind() == io::ErrorKind::NotFound => Err(StatusCode::NOT_FOUND),
                _ => Err(StatusCode::INTERNAL_SERVER_ERROR),
            },
        },
    };
    let (status, payload) = match result {
        Ok(enabled) => (StatusCode::OK, json!({"ok":true,"enabled":enabled})),
        Err(status) => (status, json!({"ok":false})),
    };
    let mut reply = response(
        status,
        payload.to_string().into_bytes(),
        "application/json; charset=utf-8",
        head,
    );
    reply.headers_mut().insert(
        header::CACHE_CONTROL,
        header::HeaderValue::from_static("no-store"),
    );
    if status == StatusCode::METHOD_NOT_ALLOWED {
        reply.headers_mut().insert(
            header::ALLOW,
            header::HeaderValue::from_static("GET,HEAD,POST"),
        );
    }
    reply
}

pub(crate) async fn handle(request: Request<RequestBody>) -> Response<Body> {
    handle_with(request, archive::automatic, archive::set_automatic).await
}

#[cfg(test)]
mod tests;
