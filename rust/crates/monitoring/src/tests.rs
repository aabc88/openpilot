use crate::{AlertLevel, AlwaysOnSleepFilter, DriverMonitoring, DriverMonitoring2, Input};
use openpilot_cereal::log_capnp::event;

fn sleep_input(sleep_prob: f64) -> Input {
    let mut input = Input::default();
    input.driver.left.sleep_prob = sleep_prob;
    input
}

#[test]
fn sleep_distraction_uses_half_probability_threshold() {
    let mut dm = DriverMonitoring::new(false, false, false);

    dm.run_step(&sleep_input(0.5)).unwrap();
    assert!(!dm.distracted_types.sleep);
    assert!(!dm.driver_distracted);

    dm.run_step(&sleep_input(0.51)).unwrap();
    assert!(dm.distracted_types.sleep);
    assert!(dm.driver_distracted);

    dm.run_step(&sleep_input(0.75)).unwrap();
    assert!(dm.distracted_types.sleep);
    assert!(dm.driver_distracted);
}

#[test]
fn always_on_sleep_filter_hold_cooldown_cap_and_resets() {
    let mut filter = AlwaysOnSleepFilter::default();

    // 10s hold (200 frames -> not yet, 201st frame -> first warning + 60s cooldown).
    for i in 0..200 {
        filter.update([0., 0., 0.], 0.6, 0.1);
        filter.update_warning(true);
        assert_eq!(filter.frames, i + 1);
        assert!(!filter.warning);
    }
    filter.update([0., 0., 0.], 0.6, 0.1);
    filter.update_warning(true);
    assert_eq!(filter.frames, 201);
    assert!(filter.warning);
    assert_eq!(filter.warning_count, 1);
    assert_eq!(filter.warning_cooldown, 1200);

    // 60s cooldown (1200 frames) before 2nd and 3rd warnings; capped at 3 warnings.
    for expected_count in [2, 3] {
        for remaining in (1..1200).rev() {
            filter.update([0., 0., 0.], 0.6, 0.0);
            filter.update_warning(true);
            assert!(!filter.warning);
            assert_eq!(filter.warning_cooldown, remaining);
        }
        filter.update([0., 0., 0.], 0.6, 0.0);
        filter.update_warning(true);
        assert!(filter.warning);
        assert_eq!(filter.warning_count, expected_count);
        assert_eq!(filter.warning_cooldown, 1200);
    }

    // After 3 warnings and another full 60s cooldown, no 4th warning fires.
    for _ in 0..1200 {
        filter.update([0., 0., 0.], 0.6, 0.0);
        filter.update_warning(true);
        assert!(!filter.warning);
    }
    assert_eq!(filter.warning_count, 3);
    assert_eq!(filter.warning_cooldown, 0);

    // Phone > 0.1 resets frames; phone == 0.1 does not.
    let mut phone_filter = AlwaysOnSleepFilter::default();
    phone_filter.update([0., 0., 0.], 0.6, 0.1);
    assert_eq!(phone_filter.frames, 1);
    phone_filter.update([0., 0., 0.], 0.6, 0.11);
    assert_eq!(phone_filter.frames, 0);

    // Sleep <= 0.5 resets frames.
    phone_filter.update([0., 0., 0.], 0.6, 0.0);
    assert_eq!(phone_filter.frames, 1);
    phone_filter.update([0., 0., 0.], 0.5, 0.0);
    assert_eq!(phone_filter.frames, 0);

    // Pose range > 15 deg resets across all 3 faceOrientation axes (including roll index 2).
    let within = 14.9_f64.to_radians();
    let exceeded = 15.1_f64.to_radians();
    for axis in 0..3 {
        let mut pose_filter = AlwaysOnSleepFilter::default();
        pose_filter.update([0., 0., 0.], 0.6, 0.0);
        let mut ok_pose = [0., 0., 0.];
        ok_pose[axis] = within;
        pose_filter.update(ok_pose, 0.6, 0.0);
        assert_eq!(pose_filter.frames, 2, "axis {axis} within 15 deg");

        let mut wide_pose = [0., 0., 0.];
        wide_pose[axis] = exceeded;
        pose_filter.update(wide_pose, 0.6, 0.0);
        assert_eq!(pose_filter.frames, 0, "axis {axis} exceeding 15 deg");
    }
}

