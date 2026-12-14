use super::{bad, conflict, decode, failed, Result, Service, Status};
use openpilot_messaging::runtime::SubMaster;
use openpilot_ssikssik::obd::{self, CLEAR, ECUS};
use serde_json::{json, Value};
use std::{
    fs::{self, File},
    io::{self, Read},
    path::{Path, PathBuf},
    time::{Duration, Instant, SystemTime},
};

pub(super) fn wall() -> Duration {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default()
}
fn nanos() -> u64 {
    let t = rustix::time::clock_gettime(rustix::time::ClockId::Monotonic);
    t.tv_sec as u64 * 1_000_000_000 + t.tv_nsec as u64
}
fn seconds() -> f64 {
    nanos() as f64 * 1e-9
}

pub(super) fn parked_now() -> bool {
    let Ok(mut sm) = SubMaster::for_runtime(&["carState"], Default::default()) else {
        return false;
    };
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(1) {
        if sm.update(Duration::from_millis(100)).is_err() {
            return false;
        }
        let Ok(topic) = sm.state.topic("carState") else {
            return false;
        };
        if topic.updated {
            return obd::parked(topic, nanos());
        }
    }
    false
}

pub(super) fn read(path: &Path) -> io::Result<Value> {
    let file = File::open(path)?;
    if file.metadata()?.len() > 1_048_576 {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(serde_json::from_reader(file.take(1_048_576))?)
}

pub(super) fn write(path: &Path, data: &Value, durable: bool) -> io::Result<()> {
    let dir = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
    let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
    serde_json::to_writer(&mut tmp, data)?;
    if durable {
        tmp.as_file().sync_all()?;
        tmp.persist_noclobber(path)?;
        File::open(dir)?.sync_all()?;
    } else {
        tmp.persist(path)?;
    }
    Ok(())
}

/// A cancelled HTTP future must also withdraw an unclaimed request.
struct Pending {
    request: PathBuf,
    response: PathBuf,
}
impl Drop for Pending {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.request);
        let _ = fs::remove_file(&self.response);
    }
}

impl Service {
    fn ready(&self) -> Result<&Path> {
        let state = self.state();
        if state["running"] != true {
            return Err(conflict(state["message"].as_str().unwrap_or_default()));
        }
        if state["enabled"] != true || state["onroad"] != true {
            return Err(conflict("OBD 동글 설정과 시동 상태를 확인하세요"));
        }
        self.queue
            .as_deref()
            .ok_or_else(|| conflict("obdd 시작 대기 중"))
    }

    async fn require_parked(&self) -> Result<()> {
        let check = self.parked.clone();
        if !tokio::task::spawn_blocking(move || check())
            .await
            .unwrap_or(false)
        {
            return Err(conflict("P단 정차 상태에서만 지울 수 있습니다"));
        }
        Ok(())
    }

    pub(super) async fn ask(&self, ecu: u16, cmd: &str) -> Result<Value> {
        if !obd::allowed(ecu, cmd) {
            return Err(bad("허용되지 않는 요청"));
        }
        if cmd == CLEAR {
            self.require_parked().await?;
        }
        let dir = self.ready()?;
        let id = format!(
            "{:016x}{}",
            wall().as_nanos(),
            uuid::Uuid::new_v4().simple()
        );
        let pending = Pending {
            request: dir.join(format!("req_{id}.json")),
            response: dir.join(format!("res_{id}.json")),
        };
        // obdd checks the same CLOCK_MONOTONIC deadline before a clear.
        let deadline = seconds() + self.timeout.as_secs_f64();
        write(
            &pending.request,
            &json!({"ecu":ecu,"req":cmd,"deadline":deadline}),
            false,
        )
        .map_err(|_| failed("진단 요청을 저장하지 못했습니다"))?;
        let invalid = || (Status::BAD_GATEWAY, "잘못된 obdd 응답".to_owned());
        loop {
            let remaining = deadline - seconds();
            if remaining <= 0. {
                return Err((Status::GATEWAY_TIMEOUT, "obdd 응답 시간 초과".into()));
            }
            match read(&pending.response) {
                Ok(mut res) => {
                    if res["id"] != id || !res["ok"].is_boolean() {
                        return Err(invalid());
                    }
                    if res["ok"] == true {
                        let bytes = hex::decode(res["hex"].as_str().ok_or_else(invalid)?)
                            .map_err(|_| invalid())?;
                        if cmd == "1902FF"
                            && (bytes.is_empty() || !(bytes.len() - 1).is_multiple_of(4))
                        {
                            return Err(conflict("불완전한 고장코드 목록"));
                        }
                        res["decoded"] = decode::payload(ecu, cmd, &bytes);
                    }
                    return Ok(res);
                }
                Err(e) if e.kind() == io::ErrorKind::NotFound => {
                    tokio::time::sleep(Duration::from_secs_f64(remaining.min(0.1))).await;
                }
                Err(_) => return Err(invalid()),
            }
        }
    }

    pub(super) async fn clear(&self, ecu: u16) -> Result<Value> {
        self.ready()?;
        self.require_parked().await?;
        let before = self.ask(ecu, "1902FF").await?;
        if before["ok"] != true {
            return Err(conflict(&format!(
                "고장코드를 먼저 읽지 못해 지우지 않았습니다. {}",
                before["error"].as_str().unwrap_or_default()
            )));
        }
        let dtcs = &before["decoded"]["dtcs"];
        if !dtcs.as_array().is_some_and(|a| !a.is_empty())
            || !before["raw"].as_str().is_some_and(|s| !s.trim().is_empty())
        {
            return Err(conflict("백업할 고장코드가 없어 삭제하지 않았습니다"));
        }
        let name = ECUS
            .iter()
            .find(|entry| entry.0 == ecu)
            .ok_or_else(|| bad("unknown ECU"))?
            .1;
        let stamp = chrono::Local::now().format("%Y%m%d_%H%M%S_%6f").to_string();
        let path = self
            .backups
            .join(format!("diag_before_clear_{ecu:03X}_{stamp}.json"));
        let doc = json!({"ecu":format!("{ecu:03X}"),"name":name,"time":stamp,"raw":before["raw"],"dtcs":dtcs});
        let backup = path.clone();
        tokio::task::spawn_blocking(move || {
            fs::create_dir_all(backup.parent().ok_or(io::ErrorKind::InvalidInput)?)?;
            write(&backup, &doc, true)
        })
        .await
        .ok()
        .and_then(std::result::Result::ok)
        .ok_or_else(|| failed("고장코드 백업에 실패해 지우지 않았습니다"))?;
        // Re-check parking and obdd after file I/O. Never retry a clear.
        let res = self.ask(ecu, CLEAR).await?;
        let reply = if res["ok"] == true {
            json!("54 (지움 완료)")
        } else {
            res["error"].clone()
        };
        Ok(json!({"ok":res["ok"],"response":reply,"raw":res["raw"],"backup":path,"before":dtcs}))
    }
}
