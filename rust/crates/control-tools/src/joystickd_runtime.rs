use crate::{joystickd::Controller, joystickd_wire as wire, Error};
use openpilot_logging::{
    log_site,
    producer::Factory,
    record::{Level, Record},
};
use openpilot_messaging::{
    runtime::{PubMaster, SubMaster},
    state::Options,
};
use openpilot_params::Params;
use std::{
    num::NonZeroU64,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    thread,
    time::{Duration, Instant},
};

// Repeated delivery must not renew a command. Keep the last accepted
// timestamp across invalid updates, but never accept a future time as a watermark.
#[derive(Default)]
struct JoystickClock {
    latest: u64,
    accepted: bool,
}

impl JoystickClock {
    fn current(&mut self, now: u64, stamp: u64, updated: bool, valid: bool) -> bool {
        if updated {
            self.accepted = valid && stamp > self.latest && stamp <= now;
            if self.accepted {
                self.latest = stamp;
            }
        }
        self.accepted
            && stamp == self.latest
            && now.checked_sub(stamp).is_some_and(|age| age <= 200_000_000)
    }
}

pub fn run(frames: Option<NonZeroU64>) -> Result<(), Error> {
    let stop = Arc::new(AtomicBool::new(false));
    signal_hook::flag::register(signal_hook::consts::SIGINT, Arc::clone(&stop))?;
    signal_hook::flag::register(signal_hook::consts::SIGTERM, Arc::clone(&stop))?;
    let params = Params::for_runtime()?;
    let mut logger = Factory::for_runtime()?.logger();
    logger.emit(
        log_site!(),
        Record::text(Level::Info, "joystickd is waiting for CarParams".into()),
    )?;
    let controller = loop {
        if stop.load(Ordering::Relaxed) {
            return Ok(());
        }
        let bytes = match params.get("CarParams") {
            Ok(bytes) => bytes,
            Err(openpilot_params::Error::Io(_)) => None,
            Err(error) => return Err(error.into()),
        };
        if let Some(bytes) = bytes.filter(|bytes| !bytes.is_empty()) {
            break Controller::new(wire::config(&bytes)?);
        }
        thread::sleep(Duration::from_millis(100));
    };
    let mut subscriber = SubMaster::for_runtime(
        &wire::TOPICS,
        Options {
            frequency: Some(100.0),
            ..Options::default()
        },
    )?;
    let mut publisher = PubMaster::for_runtime(&["carControl", "controlsState"])?;
    let period = Duration::from_millis(10);
    let mut deadline = None;
    let mut count = 0_u64;
    let mut clock = JoystickClock::default();
    while !stop.load(Ordering::Relaxed) {
        subscriber.update(Duration::ZERO)?;
        let mut input = wire::input(&subscriber.state)?;
        let topic = subscriber.state.topic("testJoystick")?;
        if !clock.current(
            timestamp()?,
            topic.log_mono_time,
            topic.updated,
            topic.valid,
        ) {
            input.joystick_frame = 0;
        }
        let command = controller.control(&input)?;
        publisher.send("carControl", &wire::control(&command, timestamp()?))?;
        publisher.send(
            "controlsState",
            &wire::controls(controller.curvature(&input)?, timestamp()?),
        )?;
        count = count.saturating_add(1);
        let next = deadline.unwrap_or_else(|| Instant::now() + period);
        if let Some(remaining) = next.checked_duration_since(Instant::now()) {
            thread::sleep(remaining);
        }
        deadline = Some(next + period);
        if frames.is_some_and(|limit| count >= limit.get()) {
            break;
        }
    }
    // Do not leave the last nonzero request in the subscriber on normal shutdown.
    publisher.send(
        "carControl",
        &wire::control(&Default::default(), timestamp()?),
    )?;
    Ok(())
}

fn timestamp() -> Result<u64, Error> {
    let now = rustix::time::clock_gettime(rustix::time::ClockId::Monotonic);
    u64::try_from(now.tv_sec)
        .ok()
        .and_then(|seconds| seconds.checked_mul(1_000_000_000))
        .and_then(|seconds| {
            u64::try_from(now.tv_nsec)
                .ok()
                .and_then(|nanos| seconds.checked_add(nanos))
        })
        .ok_or(Error::Contract("monotonic timestamp overflow"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn duplicate_invalid_and_out_of_order_events_do_not_renew_a_request() {
        let mut clock = JoystickClock::default();
        assert!(!clock.current(1, 0, true, true));
        assert!(clock.current(10, 10, true, true));
        assert!(clock.current(200_000_010, 10, false, true));
        assert!(!clock.current(200_000_011, 10, false, true));
        assert!(clock.current(300_000_000, 300_000_000, true, true));
        assert!(!clock.current(300_000_001, 300_000_000, true, true));
        assert!(!clock.current(300_000_002, 300_000_000, false, true));
        assert!(!clock.current(300_000_003, 299_999_999, true, true));
        assert!(!clock.current(300_000_004, u64::MAX, true, true));
        assert!(!clock.current(300_000_005, 300_000_005, true, false));
        assert!(clock.current(300_000_006, 300_000_006, true, true));
    }
}