#[test]
fn always_on_sleep_resets_on_engage_toggle_lowspeed_and_camera_loss() {
    let mut dm = DriverMonitoring2::new(false, false, false);
    dm.configure_context(1.0, true, false, false);

    // Engage starts true on first step, then accumulates sleep frames.
    let mut input = sleep_input(0.6);
    input.enabled = true;
    input.driver.left.face_orientation = Some(vec![0., 0., 0.]);
    for _ in 0..10 {
        dm.run_step(&input).unwrap();
    }
    assert_eq!(dm.monitor.always_on_sleep_filter.frames, 10);

    // Toggling enabled resets prior frames before recording the new frame.
    input.enabled = false;
    dm.run_step(&input).unwrap();
    assert_eq!(dm.monitor.always_on_sleep_filter.frames, 1);

    // Low speed resets the filter completely.
    input.car_speed = 2.0;
    dm.run_step(&input).unwrap();
    assert_eq!(dm.monitor.always_on_sleep_filter.frames, 0);

    // Accumulate again at speed, then lose camera via run_without_camera.
    input.car_speed = 20.0;
    for _ in 0..5 {
        dm.run_step(&input).unwrap();
    }
    assert_eq!(dm.monitor.always_on_sleep_filter.frames, 5);
    dm.run_without_camera(false, false, false, false);
    assert_eq!(dm.monitor.always_on_sleep_filter.frames, 0);
    assert!(!dm.monitor.always_on_sleep_filter.warning);
}

#[test]
fn excessive_sleep_alert_1_locks_out_until_restart_and_survives_parked_reset() {
    let mut dm = DriverMonitoring2::new(false, false, false);
    dm.configure_context(1.0, true, false, false);

    let attentive = sleep_input(0.0);
    let sleepy = sleep_input(0.6);

    let trigger_sleep_alert_1 = |dm: &mut DriverMonitoring2| {
        for _ in 0..130 {
            dm.run_step(&sleepy).unwrap();
            if dm.monitor.alert_level == AlertLevel::One {
                return;
            }
        }
        panic!("expected vision AlertLevel::One from sleep");
    };
    let recover = |dm: &mut DriverMonitoring2, frames: usize| {
        for _ in 0..frames {
            dm.run_step(&attentive).unwrap();
        }
        assert_eq!(dm.monitor.alert_level, AlertLevel::None);
    };

    // First Vision None -> One sleep alert increments counter and starts 20s (400-frame) cooldown.
    trigger_sleep_alert_1(&mut dm);
    assert_eq!(dm.monitor.sleep_alert_1_cnt, 1);
    assert_eq!(dm.monitor.sleep_alert_1_cnt_cooldown, 400);
    assert!(!dm.monitor.too_distracted);
    assert!(!dm.monitor.lockout_until_restart());

    // A second alert within the 20s cooldown does not increment sleep_alert_1_cnt.
    recover(&mut dm, 40);
    trigger_sleep_alert_1(&mut dm);
    assert_eq!(dm.monitor.sleep_alert_1_cnt, 1);

    // Reach 15 counted sleep alerts by waiting out the 20s cooldown between triggers.
    for expected in 2..=15 {
        let wait = dm.monitor.sleep_alert_1_cnt_cooldown as usize + 1;
        recover(&mut dm, wait.max(40));
        trigger_sleep_alert_1(&mut dm);
        assert_eq!(dm.monitor.sleep_alert_1_cnt, expected);
    }

    assert!(dm.monitor.too_distracted);
    assert!(dm.monitor.lockout_until_restart());

    // 30-minute lockout_time decay is blocked once sleep_alert_1_cnt >= 15.
    dm.monitor.lockout_time = 36_000;
    for _ in 0..10 {
        dm.run_step(&attentive).unwrap();
    }
    assert!(dm.monitor.too_distracted);
    assert_eq!(dm.monitor.lockout_time, 36_000);

    // Confirmed parked reset clears normal counters but preserves sleep lockout_until_restart.
    dm.monitor.alert_3_cnt = 1;
    assert!(!dm.update_parked_reset(10.0, true));
    assert!(!dm.update_parked_reset(10.2, true));
    assert!(!dm.update_parked_reset(10.4, true));
    assert!(!dm.update_parked_reset(10.6, true));
    assert!(!dm.update_parked_reset(10.8, true));
    assert!(dm.update_parked_reset(11.0, true));
    assert_eq!(dm.monitor.alert_3_cnt, 0);
    assert_eq!(dm.monitor.lockout_time, 0);
    assert_eq!(dm.monitor.sleep_alert_1_cnt, 15);
    assert!(dm.monitor.too_distracted);
    assert!(dm.monitor.lockout_until_restart());

    // Contrast: ordinary alert_3 lockout (sleep_alert_1_cnt < 15) still decays after 30 minutes.
    let mut normal = DriverMonitoring::new(false, false, true);
    normal.lockout_time = 36_000;
    normal.run_step(&attentive).unwrap();
    assert!(!normal.too_distracted);
    assert_eq!(normal.lockout_time, 0);
}

