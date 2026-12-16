use crate::{
    clock::{self, Clock},
    timezone::{self, Internet, Services},
    wire, Error,
};
use openpilot_messaging::{
    runtime::{PubMaster, SubMaster},
    state::Options,
};
use std::{
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

#[derive(Default)]
pub struct State {
    pub last_timezone_attempt: u64,
    last_gps_stamp: u64,
}
impl State {
    fn accept_update(&mut self, gps: wire::Gps, now: u64) -> bool {
        if !gps.updated || gps.log_mono_time <= self.last_gps_stamp || gps.log_mono_time > now {
            return false;
        }
        // A loss notification also supersedes an older fix. A future packet
        // must not prevent the next correctly timestamped fix from being used.
        self.last_gps_stamp = gps.log_mono_time;
        gps.usable(now)
    }

    /// Called after clocks publication, preserving the original side-effect order.
    pub fn step(
        &mut self,
        gps: wire::Gps,
        host: &mut Host<'_>,
        stop: &AtomicBool,
    ) -> Result<bool, Error> {
        let usable = self.accept_update(gps, host.clock.monotonic()?);
        let priority = timezone::priority(&timezone::current(&mut host.services)?);
        if priority < timezone::priority("wifi") {
            let interval = if priority == 0 {
                30_000_000_000
            } else {
                300_000_000_000
            };
            let now = host.clock.monotonic()?;
            if now.saturating_sub(self.last_timezone_attempt) > interval {
                self.last_timezone_attempt = host.clock.monotonic()?;
                let zone = host
                    .internet
                    .lookup_until_stopped(host.services.paths, stop);
                if stop.load(Ordering::Relaxed) {
                    return Ok(false);
                }
                if let Some(zone) = zone {
                    timezone::apply(&zone, "wifi", &mut host.services)?;
                } else if usable && gps.usable(host.clock.monotonic()?) {
                    timezone::apply(
                        &timezone::from_gps(gps.longitude)?,
                        "gps",
                        &mut host.services,
                    )?;
                }
            }
        }
        // Timezone lookup may have outlasted the GPS freshness window.
        if !usable || !gps.usable(host.clock.monotonic()?) {
            return Ok(false);
        }
        let epoch = gps.epoch();
        let local = host.clock.local(epoch)?;
        let (minimum, maximum) = clock::bounds(host.clock, &host.services.paths.systemd)?;
        if local < minimum || local > maximum {
            return Ok(false);
        }
        crate::set_time(epoch, host.clock, &mut host.services)?;
        host.clock.sleep(Duration::from_secs(10), stop);
        Ok(true)
    }
}
pub struct Host<'a> {
    pub clock: &'a dyn Clock,
    pub services: Services<'a>,
    pub internet: &'a Internet,
}
pub fn run(host: &mut Host<'_>, cycles: Option<u64>, stop: &AtomicBool) -> Result<(), Error> {
    let service = if host.services.params.get_bool("UbloxAvailable")? {
        "gpsLocationExternal"
    } else {
        "gpsLocation"
    };
    let mut publisher = PubMaster::for_runtime(&["clocks"])?;
    let mut subscriber = SubMaster::for_runtime(&[service], Options::default())?;
    let mut state = State::default();
    let mut remaining = cycles;
    while !stop.load(Ordering::Relaxed) {
        subscriber.update(Duration::from_secs(1))?;
        if stop.load(Ordering::Relaxed) {
            break;
        }
        let monotonic = host.clock.monotonic()?;
        let valid = clock::valid(host.clock, &host.services.paths.systemd)?;
        let wall = host.clock.wall_nanos()?;
        publisher.send("clocks", &wire::clocks(wall, monotonic, valid))?;
        state.step(wire::gps(&subscriber.state, service)?, host, stop)?;
        if let Some(count) = &mut remaining {
            *count -= 1;
            if *count == 0 {
                break;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn loss_rejects_delayed_fixes_and_a_future_stamp_cannot_block_recovery() {
        let mut clock = State::default();
        let fix = |stamp, has_fix| wire::Gps {
            updated: true,
            log_mono_time: stamp,
            has_fix,
            longitude: 0.,
            unix_timestamp_millis: 1_800_000_000_000,
        };
        assert!(clock.accept_update(fix(10, true), 10));
        assert!(!clock.accept_update(fix(20, false), 20));
        for stamp in [10, 15, 20, 9999] {
            assert!(!clock.accept_update(fix(stamp, true), 21));
        }
        assert!(clock.accept_update(fix(22, true), 22));
    }
}
