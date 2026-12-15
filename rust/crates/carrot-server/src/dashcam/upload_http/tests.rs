//! Real HTTP handlers over in-memory connections. A temporary worker records
//! only the local fixture request; it never opens a socket or uploads a file.
use super::*;
use crate::dashcam::{sync_upload_handle, SyncUploads};
use hyper::{server::conn::http1, service::service_fn};
use hyper_util::rt::TokioIo;
use openpilot_dashcam_upload::worker::Settings;
use serde_json::{json, Value as Json};
use std::{convert::Infallible, fs, os::unix::fs::PermissionsExt, time::Duration};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const JSON: &str = "Content-Type: application/json; charset=utf-8\r\nOrigin: http://test\r\n";

struct Fixture {
    dir: tempfile::TempDir,
    jobs: Arc<Uploads>,
    sync: Arc<SyncUploads>,
}

impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::create_dir(root.join("fixture--0")).unwrap();
        fs::write(root.join("fixture--0/rlog"), b"sample").unwrap();
        let worker = root.join("fixture-worker");
        fs::write(
            &worker,
            r#"#!/bin/sh
IFS= read -r request || exit 1
printf '%s\n' "$request" > "$0.request"
IFS= read -r reply < "$0.reply" || exit 1
printf '%s\n' "$reply"
"#,
        )
        .unwrap();
        fs::set_permissions(&worker, fs::Permissions::from_mode(0o700)).unwrap();
        let settings = Settings {
            root: root.into(),
            base_url: "https://test.invalid".into(),
            token: String::new(),
            webhook: String::new(),
            concurrency: 1,
            private_upload: None,
            // An old setting must never opt a new request into sharing.
            metadata: json!({"deviceId":"fixture","_dashcamShare":true}),
        };
        let jobs = Uploads::for_test(root.into(), worker.clone(), Some(settings.clone()));
        let sync = SyncUploads::for_test(root.into(), worker, Some(settings));
        let f = Self { dir, jobs, sync };
        f.reply(json!({"ok":true}));
        f
    }

    fn reply(&self, result: Json) {
        let packet = json!({"clock":{"wall":1.0,"monotonic":1.0},"event":"finish",
            "patch":{"ok":result["ok"],"result":result}});
        fs::write(
            self.dir.path().join("fixture-worker.reply"),
            format!("{packet}\n"),
        )
        .unwrap();
    }

    async fn finished(&self, id: &str) -> Json {
        let job = format!("/job?id={id}");
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let (code, view, no_store) = self.send(&job, "", Json::Null).await;
                assert_eq!(code, 200);
                assert!(no_store);
                assert!(!view.to_string().contains("_dashcamShare"));
                if view["done"] == true {
                    return view;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap()
    }

    async fn send(&self, suffix: &str, headers: &str, body: Json) -> (u16, Json, bool) {
        let (mut client, server) = tokio::io::duplex(32768);
        let handler = service_fn(|req| async {
            let req = crate::http::decode_request(req);
            let response = if suffix.is_empty() {
                sync_upload_handle(req, self.sync.clone()).await
            } else {
                handle(req, self.jobs.clone()).await
            };
            Ok::<_, Infallible>(response)
        });
        let connection = http1::Builder::new().serve_connection(TokioIo::new(server), handler);
        let exchange = async {
            let method = if suffix.starts_with("/job?") {
                "GET"
            } else {
                "POST"
            };
            let body = if method == "GET" {
                String::new()
            } else {
                body.to_string()
            };
            let request = format!("{method} /api/dashcam/upload{suffix} HTTP/1.1\r\nHost: test\r\nConnection: close\r\n{headers}Content-Length: {}\r\n\r\n{body}",body.len());
            client.write_all(request.as_bytes()).await.unwrap();
            let mut response = String::new();
            client.read_to_string(&mut response).await.unwrap();
            response
        };
        let (result, response) = tokio::join!(connection, exchange);
        result.unwrap();
        let (head, text) = response.split_once("\r\n\r\n").unwrap();
        (
            head[9..12].parse().unwrap(),
            serde_json::from_str(text).unwrap(),
            head.to_ascii_lowercase()
                .contains("cache-control: no-store"),
        )
    }
}

