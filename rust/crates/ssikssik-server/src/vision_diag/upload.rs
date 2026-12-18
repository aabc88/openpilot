use super::{format, multipart, snapshot, text, Config};
use crate::{
    diagnostic_metadata::{self, Metadata},
    nas::{self, Nas},
    stream_proxy::History,
    Error, Value,
};
use openpilot_web_upload::{session_payload, Fields, Value as Field};
use reqwest::Method;
use std::time::Duration;

pub(super) struct Upload {
    pub bundle: String,
    filename: String,
    console: String,
}
impl Upload {
    pub fn parse(body: &Value) -> Result<Self, Error> {
        if !matches!(body, Value::Object(_)) {
            return Err(Error::Source("diagnostic upload must be an object".into()));
        }
        let bundle = body.get("bundle");
        Ok(Self {
            bundle: text::input(if bundle.truth() {
                bundle
            } else {
                body.get("text")
            })?,
            filename: text::input(body.get("filename"))?,
            console: text::input(body.get("console"))?,
        })
    }
}

async fn post(nas: &Nas, metadata: Metadata, report: &str) -> Result<u16, String> {
    let fields = [
        ("carName", metadata.car),
        ("dongleId", metadata.dongle),
        ("serial", metadata.serial),
        ("branch", metadata.branch),
        ("commit", metadata.commit),
        ("commitDate", metadata.date),
        ("tmux_why", "vision_diag".into()),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_owned(), Field::Text(v)))
    .collect::<Fields>();
    let mut payload = session_payload(&fields, "tmux").map_err(|e| e.to_string())?;
    if let Some(tag) = openpilot_web_upload::archive::tag_for(nas::BASE) {
        payload.insert("archiveTag".into(), Field::Text(tag));
    }
    let payload = payload.to_json().map_err(|e| e.to_string())?;
    let response = nas
        .request(Method::POST, "/api/v1/session")
        .timeout(Duration::from_secs(12))
        .header("Content-Type", "application/json")
        .body(payload)
        .send()
        .await
        .map_err(|_| "NAS connection failed")?;
    let code = response.status();
    let session = nas::receipt(response).await.unwrap_or_default();
    if !code.is_success() || session["ok"] != true {
        return Err(format!("upload session HTTP {}", code.as_u16()));
    }
    let token = session["token"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or("upload server did not issue a session")?;
    let (content_type, bytes) = multipart::encode(report);
    let response = nas
        .request(Method::POST, "/api/v1/tmux/upload")
        .timeout(Duration::from_secs(20))
        .bearer_auth(token)
        .header("Content-Type", content_type)
        .body(bytes)
        .send()
        .await
        .map_err(|_| "NAS connection failed")?;
    let code = response.status();
    if code.is_success() {
        Ok(code.as_u16())
    } else {
        Err(format!("NAS HTTP {}", code.as_u16()))
    }
}

async fn upload(
    nas: &Nas,
    metadata: Metadata,
    snapshot: Value,
    input: Upload,
) -> Result<Value, Error> {
    let report = format::limit(format!(
        "{}\n\n# Browser console\n{}\n\n# Server snapshot\n{}",
        input.bundle,
        input.console,
        format::pretty(&snapshot, 0)?
    ));
    Ok(match post(nas, metadata, &report).await {
        Ok(status) => Value::object([
            ("ok", Value::Bool(true)),
            ("status", Value::integer(status)),
            ("filename", Value::text(&format::filename(&input.filename))),
            ("bytes", Value::integer(report.len())),
        ]),
        Err(error) => Value::object([("ok", Value::Bool(false)), ("error", Value::text(&error))]),
    })
}
pub(super) async fn send(config: Config, history: History, input: Upload) -> Result<Value, Error> {
    let params = config.params()?;
    let snapshot = snapshot::collect(config.clone(), history).await?;
    let (runner, _running) = config.runner();
    let metadata = diagnostic_metadata::collect(&config.repository, params, &runner).await?;
    upload(&Nas::new()?, metadata, snapshot, input).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    fn metadata() -> Metadata {
        Metadata {
            car: "sample".into(),
            dongle: "unknown".into(),
            serial: "test".into(),
            branch: "test".into(),
            commit: "test".into(),
            date: "test".into(),
        }
    }

    #[tokio::test]
    async fn nas_only_with_console_in_one_file() {
        for path in ["/api/vision_diag/upload", "/api/vision_diag/upload_discord"] {
            assert!(super::super::http::matches(path));
        }
        let (nas, server) = nas::tests::mock(vec![
            (200, json!({"ok":true,"token":"mock"})),
            (201, json!({})),
        ])
        .await;
        let input = Upload::parse(&Value::object([
            ("text", Value::text("진단")),
            ("console", Value::text("log")),
            ("filename", Value::text("x/y.txt")),
        ]))
        .unwrap();
        let result = upload(
            &nas,
            metadata(),
            Value::object([("n", Value::integer(1))]),
            input,
        )
        .await
        .unwrap();
        assert_eq!(result.get("status"), &Value::integer(201));
        assert!(result.get("filename").text_eq("x_y.txt"));
        let requests = server.await.unwrap();
        assert_eq!(requests[0].uri().path(), "/api/v1/session");
        let fields: serde_json::Value = serde_json::from_slice(requests[0].body()).unwrap();
        assert_eq!(fields["deviceId"], "test");
        assert_eq!(fields["purpose"], "tmux");
        assert_eq!(fields["tmux_why"], "vision_diag");
        assert_eq!(requests[1].uri().path(), "/api/v1/tmux/upload");
        assert_eq!(requests[1].headers()["authorization"], "Bearer mock");
        let data = std::str::from_utf8(requests[1].body()).unwrap();
        assert_eq!(data.matches("Content-Disposition:").count(), 1);
        assert!(data.contains("name=\"files[0]\"; filename=\"tmux.log\""));
        let report = "진단\n\n# Browser console\nlog\n\n# Server snapshot\n{\n  \"n\": 1\n}";
        assert!(data.contains(report));
        assert_eq!(result.get("bytes"), &Value::integer(report.len()));
    }

    #[tokio::test]
    async fn reject_missing_session_or_redirect() {
        for replies in [
            vec![(200, json!({"ok":true}))],
            vec![(302, json!({"ok":true,"token":"mock"}))],
            vec![(200, json!({"ok":true,"token":"mock"})), (307, json!({}))],
        ] {
            let count = replies.len();
            let (nas, server) = nas::tests::mock(replies).await;
            assert!(post(&nas, metadata(), "test").await.is_err());
            assert_eq!(server.await.unwrap().len(), count);
        }
    }

    #[test]
    fn report_keeps_both_ends_and_caps_utf8() {
        let report = format::limit(format!("head{}tail", "가".repeat(format::FILE_LIMIT / 3)));
        assert!(report.starts_with("head") && report.ends_with("tail"));
        assert!(report.contains("NAS UPLOAD TRUNCATED"));
        assert!(report.len() <= format::FILE_LIMIT);
    }
}
