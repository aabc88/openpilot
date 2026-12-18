use super::*;
use http_body_util::Full;
use std::sync::atomic::{AtomicBool, Ordering};

fn fixture() -> (tempfile::TempDir, Service) {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let mut service = Service::new(None);
    service.queue = Some(root.to_owned());
    service.params = Some(root.to_owned());
    service.backups = root.join("backup");
    service.parked = Arc::new(|| true);
    service.timeout = Duration::from_secs(2);
    for flag in ["ObdBleDongle", "IsOnroad"] {
        fs::write(root.join(flag), b"1").unwrap();
    }
    queue::write(&root.join("live.json"), &json!({"time":queue::wall().as_secs_f64(),"state":"polling","dids":{"7B3:0100":["00000000008078",0.1]}}),false).unwrap();
    (tmp, service)
}
fn post(path: &str, payload: Value) -> Request<Full<Bytes>> {
    Request::post(path)
        .header("Host", "device:7000")
        .header("Origin", "http://device:7000")
        .body(Full::new(Bytes::from(payload.to_string())))
        .unwrap()
}
fn get(path: &str) -> Request<Full<Bytes>> {
    Request::get(path).body(Full::new(Bytes::new())).unwrap()
}
async fn call(s: &Service, req: Request<Full<Bytes>>) -> (Status, Value) {
    let path = req.uri().path().to_owned();
    let res = s.handle(req, &path).await;
    let status = res.status();
    assert_eq!(res.headers()[header::CACHE_CONTROL], "no-store");
    let data = res.into_body().collect().await.unwrap().to_bytes();
    let value =
        serde_json::from_slice(&data).unwrap_or_else(|_| json!(String::from_utf8_lossy(&data)));
    (status, value)
}
fn request(cmd: &str) -> Request<Full<Bytes>> {
    post("/api/obd/request", json!({"ecu":"7e4","req":cmd}))
}
fn clear() -> Request<Full<Bytes>> {
    post("/api/obd/clear", json!({"ecu":"7E4"}))
}

fn pending(dir: &Path) -> Option<PathBuf> {
    let mut names = fs::read_dir(dir)
        .unwrap()
        .flatten()
        .filter(|entry| entry.file_name().to_string_lossy().starts_with("req_"));
    let path = names.next()?.path();
    assert!(names.next().is_none());
    Some(path)
}

async fn reply(dir: &Path, cmd: &str, mut result: Value) {
    let path = tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            if let Some(path) = pending(dir) {
                break path;
            }
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    })
    .await
    .expect("queued request");
    let req = queue::read(&path).unwrap();
    assert_eq!(req["ecu"], 0x7e4);
    assert_eq!(req["req"], cmd);
    let remaining = req["deadline"].as_f64().unwrap() - crate::assistant::services::monotonic();
    assert!((0.0..=2.).contains(&remaining));
    let name = path
        .file_stem()
        .unwrap()
        .to_str()
        .unwrap()
        .strip_prefix("req_")
        .unwrap();
    if result["id"].is_null() {
        result["id"] = json!(name);
    }
    fs::remove_file(&path).unwrap();
    queue::write(&dir.join(format!("res_{name}.json")), &result, false).unwrap();
}
fn fault_list() -> Value {
    json!({"ok":true,"raw":"5902FF81234589","hex":"FF81234589"})
}

#[tokio::test]
async fn live_filters_data_refreshes_watch_and_rejects_stale_or_future() {
    let (tmp, s) = fixture();
    let watch = tmp.path().join("watch.json");
    let (status, v) = call(&s, get("/api/obd/live?watch=7b3")).await;
    assert_eq!(status, Status::OK);
    assert_eq!(v["running"], true);
    assert_eq!(v["meta"]["ecus"].as_array().unwrap().len(), 15);
    assert_eq!(v["meta"]["ident"]["F190"], "차대번호");
    assert_eq!(v["meta"]["quickIdent"].as_array().unwrap().len(), 5);
    assert_eq!(v["meta"]["mode01Ecu"], "7E3");
    assert!(v["live"].get("dids").is_none());
    assert_eq!(
        v["ecuData"][0],
        json!({"did":"0100","hex":"00000000008078","age":0.1,"decoded":{"indoorTemp":24.0,"outdoorTemp":20.0}})
    );
    assert_eq!(v["ecuData"][1]["decoded"], Value::Null);
    assert_eq!(queue::read(&watch).unwrap(), json!({"ecu":0x7b3}));
    call(&s, get("/api/obd/live")).await;
    assert!(!watch.exists());
    for dt in [-6., 60.] {
        queue::write(
            &tmp.path().join("live.json"),
            &json!({"time":queue::wall().as_secs_f64()+dt}),
            false,
        )
        .unwrap();
        let (_, v) = call(&s, get("/api/obd/live?watch=7E4")).await;
        assert_eq!(v["live"], json!({}));
        assert_eq!(v["running"], false);
        assert!(!watch.exists());
        assert_eq!(call(&s, request("010D")).await.0, Status::CONFLICT);
    }
}

