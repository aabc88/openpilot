//! Optional CCNC input. A repeated read of the same event never renews its age.
use crate::peripherals::{Marking, LANE_TOPIC};
use openpilot_cereal::log_capnp::event;
use openpilot_messaging::state::{State, Topic};

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Paint {
    pub kind: Option<&'static str>,
    pub color: Option<&'static str>,
    pub reset_ns: Option<u64>,
}

#[derive(Default)]
pub struct LaneReader {
    frame: Option<i64>,
    received: u64,
    last: [Marking; 2],
}

impl LaneReader {
    fn parse(topic: &Topic, received: u64) -> Option<[Marking; 2]> {
        if !topic.valid {
            return None;
        }
        let event::CustomReservedRawData2(bytes) = topic.event().ok()?.which().ok()? else {
            return None;
        };
        let bytes = bytes.ok()?;
        if bytes.len() > 4096 {
            return None;
        }
        Marking::packet(bytes, received)
    }

    pub fn read(&mut self, state: &State, now: u64) -> [Paint; 2] {
        let Some(topic) = state.topic(LANE_TOPIC).ok().filter(|topic| topic.seen) else {
            return Default::default();
        };
        if self.frame != Some(topic.receive_frame) {
            self.frame = Some(topic.receive_frame);
            self.received = (topic.receive_time * 1e9).round() as u64;
            self.last = Self::parse(topic, self.received).unwrap_or_default();
        }
        if now < self.received {
            return Default::default();
        }
        self.last.map(|line| {
            let [kind, color] = line.current(now);
            Paint {
                kind,
                color,
                reset_ns: line.reset_ns,
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn packet(bytes: &[u8], valid: bool) -> Vec<u8> {
        let mut msg = capnp::message::Builder::new_default();
        let mut event = msg.init_root::<event::Builder>();
        event.set_valid(valid);
        event.set_custom_reserved_raw_data2(bytes);
        capnp::serialize::write_message_to_words(&msg)
    }

    #[test]
    fn hda1_ccnc_only_and_recogniser_rates() {
        use crate::peripherals::{hda1_ccnc, lane_rate};
        let flags = (1 << 13) | (1 << 3);
        assert!(hda1_ccnc("hyundai", flags));
        assert!(!hda1_ccnc("hyundai", flags | 1));
        assert!(!hda1_ccnc("hyundai", 1 << 13));
        assert!(!hda1_ccnc("other", flags));
        let temp = tempfile::tempdir().unwrap();
        let params = openpilot_params::Params::open(temp.path(), "test").unwrap();
        for (value, expected) in [
            ("0", 0),
            ("1", 5),
            ("2", 10),
            ("3", 20),
            ("4", 0),
            ("bad", 0),
        ] {
            params
                .put("CcncLaneTypeDetection", value.as_bytes())
                .unwrap();
            assert_eq!(lane_rate(&params).unwrap(), expected);
        }
    }

    #[test]
    fn optional_input_expires_at_receipt_and_invalid_updates_replace_it() {
        let mut reader = LaneReader::default();
        let mut state = State::new(&[LANE_TOPIC], Default::default()).unwrap();
        let empty = [Paint::default(); 2];
        assert_eq!(reader.read(&state, 0), empty);
        let raw = br#"{"type":"ccncLaneMarking","version":1,"left":{"type":"dashed","typeAgeNs":300000000,"color":"yellow","colorAgeNs":0}}"#;
        state.update(1., &[packet(raw, true)]).unwrap();
        assert_eq!(reader.read(&state, 1_200_000_000)[0].kind, Some("dashed"));
        state.update(1.3, &[]).unwrap();
        let left = reader.read(&state, 1_300_000_000)[0];
        assert_eq!((left.kind, left.color), (None, Some("yellow")));
        assert_eq!(reader.read(&state, 1_500_000_001), empty);
        for bad in [packet(raw, false), packet(b"bad", true)] {
            state.update(2., &[packet(raw, true)]).unwrap();
            assert_eq!(reader.read(&state, 2_000_000_000)[0].color, Some("yellow"));
            state.update(2.01, &[bad]).unwrap();
            assert_eq!(reader.read(&state, 2_010_000_000), empty);
        }
    }
}
