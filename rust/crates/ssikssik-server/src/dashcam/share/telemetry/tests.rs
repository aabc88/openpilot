use super::{
    super::{Clip, STOPPED},
    *,
};
use openpilot_cereal::log_capnp::{
    frame_data::ImageSensor, init_data::DeviceType, live_calibration_data::Status,
    longitudinal_plan::LongitudinalPlanSource as Source, selfdrive_state::AlertStatus,
};
use std::{fs, sync::Mutex, time::Instant};

type Message = capnp::message::Builder<capnp::message::HeapAllocator>;

fn message(mono: u64, set: impl FnOnce(event::Builder<'_>)) -> Message {
    let mut m = Message::new_default();
    let mut e = m.init_root::<event::Builder<'_>>();
    e.set_log_mono_time(mono);
    set(e);
    m
}

fn job() -> (tempfile::TempDir, Job) {
    let dir = tempfile::tempdir().unwrap();
    let params = dir.path().to_owned();
    fs::write(params.join("IsOffroad"), "1").unwrap();
    fs::write(params.join("IsOnroad"), "0").unwrap();
    let clip =
        Clip::parse(&crate::Value::parse(r#"{"segment":"test--0","start":0,"end":2}"#).unwrap())
            .unwrap();
    (
        dir,
        Job {
            clip,
            params,
            progress: Mutex::new((Instant::now(), json!({"phase":"reading"}))),
        },
    )
}

fn add(builder: &mut Builder, msgs: &[Message], times: &[u64], job: &Job) {
    let events: Vec<_> = msgs
        .iter()
        .map(|msg| msg.get_root_as_reader().unwrap())
        .collect();
    builder.add(&events, 0, times, job).unwrap();
}

#[test]
fn first_frame_uses_slow_metadata_and_never_exports_raw_messages() {
    let (_dir, job) = job();
    let msgs = [
        message(0, |ev| {
            let mut init = ev.init_init_data();
            init.set_dongle_id("PRIVATE-device");
            init.set_device_type(DeviceType::Mici);
            init.set_git_branch("  WIP-FR\n ");
            init.set_git_commit("8e8331b0aa");
            init.set_wall_time_nanos(1_795_000_000_000_000_000);
        }),
        message(1, |ev| ev.init_gps_location().set_latitude(33.12345)),
        message(2, |ev| ev.init_car_state().set_v_ego(10.)),
        message(3, |ev| {
            let mut ctl = ev.init_controls_state();
            ctl.set_curvature(0.01);
            ctl.set_desired_curvature(0.012);
        }),
        message(4, |ev| {
            ev.init_live_calibration()
                .set_cal_status(Status::Uncalibrated)
        }),
        message(10_000_000, |ev| {
            let mut cp = ev.init_car_params();
            cp.set_car_fingerprint("CHEVROLET_TRAVERSE");
            cp.set_car_vin("PRIVATE-vin");
            cp.set_wheelbase(3.07);
            cp.set_steer_ratio(17.7);
            cp.set_center_to_front(1.4);
            cp.set_mass(2100.);
            cp.set_tire_stiffness_front(200000.);
            cp.set_tire_stiffness_rear(220000.);
        }),
        message(12_000_000, |ev| {
            ev.init_road_camera_state().set_sensor(ImageSensor::Os04c10)
        }),
        message(14_000_000, |ev| {
            let mut cal = ev.init_live_calibration();
            cal.set_cal_status(Status::Calibrated);
            cal.reborrow().init_rpy_calib(3).set(1, 0.03);
            cal.init_height(1).set(0, 1.367);
        }),
    ];
    let mut b = Builder::default();
    add(&mut b, &msgs, &[8_000_000], &job);
    let out = b.finish(vec![], "test");
    let meta = &out["meta"];
    assert_eq!(meta["startWallMs"], 1_795_000_000_008_u64);
    assert_eq!(meta["car"], "CHEVROLET_TRAVERSE");
    assert_eq!(meta["device"], "mici");
    assert_eq!(meta["branch"], "WIP-FR");
    assert_eq!(meta["commit"], "8e8331b0");
    assert_eq!(meta["calib"], json!({"rpy":[0.,0.03,0.],"height":1.367}));
    assert_eq!(
        meta["camera"],
        json!({"sensor":"os04c10","width":1344,"height":760,"focal":1141.5})
    );
    // The same geometry and 10 m/s as test_dashcam_share.synthetic_segment.
    assert_eq!(out["series"]["anglePlan"], json!([-39.0]));
    assert_eq!(out["series"]["latAccDes"], json!([1.2]));
    assert_eq!(out["series"]["latAccAct"], json!([1.0]));
    assert_eq!(out["series"]["angleModel"], json!([null]));
    for forbidden in [
        "PRIVATE",
        "latitude",
        "33.12345",
        "dongleId",
        "carVin",
        "logMonoTime",
    ] {
        assert!(!out.to_string().contains(forbidden));
    }
}

fn alert(t: u64) -> Message {
    message(t, |ev| {
        let mut sd = ev.init_selfdrive_state();
        sd.set_alert_text1(" 전방\n주의 ");
        sd.set_alert_status(AlertStatus::UserPrompt);
        sd.set_enabled(true);
    })
}

#[test]
fn strict_eof_and_cross_segment_events_and_alerts() {
    let (_dir, job) = job();
    let mut b = Builder::default();
    let msgs = [
        message(1, |ev| ev.init_car_state().set_steering_angle_deg(5.)),
        message(10, |ev| ev.init_car_control().set_lat_active(true)),
        alert(10),
        message(10, |ev| {
            let mut car = ev.init_car_state();
            car.set_steering_angle_deg(8.);
            car.set_steering_pressed(true);
            car.set_brake_pressed(true);
        }),
    ];
    add(&mut b, &msgs, &[10, 20], &job);
    let next = [
        message(31, |ev| ev.init_selfdrive_state().set_enabled(false)),
        alert(41),
    ];
    add(&mut b, &next, &[30, 40, 50], &job);
    let out = b.finish(vec![], "test");
    let s = &out["series"];
    assert_eq!(s["t"], json!([0., 0.05, 0.1, 0.15, 0.2]));
    assert_eq!(s["angle"], json!([5., 8., 8., 8., 8.]));
    assert_eq!(s["flags"], json!([0, 43, 43, 42, 43]));
    assert_eq!(s.as_object().unwrap().len(), 22);
    assert!(s
        .as_object()
        .unwrap()
        .values()
        .all(|v| v.as_array().unwrap().len() == 5));
    assert_eq!(out["meta"]["calib"]["missing"], true);
    let kinds: Vec<_> = out["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["kind"].as_str().unwrap())
        .collect();
    assert_eq!(
        kinds,
        [
            "engage",
            "steerOverride",
            "brake",
            "alert",
            "disengage",
            "engage",
            "alert"
        ]
    );
    assert_eq!(
        out["alerts"],
        json!([
            {"from":1,"to":2,"text":"전방 주의","text2":"","status":"userPrompt"},
            {"from":4,"to":4,"text":"전방 주의","text2":"","status":"userPrompt"}
        ])
    );
}

#[test]
fn deceleration_precedence_overrides_and_target_speed() {
    let (_dir, job) = job();
    let msgs = [
        message(0, |ev| {
            let mut car = ev.init_car_state();
            car.set_v_cruise(80.);
            car.set_v_cruise_cluster(30.);
            car.set_v_ego(10.);
        }),
        message(0, |ev| ev.init_selfdrive_state().set_enabled(true)),
        message(0, |ev| {
            ev.init_longitudinal_plan()
                .set_longitudinal_plan_source(Source::Lead0)
        }),
        message(10, |ev| ev.init_car_control().set_long_active(true)),
        message(20, |ev| {
            let mut plan = ev.init_longitudinal_plan();
            plan.set_x_state(3);
            plan.set_traffic_state(1);
        }),
        message(30, |ev| ev.init_longitudinal_plan().set_cruise_target(50.)),
        message(30, |ev| {
            let mut cm = ev.init_carrot_man();
            cm.set_desired_speed(50);
            cm.set_desired_source("cam:N");
            let mut candidates = cm.init_deceleration_candidates(2);
            let mut curve = candidates.reborrow().get(0);
            curve.set_source("route");
            curve.set_speed_kph(20.);
            let mut cam = candidates.get(1);
            cam.set_source("cam");
            cam.set_speed_kph(50.);
            cam.set_target_kph(40.);
        }),
        message(40, |ev| {
            ev.init_longitudinal_plan()
                .set_longitudinal_plan_source(Source::E2e)
        }),
        message(50, |ev| ev.init_longitudinal_plan().set_cruise_target(80.)),
        message(60, |ev| ev.init_longitudinal_plan().set_x_state(5)),
        message(70, |ev| ev.init_car_state().set_gas_pressed(true)),
    ];
    let mut b = Builder::default();
    add(&mut b, &msgs, &[5, 15, 25, 35, 45, 55, 65, 75], &job);
    let out = b.finish(vec![], "test");
    assert_eq!(out["series"]["decel"], json!([0, 1, 4, 10, 20, 6, 5, 0]));
    assert_eq!(
        out["series"]["decelKph"],
        json!([null, null, 0, 40, null, 30, 0, null])
    );
}

#[test]
fn model_sampling_lead_and_torque_are_bounded_to_the_viewer_schema() {
    let (_dir, job) = job();
    let msgs = [
        message(1, |ev| {
            let mut m = ev.init_model_v2();
            let mut x = m.reborrow().init_position().init_x(35);
            for i in 0..35 {
                x.set(i, i as f32);
            }
            let mut lanes = m.reborrow().init_lane_lines(5);
            lanes.reborrow().get(0).init_x(1).set(0, 1.25);
            lanes.get(0).init_y(1).set(0, -1.23);
            m.reborrow().init_lane_line_probs(1).set(0, 0.678);
            m.init_road_edges(3);
        }),
        message(2, |ev| {
            let mut lead = ev.init_radar_state().init_lead_one();
            lead.set_status(true);
            lead.set_d_rel(15.33);
            lead.set_radar(true);
        }),
        message(3, |ev| {
            let mut ts = ev
                .init_controls_state()
                .init_lateral_control_state()
                .init_torque_state();
            ts.set_desired_lateral_accel(2.5);
            ts.set_actual_lateral_accel(f32::NAN);
        }),
        message(4, |ev| {
            ev.init_radar_state().init_lead_one().set_status(false)
        }),
    ];
    let mut b = Builder::default();
    add(&mut b, &msgs, &[4, 5], &job);
    let out = b.finish(vec![], "test");
    let model = &out["model"]["frames"][0];
    assert_eq!(model["p"][0].as_array().unwrap().len(), 17);
    assert_eq!(model["p"][0][16], 320);
    assert_eq!(model["lx"], json!([12]));
    assert_eq!(model["l"][0][0], json!([-123]));
    assert_eq!(model["l"].as_array().unwrap().len(), 4);
    assert_eq!(model["e"].as_array().unwrap().len(), 2);
    assert_eq!(model["pr"], json!([0.68]));
    assert_eq!(out["series"]["flags"], json!([1536, 0]));
    assert_eq!(out["series"]["leadD"], json!([15.3, null]));
    assert_eq!(out["series"]["latAccDes"], json!([2.5, 2.5]));
    assert_eq!(out["series"]["latAccAct"], json!([0., 0.]));
}

#[test]
fn onroad_stops_before_taking_a_frame() {
    let (dir, job) = job();
    fs::write(dir.path().join("IsOnroad"), "1").unwrap();
    let mut b = Builder::default();
    let msg = alert(1);
    let events = [msg.get_root_as_reader().unwrap()];
    assert_eq!(b.add(&events, 0, &[2], &job), Err(STOPPED));
    assert!(b.models.is_empty());
}
