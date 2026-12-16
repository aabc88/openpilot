use super::*;
use crate::{
    callbacks::{self, AlertParams},
    car_specific::CarSpecificParams,
    controller::{
        car_frame::CarFrame,
        config::{Config, Mode},
        effects::Personality,
    },
};
use openpilot_cereal::car_capnp::car_params;
use openpilot_logging::Fields;
use openpilot_messaging::state::Options;
use openpilot_msgq::VisionStream;

#[derive(Default)]
struct Params {
    disengage_on_accelerator: bool,
    now: f64,
    writes: Vec<(String, bool)>,
    removed: Vec<String>,
    offroad: Vec<String>,
    durable: ImpactStore,
    volatile: ImpactStore,
}
impl AlertParams for Params {
    fn text(&mut self, _: &str) -> Result<Option<String>, callbacks::Error> {
        Ok(None)
    }
    fn integer(&mut self, _: &str) -> Result<i32, callbacks::Error> {
        Ok(2)
    }
    fn boolean(&mut self, name: &str) -> Result<bool, callbacks::Error> {
        Ok(name == "DisengageOnAccelerator" && self.disengage_on_accelerator)
    }
}
impl CarSpecificParams for Params {
    type Error = callbacks::Error;
    fn get_bool(&mut self, _: &str) -> Result<bool, Self::Error> {
        Ok(false)
    }
    fn put_bool(&mut self, key: &str, value: bool) -> Result<(), Self::Error> {
        self.writes.push((key.into(), value));
        Ok(())
    }
}
impl Effects for Params {
    fn impact_update(
        &mut self,
        impact: &mut openpilot_impact_dashcam::ImpactDashcam,
        now: f64,
        allowed: bool,
        trigger: bool,
        quiet: Option<bool>,
        details: serde_json::Value,
    ) -> Result<(), Error> {
        impact.update(
            now,
            allowed,
            trigger,
            quiet,
            details,
            &mut self.durable,
            &mut self.volatile,
        )?;
        Ok(())
    }
    fn presence(&mut self, _: &str) -> Result<bool, Error> {
        Ok(false)
    }
    fn wide_camera(&mut self) -> Result<bool, Error> {
        Ok(false)
    }
    fn personality(&mut self) -> Result<Personality, Error> {
        Ok(Personality::standard())
    }
    fn remove(&mut self, key: &str) -> Result<(), Error> {
        self.removed.push(key.into());
        Ok(())
    }
    fn offroad(&mut self, key: &str, _: Option<&str>) -> Result<(), Error> {
        self.offroad.push(key.into());
        Ok(())
    }
    fn event(&mut self, _: &str, _: Fields) -> Result<(), Error> {
        Ok(())
    }
    fn monotonic(&mut self) -> f64 {
        self.now
    }
    fn timestamp(&mut self) -> Result<u64, Error> {
        Ok((self.now * 1e9) as u64)
    }
    fn available_streams(&mut self) -> Result<Vec<VisionStream>, Error> {
        Ok(vec![])
    }
}
fn fixture() -> (Controller, Params, State) {
    let mut cp = capnp::message::Builder::new_default();
    cp.init_root::<car_params::Builder>();
    let config = Config::read(cp.get_root_as_reader().unwrap()).unwrap();
    let mode = Mode {
        replay: false,
        simulation: false,
        testing_closet: false,
        device_type: "tici".into(),
        nvme_present: false,
        branch: "dev-md".into(),
    };
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../../openpilot/selfdrive/ui/translations");
    let language = openpilot_ui_framework::multilang::Multilang::new(&root, Some("en")).unwrap();
    let mut params = Params {
        now: 1.,
        ..Params::default()
    };
    let mut controller = Controller::new(config, (mode, language), &mut params).unwrap();
    controller.events.clear();
    params.removed.clear();
    let state = State::new(
        &["driverMonitoringState"],
        Options {
            ignore_frequency: vec!["driverMonitoringState".into()],
            ..Options::default()
        },
    )
    .unwrap();
    (controller, params, state)
}
fn packet(now: f64, disabled: bool, locked: bool) -> Vec<u8> {
    let mut m = capnp::message::Builder::new_default();
    let mut root = m.init_root::<log_capnp::event::Builder>();
    root.set_valid(true);
    root.set_log_mono_time((now * 1e9) as u64);
    let mut dm = root.init_driver_monitoring_state();
    dm.set_dm2_disabled(disabled);
    dm.set_lockout(locked);
    dm.set_alert_level(log_capnp::driver_monitoring_state::AlertLevel::Two);
    dm.init_vision_policy_state()
        .set_uncertain_offroad_alert_percent(100);
    capnp::serialize::write_message_to_words(&m)
}
#[test]
fn dm_published_mode_overrides_retired_disable_setting_and_persists_lock_and_release() {
    let (mut c, mut effects, mut state) = fixture();
    state.update(1., &[packet(1., false, true)]).unwrap();
    c.driver_monitoring(&state, &mut effects).unwrap();
    assert!(c.events.names().contains(&E::TooDistracted));
    assert_eq!(effects.writes, vec![("DriverTooDistracted".into(), true)]);
    effects.now = 1.05;
    state.update(1.05, &[packet(1.05, false, false)]).unwrap();
    c.driver_monitoring(&state, &mut effects).unwrap();
    assert_eq!(
        effects.writes.last(),
        Some(&("DriverTooDistracted".into(), false))
    );
}
#[test]
fn disabling_dm_clears_uncertainty_once_and_suppresses_attention_events() {
    let (mut c, mut effects, mut state) = fixture();
    state.update(1., &[packet(1., false, false)]).unwrap();
    c.driver_monitoring(&state, &mut effects).unwrap();
    assert!(c.dm_uncertain_alerted);
    c.events.clear();
    state.update(1.05, &[packet(1.05, true, true)]).unwrap();
    c.driver_monitoring(&state, &mut effects).unwrap();
    assert!(!c.dm_uncertain_alerted);
    assert!(c.events.names().is_empty());
    assert_eq!(effects.removed, vec!["Offroad_DriverMonitoringUncertain"]);
    c.driver_monitoring(&state, &mut effects).unwrap();
    assert_eq!(effects.removed.len(), 1);
}
#[test]
fn stale_dm_lockout_cannot_write_persistent_state() {
    let (mut c, mut effects, mut state) = fixture();
    effects.now = 2.;
    state.update(2., &[packet(1., false, true)]).unwrap();
    c.driver_monitoring(&state, &mut effects).unwrap();
    assert!(effects.writes.is_empty());
}
#[test]
fn driver_camera_is_not_a_controls_readiness_dependency_but_dm_service_is() {
    let (c, _, _) = fixture();
    let (names, options) = c.subscription();
    assert!(!names.contains(&"driverCameraState"));
    assert!(names.contains(&"driverMonitoringState"));
    assert!(!options
        .ignore_alive
        .iter()
        .any(|s| s == "driverMonitoringState"));
    for wide in [false, true] {
        for retired in [0, 1, 2] {
            for simulation in [false, true] {
                assert!(!crate::helpers::camera_packets(wide, retired, simulation)
                    .contains(&"driverCameraState"));
            }
        }
    }
}
#[test]
fn healthy_fallback_excuses_only_the_driver_model_process() {
    let (mut c, mut effects, _) = fixture();
    let mut names = super::super::BASE_TOPICS.to_vec();
    names.push("roadCameraState");
    let ignore: Vec<_> = names
        .iter()
        .filter(|s| **s != "driverMonitoringState")
        .map(|s| s.to_string())
        .collect();
    let mut state = State::new(
        &names,
        Options {
            ignore_alive: ignore.clone(),
            ignore_valid: ignore.clone(),
            ignore_frequency: names.iter().map(|s| s.to_string()).collect(),
            ..Options::default()
        },
    )
    .unwrap();
    let mut dm = capnp::message::Builder::new_default();
    let mut root = dm.init_root::<log_capnp::event::Builder>();
    root.set_valid(true);
    root.set_log_mono_time(1_000_000_000);
    root.init_driver_monitoring_state()
        .set_camera_unavailable(true);
    let mut manager = capnp::message::Builder::new_default();
    let mut root = manager.init_root::<log_capnp::event::Builder>();
    root.set_valid(true);
    let mut p = root.init_manager_state().init_processes(1).get(0);
    p.set_name("dmonitoringmodeld");
    p.set_running(false);
    p.set_should_be_running(true);
    let bytes = vec![
        capnp::serialize::write_message_to_words(&dm),
        capnp::serialize::write_message_to_words(&manager),
    ];
    state.update(1., &bytes).unwrap();
    state.update(1.01, &bytes).unwrap();
    let cs = crate::controller::car_frame::CarFrame::initial().unwrap();
    c.health_events(cs.state().unwrap(), &state, false, &mut effects)
        .unwrap();
    assert!(!c.events.names().contains(&E::ProcessNotRunning));
    c.events.clear();
    let mut root = dm.get_root::<log_capnp::event::Builder>().unwrap();
    root.set_valid(false);
    state
        .update(1.02, &[capnp::serialize::write_message_to_words(&dm)])
        .unwrap();
    c.health_events(cs.state().unwrap(), &state, false, &mut effects)
        .unwrap();
    assert!(c.events.names().contains(&E::ProcessNotRunning));
}
#[test]
fn unhealthy_startup_keeps_ten_second_model_allowance() {
    let (mut controller, mut effects, _) = fixture();
    controller.initialized = false;
    let (names, options) = controller.subscription();
    let names: Vec<String> = names.into_iter().map(str::to_owned).collect();
    let refs: Vec<&str> = names.iter().map(String::as_str).collect();
    let mut state = State::new(&refs, options).unwrap();
    for frame in 0..602 {
        state.update(frame as f64 * 0.01, &[]).unwrap();
    }
    let cs = crate::controller::car_frame::CarFrame::initial().unwrap();
    controller
        .data_sample(cs.state().unwrap(), &mut state, &mut effects)
        .unwrap();
    assert!(
        !controller.initialized,
        "unhealthy model startup must retain the final-source ten-second allowance"
    );
}

