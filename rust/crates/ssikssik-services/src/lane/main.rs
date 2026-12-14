//! CCNC recognition publisher. No direct steering or CAN output.
mod filter;
mod strip;
use filter::{Input, Tracker};
use openpilot_cereal::log_capnp::{
    event, frame_data::ImageSensor, init_data::DeviceType, live_calibration_data::Status,
    LaneChangeState,
};
use openpilot_messaging::{
    runtime::{PubMaster, SubMaster},
    state::{Options, Poll},
};
use openpilot_msgq::{VisionClient, VisionMetadata, VisionStream};
use openpilot_params::Params;
use openpilot_ssikssik::peripherals::{check_buffer, due, lead_distance, DropFrame};
use openpilot_ssikssik_services::{nanos, Result, Stop};
use serde_json::json;
use std::{
    collections::{BTreeMap, VecDeque},
    path::Path,
    time::{Duration, Instant},
};
use strip::{Frame, Line, Model, Prediction};
const CHANNEL: &str = "customReservedRawData2";
fn rate(p: &Params) -> Result<u32> {
    Ok(match p.get("CcncLaneTypeDetection")?.as_deref() {
        Some(b"1") => 5,
        Some(b"2") => 10,
        Some(b"3") => 20,
        _ => 0,
    })
}
fn intrinsics(device: DeviceType, sensor: ImageSensor) -> Result<[f64; 3]> {
    use DeviceType as D;
    use ImageSensor as S;
    Ok(match (device, sensor) {
        (D::Tici | D::Pc, S::Unknown)
        | (D::Unknown | D::Tici | D::Tizi | D::Mici, S::Ar0231 | S::Ox03c10) => {
            [1928., 1208., 2648.]
        }
        (D::Tici | D::Tizi | D::Mici, S::Os04c10) => [1344., 760., 1141.5],
        (D::Neo, S::Unknown) => [1164., 874., 910.],
        _ => return Err("unsupported device/camera".into()),
    })
}
#[derive(Clone, Copy)]
struct Buffered {
    meta: VisionMetadata,
    recv: u64,
}
fn select(frames: &VecDeque<Buffered>, id: u32, eof: u64) -> Option<(Buffered, &'static str)> {
    if let Some(f) = frames
        .iter()
        .find(|f| f.meta.frame_id == id && f.meta.timestamp_eof == eof)
    {
        return Some((*f, "exact"));
    }
    frames
        .iter()
        .min_by_key(|f| f.meta.timestamp_eof.abs_diff(eof))
        .filter(|f| f.meta.timestamp_eof.abs_diff(eof) <= 50_000_000)
        .map(|f| (*f, "nearest"))
}
fn cpu() -> u64 {
    let t = rustix::time::clock_gettime(rustix::time::ClockId::ThreadCPUTime);
    t.tv_sec as u64 * 1_000_000_000 + t.tv_nsec as u64
}
fn faults() -> Option<u64> {
    std::fs::read_to_string("/proc/self/stat")
        .ok()?
        .rsplit_once(')')?
        .1
        .split_whitespace()
        .nth(7)?
        .parse()
        .ok()
}
struct Service {
    model: Model,
    tracker: Tracker,
    rate: u32,
    last: Option<u64>,
    odo: f64,
    counters: BTreeMap<&'static str, u64>,
    pixels: Vec<u8>,
    batch: Vec<f32>,
}
impl Service {
    fn count(&mut self, key: &'static str) {
        *self.counters.entry(key).or_default() += 1;
    }
    fn process(
        &mut self,
        sm: &SubMaster,
        client: &VisionClient,
        frames: &VecDeque<Buffered>,
    ) -> Result<Option<Vec<u8>>> {
        macro_rules! message {
            ($topic:literal,$variant:ident) => {{
                let event::$variant(data) = sm.state.topic($topic)?.event()?.which()? else {
                    return Err("unexpected message".into());
                };
                data?
            }};
        }
        let model = message!("modelV2", ModelV2);
        let eof = model.get_timestamp_eof();
        let Some((frame, kind)) = select(frames, model.get_frame_id(), eof) else {
            self.count("frame_mismatch");
            return Ok(None);
        };
        self.count(kind);
        let cal = message!("liveCalibration", LiveCalibration);
        let device = message!("deviceState", DeviceState);
        let car = message!("carState", CarState);
        let road = message!("roadCameraState", RoadCameraState);
        let rpy = cal.get_rpy_calib()?;
        let lines = model.get_lane_lines()?;
        let probs = model.get_lane_line_probs()?;
        if !sm.state.topic("liveCalibration")?.valid
            || cal.get_cal_status()? != Status::Calibrated
            || rpy.len() != 3
            || lines.len() < 3
            || probs.len() < 3
            || !sm.state.topic("carState")?.alive
            || !device.get_started()
        {
            self.count("stale_inputs");
            self.tracker.reset_display();
            return Ok(None);
        }
        let meta = frame.meta;
        let stamp = meta.timestamp_eof;
        let buf = client.retained_buffer(meta.index)?;
        let check = |current| check_buffer(u64::from(meta.frame_id), current, frame.recv, nanos());
        if let Err(e) = check(buf.frame_id()?) {
            self.count(if e == DropFrame::HeldTooLong {
                "drop_hold_before"
            } else {
                "drop_frame_id_before"
            });
            return Ok(None);
        }
        if !due(self.last, stamp, self.rate) {
            self.count("skipped");
            return Ok(None);
        }
        let start = nanos();
        let cpu_start = cpu();
        let before = faults();
        let speed = f64::from(car.get_v_ego());
        let offset = (stamp as i128 - eof as i128) as f64 / 1e9;
        if let Some(dt) = self
            .last
            .and_then(|last| stamp.checked_sub(last))
            .filter(|&dt| dt < 2_000_000_000)
        {
            self.odo += speed.max(0.) * dt as f64 / 1e9;
        }
        self.last = Some(stamp);
        let line = |i| -> Result<Line> {
            let l = lines.get(i);
            let (x, y, z) = (l.get_x()?, l.get_y()?, l.get_z()?);
            if x.len() != y.len() || x.len() != z.len() {
                return Ok(vec![]);
            }
            Ok((0..x.len())
                .map(|i| {
                    [
                        f64::from(x.get(i)) - speed.max(0.) * offset,
                        f64::from(y.get(i)),
                        f64::from(z.get(i)),
                    ]
                })
                .collect())
        };
        let lanes = [line(1)?, line(2)?];
        let radar = message!("radarState", RadarState).get_lead_one()?;
        let input = Input {
            stamp,
            odo: self.odo,
            speed,
            blinker: car.get_left_blinker() || car.get_right_blinker(),
            changing: model.get_meta()?.get_lane_change_state()? != LaneChangeState::Off,
            y: lanes.each_ref().map(|l| l.first().map(|p| p[1])),
            probs: [probs.get(1).into(), probs.get(2).into()],
            lead: lead_distance(
                radar.get_status(),
                radar.get_d_rel(),
                sm.state.topic("radarState")?.log_mono_time,
                stamp,
            ),
        };
        let matrix = strip::projection(
            intrinsics(device.get_device_type()?, road.get_sensor()?)?,
            buf.layout(),
            [0, 1, 2].map(|i| rpy.get(i).into()),
        );
        let skips = self.tracker.skips(input);
        let mut results = skips.map(|s| s.map(Prediction::skip));
        self.batch.clear();
        let extract = nanos();
        if skips.contains(&None) {
            self.pixels.resize(meta.len, 0);
            buf.copy_into(&mut self.pixels)?;
            let image = Frame {
                pixels: &self.pixels,
                layout: buf.layout(),
                matrix,
            };
            for i in 0..2 {
                if skips[i].is_none() && !image.extract(&lanes[i], i == 1, &mut self.batch)? {
                    results[i] = Some(Prediction::skip("invalid_lane_geometry"));
                }
            }
        }
        let infer = nanos();
        let mut predictions = self.model.infer(&self.batch)?.into_iter();
        let done = nanos();
        for r in &mut results {
            if r.is_none() {
                *r = Some(predictions.next().ok_or("StripNet prediction missing")?);
            }
        }
        if let Err(e) = check(buf.frame_id()?) {
            self.count(if e == DropFrame::HeldTooLong {
                "drop_hold_after"
            } else {
                "drop_frame_id_after"
            });
            self.tracker = Tracker::default();
            return Ok(None);
        }
        let now = nanos();
        let [left, right] = self
            .tracker
            .update(input, results.map(Option::unwrap), now, self.rate);
        self.count("processed");
        let mut timing = json!({"processingMs":(now-start) as f64/1e6,"threadCpuMs":(cpu()-cpu_start) as f64/1e6,
            "cameraToPublishMs":(now as i128-stamp as i128) as f64/1e6,"frameOffsetMs":offset*1e3,"frameMatch":kind,
            "extractMs":(infer-extract) as f64/1e6,"inferMs":(done-infer) as f64/1e6});
        if let (Some(a), Some(b)) = (before, faults()) {
            timing["minfltDelta"] = json!(b.saturating_sub(a));
        }
        let payload = serde_json::to_vec(
            &json!({"type":"ccncLaneMarking","version":1,"mode":"stripnet",
            "frameId":model.get_frame_id(),"cameraMonoTimeNanos":stamp,"publishMonoTimeNanos":now,
            "model":Model::info(),"timing":timing,"counters":self.counters,"left":left,"right":right}),
        )?;
        let mut message = capnp::message::Builder::new_default();
        let mut root = message.init_root::<event::Builder>();
        root.set_valid(true);
        root.set_log_mono_time(nanos());
        root.set_custom_reserved_raw_data2(&payload);
        Ok(Some(capnp::serialize::write_message_to_words(&message)))
    }
}
fn main() -> Result<()> {
    let params = Params::for_runtime()?;
    let hz = rate(&params)?;
    if hz == 0 {
        return Ok(());
    }
    let stop = Stop::install()?;
    let model = match Model::load(Path::new(".")) {
        Ok(m) => m,
        Err(e) => {
            eprintln!("CCNC lane marking: {e}");
            while !stop.requested() && rate(&params)? > 0 {
                stop.wait(Duration::from_secs(1));
            }
            return Ok(());
        }
    };
    let mask = rustix::thread::sched_getaffinity(None)?;
    let mut cores = rustix::thread::CpuSet::new();
    for i in 0..4 {
        if mask.is_set(i) {
            cores.set(i);
        }
    }
    if cores.count() > 0 {
        rustix::thread::sched_setaffinity(None, &cores)?;
    }
    rustix::process::nice(10)?;
    let mut sm = SubMaster::for_runtime(
        &[
            "modelV2",
            "liveCalibration",
            "carState",
            "deviceState",
            "roadCameraState",
            "radarState",
        ],
        Options {
            poll: Poll::One("modelV2".into()),
            ..Default::default()
        },
    )?;
    let mut pm = PubMaster::for_runtime(&[CHANNEL])?;
    let mut client = VisionClient::new("camerad", VisionStream::Road, false)?;
    let mut frames = VecDeque::with_capacity(3);
    let mut service = Service {
        model,
        tracker: Tracker::default(),
        rate: hz,
        last: None,
        odo: 0.,
        counters: [
            "processed",
            "skipped",
            "exact",
            "nearest",
            "frame_mismatch",
            "stale_inputs",
            "errors",
            "drop_hold_before",
            "drop_frame_id_before",
            "drop_hold_after",
            "drop_frame_id_after",
        ]
        .map(|k| (k, 0))
        .into(),
        pixels: vec![],
        batch: vec![],
    };
    let mut checked = Instant::now();
    while !stop.requested() {
        if checked.elapsed() >= Duration::from_secs(1) {
            checked = Instant::now();
            let hz = rate(&params)?;
            if hz == 0 {
                break;
            }
            if hz != service.rate {
                service.rate = hz;
                service.tracker = Tracker::default();
            }
        }
        sm.update(Duration::from_millis(100))?;
        if !client.is_connected() {
            frames.clear();
            if !client.connect()? {
                continue;
            }
        }
        while let Some(frame) = client.receive(Duration::ZERO)? {
            if frames.len() == 3 {
                frames.pop_front();
            }
            frames.push_back(Buffered {
                meta: *frame.metadata(),
                recv: nanos(),
            });
        }
        if !client.is_connected() || !sm.state.topic("modelV2")?.updated {
            continue;
        }
        match service.process(&sm, &client, &frames) {
            Ok(Some(message)) => pm.send(CHANNEL, &message)?,
            Ok(None) => (),
            Err(e) => {
                service.count("errors");
                service.tracker.reset_display();
                eprintln!("CCNC lane marking: {e}");
            }
        }
    }
    Ok(())
}

#[test]
fn match_frame_id_and_timestamp_before_using_a_neighbor() {
    let frame = |frame_id, timestamp_eof| Buffered {
        meta: VisionMetadata {
            width: 2,
            height: 2,
            stride: 2,
            uv_offset: 4,
            len: 6,
            frame_id,
            timestamp_eof,
            timestamp_sof: 0,
            valid: true,
            received: false,
            index: 0,
            fd: -1,
        },
        recv: 0,
    };
    let frames = VecDeque::from([
        frame(10, 100_000_000),
        frame(11, 100_000_000),
        frame(12, 150_000_000),
    ]);
    let (f, kind) = select(&frames, 11, 100_000_000).unwrap();
    assert_eq!((f.meta.frame_id, kind), (11, "exact"));
    let (f, kind) = select(&frames, 10, 200_000_000).unwrap();
    assert_eq!((f.meta.frame_id, kind), (12, "nearest"));
    assert!(select(&frames, 12, 200_000_001).is_none());
}
