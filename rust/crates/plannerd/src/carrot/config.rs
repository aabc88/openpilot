use super::{CarrotPlanner, DrivingMode, GapParameters};
use crate::{parameters::Parameters, Error};
use openpilot_control_policy::math::interp;

#[derive(Debug)]
pub struct Config {
    pub automatic_mode: i32,
    pub traffic_light_mode: i32,
    pub gaps: GapParameters,
    pub response_base: i32,
    pub response_overrides: [i32; 4],
    pub lane_change_ratio: f64,
    pub cruise_maximum: [f64; 7],
    pub stop_distance: f64,
    pub eco_over_speed: i32,
    pub navigation_decel: f64,
    pub change_cost_starting: f64,
    pub traffic_stop_adjust: f64,
    pub stop_go_assist: i32,
    pub stop_go_stop_strength: i32,
    pub stop_go_start_strength: i32,
    pub vehicle_navi_junction_assist: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            automatic_mode: 0,
            traffic_light_mode: 2,
            gaps: GapParameters::default(),
            response_base: 0,
            response_overrides: [-1; 4],
            lane_change_ratio: 1.,
            cruise_maximum: [1.6, 1.6, 1.2, 1., 0.8, 0.7, 0.6],
            stop_distance: 6.,
            eco_over_speed: 2,
            navigation_decel: 1.5,
            change_cost_starting: 10.,
            traffic_stop_adjust: 2.5,
            stop_go_assist: 0,
            stop_go_stop_strength: 5,
            stop_go_start_strength: 5,
            vehicle_navi_junction_assist: false,
        }
    }
}

impl CarrotPlanner {
    pub(crate) fn parameters_update(
        &mut self,
        parameters: &mut impl Parameters,
    ) -> Result<(), Error> {
        self.frame += 1;
        self.params_count += 1;
        if self.params_count.is_multiple_of(10) {
            let selected = DrivingMode::from_setting(parameters.integer("MyDrivingMode")?);
            if selected != self.driving_mode_last {
                self.disable_auto = true;
            }
            self.driving_mode_last = selected;
            self.config.automatic_mode = parameters.integer("MyDrivingModeAuto")?;
            self.driving_mode = if self.config.automatic_mode > 0 && !self.disable_auto {
                self.detector.mode(self.config.automatic_mode)
            } else {
                selected
            };
        }
        match self.params_count {
            10 => {
                if let Some(mode) = parameters.optional_integer("TrafficLightDetectMode")? {
                    self.config.traffic_light_mode = mode;
                }
            }
            20 => {
                self.config.response_base = parameters.integer("LeadAccelResponse")?.clamp(0, 5);
                for (index, key) in [
                    "LeadAccelResponseTF1",
                    "LeadAccelResponseTF2",
                    "LeadAccelResponseTF3",
                    "LeadAccelResponseTF4",
                ]
                .into_iter()
                .enumerate()
                {
                    self.config.response_overrides[index] = parameters
                        .optional_integer(key)?
                        .map_or(-1, |value| value.clamp(-1, 5));
                }
                if let Some(raw) = parameters.optional_float("DynamicTFollowLC")? {
                    let ratio = raw / 100.;
                    self.config.lane_change_ratio = if ratio.is_finite() { ratio } else { 1. };
                }
                self.config.gaps.speed_factor = parameters.integer("SpeedTFFactor")?.clamp(10, 30);
                let boost = parameters.float("TFollowDecelBoost")?;
                if boost.is_finite() && boost >= 0. {
                    self.config.gaps.decel_boost =
                        crate::following::decel_boost(boost, self.is_ev4);
                }
            }
            30 => {
                let mut limits = [0.; 7];
                let mut all_present = true;
                for (index, key) in [
                    "CruiseMaxVals0",
                    "CruiseMaxVals1",
                    "CruiseMaxVals2",
                    "CruiseMaxVals3",
                    "CruiseMaxVals4",
                    "CruiseMaxVals5",
                    "CruiseMaxVals6",
                ]
                .into_iter()
                .enumerate()
                {
                    match parameters.optional_float(key)? {
                        Some(raw) => limits[index] = raw / 100.,
                        None => all_present = false,
                    }
                }
                if all_present && limits.iter().all(|limit| limit.is_finite() && *limit > 0.) {
                    self.config.cruise_maximum = limits;
                }
            }
            40 => {
                let stop = parameters.float("StopDistanceCarrot")? / 100.;
                if stop.is_finite() && stop > 0. {
                    self.config.stop_distance = stop;
                }
                self.config.eco_over_speed = parameters.integer("CruiseEcoControl")?;
                if let Some(raw) = parameters.optional_integer("AutoNaviSpeedDecelRate")? {
                    if raw > 0 {
                        self.config.navigation_decel = f64::from(raw) * 0.01;
                    }
                }
                let cost = parameters.float("AChangeCostStarting")?;
                if cost.is_finite() && cost >= 0. {
                    self.config.change_cost_starting = cost;
                }
                let adjust = parameters.float("TrafficStopDistanceAdjust")? / 100.;
                if adjust.is_finite() {
                    self.config.traffic_stop_adjust = adjust;
                }
                self.config.stop_go_assist = parameters.integer("StopGoLongAssist")?;
                if let Some(raw) = parameters.optional_integer("StopGoStopStrength")? {
                    self.config.stop_go_stop_strength = raw.clamp(0, 10);
                }
                if let Some(raw) = parameters.optional_integer("StopGoStartStrength")? {
                    self.config.stop_go_start_strength = raw.clamp(0, 10);
                }
                self.config.vehicle_navi_junction_assist =
                    parameters.integer("VehicleNaviJunctionAssist").unwrap_or(0) > 0;
            }
            100.. => self.params_count = 0,
            _ => {}
        }
        Ok(())
    }

