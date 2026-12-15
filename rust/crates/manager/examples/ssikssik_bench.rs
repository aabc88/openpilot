//! Read-only trial observer. No network connection or boot-file edits. The
//! independent one-shot return timer must be armed before starting the trial.
use openpilot_cereal::log_capnp::{device_state::ThermalStatus, event};
use openpilot_messaging::{
    runtime::SubMaster,
    state::{Options, Poll},
};
use serde_json::json;
use std::{
    collections::BTreeMap,
    error::Error,
    fs::{self, File, OpenOptions},
    io::Write,
    os::unix::fs::OpenOptionsExt,
    time::{Duration, Instant},
};

type Result<T> = std::result::Result<T, Box<dyn Error>>;
type Pids = BTreeMap<String, i32>;
const IDLE: &[&str] = &[
    "logmessaged",
    "timed",
    "deleter",
    "tombstoned",
    "statsd",
    "ssikssik_man",
    "ssikssik_navi",
    "ssikssik_bluetooth",
    "cweb_push",
    "ui",
    "hardwared",
];
const BLOCKED: &[&str] = &[
    "pandad",
    "_pandad",
    "obdd",
    "card",
    "ssikssik_bt2",
    "jetlinkd",
];
const LOAD: &[&str] = &[
    "roadCameraState",
    "wideRoadCameraState",
    "driverCameraState",
    "modelV2",
    "driverStateV2",
    "driverMonitoringState",
    "radarState",
    "longitudinalPlan",
    "lateralPlan",
    "carControl",
    "livePose",
    "liveCalibration",
    "liveParameters",
    "accelerometer",
    "gyroscope",
];
const OPTIONAL: &[&str] = &[
    "gpsLocation",
    "gpsLocationExternal",
    "roadEncodeIdx",
    "qRoadEncodeIdx",
];

fn save(file: &mut File, record: serde_json::Value) -> Result<()> {
    writeln!(file, "{record}")?;
    file.sync_data()?;
    Ok(())
}

#[derive(Default)]
struct Window {
    stable: Option<(Duration, Pids)>,
    ready: bool,
}
impl Window {
    fn inspect(&mut self, elapsed: Duration, pids: Pids, ok: bool) -> Result<bool> {
        if pids.keys().any(|name| BLOCKED.contains(&name.as_str())) {
            return Err("unexpected hardware worker".into());
        }
        if !ok || pids.is_empty() {
            if self.ready {
                return Err("service or heartbeat lost".into());
            }
            self.stable = None;
        } else if self.stable.as_ref().is_none_or(|(_, prior)| *prior != pids) {
            if self.ready {
                return Err("worker restarted".into());
            }
            self.stable = Some((elapsed, pids));
        }
        let span = self
            .stable
            .as_ref()
            .map_or(Duration::ZERO, |(t, _)| elapsed.saturating_sub(*t));
        self.ready |= span.as_secs() >= 5;
        if span.as_secs() >= 30 {
            return Ok(true);
        }
        if elapsed.as_secs() >= 90 {
            return Err("startup deadline".into());
        }
        Ok(false)
    }
}

fn read_number(path: &str) -> Option<u64> {
    fs::read_to_string(path).ok()?.trim().parse().ok()
}

#[derive(Default)]
struct Measurements {
    last_id: BTreeMap<String, u32>,
    missed: BTreeMap<String, u64>,
    max_imu_offset_ns: BTreeMap<String, u64>,
    fixes: BTreeMap<String, u64>,
}

impl Measurements {
    fn frame(&mut self, name: &str, id: u32) -> Result<()> {
        if let Some(last) = self.last_id.insert(name.into(), id) {
            let delta = id.wrapping_sub(last);
            if delta == 0 || delta > i32::MAX as u32 {
                return Err("frame repeated or reversed".into());
            }
            *self.missed.entry(name.into()).or_default() += u64::from(delta - 1);
        }
        Ok(())
    }
}

