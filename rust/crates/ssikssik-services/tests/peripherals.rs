//! ARM64 host test using real processes, shared memory and a synthetic road stream.
#![cfg(not(feature = "visionipc-ion"))]
use openpilot_cereal::log_capnp::{
    event, frame_data::ImageSensor, init_data::DeviceType, live_calibration_data::Status,
};
use openpilot_messaging::{
    runtime::{PubMaster, SubMaster},
    state::Options,
};
use openpilot_msgq::{VisionLayout, VisionMetadata, VisionServer, VisionStream};
use openpilot_params::Params;
use openpilot_ssikssik::{lane_input::LaneReader, peripherals::Marking};
use std::{
    path::Path,
    process::{Child, Command},
    time::{Duration, Instant},
};
type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

struct Service(Child);
impl Drop for Service {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
impl Service {
    fn stopped(&mut self) -> Result<()> {
        let start = Instant::now();
        loop {
            if let Some(status) = self.0.try_wait()? {
                assert!(status.success());
                return Ok(());
            }
            if start.elapsed() > Duration::from_secs(4) {
                return Err("service did not stop".into());
            }
            std::thread::sleep(Duration::from_millis(25));
        }
    }
}

const INPUTS: [&str; 6] = [
    "carState",
    "deviceState",
    "liveCalibration",
    "roadCameraState",
    "radarState",
    "modelV2",
];
fn publish(pm: &mut PubMaster, id: u32, stamp: u64) -> Result<()> {
    for name in INPUTS {
        let mut msg = capnp::message::Builder::new_default();
        let mut root = msg.init_root::<event::Builder>();
        root.set_valid(true);
        root.set_log_mono_time(stamp);
        match name {
            "carState" => root.init_car_state().set_v_ego(12.),
            "deviceState" => {
                let mut d = root.init_device_state();
                d.set_device_type(DeviceType::Mici);
                d.set_started(true);
            }
            "liveCalibration" => {
                let mut c = root.init_live_calibration();
                c.set_cal_status(Status::Calibrated);
                c.set_rpy_calib(&[0f32; 3][..])?;
            }
            "roadCameraState" => root
                .init_road_camera_state()
                .set_sensor(ImageSensor::Os04c10),
            "radarState" => {
                root.init_radar_state();
            }
            "modelV2" => {
                let mut model = root.init_model_v2();
                model.set_frame_id(id);
                model.set_timestamp_eof(stamp);
                model.set_lane_line_probs(&[1f32; 4][..])?;
                let mut lanes = model.init_lane_lines(4);
                for i in 1..=2 {
                    let mut line = lanes.reborrow().get(i);
                    line.set_x(&[0f32, 12., 21., 30.][..])?;
                    line.set_y(&[if i == 1 { -1.8f32 } else { 1.8 }; 4][..])?;
                    line.set_z(&[1.4f32; 4][..])?;
                }
            }
            _ => unreachable!(),
        }
        pm.send(name, &capnp::serialize::write_message_to_words(&msg))?;
    }
    Ok(())
}

#[test]
fn isolated_services() -> Result<()> {
    // This integration test runs alone in its own process. Set the namespace before
    // creating any msgq handles, listener threads or children.
    let ipc = tempfile::Builder::new()
        .prefix("msgq_rust-probe-ssikssik-")
        .tempdir_in("/dev/shm")?;
    let prefix = ipc
        .path()
        .file_name()
        .unwrap()
        .to_str()
        .unwrap()
        .strip_prefix("msgq_")
        .unwrap();
    std::env::set_var("OPENPILOT_PREFIX", prefix);
    let temp = tempfile::tempdir()?;
    let params = Params::open(temp.path(), prefix)?;
    let command = |name: &str| {
        let mut cmd = Command::new(name);
        cmd.current_dir(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.."))
            .env("PARAMS_ROOT", temp.path());
        cmd
    };
    assert!(command(env!("CARGO_BIN_EXE_ssikssik-bt2"))
        .arg("--auto")
        .status()?
        .success());
    let mut obd = SubMaster::isolated(&["obdData"], Default::default())?;
    params.put("ObdBleDongle", b"1")?;
    let mut dongle = Service(command(env!("CARGO_BIN_EXE_ssikssik-obdd")).spawn()?);
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(5) {
        obd.update(Duration::from_millis(100))?;
        if obd.state.topic("obdData")?.updated {
            break;
        }
        assert!(dongle.0.try_wait()?.is_none());
    }
    let topic = obd.state.topic("obdData")?;
    assert!(topic.updated);
    let event::ObdData(data) = topic.event()?.which()? else {
        panic!()
    };
    assert_eq!(data?.get_state()?.to_str()?, "waiting");
    params.put("ObdBleDongle", b"0")?;
    dongle.stopped()?;

    let mut inputs = PubMaster::isolated(&INPUTS)?;
    let mut outputs = SubMaster::isolated(
        &["customReservedRawData2"],
        Options {
            frequency: Some(20.),
            ..Default::default()
        },
    )?;
    let server = VisionServer::new("camerad")?;
    let (width, height, stride) = (1344, 760, 1344);
    let uv_offset = stride * height;
    let len = uv_offset * 3 / 2;
    let images = server.create_stream(
        VisionStream::Road,
        3,
        VisionLayout {
            width,
            height,
            stride,
            uv_offset,
            len,
        },
    )?;
    for img in &images {
        img.write(0, &vec![128; len])?;
    }
    server.start_listener()?;
    params.put("CcncLaneTypeDetection", b"3")?;
    let mut lane = Service(command(env!("CARGO_BIN_EXE_ssikssik-ccnc-lane-type")).spawn()?);
    let mut seen = 0;
    let mut reader = LaneReader::default();
    for id in 1..=80 {
        let ts = rustix::time::clock_gettime(rustix::time::ClockId::Monotonic);
        let stamp = ts.tv_sec as u64 * 1_000_000_000 + ts.tv_nsec as u64;
        let index = id as usize % images.len();
        images[index].publish(VisionMetadata {
            width,
            height,
            stride,
            uv_offset,
            len,
            frame_id: id,
            timestamp_sof: stamp,
            timestamp_eof: stamp,
            valid: true,
            received: false,
            index,
            fd: -1,
        })?;
        publish(&mut inputs, id, stamp)?;
        outputs.update(Duration::from_millis(50))?;
        let topic = outputs.state.topic("customReservedRawData2")?;
        if !topic.updated {
            continue;
        }
        let event::CustomReservedRawData2(payload) = topic.event()?.which()? else {
            panic!()
        };
        let payload = payload?;
        let received = (topic.receive_time * 1e9).round() as u64;
        let packet = Marking::packet(payload, received).expect("valid marking");
        assert!(payload.len() <= 4096);
        for (line, paint) in packet
            .into_iter()
            .zip(reader.read(&outputs.state, received))
        {
            assert_eq!([paint.kind, paint.color], line.current(received));
            assert_eq!(paint.reset_ns, line.reset_ns);
        }
        let json: serde_json::Value = serde_json::from_slice(payload)?;
        if json["timing"]["frameMatch"] != "exact" {
            continue;
        }
        for side in ["left", "right"] {
            assert!(matches!(
                json[side]["raw"]["reason"].as_str(),
                Some("strip_model" | "unknown")
            ));
        }
        seen += 1;
        if seen == 2 {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    assert_eq!(seen, 2);
    params.put("CcncLaneTypeDetection", b"0")?;
    lane.stopped()
}
