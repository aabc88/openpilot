//! File protocol used by the ssikssik Web diagnostics panel.
use super::{
    decode::Key,
    elm::{self, Elm, Link, CLEAR},
};
pub use openpilot_ssikssik::obd::DIR;
use openpilot_ssikssik_services::{seconds, Result};
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::Read,
    path::Path,
    time::Duration,
};
pub fn write(dir: &Path, name: &str, data: &Value) -> Result<()> {
    let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
    serde_json::to_writer(&mut tmp, data)?;
    tmp.persist(dir.join(name))?;
    Ok(())
}
pub fn extra(dir: &Path, last: &BTreeMap<Key, u64>) -> Option<Vec<Key>> {
    let path = dir.join("watch.json");
    if path.metadata().ok()?.modified().ok()?.elapsed().ok()? > Duration::from_secs(30) {
        return None;
    }
    let obj: Value = serde_json::from_reader(File::open(path).ok()?.take(4096)).ok()?;
    let ecu = u16::try_from(obj["ecu"].as_u64()?).ok()?;
    let mut keys: Vec<_> = elm::watched(ecu).iter().map(|&did| (ecu, did)).collect();
    keys.sort_by_key(|key| last.get(key).copied().unwrap_or_default());
    keys.truncate(2);
    Some(keys)
}
fn answer<L: Link>(
    elm: Option<&mut Elm<L>>,
    state: &str,
    req: &Value,
    mut parked: impl FnMut() -> bool,
    count: &mut u64,
) -> Result<Value> {
    let Some(elm) = elm else {
        return Ok(json!({"ok":false,"error":format!("동글 연결 안 됨 ({state})")}));
    };
    let ecu = req["ecu"]
        .as_u64()
        .and_then(|v| u16::try_from(v).ok())
        .unwrap_or_default();
    let cmd = req["req"].as_str().unwrap_or_default();
    let deadline = req["deadline"].as_f64().unwrap_or(f64::NAN);
    let permit = || deadline.is_finite() && seconds() < deadline && parked();
    let Some(mut raw) = elm.request(ecu, cmd, 2500, permit)? else {
        let reason = if !elm::allowed(ecu, cmd) {
            "허용되지 않는 요청"
        } else if !deadline.is_finite() || seconds() >= deadline {
            "고장코드 삭제 요청 만료"
        } else {
            "P단 정차 상태에서만 지울 수 있습니다"
        };
        return Ok(json!({"ok":false,"error":reason}));
    };
    *count += 1;
    let mut reply = elm::parse(&raw, cmd);
    if cmd != CLEAR && reply.as_ref().is_err_and(|e| e.starts_with("거부 78")) {
        raw = elm
            .request(ecu, cmd, 5000, || false)?
            .ok_or("read rejected")?;
        *count += 1;
        reply = elm::parse(&raw, cmd);
    }
    Ok(match reply {
        Ok(data) => json!({"ok":true,"raw":raw,"hex":hex::encode_upper(data)}),
        Err(error) => json!({"ok":false,"raw":raw,"error":error}),
    })
}
pub fn serve<L: Link>(
    dir: &Path,
    elm: Option<&mut Elm<L>>,
    state: &str,
    parked: impl FnMut() -> bool,
    count: &mut u64,
) -> Result<()> {
    let Ok(files) = fs::read_dir(dir) else {
        return Ok(());
    };
    let Some(name) = files
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|name| name.starts_with("req_") && name.ends_with(".json"))
        .min()
    else {
        return Ok(());
    };
    let id = &name[4..name.len() - 5];
    let path = dir.join(&name);
    let Ok(file) = File::open(&path) else {
        return Ok(());
    };
    // Losing the race with a cancellation or another poller must never enqueue a second clear.
    if fs::remove_file(path).is_err() {
        return Ok(());
    }
    let mut data = Vec::new();
    file.take(4097).read_to_end(&mut data)?;
    let reply = if data.len() > 4096 {
        Ok(json!({"ok":false,"error":"진단 요청 크기 초과"}))
    } else {
        match serde_json::from_slice(&data) {
            Ok(req) => answer(elm, state, &req, parked, count),
            Err(e) => Ok(json!({"ok":false,"error":e.to_string()})),
        }
    };
    let mut result = reply
        .as_ref()
        .cloned()
        .unwrap_or_else(|e| json!({"ok":false,"error":e.to_string()}));
    result["id"] = json!(id);
    if let Err(e) = write(dir, &format!("res_{id}.json"), &result) {
        eprintln!("obdd queue: {e}");
    }
    reply.map(|_| ())
}
#[test]
fn expired_clear_and_pending_read() {
    struct Fake;
    impl Link for Fake {
        fn cmd(&mut self, c: &str, wait: Duration) -> Result<String> {
            assert_ne!(c, CLEAR);
            Ok(if c.starts_with("AT") {
                "OK"
            } else if wait.as_secs() == 5 {
                "62010101"
            } else {
                "7F2278"
            }
            .into())
        }
    }
    let mut elm = Elm::init(Fake).unwrap();
    let mut count = 0;
    let root = tempfile::tempdir().unwrap();
    let dir = root.path();
    for (cmd, ok) in [(CLEAR, false), ("220101", true)] {
        write(
            dir,
            "req_01.json",
            &json!({"ecu":0x7e4,"req":cmd,"deadline":0}),
        )
        .unwrap();
        serve(dir, Some(&mut elm), "polling", || true, &mut count).unwrap();
        assert!(!dir.join("req_01.json").exists());
        let res: Value =
            serde_json::from_slice(&fs::read(dir.join("res_01.json")).unwrap()).unwrap();
        assert_eq!(res["ok"], ok);
        if ok {
            assert_eq!(res["hex"], "01");
        }
    }
    let mut oversized =
        serde_json::to_vec(&json!({"ecu":0x7e4,"req":CLEAR,"deadline":seconds()+60.})).unwrap();
    oversized.resize(4097, b' ');
    fs::write(dir.join("req_02.json"), oversized).unwrap();
    serve(dir, Some(&mut elm), "polling", || true, &mut count).unwrap();
    let error: Value = serde_json::from_slice(&fs::read(dir.join("res_02.json")).unwrap()).unwrap();
    assert_eq!(error["ok"], false);
    assert_eq!(count, 2);
    write(dir, "watch.json", &json!({"ecu":0x7e4})).unwrap();
    let last = BTreeMap::from([((0x7e4, 0x101), 1)]);
    assert_eq!(extra(dir, &last).unwrap(), [(0x7e4, 0x102), (0x7e4, 0x103)]);
}