#[tokio::test]
async fn web_rejects_cross_origin_bad_bodies_and_non_reads_before_queue() {
    let (tmp, s) = fixture();
    for (key, val) in [
        ("Origin", "http://other:7000"),
        ("Origin", "null"),
        ("Sec-Fetch-Site", "cross-site"),
    ] {
        let mut req = clear();
        req.headers_mut().insert(key, val.parse().unwrap());
        assert_eq!(call(&s, req).await.0, Status::FORBIDDEN);
    }
    assert_eq!(
        call(&s, get("/api/obd/clear")).await.0,
        Status::METHOD_NOT_ALLOWED
    );
    for cmd in [
        "14ffffff",
        "2E0101",
        "1101",
        "2701",
        "31010000",
        "01ff ",
        "190",
        "1902030405060708",
        "22zzzz",
        "010D\rATZ",
    ] {
        assert_eq!(call(&s, request(cmd)).await.0, Status::BAD_REQUEST);
    }
    for obj in [
        json!({"ecu":"123","req":"0105"}),
        json!({"ecu":"7E4","req":1234}),
        json!([]),
    ] {
        assert_eq!(
            call(&s, post("/api/obd/request", obj)).await.0,
            Status::BAD_REQUEST
        );
    }
    assert!(pending(tmp.path()).is_none());
}

#[tokio::test]
async fn answer_is_correlated_and_cancelled_or_timed_out_requests_are_withdrawn() {
    let (tmp, mut s) = fixture();
    let ((status, data), _) = tokio::join!(
        call(&s, request("010c")),
        reply(
            tmp.path(),
            "010C",
            json!({"ok":true,"raw":"410C1AF8","hex":"1AF8"})
        )
    );
    assert_eq!(status, Status::OK);
    assert_eq!(data["decoded"]["value"], 1726.);
    let ((status, _), _) = tokio::join!(
        call(&s, request("010c")),
        reply(
            tmp.path(),
            "010C",
            json!({"id":"other","ok":true,"hex":"0000"})
        )
    );
    assert_eq!(status, Status::BAD_GATEWAY);
    assert!(
        tokio::time::timeout(Duration::from_millis(20), call(&s, request("010D")))
            .await
            .is_err()
    );
    assert!(pending(tmp.path()).is_none());
    s.timeout = Duration::from_millis(20);
    assert_eq!(call(&s, request("010D")).await.0, Status::GATEWAY_TIMEOUT);
    assert!(pending(tmp.path()).is_none());
}

