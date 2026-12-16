use super::Error;
use openpilot_can::{dbc::Dbc, parser::Parser, Frame, Packet};
use openpilot_cereal::{car_capnp::car_params, log_capnp::event};
use openpilot_logging::Value;
use openpilot_msgq::Subscriber;
use openpilot_params::Params;
use std::{path::Path, sync::Arc, time::Duration};

const TESLA_DAS_ROAD_ADDRESS: u32 = 605;
const TESLA_AUTOPILOT_PARTY_BUS: u8 = 2;
const TESLA_DAS_ROAD_TIMEOUT_NS: u64 = 1_000_000_000;
const TESLA_HW4_PERCEPTION_DBC: &str = "opendbc_repo/opendbc/dbc/tesla_modely_hw4_perception.dbc";
const TESLA_TRAFFIC_MESSAGE: &str = "APP_trafficControl";

fn boottime_ns() -> Result<u64, Error> {
    #[cfg(target_os = "linux")]
    let clock = rustix::time::ClockId::Boottime;
    #[cfg(not(target_os = "linux"))]
    let clock = rustix::time::ClockId::Monotonic;
    let time = rustix::time::clock_gettime(clock);
    u64::try_from(i128::from(time.tv_sec) * 1_000_000_000 + i128::from(time.tv_nsec))
        .map_err(|_| Error::Contract("boottime timestamp overflow"))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TrafficStatus {
    Valid,
    InvalidDlc,
    DecodeFailed,
    InvalidTrafficObservation,
    Stale,
}

impl TrafficStatus {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Valid => "valid",
            Self::InvalidDlc => "invalid_dlc",
            Self::DecodeFailed => "decode_failed",
            Self::InvalidTrafficObservation => "invalid_traffic_observation",
            Self::Stale => "stale",
        }
    }
}

fn is_valid_traffic_observation(control_type: f64, light_state: f64, distance: f64) -> bool {
    control_type == 3.0
        && [0.0, 1.0, 2.0, 3.0].contains(&light_state)
        && (0.0..=200.0).contains(&distance)
}

#[derive(Default)]
pub struct Tesla {
    brand_checked: bool,
    parser: Option<Parser>,
    subscriber: Option<Subscriber>,
    updated_at_ns: u64,
    traffic_status: Option<TrafficStatus>,
}

impl Tesla {
    fn build_parser(root: &Path, now_ns: u64) -> Result<Parser, Error> {
        let dbc = Dbc::load(&root.join(TESLA_HW4_PERCEPTION_DBC))?;
        let mut parser = Parser::new(Arc::new(dbc), TESLA_AUTOPILOT_PARTY_BUS, now_ns);
        parser.add(TESLA_TRAFFIC_MESSAGE, Some(f64::NAN), false, now_ns)?;
        Ok(parser)
    }

    #[cfg(test)]
    pub(crate) fn from_root(root: &Path, now_ns: u64) -> Result<Self, Error> {
        Ok(Self {
            brand_checked: true,
            parser: Some(Self::build_parser(root, now_ns)?),
            subscriber: None,
            updated_at_ns: 0,
            traffic_status: None,
        })
    }

    #[cfg(test)]
    pub(crate) fn status(&self) -> Option<TrafficStatus> {
        self.traffic_status
    }

    fn set_status(&mut self, status: TrafficStatus) {
        if self.traffic_status != Some(status) {
            if status == TrafficStatus::Valid {
                eprintln!("Tesla traffic data available");
            } else {
                eprintln!("Tesla traffic data unavailable: {}", status.as_str());
            }
            self.traffic_status = Some(status);
        }
    }

