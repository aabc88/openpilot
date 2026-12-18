use crate::{context::Context, params::Read, Error};
use openpilot_cereal::log_capnp::{event, live_calibration_data::Status};
fn with_event<T>(
    params: &impl Read,
    key: &str,
    read: impl FnOnce(event::Reader<'_>) -> Result<T, Error>,
) -> Result<Option<T>, Error> {
    let Some(bytes) = params.bytes(key)?.filter(|bytes| !bytes.is_empty()) else {
        return Ok(None);
    };
    let result = (|| -> Result<T, Error> {
        let reader =
            capnp::serialize::read_message(&mut std::io::Cursor::new(bytes), Default::default())?;
        read(reader.get_root::<event::Reader<'_>>()?)
    })();
    match result {
        Ok(value) => Ok(Some(value)),
        Err(error) => {
            openpilot_startup_ui::logging::emit(
                openpilot_logging::record::Level::Error,
                format!("invalid {key}: {error}"),
            );
            Ok(None)
        }
    }
}
fn angles(context: &Context) -> Result<Option<(f64, f64)>, Error> {
    Ok(with_event(context.params.as_ref(), "CalibrationParams", |event| {
        let event::Which::LiveCalibration(calib) = event.which()? else {
            return Err(Error::Contract("CalibrationParams event type"));
        };
        let calib = calib?;
        if calib.get_cal_status()? == Status::Uncalibrated {
            return Ok(None);
        }
        let rpy = calib.get_rpy_calib()?;
        if rpy.len() < 3 {
            return Err(Error::Contract("calibration angles missing"));
        }
        Ok(Some((
            f64::from(rpy.get(1)).to_degrees(),
            f64::from(rpy.get(2)).to_degrees(),
        )))
    })?
    .flatten())
}
pub(super) fn write_position(context: &Context) -> Result<(), Error> {
    if let Some((pitch, yaw)) = angles(context)? {
        context.params.put(
            "DevicePosition",
            format!(
                "{:.1}° {} {:.1}° {}",
                pitch.abs(),
                if pitch > 0.0 { "v" } else { "^" },
                yaw.abs(),
                if yaw > 0.0 { "<" } else { ">" }
            )
            .as_bytes(),
        )?;
    }
    Ok(())
}
fn lag_percent(params: &impl Read) -> Result<i8, Error> {
    let read_lag = |key: &str| {
        with_event(params, key, |event| {
            let event::Which::LiveDelay(delay) = event.which()? else {
                return Err(Error::Contract("LiveDelay event type"));
            };
            Ok(delay?.get_cal_perc())
        })
    };
    Ok(match read_lag("LiveDelay")? {
        Some(value) => value,
        None => read_lag("LiveDelayRust")?.unwrap_or(0),
    })
}
pub(super) fn description(context: &Context) -> Result<String, Error> {
    let mut desc = context.tr(super::build::CALIBRATION);
    if let Some((pitch, yaw)) = angles(context)? {
        let values = [
            format!("{:.1}", pitch.abs()),
            context.tr(if pitch > 0.0 { "down" } else { "up" }),
            format!("{:.1}", yaw.abs()),
            context.tr(if yaw > 0.0 { "left" } else { "right" }),
        ];
        let mut text = context
            .tr(" Your device is pointed {:.1f}° {} and {:.1f}° {}.")
            .replace("{:.1f}", "{}");
        for value in values {
            text = text.replacen("{}", &value, 1);
        }
        desc.push_str(&text);
    }
    let lag = lag_percent(context.params.as_ref())?;
    desc.push_str(&if lag < 100 {
        context
            .tr("<br><br>Steering lag calibration is {}% complete.")
            .replacen("{}", &lag.to_string(), 1)
    } else {
        context.tr("<br><br>Steering lag calibration is complete.")
    });
    let torque = with_event(context.params.as_ref(), "LiveTorqueParameters", |event| {
        let event::Which::LiveTorqueParameters(torque) = event.which()? else {
            return Err(Error::Contract("LiveTorqueParameters event type"));
        };
        let torque = torque?;
        Ok((torque.get_use_params(), torque.get_cal_perc()))
    })?;
    if let Some((true, percentage)) = torque {
        desc.push_str(&if percentage < 100 {
            context
                .tr(" Steering torque response calibration is {}% complete.")
                .replacen("{}", &percentage.to_string(), 1)
        } else {
            context.tr(" Steering torque response calibration is complete.")
        });
    }
    desc.push_str("<br><br>");
    desc.push_str(&context.tr("openpilot is continuously calibrating, resetting is rarely required. Resetting calibration will restart openpilot if the car is powered on."));
    Ok(desc)
}

#[cfg(test)]
mod tests {
    use super::*;
    use capnp::{message::Builder, serialize};
    use openpilot_params::Params;

    fn live_delay_bytes(cal_perc: i8) -> Vec<u8> {
        let mut message = Builder::new_default();
        message
            .init_root::<event::Builder<'_>>()
            .init_live_delay()
            .set_cal_perc(cal_perc);
        serialize::write_message_to_words(&message)
    }

    #[test]
    fn lag_percent_prefers_live_delay_and_falls_back_to_live_delay_rust() {
        let dir = tempfile::tempdir().unwrap();
        let params = Params::open(dir.path(), "d").unwrap();
        assert_eq!(lag_percent(&params).unwrap(), 0);
        params.put("LiveDelayRust", &live_delay_bytes(100)).unwrap();
        assert_eq!(lag_percent(&params).unwrap(), 100);
        params.put("LiveDelay", &live_delay_bytes(35)).unwrap();
        assert_eq!(lag_percent(&params).unwrap(), 35);
        params.put("LiveDelay", b"").unwrap();
        assert_eq!(lag_percent(&params).unwrap(), 100);
        params.remove("LiveDelay").unwrap();
        assert_eq!(lag_percent(&params).unwrap(), 100);
    }
}