    pub fn acceleration(&self, speed: f64) -> Result<f64, Error> {
        let factor = if self.driving_mode == DrivingMode::High {
            1.2
        } else {
            self.safe_factor
        };
        let mut accel = interp(
            speed,
            &[
                0.,
                10. * (1. / 3.6),
                40. * (1. / 3.6),
                60. * (1. / 3.6),
                80. * (1. / 3.6),
                110. * (1. / 3.6),
                140. * (1. / 3.6),
            ],
            &self.config.cruise_maximum,
        )? * factor;
        if self.vehicle_navi_junction_accel_limited {
            accel = accel.min(0.8);
        }
        Ok(accel)
    }
}

#[cfg(test)]
mod junction_assist_tests {
    use super::CarrotPlanner;
    use crate::{parameters::Parameters, Error};

    struct ZeroParams;
    impl Parameters for ZeroParams {
        fn integer(&mut self, _key: &'static str) -> Result<i32, Error> {
            Ok(0)
        }
        fn float(&mut self, _key: &'static str) -> Result<f64, Error> {
            Ok(0.0)
        }
    }

    #[test]
    fn ev4_keeps_the_gap_snapshot_and_minimum_decel_boost() {
        use crate::following::{decel_boost, gap_seconds};
        assert_eq!(gap_seconds(-2, true), [0.70, 1., 1.20, 1.60]);
        assert_eq!(gap_seconds(-1, true), [0.77, 1., 1.20, 1.60]);
        assert_eq!(gap_seconds(-2, false), [0.55, 0.60, 0.70, 0.80]);
        assert_eq!(gap_seconds(1, true), [1.32, 1.44, 1.68, 1.92]);
        assert_eq!(gap_seconds(99, true), [1.10, 1.20, 1.40, 1.60]);
        assert_eq!(decel_boost(0., false), 0.);
        let mut planner = CarrotPlanner::for_vehicle(&mut ZeroParams, true).unwrap();
        planner.config.gaps.gaps = gap_seconds(1, true);
        for _ in 0..150 {
            planner.parameters_update(&mut ZeroParams).unwrap();
        }
        assert_eq!(planner.config.gaps.gaps, gap_seconds(1, true));
        assert_eq!(planner.config.gaps.decel_boost, 0.20);
    }

