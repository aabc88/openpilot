use super::*;
use crate::nas;
use flate2::read::GzDecoder;
use openpilot_cereal::log_capnp::event;
use std::{io::Read, os::unix::fs::PermissionsExt};
use tempfile::TempDir;

fn atom(tag: &[u8; 4], data: &[u8]) -> Vec<u8> {
    [&((8 + data.len()) as u32).to_be_bytes()[..], tag, data].concat()
}
fn words(words: &[u32]) -> Vec<u8> {
    words.iter().flat_map(|v| v.to_be_bytes()).collect()
}

fn video(frames: u32, lead: u32, offset: u32, rate: u32) -> Vec<u8> {
    let movie = atom(b"mvhd", &words(&[0, 0, 0, 1000, 3000 + lead]));
    let edits = atom(
        b"edts",
        &atom(
            b"elst",
            &words(&[0, 2, lead, u32::MAX, 65536, 3000, offset, rate]),
        ),
    );
    let handler = atom(b"hdlr", &[&[0; 8][..], b"vide"].concat());
    let table = atom(
        b"stbl",
        &[
            atom(b"stts", &words(&[0, 1, frames, 4500])),
            atom(b"stsz", &words(&[0, 0, frames])),
        ]
        .concat(),
    );
    let mdia = atom(
        b"mdia",
        &[
            atom(b"mdhd", &words(&[0, 0, 0, 90000])),
            handler,
            atom(b"minf", &table),
        ]
        .concat(),
    );
    atom(
        b"moov",
        &[movie, atom(b"trak", &[edits, mdia].concat())].concat(),
    )
}

