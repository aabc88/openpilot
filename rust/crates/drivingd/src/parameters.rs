use crate::{state::Settings, Error};
use openpilot_desire::types::Config;
use openpilot_params::Params;

pub fn open() -> Result<Params, Error> {
    Ok(Params::for_runtime()?)
}

fn terminated(params: &Params, key: &str) -> Result<Option<Vec<u8>>, Error> {
    let Some(mut bytes) = params.get(key)?.filter(|bytes| !bytes.is_empty()) else {
        return Ok(None);
    };
    bytes.push(0);
    Ok(Some(bytes))
}

pub fn float(params: &Params, key: &str) -> Result<f64, Error> {
    let Some(bytes) = terminated(params, key)? else {
        return Ok(0.0);
    };
    let start = bytes.as_ptr().cast();
    let mut end = std::ptr::null_mut();
    // SAFETY: the terminated input and writable end pointer outlive strtof; errno is thread-local.
    let (value, error) = unsafe {
        *libc::__errno_location() = 0;
        let value = libc::strtof(start, &mut end);
        (value, *libc::__errno_location())
    };
    if start == end || error == libc::ERANGE {
        return Err(Error::Contract("invalid float parameter"));
    }
    Ok(f64::from(value))
}

pub fn integer(params: &Params, key: &str) -> Result<i32, Error> {
    let Some(bytes) = terminated(params, key)? else {
        return Ok(0);
    };
    let start = bytes.as_ptr().cast();
    let mut end = std::ptr::null_mut();
    // SAFETY: the terminated input and writable end pointer outlive strtol; errno is thread-local.
    let (value, error) = unsafe {
        *libc::__errno_location() = 0;
        let value = libc::strtol(start, &mut end, 10);
        (value, *libc::__errno_location())
    };
    if start == end || error == libc::ERANGE {
        return Err(Error::Contract("invalid integer parameter"));
    }
    i32::try_from(value).map_err(|_| Error::Contract("integer parameter out of range"))
}

pub fn use_wide(params: &Params) -> Result<bool, Error> {
    let bytes = params
        .get("UseWideCamera")?
        .filter(|bytes| !bytes.is_empty());
    Ok(bytes.as_deref().unwrap_or(b"1") == b"1")
}

/// Match common/stopping_params.py without writing to Params on the frame thread.
pub fn stopping_speed(params: &Params) -> Result<f64, Error> {
    match float(params, "VEgoStopping") {
        Ok(raw) if raw.is_finite() => Ok(raw.max(10.) * 0.01),
        Ok(_) | Err(Error::Contract("invalid float parameter")) => Ok(0.5),
        Err(error) => Err(error),
    }
}

pub fn settings(params: &Params) -> Result<Settings, Error> {
    Ok(Settings {
        custom_lateral_delay: float(params, "SteerActuatorDelay")? * 0.01,
        lateral_smooth: float(params, "LatSmoothSec")? * 0.01,
        longitudinal_delay: float(params, "LongActuatorDelay")? * 0.01,
        v_ego_stopping: stopping_speed(params)?,
        camera_yaw_trim: float(params, "CameraYawTrimDeg")? * 0.01,
        jetlink_join_driving: integer(params, "JetlinkJoinDriving")? == 1,
    })
}

