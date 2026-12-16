//! Check physical logger order before replay sorts publisher timestamps.
use super::{event, Result};
use openpilot_cereal::log_capnp::sentinel::SentinelType;

#[derive(Default)]
pub(super) struct Route {
    init: Vec<u8>,
    record: usize,
    marker_time: u64,
    rotated: bool,
}

impl Route {
    pub(super) fn observe(
        &mut self,
        ev: event::Reader<'_>,
        wire: &[u8],
        last: bool,
        final_segment: bool,
    ) -> Result<()> {
        use SentinelType::*;
        let ns = ev.get_log_mono_time();
        match self.record {
            0 => {
                if last || !matches!(ev.which()?, event::InitData(_)) || !ev.get_valid() || ns == 0
                {
                    return Err("missing or invalid initial initData".into());
                }
                // Both logger implementations reuse one serialized header per route.
                if self.init.is_empty() {
                    self.init.extend_from_slice(wire);
                    self.marker_time = ns;
                } else if self.init != wire {
                    return Err("initData changed within route".into());
                }
            }
            1 => {
                if last {
                    return Err("missing segment body or end marker".into());
                }
                let first = !self.rotated;
                marker(ev, if first { StartOfRoute } else { StartOfSegment })?;
                // Rust rotates with the same timestamp for both boundary markers.
                if ns < self.marker_time || (!first && ns - self.marker_time > 1_000_000_000) {
                    return Err("reversed or discontinuous segment boundary".into());
                }
                self.marker_time = ns;
            }
            2 if last => return Err("missing segment body or end marker".into()),
            _ if last => {
                marker(
                    ev,
                    if final_segment {
                        EndOfRoute
                    } else {
                        EndOfSegment
                    },
                )?;
                if ns <= self.marker_time {
                    return Err("non-increasing segment end time".into());
                }
                self.marker_time = ns;
            }
            _ if matches!(ev.which()?, event::InitData(_) | event::Sentinel(_)) => {
                return Err("unexpected header or marker inside segment".into());
            }
            _ => {}
        }
        self.rotated |= last;
        self.record = if last { 0 } else { self.record + 1 };
        Ok(())
    }
}

fn marker(ev: event::Reader<'_>, expected: SentinelType) -> Result<()> {
    if let event::Sentinel(s) = ev.which()? {
        if ev.get_valid() && ev.get_log_mono_time() != 0 && s?.get_type()? == expected {
            return Ok(());
        }
    }
    Err(format!("missing or invalid {expected:?}").into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use capnp::{message::Builder, serialize};
    use SentinelType::*;

    fn feed(
        route: &mut Route,
        ns: u64,
        kind: Option<SentinelType>,
        last: bool,
        end: bool,
    ) -> Result<()> {
        let mut msg = Builder::new_default();
        let mut ev = msg.init_root::<event::Builder>();
        ev.set_log_mono_time(ns);
        ev.set_valid(ns != 0);
        match kind {
            Some(k) => ev.init_sentinel().set_type(k),
            None => {
                ev.init_init_data();
            }
        }
        route.observe(
            msg.get_root_as_reader()?,
            &serialize::write_message_to_words(&msg),
            last,
            end,
        )
    }

    fn body(r: &mut Route, ns: u64) {
        let mut msg = Builder::new_default();
        let mut ev = msg.init_root::<event::Builder>();
        ev.set_log_mono_time(ns);
        ev.init_car_state();
        r.observe(
            msg.get_root_as_reader().unwrap(),
            &serialize::write_message_to_words(&msg),
            false,
            false,
        )
        .unwrap();
    }

    fn first_segment(end: bool) -> Route {
        let mut route = Route::default();
        feed(&mut route, 1, None, false, end).unwrap();
        feed(&mut route, 2, Some(StartOfRoute), false, end).unwrap();
        body(&mut route, 2);
        route
    }

    fn next_segment() -> Route {
        let mut r = first_segment(false);
        feed(&mut r, 10, Some(EndOfSegment), true, false).unwrap();
        r
    }

    #[test]
    fn complete_and_rotated_routes() {
        feed(&mut first_segment(true), 3, Some(EndOfRoute), true, true).unwrap();
        for start in [10, 1_000_000_010] {
            let mut r = next_segment();
            feed(&mut r, 1, None, false, true).unwrap();
            feed(&mut r, start, Some(StartOfSegment), false, true).unwrap();
            body(&mut r, start);
            feed(&mut r, start + 1, Some(EndOfRoute), true, true).unwrap();
        }
    }

    #[test]
    fn rejects_empty_body() {
        let mut r = Route::default();
        feed(&mut r, 1, None, false, true).unwrap();
        feed(&mut r, 2, Some(StartOfRoute), false, true).unwrap();
        assert!(feed(&mut r, 3, Some(EndOfRoute), true, true).is_err());
    }

    #[test]
    fn rejects_incomplete_or_joined_routes() {
        let mut r = Route::default();
        feed(&mut r, 1, None, false, true).unwrap();
        assert!(feed(&mut r, 2, Some(StartOfSegment), false, true).is_err());
        assert!(feed(&mut first_segment(true), 3, Some(EndOfSegment), true, true).is_err());
        assert!(feed(&mut first_segment(false), 3, Some(EndOfRoute), true, false).is_err());
        assert!(feed(&mut next_segment(), 2, None, false, true).is_err());
        for item in [None, Some(StartOfRoute), Some(EndOfRoute)] {
            assert!(feed(&mut first_segment(true), 3, item, false, true).is_err());
        }
    }

    #[test]
    fn rejects_invalid_marker_clocks() {
        for start in [0, 9, 1_000_000_011] {
            let mut r = next_segment();
            feed(&mut r, 1, None, false, true).unwrap();
            assert!(feed(&mut r, start, Some(StartOfSegment), false, true).is_err());
        }
        assert!(feed(&mut first_segment(true), 1, Some(EndOfRoute), true, true).is_err());
    }
}
