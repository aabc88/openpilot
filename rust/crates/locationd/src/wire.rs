use crate::{
    model,
    types::{diagonal, Event, Input, Pose, Sensor, KINDS},
    Error,
};
use capnp::{message::ReaderOptions, serialize};
use openpilot_cereal::log_capnp::{event, live_pose, sensor_event_data};

fn triple(values: capnp::primitive_list::Reader<'_, f32>) -> Result<[f64; 3], Error> {
    if values.len() != 3 {
        return Err(Error::Contract("three vector components required"));
    }
    Ok([
        f64::from(values.get(0)),
        f64::from(values.get(1)),
        f64::from(values.get(2)),
    ])
}
pub fn decode(bytes: &[u8]) -> Result<Event, Error> {
    let message = serialize::read_message(bytes, ReaderOptions::new())?;
    decode_event(message.get_root()?)
}
pub fn decode_event(root: event::Reader<'_>) -> Result<Event, Error> {
    if !root.get_valid() {
        let service = match root.which()? {
            event::Accelerometer(_) => "accelerometer",
            event::Gyroscope(_) => "gyroscope",
            event::CarState(_) => "carState",
            event::LiveCalibration(_) => "liveCalibration",
            event::CameraOdometry(_) => "cameraOdometry",
            _ => return Err(Error::Contract("unexpected locationd service")),
        };
        return Ok(Event {
            log_time_ns: root.get_log_mono_time(),
            valid: false,
            service,
            input: Input::Ignored,
        });
    }
    let (service, input) = match root.which()? {
        event::Accelerometer(sensor) => (
            "accelerometer",
            sensor_input(sensor?, Sensor::Acceleration)?,
        ),
        event::Gyroscope(sensor) => ("gyroscope", sensor_input(sensor?, Sensor::Gyroscope)?),
        event::CarState(car) => ("carState", Input::Speed(f64::from(car?.get_v_ego()))),
        event::LiveCalibration(calibration) => {
            let values = calibration?.get_rpy_calib()?;
            (
                "liveCalibration",
                Input::Calibration(if values.is_empty() {
                    None
                } else {
                    Some(triple(values)?)
                }),
            )
        }
        event::CameraOdometry(camera) => {
            let camera = camera?;
            (
                "cameraOdometry",
                Input::Camera {
                    time: camera.get_timestamp_eof() as f64 * 1e-9 - 0.1,
                    rotation: triple(camera.get_rot()?)?,
                    translation: triple(camera.get_trans()?)?,
                    rotation_std: triple(camera.get_rot_std()?)?,
                    translation_std: triple(camera.get_trans_std()?)?,
                },
            )
        }
        _ => return Err(Error::Contract("unexpected locationd service")),
    };
    Ok(Event {
        log_time_ns: root.get_log_mono_time(),
        valid: root.get_valid(),
        service,
        input,
    })
}
fn sensor_input(sensor: sensor_event_data::Reader<'_>, kind: Sensor) -> Result<Input, Error> {
    let values = match (kind, sensor.which()?) {
        (Sensor::Acceleration, sensor_event_data::Acceleration(vector))
        | (Sensor::Gyroscope, sensor_event_data::GyroUncalibrated(vector)) => {
            let values = vector?.get_v()?;
            if values.len() < 3 {
                return Err(Error::Contract("sensor vector prefix"));
            }
            [
                f64::from(values.get(0)),
                f64::from(values.get(1)),
                f64::from(values.get(2)),
            ]
        }
        _ => return Ok(Input::Ignored),
    };
    Ok(Input::Sensor {
        kind,
        time: sensor.get_timestamp() as f64 * 1e-9,
        secondary: matches!(
            sensor.get_source(),
            Ok(sensor_event_data::SensorSource::Bmx055)
        ),
        values,
    })
}
pub struct Seed {
    pub x: [f64; 18],
    pub covariance: [f64; 324],
}
pub fn seed(bytes: &[u8]) -> Result<Seed, Error> {
    let mut remaining = bytes;
    let message = serialize::read_message(&mut remaining, ReaderOptions::new())?;
    if !remaining.is_empty() {
        return Err(Error::Contract("trailing data in initial state"));
    }
    let root = message.get_root::<event::Reader<'_>>()?;
    let event::LivePose(pose) = root.which()? else {
        return Err(Error::Contract("initial state must be livePose"));
    };
    let state = pose?.get_debug_filter_state()?;
    let values = state.get_value()?;
    let std = state.get_std()?;
    let mut x = model::INITIAL_X;
    let mut p = model::INITIAL_P;
    if !values.is_empty() {
        if values.len() != 18 {
            return Err(Error::Contract("initial state size"));
        }
        for (i, value) in values.iter().enumerate() {
            if !value.is_finite() {
                return Err(Error::Contract("non-finite initial state"));
            }
            x[i] = value;
        }
    }
    if !std.is_empty() {
        if std.len() != 18 {
            return Err(Error::Contract("initial covariance size"));
        }
        for (i, value) in std.iter().enumerate() {
            if !value.is_finite() || value < 0.0 {
                return Err(Error::Contract("invalid initial covariance"));
            }
            p[i] = value;
        }
    }
    Ok(Seed {
        x,
        covariance: diagonal(p),
    })
}
fn xyz(mut out: live_pose::x_y_z_measurement::Builder<'_>, x: &[f64], std: &[f64], valid: bool) {
    out.set_x(x[0] as f32);
    out.set_y(x[1] as f32);
    out.set_z(x[2] as f32);
    out.set_x_std(std[0] as f32);
    out.set_y_std(std[1] as f32);
    out.set_z_std(std[2] as f32);
    out.set_valid(valid);
}
pub fn encode(pose: &Pose, publication_ns: u64) -> Result<Vec<u8>, Error> {
    let mut message = capnp::message::Builder::new_default();
    let mut event = message.init_root::<event::Builder<'_>>();
    event.set_valid(pose.filter_valid);
    event.set_log_mono_time(publication_ns);
    let mut out = event.init_live_pose();
    xyz(
        out.reborrow().init_orientation_n_e_d(),
        &pose.x[..3],
        &pose.std[..3],
        pose.filter_valid,
    );
    xyz(
        out.reborrow().init_velocity_device(),
        &pose.x[3..6],
        &pose.std[3..6],
        pose.filter_valid,
    );
    xyz(
        out.reborrow().init_angular_velocity_device(),
        &pose.x[6..9],
        &pose.std[6..9],
        pose.filter_valid,
    );
    xyz(
        out.reborrow().init_acceleration_device(),
        &pose.x[12..15],
        &pose.std[12..15],
        pose.filter_valid,
    );
    out.set_inputs_o_k(pose.inputs_valid);
    out.set_sensors_o_k(pose.sensors_valid);
    out.set_posenet_o_k(pose.posenet_valid);
    out.set_timestamp(pose.timestamp);
    if pose.debug {
        let mut debug = out.init_debug_filter_state();
        debug.set_valid(pose.filter_valid);
        let mut values = debug.reborrow().init_value(18);
        for (i, value) in pose.x.iter().enumerate() {
            values.set(i as u32, *value);
        }
        let mut std = debug.reborrow().init_std(18);
        for (i, value) in pose.std.iter().enumerate() {
            std.set(i as u32, *value);
        }
        let mut observations = debug.init_observations(4);
        for (i, kind) in KINDS.into_iter().enumerate() {
            let mut observation = observations.reborrow().get(i as u32);
            observation.set_kind(kind);
            let mut values = observation.reborrow().init_value(3);
            for j in 0..3 {
                values.set(j as u32, pose.observations[i][j] as f32);
            }
            let mut errors = observation.init_error(3);
            for j in 0..3 {
                errors.set(j as u32, pose.errors[i][j] as f32);
            }
        }
    }
    Ok(serialize::write_message_to_words(&message))
}

