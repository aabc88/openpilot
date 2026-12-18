use super::*;
use http_body_util::Full;
use serde_json::Value;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};

fn post(body: impl Into<Bytes>) -> Request<Full<Bytes>> {
    Request::post(ROUTE)
        .header(header::HOST, "device:7000")
        .header(header::ORIGIN, "http://device:7000")
        .header(header::CONTENT_TYPE, "application/json; charset=utf-8")
        .body(Full::new(body.into()))
        .unwrap()
}

async fn check(response: Response<Body>, expected: StatusCode, payload: Value) {
    assert_eq!(response.status(), expected);
    assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
    let data = response.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(serde_json::from_slice::<Value>(&data).unwrap(), payload);
}

#[tokio::test]
async fn registration_is_required_even_with_claimed_identity() {
    let get = Request::get(format!("{ROUTE}?deviceId=fixture&enabled=true"))
        .body(Full::new(Bytes::new()))
        .unwrap();
    for request in [get, post(r#"{"enabled":true}"#), post("{}")] {
        let response = handle_with(request, || None, |_| panic!("unexpected write")).await;
        check(response, StatusCode::NOT_FOUND, json!({"ok":false})).await;
    }
}

#[tokio::test]
async fn switch_reports_only_saved_state() {
    let state = Arc::new(AtomicBool::new(true));
    for enabled in [false, true] {
        let shared = Arc::clone(&state);
        let response = handle_with(
            post(json!({"enabled":enabled}).to_string()),
            || Some(true),
            move |value| {
                shared.store(value, Ordering::SeqCst);
                Ok(value)
            },
        )
        .await;
        let expected = json!({"ok":true,"enabled":enabled});
        check(response, StatusCode::OK, expected.clone()).await;
        let shared = Arc::clone(&state);
        let request = Request::get(ROUTE).body(Full::new(Bytes::new())).unwrap();
        let response = handle_with(
            request,
            move || Some(shared.load(Ordering::SeqCst)),
            |_| panic!("unexpected write"),
        )
        .await;
        check(response, StatusCode::OK, expected).await;
    }
}

#[tokio::test]
async fn bad_method_foreign_origin_or_non_boolean_never_writes() {
    let mut refused = Vec::new();
    for (header, value) in [
        ("content-type", "text/plain"),
        ("origin", "http://other.invalid"),
        ("sec-fetch-site", "cross-site"),
        ("sec-fetch-site", "same-site"),
    ] {
        let mut request = post(r#"{"enabled":true}"#);
        request.headers_mut().insert(header, value.parse().unwrap());
        refused.push((request, StatusCode::FORBIDDEN));
    }
    let mut wrong = post(r#"{"enabled":true}"#);
    *wrong.method_mut() = Method::PUT;
    refused.push((wrong, StatusCode::METHOD_NOT_ALLOWED));
    for invalid in [
        "",
        "{}",
        "[true]",
        r#"{"enabled":1}"#,
        r#"{"enabled":"true"}"#,
        r#"{"enabled":null}"#,
        r#"{"enabled":true,"dongleId":"fixture"}"#,
        r#"{"enabled":false,"enabled":true}"#,
    ] {
        refused.push((post(invalid), StatusCode::BAD_REQUEST));
    }
    refused.push((post(" ".repeat(1025)), StatusCode::PAYLOAD_TOO_LARGE));
    for (request, code) in refused {
        let response = handle_with(request, || Some(true), |_| panic!("unexpected write")).await;
        check(response, code, json!({"ok":false})).await;
    }
}

#[tokio::test]
async fn enrollment_lost_during_write_and_storage_error_are_not_success() {
    for (kind, code) in [
        (io::ErrorKind::NotFound, StatusCode::NOT_FOUND),
        (io::ErrorKind::Other, StatusCode::INTERNAL_SERVER_ERROR),
    ] {
        let response = handle_with(
            post(r#"{"enabled":false}"#),
            || Some(true),
            move |_| Err(io::Error::new(kind, "private path")),
        )
        .await;
        check(response, code, json!({"ok":false})).await;
    }
}
