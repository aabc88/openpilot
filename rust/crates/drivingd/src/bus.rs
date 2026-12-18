use crate::Error;
use openpilot_cereal::{
    car_capnp::{car_control, car_state},
    custom_capnp::{carrot_man, carrot_navi_state},
    log_capnp::{
        device_state, driver_monitoring_state, event, frame_data, init_data, live_calibration_data,
        live_delay_data, radar_state,
    },
};
use openpilot_messaging::state::State;
use openpilot_modeld::calibration::{CalibrationUpdate, DrivingCalibration};

pub const TOPICS: &[&str] = &[
    "deviceState",
    "carState",
    "roadCameraState",
    "liveCalibration",
    "driverMonitoringState",
    "carControl",
    "controlsState",
    "selfdriveState",
    "liveDelay",
    "carrotMan",
    "radarState",
    "livePose",
    "carrotNavi",
    openpilot_ssikssik::peripherals::LANE_TOPIC,
    // xiaogeVision (Carrot recognizer): the stop line for the turn desire.
    "customReservedRawData0",
];
pub const OUTPUTS: &[&str] = &[
    "modelV2",
    "drivingModelData",
    "cameraOdometry",
    // NOO input v0 (`crate::noo`), 5 Hz while navigation or the recognizer is alive.
    "nooInput",
    // NOO auxiliary head (`crate::noo_aux`), every frame of a model with `noo_aux`.
    "nooAux",
];

pub struct Inputs<'a> {
    pub device: device_state::Reader<'a>,
    pub car: car_state::Reader<'a>,
    pub road: frame_data::Reader<'a>,
    pub calibration: live_calibration_data::Reader<'a>,
    pub monitoring: driver_monitoring_state::Reader<'a>,
    pub control: car_control::Reader<'a>,
    pub delay: live_delay_data::Reader<'a>,
    pub navigation: carrot_man::Reader<'a>,
    pub radar: radar_state::Reader<'a>,
}

macro_rules! topic {
    ($state:expr, $name:literal, $kind:ident) => {{
        let event::$kind(value) = $state.topic($name)?.event()?.which()? else {
            return Err(Error::Contract(concat!("expected ", $name)));
        };
        value?
    }};
}

impl<'a> Inputs<'a> {
    pub fn engaged(&self, state: &State) -> bool {
        let read = || -> Result<bool, Error> {
            let sd = topic!(state, "selfdriveState", SelfdriveState);
            Ok(self.control.get_enabled()
                || self.control.get_lat_active()
                || self.control.get_long_active()
                || sd.get_enabled()
                || sd.get_active())
        };
        read().unwrap_or(true)
    }

    pub fn read(state: &'a State) -> Result<Self, Error> {
        Ok(Self {
            device: topic!(state, "deviceState", DeviceState),
            car: topic!(state, "carState", CarState),
            road: topic!(state, "roadCameraState", RoadCameraState),
            calibration: topic!(state, "liveCalibration", LiveCalibration),
            monitoring: topic!(state, "driverMonitoringState", DriverMonitoringState),
            control: topic!(state, "carControl", CarControl),
            delay: topic!(state, "liveDelay", LiveDelay),
            navigation: topic!(state, "carrotMan", CarrotMan),
            radar: topic!(state, "radarState", RadarState),
        })
    }

    pub fn update_calibration(
        &self,
        state: &State,
        target: &mut DrivingCalibration,
        yaw_trim: f64,
        main_wide: bool,
        use_extra: bool,
    ) -> Result<(), Error> {
        if !state.topic("liveCalibration")?.updated
            || !state.topic("roadCameraState")?.seen
            || !state.topic("deviceState")?.seen
        {
            return Ok(());
        }
        let rpy = self.calibration.get_rpy_calib()?;
        if rpy.len() != 3 {
            return Err(Error::Contract(
                "driving calibration must have three angles",
            ));
        }
        let device = match self.device.get_device_type()? {
            init_data::DeviceType::Unknown => "unknown",
            init_data::DeviceType::Neo => "neo",
            init_data::DeviceType::ChffrAndroid => "chffrAndroid",
            init_data::DeviceType::ChffrIos => "chffrIos",
            init_data::DeviceType::Tici => "tici",
            init_data::DeviceType::Pc => "pc",
            init_data::DeviceType::Tizi => "tizi",
            init_data::DeviceType::Mici => "mici",
        };
        let sensor = match self.road.get_sensor()? {
            frame_data::ImageSensor::Unknown => "unknown",
            frame_data::ImageSensor::Ar0231 => "ar0231",
            frame_data::ImageSensor::Ox03c10 => "ox03c10",
            frame_data::ImageSensor::Os04c10 => "os04c10",
        };
        target.update(CalibrationUpdate {
            updated: true,
            road_seen: true,
            device_seen: true,
            rpy: [rpy.get(0), rpy.get(1), rpy.get(2)],
            calibrated: self.calibration.get_cal_status()?
                == live_calibration_data::Status::Calibrated,
            yaw_trim_degrees: yaw_trim,
            device,
            sensor,
            main_wide,
            use_extra,
        })?;
        Ok(())
    }
}