#[test]
fn radar_warning_input_is_optional_and_meb_distance_delay_is_separate() {
    let (controller, _, _) = fixture();
    let (names, options) = controller.subscription();
    assert!(names.contains(&"liveTracks"));
    for ignores in [
        &options.ignore_alive,
        &options.ignore_valid,
        &options.ignore_frequency,
    ] {
        assert!(ignores.iter().any(|n| n == "liveTracks"));
    }
    for (brand, flags, delay, expected) in [
        ("volkswagen", 16, 0.8, 0.),
        ("volkswagen", 0, 0.8, 0.8),
        ("hyundai", 16, 0.3, 0.3),
    ] {
        let mut cp = capnp::message::Builder::new_default();
        let mut value = cp.init_root::<car_params::Builder>();
        value.set_brand(brand);
        value.set_flags(flags);
        value.set_radar_delay(delay);
        let config = Config::read(cp.get_root_as_reader().unwrap()).unwrap();
        assert!((config.front_radar_delay - expected).abs() < 1e-7);
    }
}

#[derive(Default)]
struct ImpactStore(std::collections::BTreeMap<String, Vec<u8>>);
impl openpilot_impact_dashcam::Store for ImpactStore {
    fn get(&mut self, key: &str) -> std::io::Result<Option<Vec<u8>>> {
        Ok(self.0.get(key).cloned())
    }
    fn put(&mut self, key: &str, value: &[u8]) -> std::io::Result<()> {
        self.0.insert(key.into(), value.into());
        Ok(())
    }
    fn remove(&mut self, key: &str) -> std::io::Result<()> {
        self.0.remove(key);
        Ok(())
    }
}
#[test]
fn impact_imu_runtime_gate_rejects_invalid_pose_replay_and_stale_sensors() {
    use openpilot_impact_dashcam::ImpactDashcam;
    for blocked in 0..7 {
        let (mut c, mut p, _) = fixture();
        c.initialized = true;
        c.impact = Some(ImpactDashcam::new(&mut p.durable, &mut p.volatile).unwrap());
        match blocked {
            1 => c.mode.replay = true,
            2 => c.mode.simulation = true,
            3 => c.config.not_car = true,
            4 => c.config.passive = true,
            _ => {}
        }
        let names = [
            "accelerometer",
            "livePose",
            "liveCalibration",
            "deviceState",
        ];
        let mut s = State::new(
            &names,
            Options {
                ignore_frequency: names.iter().map(|n| (*n).into()).collect(),
                ..Options::default()
            },
        )
        .unwrap();
        for (now, stamp) in [(1., 1.), (1.01, 1.01)] {
            p.now = now;
            let mut sensor = capnp::message::Builder::new_default();
            let mut e = sensor.init_root::<log_capnp::event::Builder>();
            e.set_valid(true);
            e.set_log_mono_time((now * 1e9) as u64);
            let mut a = e.init_accelerometer();
            a.set_timestamp((if blocked == 6 { stamp - 1. } else { stamp } * 1e9) as i64);
            a.set_source(log_capnp::sensor_event_data::SensorSource::Lsm6ds3);
            let mut v = a.init_acceleration().init_v(3);
            v.set(0, 9.81);
            v.set(1, 0.);
            v.set(2, -16.);
            let mut pose_message = capnp::message::Builder::new_default();
            let mut e = pose_message.init_root::<log_capnp::event::Builder>();
            e.set_valid(true);
            e.set_log_mono_time((now * 1e9) as u64);
            let mut pose = e.init_live_pose();
            pose.set_timestamp((now * 1e9) as u64);
            pose.set_inputs_o_k(true);
            pose.set_sensors_o_k(true);
            pose.set_posenet_o_k(true);
            pose.init_orientation_n_e_d().set_valid(blocked != 5);
            let mut calibration = capnp::message::Builder::new_default();
            let mut e = calibration.init_root::<log_capnp::event::Builder>();
            e.set_valid(true);
            let mut cal = e.init_live_calibration();
            cal.set_cal_status(log_capnp::live_calibration_data::Status::Calibrated);
            cal.init_rpy_calib(3);
            let mut device = capnp::message::Builder::new_default();
            let mut e = device.init_root::<log_capnp::event::Builder>();
            e.set_valid(true);
            e.init_device_state().set_started(true);
            s.update(
                now,
                &[sensor, pose_message, calibration, device]
                    .iter()
                    .map(capnp::serialize::write_message_to_words)
                    .collect::<Vec<_>>(),
            )
            .unwrap();
            let car = crate::controller::car_frame::CarFrame::initial().unwrap();
            c.update_impact(car.state().unwrap(), &s, &mut p).unwrap();
        }
        assert_eq!(
            c.impact.as_ref().unwrap().pending,
            blocked == 0,
            "gate {blocked}"
        );
    }
}

