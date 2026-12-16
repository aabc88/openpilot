//! ssikssik Jetlink parking window. No permission survives stale or invalid
//! vehicle/control samples, even if the observer thread blocks.
use openpilot_cereal::{car_capnp::car_state, log_capnp::event};
use openpilot_messaging::{runtime::SubMaster, state::Options};
use std::{
    fs,
    io::Read,
    path::Path,
    sync::{
        atomic::{AtomicU64, Ordering},
        Once,
    },
    thread,
    time::Duration,
};

const FRESH_NS: u64 = 250_000_000;
const DWELL_NS: u64 = 500_000_000;
const REFRESH_NS: u64 = 150_000_000;

pub const SHM_ROOT: &str = "/dev/shm";
pub const PARK_FILE: &str = "ssikssik-jetlink-park";
pub const REQUEST_FILE: &str = "ssikssik-jetlink-request";
pub const DONE_FILE: &str = "ssikssik-jetlink-done";
pub const TTL_NS: u64 = 500_000_000;

static PARK_UNTIL: AtomicU64 = AtomicU64::new(0);

fn read_u64(path: &Path) -> u64 {
    let Ok(file) = fs::File::open(path) else {
        return 0;
    };
    let mut text = String::new();
    if file.take(64).read_to_string(&mut text).is_err() {
        return 0;
    }
    text.trim().parse::<u64>().unwrap_or(0)
}

fn write_u64(path: &Path, value: u64) -> bool {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let Some(parent) = path.parent() else {
        return false;
    };
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = parent.join(format!(".{name}.{}.{seq}.tmp", std::process::id()));
    if fs::write(&tmp, value.to_string()).is_err() {
        let _ = fs::remove_file(&tmp);
        return false;
    }
    if fs::rename(&tmp, path).is_err() {
        let _ = fs::remove_file(&tmp);
        return false;
    }
    true
}

pub fn publish_in(dir: &Path, stamp_ns: u64) -> bool {
    write_u64(&dir.join(PARK_FILE), stamp_ns)
}

pub fn publish(stamp_ns: u64) -> bool {
    if stamp_ns > 0 {
        PARK_UNTIL.store(stamp_ns.saturating_add(TTL_NS), Ordering::Release);
    } else {
        PARK_UNTIL.store(0, Ordering::Release);
    }
    publish_in(Path::new(SHM_ROOT), stamp_ns)
}

pub fn in_park_in(dir: &Path, now_ns: u64) -> bool {
    let stamp = read_u64(&dir.join(PARK_FILE));
    stamp > 0 && now_ns >= stamp && now_ns - stamp < TTL_NS
}

pub fn in_park() -> bool {
    let now = crate::now_ns();
    in_park_in(Path::new(SHM_ROOT), now) || now < PARK_UNTIL.load(Ordering::Acquire)
}

pub fn request_in(dir: &Path, now_ns: u64) -> Option<u64> {
    if !in_park_in(dir, now_ns) {
        return None;
    }
    let prev = read_u64(&dir.join(REQUEST_FILE)).max(read_u64(&dir.join(DONE_FILE)));
    let token = now_ns.max(prev.saturating_add(1));
    write_u64(&dir.join(REQUEST_FILE), token).then_some(token)
}

pub fn request() -> Option<u64> {
    let now = crate::now_ns();
    if !in_park() {
        return None;
    }
    let dir = Path::new(SHM_ROOT);
    let prev = read_u64(&dir.join(REQUEST_FILE)).max(read_u64(&dir.join(DONE_FILE)));
    let token = now.max(prev.saturating_add(1));
    write_u64(&dir.join(REQUEST_FILE), token).then_some(token)
}

pub fn pending_in(dir: &Path) -> u64 {
    let token = read_u64(&dir.join(REQUEST_FILE));
    if token > read_u64(&dir.join(DONE_FILE)) {
        token
    } else {
        0
    }
}

pub fn pending() -> u64 {
    pending_in(Path::new(SHM_ROOT))
}

pub fn complete_in(dir: &Path, token: u64) -> bool {
    if token == 0 {
        return false;
    }
    let path = dir.join(DONE_FILE);
    if token <= read_u64(&path) {
        return true;
    }
    write_u64(&path, token)
}

pub fn complete(token: u64) -> bool {
    complete_in(Path::new(SHM_ROOT), token)
}

pub fn servicing_in(dir: &Path, now_ns: u64) -> bool {
    in_park_in(dir, now_ns) && pending_in(dir) != 0
}

