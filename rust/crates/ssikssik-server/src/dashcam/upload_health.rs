use crate::{
    config::Config,
    nas::{self, Nas},
    Error, Value,
};
use openpilot_dashcam_upload::metadata;
use openpilot_params::Params;
use reqwest::Method;
use serde_json::{json, Value as Json};
use std::{
    collections::BTreeMap,
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};

pub struct UploadHealth {
    repository: PathBuf,
    params: Option<Params>,
}

fn source(error: impl std::fmt::Display) -> Error {
    Error::Source(error.to_string())
}

impl UploadHealth {
    pub fn original(config: &Config, params: Option<Params>) -> Arc<Self> {
        Arc::new(Self {
            repository: config.repository.clone(),
            params,
        })
    }

    fn metadata(&self) -> Result<Json, Error> {
        let mut logger = openpilot_logging::producer::Factory::for_runtime()
            .map_err(source)?
            .logger();
        let environment = ["CARROT_DEVICE_SERIAL", "DEVICE_SERIAL", "SERIAL"]
            .into_iter()
            .filter_map(|key| std::env::var(key).ok().map(|value| (key.to_owned(), value)))
            .collect::<BTreeMap<_, _>>();
        Ok(metadata::upload_metadata(
            self.params.as_ref(),
            &self.repository,
            &environment,
            &metadata::hardware_serial(),
            &mut logger,
        ))
    }

    pub(super) async fn test(self: Arc<Self>) -> Result<(u16, Value), Error> {
        let nas = Nas::new()?;
        probe(&nas, move || self.metadata()).await
    }
}

async fn probe(
    nas: &Nas,
    collect: impl FnOnce() -> Result<Json, Error> + Send + 'static,
) -> Result<(u16, Value), Error> {
    let started = Instant::now();
    let response = nas
        .request(Method::GET, "/api/v1/health")
        .timeout(Duration::from_secs(12))
        .send()
        .await;
    let mut result = json!({"target":"web","url":nas::BASE,"ok":false});
    if let Ok(response) = response {
        let status = response.status().as_u16();
        result["status"] = json!(status);
        result["ok"] = json!(
            status == 200
                && nas::receipt(response)
                    .await
                    .is_some_and(|body| body["ok"] == true)
        );
    }
    result["elapsed_ms"] = json!(started.elapsed().as_millis());
    let status = if result["ok"] == true {
        let metadata = tokio::task::spawn_blocking(collect)
            .await
            .map_err(source)??;
        let fields = metadata::fields(&metadata).map_err(source)?;
        let session = openpilot_web_upload::session_payload_for(&fields, "test", nas::BASE)
            .map_err(source)?
            .to_json()
            .map_err(source)?;
        let response = nas
            .request(Method::POST, "/api/v1/session")
            .timeout(Duration::from_secs(12))
            .header("Content-Type", "application/json")
            .body(session)
            .send()
            .await
            .map_err(|_| source("NAS connection failed"))?;
        let status = response.status();
        let body = nas::receipt(response).await.unwrap_or_default();
        if !status.is_success() || body["ok"] != true {
            return Err(source(format!("upload session HTTP {}", status.as_u16())));
        }
        if !body["token"]
            .as_str()
            .is_some_and(|token| !token.trim().is_empty())
        {
            return Err(source("upload server did not issue a session"));
        }
        result["session"] = json!("automatic");
        200
    } else {
        result["error"] = json!("NAS health check failed");
        502
    };
    Ok((status, Value::parse(&result.to_string()).map_err(source)?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::nas::tests::mock;

    #[tokio::test]
    async fn successful_probe_requires_a_fresh_test_session_and_hides_token() {
        let (nas, server) = mock(vec![
            (200, json!({"ok":true})),
            (200, json!({"ok":true,"token":"fixture-secret"})),
        ])
        .await;
        let (status, result) =
            probe(&nas, || Ok(json!({"serial":"fixture","archiveTag":"forged"})))
                .await
                .unwrap();
        assert_eq!(status, 200);
        assert!(result.get("target").text_eq("web") && result.get("url").text_eq(nas::BASE));
        assert_eq!(nas::BASE, openpilot_web_upload::DEFAULT_WEB_UPLOAD_URL);
        assert!(result.get("session").text_eq("automatic"));
        assert!(!result.encode().unwrap().contains("fixture-secret"));
        let requests = server.await.unwrap();
        assert_eq!(requests[0].uri(), "/api/v1/health");
        assert_eq!(requests[1].uri(), "/api/v1/session");
        assert!(requests
            .iter()
            .all(|r| !r.headers().contains_key("authorization")));
        let body: Json = serde_json::from_slice(requests[1].body()).unwrap();
        assert_eq!(body["purpose"], "test");
        assert_eq!(body["deviceId"], "fixture");
        assert_ne!(body.get("archiveTag"), Some(&json!("forged")));
    }

    #[tokio::test]
    async fn failed_health_never_collects_device_info_or_starts_a_session() {
        for (code, ok) in [
            (200, json!(false)),
            (200, json!(1)),
            (307, json!(true)),
            (500, json!(false)),
        ] {
            let (nas, server) = mock(vec![(code, json!({"ok":ok,"error":"fixture-secret"}))]).await;
            let (status, result) = probe(&nas, || panic!("metadata not needed")).await.unwrap();
            assert_eq!(status, 502);
            assert!(!result.encode().unwrap().contains("fixture-secret"));
            assert_eq!(server.await.unwrap().len(), 1);
        }
    }

    #[tokio::test]
    async fn session_failure_is_not_reported_as_healthy() {
        let (nas, server) = mock(vec![
            (200, json!({"ok":true})),
            (200, json!({"ok":true,"token":" "})),
        ])
        .await;
        assert!(probe(&nas, || Ok(json!({}))).await.is_err());
        assert_eq!(server.await.unwrap().len(), 2);
    }
}
