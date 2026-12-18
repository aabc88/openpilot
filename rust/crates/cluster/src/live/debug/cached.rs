use super::Settings;
use crate::models::LiveDebugInfo;

pub(super) fn read(params: &Settings) -> Option<LiveDebugInfo> {
    let read_delay = |key: &str| {
        params.event(key, "liveDelay", |data| {
            Some((
                data.field("calPerc").float(),
                data.field("lateralDelay").float(),
            ))
        })
    };
    let delay = read_delay("LiveDelay").or_else(|| read_delay("LiveDelayRust"));
    let torque = params.event("LiveTorqueParameters", "liveTorqueParameters", |data| {
        Some((
            data.field("calPerc").float(),
            data.field("liveValid").boolean(),
            data.field("latAccelFactorFiltered").float(),
            data.field("frictionCoefficientFiltered").float(),
        ))
    });
    let ratio = params
        .event("LiveParametersV2", "liveParameters", |data| {
            data.field("steerRatio").float()
        })
        .or_else(|| {
            let value = crate::live::json::read(&params.persistent, "LiveParameters")?;
            crate::live::json::finite(&value.get("steerRatio")?)
        });
    let info = LiveDebugInfo {
        live_delay_calibration_percent: delay.and_then(|data| data.0),
        live_delay_lateral_s: delay.and_then(|data| data.1),
        live_torque_calibration_percent: torque.and_then(|data| data.0),
        live_torque_valid: torque.and_then(|data| data.1),
        live_torque_lat_accel_factor: torque.and_then(|data| data.2),
        live_torque_friction: torque.and_then(|data| data.3),
        live_steer_ratio: ratio,
        ..LiveDebugInfo::default()
    };
    present(&info).then_some(info)
}
pub(super) fn present(info: &LiveDebugInfo) -> bool {
    info.live_delay_calibration_percent.is_some()
        || info.live_delay_lateral_s.is_some()
        || info.live_torque_calibration_percent.is_some()
        || info.live_torque_valid.is_some()
        || info.live_torque_lat_accel_factor.is_some()
        || info.live_torque_friction.is_some()
        || info.live_steer_ratio.is_some()
        || info.custom_steer_ratio.is_some()
        || info.steer_actuator_delay_s.is_some()
}

#[cfg(test)]
mod tests {
    use super::*;
    use capnp::{message::Builder, serialize};
    use openpilot_cereal::log_capnp::event;
    use openpilot_params::Params;

    fn live_delay_bytes(cal_perc: i8, lateral_delay: f32) -> Vec<u8> {
        let mut message = Builder::new_default();
        let mut ld = message
            .init_root::<event::Builder<'_>>()
            .init_live_delay();
        ld.set_cal_perc(cal_perc);
        ld.set_lateral_delay(lateral_delay);
        serialize::write_message_to_words(&message)
    }

    #[test]
    fn prefers_live_delay_and_falls_back_to_live_delay_rust() {
        let dir = tempfile::tempdir().unwrap();
        let params = Params::open(dir.path(), "d").unwrap();
        params
            .put("LiveDelayRust", &live_delay_bytes(100, 0.21))
            .unwrap();
        let settings = Settings::new(params.clone(), None);
        let fallback = read(&settings).expect("fallback to LiveDelayRust");
        assert_eq!(fallback.live_delay_calibration_percent, Some(100.0));
        assert!((fallback.live_delay_lateral_s.unwrap() - 0.21).abs() < 1e-5);

        params.put("LiveDelay", &live_delay_bytes(12, 0.30)).unwrap();
        let preferred = read(&settings).expect("prefer LiveDelay");
        assert_eq!(preferred.live_delay_calibration_percent, Some(12.0));
        assert!((preferred.live_delay_lateral_s.unwrap() - 0.30).abs() < 1e-5);

        params.put("LiveDelay", b"").unwrap();
        let empty_fallback = read(&settings).expect("fallback to LiveDelayRust on empty LiveDelay");
        assert_eq!(empty_fallback.live_delay_calibration_percent, Some(100.0));
        assert!((empty_fallback.live_delay_lateral_s.unwrap() - 0.21).abs() < 1e-5);
    }
}