pub fn servicing() -> bool {
    in_park() && pending() != 0
}

pub fn decide(gear_park: bool, standstill: bool, v_ego: f32, engaged: bool) -> bool {
    gear_park && standstill && f64::from(v_ego).abs() < 0.1 && !engaged
}

#[derive(Default)]
struct Window {
    since: Option<u64>,
    until: u64,
}

impl Window {
    fn update(&mut self, now: u64, stamps: [u64; 3], stationary: bool) -> u64 {
        if !stationary
            || stamps
                .iter()
                .any(|&stamp| stamp == 0 || stamp > now || now - stamp >= FRESH_NS)
        {
            *self = Self::default();
            return 0;
        }
        if now >= self.until || self.since.is_some_and(|start| start > now) {
            self.since = Some(now);
        }
        // Use the oldest producer timestamp, never the time of receipt.
        self.until = stamps
            .into_iter()
            .min()
            .unwrap_or(0)
            .saturating_add(FRESH_NS);
        if self.since.is_some_and(|start| now - start >= DWELL_NS) {
            self.until
        } else {
            0
        }
    }
}

fn sample(sub: &SubMaster, window: &mut Window) -> Result<u64, String> {
    let topic = |name| sub.state.topic(name).map_err(|e| e.to_string());
    let car = topic("carState")?;
    let control = topic("carControl")?;
    let sd = topic("selfdriveState")?;
    let stamps = [car.log_mono_time, control.log_mono_time, sd.log_mono_time];
    let stationary = (|| {
        if !(car.valid && control.valid && sd.valid) {
            return None;
        }
        let event::CarState(Ok(car)) = car.event().ok()?.which().ok()? else {
            return None;
        };
        let event::CarControl(Ok(control)) = control.event().ok()?.which().ok()? else {
            return None;
        };
        let event::SelfdriveState(Ok(sd)) = sd.event().ok()?.which().ok()? else {
            return None;
        };
        let engaged = control.get_enabled()
            || control.get_lat_active()
            || control.get_long_active()
            || sd.get_enabled()
            || sd.get_active();
        Some(
            car.get_can_valid()
                && decide(
                    car.get_gear_shifter() == Ok(car_state::GearShifter::Park),
                    car.get_standstill(),
                    car.get_v_ego(),
                    engaged,
                ),
        )
    })()
    .unwrap_or(false);
    Ok(window.update(crate::now_ns(), stamps, stationary))
}

fn watch() -> Result<(), String> {
    let mut sub = SubMaster::for_runtime(
        &["carState", "carControl", "selfdriveState"],
        Options::default(),
    )
    .map_err(|e| e.to_string())?;
    let mut window = Window::default();
    let mut last_published: u64 = 0;
    loop {
        if let Err(error) = sub.update(Duration::from_millis(50)) {
            PARK_UNTIL.store(0, Ordering::Release);
            if last_published != 0 {
                publish_in(Path::new(SHM_ROOT), 0);
            }
            return Err(error.to_string());
        }
        let until = match sample(&sub, &mut window) {
            Ok(until) => until,
            Err(error) => {
                PARK_UNTIL.store(0, Ordering::Release);
                if last_published != 0 {
                    publish_in(Path::new(SHM_ROOT), 0);
                }
                return Err(error);
            }
        };
        PARK_UNTIL.store(until, Ordering::Release);
        let now = crate::now_ns().max(1);
        if until > 0 {
            if last_published == 0 || now.saturating_sub(last_published) >= REFRESH_NS {
                if publish_in(Path::new(SHM_ROOT), now) {
                    last_published = now;
                }
            }
        } else if last_published != 0 {
            publish_in(Path::new(SHM_ROOT), 0);
            last_published = 0;
        }
    }
}