#[test]
fn road_camera_imu_and_radar_loss_and_recovery_are_observable() {
    let (mut c, mut effects, _) = fixture();
    c.camera_packets = vec!["roadCameraState".into()];
    let (names, mut options) = c.subscription();
    options.ignore_frequency = names.iter().map(|name| name.to_string()).collect();
    let mut state = State::new(&names, options).unwrap();
    let car = crate::controller::car_frame::CarFrame::initial().unwrap();
    let mut events = |now: f64, failure: bool| {
        let mut batch = vec![];
        for name in [
            "roadCameraState",
            "accelerometer",
            "gyroscope",
            "radarState",
        ] {
            if failure && name != "radarState" {
                continue;
            }
            let mut msg = capnp::message::Builder::new_default();
            let mut root = msg.init_root::<log_capnp::event::Builder>();
            root.set_log_mono_time((now * 1e9) as u64);
            root.set_valid(!failure);
            match name {
                "roadCameraState" => {
                    root.init_road_camera_state();
                }
                "accelerometer" => {
                    root.init_accelerometer();
                }
                "gyroscope" => {
                    root.init_gyroscope();
                }
                _ => root
                    .init_radar_state()
                    .init_radar_errors()
                    .set_radar_fault(failure),
            }
            batch.push(capnp::serialize::write_message_to_words(&msg));
        }
        effects.now = now;
        state.update(now, &batch).unwrap();
        c.events.clear();
        c.health_events(car.state().unwrap(), &state, false, &mut effects)
            .unwrap();
        c.motion_events(car.state().unwrap(), &state, &mut effects)
            .unwrap();
        [E::CameraMalfunction, E::SensorDataInvalid, E::RadarFault]
            .map(|e| c.events.names().contains(&e))
    };
    events(1., false);
    assert_eq!(events(1.01, false), [false; 3]);
    assert_eq!(events(1.02, true), [false, false, true]);
    for i in 3..=1001 {
        events(1. + i as f64 * 0.01, true);
    }
    assert_eq!(events(11.02, true), [true; 3]);
    assert_eq!(events(11.03, false), [false; 3]);
}