fn event(log: &mut Vec<u8>, mono: u64, set: impl FnOnce(event::Builder<'_>)) {
    let mut msg = capnp::message::Builder::new_default();
    let mut ev = msg.init_root::<event::Builder<'_>>();
    ev.set_log_mono_time(mono);
    set(ev);
    capnp::serialize::write_message(log, &msg).unwrap();
}

fn fixture(root: &Path, n: u32) {
    let folder = root.join(format!("sample--{n}"));
    fs::create_dir_all(&folder).unwrap();
    let mut log = Vec::new();
    let mut original = vec![0, 0, 0, 1, 0x40];
    event(&mut log, 0, |ev| {
        ev.init_init_data().set_dongle_id("never-disclose")
    });
    event(&mut log, 1, |ev| {
        ev.init_gps_location().set_latitude(10.12345)
    });
    for i in 0u32..60 {
        let ts = 1_000_000_000 + u64::from(i) * 50_000_000;
        event(&mut log, ts - 1, |ev| {
            ev.init_car_state().set_v_ego(i as f32)
        });
        for low in [true, false] {
            event(&mut log, ts, |ev| {
                let mut idx = if low {
                    ev.init_q_road_encode_idx()
                } else {
                    ev.init_road_encode_idx()
                };
                idx.set_segment_id(i + 8);
                idx.set_frame_id(i + 100);
                idx.set_timestamp_eof(ts);
                idx.set_len(5);
                if i % 20 == 0 {
                    idx.set_flags(8);
                }
            });
        }
        original.extend_from_slice(&[0, 0, 0, 1, i as u8]);
    }
    fs::write(
        folder.join("rlog.zst"),
        zstd::encode_all(log.as_slice(), 1).unwrap(),
    )
    .unwrap();
    fs::write(folder.join("qcamera.ts"), b"mock video").unwrap();
    fs::write(folder.join("qcamera.mp4"), video(60, 0, 0, 65536)).unwrap();
    fs::write(folder.join("fcamera.hevc"), original).unwrap();
}

fn clip() -> Clip {
    Clip::parse(&Value::parse(r#"{"segment":"sample--3","start":1.25,"end":2.25,"segmentLength":3,"title":"  aa  bb  ","note":"private job note"}"#).unwrap()).unwrap()
}
fn start(root: &Path, clip: Clip) -> (Arc<Shares>, Arc<Job>) {
    let shares = Shares::new(root.join("state/clip_shares.json"));
    fs::write(root.join("IsOffroad"), b"1").unwrap();
    fs::write(root.join("IsOnroad"), b"0").unwrap();
    fs::write(root.join("DongleId"), b"never-disclose").unwrap();
    let (job, _) = shares.start(clip, Some(root.into())).unwrap();
    (shares, job)
}
fn unpack(bundle: &bundle::Bundle) -> Json {
    let mut s = String::new();
    GzDecoder::new(bundle.data.as_slice())
        .read_to_string(&mut s)
        .unwrap();
    for forbidden in [
        "never-disclose",
        "10.12345",
        "DongleId",
        "location",
        "latitude",
    ] {
        assert!(!s.contains(forbidden));
    }
    serde_json::from_str(&s).unwrap()
}

#[test]
fn reject_incomplete_or_ambiguous_player_timing() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("p.mp4");
    for invalid in [
        video(60, 0, 1, 65536),
        video(60, 0, 0, 32768),
        video(u32::MAX, 0, 0, 65536),
        video(60, 0, 0, 65536)[..24].to_vec(),
    ] {
        fs::write(&path, invalid).unwrap();
        assert!(timeline::read(&path, 60).is_none());
    }
    fs::write(&path, video(60, 244, 0, 65536)).unwrap();
    let times = timeline::read(&path, 60).unwrap();
    assert!((times[0] - 0.244).abs() < 1e-8);
    assert!((times[59] - 3.194).abs() < 1e-8);
    assert!(timeline::read(&path, 59).is_none());
}

#[test]
fn clip_obeys_sheet_length_and_refuses_missing_segments() {
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    fixture(root, 3);
    fixture(root, 5);
    let mut c = clip();
    c.start = 2.;
    c.end = 4.5;
    c.length = Some(3.5);
    let (_, job) = start(root, c);
    assert!(bundle::build(&job, root, None).is_err());
    fixture(root, 4);
    fs::write(root.join("sample--4/fcamera.hevc.lock"), b"1").unwrap();
    let data = bundle::build(&job, root, None).unwrap();
    assert!(data.originals.is_none());
    let payload = unpack(&data);
    assert_eq!(payload["frames"], 40);
    assert_eq!(
        payload["meta"]["segments"],
        json!([
        {"name":"sample--3","first":40,"last":59},
        {"name":"sample--4","first":0,"last":19}])
    );
    let mut unknown = clip();
    unknown.end = 4.;
    unknown.length = None;
    let (_, job) = start(root, unknown);
    assert!(bundle::build(&job, root, None).is_err());
}

#[test]
fn reject_bad_ranges_segments_and_running_or_onroad_jobs() {
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    let shares = Shares::new(root.join("state.json"));
    assert!(shares.snapshot().is_null());
    for bad in [
        r#"{"segment":"../a--1","start":0,"end":1}"#,
        r#"{"segment":"a--1","start":0,"end":"inf"}"#,
    ] {
        assert!(Clip::parse(&Value::parse(bad).unwrap()).is_err());
    }
    assert!(shares.start(clip(), None).is_err());
    for (off, on) in [("", "0"), ("1", ""), ("1", "1"), ("0", "0"), ("1\n", "0")] {
        fs::write(root.join("IsOffroad"), off).unwrap();
        fs::write(root.join("IsOnroad"), on).unwrap();
        assert!(shares.start(clip(), Some(root.into())).is_err());
    }
    let (shares, job) = start(root, clip());
    assert!(shares.start(clip(), Some(root.into())).is_err());
    assert_eq!(shares.snapshot()["title"], "aa bb");
    for hidden in ["note", "device", "deleteKey", "token"] {
        assert!(shares.snapshot().get(hidden).is_none());
    }
    job.progress.lock().unwrap().0 -= Duration::from_secs(901);
    assert_eq!(shares.snapshot()["phase"], "failed");
    assert_eq!(job.check(), Err(STALE));
    assert!(shares.start(clip(), Some(root.into())).is_ok());
}

#[tokio::test]
async fn private_storage_keeps_all_deletion_keys_and_needs_explicit_ack() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("clip_shares.json");
    let store = store::Store::new(path.clone());
    let mut entries = (0..101)
        .map(|n| json!({"id":format!("{n:010}"),"deleteKey":"local-only","extra":"never expose"}))
        .collect::<Vec<_>>();
    entries.push(json!({"id":"../bad"}));
    fs::write(&path, serde_json::to_vec(&entries).unwrap()).unwrap();
    store.mark("0000000100", "ready").await.unwrap();
    assert_eq!(
        fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let list = store.public().await;
    assert_eq!(list.len(), 100);
    assert_eq!(list[0]["id"], "0000000100");
    assert!(list[0].get("deleteKey").is_none() && list[0].get("extra").is_none());
    let id = "0000000000";
    let key = store.key(id).await.unwrap();
    let (nas, server) = nas::tests::mock(vec![
        (200, json!({"deleted":"wrong"})),
        (404, json!({})),
        (404, json!({"gone":true})),
    ])
    .await;
    for _ in 0..2 {
        assert!(transfer::delete(&nas, &store, id, &key).await.is_err());
        assert!(store.key(id).await.is_some());
    }
    transfer::delete(&nas, &store, id, &key).await.unwrap();
    assert!(store.key(id).await.is_none());
    for request in server.await.unwrap() {
        assert_eq!(request.headers()["x-delete-key"], "local-only");
        assert_eq!(request.uri().path(), "/clip/api/v1/clips/0000000000/delete");
    }
}

fn created() -> Json {
    json!({"ok":true,"id":"ClipId0001","token":"mock-token","deleteKey":"local-only",
        "url":format!("{}/clip/v/{}",nas::BASE,"a".repeat(43))})
}

#[tokio::test]
async fn upload_selected_gop_and_overlay_then_recover_from_original_rejection() {
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    fixture(root, 3);
    let (shares, job) = start(root, Clip { end: 2.3, ..clip() });
    let data = bundle::build(&job, root, None).unwrap();
    let payload = unpack(&data);
    assert_eq!(payload["frames"], 21);
    assert_eq!(payload["series"]["v"][0], json!(25.0));
    assert_eq!(payload["series"]["v"][20], json!(45.0));
    let (nas, server) = nas::tests::mock(vec![
        (200, created()),
        (200, json!({})),
        (413, json!({})),
        (200, json!({"deleted":"ClipId0001"})),
        (200, created()),
        (200, json!({})),
        (200, json!({})),
        (200, json!({})),
        (200, json!({"state":"ready"})),
    ])
    .await;
    transfer::run(&nas, &shares.store, &job, data)
        .await
        .unwrap();
    let requests = server.await.unwrap();
    let body: Json = serde_json::from_slice(requests[0].body()).unwrap();
    assert_eq!(body["device"].as_str().unwrap().len(), 20);
    assert!(!body.to_string().contains("never-disclose"));
    assert_eq!(body["video"], "hevc");
    assert_eq!(body["sources"], json!([{"first":5,"last":25,"total":26}]));
    assert_eq!(requests[1].headers()["content-type"], "application/gzip");
    assert_eq!(requests[2].headers()["content-length"], "135");
    assert_eq!(requests[2].body().len(), 135);
    assert_eq!(requests[2].body()[9], 20);
    assert_eq!(requests[2].body()[134], 45);
    assert_eq!(requests[3].headers()["x-delete-key"], "local-only");
    assert_eq!(requests[6].body().as_ref(), b"mock video");
    assert_eq!(requests[6].headers()["content-type"], "video/mp2t");
    assert_eq!(
        requests[7].uri().path(),
        "/clip/api/v1/clips/ClipId0001/finish"
    );
    assert_eq!(requests[8].headers()["authorization"], "Bearer mock-token");
    assert_eq!(shares.snapshot()["phase"], "ready");
    assert_eq!(shares.snapshot()["video"], "ts");
    assert_eq!(shares.store.public().await[0]["state"], "ready");
    // 21 frames is 1.05 seconds. Python round(1.05, 1) is 1.1.
    assert_eq!(shares.store.public().await[0]["durationS"], json!(1.1));
    assert_eq!(
        shares.store.key("ClipId0001").await.as_deref(),
        Some("local-only")
    );
}

#[tokio::test]
async fn replaced_file_and_onroad_abort_never_send_a_video() {
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    fixture(root, 3);
    let (shares, job) = start(
        root,
        Clip {
            original: false,
            ..clip()
        },
    );
    let data = bundle::build(&job, root, None).unwrap();
    fs::write(
        root.join("sample--3/qcamera.ts"),
        b"unexpected new contents",
    )
    .unwrap();
    let (nas, server) =
        nas::tests::mock(vec![(200, created()), (200, json!({})), (502, json!({}))]).await;
    assert!(transfer::run(&nas, &shares.store, &job, data)
        .await
        .is_err());
    assert_eq!(
        server.await.unwrap()[2].uri().path(),
        "/clip/api/v1/clips/ClipId0001/delete"
    );
    assert_eq!(shares.store.public().await[0]["state"], "failed");
    assert!(shares.store.key("ClipId0001").await.is_some());

    let data = bundle::build(&job, root, None).unwrap();
    fs::write(root.join("IsOnroad"), b"1").unwrap();
    let (nas, server) = nas::tests::mock(vec![]).await;
    assert_eq!(
        transfer::run(&nas, &shares.store, &job, data)
            .await
            .unwrap_err(),
        STOPPED
    );
    assert!(server.await.unwrap().is_empty());
}

#[tokio::test]
async fn refuse_external_clip_url_before_sending_log_or_video() {
    let dir = TempDir::new().unwrap();
    fixture(dir.path(), 3);
    let (shares, job) = start(dir.path(), clip());
    let data = prepare(&job, dir.path().to_owned(), None).await.unwrap();
    let mut external = created();
    external["url"] = json!(format!("https://other.invalid/clip/v/{}", "a".repeat(43)));
    let (nas, server) = nas::tests::mock(vec![
        (200, external),
        (200, json!({"deleted":"ClipId0001"})),
    ])
    .await;
    assert!(transfer::run(&nas, &shares.store, &job, data)
        .await
        .is_err());
    let requests = server.await.unwrap();
    assert_eq!(requests[0].uri().path(), "/clip/api/v1/clips");
    assert_eq!(
        requests[1].uri().path(),
        "/clip/api/v1/clips/ClipId0001/delete"
    );
    assert!(shares.store.public().await.is_empty());
}

#[tokio::test]
async fn stop_while_waiting_for_processing_and_delete_partial_clip() {
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    fixture(root, 3);
    let (shares, job) = start(root, clip());
    let bundle = prepare(&job, root.to_owned(), None).await.unwrap();
    let (nas, server) = nas::tests::mock(vec![
        (200, created()),
        (200, json!({})),
        (200, json!({})),
        (200, json!({})),
        (200, json!({"deleted":"ClipId0001"})),
    ])
    .await;
    let onroad = async {
        while shares.snapshot()["phase"] != "processing" {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        fs::write(root.join("IsOnroad"), b"1").unwrap();
    };
    let run = transfer::run(&nas, &shares.store, &job, bundle);
    let (result, _) =
        tokio::time::timeout(Duration::from_secs(8), async { tokio::join!(run, onroad) })
            .await
            .unwrap();
    assert_eq!(result.unwrap_err(), STOPPED);
    let requests = server.await.unwrap();
    assert_eq!(
        requests[4].uri().path(),
        "/clip/api/v1/clips/ClipId0001/delete"
    );
    assert!(shares.store.public().await.is_empty());
}

#[tokio::test]
async fn server_capacity_error_does_not_retry_or_send_a_source() {
    let dir = TempDir::new().unwrap();
    fixture(dir.path(), 3);
    let (shares, job) = start(dir.path(), clip());
    let bundle = prepare(&job, dir.path().to_owned(), None).await.unwrap();
    let (nas, server) =
        nas::tests::mock(vec![(429, json!({"error":"private upstream details"}))]).await;
    let problem = transfer::run(&nas, &shares.store, &job, bundle)
        .await
        .unwrap_err();
    assert_eq!(
        problem,
        "지금은 공유가 너무 많아요. 잠시 뒤 다시 해 주세요."
    );
    assert_eq!(server.await.unwrap().len(), 1);
    assert!(shares.store.public().await.is_empty());
}