    pub(crate) fn ingest_packets(
        &mut self,
        packets: &[Packet],
        now_ns: u64,
    ) -> Result<Option<[(&'static str, Value); 2]>, Error> {
        if self.parser.is_none() {
            return Ok(None);
        }
        for packet in packets {
            let timestamp = packet.mono_time;
            if timestamp == 0
                || !now_ns
                    .checked_sub(timestamp)
                    .is_some_and(|age| age <= TESLA_DAS_ROAD_TIMEOUT_NS)
            {
                continue;
            }
            if timestamp < self.updated_at_ns {
                continue;
            }
            for frame in &packet.frames {
                if frame.address != TESLA_DAS_ROAD_ADDRESS
                    || frame.bus != TESLA_AUTOPILOT_PARTY_BUS
                {
                    continue;
                }
                self.updated_at_ns = timestamp;
                if !(6..=8).contains(&frame.data.len()) {
                    self.set_status(TrafficStatus::InvalidDlc);
                    continue;
                }
                let updated = {
                    let parser = self
                        .parser
                        .as_mut()
                        .ok_or(Error::Contract("Tesla CAN parser missing"))?;
                    parser.update(&[Packet {
                        mono_time: timestamp,
                        frames: vec![frame.clone()],
                    }])?
                };
                if !updated.contains(&TESLA_DAS_ROAD_ADDRESS) {
                    self.set_status(TrafficStatus::DecodeFailed);
                    continue;
                }
                let (control_type, light_state, distance) = {
                    let parser = self
                        .parser
                        .as_ref()
                        .ok_or(Error::Contract("Tesla CAN parser missing"))?;
                    (
                        parser.signal(TESLA_TRAFFIC_MESSAGE, "APP_tcControlType")?,
                        parser.signal(TESLA_TRAFFIC_MESSAGE, "APP_tcControlLightState")?,
                        parser.signal(TESLA_TRAFFIC_MESSAGE, "APP_tcControlDistance")?,
                    )
                };
                let status = if is_valid_traffic_observation(control_type, light_state, distance) {
                    TrafficStatus::Valid
                } else {
                    TrafficStatus::InvalidTrafficObservation
                };
                self.set_status(status);
            }
        }
        let fresh = self.updated_at_ns != 0
            && now_ns
                .checked_sub(self.updated_at_ns)
                .is_some_and(|age| age <= TESLA_DAS_ROAD_TIMEOUT_NS);
        if !fresh {
            self.set_status(TrafficStatus::Stale);
            return Ok(None);
        }
        if self.traffic_status != Some(TrafficStatus::Valid) {
            return Ok(None);
        }
        let parser = self
            .parser
            .as_ref()
            .ok_or(Error::Contract("Tesla CAN parser missing"))?;
        let distance = parser.signal(TESLA_TRAFFIC_MESSAGE, "APP_tcControlDistance")?;
        let color = parser.signal(TESLA_TRAFFIC_MESSAGE, "APP_tcControlLightState")?;
        let color = num_traits::ToPrimitive::to_i64(&color)
            .ok_or(Error::Contract("invalid Tesla traffic-light color"))?;
        Ok(Some([
            ("stopLineDist", Value::Float(distance)),
            ("trafficLightColor", Value::Integer(i128::from(color))),
        ]))
    }

    pub fn collect(
        &mut self,
        params: &Params,
        root: &Path,
    ) -> Result<Option<[(&'static str, Value); 2]>, Error> {
        if !self.brand_checked {
            let bytes = match params.get("CarParams") {
                Ok(Some(bytes)) if !bytes.is_empty() => bytes,
                Ok(_) | Err(openpilot_params::Error::Io(_)) => return Ok(None),
                Err(error) => return Err(error.into()),
            };
            let reader = capnp::serialize::read_message(bytes.as_slice(), Default::default())?;
            let car = reader.get_root::<car_params::Reader>()?;
            self.brand_checked = true;
            if car.get_brand()?.as_bytes() == b"tesla" {
                let parser = Self::build_parser(root, boottime_ns()?)?;
                let capacity = openpilot_messaging::services::lookup("can")
                    .ok_or(Error::Contract("CAN service missing"))?
                    .queue_size;
                self.subscriber = Some(Subscriber::for_runtime("can", false, capacity)?);
                self.parser = Some(parser);
            }
        }
        if self.parser.is_none() || self.subscriber.is_none() {
            return Ok(None);
        }
        let mut packets = Vec::new();
        if let Some(subscriber) = &mut self.subscriber {
            while let Some(bytes) = subscriber.receive(Duration::ZERO)? {
                let message =
                    capnp::serialize::read_message(bytes.as_slice(), Default::default())?;
                let event = message.get_root::<event::Reader>()?;
                let event::Can(frames) = event.which().map_err(capnp::Error::from)? else {
                    return Err(Error::Contract("unexpected CAN event"));
                };
                let mut selected = Vec::new();
                for frame in frames? {
                    if frame.get_address() == TESLA_DAS_ROAD_ADDRESS
                        && frame.get_src() == TESLA_AUTOPILOT_PARTY_BUS
                    {
                        selected.push(Frame {
                            address: TESLA_DAS_ROAD_ADDRESS,
                            bus: TESLA_AUTOPILOT_PARTY_BUS,
                            data: frame.get_dat()?.to_vec(),
                        });
                    }
                }
                if !selected.is_empty() {
                    packets.push(Packet {
                        mono_time: event.get_log_mono_time(),
                        frames: selected,
                    });
                }
            }
        }
        self.ingest_packets(&packets, boottime_ns()?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    const NOW: u64 = 10_000_000_000;

    fn repo_root() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..")
    }

    /// Encode raw Intel little-endian bytes for `BO_ 605 APP_trafficControl`:
    /// - `APP_tcControlType`       11|5@1+ (1,0) -> byte 1 bits 3..=7
    /// - `APP_tcControlDistance`   16|8@1+ (1,0) -> byte 2 bits 0..=7
    /// - `APP_tcControlLightState` 24|3@1+ (1,0) -> byte 3 bits 0..=2
    fn traffic_packet(
        control_type: u8,
        distance: u8,
        light_state: u8,
        bus: u8,
        timestamp: u64,
        dlc: usize,
    ) -> Packet {
        let mut raw = vec![0u8; 8];
        raw[1] = ((control_type & 0x1f) << 3) | 0x07; // also populate unrelated lower bits
        raw[2] = distance;
        raw[3] = (light_state & 0x07) | 0xf8; // populate upper bits 27..=31 to verify Intel 24|3@1+
        raw.resize(dlc, 0);
        Packet {
            mono_time: timestamp,
            frames: vec![Frame {
                address: TESLA_DAS_ROAD_ADDRESS,
                bus,
                data: raw,
            }],
        }
    }

    #[test]
    fn hw4_dbc_decodes_distance_scale_and_intel_endian_light_state_across_valid_dlcs() {
        let root = repo_root();
        for dlc in [6, 7, 8] {
            for light in 0u8..=3 {
                for distance in [0u8, 80, 200] {
                    let mut tesla = Tesla::from_root(&root, NOW).unwrap();
                    let packet = traffic_packet(3, distance, light, 2, NOW, dlc);
                    assert_eq!(packet.frames[0].data[2], distance);
                    let result = tesla.ingest_packets(&[packet], NOW).unwrap();
                    assert_eq!(
                        result,
                        Some([
                            ("stopLineDist", Value::Float(f64::from(distance))),
                            ("trafficLightColor", Value::Integer(i128::from(light))),
                        ])
                    );
                    assert_eq!(tesla.status(), Some(TrafficStatus::Valid));
                }
            }
        }
    }

    #[test]
    fn invalid_traffic_observation_immediately_invalidates_cached_color() {
        let root = repo_root();
        let invalid_cases = [
            (0u8, 80u8, 1u8),
            (2, 80, 1),
            (4, 80, 1),
            (31, 80, 1),
            (3, 80, 4),
            (3, 80, 5),
            (3, 80, 6),
            (3, 80, 7),
            (3, 201, 1),
            (3, 255, 1),
        ];
        for (control_type, distance, light_state) in invalid_cases {
            let mut tesla = Tesla::from_root(&root, NOW).unwrap();
            assert!(tesla
                .ingest_packets(&[traffic_packet(3, 80, 1, 2, NOW, 8)], NOW)
                .unwrap()
                .is_some());
            let next = traffic_packet(control_type, distance, light_state, 2, NOW + 1, 8);
            assert_eq!(tesla.ingest_packets(&[next], NOW + 1).unwrap(), None);
            assert_eq!(
                tesla.status(),
                Some(TrafficStatus::InvalidTrafficObservation)
            );
        }
    }

    #[test]
    fn short_or_unexpected_dlc_never_publishes_and_invalidates_cache() {
        let root = repo_root();
        for dlc in [0, 1, 3, 5, 9, 12] {
            let mut tesla = Tesla::from_root(&root, NOW).unwrap();
            assert!(tesla
                .ingest_packets(&[traffic_packet(3, 80, 1, 2, NOW, 8)], NOW)
                .unwrap()
                .is_some());
            let bad = traffic_packet(3, 80, 2, 2, NOW + 1, dlc);
            assert_eq!(tesla.ingest_packets(&[bad], NOW + 1).unwrap(), None);
            assert_eq!(tesla.status(), Some(TrafficStatus::InvalidDlc));
        }
    }

    #[test]
    fn other_buses_and_addresses_are_not_authoritative() {
        let root = repo_root();
        for bus in [0u8, 1, 0x82, 0xc2] {
            let mut tesla = Tesla::from_root(&root, NOW).unwrap();
            let packet = traffic_packet(3, 80, 1, bus, NOW, 8);
            assert_eq!(tesla.ingest_packets(&[packet], NOW).unwrap(), None);
            assert_eq!(tesla.status(), Some(TrafficStatus::Stale));
        }
        let mut tesla = Tesla::from_root(&root, NOW).unwrap();
        let mut wrong_addr = traffic_packet(3, 80, 1, 2, NOW, 8);
        wrong_addr.frames[0].address = 606;
        assert_eq!(tesla.ingest_packets(&[wrong_addr], NOW).unwrap(), None);
        assert_eq!(tesla.status(), Some(TrafficStatus::Stale));
    }

    #[test]
    fn stale_future_and_zero_timestamps_are_rejected_while_boundary_accepted() {
        let root = repo_root();
        for ts in [0u64, NOW + 1, NOW - TESLA_DAS_ROAD_TIMEOUT_NS - 1] {
            let mut tesla = Tesla::from_root(&root, NOW).unwrap();
            let packet = traffic_packet(3, 80, 1, 2, ts, 8);
            assert_eq!(tesla.ingest_packets(&[packet], NOW).unwrap(), None);
            assert_eq!(tesla.status(), Some(TrafficStatus::Stale));
        }
        let mut tesla = Tesla::from_root(&root, NOW).unwrap();
        let boundary = traffic_packet(3, 80, 1, 2, NOW - TESLA_DAS_ROAD_TIMEOUT_NS, 8);
        assert!(tesla.ingest_packets(&[boundary], NOW).unwrap().is_some());
    }

    #[test]
    fn monotonic_timestamp_guard_and_cache_expiry() {
        let root = repo_root();
        let mut tesla = Tesla::from_root(&root, NOW).unwrap();
        let red = traffic_packet(3, 80, 1, 2, NOW, 8);
        assert_eq!(
            tesla.ingest_packets(&[red], NOW).unwrap(),
            Some([
                ("stopLineDist", Value::Float(80.0)),
                ("trafficLightColor", Value::Integer(1)),
            ])
        );
        // Older green frame cannot overwrite newer red frame.
        let older_green = traffic_packet(3, 80, 2, 2, NOW - 1, 8);
        assert_eq!(
            tesla.ingest_packets(&[older_green], NOW).unwrap(),
            Some([
                ("stopLineDist", Value::Float(80.0)),
                ("trafficLightColor", Value::Integer(1)),
            ])
        );
        // Exact 1 s boundary remains valid.
        assert!(tesla
            .ingest_packets(&[], NOW + TESLA_DAS_ROAD_TIMEOUT_NS)
            .unwrap()
            .is_some());
        // Past 1 s expires.
        assert_eq!(
            tesla
                .ingest_packets(&[], NOW + TESLA_DAS_ROAD_TIMEOUT_NS + 1)
                .unwrap(),
            None
        );
        assert_eq!(tesla.status(), Some(TrafficStatus::Stale));
    }

    #[test]
    fn last_frame_in_same_timestamp_batch_controls_validity() {
        let root = repo_root();
        let mut tesla = Tesla::from_root(&root, NOW).unwrap();
        let batch = [
            traffic_packet(3, 80, 1, 2, NOW, 8),
            traffic_packet(0, 80, 1, 2, NOW, 8),
        ];
        assert_eq!(tesla.ingest_packets(&batch, NOW).unwrap(), None);
        assert_eq!(
            tesla.status(),
            Some(TrafficStatus::InvalidTrafficObservation)
        );
        let recovery = traffic_packet(3, 45, 2, 2, NOW, 8);
        assert_eq!(
            tesla.ingest_packets(&[recovery], NOW).unwrap(),
            Some([
                ("stopLineDist", Value::Float(45.0)),
                ("trafficLightColor", Value::Integer(2)),
            ])
        );
    }
}