#[test]
fn state_packet_encodes_sleep_lockout_and_always_on_sleep_wire_fields() {
    let mut dm = DriverMonitoring2::new(false, false, false);
    dm.configure_context(1.0, true, false, false);

    // Run 201 disengaged sleepy frames at speed so always_on_sleep triggers on frame 201.
    let mut input = sleep_input(0.6);
    input.enabled = false;
    for _ in 0..201 {
        dm.run_step(&input).unwrap();
    }
    assert!(dm.monitor.always_on_sleep_filter.warning);
    assert_eq!(dm.monitor.always_on_sleep_filter.frames, 201);
    assert_eq!(dm.monitor.always_on_sleep_filter.warning_cooldown, 1200);

    dm.monitor.sleep_alert_1_cnt = 15;
    dm.monitor.too_distracted = false; // lockout must still be true via lockoutUntilRestart

    let enabled_bytes = dm.state_packet(true, 1_234_567, false, false, 0.0).unwrap();
    let reader =
        capnp::serialize::read_message(&enabled_bytes[..], Default::default()).unwrap();
    let root = reader.get_root::<event::Reader>().unwrap();
    let event::DriverMonitoringState(state) = root.which().unwrap() else {
        panic!("expected driverMonitoringState");
    };
    let state = state.unwrap();
    assert!(state.get_lockout_until_restart());
    assert!(state.get_lockout());
    assert_eq!(state.get_sleep_alert1_count(), 15);
    let sleep = state
        .get_vision_policy_state()
        .unwrap()
        .get_always_on_sleep()
        .unwrap();
    assert!(sleep.get_warning());
    assert_eq!(sleep.get_valid_count(), 201);
    assert_eq!(sleep.get_cooldown_count(), 1200);

    // Disabled packet clears lockout and alwaysOnSleep warning/validCount (matching dm2d.py).
    let disabled_bytes = dm.state_packet(true, 1_234_567, true, false, 0.0).unwrap();
    let reader =
        capnp::serialize::read_message(&disabled_bytes[..], Default::default()).unwrap();
    let root = reader.get_root::<event::Reader>().unwrap();
    let event::DriverMonitoringState(state) = root.which().unwrap() else {
        panic!("expected driverMonitoringState");
    };
    let state = state.unwrap();
    assert!(state.get_dm2_disabled());
    assert!(!state.get_lockout());
    let sleep = state
        .get_vision_policy_state()
        .unwrap()
        .get_always_on_sleep()
        .unwrap();
    assert!(!sleep.get_warning());
    assert_eq!(sleep.get_valid_count(), 0);
    assert_eq!(sleep.get_cooldown_count(), 1200);
}
