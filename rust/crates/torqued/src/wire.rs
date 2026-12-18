use crate::{
    estimator::{
        Car, Estimator, Identity, Packet, LAT_ACC_THRESHOLD, MAX_FILTER_DECAY, MIN_FILTER_DECAY,
    },
    history::Input,
    Error,
};
use capnp::{
    message::{Builder, ReaderOptions},
    serialize,
};
use openpilot_cereal::{car_capnp::car_params, log_capnp::event};
use openpilot_runtime_core::filters::FirstOrderFilter;
use std::io::Cursor;

fn car_reader(cp: car_params::Reader<'_>) -> Result<Car, Error> {
    use car_params::lateral_tuning::Which;
    let (tuning, torque) = match cp.get_lateral_tuning().which()? {
        Which::Pid(_) => (0, None),
        Which::IndiDEPRECATED(_) => (1, None),
        Which::LqrDEPRECATED(_) => (2, None),
        Which::Torque(value) => {
            let value = value?;
            (
                3,
                Some([
                    f64::from(value.get_friction()),
                    f64::from(value.get_lat_accel_factor()),
                ]),
            )
        }
    };
    Ok(Car {
        identity: Identity {
            fingerprint: cp.get_car_fingerprint()?.to_str()?.to_owned(),
            tuning,
            torque,
        },
        allowed_brand: ["toyota", "hyundai", "rivian", "honda", "volkswagen"]
            .contains(&cp.get_brand()?.to_str()?),
    })
}
pub fn car(bytes: &[u8]) -> Result<Car, Error> {
    let reader = serialize::read_message(Cursor::new(bytes), ReaderOptions::new())?;
    car_reader(reader.get_root::<car_params::Reader<'_>>()?)
}
pub fn restore(
    estimator: &mut Estimator,
    previous: Option<&[u8]>,
    saved: Option<&[u8]>,
) -> Result<Option<Error>, Error> {
    let mut values = estimator.filters.each_ref().map(|filter| filter.value());
    let result = (|| -> Result<(), Error> {
        if let (Some(previous), Some(saved)) = (
            previous.filter(|bytes| !bytes.is_empty()),
            saved.filter(|bytes| !bytes.is_empty()),
        ) {
            let mut remaining = saved;
            let reader = serialize::read_message(&mut remaining, ReaderOptions::new())?;
            if !remaining.is_empty() {
                return Err(Error::Contract("trailing data in cached torque"));
            }
            let event::LiveTorqueParameters(message) =
                reader.get_root::<event::Reader<'_>>()?.which()?
            else {
                return Err(Error::Contract("cached Event is not liveTorqueParameters"));
            };
            let message = message?;
            let old = car(previous)?;
            if old.identity == estimator.car.identity && message.get_version() == 1 {
                if message.get_live_valid() {
                    let factor = message.get_lat_accel_factor_filtered();
                    let offset = message.get_lat_accel_offset_filtered();
                    let friction = message.get_friction_coefficient_filtered();
                    values = [factor, offset, friction].map(f64::from);
                    let bounds = estimator.bounds();
                    let in_bounds = |value: f32, [low, high]: [f64; 2]| {
                        value.is_finite()
                            && low.is_finite()
                            && high.is_finite()
                            && (low as f32..=high as f32).contains(&value)
                    };
                    if !in_bounds(factor, bounds[0])
                        || !offset.is_finite()
                        || !in_bounds(friction, bounds[1])
                    {
                        return Err(Error::Contract("cached torque parameters out of bounds"));
                    }
                }
                let points = message.get_points()?;
                let decay = f64::from(message.get_decay());
                if !decay.is_finite()
                    || !(MIN_FILTER_DECAY..=MAX_FILTER_DECAY).contains(&decay)
                    || !values.iter().all(|v| v.is_finite())
                {
                    return Err(Error::Contract("invalid cached torque calibration"));
                }
                // Validate the entire packet before changing any filter or bucket.
                let mut samples = Vec::new();
                for point in points.iter() {
                    let point = point?;
                    if point.len() != 2 {
                        return Err(Error::Contract(
                            "cached torque point must contain two entries",
                        ));
                    }
                    let pair = [point.get(0), point.get(1)].map(f64::from);
                    if !pair.iter().all(|v| v.is_finite()) || pair[1].abs() > LAT_ACC_THRESHOLD {
                        return Err(Error::Contract("invalid torque point"));
                    }
                    samples.push(pair);
                }
                estimator.decay = decay;
                for [x, y] in samples {
                    estimator.buckets.add(x, y);
                }
            }
        }
        Ok(())
    })();
    if let Err(error) = result {
        return Ok(Some(error));
    }
    estimator.filters =
        values.map(|value| FirstOrderFilter::new(value, estimator.decay, 0.05, true));
    Ok(None)
}
pub fn input(event: event::Reader<'_>) -> Result<Input, Error> {
    let time = event.get_log_mono_time() as f64 * 1e-9;
    Ok(match event.which()? {
        event::CarControl(value) => Input::Control {
            time,
            active: value?.get_lat_active(),
        },
        event::CarOutput(value) => Input::Output {
            time,
            torque: f64::from(value?.get_actuators_output()?.get_torque()),
        },
        event::CarState(value) => {
            let value = value?;
            Input::State {
                time,
                speed: f64::from(value.get_v_ego()),
                pressed: value.get_steering_pressed(),
            }
        }
        event::LiveDelay(value) => {
            let value = value?;
            let raw = f64::from(value.get_lateral_delay());
            let lag = if value.get_from_controls_target() && raw.is_finite() {
                (raw - crate::CONTROLS_LATERAL_SMOOTH_S).max(0.)
            } else {
                raw
            };
            Input::Delay(lag)
        }
        event::LiveCalibration(value) => {
            Input::Calibration(value?.get_rpy_calib()?.iter().map(f64::from).collect())
        }
        event::LivePose(value) => {
            let value = value?;
            let angular = value.get_angular_velocity_device()?;
            let orientation = value.get_orientation_n_e_d()?;
            Input::Pose {
                time: value.get_timestamp() as f64 * 1e-9,
                roll: f64::from(orientation.get_x()),
                angular: [angular.get_x(), angular.get_y(), angular.get_z()].map(f64::from),
                valid: angular.get_valid()
                    && orientation.get_valid()
                    && value.get_inputs_o_k()
                    && value.get_sensors_o_k()
                    && value.get_posenet_o_k(),
            }
        }
        _ => return Err(Error::Contract("unexpected torqued input service")),
    })
}
pub fn encode(packet: &Packet, timestamp: u64, valid: bool) -> Result<Vec<u8>, Error> {
    let mut builder = Builder::new_default();
    let mut event = builder.init_root::<event::Builder<'_>>();
    event.set_log_mono_time(timestamp);
    event.set_valid(valid);
    let mut message = event.init_live_torque_parameters();
    // Cereal Float32 assignments intentionally round f64 and preserve nonfinite values.
    message.set_version(1);
    message.set_use_params(packet.use_params);
    message.set_live_valid(packet.live_valid);
    message.set_lat_accel_factor_raw(packet.raw[0] as f32);
    message.set_lat_accel_offset_raw(packet.raw[1] as f32);
    message.set_friction_coefficient_raw(packet.raw[2] as f32);
    message.set_lat_accel_factor_filtered(packet.filtered[0] as f32);
    message.set_lat_accel_offset_filtered(packet.filtered[1] as f32);
    message.set_friction_coefficient_filtered(packet.filtered[2] as f32);
    message.set_total_bucket_points(packet.count as f32);
    message.set_cal_perc(packet.percent);
    message.set_decay(packet.decay as f32);
    message.set_max_resets(packet.resets as f32);
    if let Some(points) = &packet.points {
        let length =
            u32::try_from(points.len()).map_err(|_| Error::Contract("too many torque points"))?;
        let mut list = message.init_points(length);
        for (i, point) in (0..length).zip(points) {
            let mut row = list.reborrow().init(i, 2);
            row.set(0, point[0] as f32);
            row.set(1, point[2] as f32);
        }
    }
    Ok(serialize::write_message_to_words(&builder))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::random::RandomState;

    fn torque_car_bytes(fingerprint: &str, factor: f32, friction: f32) -> Vec<u8> {
        let mut cp = Builder::new_default();
        {
            let mut root = cp.init_root::<car_params::Builder<'_>>();
            root.set_car_fingerprint(fingerprint);
            let mut torque = root.init_lateral_tuning().init_torque();
            torque.set_lat_accel_factor(factor);
            torque.set_friction(friction);
        }
        serialize::write_message_to_words(&cp)
    }

    fn pid_car_bytes(fingerprint: &str) -> Vec<u8> {
        let mut cp = Builder::new_default();
        cp.init_root::<car_params::Builder<'_>>()
            .set_car_fingerprint(fingerprint);
        serialize::write_message_to_words(&cp)
    }

    fn base_packet() -> Packet {
        Packet {
            raw: [0.; 3],
            filtered: [3.0, 0.05, 0.1],
            live_valid: true,
            use_params: true,
            points: Some(vec![[0.2, 1., 1.0], [-0.2, 1., -1.0]]),
            count: 2,
            percent: 0,
            decay: 100.,
            resets: 1.,
        }
    }

    #[test]
    fn invalid_last_point_cannot_partially_restore_torque() -> Result<(), Error> {
        let previous = torque_car_bytes("test", 1.2, 0.2);
        let mut estimator = Estimator::new(car(&previous)?, (false, false), RandomState::seeded(0));
        let initial_factor = estimator.filters[0].value();
        let mut packet = Packet {
            raw: [0.; 3],
            filtered: [1., 0.1, 0.2],
            live_valid: true,
            use_params: false,
            points: Some(vec![[0.2, 1., 0.3], [0.3, 1., f64::NAN]]),
            count: 2,
            percent: 0,
            decay: 80.,
            resets: 0.,
        };
        let bad = encode(&packet, 1, true)?;
        assert!(restore(&mut estimator, Some(&previous), Some(&bad))?.is_some());
        assert_eq!(estimator.decay, 50.);
        assert!(estimator.buckets.is_empty());
        assert_eq!(estimator.filters[0].value(), initial_factor);
        packet.points = Some(vec![[0.2, 1., 0.3]]);
        let good = encode(&packet, 2, true)?;
        let joined = [good.as_slice(), bad.as_slice()].concat();
        assert!(restore(&mut estimator, Some(&previous), Some(&joined))?.is_some());
        assert!(estimator.buckets.is_empty());
        assert_eq!(estimator.decay, 50.);
        assert!(restore(&mut estimator, Some(&previous), Some(&good))?.is_none());
        assert_eq!(estimator.buckets.len(), 1);
        assert_eq!(estimator.decay, 80.);
        assert_eq!(estimator.filters[0].value(), 1.);
        Ok(())
    }

    #[test]
    fn zero_byte_previous_car_params_preserves_valid_cache() -> Result<(), Error> {
        let previous = torque_car_bytes("test", 2.5, 0.1);
        let mut estimator = Estimator::new(car(&previous)?, (false, false), RandomState::seeded(0));
        let good = encode(
            &Packet {
                raw: [0.; 3],
                filtered: [2.4, 0.02, 0.11],
                live_valid: true,
                use_params: true,
                points: Some(vec![[0.2, 1., 0.3]]),
                count: 1,
                percent: 0,
                decay: 90.,
                resets: 1.,
            },
            1,
            true,
        )?;
        assert!(restore(&mut estimator, Some(&[]), Some(&good))?.is_none());
        assert!(restore(&mut estimator, Some(&previous), Some(&[]))?.is_none());
        assert!(estimator.buckets.is_empty());
        assert_eq!(estimator.decay, MIN_FILTER_DECAY);
        Ok(())
    }

    #[test]
    fn rejects_out_of_range_decay_points_and_filtered_bounds() -> Result<(), Error> {
        // factor = 3.0 exercises f32 boundary rounding (0.7*3.0=2.1 and 1.3*3.0=3.9).
        let previous = torque_car_bytes("test", 3.0, 0.1);
        let base_car = car(&previous)?;

        // Exact boundary values (including f32-rounded factor bounds, decay 50/250, |y| == 1.0)
        // must never be falsely rejected.
        let bounds =
            Estimator::new(base_car.clone(), (false, false), RandomState::seeded(0)).bounds();
        for (factor, friction, decay) in [
            (bounds[0][0], bounds[1][0], MIN_FILTER_DECAY),
            (bounds[0][1], bounds[1][1], MAX_FILTER_DECAY),
        ] {
            let mut est = Estimator::new(base_car.clone(), (false, false), RandomState::seeded(0));
            let mut packet = base_packet();
            packet.filtered = [factor, -0.02, friction];
            packet.decay = decay;
            let bytes = encode(&packet, 1, true)?;
            assert!(restore(&mut est, Some(&previous), Some(&bytes))?.is_none());
            assert_eq!(est.decay, decay);
            assert_eq!(est.buckets.len(), 2);
        }

        // Out-of-range decay must be rejected without mutating state.
        for bad_decay in [0., 49.9, 250.1, -10., f64::NAN, f64::INFINITY] {
            let mut est = Estimator::new(base_car.clone(), (false, false), RandomState::seeded(0));
            let mut packet = base_packet();
            packet.decay = bad_decay;
            let bytes = encode(&packet, 1, true)?;
            assert!(restore(&mut est, Some(&previous), Some(&bytes))?.is_some());
            assert_eq!(est.decay, MIN_FILTER_DECAY);
            assert!(est.buckets.is_empty());
        }

        // Points with |y| > 1.0 must be rejected without mutating state.
        for bad_y in [1.01, -1.01, f64::INFINITY, f64::NEG_INFINITY, f64::NAN] {
            let mut est = Estimator::new(base_car.clone(), (false, false), RandomState::seeded(0));
            let mut packet = base_packet();
            packet.points = Some(vec![[0.2, 1., 0.3], [0.1, 1., bad_y]]);
            let bytes = encode(&packet, 1, true)?;
            assert!(restore(&mut est, Some(&previous), Some(&bytes))?.is_some());
            assert_eq!(est.decay, MIN_FILTER_DECAY);
            assert!(est.buckets.is_empty());
        }

        // Out-of-bounds or non-finite filtered values when live_valid == true must be rejected.
        for bad_filtered in [
            [2.0, 0.0, 0.1],
            [4.0, 0.0, 0.1],
            [f64::INFINITY, 0.0, 0.1],
            [3.0, f64::INFINITY, 0.1],
            [3.0, f64::NEG_INFINITY, 0.1],
            [3.0, f64::NAN, 0.1],
            [3.0, 0.0, 0.04],
            [3.0, 0.0, 0.16],
            [3.0, 0.0, f64::NAN],
        ] {
            let mut est = Estimator::new(base_car.clone(), (false, false), RandomState::seeded(0));
            let initial = est.filters.each_ref().map(|f| f.value());
            let mut packet = base_packet();
            packet.filtered = bad_filtered;
            let bytes = encode(&packet, 1, true)?;
            assert!(restore(&mut est, Some(&previous), Some(&bytes))?.is_some());
            assert_eq!(est.filters.each_ref().map(|f| f.value()), initial);
            assert_eq!(est.decay, MIN_FILTER_DECAY);
            assert!(est.buckets.is_empty());
        }

        // When live_valid == false, filtered values are ignored while valid decay/points restore.
        let mut est = Estimator::new(base_car.clone(), (false, false), RandomState::seeded(0));
        let initial = est.filters.each_ref().map(|f| f.value());
        let mut packet = base_packet();
        packet.live_valid = false;
        packet.filtered = [999., f64::NAN, 999.];
        let bytes = encode(&packet, 1, true)?;
        assert!(restore(&mut est, Some(&previous), Some(&bytes))?.is_none());
        assert_eq!(est.filters.each_ref().map(|f| f.value()), initial);
        assert_eq!(est.decay, 100.);
        assert_eq!(est.buckets.len(), 2);

        // Non-torque (PID) cars have zero bounds: [0, offset, 0] restores, nonzero factor rejects.
        let pid_prev = pid_car_bytes("pid_car");
        let mut pid_est = Estimator::new(car(&pid_prev)?, (false, false), RandomState::seeded(0));
        let mut pid_bad_pkt = base_packet();
        pid_bad_pkt.filtered = [1.0, 0.05, 0.0];
        pid_bad_pkt.points = Some(vec![[0.2, 1., 0.3]]);
        let pid_bad = encode(&pid_bad_pkt, 1, true)?;
        assert!(restore(&mut pid_est, Some(&pid_prev), Some(&pid_bad))?.is_some());
        let mut pid_good_pkt = base_packet();
        pid_good_pkt.filtered = [0.0, 0.05, 0.0];
        pid_good_pkt.points = Some(vec![[0.2, 1., 0.3]]);
        let pid_good = encode(&pid_good_pkt, 2, true)?;
        assert!(restore(&mut pid_est, Some(&pid_prev), Some(&pid_good))?.is_none());
        assert_eq!(pid_est.buckets.len(), 1);
        Ok(())
    }

    #[test]
    fn live_delay_subtracts_smoothing_only_when_from_controls_target() -> Result<(), Error> {
        let decode_delay = |lateral_delay: f32, from_controls_target: bool| -> Result<f64, Error> {
            let mut msg = Builder::new_default();
            {
                let root = msg.init_root::<event::Builder<'_>>();
                let mut ld = root.init_live_delay();
                ld.set_lateral_delay(lateral_delay);
                ld.set_from_controls_target(from_controls_target);
            }
            let Input::Delay(lag) = input(msg.get_root_as_reader::<event::Reader>()?)? else {
                panic!("expected Delay");
            };
            Ok(lag)
        };

        assert!((decode_delay(0.25, false)? - 0.25).abs() < 1e-6);
        assert!((decode_delay(0.25, true)? - 0.15).abs() < 1e-6);
        assert_eq!(decode_delay(0.05, true)?, 0.0);
        assert!(decode_delay(f32::NAN, true)?.is_nan());
        Ok(())
    }
}
