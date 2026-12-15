mod support;

use serde_json::{json, Value};
use support::{receipt, run, Step::*, EXPIRY, KEY};

fn upload(share: Option<Value>, response: Value) -> Value {
    let snapshot = run(share, vec![Session(200), Put(200), Complete(200, response)]);
    assert_eq!(snapshot["status"], "done");
    let result = &snapshot["result"];
    assert!(result["webComplete"].get("shares").is_none());
    assert!(result["webComplete"].get("expiresAt").is_none());
    result.clone()
}

fn no_link(result: &Value) {
    assert!(result.get("shareExpiresAt").is_none());
    assert!(result["results"][0].get("shareUrl").is_none());
    assert!(!result.to_string().contains(KEY));
}

#[test]
fn only_explicit_consent_creates_a_link_for_the_successful_segment() {
    for option in [
        None,
        Some(json!(false)),
        Some(json!("true")),
        Some(json!(1)),
    ] {
        let result = upload(option, receipt());
        assert_eq!(result["share"], false);
        no_link(&result);
    }
    let result = upload(Some(json!(true)), receipt());
    assert_eq!(result["shareExpiresAt"], "2100-01-01 09:00:00 KST");
    let url = format!("https://logs.ssikssik.synology.me/s/{KEY}");
    assert_eq!(result["results"][0]["shareUrl"], url);
    assert!(result["shareText"].as_str().unwrap().contains(&url));
}

#[test]
fn successful_file_is_distinct_from_a_failed_2xx_completion() {
    let mut rejected = receipt();
    rejected["ok"] = json!(false);
    for response in [rejected, json!({"ok":1}), json!({}), json!(null)] {
        let result = upload(Some(json!(true)), response);
        assert_eq!(result["uploaded"], 1);
        assert_eq!(
            result["webComplete"],
            json!({"ok":false,"status":200,"error":"invalid upload completion"})
        );
        no_link(&result);
    }
}

#[test]
fn expired_missing_or_invalid_receipts_never_link_to_a_storage_path() {
    for response in [
        json!({"ok":true}),
        json!({"ok":true,"shares":{"fixture--0":KEY}}),
        json!({"ok":true,"shares":{"fixture--0":KEY},"expiresAt":1_000_000_000}),
        json!({"ok":true,"shares":{"fixture--0":KEY},"expiresAt":EXPIRY.to_string()}),
        json!({"ok":true,"shares":{"fixture--0":"bad-key"},"expiresAt":EXPIRY}),
        json!({"ok":true,"shares":{"fixture--0":".".repeat(43)},"expiresAt":EXPIRY}),
    ] {
        let result = upload(Some(json!(true)), response);
        no_link(&result);
        let text = result["shareText"].as_str().unwrap();
        assert!(text.contains("공유 링크 미발급") && !text.contains(" · Open]"));
    }
}

#[test]
fn no_redirect_at_session_file_or_completion() {
    let session = run(Some(json!(true)), vec![Session(307)]);
    assert_eq!(session["status"], "failed");
    let file = run(
        Some(json!(true)),
        vec![Session(200), Put(307), Put(307), Complete(200, receipt())],
    );
    assert_eq!(file["status"], "failed");
    no_link(&file["result"]);
    let completion = run(
        Some(json!(true)),
        vec![Session(200), Put(200), Complete(307, receipt())],
    );
    assert_eq!(completion["result"]["webComplete"]["ok"], false);
    no_link(&completion["result"]);
}

#[test]
fn retries_send_the_entire_file_once_more_without_double_counting_bytes() {
    let job = run(
        None,
        vec![Session(200), Put(503), Put(200), Complete(200, receipt())],
    );
    assert_eq!(job["result"]["uploaded"], 1);
    assert_eq!(job["bytes_current"], job["bytes_total"]);
    no_link(&job["result"]);
}

#[test]
fn canceled_file_is_neither_retried_nor_completed() {
    let job = run(Some(json!(true)), vec![Session(200), Cancel]);
    assert_eq!(job["status"], "canceled");
    assert_eq!(job["result"]["canceled"], true);
    assert!(job["result"].get("webComplete").is_none());
    no_link(&job["result"]);
}

#[test]
fn errors_never_echo_the_receiver_body_or_session_token() {
    let session = run(None, vec![Session(403)]);
    assert_eq!(session["status"], "failed");
    assert!(session["error"].as_str().unwrap().contains("403"));
    let file = run(
        None,
        vec![Session(200), Put(403), Put(403), Complete(200, receipt())],
    );
    assert_eq!(file["status"], "failed");
    assert!(file["result"]["results"][0]["error"]
        .as_str()
        .unwrap()
        .contains("403"));
}

#[test]
fn completed_job_drops_an_expired_link_from_snapshot_and_copyable_text() {
    use openpilot_dashcam_upload::{state::Job, worker::clock};
    let mut job = Job::new("test".into(), vec!["fixture--0".into()], clock());
    job.status = "done".into();
    job.result = Some(
        json!({"share":true,"shareExpiresAt":"2001-09-09 10:46:40 KST",
        "results":[{"segment":"fixture--0","ok":true,"shareUrl":format!("https://logs.ssikssik.synology.me/s/{KEY}")}],"shareText":KEY}),
    );
    no_link(&job.snapshot().unwrap()["result"]);
    no_link(&job.cancel(clock()).unwrap()["result"]);
}