#[test]
fn clear_disallowed_ecu_and_gate_error_reasons() {
    #[derive(Default)]
    struct Fake {
        sent: Vec<String>,
    }
    impl Link for Fake {
        fn cmd(&mut self, c: &str, _: Duration) -> Result<String> {
            self.sent.push(c.to_owned());
            Ok(if c.starts_with("AT") { "OK" } else { "54" }.into())
        }
    }
    let mut elm = Elm::init(Fake::default()).unwrap();
    let mut count = 0;
    let future = seconds() + 60.;

    // Unknown/disallowed ECU on CLEAR must report disallowed request regardless of deadline/park.
    for (req, is_parked) in [
        (json!({"ecu":0x123,"req":CLEAR,"deadline":0}), false),
        (json!({"ecu":0x123,"req":CLEAR,"deadline":future}), false),
        (json!({"ecu":0x123,"req":CLEAR,"deadline":future}), true),
        (json!({"ecu":"7E4","req":CLEAR,"deadline":future}), true),
        (json!({"req":CLEAR,"deadline":future}), true),
    ] {
        let res = answer(Some(&mut elm), "polling", &req, || is_parked, &mut count).unwrap();
        assert_eq!(res["ok"], false);
        assert_eq!(res["error"], "허용되지 않는 요청", "req={req}");
    }
    assert!(!elm.link.sent.iter().any(|c| c == CLEAR));

    // Known ECU with expired or missing deadline reports expiry.
    for req in [
        json!({"ecu":0x7e4,"req":CLEAR,"deadline":0}),
        json!({"ecu":0x7e4,"req":CLEAR}),
    ] {
        let res = answer(Some(&mut elm), "polling", &req, || true, &mut count).unwrap();
        assert_eq!(res["ok"], false);
        assert_eq!(res["error"], "고장코드 삭제 요청 만료", "req={req}");
    }

    // Known ECU with valid deadline while not parked reports Park-only error.
    let res = answer(
        Some(&mut elm),
        "polling",
        &json!({"ecu":0x7e4,"req":CLEAR,"deadline":future}),
        || false,
        &mut count,
    )
    .unwrap();
    assert_eq!(res["ok"], false);
    assert_eq!(res["error"], "P단 정차 상태에서만 지울 수 있습니다");
    assert_eq!(count, 0);

    // Known ECU with valid deadline while parked succeeds.
    let res = answer(
        Some(&mut elm),
        "polling",
        &json!({"ecu":0x7e4,"req":CLEAR,"deadline":future}),
        || true,
        &mut count,
    )
    .unwrap();
    assert_eq!(res["ok"], true);
    assert_eq!(res["hex"], "");
    assert_eq!(count, 1);
}