fn observe(report: &mut File, load: bool) -> Result<()> {
    let mut names = vec!["managerState", "deviceState", "pandaStates", "sendcan"];
    if load {
        names.extend(LOAD);
        names.extend(OPTIONAL);
    } else {
        names.push("carControl");
    }
    let mut sm = SubMaster::for_runtime(
        &names,
        Options {
            poll: Poll::Many(names.iter().map(|s| s.to_string()).collect()),
            ..Options::default()
        },
    )?;
    let start = Instant::now();
    let mut window = Window::default();
    let mut metrics = Measurements::default();
    let mut counts = BTreeMap::<String, u64>::new();
    let mut last = BTreeMap::<String, u64>::new();
    let mut gaps = BTreeMap::<String, u64>::new();
    let mut next = Duration::ZERO;
    let mut previous_cpu: Option<(u64, u64)> = None;
    loop {
        sm.update(Duration::from_millis(200))?;
        let elapsed = start.elapsed();
        for topic in sm.state.topics().iter().filter(|t| t.updated) {
            let name = topic.service.name;
            if matches!(name, "pandaStates" | "sendcan") {
                return Err("unexpected board traffic".into());
            }
            if let event::CarControl(cc) = topic.event()?.which()? {
                let cc = cc?;
                if cc.get_enabled() || cc.get_lat_active() || cc.get_long_active() {
                    return Err("active control in passive trial".into());
                }
            }
            if topic.valid {
                match topic.event()?.which()? {
                    event::Accelerometer(s) | event::Gyroscope(s) => {
                        let timestamp = u64::try_from(s?.get_timestamp())?;
                        if timestamp == 0 {
                            return Err("missing IMU timestamp".into());
                        }
                        let peak = metrics.max_imu_offset_ns.entry(name.into()).or_default();
                        *peak = (*peak).max(timestamp.abs_diff(topic.log_mono_time));
                    }
                    event::GpsLocation(g) | event::GpsLocationExternal(g) => {
                        *metrics.fixes.entry(name.into()).or_default() +=
                            u64::from(g?.get_has_fix());
                    }
                    event::RoadCameraState(f)
                    | event::WideRoadCameraState(f)
                    | event::DriverCameraState(f) => {
                        metrics.frame(name, f?.get_frame_id())?;
                    }
                    event::RoadEncodeIdx(f) | event::QRoadEncodeIdx(f) => {
                        metrics.frame(name, f?.get_encode_id())?;
                    }
                    _ => (),
                }
                *counts.entry(name.to_owned()).or_default() += 1;
                if let Some(previous) = last.insert(name.to_owned(), topic.log_mono_time) {
                    let gap = topic
                        .log_mono_time
                        .checked_sub(previous)
                        .ok_or("clock reversal")?;
                    let peak = gaps.entry(name.to_owned()).or_default();
                    *peak = (*peak).max(gap);
                }
            }
        }
        if elapsed < next {
            continue;
        }
        next = elapsed + Duration::from_secs(1);
        let now = rustix::time::clock_gettime(rustix::time::ClockId::Monotonic);
        let ns = now.tv_sec as u64 * 1_000_000_000 + now.tv_nsec as u64;
        let fresh = |name: &str, limit: u64| {
            sm.state.topic(name).is_ok_and(|t| {
                t.seen
                    && t.valid
                    && ns
                        .checked_sub(t.log_mono_time)
                        .is_some_and(|age| age <= limit)
            })
        };
        let event::ManagerState(manager) = sm.state.topic("managerState")?.event()?.which()? else {
            unreachable!()
        };
        let event::DeviceState(device) = sm.state.topic("deviceState")?.event()?.which()? else {
            unreachable!()
        };
        let (m, d) = (manager?, device?);
        if m.get_reboot_required() || (!load && d.get_started()) {
            return Err("unexpected transition".into());
        }
        let mut pids = Pids::new();
        let mut ok = fresh("managerState", 2_000_000_000) && fresh("deviceState", 3_000_000_000);
        for worker in m.get_processes()?.iter() {
            let name = worker.get_name()?.to_str()?;
            if worker.get_running() {
                let pid = worker.get_pid();
                if pid <= 1 || pids.insert(name.into(), pid).is_some() {
                    return Err("invalid worker identity".into());
                }
            } else if worker.get_should_be_running() {
                ok = false;
            }
        }
        ok &= if load {
            d.get_started() && LOAD.iter().all(|name| fresh(name, 1_000_000_000))
        } else {
            pids.len() == IDLE.len() && IDLE.iter().all(|name| pids.contains_key(*name))
        };
        let temp = d
            .get_cpu_temp_c()?
            .iter()
            .filter(|v| v.is_finite())
            .reduce(f32::max);
        let cpu = fs::read_to_string("/proc/stat").ok().and_then(|text| {
            let values: Vec<_> = text
                .lines()
                .next()?
                .split_whitespace()
                .skip(1)
                .take(8)
                .map(str::parse::<u64>)
                .collect::<std::result::Result<_, _>>()
                .ok()?;
            let total: u64 = values.iter().sum();
            let idle = values.get(3)? + values.get(4)?;
            let (prev, prev_idle) = previous_cpu.replace((total, idle))?;
            let ticks = total.checked_sub(prev)?;
            let busy = ticks.checked_sub(idle.checked_sub(prev_idle)?)?;
            (ticks > 0).then(|| 100. * busy as f64 / ticks as f64)
        });
        let brightness = read_number("/sys/class/backlight/panel0-backlight/actual_brightness");
        let frames = fs::read_to_string("/sys/kernel/debug/dri/0/crtc109/status")
            .ok()
            .and_then(|s| {
                s.lines()
                    .find(|line| line.contains("total_framecount:"))?
                    .split_whitespace()
                    .last()?
                    .parse::<u64>()
                    .ok()
            });
        let rss_kb: u64 = pids
            .values()
            .filter_map(|pid| {
                let status = fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
                status
                    .lines()
                    .find(|l| l.starts_with("VmRSS:"))?
                    .split_whitespace()
                    .nth(1)?
                    .parse::<u64>()
                    .ok()
            })
            .sum();
        save(
            report,
            json!({"ms":elapsed.as_millis(),"pids":pids,"ready":ok,"valid_samples":counts,
            "unobserved_frames":metrics.missed,"gps_fixes":metrics.fixes,"max_imu_offset_ns":metrics.max_imu_offset_ns,
            "max_gap_ns":gaps,"rss_kb":rss_kb,"cpu_percent":cpu,"max_cpu_c":temp,"brightness":brightness,"panel_frames":frames}),
        )?;
        if d.get_thermal_status()? != ThermalStatus::Green || temp.is_some_and(|v| v >= 75.) {
            return Err("thermal stop".into());
        }
        if window.inspect(elapsed, pids, ok)? {
            return Ok(());
        }
    }
}