pub fn desire_config(params: &Params, ev4: bool) -> Result<Config, Error> {
    Ok(Config {
        ev4: openpilot_desire::ev4::Settings {
            kick_model: ev4
                && params.get_bool("CanfdBlinkerKick")?
                && integer(params, "CanfdBlinkerKickModelMode")? != 1,
            city_signal: if ev4 {
                Some(
                    params.get_bool("CanfdBlinkerKick")?
                        && integer(params, "CanfdBlinkerKickModelMode")? != 1
                        && integer(params, "AutoBlinkerControl")? == 2
                        && !params.get_bool("CanfdBlinkerControl")?,
                )
            } else {
                None
            },
            pre_lane: ev4 && params.get_bool("AtcPreLaneChange")?,
            // Python shares AtcPreLaneChange across navigation sources.
            separate: false,
            keep_right_time: integer(params, "KeepRightLaneTime")?.clamp(0, 120),
            stock_pre_lane: false,
            return_after_pass: params.get_bool("AutoOvertakeReturnEnabled")?,
            pass: params.get_bool("AutoOvertakeEnabled")?,
            min_speed: integer(params, "AutoOvertakeMinSpeed")?.clamp(40, 110),
            drop: integer(params, "AutoOvertakeSpeedDropPct")?.clamp(5, 30),
            max_drop: integer(params, "AutoOvertakeMaxDropPct")?.clamp(0, 70),
            fast_diff: integer(params, "AutoOvertakeFastSpeedDiff")?.clamp(0, 50),
            slow_time: integer(params, "AutoOvertakeSlowTime")?.clamp(3, 30),
            cooldown: integer(params, "AutoOvertakeCooldown")?.clamp(5, 120),
            junction_assist: params.get_bool("VehicleNaviJunctionAssist")?,
        },
        need_torque: integer(params, "LaneChangeNeedTorque")?,
        bsd: integer(params, "LaneChangeBsd")?,
        // default 0: without BSD seen this drive, an ATC change into an existing lane
        // waits for the driver's nudge; cars without BSD set 1 (driver watches).
        atc_without_bsd: integer(params, "AtcLaneChangeNoBsd")? == 1,
        line_check: integer(params, "LaneLineCheck")?,
        // default 0: on the 12-09 drive the NOO model read "solid" on 70-100 % of
        // automatic lane change requests and held them (00000d14)
        noo_line_guard: integer(params, "NooLaneLineGuard")?,
        delay_tenths: float(params, "LaneChangeDelay")?,
        latched_turn: f64::from(integer(params, "BlinkerLatchedTurn")?) * (1. / 3.6),
        lever_wait: params
            .get("LaneChangeLeverWait")?
            .is_some_and(|value| value == b"1"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ev4_model_startup_and_reload_use_the_shared_atc_setting() {
        let tmp = tempfile::tempdir().unwrap();
        let params = Params::open(tmp.path(), "ev4-camera").unwrap();
        use_wide(&params).unwrap();
        settings(&params).unwrap();
        desire_config(&params, false).unwrap();
        assert!(!desire_config(&params, true).unwrap().ev4.pre_lane);

        // A stale key left over from an old installation must not select a
        // different policy when stock navigation becomes the active source.
        for key in [
            "VehicleNaviAtcSeparateSettings",
            "VehicleNaviAtcPreLaneChange",
        ] {
            std::fs::write(params.directory().join(key), b"1").unwrap();
        }
        for enabled in [true, false] {
            params
                .put("AtcPreLaneChange", if enabled { b"1" } else { b"0" })
                .unwrap();
            let cfg = desire_config(&params, true).unwrap();
            assert_eq!(cfg.ev4.pre_lane, enabled);
            assert!(!cfg.ev4.separate);
        }
    }

    #[test]
    fn non_ev4_desire_config_loads_shared_overtake_and_keep_right_while_keeping_ev4_only_off() {
        let tmp = tempfile::tempdir().unwrap();
        let params = Params::open(tmp.path(), "non-ev4").unwrap();
        params.put("CanfdBlinkerKick", b"1").unwrap();
        params.put("CanfdBlinkerKickModelMode", b"0").unwrap();
        params.put("AutoBlinkerControl", b"2").unwrap();
        params.put("CanfdBlinkerControl", b"0").unwrap();
        params.put("AtcPreLaneChange", b"1").unwrap();
        params.put("AutoOvertakeEnabled", b"1").unwrap();
        params.put("AutoOvertakeReturnEnabled", b"1").unwrap();
        params.put("AutoOvertakeMinSpeed", b"75").unwrap();
        params.put("AutoOvertakeSpeedDropPct", b"12").unwrap();
        params.put("AutoOvertakeMaxDropPct", b"0").unwrap();
        params.put("AutoOvertakeFastSpeedDiff", b"25").unwrap();
        params.put("AutoOvertakeSlowTime", b"8").unwrap();
        params.put("AutoOvertakeCooldown", b"45").unwrap();
        params.put("KeepRightLaneTime", b"40").unwrap();
        params.put("VehicleNaviJunctionAssist", b"1").unwrap();

        let non_ev4 = desire_config(&params, false).unwrap();
        assert!(!non_ev4.ev4.kick_model);
        assert_eq!(non_ev4.ev4.city_signal, None);
        assert!(!non_ev4.ev4.pre_lane);
        assert!(non_ev4.ev4.pass);
        assert!(non_ev4.ev4.return_after_pass);
        assert_eq!(non_ev4.ev4.min_speed, 75);
        assert_eq!(non_ev4.ev4.drop, 12);
        assert_eq!(non_ev4.ev4.max_drop, 0);
        assert_eq!(non_ev4.ev4.fast_diff, 25);
        assert_eq!(non_ev4.ev4.slow_time, 8);
        assert_eq!(non_ev4.ev4.cooldown, 45);
        assert_eq!(non_ev4.ev4.keep_right_time, 40);
        assert!(non_ev4.ev4.junction_assist);

        let ev4 = desire_config(&params, true).unwrap();
        assert!(ev4.ev4.kick_model);
        assert_eq!(ev4.ev4.city_signal, Some(true));
        assert!(ev4.ev4.pre_lane);
    }
}