/// Current vehicle path curvature from `controlsState`, when received.
pub fn controls_curvature(state: &State) -> Option<f32> {
    let topic = state.topic("controlsState").ok()?;
    let event::ControlsState(value) = topic.event().ok()?.which().ok()? else {
        return None;
    };
    Some(value.ok()?.get_curvature())
}

/// The road camera's height above the road (openpilot's model assumption).
const CAMERA_HEIGHT_M: f64 = 1.22;
/// A stop line older than this (recognition to now) is not used.
const STOP_LINE_MAX_AGE_S: f64 = 0.4;
/// Beyond this the row-to-distance error grows past a lane's length.
const STOP_LINE_MAX_M: f64 = 60.0;

/// `[roll, pitch, yaw]` to the device-from-calibration rotation (as
/// calibrationd's `orientation::rotation`).
fn rotation([roll, pitch, yaw]: [f64; 3]) -> [[f64; 3]; 3] {
    let (sx, cx) = roll.sin_cos();
    let (sy, cy) = pitch.sin_cos();
    let (sz, cz) = yaw.sin_cos();
    [
        [cz * cy, cz * sy * sx - sz * cx, cz * sy * cx + sz * sx],
        [sz * cy, sz * sy * sx + cz * cx, sz * sy * cx - cz * sx],
        [-sy, cy * sx, cy * cx],
    ]
}

/// Metres ahead of the camera of a road point seen on full-frame `row`, from
/// the calibrated camera pose (same projection as the lead-brake observer:
/// forward = R0.p, down = R2.p, row = cy + f down/forward, p = [d, 0, h]).
pub fn ground_distance(row: f64, width: u32, height: u32, rpy: [f64; 3]) -> Option<f64> {
    if !(0. ..f64::from(height)).contains(&row) {
        return None;
    }
    let focal = match width {
        1928 => 2648.0,
        1344 => 1141.5,
        _ => return None,
    };
    let k = (row - f64::from(height) / 2.0) / focal;
    let r = rotation(rpy);
    let denominator = k * r[0][0] - r[2][0];
    if denominator <= 1e-6 {
        return None; // at or above the horizon
    }
    let distance = CAMERA_HEIGHT_M * (r[2][2] - k * r[0][2]) / denominator;
    (distance.is_finite() && distance > 0.0 && distance <= STOP_LINE_MAX_M).then_some(distance)
}

// This path runs every model frame. Skip the unrelated lane, BSD and obstacle data.
#[derive(serde::Deserialize)]
struct Vision {
    recog: StopLine,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct StopLine {
    valid: Option<bool>,
    stop_line: bool,
    stop_line_row: f64,
    frame_width: u32,
    frame_height: u32,
    received_mono_time_nanos: u64,
}

/// The recognizer's stop line ahead in metres, moved on by the distance driven
/// since that frame; `None` without a fresh one.
pub fn stop_line(state: &State, rpy: Option<[f64; 3]>, v_ego: f64, now: f64) -> Option<f64> {
    let rpy = rpy?;
    let topic = state.topic("customReservedRawData0").ok()?;
    if !topic.fresh(now, STOP_LINE_MAX_AGE_S) || !v_ego.is_finite() {
        return None;
    }
    let event::CustomReservedRawData0(bytes) = topic.event().ok()?.which().ok()? else {
        return None;
    };
    let Vision { recog } = serde_json::from_slice(bytes.ok()?).ok()?;
    if !recog.stop_line || recog.valid == Some(false) || recog.received_mono_time_nanos == 0 {
        return None;
    }
    let age = item_age(
        recog.received_mono_time_nanos,
        topic.log_mono_time,
        publication_age(topic, now)?,
    )?;
    if age > STOP_LINE_MAX_AGE_S {
        return None;
    }
    let distance = ground_distance(
        recog.stop_line_row,
        recog.frame_width,
        recog.frame_height,
        rpy,
    )?;
    Some((distance - v_ego.max(0.0) * age).max(0.0))
}

pub(crate) fn navi_on_route(navi: carrot_navi_state::Reader<'_>) -> Result<bool, Error> {
    Ok(navi.get_schema_version() == 1
        && navi.get_connected()
        && navi
            .get_session_id()?
            .to_str()
            .is_ok_and(|id| !id.is_empty())
        && !navi.get_navigation_status()?.get_off_route())
}

/// Include time spent waiting for the subscriber. Both timestamps use
/// CLOCK_MONOTONIC. A future timestamp must never make an old item fresh.
pub(crate) fn publication_age(topic: &openpilot_messaging::state::Topic, now: f64) -> Option<f64> {
    let published = topic.log_mono_time as f64 / 1e9;
    if topic.log_mono_time == 0
        || !now.is_finite()
        || !topic.receive_time.is_finite()
        || now < published
        || now < topic.receive_time
    {
        return None;
    }
    Some(now - published.min(topic.receive_time))
}

/// An enclosing message can be new while individual items are old.
pub(crate) fn item_age(received: u64, published: u64, since_publish: f64) -> Option<f64> {
    if !since_publish.is_finite() || since_publish < 0. {
        return None;
    }
    // Older senders omit per-item timestamps.
    if received == 0 {
        return Some(since_publish);
    }
    Some(published.checked_sub(received)? as f64 * 1e-9 + since_publish)
}

fn lane_recent(received: u64, published: u64, since_publish: f64) -> bool {
    item_age(received, published, since_publish).is_some_and(|age| age <= 3.)
}

/// TMAP lane guidance (carrotNavi.laneCurrent) for the desire helper.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct NavLane {
    pub count: i64,
    pub current: i64,
    pub on_route: Vec<i64>,
    pub distance: f64,
}

