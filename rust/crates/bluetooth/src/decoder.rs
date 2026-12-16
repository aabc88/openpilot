use crate::types::{Gestures, HoldSource, Mapping, Profile, Seconds, Token};
use crate::{clicks::Clicks, holds::Hold, types::Gesture};
use indexmap::IndexMap;
use std::collections::BTreeSet;

pub(crate) struct Point {
    pub x: i32,
    pub y: i32,
}

pub(crate) struct Touch {
    pub start: Point,
    pub last: Point,
}

pub struct Decoder {
    pub(crate) profile: Profile,
    pub(crate) x: i32,
    pub(crate) y: i32,
    pub(crate) touch: bool,
    pub(crate) track: Option<Touch>,
    pub(crate) started: Seconds,
    pub(crate) down: IndexMap<u16, Seconds>,
    pub(crate) pending_keys: Vec<(u16, Seconds)>,
    pub(crate) dropped: bool,
    pub(crate) clicks: Clicks,
    pub(crate) holds: IndexMap<HoldSource, Hold>,
    pub(crate) frame_open: bool,
    pub(crate) repeated: BTreeSet<Token>,
    pub(crate) fast: bool,
}

impl Decoder {
    pub fn new(
        profile: Profile,
        mapping: Mapping,
        learning: bool,
        gestures: Option<Gestures>,
    ) -> Self {
        Self {
            profile,
            x: 0,
            y: 0,
            touch: false,
            track: None,
            started: Seconds(0.0),
            down: IndexMap::new(),
            pending_keys: Vec::new(),
            dropped: false,
            clicks: Clicks::new(mapping, learning, gestures),
            holds: IndexMap::new(),
            frame_open: false,
            repeated: BTreeSet::new(),
            fast: gestures.is_some() && !learning,
        }
    }

    /// A token with neither a double nor a long gesture fires on press.
    pub(crate) fn immediate(&self, token: &Token) -> bool {
        self.fast
            && !self.clicks.assigned(token, Gesture::Double)
            && !self.clicks.assigned(token, Gesture::Long)
    }

    /// A key held at connect or config reload must be released before fast
    /// input, so a press that started before is never taken as a new one.
    pub fn synchronize_pressed(&mut self, keys: &BTreeSet<u16>, now: Seconds) {
        self.down = keys
            .iter()
            .filter(|key| !(256..352).contains(*key))
            .map(|key| (*key, now))
            .collect();
        self.touch = keys.contains(&330);
        self.dropped = !self.down.is_empty() || self.touch;
    }

    pub fn active_longs(&self) -> BTreeSet<Token> {
        self.holds
            .values()
            .filter(|hold| hold.last.is_some() && !hold.expired && !hold.cancelled)
            .map(|hold| hold.token.with_gesture(Gesture::Long))
            .collect()
    }

    pub fn repeated(&self) -> &BTreeSet<Token> {
        &self.repeated
    }

    pub fn cancel_holds(&mut self) {
        for hold in self.holds.values_mut() {
            hold.cancelled = true;
        }
    }

    pub fn flush(&mut self, now: Seconds) -> Vec<Token> {
        self.repeated.clear();
        if self.dropped || self.frame_open {
            return Vec::new();
        }
        let mut result = self.clicks.flush(now);
        for (source, hold) in &mut self.holds {
            let duration = now.0 - hold.started.0;
            let age = match source {
                HoldSource::Touch => now.0 - self.started.0,
                HoldSource::Key(_) => duration,
            };
            if !(0.0..=10.0).contains(&age) {
                hold.expired = true;
            }
            if hold.expired
                || hold.cancelled
                || duration < 0.7
                || !self.clicks.assigned(&hold.token, Gesture::Long)
            {
                continue;
            }
            let token = hold.token.with_gesture(Gesture::Long);
            let repeat = self
                .clicks
                .mapping
                .0
                .get(&token)
                .is_some_and(|action| action.repeats());
            if let Some(last) = hold.last {
                if !repeat || now.0 - last.0 < 0.5 {
                    continue;
                }
                self.repeated.insert(token.clone());
            }
            hold.last = Some(now);
            result.push(token);
        }
        result
    }

