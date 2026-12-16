use crate::{Calibrator, Error, Odometry, Seed, Status};
use capnp::{
    message::{Builder, ReaderOptions},
    serialize,
};
use openpilot_cereal::{
    car_capnp::car_params,
    log_capnp::{camera_odometry, event, live_calibration_data},
};
use std::io::Cursor;

fn values(list: capnp::primitive_list::Reader<'_, f32>) -> Vec<f64> {
    list.iter().map(f64::from).collect()
}

pub fn odometry(message: camera_odometry::Reader<'_>) -> Result<Odometry, Error> {
    Ok(Odometry {
        trans: values(message.get_trans()?),
        rot: values(message.get_rot()?),
        trans_std: values(message.get_trans_std()?),
        wide: values(message.get_wide_from_device_euler()?),
        road: values(message.get_road_transform_trans()?),
        road_std: values(message.get_road_transform_trans_std()?),
    })
}

pub fn saved(bytes: &[u8]) -> (Seed, Option<Error>) {
    let mut seed = Seed::default();
    let result = (|| -> Result<(), Error> {
        let mut remaining = bytes;
        let reader = serialize::read_message(&mut remaining, ReaderOptions::new())?;
        if !remaining.is_empty() {
            return Err(Error::Contract("trailing data in cached calibration"));
        }
        let event = reader.get_root::<event::Reader<'_>>()?;
        let event::LiveCalibration(message) = event.which()? else {
            return Err(Error::Contract("saved Event is not liveCalibration"));
        };
        let message = message?;
        seed.rpy = values(message.get_rpy_calib()?);
        seed.valid_blocks = message.get_valid_blocks();
        seed.wide = values(message.get_wide_from_device_euler()?);
        seed.height = values(message.get_height()?);
        if !(0..=i32::from(crate::types::INPUTS_WANTED)).contains(&seed.valid_blocks)
            || seed.rpy.len() != 3
            || !seed.rpy.iter().all(|v| v.is_finite())
        {
            return Err(Error::Contract("invalid saved calibration history"));
        }
        Ok(())
    })();
    match result {
        Ok(()) => (seed, None),
        Err(error) => (Seed::default(), Some(error)),
    }
}

