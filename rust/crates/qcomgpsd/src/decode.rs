use crate::{dr, framing, measurement, poly, position, reader::Reader, reports::Position, Error};
use openpilot_cereal::log_capnp::event;
pub struct Publication {
    pub topic: &'static str,
    pub bytes: Vec<u8>,
    pub has_fix: bool,
}
pub struct Log<'a> {
    pub pending: u8,
    pub kind: u16,
    pub timestamp: u64,
    pub payload: &'a [u8],
}
impl<'a> Log<'a> {
    pub fn parse(bytes: &'a [u8]) -> Result<Self, Error> {
        let mut reader = Reader::new(bytes);
        let pending = reader.u8()?;
        let outer = reader.u16()?;
        let inner = reader.u16()?;
        let kind = reader.u16()?;
        let timestamp = reader.u64()?;
        if usize::from(outer) != bytes.len() - 3 || usize::from(inner) != bytes.len() - 3 {
            return Err(Error::Protocol("diagnostic log extent"));
        }
        Ok(Self {
            pending,
            kind,
            timestamp,
            payload: &bytes[15..],
        })
    }
    pub fn publication(&self, monotonic_ns: u64) -> Result<Option<Publication>, Error> {
        if !framing::LOG_TYPES.contains(&self.kind) {
            return Ok(None);
        }
        let mut message = capnp::message::Builder::new_default();
        let mut event = message.init_root::<event::Builder>();
        event.set_log_mono_time(monotonic_ns);
        event.set_valid(true);
        let (topic, has_fix) = if self.kind == 0x1476 {
            let data = Position::decode(self.payload)?;
            if data.u_pos_source != 2 || data.w_gps_week_number == u16::MAX {
                return Ok(None);
            }
            (
                "gpsLocation",
                position::fill(event.init_gps_location(), &data)?,
            )
        } else {
            let mut gnss = event.init_qcom_gnss();
            gnss.set_log_ts(self.timestamp);
            match self.kind {
                0x1477 => measurement::fill(gnss.init_measurement_report(), self.payload, true)?,
                0x1480 => measurement::fill(gnss.init_measurement_report(), self.payload, false)?,
                0x14de => dr::fill(gnss.init_dr_measurement_report(), self.payload)?,
                0x14e1 => poly::fill(gnss.init_dr_sv_poly(), self.payload)?,
                _ => return Err(Error::Protocol("unhandled selected log type")),
            }
            ("qcomGnss", false)
        };
        Ok(Some(Publication {
            topic,
            has_fix,
            bytes: capnp::serialize::write_message_to_words(&message),
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use openpilot_cereal::log_capnp::gps_location_data::SensorSource;

    fn make_log_bytes(kind: u16, payload: &[u8]) -> Vec<u8> {
        let extent = u16::try_from(12 + payload.len()).unwrap();
        let mut bytes = Vec::with_capacity(15 + payload.len());
        bytes.push(0);
        bytes.extend_from_slice(&extent.to_le_bytes());
        bytes.extend_from_slice(&extent.to_le_bytes());
        bytes.extend_from_slice(&kind.to_le_bytes());
        bytes.extend_from_slice(&0x1122_3344_5566_7788_u64.to_le_bytes());
        bytes.extend_from_slice(payload);
        bytes
    }

    fn make_position_payload(pos_source: u8, week: u16, fix_time_ms: u32, vdop: f32) -> Vec<u8> {
        let mut payload = vec![0_u8; Position::SIZE];
        payload[5] = pos_source;
        payload[23..25].copy_from_slice(&week.to_le_bytes());
        payload[25..29].copy_from_slice(&fix_time_ms.to_le_bytes());
        payload[244..248].copy_from_slice(&vdop.to_le_bytes());
        let decoded = Position::decode(&payload).unwrap();
        assert_eq!(decoded.u_pos_source, pos_source);
        assert_eq!(decoded.w_gps_week_number, week);
        assert_eq!(decoded.q_gps_fix_time_ms, fix_time_ms);
        assert_eq!(decoded.q_flt_vdop, vdop);
        payload
    }

    #[test]
    fn log_parse_rejects_truncated_and_mismatched_extents() {
        assert!(Log::parse(&[]).is_err());
        assert!(Log::parse(&[0; 14]).is_err());

        let valid = make_log_bytes(0x1476, &[1, 2, 3, 4]);
        let parsed = Log::parse(&valid).unwrap();
        assert_eq!(parsed.kind, 0x1476);
        assert_eq!(parsed.timestamp, 0x1122_3344_5566_7788);
        assert_eq!(parsed.payload, &[1, 2, 3, 4]);

        // Truncating payload makes outer/inner extent larger than remaining bytes.
        assert!(Log::parse(&valid[..valid.len() - 1]).is_err());

        let mut bad_outer = valid.clone();
        bad_outer[1] = bad_outer[1].wrapping_add(1);
        assert!(Log::parse(&bad_outer).is_err());

        let mut bad_inner = valid;
        bad_inner[3] = bad_inner[3].wrapping_sub(1);
        assert!(Log::parse(&bad_inner).is_err());
    }

    #[test]
    fn position_publication_filters_source_and_week_and_accepts_valid_fix() -> Result<(), Error> {
        for source in [0, 1, 3] {
            let raw = make_log_bytes(0x1476, &make_position_payload(source, 2200, 18_000, 1.5));
            assert!(Log::parse(&raw)?.publication(1_000)?.is_none());
        }

        let invalid_week = make_log_bytes(
            0x1476,
            &make_position_payload(2, u16::MAX, 18_000, 1.5),
        );
        assert!(Log::parse(&invalid_week)?.publication(1_000)?.is_none());

        let unselected = make_log_bytes(0x9999, &[0; 4]);
        assert!(Log::parse(&unselected)?.publication(1_000)?.is_none());

        let valid = make_log_bytes(0x1476, &make_position_payload(2, 2200, 18_000, 1.5));
        let publication = Log::parse(&valid)?
            .publication(9_000_000_000)?
            .expect("valid fix should publish");
        assert_eq!(publication.topic, "gpsLocation");
        assert!(publication.has_fix);

        let reader = capnp::serialize::read_message(
            publication.bytes.as_slice(),
            capnp::message::ReaderOptions::new(),
        )?;
        let decoded = reader.get_root::<event::Reader<'_>>()?;
        assert_eq!(decoded.get_log_mono_time(), 9_000_000_000);
        assert!(decoded.get_valid());
        let Ok(event::Which::GpsLocation(gps)) = decoded.which() else {
            panic!("expected gpsLocation event");
        };
        let gps = gps?;
        assert_eq!(gps.get_source().unwrap(), SensorSource::Qcomdiag);
        assert!(gps.get_has_fix());
        assert_eq!(gps.get_unix_timestamp_millis(), 1_646_524_800_000);

        let no_fix = make_log_bytes(0x1476, &make_position_payload(2, 2200, 19_000, 500.0));
        let publication = Log::parse(&no_fix)?
            .publication(10_000_000_000)?
            .expect("valid source/week with vdop=500 should publish has_fix=false");
        assert_eq!(publication.topic, "gpsLocation");
        assert!(!publication.has_fix);
        Ok(())
    }
}
