//! Offline commit-time floor before model delivery; never move a current clock back.
use super::Paths;
use crate::Error;
use std::{
    ffi::OsString,
    path::Path,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

pub trait Platform {
    fn run(&mut self, argv: Vec<OsString>) -> Result<Vec<u8>, Error>;
    fn now(&mut self) -> Result<f64, Error>;
    fn message(&mut self, text: &str);
}
fn utc(epoch: f64) -> Result<String, Error> {
    if !epoch.is_finite() || !(-62135596800.0..253402300800.0).contains(&epoch) {
        return Err(Error::Configuration(
            "clock timestamp is outside supported UTC range".into(),
        ));
    }
    let seconds = epoch.trunc() as i64;
    let fractional = (epoch.fract() * 1_000_000.0).round_ties_even() as i64;
    let micros = seconds * 1_000_000 + fractional;
    let time = chrono::DateTime::from_timestamp_micros(micros)
        .ok_or_else(|| Error::Configuration("invalid UTC timestamp".into()))?;
    Ok(if micros % 1_000_000 == 0 {
        time.format("%Y-%m-%dT%H:%M:%S+00:00").to_string()
    } else {
        time.format("%Y-%m-%dT%H:%M:%S%.6f+00:00").to_string()
    })
}
/// Packaged roots do not contain .git. Use only the build metadata covered by
/// the verified manifest, never a parent checkout or an unlisted build.json.
pub(super) fn package_stamp(repo: &Path, manifest: &super::Manifest) -> Result<i64, Error> {
    use sha2::{Digest, Sha256};
    let bytes = std::fs::read(repo.join("build.json"))?;
    let hash = format!("{:x}", Sha256::digest(&bytes));
    if !manifest
        .files
        .iter()
        .any(|item| item.path == Path::new("build.json") && item.sha256 == hash)
    {
        return Err(Error::Configuration(
            "build.json not covered by package manifest".into(),
        ));
    }
    let build: serde_json::Value = serde_json::from_slice(&bytes)?;
    build["openpilot"]["git_commit_date"]
        .as_str()
        .and_then(|date| chrono::DateTime::parse_from_rfc3339(date).ok())
        .map(|date| date.timestamp())
        .filter(|stamp| *stamp > 0)
        .ok_or_else(|| Error::Configuration("invalid packaged commit timestamp".into()))
}

pub fn ensure(repo: &Path, platform: &mut impl Platform) -> Result<(), Error> {
    let output = platform.run(vec![
        "git".into(),
        "-C".into(),
        repo.into(),
        "show".into(),
        "-s".into(),
        "--format=%ct".into(),
        "HEAD".into(),
    ])?;
    let stamp = std::str::from_utf8(&output)
        .ok()
        .and_then(|v| v.trim().parse::<i64>().ok())
        .filter(|v| *v > 0)
        .ok_or_else(|| Error::Configuration("Invalid HEAD commit timestamp".into()))?;
    apply_floor(stamp, platform)
}

fn apply_floor(stamp: i64, platform: &mut impl Platform) -> Result<(), Error> {
    let commit = stamp as f64;
    let commit_utc = utc(commit)?;
    let now = platform.now()?;
    platform.message(&format!(
        "[build-time] device={} HEAD={commit_utc}",
        utc(now)?
    ));
    if now >= commit {
        platform.message("[build-time] Clock already meets commit floor; unchanged.");
        return Ok(());
    }
    if platform.now()? >= commit {
        platform.message("[build-time] Clock caught up; unchanged.");
        return Ok(());
    }
    let target = stamp
        .checked_add(1)
        .ok_or_else(|| Error::Configuration("commit timestamp overflow".into()))?;
    platform.message(&format!(
        "[build-time] Advancing clock to {} (offline commit floor).",
        utc(target as f64)?
    ));
    platform.run(vec![
        "sudo".into(),
        "-n".into(),
        "date".into(),
        "-u".into(),
        "-s".into(),
        format!("@{target}").into(),
    ])?;
    let after = platform.now()?;
    platform.message(&format!("[build-time] After correction: {}", utc(after)?));
    if after < commit {
        return Err(Error::Configuration(
            "System clock is still older than HEAD after correction".into(),
        ));
    }
    Ok(())
}
struct Native<'a>(&'a Paths);
impl Platform for Native<'_> {
    fn run(&mut self, argv: Vec<OsString>) -> Result<Vec<u8>, Error> {
        let output = openpilot_process_supervision::CapturedCommand {
            launcher: self.0.binary("openpilot-process-child"),
            cwd: self.0.repository.clone(),
            argv,
        }
        .capture(Duration::from_secs(10), None)
        .map_err(|e| Error::Configuration(format!("[build-time] {e}")))?;
        if !output.status.success() {
            return Err(Error::Configuration(format!(
                "[build-time] command failed: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            )));
        }
        Ok(output.stdout)
    }
    fn now(&mut self) -> Result<f64, Error> {
        Ok(match SystemTime::now().duration_since(UNIX_EPOCH) {
            Ok(value) => value.as_secs_f64(),
            Err(error) => -error.duration().as_secs_f64(),
        })
    }
    fn message(&mut self, text: &str) {
        println!("{text}");
    }
}
pub(super) fn prepare(paths: &Paths, packaged: Option<i64>) -> Result<(), Error> {
    if paths.system.join("AGNOS").is_file() {
        match packaged {
            Some(stamp) => apply_floor(stamp, &mut Native(paths))?,
            None => ensure(&paths.repository, &mut Native(paths))?,
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;
    struct Mock {
        stamp: String,
        times: VecDeque<f64>,
        calls: Vec<Vec<OsString>>,
        messages: Vec<String>,
        fail_at: Option<usize>,
    }
    impl Platform for Mock {
        fn run(&mut self, argv: Vec<OsString>) -> Result<Vec<u8>, Error> {
            self.calls.push(argv);
            if self.fail_at == Some(self.calls.len()) {
                return Err(Error::Configuration("owned command failed".into()));
            }
            Ok(self.stamp.as_bytes().to_vec())
        }
        fn now(&mut self) -> Result<f64, Error> {
            Ok(self.times.pop_front().expect("unexpected clock read"))
        }
        fn message(&mut self, text: &str) {
            self.messages.push(text.into());
        }
    }
    fn mock(stamp: &str, times: &[f64]) -> Mock {
        Mock {
            stamp: stamp.into(),
            times: times.iter().copied().collect(),
            calls: Vec::new(),
            messages: Vec::new(),
            fail_at: None,
        }
    }
    #[test]
    fn gitless_package_uses_verified_offset_and_never_invokes_git() {
        use sha2::{Digest, Sha256};
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("build.json");
        let metadata = br#"{"openpilot":{"git_commit_date":"2026-12-15T10:59:04+09:00"}}"#;
        std::fs::write(&path, metadata).unwrap();
        let mut manifest = super::super::Manifest {
            schema: 1,
            source_commit: "a".repeat(40),
            agnos_version: "20.8".into(),
            files: vec![],
        };
        assert!(package_stamp(dir.path(), &manifest).is_err());
        manifest.files.push(crate::package::Artifact {
            path: "build.json".into(),
            sha256: format!("{:x}", Sha256::digest(metadata)),
            executable: false,
        });
        let ts = package_stamp(dir.path(), &manifest).unwrap();
        assert_eq!(utc(ts as f64).unwrap(), "2026-12-15T01:59:04+00:00");
        let mut platform = mock("", &[ts as f64 + 10.]);
        apply_floor(ts, &mut platform).unwrap();
        assert!(platform.calls.is_empty());
        for bad in ["invalid", "1970-01-01T00:00:00Z"] {
            let bytes =
                serde_json::to_vec(&serde_json::json!({"openpilot":{"git_commit_date":bad}}))
                    .unwrap();
            std::fs::write(&path, &bytes).unwrap();
            assert!(package_stamp(dir.path(), &manifest).is_err());
            manifest.files[0].sha256 = format!("{:x}", Sha256::digest(&bytes));
            assert!(package_stamp(dir.path(), &manifest).is_err());
        }
    }

    #[test]
    fn original_floor_catchup_and_failure_scenarios() {
        const COMMIT: f64 = 1791158400.0;
        for now in [COMMIT, COMMIT + 1.0, COMMIT + 86400.0] {
            let mut p = mock("1791158400\n", &[now]);
            ensure(Path::new("checkout"), &mut p).unwrap();
            assert_eq!(p.calls.len(), 1);
            assert_eq!(
                p.calls[0],
                vec![
                    "git",
                    "-C",
                    "checkout",
                    "show",
                    "-s",
                    "--format=%ct",
                    "HEAD"
                ]
                .into_iter()
                .map(OsString::from)
                .collect::<Vec<_>>()
            );
        }
        let mut p = mock(
            "1791158400",
            &[COMMIT - 86400.0, COMMIT - 86400.0, COMMIT + 1.0],
        );
        ensure(Path::new("checkout"), &mut p).unwrap();
        assert_eq!(
            p.calls[1],
            vec!["sudo", "-n", "date", "-u", "-s", "@1791158401"]
                .into_iter()
                .map(OsString::from)
                .collect::<Vec<_>>()
        );
        assert!(p.messages.last().unwrap().contains("After correction:"));
        let mut p = mock("1791158400", &[COMMIT - 100.0, COMMIT + 100.0]);
        ensure(Path::new("checkout"), &mut p).unwrap();
        assert_eq!(p.calls.len(), 1);
        let mut p = mock("1791158400", &[COMMIT - 100.0; 3]);
        assert!(ensure(Path::new("checkout"), &mut p).is_err());
        assert_eq!(p.calls.len(), 2);
        for stamp in ["", "invalid", "-1", "0", "99999999999999999999999"] {
            let mut p = mock(stamp, &[]);
            assert!(ensure(Path::new("checkout"), &mut p).is_err());
            assert_eq!(p.calls.len(), 1);
        }
        for failure in [1, 2] {
            let mut p = mock("1791158400", &[COMMIT - 100.0; 2]);
            p.fail_at = Some(failure);
            assert!(ensure(Path::new("checkout"), &mut p).is_err());
            assert_eq!(p.calls.len(), failure);
        }
    }
}
