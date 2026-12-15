//! CVS1/CVB1 display fields from ssikssik/realtime/compact_state.py.
use crate::{Error, Value};
pub(super) use openpilot_carrot_state::batch;
use openpilot_cereal::{
    custom_capnp::{carrot_man, obd_data},
    log_capnp::event,
};

pub fn services() -> impl Iterator<Item = &'static str> {
    openpilot_carrot_state::services().chain(["obdData"])
}

pub fn interval_ms(service: &str) -> u64 {
    match service {
        "carState" => 16,
        "controlsState" | "carControl" => 30,
        "liveTracks" | "carrotMan" => 100,
        "selfdriveState" => 200,
        "roadCameraState"
        | "liveCalibration"
        | "liveParameters"
        | "liveTorqueParameters"
        | "liveDelay" => 250,
        "carrotNavi" | "deviceState" | "peripheralState" | "gpsLocationExternal" => 500,
        _ => 50,
    }
}

pub fn encode(service: &str, bytes: &[u8], sequence: u16) -> Result<Vec<u8>, Error> {
    if !matches!(service, "carrotMan" | "obdData") {
        return openpilot_carrot_state::encode(service, bytes, sequence)
            .map_err(|error| Error::Source(error.to_string()));
    }
    let message = super::value::message(bytes)?;
    let root = message.get_root::<event::Reader>().map_err(source)?;
    match (service, root.which()) {
        ("carrotMan", Ok(event::CarrotMan(data))) => carrot_frame(data.map_err(source)?, sequence),
        ("obdData", Ok(event::ObdData(data))) => obd_frame(data.map_err(source)?, sequence),
        _ => Err(Error::Source(format!("expected {service} event"))),
    }
}

fn source(err: capnp::Error) -> Error {
    Error::Source(err.to_string())
}

fn header(id: u8, sequence: u16) -> Vec<u8> {
    let mut out = Vec::from(*b"CVS1");
    out.extend([id, 0]);
    out.extend(sequence.to_le_bytes());
    out
}

fn append_text(out: &mut Vec<u8>, bytes: &[u8]) {
    let len = u16::try_from(bytes.len()).unwrap_or(u16::MAX);
    out.extend(len.to_le_bytes());
    out.extend_from_slice(&bytes[..usize::from(len)]);
}

fn append_float(out: &mut Vec<u8>, value: f32) {
    let number = if value.is_finite() { value } else { 0. };
    out.extend(number.to_le_bytes());
}

// The browser expects the curve and junction fields directly after
// vehicleNaviAvailable. The shared encoder puts runtime diagnostics there.
fn carrot_frame(nav: carrot_man::Reader<'_>, sequence: u16) -> Result<Vec<u8>, Error> {
    let mut out = header(5, sequence);
    for value in [
        nav.get_active_carrot(),
        nav.get_n_road_limit_speed(),
        nav.get_x_spd_type(),
        nav.get_x_spd_limit(),
        nav.get_x_spd_dist(),
        nav.get_x_spd_count_down(),
        nav.get_x_turn_info(),
        nav.get_x_dist_to_turn(),
        nav.get_x_turn_count_down(),
    ] {
        out.extend(value.to_le_bytes());
    }
    for text in [
        nav.get_atc_type(),
        nav.get_sz_pos_road_name(),
        nav.get_sz_t_b_t_main_text(),
    ] {
        append_text(&mut out, text.map_err(source)?.as_bytes());
    }
    out.extend(nav.get_desired_speed().to_le_bytes());
    for value in [
        nav.get_x_pos_lat(),
        nav.get_x_pos_lon(),
        nav.get_x_pos_angle(),
        nav.get_x_pos_speed(),
    ] {
        append_float(&mut out, value);
    }
    for value in [
        nav.get_traffic_state(),
        nav.get_n_go_pos_dist(),
        nav.get_n_go_pos_time(),
    ] {
        out.extend(value.to_le_bytes());
    }
    for text in [
        nav.get_sz_sdi_descr(),
        nav.get_navi_paths(),
        nav.get_desired_source(),
    ] {
        append_text(&mut out, text.map_err(source)?.as_bytes());
    }
    out.push(u8::from(nav.get_vehicle_navi_active()));
    out.extend(nav.get_vehicle_navi_speed().to_le_bytes());
    out.push(u8::from(nav.get_vehicle_navi_section_active()));
    out.push(u8::from(nav.get_vehicle_navi_available()));
    append_float(&mut out, nav.get_vehicle_navi_curve_current_speed());
    out.push(u8::from(nav.get_vehicle_navi_curve_is_ramp()));
    out.push(nav.get_vehicle_navi_junction_type());
    out.push(nav.get_vehicle_navi_junction_side());
    out.extend(nav.get_vehicle_navi_junction_distance().to_le_bytes());
    Ok(out)
}

// Python falls back to its web schema for id 22. Only forward the HUD subset,
// never the raw diagnostic records carried by the same event.
fn obd_frame(obd: obd_data::Reader<'_>, sequence: u16) -> Result<Vec<u8>, Error> {
    let tires = obd.get_tires().map_err(source)?;
    let count = u8::try_from(tires.len()).unwrap_or(u8::MAX);
    let mut out = header(22, sequence);
    out.extend([u8::from(obd.get_connected()), count]);
    for tire in tires.iter().take(usize::from(count)) {
        append_float(&mut out, tire.get_pressure_psi());
        append_float(&mut out, tire.get_temperature_c());
    }
    for value in [
        obd.get_batt_temp_max(),
        obd.get_pack_voltage(),
        obd.get_pack_power(),
        obd.get_avail_discharge_power(),
        obd.get_avail_charge_power(),
    ] {
        // compact_state._text uses str(value or ""), including "nan" for unread EV data.
        let text = if value == 0. {
            String::new()
        } else {
            Value::Float(f64::from(value)).string()?
        };
        append_text(&mut out, text.as_bytes());
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn web_hud_subscribes_to_all_default_services() {
        // One unknown service rejects the entire vision_compact.js HUD subscription.
        for name in [
            "carState",
            "controlsState",
            "deviceState",
            "peripheralState",
            "carrotMan",
            "selfdriveState",
            "gpsLocationExternal",
            "longitudinalPlan",
            "obdData",
        ] {
            assert_eq!(
                services().filter(|&service| service == name).count(),
                1,
                "{name}"
            );
        }
    }

    #[test]
    fn web_hud_carrot_frame_contains_curve_and_junction_instead_of_diagnostics() {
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
        let frame = encode("carrotMan", &bytes, 2026).unwrap();
        // compact_state.py encode_ssikssik_state_frame("carrotMan", ..., 2026).
        assert_eq!(
            hex::encode(frame),
            concat!(
                "435653310500ea07000000003c00000000000000000000000000000000000000",
                "00000000000000000000000000000600ed959ceab8b801005428000000000000",
                "0000000000000000000000000000000000000000000000000000000000050063",
                "75727665013700000000010000264201020141010000"
            )
        );
        assert!(encode("obdData", &bytes, 0).is_err());
    }

    #[test]
    fn web_hud_obd_frame_matches_python_with_unavailable_and_zero_values() {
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
        let frame = encode("obdData", &bytes, 0xa347).unwrap();
        // compact_state.py encode_ssikssik_state_frame("obdData", ..., 0xa347).
        assert_eq!(
            hex::encode(frame),
            concat!(
                "43565331160047a3010200000a42000000c00000000000000000",
                "03006e616e05003338352e3005002d342e32350000040036362e35"
            )
        );
    }
}
