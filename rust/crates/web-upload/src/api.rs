use crate::{
    api_url,
    compatibility::strip,
    http::{auth, Body, Client, Request},
    session_payload, Error, Fields, Response, SessionMode,
};
use std::{io::Cursor, time::Instant};

fn json_request(
    client: &Client,
    url: &str,
    token: &str,
    payload: &Fields,
) -> Result<Response, Error> {
    let mut headers = auth(token);
    headers.insert("Content-Type".into(), "application/json".into());
    client.request(
        Request {
            url,
            method: ureq::http::Method::POST,
            headers,
        },
        Body::Bytes(Cursor::new(payload.to_json()?.into_bytes())),
    )
}
pub fn post_json_total(url: &str, payload: &Fields) -> Result<Response, Error> {
    json_request(&Client::total().for_webhook(), url, "", payload)
}
pub fn post_bytes_socket(
    url: &str,
    content_type: &str,
    bytes: Vec<u8>,
    timeout_seconds: u64,
) -> Result<Response, Error> {
    Client::socket(timeout_seconds).for_webhook().request(
        Request {
            url,
            method: ureq::http::Method::POST,
            headers: [("Content-Type".into(), content_type.into())].into(),
        },
        Body::Bytes(Cursor::new(bytes)),
    )
}
pub fn create_session(base: &str, metadata: &Fields, mode: SessionMode) -> Result<String, Error> {
    create_session_with_purpose(
        base,
        metadata,
        match mode {
            SessionMode::Async => "dashcam",
            SessionMode::Sync => "tmux",
        },
        mode,
    )
}
pub fn create_session_with_purpose(
    base: &str,
    metadata: &Fields,
    purpose: &str,
    mode: SessionMode,
) -> Result<String, Error> {
    let client = match mode {
        SessionMode::Async => Client::total(),
        SessionMode::Sync => Client::socket(12),
    };
    let mut payload = session_payload(metadata, purpose)?;
    if let Some(tag) = crate::archive::tag_for(base) {
        payload.insert("archiveTag".into(), crate::Value::Text(tag));
    }
    let response = json_request(&client, &api_url(base, &["session"])?, "", &payload)?;
    let (_, body) = response.mapping_with_mode(matches!(mode, SessionMode::Sync))?;
    if !(200..300).contains(&response.status)
        || !matches!(body.get("ok"), Some(crate::Value::Bool(true)))
    {
        // A rejected response may contain a token, even in its error field.
        return Err(Error::Source(format!(
            "upload session HTTP {}: invalid session response",
            response.status
        )));
    }
    let Some(crate::Value::Text(token)) = body.get("token") else {
        return Err(Error::MissingToken);
    };
    let token = strip(token);
    if token.is_empty() {
        Err(Error::MissingToken)
    } else {
        Ok(token.into())
    }
}
fn receipt(response: &Response) -> Option<serde_json::Value> {
    let body: serde_json::Value = serde_json::from_str(&response.text().ok()?).ok()?;
    (body["ok"] == true).then_some(body)
}

pub fn health(base: &str, token: &str) -> serde_json::Value {
    let started = Instant::now();
    let result = (|| {
        let response = Client::total().request(
            Request {
                url: &api_url(base, &["health"])?,
                method: ureq::http::Method::GET,
                headers: auth(token),
            },
            Body::Empty,
        )?;
        Ok::<_, Error>(if response.status == 200 && receipt(&response).is_some() {
            serde_json::json!({"ok":true,"status":response.status})
        } else {
            serde_json::json!({"ok":false,"status":response.status,"error":"invalid upload health response"})
        })
    })();
    let mut value =
        result.unwrap_or_else(|error| serde_json::json!({"ok":false,"error":error.to_string()}));
    value["elapsed_ms"] = serde_json::json!(started.elapsed().as_millis());
    value
}
pub fn send_complete(base: &str, token: &str, payload: &Fields) -> serde_json::Value {
    if token.is_empty() {
        return serde_json::json!({"ok":false,"error":Error::MissingSession.to_string()});
    }
    let result = (|| {
        let response = json_request(
            &Client::total(),
            &api_url(base, &["complete"])?,
            token,
            payload,
        )?;
        let status = response.status;
        let Some(body) = receipt(&response).filter(|_| (200..300).contains(&status)) else {
            // Never send an untrusted error body back to a web client.
            return Ok::<_, Error>(serde_json::json!({
                "ok": false, "status": status, "error": "invalid upload completion"
            }));
        };
        let mut result = serde_json::json!({"ok": true, "status": status});
        if matches!(payload.get("share"), Some(crate::Value::Bool(true)))
            && body["shares"].is_object()
        {
            result["shares"] = body["shares"].clone();
            result["expiresAt"] = body["expiresAt"].clone();
        }
        Ok(result)
    })();
    result.unwrap_or_else(|error| serde_json::json!({"ok":false,"error":error.to_string()}))
}
