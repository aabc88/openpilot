use super::{active_slot, Result};
use openpilot_cereal::log_capnp::{
    event,
    panda_state::{HarnessStatus, PandaType},
};
use openpilot_messaging::runtime::SubMaster;
use openpilot_ssikssik::peripherals::{Board, Snapshot};
use openpilot_ssikssik_services::nanos;
use std::{
    fs,
    path::Path,
    time::{Duration, Instant},
};

pub type Vehicle = Vec<(HarnessStatus, [u32; 3])>;

fn offroad(root: &Path) -> Result<()> {
    for (key, expected) in [("IsOffroad", b"1"), ("IsOnroad", b"0"), ("IsEngaged", b"0")] {
        if fs::read(root.join(key))? != expected {
            return Err("주차 상태 확인 실패".into());
        }
    }
    for key in ["DoShutdown", "DoReboot", "DoUninstall", "ForcePowerDown"] {
        match fs::read(root.join(key)) {
            Ok(v) if v == b"0" => (),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
            _ => return Err("종료 또는 재시작 예정".into()),
        }
    }
    Ok(())
}

pub fn check(active: u32) -> Result<Vehicle> {
    if active_slot()? != active {
        return Err("부팅 슬롯 변경".into());
    }
    let mut sm = SubMaster::for_runtime(
        &["deviceState", "pandaStates", "peripheralState"],
        Default::default(),
    )?;
    let start = Instant::now();
    let mut first = None;
    while start.elapsed() < Duration::from_secs(6) {
        sm.update(Duration::from_millis(250))?;
        let device = sm.state.topic("deviceState")?;
        let boards = sm.state.topic("pandaStates")?;
        let power = sm.state.topic("peripheralState")?;
        if !boards.updated || !device.seen || !power.seen {
            continue;
        }
        let (event::DeviceState(d), event::PandaStates(ps), event::PeripheralState(p)) = (
            device.event()?.which()?,
            boards.event()?.which()?,
            power.event()?.which()?,
        ) else {
            return Err("상태 메시지 오류".into());
        };
        let power_state = p?;
        let mut vehicle = Vehicle::new();
        let mut states = Vec::new();
        for panda in ps? {
            let harness = panda.get_harness_status()?;
            let rx = [
                panda.get_can_state0()?.get_total_rx_cnt(),
                panda.get_can_state1()?.get_total_rx_cnt(),
                panda.get_can_state2()?.get_total_rx_cnt(),
            ];
            vehicle.push((harness, rx));
            states.push(Board {
                known: panda.get_panda_type()? != PandaType::Unknown,
                harness: Some(harness != HarnessStatus::NotConnected),
                ignition_line: panda.get_ignition_line(),
                ignition_can: panda.get_ignition_can(),
                controls_allowed: panda.get_controls_allowed(),
                rx,
            });
        }
        let snap = Snapshot {
            now: nanos(),
            timestamps: [device, boards, power]
                .map(|t| (t.valid && t.seen && t.log_mono_time > 0).then_some(t.log_mono_time)),
            started: d?.get_started(),
            voltage_mv: (power_state.get_panda_type()? != PandaType::Unknown)
                .then_some(power_state.get_voltage()),
            boards: &states,
        };
        if !snap.eligible() {
            return Err("차량 전압, 시동 또는 최신 상태 확인 실패".into());
        }
        let (reference, stamp) =
            first.get_or_insert_with(|| (vehicle.clone(), boards.log_mono_time));
        if *reference != vehicle {
            return Err("하네스 변경 또는 CAN 수신".into());
        }
        if boards.log_mono_time.saturating_sub(*stamp) >= 1_000_000_000
            && start.elapsed() < Duration::from_secs(6)
        {
            offroad(Path::new("/data/params/d"))?;
            return Ok(vehicle);
        }
    }
    Err("판다 상태 확인 시간 초과".into())
}

#[test]
fn flags_must_be_explicit_and_no_restart_pending() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    for (k, v) in [("IsOffroad", "1"), ("IsOnroad", "0"), ("IsEngaged", "0")] {
        assert!(offroad(root).is_err());
        fs::write(root.join(k), v).unwrap();
    }
    assert!(offroad(root).is_ok());
    for k in ["DoReboot", "DoShutdown", "DoUninstall", "ForcePowerDown"] {
        fs::write(root.join(k), "1").unwrap();
        assert!(offroad(root).is_err());
        fs::write(root.join(k), "0").unwrap();
    }
}
