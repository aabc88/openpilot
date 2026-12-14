//! ssikssik Jetlink parking window. No permission survives stale or invalid
//! vehicle/control samples, even if the observer thread blocks.
use openpilot_cereal::{car_capnp::car_state, log_capnp::event};
use openpilot_messaging::{runtime::SubMaster, state::Options};
use std::{
    sync::{
        atomic::{AtomicU64, Ordering},
        Once,
    },
    thread,
    time::Duration,
};

const FRESH_NS: u64 = 250_000_000;
const DWELL_NS: u64 = 500_000_000;
static PARK_UNTIL: AtomicU64 = AtomicU64::new(0);

pub fn in_park() -> bool {
    let until = PARK_UNTIL.load(Ordering::Acquire);
    crate::now_ns() < until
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
    loop {
        sub.update(Duration::from_millis(50))
            .map_err(|e| e.to_string())?;
        PARK_UNTIL.store(sample(&sub, &mut window)?, Ordering::Release);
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
}