#[test]
fn pedal_events_follow_edges_standstill_and_accelerator_setting() {
    use openpilot_cereal::car_capnp::car_state;
    let (mut c, mut effects, _) = fixture();
    c.initialized = true;
    let (names, options) = c.subscription();
    let mut state = State::new(&names, options).unwrap();
    state.update(1., &[packet(1., false, false)]).unwrap();
    // Drive update_events with actual consecutive CarState messages. Separate
    // the pedal decision from unrelated missing services in this fixture.
    for gas_mode in [false, true] {
        effects.disengage_on_accelerator = gas_mode;
        for pedal in ["brake", "regen", "gas"] {
            c.previous = CarFrame::initial().unwrap();
            for (pressed, stopped, expected) in [
                (false, true, false),
                (true, true, pedal != "gas" || gas_mode),
                (true, true, false),
                (true, false, pedal != "gas"),
                (false, false, false),
                (true, false, pedal != "gas" || gas_mode),
            ] {
                let mut msg = capnp::message::Builder::new_default();
                let mut cs = msg.init_root::<car_state::Builder>();
                cs.set_can_valid(true);
                cs.set_standstill(stopped);
                cs.set_brake_pressed(pressed && pedal == "brake");
                cs.set_regen_braking(pressed && pedal == "regen");
                cs.set_gas_pressed(pressed && pedal == "gas");
                let frame = CarFrame::read(capnp::serialize::write_message_to_words(&msg)).unwrap();
                c.update_events(frame.state().unwrap(), &state, false, &mut effects)
                    .unwrap();
                assert_eq!(
                    c.events.names().contains(&E::PedalPressed),
                    expected,
                    "{pedal} pressed={pressed} stopped={stopped} gas_mode={gas_mode}"
                );
                c.previous = frame;
            }
        }
    }
}