#[tokio::test]
async fn public_requests_require_local_json_before_any_worker_starts() {
    let f = Fixture::new();
    for suffix in ["", "/start"] {
        for (headers, error) in [
            ("Content-Type: text/plain\r\n", "json only"),
            (
                "Content-Type: application/json\r\nOrigin: https://other.invalid\r\n",
                "origin mismatch",
            ),
            (
                "Content-Type: application/json\r\nSec-Fetch-Site: cross-site\r\n",
                "cross-site request",
            ),
        ] {
            let (code, response, _) = f
                .send(
                    suffix,
                    headers,
                    json!({"segment":"fixture--0","share":true}),
                )
                .await;
            assert_eq!(code, 403);
            assert_eq!(response, json!({"ok":false,"error":error}));
        }
        for share in [json!("true"), json!(1), Json::Null] {
            let (code, response, _) = f
                .send(suffix, JSON, json!({"segment":"fixture--0","share":share}))
                .await;
            assert_eq!(code, 400);
            assert_eq!(response["error"], "invalid upload note or sharing option");
        }
    }
    assert!(!f.dir.path().join("fixture-worker.request").exists());
    assert!(f.sync.is_idle());
    f.sync.shutdown().await.unwrap();
}

#[tokio::test]
async fn only_explicit_consent_reaches_each_worker_without_changing_file_scope() {
    let f = Fixture::new();
    let path = f.dir.path().join("fixture-worker.request");
    for suffix in ["", "/start"] {
        for consent in [Some(true), Some(false), None] {
            let mut body = json!({"segment":"fixture--0", "target":"web",
                "_dashcamShare":true,"metadata":{"_dashcamShare":true},
                "token":"not-approved","url":"https://other.invalid"});
            if let Some(flag) = consent {
                body["share"] = json!(flag);
                body["includeAllFiles"] = json!(!flag);
                body["note"] = json!(" test ");
            }
            let (code, response, no_store) = f.send(suffix, JSON, body).await;
            assert_eq!(code, 200, "{response}");
            assert_eq!(response["ok"], true);
            if suffix.is_empty() {
                assert!(no_store);
            } else {
                let id = response["job_id"].as_str().unwrap();
                assert_eq!(f.finished(id).await["result"]["ok"], true);
            }
            let request: Json = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
            fs::remove_file(&path).unwrap();
            assert_eq!(request["segments"], json!(["fixture--0"]));
            assert_eq!(request["include_all_files"], consent == Some(false));
            let settings = &request["settings"];
            assert_eq!(settings["base_url"], "https://test.invalid");
            assert_eq!(settings["token"], "");
            let metadata = &settings["metadata"];
            if consent == Some(true) {
                assert_eq!(metadata["_dashcamShare"], true);
            } else {
                assert!(metadata.get("_dashcamShare").is_none());
            }
            if consent.is_some() {
                assert_eq!(metadata["_dashcamNote"], "test");
            }
        }
    }
    f.sync.shutdown().await.unwrap();
}

#[tokio::test]
async fn failed_receipt_and_expired_job_links_are_not_advertised() {
    let f = Fixture::new();
    let request = json!({"segment":"fixture--0","share":true});
    let failure = json!({"ok":false,"status":200,"error":"invalid upload completion"});
    f.reply(json!({"ok":true,"share":true,"webComplete":failure}));
    let (code, result, no_store) = f.send("", JSON, request.clone()).await;
    assert_eq!(code, 200);
    assert!(no_store);
    assert_eq!(result["webComplete"], failure);
    assert!(result.get("shareExpiresAt").is_none());

    let url = format!("{}/s/{}", crate::nas::BASE, "a".repeat(43));
    f.reply(json!({"ok":true, "share":true, "shareText":url,
        "shareExpiresAt":"2000-01-01 00:00:00 KST",
        "results":[{"segment":"fixture--0","ok":true,"shareUrl":url}]}));
    let (code, started, _) = f.send("/start", JSON, request).await;
    assert_eq!(code, 200);
    let id = started["job_id"].as_str().unwrap();
    let view = f.finished(id).await;
    let (code, done, no_store) = f.send("/cancel", JSON, json!({"id":id})).await;
    assert_eq!(code, 200);
    assert!(no_store);
    assert_eq!(done["already_done"], true);
    for response in [view, done] {
        let result = &response["result"];
        assert_eq!(result["results"][0]["ok"], true);
        assert!(result.get("shareExpiresAt").is_none());
        assert!(result["results"][0].get("shareUrl").is_none());
        assert!(!response.to_string().contains(&url));
    }
    f.sync.shutdown().await.unwrap();
}
