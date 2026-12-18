//! CVS1/CVB1 display fields from ssikssik/realtime/compact_state.py.
use crate::Error;
pub(super) use openpilot_ssikssik_state::batch;

pub fn services() -> impl Iterator<Item = &'static str> {
    openpilot_ssikssik_state::services()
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
    openpilot_ssikssik_state::encode(service, bytes, sequence)
        .map_err(|error| Error::Source(error.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use openpilot_cereal::log_capnp::event;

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