#[cfg(test)]
mod tests {
    use super::*;
    use capnp::message::Builder;

    fn seed_bytes(values: Option<&[f64]>, stds: Option<&[f64]>) -> Vec<u8> {
        let mut message = Builder::new_default();
        let mut debug = message
            .init_root::<event::Builder<'_>>()
            .init_live_pose()
            .init_debug_filter_state();
        if let Some(values) = values {
            let mut list = debug.reborrow().init_value(values.len() as u32);
            for (i, value) in values.iter().enumerate() {
                list.set(i as u32, *value);
            }
        }
        if let Some(stds) = stds {
            let mut list = debug.init_std(stds.len() as u32);
            for (i, value) in stds.iter().enumerate() {
                list.set(i as u32, *value);
            }
        }
        serialize::write_message_to_words(&message)
    }

    #[test]
    fn valid_seed_round_trips_and_fills_missing_vectors_with_defaults() -> Result<(), Error> {
        let x: [f64; 18] = std::array::from_fn(|i| (i as f64 - 8.5) * 0.25);
        let std: [f64; 18] = std::array::from_fn(|i| i as f64 * 0.1);
        let pose = Pose {
            x,
            std,
            observations: [[0.0; 3]; 4],
            errors: [[0.0; 3]; 4],
            debug: true,
            timestamp: 1_000_000_000,
            filter_valid: true,
            sensors_valid: true,
            inputs_valid: true,
            posenet_valid: true,
        };
        let encoded = encode(&pose, 2_000_000_000)?;
        let restored = seed(&encoded)?;
        assert_eq!(restored.x, x);
        assert_eq!(restored.covariance, diagonal(std));

        let default_seed = seed(&seed_bytes(None, None))?;
        assert_eq!(default_seed.x, model::INITIAL_X);
        assert_eq!(default_seed.covariance, diagonal(model::INITIAL_P));

        let state_only = seed(&seed_bytes(Some(&x), None))?;
        assert_eq!(state_only.x, x);
        assert_eq!(state_only.covariance, diagonal(model::INITIAL_P));

        let std_only = seed(&seed_bytes(None, Some(&std)))?;
        assert_eq!(std_only.x, model::INITIAL_X);
        assert_eq!(std_only.covariance, diagonal(std));
        Ok(())
    }

