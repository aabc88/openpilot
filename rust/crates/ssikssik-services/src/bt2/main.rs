//! C4-only migration. No arguments means inspection. Never reboot here.
mod guard;
mod images;
use images::{matches, previous, Target};
use openpilot_agnos::manifest::{self, Paths};
use openpilot_ssikssik::peripherals::{bt2_waiting, c4_variant, BT2_MARKER};
use openpilot_ssikssik_services::{command, Result};
use std::{
    fs::{self, File},
    io::Write,
    os::unix::fs::OpenOptionsExt,
    path::Path,
    time::Duration,
};

#[derive(PartialEq, Eq, Clone, Copy)]
enum Mode {
    Check,
    Install,
    Rollback,
    Auto,
}

fn active_slot() -> Result<u32> {
    if c4_variant(Path::new("/")).is_none() {
        return Err("콤마 4 AGNOS 20.8 전용".into());
    }
    let output = command(5, "abctl", &["--boot_slot"])?;
    match (
        output.status.success(),
        std::str::from_utf8(&output.stdout)?.trim(),
    ) {
        (true, "_a") => Ok(0),
        (true, "_b") => Ok(1),
        _ => Err("부팅 슬롯 확인 실패".into()),
    }
}
fn mark(path: &Path, value: &str) -> Result<()> {
    let dir = path.parent().ok_or("표시 경로 오류")?;
    let mut temp = tempfile::NamedTempFile::new_in(dir)?;
    writeln!(temp, "{value}")?;
    temp.as_file().sync_all()?;
    temp.persist(path)?;
    File::open(dir)?.sync_all()?;
    Ok(())
}
fn activate(
    mut recheck: impl FnMut() -> Result<()>,
    mut persist: impl FnMut() -> Result<()>,
    mut attempt: impl FnMut() -> Result<bool>,
) -> Result<()> {
    for attempt_no in 1..=5 {
        recheck()?;
        persist()?; // hold before every attempt, even on a failed boot
        println!("Switching boot slot {attempt_no}/5: 100");
        if attempt()? {
            return Ok(());
        }
        if attempt_no < 5 {
            std::thread::sleep(Duration::from_secs(1));
        }
    }
    Err("슬롯 전환 실패".into())
}
fn switch(mode: Mode) -> Result<()> {
    let repo = std::env::var_os("CARROT_REPO_LOCK_PATH")
        .unwrap_or_else(|| "/tmp/carrot_repo_update.lock".into());
    let lock = File::options()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .mode(0o600)
        .open(repo)?;
    lock.try_lock()?;
    let paths = Paths::default();
    let _update = manifest::acquire_lock(&paths)?;
    if mode == Mode::Auto && !bt2_waiting() {
        return Ok(());
    }
    let active = active_slot()?;
    let target = 1 - active;
    let (stock, parts) = images::manifests()?;
    let running = c4_variant(Path::new("/")).as_deref() == Some("20.8-ssikssik-bt2");
    let first = (mode != Mode::Check)
        .then(|| guard::check(active))
        .transpose()?;
    let recheck = || -> Result<()> {
        if Some(guard::check(active)?) != first {
            return Err("설치 중 차량 상태 변경 또는 CAN 수신".into());
        }
        Ok(())
    };
    if running {
        if !matches(&paths, active, &parts)? {
            return Err("현재 bt2 검증 실패".into());
        }
        if mode != Mode::Rollback {
            println!("현재 bt2 사용 중");
            return Ok(());
        }
    } else if mode == Mode::Rollback {
        return Err("bt2에서만 복귀할 수 있습니다".into());
    }
    let device = Target::verify(&paths, active, &stock, &parts)?;
    let source = previous(&paths, if running { target } else { active }, &stock)?;
    println!("현재 슬롯 {active}, 대상 {target}, 복귀 이미지 {source}");
    if mode == Mode::Check {
        return Ok(());
    }
    recheck()?;
    if mode == Mode::Rollback {
        if previous(&paths, target, &stock)? != source {
            return Err("복귀 이미지 변경".into());
        }
    } else if !matches(&paths, target, &parts)? {
        let cache = parts
            .iter()
            .map(|p| images::download(&paths, p))
            .collect::<Result<Vec<_>>>()?;
        recheck()?;
        if !command(10, "abctl", &["--set_unbootable", &target.to_string()])?
            .status
            .success()
        {
            return Err("비활성 슬롯 보호 실패".into());
        }
        for (part, cached) in parts.iter().zip(cache) {
            recheck()?;
            device.write(part, cached)?;
        }
        if !matches(&paths, target, &parts)? {
            return Err("기록 후 전체 이미지 검증 실패".into());
        }
    }
    recheck()?;
    images::manifests()?;
    for p in &parts {
        device.clear_marker(p)?;
    }
    let marker = Path::new(BT2_MARKER);
    activate(
        recheck,
        || {
            mark(
                marker,
                if mode == Mode::Rollback {
                    "rollback"
                } else {
                    "switching"
                },
            )
        },
        || {
            let out = command(10, "abctl", &["--set_active", &target.to_string()])?;
            let text = String::from_utf8_lossy(&[out.stdout, out.stderr].concat()).into_owned();
            Ok(out.status.success()
                && text.contains("lun as boot lun")
                && !text.contains("No such file or directory"))
        },
    )?;
    if mode != Mode::Rollback {
        mark(
            marker,
            &format!(
                "ready {}",
                fs::read_to_string("/proc/sys/kernel/random/boot_id")?.trim()
            ),
        )?;
    }
    println!("다음 재부팅 때 적용됩니다.");
    Ok(())
}
fn main() -> Result<()> {
    let mode = match std::env::args().skip(1).collect::<Vec<_>>().as_slice() {
        [] => Mode::Check,
        [arg] if arg == "--install" => Mode::Install,
        [arg] if arg == "--rollback" => Mode::Rollback,
        [arg] if arg == "--auto" => Mode::Auto,
        _ => return Err("ssikssik-bt2 [--install|--rollback|--auto]".into()),
    };
    if mode == Mode::Auto && !bt2_waiting() {
        return Ok(());
    }
    if mode != Mode::Check && !openpilot_ssikssik::peripherals::hardware_context() {
        return Err("분리 시험 환경에서는 OS를 변경할 수 없습니다".into());
    }
    match switch(mode) {
        Err(e) if mode == Mode::Auto => {
            eprintln!("bt2 자동 설치 보류 — {e}");
            Ok(())
        }
        other => other,
    }
}
#[test]
fn activation_cannot_bypass_guard_or_marker() {
    let dir = tempfile::tempdir().unwrap();
    let marker = dir.path().join("status");
    assert!(activate(|| Err("busy".into()), || panic!(), || panic!()).is_err());
    assert!(activate(|| Ok(()), || Err("disk".into()), || panic!()).is_err());
    activate(
        || Ok(()),
        || mark(&marker, "switching"),
        || {
            assert_eq!(fs::read_to_string(&marker)?, "switching\n");
            Ok(true)
        },
    )
    .unwrap();
}