pub fn not_car(bytes: &[u8]) -> Result<bool, Error> {
    let reader = serialize::read_message(Cursor::new(bytes), ReaderOptions::new())?;
    Ok(reader.get_root::<car_params::Reader<'_>>()?.get_not_car())
}

fn fill(mut list: capnp::primitive_list::Builder<'_, f32>, values: &[f64]) {
    for (index, value) in (0..list.len()).zip(values) {
        // Cereal's Float32 assignment rounds f64 and preserves NaN/infinity, including overflow.
        list.set(index, *value as f32);
    }
}

pub fn encode(calibrator: &Calibrator, timestamp: u64, valid: bool) -> Result<Vec<u8>, Error> {
    let mut builder = Builder::new_default();
    let mut event = builder.init_root::<event::Builder<'_>>();
    event.set_log_mono_time(timestamp);
    event.set_valid(valid);
    let mut message = event.init_live_calibration();
    let rpy = if calibrator.not_car {
        vec![0.0; 3]
    } else {
        calibrator.smooth_rpy()?
    };
    let blocks = if calibrator.not_car {
        5
    } else {
        i32::from(calibrator.valid_blocks)
    };
    let percent = if calibrator.not_car {
        100
    } else {
        ((i32::from(calibrator.valid_blocks) * 100 + i32::from(calibrator.idx)) / 5).min(100)
    };
    let status = if calibrator.not_car {
        Status::Calibrated
    } else {
        calibrator.status
    };
    message.set_valid_blocks(blocks);
    message.set_cal_perc(
        i8::try_from(percent)
            .map_err(|_| Error::Contract("calibration percentage out of range"))?,
    );
    message.set_cal_status(match status {
        Status::Uncalibrated => live_calibration_data::Status::Uncalibrated,
        Status::Calibrated => live_calibration_data::Status::Calibrated,
        Status::Invalid => live_calibration_data::Status::Invalid,
        Status::Recalibrating => live_calibration_data::Status::Recalibrating,
    });
    let rpy_len = u32::try_from(rpy.len()).map_err(|_| Error::Contract("saved RPY too large"))?;
    fill(message.reborrow().init_rpy_calib(rpy_len), &rpy);
    let spread_len =
        u32::try_from(calibrator.spread.len()).map_err(|_| Error::Contract("spread too large"))?;
    fill(
        message.reborrow().init_rpy_calib_spread(spread_len),
        &calibrator.spread,
    );
    fill(
        message.reborrow().init_wide_from_device_euler(3),
        &calibrator.wide,
    );
    fill(message.init_height(1), &[calibrator.height]);
    Ok(serialize::write_message_to_words(&builder))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn broken_calibration_history_restarts_unlearned() {
        for (blocks, length, ok) in [(10, 3, true), (51, 3, false), (10, 1, false)] {
            let mut msg = Builder::new_default();
            let mut cal = msg
                .init_root::<event::Builder<'_>>()
                .init_live_calibration();
            cal.set_valid_blocks(blocks);
            cal.init_rpy_calib(length);
            let (seed, error) = saved(&serialize::write_message_to_words(&msg));
            let joined = serialize::write_message_to_words(&msg).repeat(2);
            let (rejected, err) = saved(&joined);
            assert!(err.is_some());
            assert_eq!(rejected.valid_blocks, 0);
            assert_eq!(error.is_none(), ok);
            assert_eq!(seed.rpy.len(), 3);
            assert_eq!(seed.valid_blocks, if ok { blocks } else { 0 });
        }
    }

    #[test]
    fn corrupt_truncated_wrong_variant_and_nonfinite_cache_fall_back_to_default()
    -> Result<(), Error> {
        let mut valid_msg = Builder::new_default();
        {
            let mut cal = valid_msg
                .init_root::<event::Builder<'_>>()
                .init_live_calibration();
            cal.set_valid_blocks(5);
            let mut rpy = cal.reborrow().init_rpy_calib(3);
            rpy.set(0, 0.0);
            rpy.set(1, 0.02);
            rpy.set(2, -0.01);
        }
        let good = serialize::write_message_to_words(&valid_msg);
        let (seed, err) = saved(&good);
        assert!(err.is_none());
        assert_eq!(seed.valid_blocks, 5);

        // Empty, truncated, and corrupt payloads all fall back to default Seed.
        for bad in [
            &[][..],
            &good[..4],
            &good[..good.len() / 2],
            &[0xffu8; 32][..],
        ] {
            let (seed, err) = saved(bad);
            assert!(err.is_some());
            assert_eq!(seed.valid_blocks, 0);
            assert_eq!(seed.rpy, vec![0.0; 3]);
        }

        // Wrong cereal Event variant falls back to default Seed.
        let mut wrong = Builder::new_default();
        wrong.init_root::<event::Builder<'_>>().init_live_pose();
        let (seed, err) = saved(&serialize::write_message_to_words(&wrong));
        assert!(err.is_some());
        assert_eq!(seed.valid_blocks, 0);

        // Non-finite rpy_calib and negative valid_blocks fall back to default Seed.
        for bad_val in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            let mut msg = Builder::new_default();
            {
                let mut cal = msg
                    .init_root::<event::Builder<'_>>()
                    .init_live_calibration();
                cal.set_valid_blocks(5);
                let mut rpy = cal.init_rpy_calib(3);
                rpy.set(0, 0.0);
                rpy.set(1, bad_val);
                rpy.set(2, 0.0);
            }
            let (seed, err) = saved(&serialize::write_message_to_words(&msg));
            assert!(err.is_some());
            assert_eq!(seed.valid_blocks, 0);
            assert_eq!(seed.rpy, vec![0.0; 3]);
        }

        let mut neg_blocks = Builder::new_default();
        {
            let mut cal = neg_blocks
                .init_root::<event::Builder<'_>>()
                .init_live_calibration();
            cal.set_valid_blocks(-1);
            cal.init_rpy_calib(3);
        }
        let (seed, err) = saved(&serialize::write_message_to_words(&neg_blocks));
        assert!(err.is_some());
        assert_eq!(seed.valid_blocks, 0);

        // Non-finite wide/height fall back to defaults inside Calibrator::new.
        let mut bad_aux = Builder::new_default();
        {
            let mut cal = bad_aux
                .init_root::<event::Builder<'_>>()
                .init_live_calibration();
            cal.set_valid_blocks(5);
            cal.reborrow().init_rpy_calib(3);
            let mut wide = cal.reborrow().init_wide_from_device_euler(3);
            wide.set(0, f32::NAN);
            let mut height = cal.init_height(1);
            height.set(0, f32::INFINITY);
        }
        let (seed, err) = saved(&serialize::write_message_to_words(&bad_aux));
        assert!(err.is_none());
        let calibrator = Calibrator::new(crate::Limits::standard(), seed)?;
        assert_eq!(calibrator.wide, [0.0; 3]);
        assert_eq!(calibrator.height, 1.22);
        Ok(())
    }
}