    #[test]
    fn seed_rejects_truncated_wrong_service_and_trailing_bytes() -> Result<(), Error> {
        let x = [0.5; 18];
        let std = [0.25; 18];
        let good = seed_bytes(Some(&x), Some(&std));
        assert!(seed(&good).is_ok());

        assert!(seed(&[]).is_err());
        assert!(seed(&good[..good.len() / 2]).is_err());
        assert!(seed(&good[..good.len() - 1]).is_err());

        for trailing in [&[0u8][..], &[0xde, 0xad, 0xbe, 0xef][..], good.as_slice()] {
            let joined = [good.as_slice(), trailing].concat();
            assert!(seed(&joined).is_err());
        }

        let mut wrong = Builder::new_default();
        let _ = wrong.init_root::<event::Builder<'_>>().init_car_state();
        let wrong_bytes = serialize::write_message_to_words(&wrong);
        assert!(seed(&wrong_bytes).is_err());
        Ok(())
    }

    #[test]
    fn seed_rejects_wrong_length_non_finite_and_negative_std() {
        let valid_x = [0.1; 18];
        let valid_std = [0.2; 18];

        assert!(seed(&seed_bytes(Some(&[0.0; 17]), Some(&valid_std))).is_err());
        assert!(seed(&seed_bytes(Some(&[0.0; 19]), Some(&valid_std))).is_err());
        assert!(seed(&seed_bytes(Some(&valid_x), Some(&[0.1; 17]))).is_err());
        assert!(seed(&seed_bytes(Some(&valid_x), Some(&[0.1; 19]))).is_err());

        for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            let mut x = valid_x;
            x[17] = bad;
            assert!(seed(&seed_bytes(Some(&x), Some(&valid_std))).is_err());
        }

        for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, -1e-9, -1.0] {
            let mut std = valid_std;
            std[17] = bad;
            assert!(seed(&seed_bytes(Some(&valid_x), Some(&std))).is_err());
        }
    }
}
