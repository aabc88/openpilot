use crate::Error;
use openpilot_cereal::log_capnp::event;
use openpilot_messaging::state::State;

#[derive(Clone, Copy, Debug, Default, serde::Deserialize)]
pub struct Gps {
    pub updated: bool,
    pub log_mono_time: u64,
    pub has_fix: bool,
    pub longitude: f64,
    pub unix_timestamp_millis: i64,
}
impl Gps {
    pub fn usable(&self, now: u64) -> bool {
        // Leave room for a positive UTC offset at the end of year 9999.
        // clock::bounds applies the system's narrower limits to local time.
        const LAST_UTC_DAY_MS: i64 = 253_402_214_400_000;
        self.updated
            && self.has_fix
            && self.log_mono_time != 0
            && now
                .checked_sub(self.log_mono_time)
                .is_some_and(|age| age <= 2_000_000_000)
            && (-180.0..=180.0).contains(&self.longitude)
            && (1..LAST_UTC_DAY_MS).contains(&self.unix_timestamp_millis)
    }
    pub fn epoch(&self) -> f64 {
        // Matches the source's float conversion before division, including large i64 rounding.
        self.unix_timestamp_millis as f64 / 1000.0
    }
}
pub fn gps(state: &State, service: &str) -> Result<Gps, Error> {
    let topic = state.topic(service)?;
    let event = topic.event()?;
    let gps = match event
        .which()
        .map_err(|_| Error::Contract("invalid GPS event"))?
    {
        event::Which::GpsLocation(gps) | event::Which::GpsLocationExternal(gps) => gps?,
        _ => return Err(Error::Contract("unexpected GPS event")),
    };
    Ok(Gps {
        updated: topic.updated,
        log_mono_time: event.get_log_mono_time(),
        has_fix: event.get_valid() && gps.get_has_fix(),
        longitude: gps.get_longitude(),
        unix_timestamp_millis: gps.get_unix_timestamp_millis(),
    })
}
pub fn clocks(wall: u64, monotonic: u64, valid: bool) -> Vec<u8> {
    let mut message = capnp::message::Builder::new_default();
    let mut event = message.init_root::<event::Builder>();
    event.set_log_mono_time(monotonic);
    event.set_valid(valid);
    event.init_clocks().set_wall_time_nanos(wall);
    capnp::serialize::write_message_to_words(&message)
}

#[cfg(test)]
mod tests {
    use super::*;
    use openpilot_messaging::state::Options;

    #[test]
    fn fix_must_be_valid_and_recent_at_the_time_of_use() {
        let now = 10_000_000_000;
        let mut gps = Gps {
            updated: true,
            has_fix: true,
            log_mono_time: now,
            unix_timestamp_millis: 1_800_000_000_000,
            ..Gps::default()
        };
        assert!(gps.usable(now));
        assert!(gps.usable(now + 2_000_000_000));
        assert!(!gps.usable(now + 2_000_000_001));
        assert!(!gps.usable(now - 1));
        gps.longitude = f64::NAN;
        assert!(!gps.usable(now));
        gps.longitude = 0.;
        gps.unix_timestamp_millis = i64::MAX;
        assert!(!gps.usable(now));
    }

    #[test]
    fn invalid_packet_ignores_a_lingering_fix_bit_on_both_receivers() -> Result<(), Error> {
        for service in ["gpsLocation", "gpsLocationExternal"] {
            let mut state = State::new(&[service], Options::default())?;
            for (second, valid) in [(1_u64, true), (2, false), (3, true)] {
                let mut msg = capnp::message::Builder::new_default();
                let mut ev = msg.init_root::<event::Builder>();
                ev.set_valid(valid);
                let ns = second * 1_000_000_000;
                ev.set_log_mono_time(ns);
                let mut fix = if service == "gpsLocation" {
                    ev.init_gps_location()
                } else {
                    ev.init_gps_location_external()
                };
                fix.set_has_fix(true);
                fix.set_unix_timestamp_millis(1_800_000_000_000);
                state.update(
                    second as f64,
                    &[capnp::serialize::write_message_to_words(&msg)],
                )?;
                assert_eq!(gps(&state, service)?.usable(ns), valid);
            }
        }
        Ok(())
    }
}