/// Starts the watcher once for the process. A failure only leaves the pick
/// for the next time the comma is offroad, as before.
pub fn spawn() {
    static START: Once = Once::new();
    START.call_once(|| {
        let started = thread::Builder::new()
            .name("jetlink-park".into())
            .spawn(|| loop {
                if let Err(error) = watch() {
                    PARK_UNTIL.store(0, Ordering::Release);
                    eprintln!("jetlink park watcher: {error}");
                }
                thread::sleep(Duration::from_secs(2));
            });
        if let Err(error) = started {
            eprintln!("jetlink park watcher thread: {error}");
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_p_stopped_and_disengaged_counts() {
        assert!(decide(true, true, 0.0, false));
        assert!(!decide(false, true, 0.0, false), "D or N while stopped");
        assert!(!decide(true, false, 0.0, false), "not at standstill");
        assert!(!decide(true, true, 0.5, false), "still rolling");
        assert!(!decide(true, true, 0.0, true), "engaged");
    }

    #[test]
    fn every_input_must_stay_valid_through_dwell() {
        let mut window = Window::default();
        for tick in 1..=5 {
            let t = tick * 100_000_000;
            assert_eq!(window.update(t, [t; 3], true), 0);
        }
        let t = 600_000_000;
        assert_eq!(window.update(t, [t, t - 10, t], true), t - 10 + FRESH_NS);
        assert_eq!(window.update(t + 1, [t; 3], false), 0);
        assert_eq!(window.update(t + 2, [t; 3], true), 0);
        assert_eq!(window.update(t + DWELL_NS + 3, [t + DWELL_NS; 3], true), 0);
    }

    #[test]
    fn invalid_or_future_topics_restart_the_window() {
        let now = 1_000_000_000;
        for index in 0..3 {
            for bad in [0, now - FRESH_NS, now + 1] {
                let mut window = Window {
                    since: Some(1),
                    until: now + 1,
                };
                let mut stamps = [now; 3];
                stamps[index] = bad;
                assert_eq!(window.update(now, stamps, true), 0);
                assert_eq!(window.since, None);
            }
        }
        assert!(decide(true, true, 0.099, false));
        assert!(!decide(true, true, 0.1, false));
        assert!(!decide(true, true, f32::NAN, false));
    }

    #[test]
    fn shm_park_window_enforces_ttl_and_clears_on_zero_or_invalid() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let t0 = 10_000_000_000u64;

        assert!(!in_park_in(root, t0));
        assert!(publish_in(root, t0));
        assert!(in_park_in(root, t0));
        assert!(in_park_in(root, t0 + TTL_NS - 1));
        assert!(!in_park_in(root, t0 + TTL_NS));
        assert!(!in_park_in(root, t0 - 1), "future stamp fails closed");

        // Explicit zero immediately ends the park window.
        assert!(publish_in(root, 0));
        assert!(!in_park_in(root, t0));

        // Corrupt or non-numeric file fails closed.
        fs::write(root.join(PARK_FILE), "not-a-number").unwrap();
        assert!(!in_park_in(root, t0));
    }

    #[test]
    fn shm_request_pending_complete_preserve_monotonic_tokens_and_park_gate() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let t0 = 20_000_000_000u64;

        // Requests outside park are ignored.
        assert_eq!(request_in(root, t0), None);
        assert_eq!(pending_in(root), 0);
        assert!(!servicing_in(root, t0));

        assert!(publish_in(root, t0));
        let first = request_in(root, t0 + 100).unwrap();
        assert_eq!(first, t0 + 100);
        assert_eq!(pending_in(root), first);
        assert!(servicing_in(root, t0 + 100));

        // Rapid same-timestamp request still gets a strictly higher monotonic token.
        let second = request_in(root, t0 + 100).unwrap();
        assert!(second > first);
        assert_eq!(pending_in(root), second);
        assert!(servicing_in(root, t0 + 200));

        // Completing the older token must preserve the newer pending request.
        assert!(complete_in(root, first));
        assert_eq!(pending_in(root), second);
        assert!(servicing_in(root, t0 + 200));

        // Completing zero is a no-op; completing the newest token clears pending/servicing.
        assert!(!complete_in(root, 0));
        assert!(complete_in(root, second));
        assert_eq!(pending_in(root), 0);
        assert!(!servicing_in(root, t0 + 200));

        // A stale completion must never regress DONE backwards.
        assert!(complete_in(root, first));
        assert_eq!(pending_in(root), 0);

        // Leaving park or TTL expiry stops servicing even while a request token is pending.
        let third = request_in(root, t0 + 300).unwrap();
        assert!(third > second);
        assert!(servicing_in(root, t0 + 300));
        assert!(!servicing_in(root, t0 + TTL_NS), "TTL expired");
        assert!(publish_in(root, 0));
        assert!(!servicing_in(root, t0 + 300), "left park");
        assert_eq!(pending_in(root), third);

        // Missing/unwritable directory fails closed without panicking.
        let missing = root.join("nonexistent");
        assert!(!publish_in(&missing, t0));
        assert_eq!(request_in(&missing, t0), None);
        assert!(!complete_in(&missing, 1));
    }
}