#[test]
fn single_imu_loss_during_override_requires_fresh_enable_after_cancel() {
    use crate::state::{EventType, State as DriveState};
    for missing_gyro in [false, true] {
        let (mut c, mut effects, _) = fixture();
        let (names, options) = c.subscription();
        let mut state = State::new(&names, options).unwrap();
        let car = CarFrame::initial().unwrap();
        let mut tick = |frame: usize, extra: &[E], expected| {
            let now = 1. + frame as f64 * 0.01;
            let mut batch = vec![];
            for gyro in [true, false] {
                if gyro == missing_gyro && (1..=1002).contains(&frame) {
                    continue;
                }
                let mut msg = capnp::message::Builder::new_default();
                let mut root = msg.init_root::<log_capnp::event::Builder>();
                root.set_valid(true);
                root.set_log_mono_time((now * 1e9) as u64);
                if gyro {
                    root.init_gyroscope();
                } else {
                    root.init_accelerometer();
                }
                batch.push(capnp::serialize::write_message_to_words(&msg));
            }
            effects.now = now;
            state.update(now, &batch).unwrap();
            c.events.clear();
            c.motion_events(car.state().unwrap(), &state, &mut effects)
                .unwrap();
            assert_eq!(
                c.events.names().contains(&E::SensorDataInvalid),
                (1001..=1002).contains(&frame)
            );
            for name in extra {
                c.events.add(*name, false);
            }
            let categories = c
                .events
                .names()
                .iter()
                .flat_map(|name| c.events.categories(*name).map(|item| item.category))
                .collect::<Vec<_>>();
            c.state_machine.update(&categories);
            assert_eq!(c.state_machine.state, expected, "frame {frame}");
            if frame == 1002 {
                assert!(c
                    .state_machine
                    .current_alert_types
                    .contains(&EventType::UserDisable));
            }
        };
        tick(0, &[E::ButtonEnable], DriveState::Enabled);
        for frame in 1..=1000 {
            tick(frame, &[E::SteerOverride], DriveState::Overriding);
        }
        tick(1001, &[E::SteerOverride], DriveState::SoftDisabling);
        tick(1002, &[E::ButtonCancel, E::CanError], DriveState::Disabled);
        tick(1003, &[], DriveState::Disabled);
        tick(1004, &[E::ButtonEnable], DriveState::Enabled);
    }
}