    pub(crate) fn key_token(&self, key: u16) -> Token {
        match (self.profile, key) {
            (Profile::YiserJ6, 115) => Token("1".to_owned()),
            (Profile::Generic | Profile::YiserJ6, _) => Token(format!("key:{key}")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Decoder;
    use crate::{
        types::Gestures, Action, Address, Config, Engine, Event, Mapping, Profile, Seconds, Token,
        VehicleSnapshot,
    };
    use std::collections::BTreeSet;

    fn mapping(entries: &[(&str, Action)]) -> Mapping {
        Mapping(
            entries
                .iter()
                .map(|(k, a)| (Token((*k).to_owned()), *a))
                .collect(),
        )
    }

    fn feed(d: &mut Decoder, kind: u16, code: u16, value: i32, at: f64) -> Vec<String> {
        d.feed(Event {
            kind,
            code,
            value,
            at: Seconds(at),
        })
        .into_iter()
        .map(|t| t.0)
        .collect()
    }

    fn blocked_feed(d: &mut Decoder, events: &[(u16, u16, i32)], at: f64) -> Vec<String> {
        let mut out = Vec::new();
        for &(kind, code, value) in events {
            out.extend(feed(d, kind, code, value, at));
            d.cancel_holds();
        }
        out
    }

    fn flush(d: &mut Decoder, at: f64) -> Vec<String> {
        d.flush(Seconds(at)).into_iter().map(|t| t.0).collect()
    }

    #[test]
    fn short_swipe_still_fires_while_holds_are_cancelled() {
        let m = mapping(&[("swipe:x+", Action::BlinkerLeft)]);
        let g = Some(Gestures {
            double: false,
            long: false,
        });
        let mut d = Decoder::new(Profile::Generic, m, false, g);
        assert!(
            blocked_feed(&mut d, &[(3, 0, 100), (3, 1, 500), (1, 330, 1), (0, 0, 0)], 1.0)
                .is_empty()
        );
        assert_eq!(
            blocked_feed(&mut d, &[(3, 0, 400), (0, 0, 0)], 1.1),
            ["swipe:x+"]
        );
        assert!(blocked_feed(&mut d, &[(1, 330, 0), (0, 0, 0)], 1.2).is_empty());
    }

    #[test]
    fn cancelled_holds_allow_short_presses_and_taps_but_never_long() {
        let m = mapping(&[
            ("key:115", Action::LaneLeft),
            ("key:115@long", Action::AccelCruise),
        ]);
        let mut d = Decoder::new(Profile::Generic, m, false, None);
        assert!(blocked_feed(&mut d, &[(1, 115, 1), (0, 0, 0)], 1.0).is_empty());
        assert_eq!(
            blocked_feed(&mut d, &[(1, 115, 0), (0, 0, 0)], 1.2),
            ["key:115"]
        );
        assert!(blocked_feed(&mut d, &[(1, 115, 1), (0, 0, 0)], 2.0).is_empty());
        assert!(flush(&mut d, 3.0).is_empty());
        assert!(d.active_longs().is_empty());
        assert!(blocked_feed(&mut d, &[(1, 115, 0), (0, 0, 0)], 3.0).is_empty());

        let touch_map = mapping(&[
            ("center", Action::PaddleDecel),
            ("center@long", Action::CarrotCruise),
            ("left", Action::BlinkerLeft),
            ("left@long", Action::LaneLeft),
        ]);
        let mut touch = Decoder::new(
            Profile::YiserJ6,
            touch_map,
            false,
            Some(Gestures {
                double: false,
                long: true,
            }),
        );
        assert!(
            blocked_feed(&mut touch, &[(3, 0, 300), (3, 1, 500), (1, 330, 1), (0, 0, 0)], 1.0)
                .is_empty()
        );
        assert_eq!(
            blocked_feed(&mut touch, &[(1, 330, 0), (0, 0, 0)], 1.2),
            ["center"]
        );
        assert!(
            blocked_feed(&mut touch, &[(3, 0, 300), (3, 1, 500), (1, 330, 1), (0, 0, 0)], 2.0)
                .is_empty()
        );
        assert!(blocked_feed(&mut touch, &[(3, 0, 500), (0, 0, 0)], 2.05).is_empty());
        assert_eq!(
            blocked_feed(&mut touch, &[(1, 330, 0), (0, 0, 0)], 2.2),
            ["left"]
        );
    }

    #[test]
    fn cancel_preserved_across_tap_to_swipe_blocks_long_swipe() {
        let m = mapping(&[
            ("center@long", Action::CarrotCruise),
            ("left@long", Action::LaneLeft),
        ]);
        let mut d = Decoder::new(Profile::YiserJ6, m, false, None);
        for &(kind, code, value) in &[(3, 0, 300), (3, 1, 500), (1, 330, 1), (0, 0, 0)] {
            assert!(feed(&mut d, kind, code, value, 1.0).is_empty());
        }
        d.cancel_holds();
        assert!(flush(&mut d, 1.8).is_empty());
        assert!(feed(&mut d, 3, 0, 600, 2.0).is_empty());
        assert!(feed(&mut d, 0, 0, 0, 2.0).is_empty());
        assert!(flush(&mut d, 3.0).is_empty());
        assert!(d.active_longs().is_empty());
        assert!(feed(&mut d, 1, 330, 0, 3.1).is_empty());
        assert!(feed(&mut d, 0, 0, 0, 3.1).is_empty());
    }

    #[test]
    fn cancel_stops_active_long_repeat_and_clears_active_longs() {
        let m = mapping(&[("key:115@long", Action::AccelCruise)]);
        let mut d = Decoder::new(Profile::Generic, m, false, None);
        assert!(feed(&mut d, 1, 115, 1, 1.0).is_empty());
        assert!(feed(&mut d, 0, 0, 0, 1.0).is_empty());
        assert_eq!(flush(&mut d, 1.8), ["key:115@long"]);
        assert_eq!(
            d.active_longs(),
            BTreeSet::from([Token("key:115@long".to_owned())])
        );
        d.cancel_holds();
        assert!(d.active_longs().is_empty());
        assert!(flush(&mut d, 2.5).is_empty());
        assert!(feed(&mut d, 1, 115, 0, 2.6).is_empty());
        assert!(feed(&mut d, 0, 0, 0, 2.6).is_empty());
    }

    #[test]
    fn engine_hold_blocked_allows_short_swipe_while_blocking_long() {
        let dir = tempfile::tempdir().unwrap();
        let mac = "AA:BB:CC:DD:EE:FF";
        let config = Config::parse(&format!(
            r#"{{"devices":{{"{mac}":{{"profile":"generic","enabled":true,"mapping":{{"swipe:x+":"blinkerLeft","key:115":"laneLeft","key:115@long":"accelCruise"}},"gestures":{{"double":false,"long":true}}}}}}}}"#
        ))
        .unwrap();
        let mut engine = Engine::new(dir.path(), config).unwrap();
        let address = Address::parse(mac).unwrap();
        engine
            .connect("/dev/input/event0", &address, &BTreeSet::new(), Seconds(1.0))
            .unwrap();
        // Parked (gear_drive = false) sets gates.hold_blocked = true.
        engine.update(VehicleSnapshot {
            device_alive: true,
            started: true,
            car_alive: true,
            car_valid: true,
            can_valid: true,
            controls_alive: true,
            enabled: false,
            brake: false,
            gas: false,
            gear_drive: false,
            physical_buttons: false,
            v_ego: 0.0,
        });
        assert!(engine.gates().hold_blocked);

        for (kind, code, value, at) in [
            (3, 0, 100, 1.0),
            (3, 1, 500, 1.0),
            (1, 330, 1, 1.0),
            (0, 0, 0, 1.0),
            (3, 0, 400, 1.1),
            (0, 0, 0, 1.1),
            (1, 330, 0, 1.2),
            (0, 0, 0, 1.2),
        ] {
            engine
                .event(
                    "/dev/input/event0",
                    Event {
                        kind,
                        code,
                        value,
                        at: Seconds(at),
                    },
                    Seconds(at),
                )
                .unwrap();
        }
        let blinker: serde_json::Value =
            serde_json::from_slice(&std::fs::read(dir.path().join("blinker.json")).unwrap())
                .unwrap();
        let events = blinker["events"].as_array().unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0]["action"], "blinkerLeft");

        // Long hold while parked must remain blocked.
        for (kind, code, value, at) in [(1, 115, 1, 2.0), (0, 0, 0, 2.0)] {
            engine
                .event(
                    "/dev/input/event0",
                    Event {
                        kind,
                        code,
                        value,
                        at: Seconds(at),
                    },
                    Seconds(at),
                )
                .unwrap();
        }
        engine
            .flush("/dev/input/event0", Seconds(3.0), Seconds(3.0))
            .unwrap();
        for (kind, code, value, at) in [(1, 115, 0, 3.0), (0, 0, 0, 3.0)] {
            engine
                .event(
                    "/dev/input/event0",
                    Event {
                        kind,
                        code,
                        value,
                        at: Seconds(at),
                    },
                    Seconds(at),
                )
                .unwrap();
        }
        let cruise: serde_json::Value =
            serde_json::from_slice(&std::fs::read(dir.path().join("cruise.json")).unwrap())
                .unwrap();
        assert!(cruise["events"].as_array().unwrap().is_empty());
    }
}