fn main() -> Result<()> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let [mode, output] = args.as_slice() else {
        return Err("expected --idle or --load and new report path".into());
    };
    if !matches!(mode.as_str(), "--idle" | "--load")
        || std::env::var("NOBOARD").as_deref() != Ok("1")
    {
        return Err("requires isolated NOBOARD trial".into());
    }
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(output)?;
    let boot = fs::read_to_string("/proc/sys/kernel/random/boot_id")?;
    save(&mut file, json!({"boot":boot.trim(),"mode":mode}))?;
    let result = observe(&mut file, mode == "--load");
    save(
        &mut file,
        json!({"completed":result.is_ok(),"error":result.as_ref().err().map(|e|e.to_string())}),
    )?;
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn frame_gaps_are_per_stream_and_wrap_is_not_a_drop() {
        let mut m = Measurements::default();
        m.frame("road", u32::MAX).unwrap();
        m.frame("road", 0).unwrap();
        m.frame("encoder", 42).unwrap();
        m.frame("encoder", 45).unwrap();
        assert_eq!(m.missed["road"], 0);
        assert_eq!(m.missed["encoder"], 2);
        assert!(m.frame("encoder", 45).is_err());
        assert!(m.frame("road", u32::MAX).is_err());
    }
    #[test]
    fn startup_deadline_loss_restart_and_forbidden_process_fail_closed() {
        let pids = Pids::from([("ui".into(), 42)]);
        for (name, pid, ok) in [("ui", 42, false), ("ui", 43, true), ("card", 42, true)] {
            let mut w = Window::default();
            assert!(!w.inspect(Duration::ZERO, pids.clone(), true).unwrap());
            assert!(!w
                .inspect(Duration::from_secs(5), pids.clone(), true)
                .unwrap());
            assert!(w
                .inspect(Duration::from_secs(6), Pids::from([(name.into(), pid)]), ok)
                .is_err());
        }
        assert!(Window::default()
            .inspect(Duration::from_secs(90), Pids::new(), false)
            .is_err());
        let mut w = Window::default();
        for i in 0..=30 {
            assert_eq!(
                w.inspect(Duration::from_secs(i), pids.clone(), true)
                    .unwrap(),
                i == 30
            );
        }
    }

    #[test]
    fn idle_and_load_topics_are_in_the_runtime_schema() {
        for load in [false, true] {
            let mut names = vec!["managerState", "deviceState", "pandaStates", "sendcan"];
            if load {
                names.extend(LOAD);
                names.extend(OPTIONAL);
            }
            SubMaster::detached(
                &names,
                Options {
                    poll: Poll::Many(names.iter().map(|s| s.to_string()).collect()),
                    ..Options::default()
                },
            )
            .unwrap();
        }
    }

    #[test]
    fn incomplete_report_does_not_claim_success() {
        let tmp = tempfile::NamedTempFile::new().unwrap();
        save(&mut tmp.reopen().unwrap(), json!({"ms":1000})).unwrap();
        let text = fs::read_to_string(tmp.path()).unwrap();
        assert_eq!(text, "{\"ms\":1000}\n");
    }
}