#[test]
fn sleep_warning_emits_only_when_updated_without_active_alert() {
    use log_capnp::driver_monitoring_state::{AlertLevel, MonitoringPolicy};

    let sleep_packet = |now: f64, disabled: bool, level: AlertLevel, warning: bool| {
        let mut msg = capnp::message::Builder::new_default();
        let mut root = msg.init_root::<log_capnp::event::Builder>();
        root.set_valid(true);
        root.set_log_mono_time((now * 1e9) as u64);
        let mut dm = root.init_driver_monitoring_state();
        dm.set_dm2_disabled(disabled);
        dm.set_active_policy(MonitoringPolicy::Vision);
        dm.set_alert_level(level);
        dm.init_vision_policy_state()
            .init_always_on_sleep()
            .set_warning(warning);
        capnp::serialize::write_message_to_words(&msg)
    };

    let (mut c, mut effects, mut state) = fixture();

    // Fresh updated packet with warning=true and AlertLevel::None emits E::SleepWarning.
    state
        .update(1.0, &[sleep_packet(1.0, false, AlertLevel::None, true)])
        .unwrap();
    c.driver_monitoring(&state, &mut effects).unwrap();
    assert!(c.events.names().contains(&E::SleepWarning));

    // Same warning latched on a tick with no new driverMonitoringState (!updated) is suppressed.
    c.events.clear();
    effects.now = 1.01;
    state.update(1.01, &[]).unwrap();
    assert!(!state.topic("driverMonitoringState").unwrap().updated);
    c.driver_monitoring(&state, &mut effects).unwrap();
    assert!(!c.events.names().contains(&E::SleepWarning));

    // Active distraction alert suppresses E::SleepWarning even when updated and warning=true.
    for (i, level) in [AlertLevel::One, AlertLevel::Two, AlertLevel::Three]
        .into_iter()
        .enumerate()
    {
        c.events.clear();
        let now = 1.05 + i as f64 * 0.05;
        effects.now = now;
        state
            .update(now, &[sleep_packet(now, false, level, true)])
            .unwrap();
        c.driver_monitoring(&state, &mut effects).unwrap();
        assert!(
            !c.events.names().contains(&E::SleepWarning),
            "level {level:?} must suppress SleepWarning"
        );
    }

    // Disabled DM suppresses E::SleepWarning.
    c.events.clear();
    effects.now = 1.25;
    state
        .update(1.25, &[sleep_packet(1.25, true, AlertLevel::None, true)])
        .unwrap();
    c.driver_monitoring(&state, &mut effects).unwrap();
    assert!(!c.events.names().contains(&E::SleepWarning));
}
