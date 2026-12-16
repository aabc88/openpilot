use serde::{Deserialize, Serialize};

const fn default_true() -> bool {
    true
}
const fn default_one() -> f64 {
    1.0
}
const fn default_three() -> f64 {
    3.0
}
const fn default_stock_city_distance() -> f64 {
    500.0
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Settings {
    #[serde(default)]
    pub is_ev4: bool,
    #[serde(default, skip_serializing)]
    pub gps_speed_ratio: f64,
    pub bump_speed: f64,
    pub bump_time: f64,
    pub bump_end_distance: f64,
    pub control_end: f64,
    pub rear_hold_distance: f64,
    pub control_mode: i64,
    pub vehicle_can_control: i64,
    pub school_control: bool,
    #[serde(default)]
    pub vehicle_curve_control: bool,
    #[serde(default = "default_true")]
    pub vehicle_curve_mpp_control: bool,
    #[serde(default = "default_true")]
    pub vehicle_ramp_curve_control: bool,
    #[serde(default = "default_one")]
    pub vehicle_curve_speed_factor: f64,
    #[serde(default = "default_three")]
    pub vehicle_curve_control_end: f64,
    #[serde(default)]
    pub vehicle_junction_assist: bool,
    #[serde(default)]
    pub vehicle_navi_route_drive: bool,
    pub camera_control_mode: i64,
    pub safety_factor: f64,
    pub deceleration: f64,
    pub countdown_mode: i64,
    pub turn_speed_mode: i64,
    pub map_turn_factor: f64,
    pub auto_turn_speed: f64,
    #[serde(default)]
    pub auto_turn_highway_speed: f64,
    #[serde(default)]
    pub use_hipass: bool,
    pub auto_turn_map_change: i64,
    pub auto_turn_control: i64,
    pub auto_turn_end: f64,
    #[serde(default = "default_stock_city_distance")]
    pub stock_city_distance: f64,
    #[serde(default)]
    pub stock_city_pre_lane: bool,
    /// AtcLaneCount (default on): start ATC lane changes earlier on wide roads.
    #[serde(default)]
    pub atc_lane_count: bool,
    /// AtcTurnPointShift (default on): where the car turns, not TMAP's point
    /// (left turns start before it, right turns after it); see turn.rs.
    #[serde(default)]
    pub atc_turn_point_shift: bool,
    /// AtcLaneChangeTime (s per lane, default 8): travel allowed per ATC lane
    /// change before a turn or fork at the road limit; 0 when unset in tests
    /// means turn::LANE_CHANGE_S.
    #[serde(default)]
    pub atc_lane_change_time: f64,
    /// AtcGapSeek (default off): ease off while a blind-spot car blocks an
    /// ATC lane change toward a turn; see gap.rs.
    #[serde(default)]
    pub atc_gap_seek: bool,
    /// AtcMerge (default on): one ATC lane change from an on-ramp into the
    /// main line where the node-link's ramp meets it; see merge.rs.
    #[serde(default)]
    pub atc_merge: bool,
    pub curve_lower_limit: f64,
    /// AutoCurveSpeedTurnLowerLimit (km/h, 0 = off): the vision and route
    /// curve floor near an intersection turn, in place of curve_lower_limit.
    #[serde(default)]
    pub turn_lower_limit: f64,
    pub is_metric: bool,
    pub road_limit_offset: f64,
    pub curve_factor: f64,
    pub language: String,
}

impl Settings {
    pub fn curve_factor(params: &openpilot_params::Params) -> Result<f64, crate::Error> {
        let raw = params.get("AutoCurveSpeedFactor")?.unwrap_or_default();
        let value = openpilot_beepd::integer(&raw)
            .map_err(|_| crate::Error::Contract("invalid curve factor"))?;
        Ok(f64::from(value) * 0.01)
    }
    pub fn read(params: &openpilot_params::Params) -> Result<Self, crate::Error> {
        let integer = |key: &str| -> Result<i64, crate::Error> {
            let bytes = params.get(key)?.unwrap_or_default();
            openpilot_beepd::integer(&bytes)
                .map(i64::from)
                .map_err(|_| crate::Error::Contract("invalid integer Params"))
        };
        let value = |key| -> Result<f64, crate::Error> {
            num_traits::ToPrimitive::to_f64(&integer(key)?)
                .ok_or(crate::Error::Contract("integer Params conversion"))
        };
        let map_turn = params.get("MapTurnSpeedFactor")?.unwrap_or_default();
        let map_turn = openpilot_calibrationd::parameters::parse_float(&map_turn)
            .map_err(|_| crate::Error::Contract("invalid float Params"))?;
        let language = match params.get("LanguageSetting") {
            Ok(Some(value)) if !value.is_empty() => Some(value),
            Ok(_) => params.get("lang").ok().flatten(),
            Err(_) => None,
        };
        let language = language.as_deref().map(String::from_utf8_lossy);
        let language = match language.as_deref().map(str::trim) {
            Some("main_ko" | "ko") => "ko",
            Some("main_zh-CHS" | "zh" | "zh-CHS") => "zh",
            _ => "en",
        };
        let curve_lower = params
            .get("AutoCurveSpeedLowerLimit")?
            .filter(|v| !v.is_empty())
            .ok_or(crate::Error::Contract("missing curve lower limit"))?;
        let curve_lower = std::str::from_utf8(&curve_lower)
            .map_err(|_| crate::Error::Contract("invalid curve lower limit"))?
            .trim()
            .parse::<i64>()
            .map_err(|_| crate::Error::Contract("invalid curve lower limit"))?;
        let opt_bool = |key: &str| -> bool { params.get_bool(key).unwrap_or(false) };
        let opt_int = |key: &str, default: i64| -> i64 {
            match params.get(key) {
                Ok(Some(v)) if !v.is_empty() => openpilot_beepd::integer(&v)
                    .map(i64::from)
                    .unwrap_or(default),
                _ => default,
            }
        };
        let is_ev4 = params
            .get("CarName")
            .ok()
            .flatten()
            .is_some_and(|v| v.as_slice() == b"KIA_EV4");
        let stock_city_distance = (opt_int("AtcCityPreLaneChangeDistance", 500).clamp(0, 1000)) as f64;
        let stock_city_pre_lane = opt_bool("AtcPreLaneChange") && stock_city_distance > 0.;
        Ok(Self {
            is_ev4,
            gps_speed_ratio: if params.get_bool("GpsSpeedCalib")? {
                let bytes = params.get("GpsSpeedRatio")?.unwrap_or_default();
                openpilot_calibrationd::parameters::parse_float(&bytes).unwrap_or_default()
            } else {
                0.
            },
            bump_speed: value("AutoNaviSpeedBumpSpeed")?,
            bump_time: value("AutoNaviSpeedBumpTime")?,
            bump_end_distance: value("AutoNaviSpeedBumpEndDistance")?.clamp(0., 5000.) * 0.01,
            control_end: value("AutoNaviSpeedCtrlEnd")?,
            rear_hold_distance: value("AutoNaviRearCameraHoldDistance")?.clamp(0., 300.),
            control_mode: integer("AutoNaviSpeedCtrlMode")?,
            vehicle_can_control: integer("VehicleNaviCanControl")?.clamp(0, 3),
            school_control: params.get_bool("VehicleNaviSchoolZoneControl")?,
            vehicle_curve_control: params.get_bool("VehicleNaviCurveControl")?,
            vehicle_curve_mpp_control: params
                .get("VehicleNaviCurveMppControl")?
                .is_none_or(|v| v.is_empty() || v.as_slice() != b"0"),
            vehicle_ramp_curve_control: params
                .get("VehicleNaviRampCurveControl")?
                .is_none_or(|v| v.is_empty() || v.as_slice() != b"0"),
            vehicle_curve_speed_factor: {
                let raw = integer("VehicleNaviCurveSpeedFactor")?;
                let factor = if raw <= 0 { 100 } else { raw };
                (factor as f64 * 0.01).clamp(0.5, 3.0)
            },
            vehicle_curve_control_end: {
                match params.get("VehicleNaviCurveCtrlEnd")? {
                    Some(v) if !v.is_empty() => value("VehicleNaviCurveCtrlEnd")?.max(0.),
                    _ => 3.0,
                }
            },
            vehicle_junction_assist: params.get_bool("VehicleNaviJunctionAssist")?,
            vehicle_navi_route_drive: opt_bool("VehicleNaviRouteDrive"),
            camera_control_mode: integer("VehicleSpeedCameraControlMode")?.clamp(0, 3),
            safety_factor: value("AutoNaviSpeedSafetyFactor")? * 0.01,
            deceleration: value("AutoNaviSpeedDecelRate")? * 0.01,
            countdown_mode: integer("AutoNaviCountDownMode")?,
            turn_speed_mode: integer("TurnSpeedControlMode")?,
            map_turn_factor: map_turn * 0.01,
            auto_turn_speed: value("AutoTurnControlSpeedTurn")?,
            auto_turn_highway_speed: (opt_int("AutoTurnControlHighwaySpeed", 0).clamp(0, 120)) as f64,
            use_hipass: opt_bool("UseHiPass"),
            auto_turn_map_change: integer("AutoTurnMapChange")?,
            auto_turn_control: integer("AutoTurnControl")?,
            auto_turn_end: value("AutoTurnControlTurnEnd")?,
            stock_city_distance,
            stock_city_pre_lane,
            atc_lane_count: params.get("AtcLaneCount")?.is_none() || integer("AtcLaneCount")? == 1,
            atc_turn_point_shift: params.get("AtcTurnPointShift")?.is_none()
                || integer("AtcTurnPointShift")? == 1,
            atc_lane_change_time: params
                .get("AtcLaneChangeTime")?
                .and_then(|v| std::str::from_utf8(&v).ok()?.trim().parse::<f64>().ok())
                .filter(|v| v.is_finite())
                .unwrap_or(8.)
                .clamp(3., 15.),
            atc_gap_seek: params.get("AtcGapSeek")?.is_some() && integer("AtcGapSeek")? == 1,
            atc_merge: params.get("AtcMerge")?.is_none() || integer("AtcMerge")? == 1,
            curve_lower_limit: num_traits::ToPrimitive::to_f64(&curve_lower)
                .ok_or(crate::Error::Contract("curve lower limit conversion"))?,
            // Unset or unreadable means off: the ordinary floor everywhere.
            turn_lower_limit: params
                .get("AutoCurveSpeedTurnLowerLimit")?
                .and_then(|v| std::str::from_utf8(&v).ok()?.trim().parse::<f64>().ok())
                .filter(|v| v.is_finite())
                .unwrap_or(0.)
                .clamp(0., 200.),
            is_metric: params.get_bool("IsMetric")?,
            road_limit_offset: value("AutoRoadSpeedLimitOffset")?,
            curve_factor: value("AutoCurveSpeedFactor")? * 0.01,
            language: language.into(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::Settings;
    use openpilot_params::Params;

    fn test_params() -> (tempfile::TempDir, Params) {
        let dir = tempfile::tempdir().unwrap();
        let params = Params::open(dir.path(), "d").unwrap();
        params.put("AutoCurveSpeedLowerLimit", b"25").unwrap();
        (dir, params)
    }

    #[test]
    fn vehicle_curve_speed_factor_clamps_up_to_three() {
        let (_dir, params) = test_params();
        for (raw, expected) in [
            (&b"250"[..], 2.5),
            (&b"350"[..], 3.0),
            (&b"20"[..], 0.5),
            (&b"0"[..], 1.0),
        ] {
            params.put("VehicleNaviCurveSpeedFactor", raw).unwrap();
            let settings = Settings::read(&params).unwrap();
            assert!(
                (settings.vehicle_curve_speed_factor - expected).abs() < 1e-9,
                "raw={:?} got={} expected={expected}",
                std::str::from_utf8(raw),
                settings.vehicle_curve_speed_factor
            );
        }
    }

    #[test]
    fn language_setting_trims_whitespace_and_matches_short_codes() {
        let (_dir, params) = test_params();
        for (raw, expected) in [
            (&b"  main_ko \n"[..], "ko"),
            (&b" ko\r\n"[..], "ko"),
            (&b" main_zh-CHS\n"[..], "zh"),
            (&b"\tzh "[..], "zh"),
            (&b" zh-CHS\n"[..], "zh"),
            (&b" main_en "[..], "en"),
            (&b""[..], "en"),
        ] {
            params.put("LanguageSetting", raw).unwrap();
            let settings = Settings::read(&params).unwrap();
            assert_eq!(
                settings.language,
                expected,
                "raw={:?}",
                std::str::from_utf8(raw)
            );
        }
    }

    #[test]
    fn vehicle_navi_and_highway_atc_settings_defaults_and_clamps() {
        let (_dir, params) = test_params();
        let defaults = Settings::read(&params).unwrap();
        assert!(!defaults.is_ev4);
        assert!(!defaults.vehicle_navi_route_drive);
        assert_eq!(defaults.auto_turn_highway_speed, 0.0);
        assert!(!defaults.use_hipass);
        assert_eq!(defaults.stock_city_distance, 500.0);
        assert!(!defaults.stock_city_pre_lane);

        params.put("CarName", b"KIA_EV4").unwrap();
        params.put("VehicleNaviRouteDrive", b"1").unwrap();
        params.put("AutoTurnControlHighwaySpeed", b"150").unwrap();
        params.put("UseHiPass", b"1").unwrap();
        params.put("AtcPreLaneChange", b"1").unwrap();
        params.put("AtcCityPreLaneChangeDistance", b"1200").unwrap();
        let clamped_hi = Settings::read(&params).unwrap();
        assert!(clamped_hi.is_ev4);
        assert!(clamped_hi.vehicle_navi_route_drive);
        assert_eq!(clamped_hi.auto_turn_highway_speed, 120.0);
        assert!(clamped_hi.use_hipass);
        assert_eq!(clamped_hi.stock_city_distance, 1000.0);
        assert!(clamped_hi.stock_city_pre_lane);

        params.put("CarName", b"KIA_EV6").unwrap();
        params.put("AutoTurnControlHighwaySpeed", b"-10").unwrap();
        params.put("AtcCityPreLaneChangeDistance", b"0").unwrap();
        let clamped_lo = Settings::read(&params).unwrap();
        assert!(!clamped_lo.is_ev4);
        assert_eq!(clamped_lo.auto_turn_highway_speed, 0.0);
        assert_eq!(clamped_lo.stock_city_distance, 0.0);
        assert!(!clamped_lo.stock_city_pre_lane);
    }
}
