use super::{
    is_opt_in_service, ClientKind, Service, Spec, CAN_NAME, INTERVAL_MS, SERVICE_INTERVALS, VERSION,
};
use crate::{
    http::Body, http_response::text, web_sound_http::handshake, Error, Value,
};
use bytes::Bytes;
use http_body_util::Full;
use hyper::{header, Method, Request, Response, StatusCode};
use std::sync::Arc;
use tokio_tungstenite::tungstenite::handshake::derive_accept_key;

pub fn matches(path: &str) -> bool {
    matches!(path, "/ws/viz" | "/ws/viz_can")
}

pub fn viz_hello(navi: bool) -> Result<String, Error> {
    let services = Value::Object(
        SERVICE_INTERVALS
            .iter()
            .filter(|&&(name, _)| navi || !is_opt_in_service(name))
            .map(|&(name, interval)| {
                (
                    name.chars().map(u32::from).collect(),
                    Value::Float(interval),
                )
            })
            .collect(),
    );
    Value::object([
        ("type", Value::text("hello")),
        ("stream", Value::text("viz")),
        ("version", Value::integer(1)),
        ("services", services),
        ("can", Value::text(CAN_NAME)),
        ("canVersion", Value::integer(VERSION)),
        ("canIntervalMs", Value::integer(INTERVAL_MS)),
    ])
    .encode()
    .map_err(Error::from)
}

pub fn viz_can_hello() -> Result<String, Error> {
    Value::object([
        ("type", Value::text("hello")),
        ("stream", Value::text("viz_can")),
        ("version", Value::integer(VERSION)),
        ("intervalMs", Value::integer(INTERVAL_MS)),
    ])
    .encode()
    .map_err(Error::from)
}

fn parse_spec<T>(request: &Request<T>, path: &str) -> Result<Spec, Error> {
    if path == "/ws/viz" {
        let navi = url::form_urlencoded::parse(request.uri().query().unwrap_or("").as_bytes())
            .find(|(name, _)| name == "navi")
            .is_some_and(|(_, value)| value == "1");
        let kind = if navi {
            ClientKind::VizNavi
        } else {
            ClientKind::Viz
        };
        Ok(Spec {
            kind,
            hello: viz_hello(navi)?,
        })
    } else {
        Ok(Spec {
            kind: ClientKind::Can,
            hello: viz_can_hello()?,
        })
    }
}

pub async fn handle<T>(mut request: Request<T>, service: Option<Arc<Service>>) -> Response<Body> {
    let head = request.method() == Method::HEAD;
    let path = percent_encoding::percent_decode_str(request.uri().path())
        .decode_utf8_lossy()
        .into_owned();
    if !matches!(request.method(), &Method::GET | &Method::HEAD) {
        let mut response = text(
            StatusCode::METHOD_NOT_ALLOWED,
            "405: Method Not Allowed",
            head,
        );
        response
            .headers_mut()
            .insert(header::ALLOW, header::HeaderValue::from_static("GET,HEAD"));
        return response;
    }
    let Some(service) = service else {
        return text(StatusCode::SERVICE_UNAVAILABLE, "viz hub unavailable", head);
    };
    let spec = match parse_spec(&request, &path) {
        Ok(spec) => spec,
        Err(error) => return crate::http_response::error_response(error.to_string(), head),
    };
    if let Some(error) = handshake::handshake_error(request.headers()) {
        return text(StatusCode::BAD_REQUEST, &error, head);
    }
    let Some(key) = request.headers().get(header::SEC_WEBSOCKET_KEY) else {
        return text(StatusCode::BAD_REQUEST, "Handshake error: None", head);
    };
    let accept = match header::HeaderValue::try_from(derive_accept_key(key.as_bytes())) {
        Ok(accept) => accept,
        Err(error) => return crate::http_response::error_response(error.to_string(), head),
    };
    if let Err(error) = service.launch(hyper::upgrade::on(&mut request), spec).await {
        return text(StatusCode::SERVICE_UNAVAILABLE, &error.to_string(), head);
    }
    let mut response = Response::new(Full::new(Bytes::new()));
    *response.status_mut() = StatusCode::SWITCHING_PROTOCOLS;
    response.headers_mut().insert(
        header::UPGRADE,
        header::HeaderValue::from_static("websocket"),
    );
    response.headers_mut().insert(
        header::CONNECTION,
        header::HeaderValue::from_static("upgrade"),
    );
    response
        .headers_mut()
        .insert(header::SEC_WEBSOCKET_ACCEPT, accept);
    response
}