/// The lane guidance while carrotNavi is alive and valid and the guidance is
/// present and visible; `None` without a navigation app.
pub fn nav_lane(state: &State) -> Result<Option<NavLane>, Error> {
    let topic = state.topic("carrotNavi")?;
    if !(topic.seen && topic.alive && topic.valid) {
        return Ok(None);
    }
    let event::CarrotNavi(value) = topic.event()?.which()? else {
        return Ok(None);
    };
    let navi = value?;
    if !navi_on_route(navi)? {
        return Ok(None);
    }
    let Some(age) = publication_age(topic, crate::clock::monotonic()) else {
        return Ok(None);
    };
    current_lane(navi, topic.log_mono_time, age)
}

/// Keep the model and the desire helper on the same visible lane guidance.
pub(crate) fn current_lane(
    navi: carrot_navi_state::Reader<'_>,
    published: u64,
    age: f64,
) -> Result<Option<NavLane>, Error> {
    let lane = navi.get_lane_current()?;
    let meta = lane.get_meta()?;
    if !meta.get_present()
        || !lane.get_visible()
        || lane.get_distance_m() < 0
        || !lane_recent(meta.get_received_mono_time_nanos(), published, age)
    {
        return Ok(None);
    }
    let count = i64::from(lane.get_count());
    if count <= 0 {
        return Ok(None);
    }
    let raw_current = i64::from(lane.get_current_lane());
    let current = if (1..=count).contains(&raw_current) {
        raw_current
    } else {
        0
    };
    let available = lane.get_available()?;
    Ok(Some(NavLane {
        count,
        current,
        on_route: (0..available.len())
            .take_while(|&i| i64::from(i) < count)
            .filter(|&i| available.get(i) != 0)
            .map(|i| i64::from(i) + 1)
            .collect(),
        distance: f64::from(lane.get_distance_m()),
    }))
}

#[cfg(test)]
mod stop_line_tests {
    use super::ground_distance;

    #[test]
    fn lane_receipt_cannot_be_in_the_future_or_refreshed_by_the_envelope() {
        use super::lane_recent;

        let sent = 5_000_000_000;
        assert!(lane_recent(sent - 2_500_000_000, sent, 0.5));
        assert!(!lane_recent(sent - 2_500_000_000, sent, 0.51));
        assert!(!lane_recent(sent + 1, sent, 0.));
        assert!(!lane_recent(sent, sent, -0.1));
        assert!(lane_recent(0, sent, 0.5));
        assert!(!lane_recent(0, sent, 3.1));
    }

