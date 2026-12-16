use crate::fan::FanController;
use openpilot_hardware_control::{next_cpu_thermal_cap, normalize_clock_mode};
use openpilot_runtime_core::filters::FirstOrderFilter;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct Input {
    pub now: f64,
    pub frame: i64,
    pub panda_updated: bool,
    pub panda_present: bool,
    pub panda_receive_time: f64,
    pub ignition: bool,
    pub in_car: bool,
    pub cycle_requested: bool,
    pub offroad_temperature: f64,
    pub pmic_temperature: f64,
    pub startup: BTreeMap<String, bool>,
    pub booted: bool,
    pub tesla: bool,
    pub brightness: f64,
    pub cpu_clock_mode: i32,
    pub gpu_clock_mode: i32,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct ClockModeApply {
    pub cpu_mode: i32,
    pub gpu_mode: i32,
    pub thermal_capped: bool,
    pub log: bool,
}
#[derive(Debug, Serialize)]
pub struct Output {
    pub started: bool,
    pub started_ts: Option<f64>,
    pub thermal: u16,
    pub max_temperature: f64,
    pub offroad_temperature: f64,
    pub fan: i32,
    pub power_save: bool,
    pub power_save_changed: bool,
    pub cpu_thermal_capped: bool,
    pub cpu_clock_mode: i32,
    pub gpu_clock_mode: i32,
    pub apply_clock_modes: Option<ClockModeApply>,
    pub temperature_alert: bool,
    pub reset_engaged: bool,
    pub rising_edge: bool,
    pub should_start: bool,
    pub startup_changed: bool,
    pub block_duration: Option<f64>,
}
pub fn next_thermal_status(
    current: u16,
    all_temp: f64,
    offroad_temp: f64,
    offroad_for_5_min: bool,
) -> u16 {
    let current = current.min(3);
    if offroad_for_5_min && offroad_temp > 75. {
        3
    } else {
        let (low, high) = match current {
            0 => (None, Some(80.)),
            1 => (Some(75.), Some(96.)),
            2 => (Some(88.), Some(107.)),
            _ => (Some(94.), None),
        };
        if low.is_some_and(|v| all_temp < v) {
            current - 1
        } else if high.is_some_and(|v| all_temp > v) {
            current + 1
        } else {
            current
        }
    }
}
pub struct Policy {
    pub ignition: bool,
    pub in_car: bool,
    pub started_ts: Option<f64>,
    pub off_ts: Option<f64>,
    pub started_seen: bool,
    pub thermal: u16,
    pub count: u64,
    pub onroad: BTreeMap<String, bool>,
    pub startup: BTreeMap<String, bool>,
    pub startup_previous: BTreeMap<String, bool>,
    blocked_ts: Option<f64>,
    cycle_frame: i64,
    temperature_good: bool,
    booted: bool,
    previous_start: bool,
    power_save: bool,
    cpu_thermal_capped: bool,
    cpu_clock_mode: i32,
    gpu_clock_mode: i32,
    all_filter: FirstOrderFilter,
    offroad_filter: FirstOrderFilter,
    fan: FanController,
}
impl Policy {
    pub fn new(device: &str) -> Self {
        Self {
            ignition: false,
            in_car: false,
            started_ts: None,
            off_ts: None,
            started_seen: false,
            thermal: 1,
            count: 0,
            onroad: BTreeMap::new(),
            startup: BTreeMap::new(),
            startup_previous: BTreeMap::new(),
            blocked_ts: None,
            cycle_frame: 0,
            temperature_good: true,
            booted: false,
            previous_start: false,
            power_save: false,
            cpu_thermal_capped: false,
            cpu_clock_mode: 0,
            gpu_clock_mode: 0,
            all_filter: FirstOrderFilter::new(0., 5., 0.5, false),
            offroad_filter: FirstOrderFilter::new(0., 5., 0.5, false),
            fan: FanController::new(2, device),
        }
    }
    /// Panda polling runs at 10 Hz; expensive updates run at 2 Hz and on ignition edges.
    pub fn poll(&mut self, input: &Input) -> (bool, bool) {
        if input.cycle_requested {
            self.cycle_frame = input.frame;
        }
        let mut timed_out = false;
        if input.panda_updated && input.panda_present {
            self.ignition = input.ignition;
            self.in_car = input.in_car;
        } else if input.now - input.panda_receive_time > 5. && self.ignition {
            self.ignition = false;
            timed_out = true;
        }
        self.onroad.insert("ignition".into(), self.ignition);
        self.onroad.insert(
            "not_onroad_cycle".into(),
            input.frame - self.cycle_frame >= 10,
        );
        self.onroad
            .insert("device_temp_good".into(), self.temperature_good);
        let edge = self.started_ts.is_some() != self.onroad.values().all(|v| *v);
        (input.frame % 5 == 0 || edge, timed_out)
    }
    pub fn booted(&self) -> bool {
        self.booted
    }
    pub fn step(&mut self, input: &Input) -> Output {
        let off = self.offroad_filter.update(input.offroad_temperature);
        let all = self
            .all_filter
            .update(input.offroad_temperature.max(input.pmic_temperature));
        let fan = self.fan.update(all, self.ignition);
        let off_five = self.started_ts.is_none()
            && (!self.started_seen || self.off_ts.is_none_or(|t| input.now - t > 300.));
        self.thermal = next_thermal_status(self.thermal, all, off, off_five);
        self.startup = input.startup.clone();
        self.booted |= input.booted;
        self.startup.insert("device_booted".into(), self.booted);
        self.startup
            .insert("device_temp_engageable".into(), self.thermal < 2);
        self.temperature_good = self.thermal < 3;
        self.onroad
            .insert("device_temp_good".into(), self.temperature_good);
        let mut start = self.onroad.values().all(|v| *v);
        if self.started_ts.is_none() {
            start &= self.startup.values().all(|v| *v);
        }
        let reset_engaged = start != self.previous_start || self.count == 0;
        let power_save = !input.tesla && !self.ignition && input.brightness < 1e-3;
        let power_save_changed = power_save != self.power_save || self.count == 0;
        self.power_save = power_save;
        let new_cpu_mode = normalize_clock_mode(input.cpu_clock_mode);
        let new_gpu_mode = normalize_clock_mode(input.gpu_clock_mode);
        let thermal_u8 = u8::try_from(self.thermal).unwrap_or(u8::MAX);
        let mut apply_clock_modes = None;
        if power_save_changed {
            self.cpu_clock_mode = new_cpu_mode;
            self.gpu_clock_mode = new_gpu_mode;
            if !power_save {
                self.cpu_thermal_capped = next_cpu_thermal_cap(false, all as f32, thermal_u8);
                if self.cpu_thermal_capped {
                    apply_clock_modes = Some(ClockModeApply {
                        cpu_mode: self.cpu_clock_mode,
                        gpu_mode: self.gpu_clock_mode,
                        thermal_capped: true,
                        log: false,
                    });
                }
            }
        } else if !power_save {
            let new_cap = next_cpu_thermal_cap(self.cpu_thermal_capped, all as f32, thermal_u8);
            if new_cap != self.cpu_thermal_capped
                || new_cpu_mode != self.cpu_clock_mode
                || new_gpu_mode != self.gpu_clock_mode
            {
                self.cpu_thermal_capped = new_cap;
                self.cpu_clock_mode = new_cpu_mode;
                self.gpu_clock_mode = new_gpu_mode;
                apply_clock_modes = Some(ClockModeApply {
                    cpu_mode: new_cpu_mode,
                    gpu_mode: new_gpu_mode,
                    thermal_capped: new_cap,
                    log: true,
                });
            }
        }
        let mut block_duration = None;
        let mut startup_changed = false;
        if start {
            self.off_ts = None;
            if self.started_ts.is_none() {
                self.started_ts = Some(input.now);
                self.started_seen = true;
                block_duration = self.blocked_ts.map(|ts| input.now - ts);
            }
            self.blocked_ts = None;
        } else {
            if self.ignition && self.startup != self.startup_previous {
                startup_changed = true;
                self.startup_previous = self.startup.clone();
                self.blocked_ts = Some(input.now);
            }
            self.started_ts = None;
            if self.off_ts.is_none() {
                self.off_ts = Some(input.now);
            }
        }
        let rising_edge = start && !self.previous_start;
        self.previous_start = start;
        self.count += 1;
        Output {
            started: self.started_ts.is_some(),
            started_ts: self.started_ts,
            thermal: self.thermal,
            max_temperature: all,
            offroad_temperature: off,
            fan,
            power_save,
            power_save_changed,
            cpu_thermal_capped: self.cpu_thermal_capped,
            cpu_clock_mode: self.cpu_clock_mode,
            gpu_clock_mode: self.gpu_clock_mode,
            apply_clock_modes,
            temperature_alert: (!self.temperature_good || self.thermal >= 2) && self.ignition,
            reset_engaged,
            rising_edge,
            should_start: start,
            startup_changed,
            block_duration,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use openpilot_hardware_control::{
        THERMAL_STATUS_DANGER, THERMAL_STATUS_GREEN, THERMAL_STATUS_RED, THERMAL_STATUS_YELLOW,
    };

    #[test]
    fn pmic_overheat_stops_at_danger_and_restarts_only_below_red() {
        let mut policy = Policy::new("mici");
        let mut input = Input {
            frame: 10,
            now: 1.,
            panda_present: true,
            panda_updated: true,
            ignition: true,
            booted: true,
            offroad_temperature: 35.,
            ..Input::default()
        };
        let mut sample = |pmic| {
            input.pmic_temperature = pmic;
            assert!(policy.poll(&input).0);
            let out = policy.step(&input);
            input.frame += 5;
            input.now += 0.5;
            out
        };

        let initial = sample(75.);
        assert!(initial.started && initial.rising_edge);
        let mut transitions = vec![];
        let mut previous = initial.thermal;
        for temperature in [115., 35.] {
            for _ in 0..60 {
                let out = sample(temperature);
                assert!(!out.power_save && out.fan >= 30);
                assert_eq!(out.temperature_alert, out.thermal >= 2);
                if out.thermal != previous {
                    transitions.push((out.thermal, out.started, out.reset_engaged, out.rising_edge));
                    previous = out.thermal;
                }
            }
        }
        assert_eq!(
            transitions,
            [
                (2, true, false, false),
                (3, false, true, false),
                (2, false, false, false),
                (1, true, true, true),
                (0, true, false, false),
            ]
        );
    }

    #[test]
    fn thermal_stop_cooldown_and_panda_loss() {
        let mut policy = Policy::new("mici");
        let mut input = Input {
            frame: 10,
            now: 1.,
            panda_present: true,
            panda_updated: true,
            booted: true,
            offroad_temperature: 35.,
            ..Input::default()
        };
        policy.poll(&input);
        let idle = policy.step(&input);
        assert!(idle.power_save && !idle.started);
        input.ignition = true;
        policy.poll(&input);
        let drive = policy.step(&input);
        assert!(drive.started && drive.rising_edge && !drive.power_save);
        for hot in [true, false] {
            input.offroad_temperature = if hot { 120. } else { 35. };
            for _ in 0..120 {
                input.frame += 5;
                input.now += 0.5;
                policy.poll(&input);
                policy.step(&input);
            }
            let out = policy.step(&input);
            assert_eq!(out.started, !hot);
            assert_eq!(out.temperature_alert, hot);
        }
        input.panda_updated = false;
        input.panda_receive_time = input.now - 5.;
        assert!(!policy.poll(&input).1);
        input.now += 0.1;
        assert!(policy.poll(&input).1);
        let stopped = policy.step(&input);
        assert!(!stopped.started && stopped.reset_engaged && stopped.power_save);
    }

    #[test]
    fn next_cpu_thermal_cap_hysteresis_boundaries() {
        // Below or equal to 70C on green always clears cap.
        assert!(!next_cpu_thermal_cap(false, 69.99, THERMAL_STATUS_GREEN));
        assert!(!next_cpu_thermal_cap(true, 69.99, THERMAL_STATUS_GREEN));
        assert!(!next_cpu_thermal_cap(false, 70.0, THERMAL_STATUS_GREEN));
        assert!(!next_cpu_thermal_cap(true, 70.0, THERMAL_STATUS_GREEN));

        // Open hysteresis band (70.0, 80.0) on green preserves prior cap state.
        for temp in [70.01_f32, 74.0, 75.0, 79.99] {
            assert!(!next_cpu_thermal_cap(false, temp, THERMAL_STATUS_GREEN));
            assert!(next_cpu_thermal_cap(true, temp, THERMAL_STATUS_GREEN));
        }

        // At or above 80C on green always asserts cap.
        assert!(next_cpu_thermal_cap(false, 80.0, THERMAL_STATUS_GREEN));
        assert!(next_cpu_thermal_cap(true, 80.0, THERMAL_STATUS_GREEN));
        assert!(next_cpu_thermal_cap(false, 80.01, THERMAL_STATUS_GREEN));

        // Any non-green thermal status always asserts cap regardless of temperature.
        for status in [
            THERMAL_STATUS_YELLOW,
            THERMAL_STATUS_RED,
            THERMAL_STATUS_DANGER,
        ] {
            assert!(next_cpu_thermal_cap(false, 25.0, status));
            assert!(next_cpu_thermal_cap(false, 70.0, status));
            assert!(next_cpu_thermal_cap(true, 70.0, status));
        }
    }

    #[test]
    fn thermal_four_band_strict_boundaries() {
        // Verify all 6 strict inequalities (80 / 75 / 96 / 88 / 107 / 94) via both
        // next_thermal_status and first-sample Policy::step (where filter initializes exactly).
        let cases = [
            // (start_band, temp, expected_band)
            (0, 80.0, 0),
            (0, 80.01, 1),
            (1, 75.0, 1),
            (1, 74.99, 0),
            (1, 96.0, 1),
            (1, 96.01, 2),
            (2, 88.0, 2),
            (2, 87.99, 1),
            (2, 107.0, 2),
            (2, 107.01, 3),
            (3, 94.0, 3),
            (3, 93.99, 2),
            (3, 150.0, 3),
        ];
        for (start, temp, expected) in cases {
            assert_eq!(
                next_thermal_status(start, temp, temp, false),
                expected,
                "start={start} temp={temp}"
            );
            let mut policy = Policy::new("mici");
            policy.thermal = start;
            policy.started_ts = Some(0.0);
            policy.started_seen = true;
            let input = Input {
                frame: 10,
                now: 1.0,
                panda_present: true,
                panda_updated: true,
                ignition: true,
                booted: true,
                offroad_temperature: temp,
                pmic_temperature: temp,
                ..Input::default()
            };
            policy.poll(&input);
            let out = policy.step(&input);
            assert_eq!(out.thermal, expected, "policy start={start} temp={temp}");
        }

        // Cooling from danger steps down by at most one band per tick.
        let mut band = 3;
        for expected in [2, 1, 0, 0] {
            band = next_thermal_status(band, 40.0, 40.0, false);
            assert_eq!(band, expected);
        }
    }

    #[test]
    fn offroad_five_minute_danger_rule() {
        // Before ever starting (started_seen == false), offroad > 75C triggers danger immediately,
        // while exact 75.0C does not.
        for (temp, expected) in [(75.0, 1), (75.01, 3)] {
            let mut policy = Policy::new("mici");
            let input = Input {
                frame: 10,
                now: 1.0,
                panda_present: true,
                panda_updated: true,
                booted: true,
                offroad_temperature: temp,
                ..Input::default()
            };
            policy.poll(&input);
            assert_eq!(policy.step(&input).thermal, expected);
        }

        // After driving and going offroad (started_seen == true), require strictly > 300s offroad
        // and offroad_temperature strictly > 75.0C (PMIC does not trigger the offroad override).
        let run_after_drive = |off_elapsed: f64, off_temp: f64, pmic_temp: f64| -> u16 {
            let mut policy = Policy::new("mici");
            policy.thermal = 0;
            policy.started_seen = true;
            policy.started_ts = None;
            policy.off_ts = Some(100.0);
            let input = Input {
                frame: 10,
                now: 100.0 + off_elapsed,
                panda_present: true,
                panda_updated: true,
                booted: true,
                offroad_temperature: off_temp,
                pmic_temperature: pmic_temp,
                ..Input::default()
            };
            policy.poll(&input);
            policy.step(&input).thermal
        };

        assert_eq!(run_after_drive(300.0, 80.0, 0.0), 0); // exact 300s is not > 300s
        assert_eq!(run_after_drive(300.1, 75.0, 0.0), 0); // exact 75.0C is not > 75C
        assert_eq!(run_after_drive(300.1, 75.1, 0.0), 3); // > 300s and > 75C -> danger
        assert_eq!(run_after_drive(300.1, 70.0, 85.0), 1); // PMIC alone uses normal band (0->1)
    }

    #[test]
    fn clock_mode_policy_transitions() {
        // 1. Awake startup when hot immediately requests a thermal-capped apply (no warning log).
        {
            let mut policy = Policy::new("mici");
            let input = Input {
                frame: 10,
                now: 1.0,
                panda_present: true,
                panda_updated: true,
                ignition: true,
                booted: true,
                offroad_temperature: 82.0,
                cpu_clock_mode: 2,
                gpu_clock_mode: 1,
                ..Input::default()
            };
            policy.poll(&input);
            let out = policy.step(&input);
            assert!(out.power_save_changed && !out.power_save);
            assert!(out.cpu_thermal_capped);
            assert_eq!(
                out.apply_clock_modes,
                Some(ClockModeApply {
                    cpu_mode: 2,
                    gpu_mode: 1,
                    thermal_capped: true,
                    log: false,
                })
            );
        }

        // 2. Awake startup when cool delegates initial apply to set_power_save(false),
        // then responds to mode changes, invalid fallback, hysteresis cap ON/OFF, and sleep/wake.
        let mut policy = Policy::new("mici");
        let mut input = Input {
            frame: 10,
            now: 1.0,
            panda_present: true,
            panda_updated: true,
            ignition: true,
            booted: true,
            offroad_temperature: 60.0,
            cpu_clock_mode: 2,
            gpu_clock_mode: 1,
            ..Input::default()
        };
        policy.poll(&input);
        let startup = policy.step(&input);
        assert!(startup.power_save_changed && !startup.power_save);
        assert_eq!(startup.thermal, 0);
        assert!(!startup.cpu_thermal_capped);
        assert_eq!((startup.cpu_clock_mode, startup.gpu_clock_mode), (2, 1));
        assert_eq!(startup.apply_clock_modes, None);

        // Steady-state mode changes while awake apply with warning log.
        input.frame += 5;
        input.now += 0.5;
        input.cpu_clock_mode = 1;
        policy.poll(&input);
        let cpu_changed = policy.step(&input);
        assert_eq!(
            cpu_changed.apply_clock_modes,
            Some(ClockModeApply {
                cpu_mode: 1,
                gpu_mode: 1,
                thermal_capped: false,
                log: true,
            })
        );

        input.frame += 5;
        input.now += 0.5;
        input.gpu_clock_mode = 2;
        policy.poll(&input);
        let gpu_changed = policy.step(&input);
        assert_eq!(
            gpu_changed.apply_clock_modes,
            Some(ClockModeApply {
                cpu_mode: 1,
                gpu_mode: 2,
                thermal_capped: false,
                log: true,
            })
        );

        // Invalid out-of-range mode normalizes to 0 and triggers apply.
        input.frame += 5;
        input.now += 0.5;
        input.cpu_clock_mode = 99;
        policy.poll(&input);
        let invalid_mode = policy.step(&input);
        assert_eq!(
            invalid_mode.apply_clock_modes,
            Some(ClockModeApply {
                cpu_mode: 0,
                gpu_mode: 2,
                thermal_capped: false,
                log: true,
            })
        );

        // Unchanged awake tick emits no redundant apply.
        input.frame += 5;
        input.now += 0.5;
        input.cpu_clock_mode = -1; // also normalizes to 0
        policy.poll(&input);
        assert_eq!(policy.step(&input).apply_clock_modes, None);

        // Heat up across 80C -> triggers thermal cap ON.
        input.cpu_clock_mode = 2;
        input.offroad_temperature = 100.0;
        let mut capped_event = None;
        for _ in 0..30 {
            input.frame += 5;
            input.now += 0.5;
            policy.poll(&input);
            let out = policy.step(&input);
            if let Some(apply) = out.apply_clock_modes.filter(|apply| apply.thermal_capped) {
                capped_event = Some(apply);
                break;
            }
        }
        assert_eq!(
            capped_event,
            Some(ClockModeApply {
                cpu_mode: 2,
                gpu_mode: 2,
                thermal_capped: true,
                log: true,
            })
        );

        // Cool into hysteresis band (70..80C) on green: cap stays active with no re-apply.
        input.offroad_temperature = 73.0;
        let mut saw_hysteresis_hold = false;
        for _ in 0..40 {
            input.frame += 5;
            input.now += 0.5;
            policy.poll(&input);
            let out = policy.step(&input);
            if out.thermal == 0 && out.max_temperature > 70.0 && out.max_temperature < 80.0 {
                assert!(out.cpu_thermal_capped);
                assert_eq!(out.apply_clock_modes, None);
                saw_hysteresis_hold = true;
            }
        }
        assert!(saw_hysteresis_hold);

        // Cool below 70C on green: cap releases and restores configured modes.
        input.offroad_temperature = 50.0;
        let mut uncapped_event = None;
        for _ in 0..40 {
            input.frame += 5;
            input.now += 0.5;
            policy.poll(&input);
            let out = policy.step(&input);
            if let Some(apply) = out.apply_clock_modes {
                uncapped_event = Some(apply);
                break;
            }
        }
        assert_eq!(
            uncapped_event,
            Some(ClockModeApply {
                cpu_mode: 2,
                gpu_mode: 2,
                thermal_capped: false,
                log: true,
            })
        );

        // Entering power_save suppresses clock-mode applies even when modes/temp change asleep.
        input.ignition = false;
        input.brightness = 0.0;
        input.frame += 5;
        input.now += 0.5;
        policy.poll(&input);
        let sleep_edge = policy.step(&input);
        assert!(sleep_edge.power_save && sleep_edge.power_save_changed);
        assert_eq!(sleep_edge.apply_clock_modes, None);

        input.cpu_clock_mode = 1;
        input.gpu_clock_mode = 0;
        input.offroad_temperature = 100.0;
        for _ in 0..20 {
            input.frame += 5;
            input.now += 0.5;
            policy.poll(&input);
            let asleep = policy.step(&input);
            assert!(asleep.power_save);
            assert_eq!(asleep.apply_clock_modes, None);
        }

        // Waking up while hot immediately applies thermal_capped=true after set_power_save(false).
        input.brightness = 50.0;
        input.frame += 5;
        input.now += 0.5;
        policy.poll(&input);
        let wake_hot = policy.step(&input);
        assert!(!wake_hot.power_save && wake_hot.power_save_changed);
        assert!(wake_hot.cpu_thermal_capped);
        assert_eq!(
            wake_hot.apply_clock_modes,
            Some(ClockModeApply {
                cpu_mode: 1,
                gpu_mode: 0,
                thermal_capped: true,
                log: false,
            })
        );

        // Going back to sleep while capped, cooling into the (70..80C) green band, and waking up
        // evaluates next_cpu_thermal_cap(false, ...) so stale pre-sleep cap is cleared.
        input.brightness = 0.0;
        input.offroad_temperature = 73.0;
        for _ in 0..60 {
            input.frame += 5;
            input.now += 0.5;
            policy.poll(&input);
            policy.step(&input);
        }
        input.brightness = 50.0;
        input.frame += 5;
        input.now += 0.5;
        policy.poll(&input);
        let wake_mid = policy.step(&input);
        assert!(!wake_mid.power_save && wake_mid.power_save_changed);
        assert_eq!(wake_mid.thermal, 0);
        assert!(wake_mid.max_temperature > 70.0 && wake_mid.max_temperature < 80.0);
        assert!(!wake_mid.cpu_thermal_capped);
        assert_eq!(wake_mid.apply_clock_modes, None);
    }
}
