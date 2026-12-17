//! CVS1/CVB1 display fields from `carrot/realtime/compact_state.py`.
use super::{compact_schema::SERVICES, value};
use crate::Error;
pub fn services() -> impl Iterator<Item = &'static str> {
    SERVICES.iter().map(|(name, _, _)| *name)
}
/// Encodes one original CVS1 frame.
///
/// # Errors
/// Returns Cereal or source packing failures.
pub fn encode(service: &str, bytes: &[u8], sequence: u16) -> Result<Vec<u8>, Error> {
    let schema = schema(service)?;
    let message = value::message(bytes)?;
    let value = value::service(&message, service)?;
    encoded(schema, value, sequence)
}

/// Encodes a borrowed service using the original field schema.
///
/// # Errors
/// Returns unknown-service or source packing failures.
pub fn encode_reader(
    service: &str,
    value: capnp::dynamic_value::Reader<'_>,
    sequence: u16,
) -> Result<Vec<u8>, Error> {
    encoded(schema(service)?, value, sequence)
}

type Schema = (&'static str, u8, &'static [super::compact_fields::Field]);

fn schema(service: &str) -> Result<&'static Schema, Error> {
    SERVICES
        .iter()
        .find(|(name, _, _)| *name == service)
        .ok_or_else(|| Error::Source("unknown compact service".into()))
}

fn encoded(
    schema: &Schema,
    value: capnp::dynamic_value::Reader<'_>,
    sequence: u16,
) -> Result<Vec<u8>, Error> {
    let (_, id, schema) = schema;
    let mut out = Vec::new();
    out.extend(b"CVS1");
    out.extend([*id, 0]);
    out.extend(sequence.to_le_bytes());
    super::compact_fields::fields(&mut out, value, schema)?;
    Ok(out)
}
pub fn batch(frames: impl IntoIterator<Item = Vec<u8>>) -> Vec<u8> {
    let frames: Vec<_> = frames
        .into_iter()
        .filter(|frame| !frame.is_empty())
        .collect();
    let mut out = Vec::new();
    out.extend(b"CVB1");
    out.extend(u16::try_from(frames.len()).unwrap_or(0).to_le_bytes());
    for frame in frames {
        out.extend(u32::try_from(frame.len()).unwrap_or(0).to_le_bytes());
        out.extend(frame);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use openpilot_cereal::log_capnp::event;
    use std::fmt::Write;

    fn hex_string(bytes: &[u8]) -> String {
        let mut out = String::with_capacity(bytes.len() * 2);
        for byte in bytes {
            let _ = write!(out, "{byte:02x}");
        }
        out
    }

    #[test]
    fn services_list_includes_all_22_unique_compact_services() {
        let all: Vec<&str> = services().collect();
        assert_eq!(all.len(), 22);
        assert_eq!(all.iter().filter(|&&name| name == "carrotMan").count(), 1);
        assert_eq!(all.iter().filter(|&&name| name == "obdData").count(), 1);
    }

    #[test]
    fn carrot_man_wire_matches_python_compact_state() -> Result<(), Error> {
        let mut msg = capnp::message::Builder::new_default();
        let mut nav = msg.init_root::<event::Builder>().init_carrot_man();
        nav.set_n_road_limit_speed(60);
        nav.set_sz_pos_road_name("한길");
        nav.set_sz_t_b_t_main_text("T");
        nav.set_desired_speed(40);
        nav.set_x_pos_speed(f32::NAN);
        nav.set_desired_source("curve");
        nav.set_vehicle_navi_active(true);
        nav.set_vehicle_navi_speed(55);
        nav.set_vehicle_navi_available(true);
        nav.set_vehicle_navi_curve_current_speed(41.5);
        nav.set_vehicle_navi_curve_is_ramp(true);
        nav.set_vehicle_navi_junction_type(2);
        nav.set_vehicle_navi_junction_side(1);
        nav.set_vehicle_navi_junction_distance(321);
        nav.set_navi_owner("other");
        nav.set_navi_session_id("omitted");
        nav.set_navi_sequence(1223);
        nav.set_decel_reason("diagnostic");
        let bytes = capnp::serialize::write_message_to_words(&msg);
        let frame = encode("carrotMan", &bytes, 2026)?;
        assert_eq!(
            hex_string(&frame),
            concat!(
                "435653310500ea07000000003c00000000000000000000000000000000000000",
                "00000000000000000000000000000600ed959ceab8b801005428000000000000",
                "0000000000000000000000000000000000000000000000000000000000050063",
                "75727665013700000000010000264201020141010000"
            )
        );
        assert!(encode("obdData", &bytes, 0).is_err());
        Ok(())
    }

    #[test]
    fn obd_data_wire_matches_python_compact_state() -> Result<(), Error> {
        let mut msg = capnp::message::Builder::new_default();
        let mut obd = msg.init_root::<event::Builder>().init_obd_data();
        obd.set_connected(true);
        obd.set_batt_temp_max(f32::NAN);
        obd.set_pack_voltage(385.);
        obd.set_pack_power(-4.25);
        obd.set_avail_discharge_power(0.);
        obd.set_avail_charge_power(66.5);
        let mut tires = obd.init_tires(2);
        tires.reborrow().get(0).set_pressure_psi(34.5);
        tires.reborrow().get(0).set_temperature_c(-2.);
        tires.reborrow().get(1).set_pressure_psi(f32::NAN);
        tires.get(1).set_temperature_c(f32::INFINITY);
        let bytes = capnp::serialize::write_message_to_words(&msg);
        let frame = encode("obdData", &bytes, 0xa347)?;
        assert_eq!(
            hex_string(&frame),
            concat!(
                "43565331160047a3010200000a42000000c00000000000000000",
                "03006e616e05003338352e3005002d342e32350000040036362e35"
            )
        );
        Ok(())
    }

    #[test]
    fn python_float_text_formatting_matches_python_str() {
        assert_eq!(value::format_python_float(f64::NAN), "nan");
        assert_eq!(value::format_python_float(f64::INFINITY), "inf");
        assert_eq!(value::format_python_float(f64::NEG_INFINITY), "-inf");
        assert_eq!(value::format_python_float(0.0), "0.0");
        assert_eq!(value::format_python_float(-0.0), "-0.0");
        assert_eq!(value::format_python_float(385.0), "385.0");
        assert_eq!(value::format_python_float(-4.25), "-4.25");
        assert_eq!(value::format_python_float(66.5), "66.5");
        assert_eq!(value::format_python_float(1e-4), "0.0001");
        assert_eq!(value::format_python_float(1e-5), "1e-05");
        assert_eq!(value::format_python_float(1e15), "1000000000000000.0");
        assert_eq!(value::format_python_float(1e16), "1e+16");
    }
}