    #[test]
    fn nav_lane_publication_age_includes_queue_delay_and_rejects_future_stamps() {
        use super::{lane_recent, publication_age};
        use openpilot_cereal::log_capnp::event;
        use openpilot_messaging::state::{Options, State};

        let make_navi = |log_mono_time: u64| {
            let mut msg = capnp::message::Builder::new_default();
            let mut ev = msg.init_root::<event::Builder<'_>>();
            ev.set_valid(true);
            ev.set_log_mono_time(log_mono_time);
            let _ = ev.init_carrot_navi();
            capnp::serialize::write_message_to_words(&msg)
        };

        let mut state = State::new(&["carrotNavi"], Options::default()).unwrap();
        state.update(13.0, &[make_navi(10_000_000_000)]).unwrap();
        let topic = state.topic("carrotNavi").unwrap();
        // Published at 10.0s, received at 13.0s, read at 13.1s => age is 3.1s (queued), not 0.1s.
        let age = publication_age(topic, 13.1).unwrap();
        assert!((age - 3.1).abs() < 1e-9);
        assert!(!lane_recent(10_000_000_000, 10_000_000_000, age));

        // Future log_mono_time or zero log_mono_time must be rejected.
        state.update(13.05, &[make_navi(14_000_000_000)]).unwrap();
        assert!(publication_age(state.topic("carrotNavi").unwrap(), 13.1).is_none());
        state.update(13.08, &[make_navi(0)]).unwrap();
        assert!(publication_age(state.topic("carrotNavi").unwrap(), 13.1).is_none());
    }

    #[test]
    fn a_road_row_becomes_metres_ahead() {
        // level camera, 1928x1208 (f 2648, cy 604): 20 m is 161.5 rows down
        let row = 604.0 + 2648.0 * 1.22 / 20.0;
        let d = ground_distance(row, 1928, 1208, [0.0; 3]).unwrap();
        assert!((d - 20.0).abs() < 1e-6, "{d}");
        // 1344x760 (f 1141.5, cy 380)
        let row = 380.0 + 1141.5 * 1.22 / 10.0;
        assert!((ground_distance(row, 1344, 760, [0.0; 3]).unwrap() - 10.0).abs() < 1e-6);
        // the calibrated pitch moves the horizon: the same row is another distance
        let row = 604.0 + 2648.0 * 1.22 / 20.0;
        let pitched = ground_distance(row, 1928, 1208, [0.0, 0.02, 0.0]).unwrap();
        assert!((pitched - 20.0).abs() > 2.0, "{pitched}");
        // at or above the horizon, or an unknown camera: none
        assert!(ground_distance(604.0, 1928, 1208, [0.0; 3]).is_none());
        assert!(ground_distance(900.0, 1920, 1080, [0.0; 3]).is_none());
        assert!(ground_distance(1208., 1928, 1208, [0.; 3]).is_none());
        assert!(ground_distance(f64::NAN, 1928, 1208, [0.; 3]).is_none());
    }

    #[test]
    fn current_lane_preserves_map_count_when_ego_lane_is_unknown() {
        use super::current_lane;
        use crate::{noo, noo_aux};
        use openpilot_cereal::custom_capnp::carrot_navi_state;

        let make = |count: i16, current: i16| {
            let mut msg = capnp::message::Builder::new_default();
            let navi = msg.init_root::<carrot_navi_state::Builder<'_>>();
            let mut lane = navi.init_lane_current();
            lane.reborrow().init_meta().set_present(true);
            lane.set_visible(true);
            lane.set_count(count);
            lane.set_current_lane(current);
            lane.set_distance_m(80);
            let mut available = lane.init_available(3);
            available.set(0, 1);
            available.set(1, 1);
            available.set(2, 0);
            let reader: carrot_navi_state::Reader<'_> = msg.get_root_as_reader().unwrap();
            current_lane(reader, 10_000_000_000, 0.2).unwrap()
        };

        assert!(make(0, -1).is_none());
        assert!(make(-1, -1).is_none());

        for unknown in [-1_i16, 0, 4] {
            let nav_lane = make(3, unknown).expect("valid count preserved");
            assert_eq!(nav_lane.count, 3);
            assert_eq!(nav_lane.current, 0);
            assert_eq!(nav_lane.on_route, vec![1, 2]);

            // noo::vector must not fabricate a 1-based ego lane index when current == 0.
            let inputs = noo::Inputs {
                navi: Some(noo::Navi {
                    lanes: Some(noo::Lanes {
                        count: nav_lane.count,
                        current: nav_lane.current,
                        on_route: nav_lane.on_route.clone(),
                    }),
                    ..noo::Navi::default()
                }),
                recog: None,
            };
            let v = noo::vector(&inputs);
            assert_eq!(&v[27..=29], &[0.0, 0.0, 0.0]);

            // noo_aux::Filter receives the preserved map lane count with unknown ego lane 0.
            let mut filter = noo_aux::Filter::default();
            filter.set_map_lanes(nav_lane.count, nav_lane.current);
            let out = filter.update(&[0.0; openpilot_modeld::prediction::NOO_AUX_LEN], 10., 1.0);
            assert_eq!(out.map_lanes, [3, 0]);
        }

        let known = make(3, 2).expect("valid ego lane");
        assert_eq!((known.count, known.current), (3, 2));
    }
}