#[tokio::test]
async fn clear_reads_backs_up_then_sends_once_and_serializes_other_reads() {
    let (tmp, s) = fixture();
    let dir = tmp.path();
    let serve = async {
        reply(dir, "1902FF", fault_list()).await;
        tokio::time::timeout(Duration::from_secs(2), async {
            while pending(dir).is_none() {
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
        })
        .await
        .expect("clear after backup");
        let file = fs::read_dir(&s.backups)
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        let backup = queue::read(&file).unwrap();
        assert_eq!(backup["name"], "BMS");
        assert_eq!(backup["raw"], fault_list()["raw"]);
        assert_eq!(backup["dtcs"][0]["code"], "B0123");
        assert_eq!(
            backup["dtcs"][0]["flags"],
            json!(["지금 고장", "확정", "경고등 요청"])
        );
        reply(dir, CLEAR, json!({"ok":true,"hex":"","raw":"54"})).await;
        reply(dir, "010D", json!({"ok":false,"error":"busy"})).await;
        file
    };
    let ((status, data), (read, other), file) =
        tokio::join!(biased; call(&s,clear()),call(&s,request("010D")),serve);
    assert_eq!(status, Status::OK);
    assert_eq!(data["ok"], true);
    assert_eq!(data["backup"], json!(file));
    assert_eq!(data["before"][0]["ftb"], "45");
    assert_eq!(read, Status::OK);
    assert_eq!(other["error"], "busy");
    assert!(pending(dir).is_none());
}

#[tokio::test]
async fn clear_fails_closed_on_empty_truncated_failed_read_or_backup() {
    let (tmp, s) = fixture();
    let dir = tmp.path();
    for data in [
        json!({"ok":false,"error":"offline"}),
        json!({"ok":true,"hex":"FF","raw":"5902FF"}),
        json!({"ok":true,"hex":"FF1234567800","raw":"short"}),
        json!({"ok":true,"hex":"FF00000080","raw":"empty"}),
    ] {
        let ((status, _), _) = tokio::join!(call(&s, clear()), reply(dir, "1902FF", data));
        assert_eq!(status, Status::CONFLICT);
        assert!(!s.backups.exists());
    }
    fs::write(&s.backups, b"unwritable").unwrap();
    let ((status, _), _) = tokio::join!(call(&s, clear()), reply(dir, "1902FF", fault_list()));
    assert_eq!(status, Status::INTERNAL_SERVER_ERROR);
    assert!(pending(dir).is_none());
}

#[tokio::test]
async fn parking_and_dongle_setting_are_rechecked_after_the_read() {
    let (tmp, mut s) = fixture();
    let dir = tmp.path();
    let parked = Arc::new(AtomicBool::new(false));
    let check = parked.clone();
    s.parked = Arc::new(move || check.load(Ordering::SeqCst));
    assert_eq!(call(&s, clear()).await.0, Status::CONFLICT);
    assert!(pending(dir).is_none());
    for moving in [true, false] {
        parked.store(true, Ordering::SeqCst);
        let ((status, _), _) = tokio::join!(call(&s, clear()), async {
            reply(dir, "1902FF", fault_list()).await;
            if moving {
                parked.store(false, Ordering::SeqCst);
            } else {
                fs::write(dir.join("ObdBleDongle"), b"0").unwrap();
            }
        });
        assert_eq!(status, Status::CONFLICT);
        assert!(pending(dir).is_none());
    }
}

#[test]
fn diagnostic_identification_mode_01_and_individual_battery_blocks() {
    let read = |req, b: &[u8]| decode::payload(0x7e4, req, b);
    assert_eq!(
        read("0100", &[0x81, 0, 0, 1])["supported"],
        json!([1, 8, 32])
    );
    assert_eq!(read("010C", &[1]), Value::Null);
    assert_eq!(read("22F18B", &[0x26, 0x12, 0x10])["value"], "2026-12-10");
    assert_eq!(
        read("22F190", b"00000000000000000")["value"],
        "유효한 17자리 VIN 아님"
    );
    assert_eq!(read("22F187", b" ABC\0\xff")["value"], "ABC");
    assert_eq!(read("22F186", &[3])["value"], "확장");
    assert_eq!(
        read("220101", &[0xfa; 59])["moduleTemps"],
        json!([-6., -6., -6., -6., -6.])
    );
    assert_eq!(
        read("220105", &[0; 43])["moduleTempsHigh"]
            .as_array()
            .unwrap()
            .len(),
        11
    );
    assert_eq!(
        read("22010A", &[200; 36])["cellVoltages"],
        json!(vec![4.; 32])
    );
    assert_eq!(read("220111", &[0; 8]), Value::Null);
}

#[tokio::test]
async fn live_understands_prefixed_watch_and_spaced_bytes_only_on_the_read_path() {
    let (tmp, s) = fixture();
    let bytes = "00 00 00 00 00 80 78";
    queue::write(
        &tmp.path().join("live.json"),
        &json!({"time":queue::wall().as_secs_f64(),"state":"polling",
            "dids":{"7B3:0100":[bytes,0.1], "7B3:0101":["A 0",0.2]}}),
        false,
    )
    .unwrap();
    for watch in ["0x7b3", "0X7B3", "7B3"] {
        let (code, data) = call(&s, get(&format!("/api/obd/live?watch={watch}"))).await;
        assert_eq!(code, Status::OK);
        assert_eq!(
            data["ecuData"][0],
            json!({"did":"0100","hex":bytes,"age":0.1,"decoded":{"indoorTemp":24.0,"outdoorTemp":20.0}})
        );
        assert_eq!(data["ecuData"][1]["decoded"], Value::Null);
        assert!(data["live"].get("dids").is_none());
    }
    for watch in ["0x999", "0x+7B3", "0x", "7b3%00"] {
        let (_, data) = call(&s, get(&format!("/api/obd/live?watch={watch}"))).await;
        assert!(data.get("ecuData").is_none());
        assert!(!tmp.path().join("watch.json").exists());
    }
    assert_eq!(parse_ecu("0x7B3"), None);
    assert_eq!(live_bytes("aA\tBB \n0f"), Some(vec![0xaa, 0xbb, 0x0f]));
    for input in ["A 0", "", " ", "zz"] {
        assert_eq!(live_bytes(input), None);
    }
}