    #[test]
    fn junction_assist_caps_max_acceleration_at_0_8() {
        let mut planner = CarrotPlanner::new(&mut ZeroParams).unwrap();
        let uncapped = planner.acceleration(12.0).unwrap();
        assert!(uncapped > 0.8);
        planner.vehicle_navi_junction_accel_limited = true;
        let capped = planner.acceleration(12.0).unwrap();
        assert!((capped - 0.8).abs() < 1e-9);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Settings {
        corrupt: bool,
    }

    impl Parameters for Settings {
        fn integer(&mut self, _: &'static str) -> Result<i32, Error> {
            Ok(0)
        }

        fn float(&mut self, key: &'static str) -> Result<f64, Error> {
            if self.corrupt {
                return Ok(match key {
                    "StopDistanceCarrot" => 0.,
                    "CruiseMaxVals4" | "TrafficStopDistanceAdjust" => f64::NAN,
                    "TFollowDecelBoost" | "AChangeCostStarting" => f64::INFINITY,
                    "DynamicTFollowLC" => f64::NAN,
                    _ => 50.,
                });
            }
            Ok(match key {
                "StopDistanceCarrot" => 550.,
                "TrafficStopDistanceAdjust" => -150.,
                "AChangeCostStarting" => 10.,
                "TFollowDecelBoost" => 75.,
                "DynamicTFollowLC" => 90.,
                _ => 125.,
            })
        }
    }

    #[test]
    fn corrupt_values_keep_complete_curves_and_signed_stop_adjustment() -> Result<(), Error> {
        let mut params = Settings { corrupt: false };
        let mut planner = CarrotPlanner::new(&mut params)?;
        for corrupt in [false, true, false] {
            params.corrupt = corrupt;
            for frame in [19, 29, 39] {
                planner.params_count = frame;
                planner.parameters_update(&mut params)?;
            }
            // ssikssik-pilot snapshots TFollowPreset at startup.
            assert_eq!(planner.config.gaps.gaps, [1.10, 1.20, 1.40, 1.60]);
            assert_eq!(planner.config.gaps.decel_boost, 0.75);
            let ratio = if corrupt { 1. } else { 0.9 };
            assert_eq!(planner.config.lane_change_ratio, ratio);
            assert_eq!(planner.config.cruise_maximum, [1.25; 7]);
            assert_eq!(planner.config.stop_distance, 5.5);
            assert_eq!(planner.config.change_cost_starting, 10.);
            assert_eq!(planner.config.traffic_stop_adjust, -1.5);
        }
        Ok(())
    }

    #[test]
    fn missing_or_zero_legacy_keys_preserve_cruise_accel_and_lead_response() -> Result<(), Error> {
        struct MissingLegacy;
        impl Parameters for MissingLegacy {
            fn integer(&mut self, key: &'static str) -> Result<i32, Error> {
                Ok(match key {
                    "MyDrivingMode" => 3,
                    "LeadAccelResponse" => 3,
                    _ => 0,
                })
            }
            fn float(&mut self, _: &'static str) -> Result<f64, Error> {
                Ok(0.)
            }
            fn optional_integer(&mut self, key: &'static str) -> Result<Option<i32>, Error> {
                Ok(match key {
                    "LeadAccelResponse" => Some(3),
                    _ => None,
                })
            }
            fn optional_float(&mut self, _: &'static str) -> Result<Option<f64>, Error> {
                Ok(None)
            }
        }

        let mut params = MissingLegacy;
        let mut planner = CarrotPlanner::new(&mut params)?;
        for frame in [9, 19, 29, 39] {
            planner.params_count = frame;
            planner.parameters_update(&mut params)?;
        }
        assert_eq!(
            planner.config.cruise_maximum,
            [1.6, 1.6, 1.2, 1., 0.8, 0.7, 0.6]
        );
        assert!(planner.acceleration(5.)? > 1.0);
        assert_eq!(planner.config.response_base, 3);
        assert_eq!(planner.config.response_overrides, [-1; 4]);
        assert_eq!(
            crate::following::response_for_gap(
                planner.config.response_base,
                &planner.config.response_overrides,
                crate::types::Personality::Aggressive,
            ),
            3
        );
        assert_eq!(planner.config.lane_change_ratio, 1.);
        assert_eq!(planner.config.navigation_decel, 1.5);
        assert_eq!(planner.config.traffic_light_mode, 2);
        assert_eq!(planner.config.stop_go_stop_strength, 5);
        assert_eq!(planner.config.stop_go_start_strength, 5);
        Ok(())
    }
}
